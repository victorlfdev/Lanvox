//! Validates and reconstructs stream pictures, recovering after missing deltas.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::{bounded, Sender};
use parking_lot::Mutex;
use rayon::prelude::*;

use super::codec::decode_jpeg;
use crate::model::{StreamKind, UserId};
use crate::net::client::ClientSender;
use crate::protocol::{picture_bytes, CursorShape, CursorState, EncodedVideoFrame, VideoFrame};

pub type StreamKey = (UserId, StreamKind);
const MAX_STORE_BYTES: usize = 128 * 1024 * 1024;
/// Later pictures kept while a lost one is being sent again.
const MAX_HELD: usize = 24;
const MAX_HELD_BYTES: usize = 8 * 1024 * 1024;

pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub version: u64,
    pub fps: f32,
    pub kbps: f32,
    pub decode_ms: f32,
    pub queue_ms: f32,
    pub decoder: String,
    frames: u32,
    bytes: usize,
    window: Instant,
    last_seq: Option<u32>,
}

impl Picture {
    fn new(width: u32, height: u32, rgba: Vec<u8>) -> Self {
        Self {
            width,
            height,
            rgba,
            version: 0,
            fps: 0.0,
            kbps: 0.0,
            decode_ms: 0.0,
            queue_ms: 0.0,
            decoder: String::new(),
            frames: 0,
            bytes: 0,
            window: Instant::now(),
            last_seq: None,
        }
    }

    fn count(&mut self, bytes: usize) {
        self.frames += 1;
        self.bytes += bytes;
        let elapsed = self.window.elapsed().as_secs_f32();
        if elapsed >= 1.0 {
            self.fps = self.frames as f32 / elapsed;
            self.kbps = self.bytes as f32 * 8.0 / 1000.0 / elapsed;
            self.frames = 0;
            self.bytes = 0;
            self.window = Instant::now();
        }
    }
}

/// The pointer of a shared screen as the viewer last heard of it.
#[derive(Clone)]
pub struct CursorView {
    pub x: f32,
    pub y: f32,
    pub visible: bool,
    pub area_w: u32,
    pub shape: Option<Arc<CursorShape>>,
    /// Bumps when `shape` changes, so the texture is only rebuilt then.
    pub shape_version: u64,
}

#[derive(Clone, Default)]
pub struct PictureStore {
    inner: Arc<Mutex<HashMap<StreamKey, Picture>>>,
    cursors: Arc<Mutex<HashMap<UserId, CursorView>>>,
    hidden: Arc<AtomicBool>,
}

impl PictureStore {
    /// Whether the window can be seen. While it cannot, received video is not decoded and
    /// the preview of the own screen is not refreshed.
    pub fn set_visible(&self, visible: bool) {
        self.hidden.store(!visible, Ordering::Relaxed);
    }

    pub fn visible(&self) -> bool {
        !self.hidden.load(Ordering::Relaxed)
    }

    pub fn put_cursor(&self, owner: UserId, state: CursorState) {
        if !state.valid() {
            return;
        }
        let mut map = self.cursors.lock();
        let previous = map.get(&owner);
        let (shape, shape_version) = match state.shape {
            Some(new) if previous.and_then(|p| p.shape.as_deref()) != Some(&new) => (
                Some(Arc::new(new)),
                previous.map_or(1, |p| p.shape_version + 1),
            ),
            // Same shape again (the periodic repeat), or none attached: keep what we have.
            _ => previous.map_or((None, 0), |p| (p.shape.clone(), p.shape_version)),
        };
        map.insert(
            owner,
            CursorView {
                x: f32::from(state.x) / 65535.0,
                y: f32::from(state.y) / 65535.0,
                visible: state.visible,
                area_w: state.area_w,
                shape,
                shape_version,
            },
        );
    }

