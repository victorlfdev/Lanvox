//! H.264 on Linux GPUs through Vulkan Video (`gpu-video`), in both directions. Colours
//! are converted by shaders: on the CPU that costs as much as the codec itself. Drivers
//! without H.264 (including Mesa built without the patented codecs) fail in [`gpu`] or
//! when the codec is created, and OpenH264 takes over.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::os::fd::{BorrowedFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use gpu_video::parameters::{
    DecoderParameters, EncoderParametersH264, ProfileH264, RateControl, VideoDeviceDescriptor,
    VideoParameters,
};
use gpu_video::{
    EncodedInputChunk, InputFrame, VideoAdapterExt, VideoDevice, VideoDeviceExt, VideoTexture,
    WgpuTexturesDecoderH264, WgpuTexturesEncoderH264,
};
use parking_lot::Mutex;

use super::codec::PixelFormat;

/// Same ceiling as the software encoder. It also keeps full pictures under
/// [`MAX_FRAME`] with ordinary content.
const MAX_BPS: u32 = 40_000_000;
/// Largest encoded picture the protocol accepts.
const MAX_FRAME: usize = 2 * 1024 * 1024;

/// The encoding device, shared by the screen and the camera. Separate from the window's,
/// which is OpenGL.
struct Gpu {
    name: String,
    device: wgpu::Device,
    queue: wgpu::Queue,
    video: VideoDevice,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    luma: wgpu::RenderPipeline,
    chroma: wgpu::RenderPipeline,
    decoded_layout: wgpu::BindGroupLayout,
    decoded: wgpu::RenderPipeline,
    copy: wgpu::RenderPipeline,
    /// Memory layouts in which this GPU reads other programs' pictures; may be empty.
    modifiers: Vec<u64>,
    /// wgpu reports errors apart from the calls that caused them, and panics by default.
    failed: Arc<AtomicBool>,
}

fn gpu() -> Result<&'static Gpu, String> {
    static GPU: OnceLock<Result<Gpu, String>> = OnceLock::new();
    GPU.get_or_init(Gpu::open).as_ref().map_err(Clone::clone)
}

/// Opens the device ahead of the first picture: some drivers take seconds.
pub fn prepare() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("video-gpu".into())
        .spawn(|| {
            // The library's own threads are created here and inherit this.
            super::sched::video_thread();
            if let Err(error) = gpu() {
                eprintln!("H.264 por GPU indisponível: {error}");
            }
        });
}

