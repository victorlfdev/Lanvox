//! Screen capture on Wayland: the desktop portal picks the source and PipeWire delivers
//! the pictures. Replaces xcap's recorder, which lets the compositor produce (and read
//! back from the GPU) one picture per monitor refresh, converts each one to RGBA on
//! arrival and never ends its session. Here the stream rate is negotiated down to the
//! share's rate, so the work that is not needed is never asked for, and pictures stay in
//! GPU memory (DMA-BUF) when the video GPU can read them. Otherwise, or as soon as that
//! fails, they come through shared memory.

use std::sync::Arc;
use std::time::{Duration, Instant};

use ashpd::desktop::screencast::{Screencast, SelectSourcesOptions, SourceType};
use parking_lot::{Condvar, Mutex};
use pipewire as pw;
use pw::spa;
use spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use spa::param::video::{VideoFormat, VideoInfoRaw};
use spa::param::ParamType;
use spa::pod::{self, Pod};
use spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Direction, Fraction, Rectangle, SpaTypes};

use super::vulkan_linux::{DmaBuf, GpuPicture, Importer};

pub enum Picture {
    /// Without row padding.
    Cpu {
        width: u32,
        height: u32,
        bgrx: Vec<u8>,
    },
    Gpu(GpuPicture),
}

#[derive(Default)]
struct Shared {
    slot: Mutex<Slot>,
    ready: Condvar,
}

/// Only the newest picture is kept: a slow reader never builds up latency or memory.
#[derive(Default)]
struct Slot {
    picture: Option<Picture>,
    ended: Option<String>,
}

impl Shared {
    fn end(&self, reason: impl Into<String>) {
        self.slot.lock().ended.get_or_insert(reason.into());
        self.ready.notify_all();
    }
}

/// Whether the desktop only allows capture through the portal.
pub fn required() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var("XDG_SESSION_TYPE").is_ok_and(|kind| kind == "wayland")
}