    pub fn cursor(&self, owner: UserId) -> Option<CursorView> {
        self.cursors.lock().get(&owner).cloned()
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut HashMap<StreamKey, Picture>) -> R) -> R {
        f(&mut self.inner.lock())
    }

    pub fn remove(&self, key: StreamKey) {
        self.inner.lock().remove(&key);
        if key.1 == StreamKind::Screen {
            self.cursors.lock().remove(&key.0);
        }
    }

    fn record_decode_timing(&self, key: StreamKey, queue_ms: f32, decode_ms: f32, decoder: String) {
        if let Some(picture) = self.inner.lock().get_mut(&key) {
            picture.queue_ms = queue_ms;
            picture.decode_ms = decode_ms;
            picture.decoder = decoder;
        }
    }

    pub fn clear(&self) {
        self.inner.lock().clear();
        self.cursors.lock().clear();
    }

    pub fn put(&self, key: StreamKey, width: u32, height: u32, rgba: Vec<u8>, bytes: usize) {
        self.put_if_active(key, (width, height), rgba, bytes, || true);
    }

    fn put_if_active(
        &self,
        key: StreamKey,
        (width, height): (u32, u32),
        rgba: Vec<u8>,
        bytes: usize,
        active: impl FnOnce() -> bool,
    ) -> bool {
        if picture_bytes(width, height) != Some(rgba.len()) {
            return false;
        }
        let mut map = self.inner.lock();
        if !active() || !fits_store(&map, key, rgba.len()) {
            return false;
        }
        let p = map
            .entry(key)
            .or_insert_with(|| Picture::new(width, height, Vec::new()));
        p.width = width;
        p.height = height;
        p.rgba = rgba;
        p.version += 1;
        p.count(bytes);
        true
    }

    #[cfg(test)]
    pub fn apply(&self, key: StreamKey, frame: &VideoFrame) -> bool {
        self.apply_if_active(key, frame, || true)
    }

    fn invalidate_if_active(&self, key: StreamKey, active: impl Fn() -> bool) {
        let mut map = self.inner.lock();
        if let Some(p) = map.get_mut(&key).filter(|_| active()) {
            p.last_seq = None;
        }
    }

    fn apply_if_active(
        &self,
        key: StreamKey,
        frame: &VideoFrame,
        active: impl Fn() -> bool,
    ) -> bool {
        if !active() {
            return true;
        }
        if !frame.validate() {
            self.invalidate_if_active(key, &active);
            return false;
        }
        // Decode every tile successfully before changing the visible picture.
        let decoded: Option<Vec<Vec<u8>>> = frame
            .tiles
            .par_iter()
            .map(|t| decode_jpeg(&t.jpeg, u32::from(t.w), u32::from(t.h)))
            .collect();
        let Some(decoded) = decoded else {
            self.invalidate_if_active(key, &active);
            return false;
        };
        let mut map = self.inner.lock();
        // Checked under the same lock used by clear(), so disconnected jobs cannot repopulate it.
        if !active() {
            return true;
        }
        if !frame.keyframe {
            let in_sequence = map.get(&key).is_some_and(|p| {
                p.width == frame.width
                    && p.height == frame.height
                    && p.last_seq.is_some_and(|s| s.wrapping_add(1) == frame.seq)
            });
            if !in_sequence {
                if let Some(p) = map.get_mut(&key) {
                    p.last_seq = None;
                }
                return false;
            }
        }
        let size = picture_bytes(frame.width, frame.height).expect("validated picture dimensions");
        if !fits_store(&map, key, size) {
            return false;
        }
        let p = map
            .entry(key)
            .or_insert_with(|| Picture::new(frame.width, frame.height, vec![0; size]));
        if p.width != frame.width || p.height != frame.height {
            p.width = frame.width;
            p.height = frame.height;
            p.rgba.resize(size, 0);
        }
        let stride = frame.width as usize * 4;
        for (tile, rgba) in frame.tiles.iter().zip(decoded) {
            let src_stride = usize::from(tile.w) * 4;
            for row in 0..usize::from(tile.h) {
                let dest = (usize::from(tile.y) + row) * stride + usize::from(tile.x) * 4;
                let src = row * src_stride;
                p.rgba[dest..dest + src_stride].copy_from_slice(&rgba[src..src + src_stride]);
            }
        }
        p.last_seq = Some(frame.seq);
        p.version += 1;
        p.count(frame.byte_size());
        true
    }
}

fn fits_store(map: &HashMap<StreamKey, Picture>, key: StreamKey, bytes: usize) -> bool {
    map.iter()
        .filter(|(k, _)| **k != key)
        .map(|(_, p)| p.rgba.len())
        .sum::<usize>()
        .saturating_add(bytes)
        <= MAX_STORE_BYTES
}