impl Gpu {
    fn open() -> Result<Self, String> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN))
            .into_iter()
            .filter_map(|adapter| {
                let info = adapter.video_adapter_info()?;
                let score = u8::from(info.supports_encoding) * 2 + u8::from(info.supports_decoding);
                (score > 0).then_some((score, adapter))
            })
            // The first of the most capable: the system lists its preferred GPU first.
            .reduce(|best, other| if other.0 > best.0 { other } else { best })
            .ok_or("nenhuma GPU processa vídeo H.264 por Vulkan")?
            .1;
        let (device, queue) = adapter
            .request_device_with_video_support(&VideoDeviceDescriptor {
                wgpu_features: adapter.features() & wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF,
                ..Default::default()
            })
            .map_err(|error| format!("dispositivo Vulkan Video: {error}"))?;
        let modifiers = importable_modifiers(&adapter);
        let failed = Arc::new(AtomicBool::new(false));
        let flag = failed.clone();
        device.on_uncaptured_error(Arc::new(move |error| {
            if !flag.swap(true, Ordering::Relaxed) {
                eprintln!("Erro da GPU de vídeo: {error}");
            }
        }));
        let video = device
            .video()
            .map_err(|error| format!("dispositivo Vulkan Video: {error}"))?;

        let texture = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let filtering = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let bindings = |entries: &[wgpu::BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: None,
                entries,
            })
        };
        let layout = bindings(&[texture(0), filtering(1)]);
        let decoded_layout = bindings(&[texture(0), texture(1), filtering(2)]);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let shader = device.create_shader_module(wgpu::include_wgsl!("nv12.wgsl"));
        let decoded_shader = device.create_shader_module(wgpu::include_wgsl!("rgba.wgsl"));
        let pipeline = |layout: &wgpu::BindGroupLayout,
                        shader: &wgpu::ShaderModule,
                        entry: &str,
                        format: wgpu::TextureFormat| {
            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: &[Some(layout)],
                immediate_size: 0,
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: None,
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: shader,
                    entry_point: Some("corner"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: shader,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(format.into())],
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let luma = pipeline(&layout, &shader, "luma", wgpu::TextureFormat::R8Unorm);
        let chroma = pipeline(&layout, &shader, "chroma", wgpu::TextureFormat::Rg8Unorm);
        let copy = pipeline(&layout, &shader, "copy", wgpu::TextureFormat::Rgba8Unorm);
        let decoded = pipeline(
            &decoded_layout,
            &decoded_shader,
            "picture",
            wgpu::TextureFormat::Rgba8Unorm,
        );
        Ok(Self {
            name: format!("Vulkan Video ({})", adapter.get_info().name),
            device,
            queue,
            video,
            layout,
            sampler,
            luma,
            chroma,
            decoded_layout,
            decoded,
            copy,
            modifiers,
            failed,
        })
    }

    fn check(&self) -> Result<(), String> {
        if self.failed.load(Ordering::Relaxed) {
            return Err("a GPU de vídeo falhou".into());
        }
        Ok(())
    }

    fn bind_picture(&self, texture: &wgpu::Texture) -> wgpu::BindGroup {
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(
                        &texture.create_view(&Default::default()),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        })
    }

    fn wait(&self, submission: wgpu::SubmissionIndex) -> Result<(), String> {
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(Duration::from_secs(1)),
            })
            .map_err(|error| format!("espera da GPU de vídeo: {error}"))?;
        self.check()
    }

    /// Records the conversion of `source` into `target`.
    fn convert(
        &self,
        commands: &mut wgpu::CommandEncoder,
        source: &wgpu::BindGroup,
        target: &VideoTexture,
    ) {
        for (pipeline, plane) in [
            (&self.luma, target.y_plane()),
            (&self.chroma, target.uv_plane()),
        ] {
            let view =
                plane.create_view_with_usage(None, Some(wgpu::TextureUsages::RENDER_ATTACHMENT));
            draw(commands, pipeline, source, &view);
        }
    }
}

/// The single-plane layouts of a BGRA picture that `adapter` can sample and copy.
fn importable_modifiers(adapter: &wgpu::Adapter) -> Vec<u64> {
    use ash::vk;
    if !adapter
        .features()
        .contains(wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF)
    {
        return Vec::new();
    }
    // SAFETY: the adapter outlives these calls, which only read its properties.
    let Some(hal) = (unsafe { adapter.as_hal::<wgpu::hal::vulkan::Api>() }) else {
        return Vec::new();
    };
    let instance = hal.shared_instance().raw_instance();
    let query = |found: &mut vk::DrmFormatModifierPropertiesListEXT<'_>| {
        let mut properties = vk::FormatProperties2::default().push_next(found);
        // SAFETY: as above; the output structures live through the call.
        unsafe {
            instance.get_physical_device_format_properties2(
                hal.raw_physical_device(),
                vk::Format::B8G8R8A8_UNORM,
                &mut properties,
            );
        }
    };
    let mut count = vk::DrmFormatModifierPropertiesListEXT::default();
    query(&mut count);
    let mut layouts = vec![
        vk::DrmFormatModifierPropertiesEXT::default();
        count.drm_format_modifier_count as usize
    ];
    let mut list = vk::DrmFormatModifierPropertiesListEXT::default()
        .drm_format_modifier_properties(&mut layouts);
    query(&mut list);
    let needed = vk::FormatFeatureFlags::SAMPLED_IMAGE | vk::FormatFeatureFlags::TRANSFER_SRC;
    layouts
        .iter()
        .filter(|layout| {
            layout.drm_format_modifier_plane_count == 1
                && layout.drm_format_modifier_tiling_features.contains(needed)
        })
        .map(|layout| layout.drm_format_modifier)
        .collect()
}