pub struct PortalCapture {
    shared: Arc<Shared>,
    quit: pw::channel::Sender<()>,
    session: ashpd::desktop::Session<Screencast>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl PortalCapture {
    /// Asks the user what to share (the portal's dialog) and starts the stream, at most
    /// `fps` pictures per second.
    pub fn start(fps: u32) -> Result<Self, String> {
        let (session, node) = pollster::block_on(async {
            let proxy = Screencast::new().await?;
            let session = proxy.create_session(Default::default()).await?;
            let chosen = async {
                proxy
                    .select_sources(
                        &session,
                        SelectSourcesOptions::default()
                            .set_sources(SourceType::MONITOR | SourceType::WINDOW),
                    )
                    .await?;
                let started = proxy.start(&session, None, Default::default()).await?;
                let streams = started.response()?;
                Ok::<_, ashpd::Error>(streams.streams().first().map(|s| s.pipe_wire_node_id()))
            }
            .await;
            if !matches!(chosen, Ok(Some(_))) {
                let _ = session.close().await;
            }
            Ok::<_, ashpd::Error>((session, chosen?))
        })
        .map_err(|error| format!("O compartilhamento não foi autorizado pelo sistema: {error}"))?;
        let node = node.ok_or("Nenhuma tela foi escolhida.")?;
        let shared = Arc::new(Shared::default());
        let (quit, quit_rx) = pw::channel::channel();
        let output = shared.clone();
        let thread = std::thread::Builder::new()
            .name("screen-pipewire".into())
            .spawn(move || {
                super::sched::video_thread();
                if let Err(error) = run(node, fps, &output, quit_rx) {
                    output.end(error.to_string());
                }
                output.end("A captura de tela foi encerrada.");
            })
            .map_err(|error| error.to_string())?;
        Ok(Self {
            shared,
            quit,
            session,
            thread: Some(thread),
        })
    }

    /// The newest picture not read yet, waiting up to `wait`. A still screen has none.
    pub fn recv(&self, wait: Duration) -> Result<Option<Picture>, String> {
        let deadline = Instant::now() + wait;
        let mut slot = self.shared.slot.lock();
        loop {
            if let Some(picture) = slot.picture.take() {
                return Ok(Some(picture));
            }
            if let Some(reason) = &slot.ended {
                return Err(reason.clone());
            }
            if self
                .shared
                .ready
                .wait_until(&mut slot, deadline)
                .timed_out()
            {
                return Ok(slot.picture.take());
            }
        }
    }
}

impl Drop for PortalCapture {
    fn drop(&mut self) {
        let _ = self.quit.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // Also removes the desktop's "screen is being shared" indicator.
        let _ = pollster::block_on(self.session.close());
    }
}

/// The formats offered to the compositor. `maxFramerate` is what limits a compositor that
/// otherwise records every refresh; `framerate` 0/1 means "only when something changed".
/// `None` accepts any rate, for a source that cannot be limited. With `modifiers` the
/// pictures come in GPU memory, in one of those layouts.
fn offered_format(limit: Option<u32>, modifiers: Option<&[u64]>) -> Vec<u8> {
    let fps = Fraction {
        num: limit.map_or(1000, |fps| fps.clamp(1, 60)),
        denom: 1,
    };
    let mut object = pod::object!(
        SpaTypes::ObjectParamFormat,
        ParamType::EnumFormat,
        pod::property!(FormatProperties::MediaType, Id, MediaType::Video),
        pod::property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        pod::property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA
        ),
        pod::property!(
            FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            Rectangle {
                width: 1920,
                height: 1080
            },
            Rectangle {
                width: 1,
                height: 1
            },
            Rectangle {
                width: 16384,
                height: 16384
            }
        ),
        pod::property!(
            FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            Fraction { num: 0, denom: 1 },
            Fraction { num: 0, denom: 1 },
            fps
        ),
    );
    if limit.is_some() {
        // Exact: from a range, the source's own default would decide. A source slower than
        // this does not match and takes the next offer, which is right for it.
        object.properties.push(pod::property!(
            FormatProperties::VideoMaxFramerate,
            Fraction,
            fps
        ));
    }
    if let Some(modifiers) = modifiers {
        let alternatives: Vec<i64> = modifiers.iter().map(|&m| m as i64).collect();
        object.properties.push(pod::Property {
            key: FormatProperties::VideoModifier.as_raw(),
            // The compositor picks the layout, by trying to allocate it.
            flags: pod::PropertyFlags::from_bits_retain(
                spa::sys::SPA_POD_PROP_FLAG_MANDATORY | spa::sys::SPA_POD_PROP_FLAG_DONT_FIXATE,
            ),
            value: pod::Value::Choice(pod::ChoiceValue::Long(Choice(
                ChoiceFlags::empty(),
                ChoiceEnum::Enum {
                    default: alternatives.first().copied().unwrap_or_default(),
                    alternatives,
                },
            ))),
        });
    }
    serialize(object)
}

fn serialize(object: pod::Object) -> Vec<u8> {
    pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &pod::Value::Object(object),
    )
    .expect("fixed description")
    .0
    .into_inner()
}

/// Which memory the pictures may come in, once a format is agreed on.
fn accepted_buffers(gpu: bool) -> Vec<u8> {
    let kinds = if gpu {
        1 << spa::sys::SPA_DATA_DmaBuf
    } else {
        (1 << spa::sys::SPA_DATA_MemFd) | (1 << spa::sys::SPA_DATA_MemPtr)
    };
    let mut properties = vec![pod::Property::new(
        spa::sys::SPA_PARAM_BUFFERS_dataType,
        pod::Value::Choice(pod::ChoiceValue::Int(Choice(
            ChoiceFlags::empty(),
            ChoiceEnum::Flags {
                default: kinds,
                flags: Vec::new(),
            },
        ))),
    )];
    if gpu {
        // Just the picture: more blocks would mean explicit synchronization.
        properties.push(pod::Property::new(
            spa::sys::SPA_PARAM_BUFFERS_blocks,
            pod::Value::Int(1),
        ));
    }
    serialize(pod::Object {
        type_: SpaTypes::ObjectParamBuffers.as_raw(),
        id: ParamType::Buffers.as_raw(),
        properties,
    })
}