#[derive(Clone)]
pub struct Decoder {
    screens: Arc<Mutex<HashMap<UserId, Arc<AtomicBool>>>>,
    store: PictureStore,
    ctx: egui::Context,
    tx: Sender<DecodeJob>,
    recovery: Arc<Mutex<HashMap<StreamKey, Instant>>>,
    generation: Arc<AtomicU64>,
}

struct TemporalStream {
    decoder: super::temporal::TemporalDecoder,
    budget: usize,
    subscription: Option<Arc<AtomicBool>>,
}

struct DecodeJob {
    key: StreamKey,
    frame: DecodeFrame,
    sender: ClientSender,
    queued: Instant,
    subscription: Option<Arc<AtomicBool>>,
}

fn subscribed(subscription: &Option<Arc<AtomicBool>>) -> bool {
    subscription
        .as_ref()
        .is_none_or(|active| active.load(Ordering::Acquire))
}

enum DecodeFrame {
    Tiles(VideoFrame),
    H264(EncodedVideoFrame),
    Forget,
}

/// Pictures of one stream that arrived ahead of a missing one.
struct Held {
    since: Instant,
    bytes: usize,
    jobs: BTreeMap<u32, DecodeJob>,
}

/// Puts H.264 pictures back in order while the transport repairs a loss, so that one
/// lost datagram costs a short wait instead of a new key picture.
#[derive(Default)]
struct Reorder(HashMap<StreamKey, Held>);

impl Reorder {
    /// Returns the picture if it should be decoded now. `last` is the previous picture
    /// decoded, or `None` when only a key picture can follow.
    fn admit(&mut self, job: DecodeJob, last: Option<u32>, repairs: bool) -> Option<DecodeJob> {
        let DecodeFrame::H264(frame) = &job.frame else {
            self.0.remove(&job.key);
            return Some(job);
        };
        let Some(last) = last else {
            if !frame.keyframe {
                return Some(job);
            }
            self.drop_through(job.key, frame.seq);
            return Some(job);
        };
        if frame.keyframe {
            self.drop_through(job.key, frame.seq);
            return Some(job);
        }
        let ahead = frame.seq.wrapping_sub(last.wrapping_add(1));
        if ahead == 0 || !repairs {
            return Some(job);
        }
        if ahead > u32::MAX / 2 {
            return None; // Already decoded, or given up.
        }
        let (seq, bytes) = (frame.seq, frame.data.len());
        let held = self.0.entry(job.key).or_insert_with(|| Held {
            since: Instant::now(),
            bytes: 0,
            jobs: BTreeMap::new(),
        });
        if held.jobs.len() >= MAX_HELD || held.bytes.saturating_add(bytes) > MAX_HELD_BYTES {
            self.0.remove(&job.key);
            return Some(job); // The decoder sees the gap and asks for a key picture.
        }
        if held.jobs.insert(seq, job).is_none() {
            held.bytes += bytes;
        }
        None
    }

    fn drop_through(&mut self, key: StreamKey, seq: u32) {
        if let Some(held) = self.0.get_mut(&key) {
            held.jobs
                .retain(|other, _| other.wrapping_sub(seq).wrapping_sub(1) < u32::MAX / 2);
            held.since = Instant::now();
            if held.jobs.is_empty() {
                self.0.remove(&key);
            }
        }
    }

    /// The held picture that follows `last`, if it is here.
    fn next(&mut self, key: StreamKey, last: Option<u32>) -> Option<DecodeJob> {
        let held = self.0.get_mut(&key)?;
        let mut job = held.jobs.remove(&last?.wrapping_add(1))?;
        if let DecodeFrame::H264(frame) = &job.frame {
            held.bytes = held.bytes.saturating_sub(frame.data.len());
        }
        // The wait was for the network, not for this decoder.
        job.queued = Instant::now();
        held.since = job.queued;
        if held.jobs.is_empty() {
            self.0.remove(&key);
        }
        Some(job)
    }