/// Covers `target` with the output of `pipeline`.
fn draw(
    commands: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::RenderPipeline,
    source: &wgpu::BindGroup,
    target: &wgpu::TextureView,
) {
    let mut pass = commands.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: None,
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: target,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    pass.set_bind_group(0, source, &[]);
    pass.set_pipeline(pipeline);
    pass.draw(0..3, 0..1);
}

struct Captured {
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

/// A captured picture that never left the GPU.
#[derive(Clone)]
pub struct GpuPicture {
    pub width: u32,
    pub height: u32,
    captured: Arc<Captured>,
}

/// A picture in another program's GPU memory. The descriptor stays the caller's.
pub struct DmaBuf {
    pub fd: RawFd,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub offset: u32,
    pub modifier: u64,
}

/// Takes pictures the compositor left in GPU memory. They are copied within the GPU, so
/// that the compositor gets its buffer back at once however slow the encoder is.
pub struct Importer {
    gpu: &'static Gpu,
    /// By descriptor, which is unique while the compositor keeps its buffers.
    buffers: HashMap<RawFd, wgpu::Texture>,
    size: (u32, u32),
    pool: Vec<Arc<Captured>>,
}

impl Importer {
    /// `None` if this GPU cannot take the compositor's pictures or encode them.
    pub fn new() -> Option<Self> {
        if crate::branding::env_flag("LANVOX_CPU_CAPTURE")
            || crate::branding::env_flag("LANVOX_H264_SOFTWARE")
        {
            return None;
        }
        let gpu = gpu().ok()?;
        gpu.check().ok()?;
        (!gpu.modifiers.is_empty()).then(|| Self {
            gpu,
            buffers: HashMap::new(),
            size: (0, 0),
            pool: Vec::new(),
        })
    }

    pub fn modifiers(&self) -> &[u64] {
        &self.gpu.modifiers
    }

    /// The compositor replaced its buffers: descriptors may be reused for others.
    pub fn forget(&mut self) {
        self.buffers.clear();
    }

    fn import(&self, source: &DmaBuf) -> Result<wgpu::Texture, String> {
        let (size, format) = (
            wgpu::Extent3d {
                width: source.width,
                height: source.height,
                depth_or_array_layers: 1,
            },
            wgpu::TextureFormat::Bgra8Unorm,
        );
        // SAFETY: the caller got the descriptor from the compositor's live buffer; the
        // duplicate keeps the memory alive for as long as the texture.
        let fd = unsafe { BorrowedFd::borrow_raw(source.fd) }
            .try_clone_to_owned()
            .map_err(|error| error.to_string())?;
        // SAFETY: the layout values are the ones the compositor sent with this buffer, and
        // both descriptions of the texture agree.
        unsafe {
            let device = self
                .gpu
                .device
                .as_hal::<wgpu::hal::vulkan::Api>()
                .ok_or("dispositivo sem Vulkan")?;
            let texture = device
                .texture_from_dmabuf_fd(
                    fd,
                    &wgpu::hal::TextureDescriptor {
                        label: None,
                        size,
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format,
                        usage: wgpu::TextureUses::COPY_SRC,
                        memory_flags: wgpu::hal::MemoryFlags::empty(),
                        view_formats: Vec::new(),
                    },
                    source.modifier,
                    source.stride.into(),
                    source.offset.into(),
                )
                .map_err(|error| format!("importação da tela pela GPU: {error}"))?;
            drop(device);
            Ok(self
                .gpu
                .device
                .create_texture_from_hal::<wgpu::hal::vulkan::Api>(
                    texture,
                    &wgpu::TextureDescriptor {
                        label: None,
                        size,
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format,
                        usage: wgpu::TextureUsages::COPY_SRC,
                        view_formats: &[],
                    },
                    wgpu::TextureUses::COPY_SRC,
                ))
        }
    }

