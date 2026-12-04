//! Windows Graphics Capture: the capture path that sees what games draw.
//!
//! GDI (`PrintWindow`/`BitBlt`) cannot read DirectX swap chains, so a game window
//! comes out black, and desktop duplication drops out for good the first time a
//! fullscreen game changes the display mode. Graphics Capture reads the
//! compositor's own copy of a window or a screen, survives mode switches and is
//! what other streaming apps use for games.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::core::{factory, Interface};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    D3D11_BIND_RENDER_TARGET, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, DXGI_ERROR_WAS_STILL_DRAWING};
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::IsWindow;

use super::screen::SourceId;

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
const BUFFERS: i32 = 2;

fn err(context: &str, e: windows::core::Error) -> String {
    format!("{context}: {e}")
}

/// Handles are listed as `u32`; Windows keeps them sign-extended 32-bit values.
fn handle(id: u32) -> *mut core::ffi::c_void {
    id as i32 as isize as *mut core::ffi::c_void
}

/// A captured frame that stays on the GPU. The encoder converts it to NV12 and
/// feeds the hardware MFT from the same texture, so no full picture is copied
/// through CPU memory.
#[derive(Clone)]
pub struct GpuFrame {
    pub texture: ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
}

pub struct WgcCapture {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    winrt_device: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    arrived: Receiver<()>,
    frame_events: Arc<AtomicU32>,
    size: SizeInt32,
    /// Two staging textures: the copy of the new frame is queued into one while the
    /// previous frame is read from the other. Nonblocking Map skips a copy still
    /// queued behind a game's rendering rather than stalling the capture thread.
    staging: [Option<ID3D11Texture2D>; 2],
    staging_size: (u32, u32),
    /// Index of the texture holding the copy of the previous frame, if any.
    pending: Option<(usize, u32, u32)>,
    next_staging: usize,
    window: Option<HWND>,
    map_busy: u32,
    /// Render-target textures the encoder can read without a CPU staging copy.
    /// Three are kept so the asynchronous encoder never overwrites one it still
    /// holds.
    gpu_targets: [Option<ID3D11Texture2D>; 3],
    gpu_size: (u32, u32),
    next_gpu: usize,
}

/// A D3D11 device usable by both capture and the hardware encoder.
pub fn create_device() -> Result<(ID3D11Device, ID3D11DeviceContext), String> {
    let mut device = None;
    let mut context = None;
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
        .map_err(|e| err("D3D11 device", e))?;
    }
    Ok((
        device.ok_or("no D3D11 device")?,
        context.ok_or("no D3D11 context")?,
    ))
}

/// Preview readback has its own bounded staging textures. A busy Map leaves
/// the copy queued so the final frame can also be shown on a static desktop.
#[derive(Default)]
pub struct PreviewReadback {
    slots: [Option<ID3D11Texture2D>; 2],
    size: (u32, u32),
    pending: VecDeque<usize>,
}

impl PreviewReadback {
    pub fn enqueue(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        frame: &GpuFrame,
    ) -> Result<bool, String> {
        let size = (frame.width, frame.height);
        if self.size != size {
            *self = Self {
                size,
                ..Self::default()
            };
        }
        let Some(index) = (0..self.slots.len()).find(|index| !self.pending.contains(index)) else {
            return Ok(false);
        };
        let slot = &mut self.slots[index];
        if slot.is_none() {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { frame.texture.GetDesc(&mut desc) };
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.MiscFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            unsafe { device.CreateTexture2D(&desc, None, Some(slot)) }
                .map_err(|e| err("preview staging texture", e))?;
        }
        let staging = slot.as_ref().ok_or("no preview staging texture")?;
        unsafe {
            context.CopyResource(staging, &frame.texture);
            // Submit the copy even if the static source triggers no further GPU work.
            context.Flush();
        }
        self.pending.push_back(index);
        Ok(true)
    }

    pub fn poll<T>(
        &mut self,
        context: &ID3D11DeviceContext,
        read: impl FnOnce(&[u8], usize, (u32, u32)) -> T,
    ) -> Option<T> {
        let index = *self.pending.front()?;
        let slot = self.slots[index].as_ref()?;
        match map_staging_bgra(context, slot, self.size, read) {
            Ok(None) => None,
            Ok(Some(pixels)) => {
                self.pending.pop_front();
                Some(pixels)
            }
            Err(_) => {
                self.pending.pop_front();
                None
            }
        }
    }
}