    /// A picture whose predecessor will not come any more.
    fn expired(&mut self) -> Option<DecodeJob> {
        let key = *self
            .0
            .iter()
            .find(|(_, held)| held.since.elapsed() >= crate::net::datagram::REPAIR_WINDOW)?
            .0;
        self.0.remove(&key)?.jobs.pop_first().map(|(_, mut job)| {
            job.queued = Instant::now();
            job
        })
    }

    fn wait(&self) -> Duration {
        self.0
            .values()
            .map(|held| crate::net::datagram::REPAIR_WINDOW.saturating_sub(held.since.elapsed()))
            .min()
            .unwrap_or(Duration::from_millis(100))
            .min(Duration::from_millis(100))
    }
}

fn request_recovery(
    recovery: &Mutex<HashMap<StreamKey, Instant>>,
    key: StreamKey,
    sender: &ClientSender,
) {
    let mut pending = recovery.lock();
    if pending
        .get(&key)
        .is_none_or(|t| t.elapsed() >= Duration::from_millis(700))
    {
        pending.insert(key, Instant::now());
        sender.request_keyframe(key.0, key.1);
        sender.send(&crate::protocol::ClientMsg::VideoFeedback {
            owner: key.0,
            kind: key.1,
            congested: true,
        });
    }
}