    /// A copy of `source`, finished when this returns. `None` if the compositor is still
    /// drawing it after a long wait.
    pub fn take(&mut self, source: &DmaBuf) -> Result<Option<GpuPicture>, String> {
        self.gpu.check()?;
        if source.width == 0 || source.height == 0 {
            return Err("tela sem dimensões".into());
        }
        let mut drawing = libc::pollfd {
            fd: source.fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid entry. A DMA-BUF is readable once writes to it have finished.
        if unsafe { libc::poll(&mut drawing, 1, 50) } == 0 {
            return Ok(None);
        }
        if self.size != (source.width, source.height) {
            self.size = (source.width, source.height);
            self.buffers.clear();
            self.pool.clear();
        }
        if !self.buffers.contains_key(&source.fd) {
            let texture = self.import(source)?;
            self.buffers.insert(source.fd, texture);
        }
        let texture = &self.buffers[&source.fd];
        let free = self
            .pool
            .iter()
            .find(|captured| Arc::strong_count(captured) == 1);
        let captured = match free {
            Some(captured) => captured.clone(),
            None => {
                let texture = self.gpu.device.create_texture(&wgpu::TextureDescriptor {
                    label: None,
                    size: texture.size(),
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Bgra8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                });
                let captured = Arc::new(Captured {
                    bind_group: self.gpu.bind_picture(&texture),
                    texture,
                });
                self.pool.push(captured.clone());
                captured
            }
        };
        let mut commands = self.gpu.device.create_command_encoder(&Default::default());
        commands.copy_texture_to_texture(
            texture.as_image_copy(),
            captured.texture.as_image_copy(),
            texture.size(),
        );
        let submission = self.gpu.queue.submit([commands.finish()]);
        self.gpu.wait(submission)?;
        Ok(Some(GpuPicture {
            width: source.width,
            height: source.height,
            captured,
        }))
    }
}

/// Brings pictures back from the GPU as RGBA.
struct Readback {
    picture: wgpu::Texture,
    buffer: wgpu::Buffer,
    /// Bytes per row in `buffer`, which has an alignment.
    stride: u32,
}

impl Readback {
    fn new(gpu: &Gpu, width: u32, height: u32) -> Self {
        let picture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let stride = (width * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(stride) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Self {
            picture,
            buffer,
            stride,
        }
    }

    /// Draws `source` with `pipeline` at this size and waits for the result.
    fn read(
        &self,
        gpu: &Gpu,
        pipeline: &wgpu::RenderPipeline,
        source: &wgpu::BindGroup,
    ) -> Result<Vec<u8>, String> {
        let mut commands = gpu.device.create_command_encoder(&Default::default());
        let target = self.picture.create_view(&Default::default());
        draw(&mut commands, pipeline, source, &target);
        commands.copy_texture_to_buffer(
            self.picture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &self.buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.stride),
                    rows_per_image: None,
                },
            },
            self.picture.size(),
        );
        let submission = gpu.queue.submit([commands.finish()]);
        let slice = self.buffer.slice(..);
        let (done, mapped) = std::sync::mpsc::sync_channel(1);
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = done.send(result.is_ok());
        });
        gpu.wait(submission)?;
        // Any thread waiting for the GPU may be the one that runs the callback above, so it
        // can still be on its way when this thread's own wait is over.
        if mapped.recv_timeout(Duration::from_secs(1)) != Ok(true) {
            return Err("a GPU não devolveu a imagem".into());
        }
        let row = self.picture.width() as usize * 4;
        let mut rgba = Vec::with_capacity(row * self.picture.height() as usize);
        {
            let bytes = slice
                .get_mapped_range()
                .map_err(|error| format!("leitura da GPU de vídeo: {error}"))?;
            for line in bytes.chunks_exact(self.stride as usize) {
                rgba.extend_from_slice(&line[..row]);
            }
        }
        self.buffer.unmap();
        Ok(rgba)
    }
}

/// Reads captured pictures back at any size, keeping the memory for the last size.
#[derive(Default)]
pub struct PictureReader(Option<Readback>);

