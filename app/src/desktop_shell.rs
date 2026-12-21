//! Window presence outside the app: the tray icon and its voice menu, the taskbar mention
//! badge, the thumbnail voice buttons, the attention flash, idle detection and sleep blocking.
//!
//! The decisions are plain functions so they can be tested everywhere; only `native` talks to
//! Windows. On Linux the tray is in `linux_desktop`; other platforms keep the previous behaviour.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// What the shell should show for this desktop session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShellState {
    pub connected: bool,
    pub muted: bool,
    pub deafened: bool,
    pub speaking: bool,
    /// Unread messages in destinations that may alert the person.
    pub unread: u32,
}

/// The tray icon variant, from the most to the least important state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TrayMood {
    Idle,
    Unread,
    Connected,
    Speaking,
    Muted,
    Deafened,
}

impl ShellState {
    pub fn mood(&self) -> TrayMood {
        match (self.connected, self.deafened, self.muted, self.speaking) {
            (true, true, _, _) => TrayMood::Deafened,
            (true, _, true, _) => TrayMood::Muted,
            (true, _, _, true) => TrayMood::Speaking,
            (true, _, _, _) => TrayMood::Connected,
            _ if self.unread > 0 => TrayMood::Unread,
            _ => TrayMood::Idle,
        }
    }

    pub fn tooltip(&self) -> String {
        let voice = match self.mood() {
            TrayMood::Deafened => Some("em voz, áudio desativado"),
            TrayMood::Muted => Some("em voz, microfone desativado"),
            TrayMood::Speaking | TrayMood::Connected => Some("em voz"),
            TrayMood::Unread | TrayMood::Idle => None,
        };
        let unread = match self.unread {
            0 => None,
            1 => Some("1 mensagem não lida".to_string()),
            n => Some(format!("{n} mensagens não lidas")),
        };
        match (voice, unread) {
            (None, None) => "Lanvox".into(),
            (Some(voice), None) => format!("Lanvox · {voice}"),
            (None, Some(unread)) => format!("Lanvox · {unread}"),
            (Some(voice), Some(unread)) => format!("Lanvox · {voice} · {unread}"),
        }
    }
}

/// Text of the taskbar badge; `None` hides it.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn badge_label(count: u32) -> Option<String> {
    match count {
        0 => None,
        1..=9 => Some(count.to_string()),
        _ => Some("9+".into()),
    }
}

/// How much of the computer must stay awake.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Wakefulness {
    #[default]
    Free,
    /// In a call: the computer must not sleep, the display may.
    System,
    /// Showing or presenting video: the display must stay on too.
    Display,
}

pub fn wakefulness(in_call: bool, video: bool) -> Wakefulness {
    if video {
        Wakefulness::Display
    } else if in_call {
        Wakefulness::System
    } else {
        Wakefulness::Free
    }
}

/// What automatic away should do now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AwayChange {
    None,
    GoAway,
    Return,
}

/// Switches an online person to away after a period without input, and back once input
/// resumes. A presence the person chose themselves is never overridden.
#[derive(Debug, Default)]
pub struct AutoAway {
    applied: bool,
}

impl AutoAway {
    pub fn step(
        &mut self,
        enabled: bool,
        threshold: Duration,
        idle: Duration,
        presence: crate::model::Presence,
    ) -> AwayChange {
        use crate::model::Presence;
        if self.applied {
            if presence != Presence::Away {
                // The person picked another presence meanwhile.
                self.applied = false;
                return AwayChange::None;
            }
            if !enabled || idle < threshold {
                self.applied = false;
                return AwayChange::Return;
            }
            return AwayChange::None;
        }
        if enabled && presence == Presence::Online && idle >= threshold {
            self.applied = true;
            return AwayChange::GoAway;
        }
        AwayChange::None
    }
}

static QUIT: AtomicBool = AtomicBool::new(false);

/// Closes the app for real, even when closing normally keeps it in the tray.
pub fn quit(ctx: &egui::Context) {
    QUIT.store(true, Ordering::SeqCst);
    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
}