/// The formats to offer, in order of preference.
fn offered_formats(fps: u32, modifiers: Option<&[u64]>) -> Vec<Vec<u8>> {
    let mut offers = Vec::new();
    if modifiers.is_some() {
        offers.push(offered_format(Some(fps), modifiers));
        offers.push(offered_format(None, modifiers));
    }
    offers.push(offered_format(Some(fps), None));
    offers.push(offered_format(None, None));
    offers
}

fn as_pods(params: &[Vec<u8>]) -> Vec<&Pod> {
    params
        .iter()
        .map(|bytes| Pod::from_bytes(bytes).expect("serialized description"))
        .collect()
}

/// What the stream's callbacks share.
struct Negotiated {
    format: VideoInfoRaw,
    importer: Option<Importer>,
}

/// Copies a mapped picture, dropping the padding rows may have.
fn tight_copy(src: &[u8], stride: usize, width: u32, height: u32) -> Option<Vec<u8>> {
    let (row, rows) = (width as usize * 4, height as usize);
    if row == 0 || rows == 0 || stride < row || src.len() < stride * (rows - 1) + row {
        return None;
    }
    if stride == row {
        return Some(src[..row * rows].to_vec());
    }
    let mut out = Vec::with_capacity(row * rows);
    for line in src.chunks(stride).take(rows) {
        out.extend_from_slice(&line[..row]);
    }
    Some(out)
}