impl PictureReader {
    pub fn read(
        &mut self,
        picture: &GpuPicture,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, String> {
        let gpu = gpu()?;
        gpu.check()?;
        if width == 0 || height == 0 {
            return Err("tela sem dimensões".into());
        }
        if self
            .0
            .as_ref()
            .is_some_and(|kept| (kept.picture.width(), kept.picture.height()) != (width, height))
        {
            self.0 = None;
        }
        let rgba = self
            .0
            .get_or_insert_with(|| Readback::new(gpu, width, height))
            .read(gpu, &gpu.copy, &picture.captured.bind_group);
        if rgba.is_err() {
            // Its memory may still be in use, and using it again would be an error.
            self.0 = None;
        }
        rgba
    }
}

/// Texture the captured picture is uploaded to.
struct Upload {
    format: PixelFormat,
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

/// H.264 data and whether it is a key picture.
type Encoded = (Vec<u8>, bool);

pub struct VulkanEncoder {
    gpu: &'static Gpu,
    encoder: WgpuTexturesEncoderH264,
    ready: Arc<Mutex<Vec<Encoded>>>,
    upload: Option<Upload>,
    width: u32,
    height: u32,
    bitrate: u32,
    /// Halvings applied after a picture that was too large to send.
    reduction: u32,
    force_next: bool,
}

fn rate_control(bitrate: u32) -> RateControl {
    let average_bitrate = u64::from(bitrate);
    RateControl::VariableBitrate {
        average_bitrate,
        max_bitrate: average_bitrate * 120 / 100,
        virtual_buffer_size: Duration::from_millis(500),
    }
}

impl VulkanEncoder {
    pub fn new(width: u32, height: u32, fps: u32, bitrate: u32) -> Result<Self, String> {
        if width < 2 || height < 2 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err("dimensões inválidas para o encoder Vulkan".into());
        }
        let gpu = gpu()?;
        gpu.check()?;
        let bitrate = bitrate.min(MAX_BPS);
        let fps = fps.max(1);
        let mut output_parameters = gpu
            .video
            .encoder_output_parameters_h264_low_latency(rate_control(bitrate))
            .map_err(|error| format!("parâmetros H.264 Vulkan: {error}"))?;
        // Keep the bitstream inside the receiver's bounded Baseline validator.
        output_parameters.profile = ProfileH264::Baseline;
        output_parameters.max_references = NonZeroU32::new(1);
        // The sender asks for full pictures itself; the driver's default is one per second.
        output_parameters.idr_period = NonZeroU32::new(fps * 10);
        let parameters = EncoderParametersH264 {
            output_parameters,
            input_parameters: VideoParameters {
                width: NonZeroU32::new(width).ok_or("largura inválida")?,
                height: NonZeroU32::new(height).ok_or("altura inválida")?,
                target_framerate: fps.into(),
            },
            max_in_flight_submissions: None,
        };
        let ready = Arc::new(Mutex::new(Vec::new()));
        let sink = ready.clone();
        let encoder = gpu
            .video
            .create_wgpu_textures_encoder_h264(&gpu.queue, parameters, move |chunk| {
                sink.lock().push((chunk.data, chunk.is_keyframe));
            })
            .map_err(|error| format!("encoder H.264 Vulkan: {error}"))?;
        Ok(Self {
            gpu,
            encoder,
            ready,
            upload: None,
            width,
            height,
            bitrate,
            reduction: 0,
            force_next: false,
        })
    }

    pub fn name(&self) -> &str {
        &self.gpu.name
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Applies from the next picture on, without a new key picture.
    pub fn set_bitrate(&mut self, bitrate: u32) {
        let bitrate = bitrate.min(MAX_BPS);
        if bitrate != self.bitrate {
            self.bitrate = bitrate;
            self.reduction = 0;
            self.encoder.set_rate_control(rate_control(bitrate));
        }
    }

    fn upload(&mut self, pixels: &[u8], format: PixelFormat) -> &Upload {
        let gpu = self.gpu;
        let size = wgpu::Extent3d {
            width: self.width,
            height: self.height,
            depth_or_array_layers: 1,
        };
        if self
            .upload
            .as_ref()
            .is_some_and(|upload| upload.format != format)
        {
            self.upload = None;
        }
        let upload = self.upload.get_or_insert_with(|| {
            let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: match format {
                    PixelFormat::Rgba => wgpu::TextureFormat::Rgba8Unorm,
                    PixelFormat::Bgra => wgpu::TextureFormat::Bgra8Unorm,
                },
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let bind_group = gpu.bind_picture(&texture);
            Upload {
                format,
                texture,
                bind_group,
            }
        });
        gpu.queue.write_texture(
            upload.texture.as_image_copy(),
            pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(self.width * 4),
                rows_per_image: None,
            },
            size,
        );
        upload
    }