pub fn quitting() -> bool {
    QUIT.load(Ordering::SeqCst)
}

/// Whether the platform has a tray to keep the app in.
pub const HAS_TRAY: bool = cfg!(windows);

/// Desktop shell state owned by the UI thread.
pub struct Shell {
    shown: Option<ShellState>,
    wake: Wakefulness,
    pub away: AutoAway,
    last_idle_check: Option<Instant>,
    #[cfg(windows)]
    native: native::Native,
}

impl Default for Shell {
    fn default() -> Self {
        Self {
            shown: None,
            wake: Wakefulness::Free,
            away: AutoAway::default(),
            last_idle_check: None,
            #[cfg(windows)]
            native: native::Native::default(),
        }
    }
}

impl Shell {
    /// Binds the main window. Safe to call every frame.
    pub fn attach(&mut self, frame: &eframe::Frame) {
        #[cfg(windows)]
        {
            use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(handle) = frame.window_handle() {
                if let RawWindowHandle::Win32(handle) = handle.as_raw() {
                    self.native.attach(handle.hwnd.get());
                }
            }
        }
        #[cfg(not(windows))]
        let _ = frame;
    }

    /// Shows `state` in the tray, the taskbar badge and the thumbnail buttons.
    pub fn show(&mut self, state: ShellState, badge: bool) {
        let state = ShellState {
            unread: if badge { state.unread } else { 0 },
            ..state
        };
        if self.shown == Some(state) {
            // A state the taskbar was not ready for is applied again, at most once a second.
            #[cfg(windows)]
            self.native.retry();
            return;
        }
        #[cfg(windows)]
        self.native.show(&state);
        #[cfg(target_os = "linux")]
        crate::linux_desktop::show_tray(&state);
        self.shown = Some(state);
    }

    /// Flashes the taskbar button until the window is focused.
    pub fn request_attention(&mut self) {
        #[cfg(windows)]
        self.native.flash();
    }

    pub fn keep_awake(&mut self, wake: Wakefulness) {
        if wake == self.wake {
            return;
        }
        self.wake = wake;
        #[cfg(windows)]
        native::keep_awake(wake);
    }

    /// Time since the last keyboard or mouse input anywhere on the system, checked at most
    /// every few seconds.
    pub fn idle_due(&mut self) -> Option<Duration> {
        let now = Instant::now();
        if self
            .last_idle_check
            .is_some_and(|at| now.duration_since(at) < Duration::from_secs(5))
        {
            return None;
        }
        self.last_idle_check = Some(now);
        system_idle()
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        if self.wake != Wakefulness::Free {
            #[cfg(windows)]
            native::keep_awake(Wakefulness::Free);
        }
    }
}

pub fn system_idle() -> Option<Duration> {
    #[cfg(windows)]
    return native::system_idle();
    #[cfg(not(windows))]
    None
}

/// Icon pictures shared by the Windows and Linux trays: straight-alpha RGBA rows.
#[cfg(target_os = "linux")]
pub use picture::tray_picture;

#[cfg(any(windows, target_os = "linux"))]
mod picture {
    use super::TrayMood;

    pub type Rgba = Vec<[u8; 4]>;

    pub const GREEN: [u8; 3] = [0x2F, 0xB3, 0x6B];
    pub const AMBER: [u8; 3] = [0xE8, 0xA3, 0x2B];
    pub const RED: [u8; 3] = [0xE0, 0x45, 0x4B];
    pub const WHITE: [u8; 3] = [0xFF, 0xFF, 0xFF];

    pub fn app_picture(size: i32) -> Rgba {
        static PICTURE: std::sync::OnceLock<Option<image::RgbaImage>> = std::sync::OnceLock::new();
        let Some(picture) = PICTURE.get_or_init(|| {
            image::load_from_memory(include_bytes!("../assets/icon.png"))
                .ok()
                .map(|image| image.to_rgba8())
        }) else {
            return vec![[0; 4]; (size * size) as usize];
        };
        image::imageops::resize(
            picture,
            size as u32,
            size as u32,
            image::imageops::FilterType::Lanczos3,
        )
        .pixels()
        .map(|pixel| pixel.0)
        .collect()
    }