impl Decoder {
    pub fn start(store: PictureStore, ctx: egui::Context) -> Decoder {
        let cursor_store = store.clone();
        let cursor_ctx = ctx.clone();
        let (tx, rx) = bounded::<DecodeJob>(4);
        let recovery = Arc::new(Mutex::new(HashMap::new()));
        let requests = recovery.clone();
        let generation = Arc::new(AtomicU64::new(0));
        let decoder_generation = generation.clone();
        std::thread::Builder::new()
            .name("video-decoder".into())
            .spawn(move || {
                super::sched::video_thread();
                let mut temporal = HashMap::<StreamKey, TemporalStream>::new();
                let mut current_generation = 0;
                let mut feedback_sent = HashMap::<StreamKey, Instant>::new();
                let mut reorder = Reorder::default();
                let mut ready = VecDeque::<DecodeJob>::new();
                let mut resumed = HashMap::<StreamKey, bool>::new();
                loop {
                    let latest = decoder_generation.load(Ordering::Relaxed);
                    if latest != current_generation {
                        temporal.clear();
                        feedback_sent.clear();
                        reorder.0.clear();
                        ready.clear();
                        requests.lock().clear();
                        current_generation = latest;
                    }
                    temporal.retain(|_, entry| subscribed(&entry.subscription));
                    let ordered = ready.pop_front().or_else(|| reorder.expired());
                    let job = if let Some(job) = ordered {
                        job
                    } else {
                        let job = match rx.recv_timeout(reorder.wait()) {
                            Ok(job) => job,
                            Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
                            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                        };
                        let last = temporal
                            .get(&job.key)
                            .and_then(|stream| stream.decoder.sequence());
                        let repairs = job.sender.media_stats().repairs;
                        let Some(job) = reorder.admit(job, last, repairs) else {
                            continue;
                        };
                        job
                    };
                    if matches!(job.frame, DecodeFrame::Forget) {
                        temporal.remove(&job.key);
                        feedback_sent.remove(&job.key);
                        requests.lock().remove(&job.key);
                        resumed.remove(&job.key);
                        continue;
                    }
                    // Nobody sees the window: skip the pictures (the sound is separate) and
                    // start again from a key picture when it is back.
                    if !store.visible() {
                        if let DecodeFrame::H264(_) = job.frame {
                            temporal.remove(&job.key);
                            reorder.0.remove(&job.key);
                            resumed.insert(job.key, false);
                            continue;
                        }
                    }
                    if let (Some(asked), DecodeFrame::H264(frame)) =
                        (resumed.get_mut(&job.key), &job.frame)
                    {
                        if frame.keyframe {
                            resumed.remove(&job.key);
                        } else if !std::mem::replace(asked, true) {
                            // Not a loss: ask without reporting congestion.
                            requests.lock().insert(job.key, Instant::now());
                            job.sender.request_keyframe(job.key.0, job.key.1);
                            continue;
                        }
                    }
                    if job.sender.is_closed() {
                        temporal.remove(&job.key);
                        continue;
                    }
                    let active = || subscribed(&job.subscription) && !job.sender.is_closed();
                    if !active() {
                        continue;
                    }
                    if temporal
                        .get(&job.key)
                        .is_some_and(|stream| !subscribed(&stream.subscription))
                    {
                        temporal.remove(&job.key);
                        feedback_sent.remove(&job.key);
                    }
                    if job.queued.elapsed() > Duration::from_millis(600) {
                        request_recovery(&requests, job.key, &job.sender);
                        continue;
                    }
                    let queue_ms = job.queued.elapsed().as_secs_f32() * 1000.0;
                    let decode_started = Instant::now();
                    let mut decoded = false;
                    let mut decoder_name = "JPEG por regiões".to_string();
                    match job.frame {
                        DecodeFrame::Tiles(frame) => {
                            temporal.remove(&job.key);
                            if !store.apply_if_active(job.key, &frame, active) {
                                request_recovery(&requests, job.key, &job.sender);
                            } else {
                                decoded = true;
                                if frame.keyframe {
                                    requests.lock().remove(&job.key);
                                }
                            }
                        }
                        DecodeFrame::H264(frame) => {
                            let Some(size) = picture_bytes(frame.width, frame.height) else {
                                continue;
                            };
                            let budget = size.saturating_mul(2);
                            let other_budget = temporal
                                .iter()
                                .filter(|(key, _)| **key != job.key)
                                .map(|(_, stream)| stream.budget)
                                .sum::<usize>();
                            if other_budget.saturating_add(budget) > MAX_STORE_BYTES {
                                request_recovery(&requests, job.key, &job.sender);
                                continue;
                            }
                            if !store.with(|pictures| fits_store(pictures, job.key, size)) {
                                request_recovery(&requests, job.key, &job.sender);
                                continue;
                            }
                            if !temporal.contains_key(&job.key) {
                                if temporal.len() >= 8
                                    || temporal
                                        .values()
                                        .map(|stream| stream.budget)
                                        .sum::<usize>()
                                        .saturating_add(budget)
                                        > MAX_STORE_BYTES
                                {
                                    continue;
                                }
                                if !frame.keyframe {
                                    request_recovery(&requests, job.key, &job.sender);
                                    continue;
                                }
                                let Ok(decoder) = super::temporal::TemporalDecoder::new() else {
                                    continue;
                                };
                                temporal.insert(
                                    job.key,
                                    TemporalStream {
                                        decoder,
                                        budget,
                                        subscription: job.subscription.clone(),
                                    },
                                );
                            }
                            if let Some(stream) = temporal.get_mut(&job.key) {
                                stream.budget = budget;
                                decoder_name = stream.decoder.backend();
                                let result = stream.decoder.decode(&frame);
                                ready.extend(reorder.next(job.key, stream.decoder.sequence()));
                                match result {
                                    Ok(Some(pixels)) => {
                                        decoded = store.put_if_active(
                                            job.key,
                                            (frame.width, frame.height),
                                            pixels,
                                            frame.data.len(),
                                            active,
                                        );
                                        if decoded && frame.keyframe {
                                            requests.lock().remove(&job.key);
                                        }
                                    }
                                    Ok(_) => {}
                                    Err(_) => {
                                        request_recovery(&requests, job.key, &job.sender);
                                    }
                                }
                            }
                        }
                        DecodeFrame::Forget => {}
                    }
                    if !active() {
                        continue;
                    }
                    if decoded {
                        store.record_decode_timing(
                            job.key,
                            queue_ms,
                            decode_started.elapsed().as_secs_f32() * 1000.0,
                            decoder_name,
                        );
                    }
                    if decoded
                        && feedback_sent
                            .get(&job.key)
                            .is_none_or(|at| at.elapsed() >= Duration::from_secs(1))
                    {
                        job.sender.send(&crate::protocol::ClientMsg::VideoFeedback {
                            owner: job.key.0,
                            kind: job.key.1,
                            congested: job.queued.elapsed() > Duration::from_millis(150),
                        });
                        feedback_sent.insert(job.key, Instant::now());
                    }
                    ctx.request_repaint();
                }
            })
            .expect("spawn decoder");
        Decoder {
            screens: Arc::default(),
            store: cursor_store,
            ctx: cursor_ctx,
            tx,
            recovery,
            generation,
        }
    }