    /// Encodes one picture and waits for it (a few milliseconds, off the CPU): a picture
    /// left inside the encoder would only reach viewers when the screen changes again.
    pub fn encode(
        &mut self,
        pixels: &[u8],
        format: PixelFormat,
        force: bool,
    ) -> Result<Option<Encoded>, String> {
        if pixels.len() != self.width as usize * self.height as usize * 4 {
            return Err("tamanho de quadro inesperado para o encoder Vulkan".into());
        }
        let source = self.upload(pixels, format).bind_group.clone();
        self.encode_source(&source, force)
    }

    /// Like [`Self::encode`], for a picture already on the GPU, scaled to this size.
    pub fn encode_picture(
        &mut self,
        picture: &GpuPicture,
        force: bool,
    ) -> Result<Option<Encoded>, String> {
        self.encode_source(&picture.captured.bind_group, force)
    }

    fn encode_source(
        &mut self,
        source: &wgpu::BindGroup,
        force: bool,
    ) -> Result<Option<Encoded>, String> {
        let gpu = self.gpu;
        let fail = |error: gpu_video::VideoEncoderError| format!("encode Vulkan Video: {error}");
        let target = self.encoder.input_texture().map_err(fail)?;
        let mut commands = gpu.device.create_command_encoder(&Default::default());
        gpu.convert(&mut commands, source, target.texture());
        gpu.queue.submit([commands.finish()]);
        let force = std::mem::take(&mut self.force_next) || force;
        self.encoder
            .encode(
                InputFrame {
                    data: target,
                    pts: None,
                },
                force,
            )
            .and_then(|()| self.encoder.flush())
            .map_err(fail)?;
        // Releases the staging memory of finished uploads.
        let _ = gpu.device.poll(wgpu::PollType::Poll);
        gpu.check()?;
        let Some((data, keyframe)) = self.ready.lock().pop() else {
            return Err("a GPU não devolveu o quadro codificado".into());
        };
        if data.len() > MAX_FRAME {
            // Following pictures refer to this one, so start over from a smaller key picture.
            if self.reduction >= 3 {
                return Err("quadros acima do limite do protocolo".into());
            }
            self.reduction += 1;
            self.force_next = true;
            self.encoder
                .set_rate_control(rate_control(self.bitrate >> self.reduction));
            return Ok(None);
        }
        Ok(Some((data, keyframe)))
    }
}

/// Decodes on the GPU and hands the picture back as RGBA, which is what the window
/// (OpenGL) and the picture store take.
pub struct VulkanDecoder {
    gpu: &'static Gpu,
    decoder: WgpuTexturesDecoderH264,
    ready: Arc<Mutex<Vec<VideoTexture>>>,
    readback: Readback,
    width: u32,
    height: u32,
}

impl VulkanDecoder {
    pub fn new(width: u32, height: u32) -> Result<Self, String> {
        let gpu = gpu()?;
        gpu.check()?;
        let limit = gpu.device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > limit || height > limit {
            return Err("dimensões inválidas para o decoder Vulkan".into());
        }
        let ready = Arc::new(Mutex::new(Vec::new()));
        let sink = ready.clone();
        let decoder = gpu
            .video
            .create_wgpu_textures_decoder_h264(
                &gpu.queue,
                DecoderParameters::default(),
                move |frame| sink.lock().push(frame.data),
            )
            .map_err(|error| format!("decoder H.264 Vulkan: {error}"))?;
        Ok(Self {
            gpu,
            decoder,
            ready,
            readback: Readback::new(gpu, width, height),
            width,
            height,
        })
    }