fn run(
    node: u32,
    fps: u32,
    shared: &Arc<Shared>,
    quit: pw::channel::Receiver<()>,
) -> Result<(), pw::Error> {
    pw::init();
    let main_loop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&main_loop, None)?;
    let core = context.connect_rc(None)?;
    let stream = pw::stream::StreamRc::new(
        core,
        "Lanvox",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )?;
    let importer = Importer::new();
    let offers = offered_formats(fps, importer.as_ref().map(Importer::modifiers));
    let (on_state, on_frame) = (shared.clone(), shared.clone());
    let state_loop = main_loop.clone();
    let _listener = stream
        .add_local_listener_with_user_data(Negotiated {
            format: VideoInfoRaw::default(),
            importer,
        })
        .state_changed(move |_, _, old, new| {
            use pw::stream::StreamState;
            match new {
                StreamState::Error(error) => {
                    on_state.end(error);
                    state_loop.quit();
                }
                // The window was closed or sharing was stopped from the desktop.
                StreamState::Unconnected if old != StreamState::Unconnected => {
                    on_state.end("O compartilhamento foi encerrado pelo sistema.");
                    state_loop.quit();
                }
                _ => {}
            }
        })
        .param_changed(|stream, negotiated, id, param| {
            if let Some(param) = param.filter(|_| id == ParamType::Format.as_raw()) {
                let mut format = VideoInfoRaw::default();
                if let Err(error) = format.parse(param) {
                    eprintln!("Formato de captura não reconhecido: {error:?}");
                    return;
                }
                negotiated.format = format;
                let gpu = format.flags().bits() & spa::sys::SPA_VIDEO_FLAG_MODIFIER != 0;
                let buffers = [accepted_buffers(gpu)];
                if let Err(error) = stream.update_params(&mut as_pods(&buffers)) {
                    eprintln!("Memória de captura recusada: {error}");
                }
            }
        })
        .remove_buffer(|_, negotiated, _| {
            if let Some(importer) = &mut negotiated.importer {
                importer.forget();
            }
        })
        .process(move |stream, negotiated| {
            // Buffers dropped here go back to the compositor uncopied.
            let mut newest = None;
            while let Some(buffer) = stream.dequeue_buffer() {
                newest = Some(buffer);
            }
            let Some(mut buffer) = newest else { return };
            let format = negotiated.format;
            let size = format.size();
            let Some(data) = buffer.datas_mut().first_mut() else {
                return;
            };
            let (stride, offset, used) = {
                let chunk = data.chunk();
                (chunk.stride(), chunk.offset(), chunk.size())
            };
            // Some compositors send a buffer without a picture, only for the pointer.
            if used == 0 {
                return;
            }
            if data.type_() == spa::buffer::DataType::DmaBuf {
                let Some(importer) = &mut negotiated.importer else {
                    return;
                };
                let taken = importer.take(&DmaBuf {
                    fd: data.fd(),
                    width: size.width,
                    height: size.height,
                    stride: stride.unsigned_abs(),
                    offset,
                    modifier: format.modifier(),
                });
                match taken {
                    Ok(Some(picture)) => {
                        on_frame.slot.lock().picture = Some(Picture::Gpu(picture));
                        on_frame.ready.notify_one();
                    }
                    Ok(None) => {}
                    Err(error) => {
                        eprintln!("Captura pela GPU falhou; usando memória comum: {error}");
                        negotiated.importer = None;
                        drop(buffer);
                        let offers = offered_formats(fps, None);
                        if let Err(error) = stream.update_params(&mut as_pods(&offers)) {
                            on_frame.end(error.to_string());
                        }
                    }
                }
                return;
            }
            let stride = match usize::try_from(stride) {
                Ok(stride) if stride > 0 => stride,
                _ => size.width as usize * 4,
            };
            let Some(bgrx) = data
                .data()
                .and_then(|bytes| bytes.get(offset as usize..))
                .and_then(|bytes| tight_copy(bytes, stride, size.width, size.height))
            else {
                return;
            };
            on_frame.slot.lock().picture = Some(Picture::Cpu {
                width: size.width,
                height: size.height,
                bgrx,
            });
            on_frame.ready.notify_one();
        })
        .register()?;

    let mut params = as_pods(&offers);
    stream.connect(
        Direction::Input,
        Some(node),
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
        &mut params,
    )?;
    let quit_loop = main_loop.clone();
    let _quit = quit.attach(main_loop.loop_(), move |()| quit_loop.quit());
    main_loop.run();
    let _ = stream.disconnect();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padded_rows_are_removed_and_short_buffers_refused() {
        let padded = [1, 1, 1, 1, 9, 9, 2, 2, 2, 2, 9, 9];
        assert_eq!(
            tight_copy(&padded, 6, 1, 2).unwrap(),
            [1, 1, 1, 1, 2, 2, 2, 2]
        );
        // The last row may come without its padding.
        assert!(tight_copy(&padded[..10], 6, 1, 2).is_some());
        assert!(tight_copy(&padded[..9], 6, 1, 2).is_none());
        assert!(tight_copy(&padded, 3, 1, 2).is_none());
        assert!(tight_copy(&padded, 6, 0, 2).is_none());
    }

    #[test]
    fn reader_gets_only_the_newest_picture_and_then_the_end() {
        let shared = Arc::new(Shared::default());
        let picture = |value| Picture::Cpu {
            width: 1,
            height: 1,
            bgrx: vec![value; 4],
        };
        shared.slot.lock().picture = Some(picture(1));
        shared.slot.lock().picture = Some(picture(2));
        shared.end("fim");
        shared.end("outro motivo");
        let mut slot = shared.slot.lock();
        assert!(matches!(slot.picture.take(), Some(Picture::Cpu { bgrx, .. }) if bgrx == [2; 4]));
        assert_eq!(slot.ended.as_deref(), Some("fim"));
    }
}