fn map_staging_bgra<T>(
    context: &ID3D11DeviceContext,
    staging: &ID3D11Texture2D,
    size: (u32, u32),
    read: impl FnOnce(&[u8], usize, (u32, u32)) -> T,
) -> Result<Option<T>, String> {
    unsafe {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        match context.Map(
            staging,
            0,
            D3D11_MAP_READ,
            D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
            Some(&mut mapped),
        ) {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => return Ok(None),
            Err(e) => return Err(err("map frame", e)),
        }
        let pitch = mapped.RowPitch as usize;
        let src = std::slice::from_raw_parts(mapped.pData as *const u8, pitch * size.1 as usize);
        let result = read(src, pitch, size);
        context.Unmap(staging, 0);
        Ok(Some(result))
    }
}

impl WgcCapture {
    pub fn supported() -> bool {
        GraphicsCaptureSession::IsSupported().unwrap_or(false)
    }

    #[allow(dead_code)] // convenience constructor for manual benchmarks
    pub fn new(id: SourceId) -> Result<Self, String> {
        let (device, context) = create_device()?;
        Self::new_with_device(id, device, context)
    }

    pub fn new_with_device(
        id: SourceId,
        device: ID3D11Device,
        context: ID3D11DeviceContext,
    ) -> Result<Self, String> {
        // WinRT needs the thread in a COM apartment; "already initialized" is fine.
        let _ = unsafe {
            windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_MULTITHREADED,
            )
        };
        if !Self::supported() {
            return Err("Graphics Capture unsupported".into());
        }
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(|e| err("capture interop", e))?;
        let (item, window): (GraphicsCaptureItem, Option<HWND>) = unsafe {
            match id {
                SourceId::Monitor(m) => (
                    interop
                        .CreateForMonitor(HMONITOR(handle(m)))
                        .map_err(|e| err("capture screen", e))?,
                    None,
                ),
                SourceId::Window(w) => {
                    let hwnd = HWND(handle(w));
                    (
                        interop
                            .CreateForWindow(hwnd)
                            .map_err(|e| err("capture window", e))?,
                        Some(hwnd),
                    )
                }
            }
        };

        let dxgi: IDXGIDevice = device.cast().map_err(|e| err("DXGI device", e))?;
        let winrt_device: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
            .and_then(|i| i.cast())
            .map_err(|e| err("WinRT device", e))?;