    /// Paints `color` over `pixels` with `coverage`, keeping straight alpha.
    pub fn blend(pixel: &mut [u8; 4], color: [u8; 3], coverage: f32) {
        let a = coverage.clamp(0.0, 1.0);
        if a <= 0.0 {
            return;
        }
        let dst_a = pixel[3] as f32 / 255.0;
        let out_a = a + dst_a * (1.0 - a);
        for channel in 0..3 {
            let mixed = (color[channel] as f32 * a + pixel[channel] as f32 * dst_a * (1.0 - a))
                / out_a.max(f32::EPSILON);
            pixel[channel] = mixed.round().clamp(0.0, 255.0) as u8;
        }
        pixel[3] = (out_a * 255.0).round() as u8;
    }

    pub fn disc(pixels: &mut Rgba, size: i32, cx: f32, cy: f32, radius: f32, color: [u8; 3]) {
        for y in 0..size {
            for x in 0..size {
                let distance =
                    ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
                blend(
                    &mut pixels[(y * size + x) as usize],
                    color,
                    radius + 0.5 - distance,
                );
            }
        }
    }

    /// Clears a ring around a status dot so it stays legible on any icon.
    pub fn punch(pixels: &mut Rgba, size: i32, cx: f32, cy: f32, radius: f32) {
        for y in 0..size {
            for x in 0..size {
                let distance =
                    ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
                let keep = (distance - radius).clamp(0.0, 1.0);
                let pixel = &mut pixels[(y * size + x) as usize];
                pixel[3] = (pixel[3] as f32 * keep) as u8;
            }
        }
    }

    /// The app icon with the status dot of `mood`, `size` pixels square.
    pub fn tray_picture(mood: TrayMood, size: i32) -> Rgba {
        let mut pixels = app_picture(size);
        let s = size as f32;
        let (dot, color) = match mood {
            TrayMood::Idle => (None, GREEN),
            TrayMood::Unread => (Some((s * 0.78, s * 0.22)), RED),
            TrayMood::Connected => (Some((s * 0.75, s * 0.75)), GREEN),
            TrayMood::Speaking => (Some((s * 0.75, s * 0.75)), GREEN),
            TrayMood::Muted => (Some((s * 0.75, s * 0.75)), AMBER),
            TrayMood::Deafened => (Some((s * 0.75, s * 0.75)), RED),
        };
        if let Some((cx, cy)) = dot {
            let radius = s * 0.22;
            punch(&mut pixels, size, cx, cy, radius + s * 0.07);
            if mood == TrayMood::Speaking {
                disc(&mut pixels, size, cx, cy, radius + s * 0.05, WHITE);
            }
            disc(&mut pixels, size, cx, cy, radius, color);
        }
        pixels
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn status_dot_keeps_a_transparent_ring() {
            let size = 32;
            let mut pixels = vec![[255; 4]; size * size];
            let s = size as f32;
            punch(&mut pixels, size as i32, s * 0.75, s * 0.75, s * 0.29);
            disc(&mut pixels, size as i32, s * 0.75, s * 0.75, s * 0.22, RED);
            let ring = pixels[24 * size + 24 - (s * 0.26) as usize];
            assert!(ring[3] < 64, "ring alpha {}", ring[3]);
            let centre = pixels[24 * size + 24];
            assert_eq!(&centre[..3], &RED);
        }
    }
}