    pub fn watch_screen(&self, owner: UserId) {
        #[cfg(target_os = "linux")]
        super::vulkan_linux::prepare();
        self.screens
            .lock()
            .entry(owner)
            .or_insert_with(|| Arc::new(AtomicBool::new(true)));
    }

    pub fn unwatch_screen(&self, owner: UserId, mixer: &super::audio::Mixer) {
        let mut screens = self.screens.lock();
        if let Some(active) = screens.remove(&owner) {
            active.store(false, Ordering::Release);
        }
        let key = (owner, StreamKind::Screen);
        self.store.remove(key);
        self.recovery.lock().remove(&key);
        mixer.stop_stream(owner);
    }

    /// Keep audio and cursor writes ordered with the cleanup on unsubscribe.
    pub fn while_watching_screen(&self, owner: UserId, receive: impl FnOnce()) {
        let screens = self.screens.lock();
        if screens.contains_key(&owner) {
            receive();
        }
    }

    pub fn submit_cursor(&self, owner: UserId, state: CursorState) {
        self.while_watching_screen(owner, || {
            self.store.put_cursor(owner, state);
            self.ctx.request_repaint();
        });
    }

    pub fn submit(&self, owner: UserId, kind: StreamKind, frame: VideoFrame, sender: ClientSender) {
        self.enqueue((owner, kind), DecodeFrame::Tiles(frame), sender);
    }

    pub fn submit_encoded(
        &self,
        owner: UserId,
        kind: StreamKind,
        frame: EncodedVideoFrame,
        sender: ClientSender,
    ) {
        self.enqueue((owner, kind), DecodeFrame::H264(frame), sender);
    }

    fn enqueue(&self, key: StreamKey, frame: DecodeFrame, sender: ClientSender) {
        if sender.is_closed() {
            return;
        }
        let subscription = if key.1 == StreamKind::Screen {
            let Some(active) = self.screens.lock().get(&key.0).cloned() else {
                return;
            };
            Some(active)
        } else {
            None
        };
        if let Err(error) = self.tx.try_send(DecodeJob {
            key,
            frame,
            sender,
            queued: Instant::now(),
            subscription,
        }) {
            let job = error.into_inner();
            if subscribed(&job.subscription) {
                request_recovery(&self.recovery, job.key, &job.sender);
            }
        }
    }