        let size = item.Size().map_err(|e| err("capture size", e))?;
        let pool =
            Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt_device, FORMAT, BUFFERS, size)
                .map_err(|e| err("frame pool", e))?;
        let (tx, arrived) = sync_channel(1);
        let frame_events = Arc::new(AtomicU32::new(0));
        let event_counter = frame_events.clone();
        pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
            event_counter.fetch_add(1, Ordering::Relaxed);
            let _ = tx.try_send(());
            Ok(())
        }))
        .map_err(|e| err("frame event", e))?;
        let session = pool
            .CreateCaptureSession(&item)
            .map_err(|e| err("capture session", e))?;
        // The pointer is sent apart from the video, and the yellow border is
        // only a hint (Windows 11); both are optional.
        let _ = session.SetIsCursorCaptureEnabled(false);
        let _ = session.SetIsBorderRequired(false);
        session
            .StartCapture()
            .map_err(|e| err("start capture", e))?;

        Ok(Self {
            device,
            context,
            winrt_device,
            pool,
            session,
            arrived,
            frame_events,
            size,
            staging: [None, None],
            staging_size: (0, 0),
            pending: None,
            next_staging: 0,
            window,
            map_busy: 0,
            gpu_targets: [None, None, None],
            gpu_size: (0, 0),
            next_gpu: 0,
        })
    }

    /// Number of staging maps that were not ready since the previous read.
    pub fn take_map_busy(&mut self) -> u32 {
        std::mem::take(&mut self.map_busy)
    }

    /// Number of frames that reached the capture pool since the previous read.
    pub fn take_frame_events(&self) -> u32 {
        self.frame_events.swap(0, Ordering::Relaxed)
    }

    /// The newest picture, waiting up to `wait` for one. `Ok(None)` means nothing
    /// changed (or a window is minimized); `Err` means the source is gone.
    pub fn grab(&mut self, wait: Duration) -> Result<Option<(u32, u32, Vec<u8>)>, String> {
        if let Some(hwnd) = self.window {
            if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                return Err("window was closed".into());
            }
        }
        let deadline = Instant::now() + wait;
        loop {
            let mut newest: Option<Direct3D11CaptureFrame> = None;
            while let Ok(frame) = self.pool.TryGetNextFrame() {
                if let Some(old) = newest.replace(frame) {
                    let _ = old.Close();
                }
            }
            if let Some(frame) = newest {
                let result = self.read(&frame);
                let _ = frame.Close();
                return result;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return self.flush_pending();
            }
            match self.arrived.recv_timeout(left) {
                Ok(()) => {}
                Err(RecvTimeoutError::Timeout) => return self.flush_pending(),
                Err(RecvTimeoutError::Disconnected) => return Err("capture stopped".into()),
            }
        }
    }

    /// The newest frame as a GPU texture, with no CPU readback.
    pub fn grab_gpu(&mut self, wait: Duration) -> Result<Option<GpuFrame>, String> {
        if let Some(hwnd) = self.window {
            if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                return Err("window was closed".into());
            }
        }
        let deadline = Instant::now() + wait;
        loop {
            let mut newest: Option<Direct3D11CaptureFrame> = None;
            while let Ok(frame) = self.pool.TryGetNextFrame() {
                if let Some(old) = newest.replace(frame) {
                    let _ = old.Close();
                }
            }
            if let Some(frame) = newest {
                let result = self.read_gpu(&frame);
                let _ = frame.Close();
                return result;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            match self.arrived.recv_timeout(left) {
                Ok(()) => {}
                Err(RecvTimeoutError::Timeout) => return Ok(None),
                Err(RecvTimeoutError::Disconnected) => return Err("capture stopped".into()),
            }
        }
    }

    fn read_gpu(&mut self, frame: &Direct3D11CaptureFrame) -> Result<Option<GpuFrame>, String> {
        let content = frame.ContentSize().map_err(|e| err("frame size", e))?;
        if content.Width <= 0 || content.Height <= 0 {
            return Ok(None);
        }
        if content.Width != self.size.Width || content.Height != self.size.Height {
            self.size = content;
            self.pool
                .Recreate(&self.winrt_device, FORMAT, BUFFERS, content)
                .map_err(|e| err("resize frame pool", e))?;
            return Ok(None);
        }
        let surface = frame.Surface().map_err(|e| err("frame surface", e))?;
        let access: IDirect3DDxgiInterfaceAccess =
            surface.cast().map_err(|e| err("surface access", e))?;
        let texture: ID3D11Texture2D =
            unsafe { access.GetInterface() }.map_err(|e| err("frame texture", e))?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        let w = (content.Width as u32).min(desc.Width);
        let h = (content.Height as u32).min(desc.Height);
        if self.gpu_size != (desc.Width, desc.Height) || self.gpu_targets[0].is_none() {
            let mut sd = desc;
            sd.Usage = D3D11_USAGE_DEFAULT;
            sd.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32;
            sd.CPUAccessFlags = 0;
            sd.MiscFlags = 0;
            sd.MipLevels = 1;
            sd.ArraySize = 1;
            for slot in &mut self.gpu_targets {
                let mut target = None;
                unsafe { self.device.CreateTexture2D(&sd, None, Some(&mut target)) }
                    .map_err(|e| err("GPU target texture", e))?;
                *slot = Some(target.ok_or("no GPU target texture")?);
            }
            self.gpu_size = (desc.Width, desc.Height);
            self.next_gpu = 0;
        }
        let index = self.next_gpu;
        self.next_gpu = (self.next_gpu + 1) % self.gpu_targets.len();
        let target = self.gpu_targets[index]
            .clone()
            .ok_or("no GPU target texture")?;
        unsafe {
            self.context.CopyResource(&target, &texture);
            self.context.Flush();
        }
        Ok(Some(GpuFrame {
            texture: target,
            width: w,
            height: h,
        }))
    }

    /// Maps one staging texture and copies tightly packed BGRA rows.
    fn read_staging(
        &mut self,
        index: usize,
        pw: u32,
        ph: u32,
    ) -> Result<Option<(u32, u32, Vec<u8>)>, String> {
        let staging = self.staging[index].clone().ok_or("no staging texture")?;

        let pixels = map_staging_bgra(&self.context, &staging, (pw, ph), |src, pitch, _| {
            let row = pw as usize * 4;
            let mut bgra = vec![0u8; row * ph as usize];
            for (source, target) in src.chunks_exact(pitch).zip(bgra.chunks_exact_mut(row)) {
                target.copy_from_slice(&source[..row]);
            }
            bgra
        })?;
        if pixels.is_none() {
            self.map_busy = self.map_busy.saturating_add(1);
        }
        Ok(pixels.map(|pixels| (pw, ph, pixels)))
    }

    /// The copy queued by the last frame, when no newer frame came to push it out
    /// (a still screen would otherwise keep showing an older picture).
    fn flush_pending(&mut self) -> Result<Option<(u32, u32, Vec<u8>)>, String> {
        match self.pending {
            Some((index, w, h)) => {
                let picture = self.read_staging(index, w, h)?;
                // Retain a busy copy: a static desktop may never supply another
                // frame, so the next grab must retry this final picture.
                if picture.is_some() {
                    self.pending = None;
                }
                Ok(picture)
            }
            None => Ok(None),
        }
    }

    fn read(
        &mut self,
        frame: &Direct3D11CaptureFrame,
    ) -> Result<Option<(u32, u32, Vec<u8>)>, String> {
        let content = frame.ContentSize().map_err(|e| err("frame size", e))?;
        if content.Width <= 0 || content.Height <= 0 {
            return Ok(None);
        }
        if content.Width != self.size.Width || content.Height != self.size.Height {
            // The window was resized or the game changed resolution: new buffers,
            // and this frame is skipped since it was drawn for the old size.
            self.size = content;
            self.pool
                .Recreate(&self.winrt_device, FORMAT, BUFFERS, content)
                .map_err(|e| err("resize frame pool", e))?;
            return Ok(None);
        }
        let surface = frame.Surface().map_err(|e| err("frame surface", e))?;
        let access: IDirect3DDxgiInterfaceAccess =
            surface.cast().map_err(|e| err("surface access", e))?;
        let texture: ID3D11Texture2D =
            unsafe { access.GetInterface() }.map_err(|e| err("frame texture", e))?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        let w = (content.Width as u32).min(desc.Width);
        let h = (content.Height as u32).min(desc.Height);

        if self.staging_size != (desc.Width, desc.Height) || self.staging[0].is_none() {
            let mut sd = desc;
            sd.Usage = D3D11_USAGE_STAGING;
            sd.BindFlags = 0;
            sd.MiscFlags = 0;
            sd.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            sd.MipLevels = 1;
            sd.ArraySize = 1;
            for slot in &mut self.staging {
                let mut t = None;
                unsafe { self.device.CreateTexture2D(&sd, None, Some(&mut t)) }
                    .map_err(|e| err("staging texture", e))?;
                *slot = Some(t.ok_or("no staging texture")?);
            }
            self.staging_size = (desc.Width, desc.Height);
            self.pending = None;
        }
        // Queue the copy of this frame, then read the one queued last time.
        let write = self.next_staging;
        self.next_staging ^= 1;
        let target = self.staging[write].clone().ok_or("no staging texture")?;
        unsafe {
            self.context.CopyResource(&target, &texture);
            // Nonblocking Map does not submit queued copies for us. Submit now
            // so the last frame also completes when the desktop becomes static.
            self.context.Flush();
        }
        let previous = self.pending.replace((write, w, h));
        let Some((read, pw, ph)) = previous else {
            // First frame: nothing to show yet; the next grab returns this one.
            return Ok(None);
        };
        self.read_staging(read, pw, ph)
    }
}

impl Drop for WgcCapture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "needs a desktop session"]
    fn captures_primary_screen() {
        let monitor = xcap::Monitor::all()
            .unwrap()
            .into_iter()
            .find(|m| m.is_primary().unwrap_or(false))
            .unwrap();
        let mut cap = WgcCapture::new(SourceId::Monitor(monitor.id().unwrap())).unwrap();
        let mut got = None;
        for _ in 0..20 {
            if let Some(p) = cap.grab(Duration::from_millis(200)).unwrap() {
                got = Some(p);
                break;
            }
        }
        let (w, h, rgba) = got.expect("no frame");
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        assert!(
            rgba.as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[0] | p[1] | p[2] != 0),
            "all black"
        );
    }
}