    pub fn name(&self) -> &str {
        &self.gpu.name
    }

    /// Decodes one complete picture and waits for it.
    pub fn decode(&mut self, data: &[u8]) -> Result<Option<Vec<u8>>, String> {
        let fail = |error: gpu_video::VideoDecoderError| format!("decode Vulkan Video: {error}");
        let gpu = self.gpu;
        self.ready.lock().clear();
        self.decoder
            .decode(EncodedInputChunk { data, pts: None })
            .and_then(|()| self.decoder.flush())
            .map_err(fail)?;
        gpu.check()?;
        let Some(frame) = self.ready.lock().pop() else {
            return Ok(None);
        };
        if (frame.width(), frame.height()) != (self.width, self.height) {
            return Err("Dimensões decodificadas não correspondem ao quadro".into());
        }
        let view = |plane: gpu_video::VideoTexturePlane<'_>| {
            plane.create_view_with_usage(None, Some(wgpu::TextureUsages::TEXTURE_BINDING))
        };
        let source = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &gpu.decoded_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view(frame.y_plane())),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&view(frame.uv_plane())),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&gpu.sampler),
                },
            ],
        });
        self.readback.read(gpu, &gpu.decoded, &source).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::temporal::TemporalDecoder;
    use crate::protocol::EncodedVideoFrame;

    const W: u32 = 640;
    const H: u32 = 360;

    fn encoder(bitrate: u32) -> Option<VulkanEncoder> {
        match VulkanEncoder::new(W, H, 30, bitrate) {
            Ok(encoder) => Some(encoder),
            Err(error) => {
                eprintln!("Vulkan Video indisponível: {error}");
                None
            }
        }
    }

    /// Four flat colour quadrants, in RGB, that a wrong channel order, matrix or plane
    /// layout would change, and a bar that moves.
    const COLORS: [[u8; 3]; 4] = [[200, 40, 40], [40, 180, 60], [50, 60, 210], [190, 190, 190]];
    fn picture(step: u32, format: PixelFormat) -> Vec<u8> {
        let mut out = Vec::with_capacity((W * H * 4) as usize);
        for y in 0..H {
            for x in 0..W {
                let mut rgb = COLORS[(usize::from(y >= H / 2)) * 2 + usize::from(x >= W / 2)];
                if (x + W - step * 4) % W < 8 {
                    rgb = [255; 3];
                }
                if format == PixelFormat::Bgra {
                    rgb.reverse();
                }
                out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 0]);
            }
        }
        out
    }

    #[test]
    fn every_picture_comes_back_at_once_and_decodes_with_the_right_colours() {
        for format in [PixelFormat::Bgra, PixelFormat::Rgba] {
            let Some(mut encoder) = encoder(3_000_000) else {
                return;
            };
            let mut decoder = TemporalDecoder::new().unwrap();
            for step in 0..30 {
                if step == 15 {
                    encoder.set_bitrate(1_500_000);
                }
                let (data, keyframe) = encoder
                    .encode(&picture(step, format), format, step == 20)
                    .unwrap()
                    .unwrap();
                // Neither the bitrate change nor the driver adds key pictures.
                assert_eq!(keyframe, step == 0 || step == 20, "picture {step}");
                let rgba = decoder
                    .decode(&EncodedVideoFrame {
                        seq: step + 1,
                        width: W,
                        height: H,
                        keyframe,
                        data,
                    })
                    .unwrap()
                    .expect("decoded picture");
                for (index, color) in COLORS.iter().enumerate() {
                    let x = W / 4 + W / 2 * (index as u32 % 2);
                    let y = H / 4 + H / 2 * (index as u32 / 2);
                    if (x + W - step * 4) % W < 24 || (x + W - step * 4) % W > W - 16 {
                        continue; // The moving bar is here.
                    }
                    let at = ((y * W + x) * 4) as usize;
                    for channel in 0..3 {
                        let difference = rgba[at + channel].abs_diff(color[channel]);
                        assert!(
                            difference <= 10,
                            "{format:?} picture {step} colour {index}: {:?} != {color:?}",
                            &rgba[at..at + 3]
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn gpu_decoding_matches_software_for_every_size() {
        // 1080 is not a multiple of 16, and 854 needs row padding when read back.
        for (width, height) in [(1920, 1080), (854, 480)] {
            let Ok(mut encoder) = VulkanEncoder::new(width, height, 30, 8_000_000) else {
                return;
            };
            let Ok(mut gpu) = VulkanDecoder::new(width, height) else {
                return;
            };
            let mut software = TemporalDecoder::software().unwrap();
            let pixels = |step: u32| -> Vec<u8> {
                (0..height)
                    .flat_map(|y| (0..width).map(move |x| (x, y)))
                    .flat_map(|(x, y)| {
                        let (x, y) = ((x + step * 6) / 5, y / 5);
                        [x as u8, y as u8, (x / 3 + y / 2) as u8, 255]
                    })
                    .collect()
            };
            let (mut slow, mut fast) = (Duration::ZERO, Duration::ZERO);
            for step in 0..20 {
                let (data, keyframe) = encoder
                    .encode(&pixels(step), PixelFormat::Rgba, step == 10)
                    .unwrap()
                    .unwrap();
                let started = std::time::Instant::now();
                let ours = gpu.decode(&data).unwrap().expect("a picture at once");
                fast += started.elapsed();
                let started = std::time::Instant::now();
                let reference = software
                    .decode(&EncodedVideoFrame {
                        seq: step,
                        width,
                        height,
                        keyframe,
                        data,
                    })
                    .unwrap()
                    .unwrap();
                slow += started.elapsed();
                assert_eq!(ours.len(), reference.len());
                let total: u64 = ours
                    .iter()
                    .zip(&reference)
                    .map(|(a, b)| u64::from(a.abs_diff(*b)))
                    .sum();
                let mean = total as f64 / ours.len() as f64;
                assert!(
                    mean < 2.0,
                    "{width}x{height} picture {step}: off by {mean:.2}"
                );
            }
            eprintln!(
                "{width}x{height}: {:.2} ms na GPU, {:.2} ms na CPU",
                fast.as_secs_f64() * 50.0,
                slow.as_secs_f64() * 50.0
            );
        }
    }

    /// Sharing uses the GPU from the capture, encoding and decoding threads at once, and
    /// any of them may be the one that notices another's work has finished.
    #[test]
    fn threads_share_the_gpu_without_disturbing_each_other() {
        let Some(mut first) = encoder(3_000_000) else {
            return;
        };
        let Ok(gpu) = gpu() else { return };
        let (frame, _) = first
            .encode(&picture(0, PixelFormat::Bgra), PixelFormat::Bgra, true)
            .unwrap()
            .unwrap();
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: W,
                height: H,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let shared = GpuPicture {
            width: W,
            height: H,
            captured: Arc::new(Captured {
                bind_group: gpu.bind_picture(&texture),
                texture,
            }),
        };
        std::thread::scope(|scope| {
            for _ in 0..3 {
                scope.spawn(|| {
                    let mut reader = PictureReader::default();
                    for _ in 0..400 {
                        reader.read(&shared, 320, 180).unwrap();
                    }
                });
            }
            scope.spawn(|| {
                let mut decoder = VulkanDecoder::new(W, H).unwrap();
                for _ in 0..400 {
                    decoder.decode(&frame).unwrap().unwrap();
                }
            });
            scope.spawn(|| {
                for _ in 0..400 {
                    first.encode_picture(&shared, false).unwrap().unwrap();
                }
            });
        });
        gpu.check().unwrap();
    }

    #[test]
    fn wrong_sizes_are_refused() {
        assert!(VulkanEncoder::new(641, 360, 30, 1_000_000).is_err());
        if let Some(mut encoder) = encoder(1_000_000) {
            assert!(encoder.encode(&[0; 16], PixelFormat::Bgra, true).is_err());
        }
    }
}