#[cfg(windows)]
mod native {
    use super::picture::{blend, disc, tray_picture, Rgba, RED, WHITE};
    use super::{ShellState, TrayMood, Wakefulness};
    use crate::notifications::{DesktopAction, TrayVoice};
    use std::time::{Duration, Instant};
    use windows::core::PCWSTR;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{
        ITaskbarList3, TaskbarList, THBF_DISMISSONCLICK, THBF_ENABLED, THBF_HIDDEN, THB_FLAGS,
        THB_ICON, THB_TOOLTIP, THUMBBUTTON,
    };
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    const SUBCLASS_ID: usize = 0x4C56_5348;
    const THBN_CLICKED: u32 = 0x1800;
    const BUTTON_MUTE: u32 = 1;
    const BUTTON_DEAFEN: u32 = 2;
    const BUTTON_LEAVE: u32 = 3;

    /// An icon the shell may still be drawing; destroyed only once replaced.
    struct Icon(HICON);
    impl Drop for Icon {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { DestroyIcon(self.0) };
            }
        }
    }

    #[derive(Default)]
    pub(super) struct Native {
        window: isize,
        taskbar: Option<ITaskbarList3>,
        buttons_added: bool,
        next_attempt: Option<Instant>,
        pending: Option<ShellState>,
        tray: Option<Icon>,
        overlay: Option<Icon>,
        button_icons: Vec<Icon>,
    }

    static TASKBAR_RECREATED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    impl Native {
        pub(super) fn attach(&mut self, window: isize) {
            if self.window == window || window == 0 {
                return;
            }
            self.window = window;
            self.buttons_added = false;
            unsafe {
                SetWindowSubclass(window as HWND, Some(subclass), SUBCLASS_ID, 0);
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                self.taskbar =
                    CoCreateInstance::<_, ITaskbarList3>(&TaskbarList, None, CLSCTX_INPROC_SERVER)
                        .ok()
                        .filter(|taskbar| taskbar.HrInit().is_ok());
            }
        }

        /// Applies a state that the taskbar refused earlier, or again after Explorer restarts.
        pub(super) fn retry(&mut self) {
            if TASKBAR_RECREATED.swap(false, std::sync::atomic::Ordering::SeqCst) {
                self.buttons_added = false;
                self.overlay = None;
                if self.pending.is_none() {
                    self.pending = Some(ShellState::default());
                }
            }
            let Some(state) = self.pending else { return };
            if self.next_attempt.is_some_and(|at| Instant::now() < at) {
                return;
            }
            self.show(&state);
        }

        /// Returns false when the taskbar is not ready yet; `retry` applies it later.
        pub(super) fn show(&mut self, state: &ShellState) -> bool {
            let mood = state.mood();
            if let Some(icon) = tray_icon(mood) {
                crate::notifications::set_tray(
                    icon.0 as isize,
                    &state.tooltip(),
                    TrayVoice {
                        connected: state.connected,
                        muted: state.muted || state.deafened,
                        deafened: state.deafened,
                    },
                );
                self.tray = Some(icon);
            }
            let ready = self.window != 0 && self.taskbar.is_some();
            let ok = ready && self.overlay(state.unread) && self.buttons(state);
            if ok {
                self.pending = None;
                self.next_attempt = None;
            } else {
                self.pending = Some(*state);
                self.next_attempt = Some(Instant::now() + Duration::from_secs(1));
            }
            ok
        }

        fn overlay(&mut self, unread: u32) -> bool {
            let (Some(taskbar), window) = (&self.taskbar, self.window) else {
                return false;
            };
            let window = windows::Win32::Foundation::HWND(window as *mut _);
            match super::badge_label(unread) {
                None => {
                    let ok = unsafe {
                        taskbar
                            .SetOverlayIcon(
                                window,
                                windows::Win32::UI::WindowsAndMessaging::HICON::default(),
                                PCWSTR::null(),
                            )
                            .is_ok()
                    };
                    if ok {
                        self.overlay = None;
                    }
                    ok
                }
                Some(label) => {
                    let Some(icon) = badge_icon(&label) else {
                        return true;
                    };
                    let description = wide(&format!("{label} não lidas"));
                    let ok = unsafe {
                        taskbar
                            .SetOverlayIcon(
                                window,
                                windows::Win32::UI::WindowsAndMessaging::HICON(icon.0),
                                PCWSTR(description.as_ptr()),
                            )
                            .is_ok()
                    };
                    if ok {
                        self.overlay = Some(icon);
                    }
                    ok
                }
            }
        }

        fn buttons(&mut self, state: &ShellState) -> bool {
            let Some(taskbar) = self.taskbar.clone() else {
                return false;
            };
            let muted = state.muted || state.deafened;
            let icons = [
                glyph_icon('\u{E720}', muted),
                glyph_icon('\u{E7F6}', state.deafened),
                glyph_icon('\u{E778}', false),
            ];
            let tips = [
                if muted {
                    "Ativar microfone"
                } else {
                    "Desativar microfone"
                },
                if state.deafened {
                    "Ativar áudio"
                } else {
                    "Desativar áudio"
                },
                "Sair da voz",
            ];
            let flags = if state.connected {
                THBF_ENABLED | THBF_DISMISSONCLICK
            } else {
                THBF_HIDDEN
            };
            let mut list = Vec::with_capacity(3);
            for (index, (icon, tip)) in icons.iter().zip(tips).enumerate() {
                let mut button = THUMBBUTTON {
                    dwMask: THB_ICON | THB_TOOLTIP | THB_FLAGS,
                    iId: index as u32 + 1,
                    hIcon: windows::Win32::UI::WindowsAndMessaging::HICON(
                        icon.as_ref().map_or(std::ptr::null_mut(), |icon| icon.0),
                    ),
                    dwFlags: flags,
                    ..Default::default()
                };
                let tip: Vec<u16> = tip.encode_utf16().take(259).collect();
                button.szTip[..tip.len()].copy_from_slice(&tip);
                list.push(button);
            }
            let window = windows::Win32::Foundation::HWND(self.window as *mut _);
            let ok = unsafe {
                if self.buttons_added {
                    taskbar.ThumbBarUpdateButtons(window, &list).is_ok()
                } else {
                    let added = taskbar.ThumbBarAddButtons(window, &list).is_ok();
                    self.buttons_added = added;
                    added
                }
            };
            if ok {
                self.button_icons = icons.into_iter().flatten().collect();
            }
            ok
        }

        pub(super) fn flash(&self) {
            if self.window == 0 {
                return;
            }
            let info = FLASHWINFO {
                cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
                hwnd: self.window as HWND,
                dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
                uCount: 3,
                dwTimeout: 0,
            };
            unsafe { FlashWindowEx(&info) };
        }
    }

    unsafe extern "system" fn subclass(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        if message == WM_COMMAND && ((wparam >> 16) & 0xFFFF) as u32 == THBN_CLICKED {
            let action = match (wparam & 0xFFFF) as u32 {
                BUTTON_MUTE => Some(DesktopAction::ToggleMute),
                BUTTON_DEAFEN => Some(DesktopAction::ToggleDeafen),
                BUTTON_LEAVE => Some(DesktopAction::LeaveVoice),
                _ => None,
            };
            if let Some(action) = action {
                crate::notifications::dispatch(action);
                return 0;
            }
        }
        if message == taskbar_button_created() {
            TASKBAR_RECREATED.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        unsafe { DefSubclassProc(window, message, wparam, lparam) }
    }

    fn taskbar_button_created() -> u32 {
        static MESSAGE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
        *MESSAGE.get_or_init(|| unsafe {
            RegisterWindowMessageW(wide("TaskbarButtonCreated").as_ptr())
        })
    }

    pub(super) fn keep_awake(wake: Wakefulness) {
        use windows_sys::Win32::System::Power::*;
        let flags = match wake {
            Wakefulness::Free => ES_CONTINUOUS,
            Wakefulness::System => ES_CONTINUOUS | ES_SYSTEM_REQUIRED,
            Wakefulness::Display => ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED,
        };
        unsafe { SetThreadExecutionState(flags) };
    }

    pub(super) fn system_idle() -> Option<Duration> {
        use windows_sys::Win32::System::SystemInformation::GetTickCount;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
        let mut info = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if unsafe { GetLastInputInfo(&mut info) } == 0 {
            return None;
        }
        let now = unsafe { GetTickCount() };
        Some(Duration::from_millis(now.wrapping_sub(info.dwTime) as u64))
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(Some(0)).collect()
    }

    // ----- icon drawing -----

    fn small_icon_size() -> i32 {
        unsafe { GetSystemMetrics(SM_CXSMICON) }.clamp(16, 64)
    }

    fn line(
        pixels: &mut Rgba,
        size: i32,
        from: (f32, f32),
        to: (f32, f32),
        width: f32,
        color: [u8; 3],
    ) {
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let length = (dx * dx + dy * dy).sqrt().max(f32::EPSILON);
        for y in 0..size {
            for x in 0..size {
                let (px, py) = (x as f32 + 0.5 - from.0, y as f32 + 0.5 - from.1);
                let t = ((px * dx + py * dy) / (length * length)).clamp(0.0, 1.0);
                let distance = ((px - t * dx).powi(2) + (py - t * dy).powi(2)).sqrt();
                blend(
                    &mut pixels[(y * size + x) as usize],
                    color,
                    width / 2.0 + 0.5 - distance,
                );
            }
        }
    }

    fn tray_icon(mood: TrayMood) -> Option<Icon> {
        let size = small_icon_size();
        create_icon(size, &tray_picture(mood, size))
    }

    fn badge_icon(label: &str) -> Option<Icon> {
        let size = small_icon_size();
        let s = size as f32;
        let mut pixels = vec![[0; 4]; (size * size) as usize];
        disc(&mut pixels, size, s / 2.0, s / 2.0, s / 2.0 - 0.5, RED);
        let height = if label.len() > 1 { s * 0.62 } else { s * 0.78 };
        let mask = text_mask(size, label, "Segoe UI", height as i32, FW_BOLD as i32)?;
        for (pixel, coverage) in pixels.iter_mut().zip(mask) {
            blend(pixel, WHITE, coverage as f32 / 255.0);
        }
        create_icon(size, &pixels)
    }

    /// A thumbnail button glyph; `off` adds the slash used for a disabled device.
    fn glyph_icon(glyph: char, off: bool) -> Option<Icon> {
        let size = small_icon_size();
        let s = size as f32;
        let mut pixels = vec![[0; 4]; (size * size) as usize];
        let text = glyph.to_string();
        let mask = text_mask(size, &text, "Segoe Fluent Icons", size, FW_NORMAL as i32)
            .or_else(|| text_mask(size, &text, "Segoe MDL2 Assets", size, FW_NORMAL as i32))?;
        for (pixel, coverage) in pixels.iter_mut().zip(mask) {
            blend(pixel, WHITE, coverage as f32 / 255.0);
        }
        if off {
            let from = (s * 0.12, s * 0.12);
            let to = (s * 0.88, s * 0.88);
            // A clear gap around the slash keeps it readable over the glyph.
            for y in 0..size {
                for x in 0..size {
                    let (px, py) = (x as f32 + 0.5 - from.0, y as f32 + 0.5 - from.1);
                    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
                    let t = ((px * dx + py * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
                    let distance = ((px - t * dx).powi(2) + (py - t * dy).powi(2)).sqrt();
                    let keep = (distance - s * 0.12).clamp(0.0, 1.0);
                    let pixel = &mut pixels[(y * size + x) as usize];
                    pixel[3] = (pixel[3] as f32 * keep) as u8;
                }
            }
            line(&mut pixels, size, from, to, (s * 0.09).max(1.5), RED);
        }
        create_icon(size, &pixels)
    }

    struct Dc(HDC);
    impl Drop for Dc {
        fn drop(&mut self) {
            unsafe { DeleteDC(self.0) };
        }
    }
    struct Object(HGDIOBJ);
    impl Drop for Object {
        fn drop(&mut self) {
            unsafe { DeleteObject(self.0) };
        }
    }

    fn bitmap_info(size: i32) -> BITMAPINFO {
        BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size,
                biHeight: -size,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..unsafe { std::mem::zeroed() }
            },
            ..unsafe { std::mem::zeroed() }
        }
    }

    /// Coverage of `text` drawn centred with grayscale antialiasing, one byte per pixel.
    fn text_mask(size: i32, text: &str, face: &str, height: i32, weight: i32) -> Option<Vec<u8>> {
        unsafe {
            let dc = Dc(CreateCompatibleDC(std::ptr::null_mut()));
            if dc.0.is_null() {
                return None;
            }
            let info = bitmap_info(size);
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(
                dc.0,
                &info,
                DIB_RGB_COLORS,
                &mut bits,
                std::ptr::null_mut(),
                0,
            );
            if bitmap.is_null() || bits.is_null() {
                return None;
            }
            let bitmap = Object(bitmap);
            let face_name = wide(face);
            let font = CreateFontW(
                -height,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                OUT_DEFAULT_PRECIS as u32,
                CLIP_DEFAULT_PRECIS as u32,
                ANTIALIASED_QUALITY as u32,
                (DEFAULT_PITCH | FF_DONTCARE) as u32,
                face_name.as_ptr(),
            );
            if font.is_null() {
                return None;
            }
            let font = Object(font);
            let previous_bitmap = SelectObject(dc.0, bitmap.0);
            let previous_font = SelectObject(dc.0, font.0);
            // A substituted face would draw the private-use glyph as an empty box.
            let mut actual = [0u16; 64];
            let length = GetTextFaceW(dc.0, actual.len() as i32, actual.as_mut_ptr());
            let actual = String::from_utf16_lossy(&actual[..(length.max(1) - 1) as usize]);
            let matches = actual.eq_ignore_ascii_case(face);
            if matches {
                SetBkMode(dc.0, TRANSPARENT as i32);
                SetTextColor(dc.0, 0x00FF_FFFF);
                let mut rect = windows_sys::Win32::Foundation::RECT {
                    left: 0,
                    top: 0,
                    right: size,
                    bottom: size,
                };
                let mut text: Vec<u16> = text.encode_utf16().collect();
                DrawTextW(
                    dc.0,
                    text.as_mut_ptr(),
                    text.len() as i32,
                    &mut rect,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                GdiFlush();
            }
            SelectObject(dc.0, previous_font);
            SelectObject(dc.0, previous_bitmap);
            if !matches {
                return None;
            }
            let pixels = std::slice::from_raw_parts(bits.cast::<[u8; 4]>(), (size * size) as usize);
            Some(pixels.iter().map(|p| p[0].max(p[1]).max(p[2])).collect())
        }
    }

    fn create_icon(size: i32, pixels: &Rgba) -> Option<Icon> {
        unsafe {
            let info = bitmap_info(size);
            let mut bits = std::ptr::null_mut();
            let color = CreateDIBSection(
                std::ptr::null_mut(),
                &info,
                DIB_RGB_COLORS,
                &mut bits,
                std::ptr::null_mut(),
                0,
            );
            if color.is_null() || bits.is_null() {
                return None;
            }
            let color = Object(color);
            let target = std::slice::from_raw_parts_mut(bits.cast::<[u8; 4]>(), pixels.len());
            for (out, [r, g, b, a]) in target.iter_mut().zip(pixels.iter().copied()) {
                *out = [b, g, r, a];
            }
            let stride = ((size + 15) / 16 * 2) as usize;
            let zeros = vec![0u8; stride * size as usize];
            let mask = CreateBitmap(size, size, 1, 1, zeros.as_ptr().cast());
            if mask.is_null() {
                return None;
            }
            let mask = Object(mask);
            let icon = ICONINFO {
                fIcon: 1,
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: mask.0,
                hbmColor: color.0,
            };
            let handle = CreateIconIndirect(&icon);
            (!handle.is_null()).then_some(Icon(handle))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn every_shell_icon_can_be_drawn() {
            for mood in [
                TrayMood::Idle,
                TrayMood::Unread,
                TrayMood::Connected,
                TrayMood::Speaking,
                TrayMood::Muted,
                TrayMood::Deafened,
            ] {
                assert!(tray_icon(mood).is_some(), "{mood:?}");
            }
            assert!(badge_icon("3").is_some());
            assert!(badge_icon("9+").is_some());
            for glyph in ['\u{E720}', '\u{E7F6}', '\u{E778}'] {
                assert!(glyph_icon(glyph, true).is_some(), "{glyph:?}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Presence;

    #[test]
    fn tray_mood_prefers_voice_problems_over_unread() {
        let mut state = ShellState {
            unread: 4,
            ..Default::default()
        };
        assert_eq!(state.mood(), TrayMood::Unread);
        state.connected = true;
        assert_eq!(state.mood(), TrayMood::Connected);
        state.speaking = true;
        assert_eq!(state.mood(), TrayMood::Speaking);
        state.muted = true;
        assert_eq!(state.mood(), TrayMood::Muted);
        state.deafened = true;
        assert_eq!(state.mood(), TrayMood::Deafened);
        state.connected = false;
        assert_eq!(state.mood(), TrayMood::Unread, "voice flags need a call");
    }

    #[test]
    fn tooltip_names_voice_and_unread() {
        assert_eq!(ShellState::default().tooltip(), "Lanvox");
        let state = ShellState {
            connected: true,
            muted: true,
            unread: 1,
            ..Default::default()
        };
        assert_eq!(
            state.tooltip(),
            "Lanvox · em voz, microfone desativado · 1 mensagem não lida"
        );
    }

    #[test]
    fn badge_caps_at_nine() {
        assert_eq!(badge_label(0), None);
        assert_eq!(badge_label(7).as_deref(), Some("7"));
        assert_eq!(badge_label(12).as_deref(), Some("9+"));
    }

    #[test]
    fn video_keeps_the_display_on() {
        assert_eq!(wakefulness(false, false), Wakefulness::Free);
        assert_eq!(wakefulness(true, false), Wakefulness::System);
        assert_eq!(wakefulness(true, true), Wakefulness::Display);
        assert_eq!(wakefulness(false, true), Wakefulness::Display);
    }

    #[test]
    fn auto_away_returns_only_from_its_own_change() {
        let limit = Duration::from_secs(600);
        let mut away = AutoAway::default();
        let short = Duration::from_secs(30);
        let long = Duration::from_secs(900);
        assert_eq!(
            away.step(true, limit, short, Presence::Online),
            AwayChange::None
        );
        assert_eq!(
            away.step(true, limit, long, Presence::Online),
            AwayChange::GoAway
        );
        assert_eq!(
            away.step(true, limit, long, Presence::Away),
            AwayChange::None
        );
        assert_eq!(
            away.step(true, limit, short, Presence::Away),
            AwayChange::Return
        );
        // A presence chosen by the person is never replaced.
        assert_eq!(
            away.step(true, limit, long, Presence::DoNotDisturb),
            AwayChange::None
        );
        assert_eq!(
            away.step(true, limit, long, Presence::Away),
            AwayChange::None
        );
        // Picking another presence while away cancels the automatic return.
        assert_eq!(
            away.step(true, limit, long, Presence::Online),
            AwayChange::GoAway
        );
        assert_eq!(
            away.step(true, limit, long, Presence::Invisible),
            AwayChange::None
        );
        assert_eq!(
            away.step(true, limit, short, Presence::Invisible),
            AwayChange::None
        );
        // Turning the option off restores the presence it changed.
        assert_eq!(
            away.step(true, limit, long, Presence::Online),
            AwayChange::GoAway
        );
        assert_eq!(
            away.step(false, limit, long, Presence::Away),
            AwayChange::Return
        );
    }
}