    pub fn forget(&self, owner: UserId, kind: StreamKind, sender: ClientSender) {
        if self
            .tx
            .try_send(DecodeJob {
                key: (owner, kind),
                frame: DecodeFrame::Forget,
                sender,
                queued: Instant::now(),
                subscription: None,
            })
            .is_err()
        {
            self.generation.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn reset(&self) {
        for (_, active) in self.screens.lock().drain() {
            active.store(false, Ordering::Release);
        }
        self.generation.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_wait_for_a_repaired_one_and_give_up_in_time() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let sender = ClientSender::new(Outbox::start(stream));
        let key = (1, StreamKind::Screen);
        let job = |seq: u32, keyframe: bool| DecodeJob {
            key,
            frame: DecodeFrame::H264(EncodedVideoFrame {
                seq,
                width: 16,
                height: 16,
                keyframe,
                data: vec![0; 10],
            }),
            sender: sender.clone(),
            queued: Instant::now(),
            subscription: None,
        };
        let seq = |job: Option<DecodeJob>| match job.map(|job| job.frame) {
            Some(DecodeFrame::H264(frame)) => Some(frame.seq),
            _ => None,
        };
        let mut reorder = Reorder::default();
        // 5 is missing: 6 and 7 wait for it, then follow in order.
        assert_eq!(seq(reorder.admit(job(7, false), Some(4), true)), None);
        assert_eq!(seq(reorder.admit(job(6, false), Some(4), true)), None);
        assert_eq!(seq(reorder.admit(job(5, false), Some(4), true)), Some(5));
        assert_eq!(seq(reorder.next(key, Some(5))), Some(6));
        assert_eq!(seq(reorder.next(key, Some(6))), Some(7));
        assert!(reorder.0.is_empty());
        // A duplicate is ignored rather than taken for a break in the stream.
        assert_eq!(seq(reorder.admit(job(6, false), Some(7), true)), None);
        assert!(reorder.0.is_empty());
        // Without repair nothing is worth waiting for.
        assert_eq!(seq(reorder.admit(job(9, false), Some(7), false)), Some(9));
        // A key picture overtakes what it replaces and keeps what follows it.
        for held in [9, 12] {
            assert_eq!(seq(reorder.admit(job(held, false), Some(7), true)), None);
        }
        assert_eq!(seq(reorder.admit(job(11, true), Some(7), true)), Some(11));
        assert_eq!(seq(reorder.next(key, Some(11))), Some(12));
        // Given up: the decoder gets the later picture and asks for a key picture.
        assert_eq!(seq(reorder.admit(job(20, false), Some(12), true)), None);
        assert!(reorder.expired().is_none());
        std::thread::sleep(crate::net::datagram::REPAIR_WINDOW);
        assert_eq!(seq(reorder.expired()), Some(20));
        assert!(reorder.0.is_empty());
    }
    use crate::media::codec::TileEncoder;
    use crate::net::outbox::Outbox;
    use crate::protocol::{read_packet, ClientMsg};
    use std::net::{TcpListener, TcpStream};

    fn cursor_state(x: u16, shape: Option<CursorShape>) -> CursorState {
        CursorState {
            x,
            y: 0,
            visible: true,
            area_w: 1920,
            shape_id: 7,
            shape,
        }
    }
    fn arrow() -> CursorShape {
        CursorShape {
            id: 7,
            w: 2,
            h: 2,
            hot_x: 0,
            hot_y: 0,
            rgba: vec![255; 16],
        }
    }

    #[test]
    fn cursor_keeps_its_shape_between_updates_and_dies_with_the_stream() {
        let store = PictureStore::default();
        store.put_cursor(5, cursor_state(100, Some(arrow())));
        let first = store.cursor(5).unwrap();
        assert_eq!(first.shape_version, 1);
        // Position-only updates and the periodic repeat of the same shape change nothing.
        store.put_cursor(5, cursor_state(200, None));
        store.put_cursor(5, cursor_state(300, Some(arrow())));
        let now = store.cursor(5).unwrap();
        assert_eq!(now.shape_version, 1);
        assert!(now.shape.is_some() && now.x > first.x);
        // A different image bumps the version.
        let mut other = arrow();
        other.rgba = vec![0; 16];
        store.put_cursor(5, cursor_state(300, Some(other)));
        assert_eq!(store.cursor(5).unwrap().shape_version, 2);
        // Malformed shapes are refused.
        let mut bad = arrow();
        bad.rgba.pop();
        store.put_cursor(6, cursor_state(1, Some(bad)));
        assert!(store.cursor(6).is_none());
        store.remove((5, StreamKind::Screen));
        assert!(store.cursor(5).is_none());
    }

    #[test]
    fn missing_deltas_are_not_painted_until_a_complete_frame_arrives() {
        let store = PictureStore::default();
        let key = (1, StreamKind::Screen);
        let mut encoder = TileEncoder::new();
        let mut pixels = vec![160; 128 * 64 * 4];
        let full = encoder.encode(&pixels, 128, 64, 80, true).unwrap();
        assert!(store.apply(key, &full));
        let before = store.with(|m| m[&key].rgba.clone());
        pixels[0] = 0;
        let _lost = encoder.encode(&pixels, 128, 64, 80, false).unwrap();
        pixels[64 * 4] = 0;
        let next = encoder.encode(&pixels, 128, 64, 80, false).unwrap();
        assert!(!store.apply(key, &next));
        assert_eq!(store.with(|m| m[&key].rgba.clone()), before);
        let recovered = encoder.encode(&pixels, 128, 64, 80, true).unwrap();
        assert!(store.apply(key, &recovered));
        pixels[1] = 0;
        assert!(store.apply(key, &encoder.encode(&pixels, 128, 64, 80, false).unwrap()));
    }

    #[test]
    fn malformed_images_cannot_allocate_or_partially_modify_the_picture() {
        let store = PictureStore::default();
        let key = (1, StreamKind::Screen);
        let mut encoder = TileEncoder::new();
        let valid = encoder
            .encode(&vec![160; 128 * 64 * 4], 128, 64, 80, true)
            .unwrap();
        assert!(store.apply(key, &valid));
        let before = store.with(|m| (m[&key].rgba.clone(), m[&key].version));
        let mut broken = valid.clone();
        broken.width = u32::MAX;
        broken.height = u32::MAX;
        assert!(!store.apply(key, &broken));
        broken = valid.clone();
        broken.tiles[1].jpeg = vec![0; 16];
        assert!(!store.apply(key, &broken));
        broken = valid.clone();
        broken.tiles[0].jpeg = crate::media::codec::encode_jpeg(&vec![0; 32 * 32 * 4], 32, 32, 80);
        assert!(!store.apply(key, &broken));
        assert_eq!(
            store.with(|m| (m[&key].rgba.clone(), m[&key].version)),
            before
        );
        assert!(store.apply(key, &valid));
    }

    #[test]
    fn stopped_screen_drops_queued_and_late_media_until_resubscribed() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (_peer, _) = listener.accept().unwrap();
        let outbox = Outbox::start(stream);
        let sender = ClientSender::new(outbox.clone());
        let store = PictureStore::default();
        let mixer = super::super::audio::Mixer::new();
        let (tx, rx) = bounded(4);
        let decoder = Decoder {
            screens: Arc::default(),
            store: store.clone(),
            ctx: egui::Context::default(),
            tx,
            recovery: Arc::default(),
            generation: Arc::default(),
        };
        let owner = 7;
        let key = (owner, StreamKind::Screen);
        let frame = TileEncoder::new()
            .encode(&vec![160; 64 * 64 * 4], 64, 64, 80, true)
            .unwrap();

        decoder.watch_screen(owner);
        decoder.submit(owner, key.1, frame.clone(), sender.clone());
        decoder.submit_cursor(owner, cursor_state(0, Some(arrow())));
        assert!(store.apply(key, &frame));
        assert!(store.cursor(owner).is_some());
        let queued = rx.try_recv().unwrap();

        decoder.unwatch_screen(owner, &mixer);
        decoder.submit(owner, key.1, frame.clone(), sender.clone());
        decoder.submit_cursor(owner, cursor_state(1, Some(arrow())));
        decoder.while_watching_screen(owner, || panic!("late audio was accepted"));
        assert!(rx.try_recv().is_err());
        assert!(store.cursor(owner).is_none());
        assert!(store.with(|pictures| !pictures.contains_key(&key)));

        decoder.watch_screen(owner);
        assert!(!subscribed(&queued.subscription));
        let mut accepted_audio = false;
        decoder.while_watching_screen(owner, || accepted_audio = true);
        assert!(accepted_audio);
        decoder.submit(owner, key.1, frame, sender);
        decoder.submit_cursor(owner, cursor_state(2, Some(arrow())));
        let resumed = rx.try_recv().unwrap();
        assert!(subscribed(&resumed.subscription));
        assert!(store.cursor(owner).is_some());
        outbox.close();
    }

    #[test]
    fn a_full_decoder_queue_requests_recovery_immediately() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let outbox = Outbox::start(stream);
        let sender = ClientSender::new(outbox.clone());
        let (tx, _rx) = bounded(1);
        let decoder = Decoder {
            screens: Arc::default(),
            store: PictureStore::default(),
            ctx: egui::Context::default(),
            tx,
            recovery: Arc::new(Mutex::new(HashMap::new())),
            generation: Arc::new(AtomicU64::new(0)),
        };
        let frame = TileEncoder::new()
            .encode(&vec![160; 64 * 64 * 4], 64, 64, 80, true)
            .unwrap();
        decoder.watch_screen(7);
        decoder.submit(7, StreamKind::Screen, frame.clone(), sender.clone());
        decoder.submit(7, StreamKind::Screen, frame, sender);
        assert!(matches!(
            read_packet::<_, ClientMsg>(&mut peer).unwrap(),
            ClientMsg::RequestKeyframe {
                owner: 7,
                kind: StreamKind::Screen
            }
        ));
        assert!(matches!(
            read_packet::<_, ClientMsg>(&mut peer).unwrap(),
            ClientMsg::VideoFeedback {
                owner: 7,
                kind: StreamKind::Screen,
                congested: true
            }
        ));
        outbox.close();
    }
}
