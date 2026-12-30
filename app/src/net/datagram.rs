//! Session-bound AEAD datagrams for real-time media. Session secrets travel only
//! inside Noise. Direction-specific keys, unique packet nonces and a replay
//! window protect reordered/lost UDP; partial video expires instead of blocking
//! audio. Each fragment is <= 1200 bytes to avoid normal VPN MTU fragmentation.
//!
//! Lost video fragments are sent again on request. Peers announce this with datagrams
//! whose fragment count is zero, which versions without it discard unread, so each hop
//! uses it as soon as both of its ends have it. See [`Repairs`].

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305};
use ring::rand::{SecureRandom, SystemRandom};

use crate::model::UserId;
use crate::protocol::{read_packet_limit, ClientMsg, ServerMsg};

const HEADER: usize = 40;
/// Leaves room for the original sequence number when a fragment is sent again.
const CHUNK: usize = 1200 - HEADER - 16 - 8;
const MAX_MESSAGE: usize = 8 * 1024 * 1024;
const MAX_ASSEMBLY: usize = 16 * 1024 * 1024;
/// Audio and control datagrams are useless after this long.
const MEDIA_AGE: Duration = Duration::from_millis(250);
/// Video messages (a 1080p IDR is hundreds of KB and many fragments) get longer
/// to be sent and reassembled; 250 ms made large keyframes die in flight.
const VIDEO_AGE: Duration = Duration::from_millis(700);
/// Bulk payload is paced above the encoder's 80 Mb/s ceiling. This is payload
/// throughput; UDP, AEAD and fragment headers add their own wire overhead.
/// Keep the queue bounded below so bursts cannot turn into stale video latency.
const PACING_BYTES_PER_SEC: f64 = 10.5 * 1024.0 * 1024.0;
const MAX_BULK_MESSAGES: usize = 8;
/// Pictures being put together at once, counting those waiting for a repeated fragment.
const MAX_ASSEMBLIES: usize = 32;
const PATH_CHALLENGE: u64 = 1 << 63;
/// Set in the fragment count of a fragment sent again: the payload then starts with the
/// sequence number that was lost.
const REPAIRED: u16 = 1 << 15;
/// Kinds of control datagram (fragment count zero), carried in the fragment index.
const CONTROL_HELLO: u16 = 1;
const CONTROL_MISSING: u16 = 2;
/// Most sequence numbers in one request: what fits a datagram.
const MAX_REQUEST: usize = CHUNK / 8;
/// A gap this young may just be reordering.
const REORDER: Duration = Duration::from_millis(3);
/// When a missing fragment is given up. Viewers hold later pictures this long at most.
pub const REPAIR_WINDOW: Duration = Duration::from_millis(200);
/// How long sent fragments stay available, and how many.
const HISTORY_AGE: Duration = Duration::from_millis(500);
const MAX_HISTORY: usize = 8192;
/// Gaps beyond this are an outage; a new key picture is cheaper than repairing it.
const MAX_MISSING: usize = 512;
/// Ceiling of repeated fragments, so that requests cannot multiply traffic.
const RESENDS_PER_SEC: f64 = 2000.0;
const RESEND_BURST: f64 = 512.0;
/// Asked of the system, which may grant less.
const RECEIVE_BUFFER: usize = 4 * 1024 * 1024;
const SEND_BUFFER: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, Default)]
pub struct MediaStats {
    pub active: bool,
    pub sent_bytes: u64,
    pub received_bytes: u64,
    pub dropped: u64,
    pub queued_bytes: usize,
    /// The peer sends lost video fragments again.
    pub repairs: bool,
    /// Datagrams received, lost for good, and recovered by asking again.
    pub received_packets: u64,
    pub lost_packets: u64,
    pub repaired_packets: u64,
}

#[derive(Default)]
struct Counters {
    packets: AtomicU64,
    lost: AtomicU64,
    repaired: AtomicU64,
    sent: AtomicU64,
    received: AtomicU64,
    dropped: AtomicU64,
}

#[derive(Default)]
struct Replay {
    highest: Option<u64>,
    bits: [u64; 16],
}

impl Replay {
    fn accept(&mut self, value: u64) -> bool {
        if let Some(highest) = self.highest {
            if value <= highest {
                let delta = highest - value;
                if delta >= 1024 {
                    return false;
                }
                let (slot, bit) = ((delta / 64) as usize, delta % 64);
                if self.bits[slot] & (1 << bit) != 0 {
                    return false;
                }
                self.bits[slot] |= 1 << bit;
                return true;
            }
            let shift = (value - highest).min(1024) as usize;
            let previous = self.bits;
            self.bits.fill(0);
            // Shift whole words instead of visiting all 1024 sequence slots for
            // every received fragment. Keep the same replay/reordering window.
            let words = shift / 64;
            let bits = shift % 64;
            for dest in words..self.bits.len() {
                let source = dest - words;
                self.bits[dest] = previous[source] << bits;
                if bits != 0 && source > 0 {
                    self.bits[dest] |= previous[source - 1] >> (64 - bits);
                }
            }
        }
        self.highest = Some(value);
        self.bits[0] |= 1;
        true
    }
}

struct Assembly {
    created: Instant,
    pieces: Vec<Option<Vec<u8>>>,
    bytes: usize,
    remaining: usize,
}

/// A video fragment that can be sent again.
struct Sent {
    seq: u64,
    id: u64,
    index: u16,
    count: u16,
    message: Arc<Vec<u8>>,
    at: Instant,
}

/// Fragments already sent, oldest first.
struct History {
    sent: VecDeque<Sent>,
    tokens: f64,
    refilled: Instant,
}

struct Missing {
    since: Instant,
    next: Instant,
    asked: Option<Instant>,
    tries: u32,
}

/// The receiving side of loss repair: notices skipped sequence numbers, asks for them a
/// few times and gives up after [`REPAIR_WINDOW`].
struct Repairs {
    highest: Option<u64>,
    missing: BTreeMap<u64, Missing>,
    round_trip: Duration,
    /// Messages already delivered: a late original must not deliver them twice.
    delivered: VecDeque<u64>,
    replies: Vec<Vec<u8>>,
}

impl Repairs {
    fn new() -> Self {
        Self {
            highest: None,
            missing: BTreeMap::new(),
            round_trip: Duration::from_millis(40),
            delivered: VecDeque::new(),
            replies: Vec::new(),
        }
    }

    /// Accounts for an accepted sequence number. Returns how many were lost outright.
    fn arrived(&mut self, seq: u64, now: Instant) -> u64 {
        let Some(highest) = self.highest else {
            self.highest = Some(seq);
            return 0;
        };
        if seq <= highest {
            self.missing.remove(&seq);
            return 0;
        }
        self.highest = Some(seq);
        let gap = seq - highest - 1;
        if gap as usize > MAX_MISSING - self.missing.len().min(MAX_MISSING) {
            return gap;
        }
        for lost in highest + 1..seq {
            self.missing.insert(
                lost,
                Missing {
                    since: now,
                    next: now + REORDER,
                    asked: None,
                    tries: 0,
                },
            );
        }
        0
    }

    /// The fragment sent as `seq` came again. False when it was no longer awaited.
    fn repaired(&mut self, seq: u64, now: Instant) -> bool {
        let Some(missing) = self.missing.remove(&seq) else {
            return false;
        };
        if let (Some(asked), 1) = (missing.asked, missing.tries) {
            let sample = now.saturating_duration_since(asked);
            self.round_trip = (self.round_trip * 7 + sample) / 8;
        }
        true
    }

    /// Sequence numbers to ask for now, and how many were given up.
    fn due(&mut self, now: Instant) -> (Vec<u64>, u64) {
        if self.missing.is_empty() {
            return (Vec::new(), 0);
        }
        let before = self.missing.len();
        self.missing
            .retain(|_, missing| now.saturating_duration_since(missing.since) < REPAIR_WINDOW);
        let lost = (before - self.missing.len()) as u64;
        let again =
            (self.round_trip * 3 / 2).clamp(Duration::from_millis(15), Duration::from_millis(100));
        let mut ask = Vec::new();
        for (seq, missing) in &mut self.missing {
            if missing.next <= now && ask.len() < MAX_REQUEST {
                ask.push(*seq);
                missing.next = now + again;
                missing.asked = Some(now);
                missing.tries += 1;
            }
        }
        (ask, lost)
    }

    fn deliver(&mut self, id: u64) -> bool {
        if self.delivered.contains(&id) {
            return false;
        }
        if self.delivered.len() >= 256 {
            self.delivered.pop_front();
        }
        self.delivered.push_back(id);
        true
    }
}

struct Session {
    token: [u8; 16],
    encrypt: LessSafeKey,
    decrypt: LessSafeKey,
    sequence: AtomicU64,
    message: AtomicU64,
    replay: Mutex<Replay>,
    assemblies: Mutex<HashMap<u64, Assembly>>,
    peer: Mutex<Option<SocketAddr>>,
    last_received: Mutex<Option<Instant>>,
    alive: AtomicBool,
    counters: Counters,
    writer: Mutex<Option<std::thread::JoinHandle<()>>>,
    client: bool,
    peer_verified: AtomicBool,
    path_challenge: Mutex<Option<PathChallenge>>,
    history: Mutex<History>,
    repairs: Mutex<Repairs>,
    /// The peer announced that it sends lost fragments again.
    peer_repairs: AtomicBool,
}

struct PathChallenge {
    address: SocketAddr,
    nonce: u64,
    original_ping: u64,
    created: Instant,
}

fn derive(master: &[u8; 32], token: &[u8; 16], direction: &[u8]) -> LessSafeKey {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, master);
    // Kept from the previous name on purpose; see branding.rs.
    let mut context = b"Huddle datagram v3\0".to_vec();
    context.extend_from_slice(token);
    context.extend_from_slice(direction);
    let material = ring::hmac::sign(&key, &context);
    LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, material.as_ref()).expect("32 byte key"))
}

impl Session {
    fn new(token: [u8; 16], master: [u8; 32], client: bool, peer: Option<SocketAddr>) -> Self {
        let (send, receive): (&[u8], &[u8]) = if client {
            (b"client-to-host", b"host-to-client")
        } else {
            (b"host-to-client", b"client-to-host")
        };
        Self {
            token,
            encrypt: derive(&master, &token, send),
            decrypt: derive(&master, &token, receive),
            sequence: AtomicU64::new(0),
            message: AtomicU64::new(0),
            replay: Mutex::new(Replay::default()),
            assemblies: Mutex::new(HashMap::new()),
            peer: Mutex::new(peer),
            last_received: Mutex::new(None),
            alive: AtomicBool::new(true),
            counters: Counters::default(),
            writer: Mutex::new(None),
            client,
            peer_verified: AtomicBool::new(client),
            path_challenge: Mutex::new(None),
            history: Mutex::new(History {
                sent: VecDeque::new(),
                tokens: RESEND_BURST,
                refilled: Instant::now(),
            }),
            repairs: Mutex::new(Repairs::new()),
            peer_repairs: AtomicBool::new(false),
        }
    }

    fn stop(&self) {
        self.alive.store(false, Ordering::Relaxed);
        let mut writer = self.writer.lock();
        if let Some(thread) = writer.take() {
            if thread.thread().id() != std::thread::current().id() {
                let _ = thread.join();
            }
        }
    }

    fn seal(&self, id: u64, index: u16, count: u16, piece: &[u8]) -> Option<Vec<u8>> {
        self.seal_parts(id, index, count, &[], piece)
    }

    fn seal_parts(
        &self,
        id: u64,
        index: u16,
        count: u16,
        prefix: &[u8],
        piece: &[u8],
    ) -> Option<Vec<u8>> {
        let seq = self
            .sequence
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .ok()?;
        let mut packet = Vec::with_capacity(HEADER + prefix.len() + piece.len() + 16);
        packet.extend_from_slice(b"HD3U");
        packet.extend_from_slice(&self.token);
        packet.extend_from_slice(&seq.to_le_bytes());
        packet.extend_from_slice(&id.to_le_bytes());
        packet.extend_from_slice(&index.to_le_bytes());
        packet.extend_from_slice(&count.to_le_bytes());
        packet.extend_from_slice(prefix);
        packet.extend_from_slice(piece);
        let mut nonce = [0; 12];
        nonce[4..].copy_from_slice(&seq.to_le_bytes());
        let (header, body) = packet.split_at_mut(HEADER);
        let tag = self
            .encrypt
            .seal_in_place_separate_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(&*header),
                body,
            )
            .ok()?;
        packet.extend_from_slice(tag.as_ref());
        Some(packet)
    }

    fn control(&self, kind: u16, payload: &[u8]) -> Option<Vec<u8>> {
        self.seal(0, kind, 0, payload)
    }

    /// Keeps a video fragment that was just sealed as `packet`.
    fn remember(&self, packet: &[u8], id: u64, index: u16, count: u16, message: &Arc<Vec<u8>>) {
        if !self.peer_repairs.load(Ordering::Relaxed) {
            return;
        }
        let Some(seq) = packet.get(20..28).and_then(|b| b.try_into().ok()) else {
            return;
        };
        let now = Instant::now();
        let mut history = self.history.lock();
        while history.sent.len() >= MAX_HISTORY
            || history
                .sent
                .front()
                .is_some_and(|sent| now.saturating_duration_since(sent.at) > HISTORY_AGE)
        {
            history.sent.pop_front();
        }
        history.sent.push_back(Sent {
            seq: u64::from_le_bytes(seq),
            id,
            index,
            count,
            message: message.clone(),
            at: now,
        });
    }

    /// Seals again the fragments first sent as `lost`, as far as they are still known.
    fn resend(&self, lost: impl Iterator<Item = u64>) -> Vec<Vec<u8>> {
        let now = Instant::now();
        let mut history = self.history.lock();
        let elapsed = now.saturating_duration_since(history.refilled);
        history.refilled = now;
        history.tokens =
            (history.tokens + elapsed.as_secs_f64() * RESENDS_PER_SEC).min(RESEND_BURST);
        let mut packets = Vec::new();
        for seq in lost.take(MAX_REQUEST) {
            // Voice and expired fragments are not here, and are not sent again.
            let Ok(at) = history.sent.binary_search_by_key(&seq, |sent| sent.seq) else {
                continue;
            };
            if history.tokens < 1.0 {
                break;
            }
            history.tokens -= 1.0;
            let sent = &history.sent[at];
            let begin = usize::from(sent.index) * CHUNK;
            let end = (begin + CHUNK).min(sent.message.len());
            packets.extend(self.seal_parts(
                sent.id,
                sent.index,
                sent.count | REPAIRED,
                &seq.to_le_bytes(),
                &sent.message[begin..end],
            ));
        }
        packets
    }

    /// Datagrams to send back after receiving one: repeated fragments and requests.
    fn replies(&self) -> Vec<Vec<u8>> {
        let mut repairs = self.repairs.lock();
        let (ask, lost) = repairs.due(Instant::now());
        self.counters.lost.fetch_add(lost, Ordering::Relaxed);
        let mut packets = std::mem::take(&mut repairs.replies);
        drop(repairs);
        if !ask.is_empty() && self.peer_repairs.load(Ordering::Relaxed) {
            let payload: Vec<u8> = ask.iter().flat_map(|seq| seq.to_le_bytes()).collect();
            packets.extend(self.control(CONTROL_MISSING, &payload));
        }
        packets
    }

    fn handle_control(&self, kind: u16, payload: &[u8], from: SocketAddr) {
        // Only an address that proved it receives gets anything sent back.
        if !self.verified_peer(from) {
            return;
        }
        match kind {
            CONTROL_HELLO => {
                self.peer_repairs.store(true, Ordering::Relaxed);
                if !self.client {
                    let hello = self.control(CONTROL_HELLO, &[]);
                    self.repairs.lock().replies.extend(hello);
                }
            }
            CONTROL_MISSING => {
                let lost = payload
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|bytes| u64::from_le_bytes(*bytes));
                let packets = self.resend(lost);
                self.repairs.lock().replies.extend(packets);
            }
            _ => {}
        }
    }

    fn open(&self, packet: &[u8], from: SocketAddr) -> Option<Vec<u8>> {
        if packet.len() < HEADER + 16
            || packet.len() > 1200
            || &packet[..4] != b"HD3U"
            || packet[4..20] != self.token
        {
            return None;
        }
        let seq = u64::from_le_bytes(packet[20..28].try_into().ok()?);
        let id = u64::from_le_bytes(packet[28..36].try_into().ok()?);
        let kind = u16::from_le_bytes(packet[36..38].try_into().ok()?);
        let index = usize::from(kind);
        let flags = u16::from_le_bytes(packet[38..40].try_into().ok()?);
        let count = usize::from(flags & !REPAIRED);
        let control = flags == 0;
        if !control && (count == 0 || count > MAX_MESSAGE.div_ceil(CHUNK) || index >= count) {
            return None;
        }
        let mut nonce = [0; 12];
        nonce[4..].copy_from_slice(&seq.to_le_bytes());
        let mut plain = packet[HEADER..].to_vec();
        let length = self
            .decrypt
            .open_in_place(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(&packet[..HEADER]),
                &mut plain,
            )
            .ok()?
            .len();
        plain.truncate(length);
        if !self.replay.lock().accept(seq) {
            return None;
        }
        if !self.client && *self.peer.lock() != Some(from) {
            self.peer_verified.store(false, Ordering::Relaxed);
        }
        let now = Instant::now();
        *self.last_received.lock() = Some(now);
        self.counters
            .received
            .fetch_add(packet.len() as u64, Ordering::Relaxed);
        self.counters.packets.fetch_add(1, Ordering::Relaxed);
        {
            let mut repairs = self.repairs.lock();
            let lost = repairs.arrived(seq, now);
            self.counters.lost.fetch_add(lost, Ordering::Relaxed);
            if !control && flags & REPAIRED != 0 {
                let original = u64::from_le_bytes(plain.get(..8)?.try_into().ok()?);
                plain.drain(..8);
                if repairs.repaired(original, now) {
                    self.counters.repaired.fetch_add(1, Ordering::Relaxed);
                }
            }
            if !control && count == 1 {
                return repairs.deliver(id).then_some(plain);
            }
            if !control && repairs.delivered.contains(&id) {
                return None;
            }
        }
        if control {
            self.handle_control(kind, &plain, from);
            return None;
        }
        let mut map = self.assemblies.lock();
        map.retain(|_, assembly| assembly.created.elapsed() < VIDEO_AGE);
        if map.values().map(|assembly| assembly.bytes).sum::<usize>() + plain.len() > MAX_ASSEMBLY
            || (map.len() >= MAX_ASSEMBLIES && !map.contains_key(&id))
        {
            return None;
        }
        let assembly = map.entry(id).or_insert_with(|| Assembly {
            created: now,
            pieces: vec![None; count],
            bytes: 0,
            remaining: count,
        });
        if assembly.pieces.len() != count || assembly.pieces[index].is_some() {
            return None;
        }
        assembly.bytes += plain.len();
        if assembly.bytes > MAX_MESSAGE {
            map.remove(&id);
            return None;
        }
        assembly.pieces[index] = Some(plain);
        assembly.remaining -= 1;
        if assembly.remaining != 0 {
            return None;
        }
        let complete = map.remove(&id)?;
        drop(map);
        if !self.repairs.lock().deliver(id) {
            return None;
        }
        Some(complete.pieces.into_iter().flatten().flatten().collect())
    }

    fn verified_peer(&self, address: SocketAddr) -> bool {
        self.peer_verified.load(Ordering::Relaxed) && *self.peer.lock() == Some(address)
    }

    fn path_probe(&self, address: SocketAddr, value: u64) -> Option<u64> {
        if self.verified_peer(address) {
            return Some(value & !PATH_CHALLENGE);
        }
        let mut pending = self.path_challenge.lock();
        if pending.as_ref().is_some_and(|probe| {
            probe.address == address
                && probe.nonce == value
                && probe.created.elapsed() < Duration::from_secs(3)
        }) {
            let probe = pending.take()?;
            *self.peer.lock() = Some(address);
            self.peer_verified.store(true, Ordering::Relaxed);
            return Some(probe.original_ping);
        }
        // One pending address and at most two tiny challenges per second per
        // authenticated session. A spoofed source never becomes a media target.
        if pending
            .as_ref()
            .is_some_and(|probe| probe.created.elapsed() < Duration::from_millis(500))
        {
            return None;
        }
        let mut entropy = [0; 8];
        SystemRandom::new().fill(&mut entropy).ok()?;
        let nonce = u64::from_le_bytes(entropy) | PATH_CHALLENGE;
        let original_ping = if value & PATH_CHALLENGE != 0 {
            pending
                .as_ref()
                .filter(|probe| probe.address == address)
                .map(|probe| probe.original_ping)
                .unwrap_or(0)
        } else {
            value
        };
        *pending = Some(PathChallenge {
            address,
            nonce,
            original_ping,
            created: Instant::now(),
        });
        Some(nonce)
    }
}

struct Pending {
    packet: Arc<Vec<u8>>,
    created: Instant,
    id: u64,
    index: usize,
}

#[derive(Default)]
struct Queue {
    urgent: VecDeque<Pending>,
    bulk: VecDeque<Pending>,
    bytes: usize,
}

#[derive(Clone)]
pub struct MediaSender {
    session: Arc<Session>,
    queue: Arc<(Mutex<Queue>, Condvar)>,
}

impl MediaSender {
    fn start(socket: Arc<UdpSocket>, session: Arc<Session>) -> Self {
        let sender = Self {
            session,
            queue: Arc::new((Mutex::new(Queue::default()), Condvar::new())),
        };
        let worker = sender.clone();
        let thread = std::thread::Builder::new()
            .name("media-send".into())
            .spawn(move || {
                // Earliest time the next bulk fragment may leave (token pacing).
                let mut next_bulk = Instant::now();
                while worker.session.alive.load(Ordering::Relaxed) {
                    let (pending, bulk) = {
                        let (lock, cv) = &*worker.queue;
                        let mut queue = lock.lock();
                        loop {
                            if !worker.session.alive.load(Ordering::Relaxed) {
                                return;
                            }
                            if let Some(p) = queue.urgent.pop_front() {
                                break (Some(p), false);
                            }
                            if !queue.bulk.is_empty() {
                                let wait = next_bulk.saturating_duration_since(Instant::now());
                                if wait.is_zero() {
                                    break (queue.bulk.pop_front(), true);
                                }
                                // Scheduler delays are recovered by the bounded
                                // 5 ms allowance below, never by spinning.
                                // Windows condvar timeouts round up to coarse
                                // system ticks. Rust's sleep uses a high resolution
                                // waitable timer; cap it at 1 ms so audio and close
                                // remain responsive even without a notification.
                                #[cfg(windows)]
                                {
                                    drop(queue);
                                    std::thread::sleep(wait.min(Duration::from_millis(1)));
                                    queue = lock.lock();
                                }
                                #[cfg(not(windows))]
                                cv.wait_for(&mut queue, wait);
                            } else {
                                cv.wait_for(&mut queue, Duration::from_millis(100));
                            }
                        }
                    };
                    let Some(mut pending) = pending else { continue };
                    let max_age = if bulk { VIDEO_AGE } else { MEDIA_AGE };
                    if pending.created.elapsed() > max_age {
                        let mut queue = worker.queue.0.lock();
                        queue.bytes = queue.bytes.saturating_sub(pending.packet.len());
                        worker
                            .session
                            .counters
                            .dropped
                            .fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    let count = pending.packet.len().div_ceil(CHUNK);
                    let begin = pending.index * CHUNK;
                    let end = (begin + CHUNK).min(pending.packet.len());
                    let peer = *worker.session.peer.lock();
                    if let (Some(peer), Some(packet)) = (
                        peer,
                        worker.session.seal(
                            pending.id,
                            pending.index as u16,
                            count as u16,
                            &pending.packet[begin..end],
                        ),
                    ) {
                        if bulk {
                            worker.session.remember(
                                &packet,
                                pending.id,
                                pending.index as u16,
                                count as u16,
                                &pending.packet,
                            );
                        }
                        if let Ok(n) = socket.send_to(&packet, peer) {
                            worker
                                .session
                                .counters
                                .sent
                                .fetch_add(n as u64, Ordering::Relaxed);
                        }
                    }
                    if bulk {
                        let slot = Duration::from_secs_f64(CHUNK as f64 / PACING_BYTES_PER_SEC);
                        let now = Instant::now();
                        let floor = now.checked_sub(Duration::from_millis(5)).unwrap_or(now);
                        next_bulk = next_bulk.max(floor) + slot;
                    }
                    pending.index += 1;
                    let mut queue = worker.queue.0.lock();
                    if pending.index < count {
                        queue.bulk.push_front(pending);
                    } else {
                        queue.bytes = queue.bytes.saturating_sub(pending.packet.len());
                    }
                }
            })
            .expect("spawn media writer");
        *sender.session.writer.lock() = Some(thread);
        sender
    }

    /// True means a media update was dropped; callers should force a keyframe.
    pub fn send(&self, packet: Vec<u8>, urgent: bool) -> bool {
        if !self.session.alive.load(Ordering::Relaxed)
            || packet.is_empty()
            || packet.len() > MAX_MESSAGE
        {
            return true;
        }
        let mut queue = self.queue.0.lock();
        let mut dropped = false;
        while queue.bytes.saturating_add(packet.len()) > MAX_ASSEMBLY
            || if urgent {
                queue.urgent.len() >= 64
            } else {
                queue.bulk.len() >= MAX_BULK_MESSAGES
            }
        {
            let old = queue.bulk.pop_front().or_else(|| queue.urgent.pop_front());
            let Some(old) = old else { return true };
            queue.bytes = queue.bytes.saturating_sub(old.packet.len());
            self.session
                .counters
                .dropped
                .fetch_add(1, Ordering::Relaxed);
            dropped = true;
        }
        let pending = Pending {
            packet: Arc::new(packet),
            created: Instant::now(),
            id: self.session.message.fetch_add(1, Ordering::Relaxed),
            index: 0,
        };
        queue.bytes += pending.packet.len();
        if urgent {
            queue.urgent.push_back(pending);
        } else {
            queue.bulk.push_back(pending);
        }
        self.queue.1.notify_one();
        dropped
    }

    pub fn stats(&self) -> MediaStats {
        MediaStats {
            active: self.session.peer_verified.load(Ordering::Relaxed)
                && self
                    .session
                    .last_received
                    .lock()
                    .is_some_and(|last| last.elapsed() < Duration::from_secs(10)),
            sent_bytes: self.session.counters.sent.load(Ordering::Relaxed),
            received_bytes: self.session.counters.received.load(Ordering::Relaxed),
            dropped: self.session.counters.dropped.load(Ordering::Relaxed),
            queued_bytes: self.queue.0.lock().bytes,
            repairs: self.session.peer_repairs.load(Ordering::Relaxed),
            received_packets: self.session.counters.packets.load(Ordering::Relaxed),
            lost_packets: self.session.counters.lost.load(Ordering::Relaxed),
            repaired_packets: self.session.counters.repaired.load(Ordering::Relaxed),
        }
    }

    pub fn close(&self) {
        self.session.alive.store(false, Ordering::Relaxed);
        self.queue.1.notify_all();
        self.session.stop();
    }
}

/// A key picture arrives as hundreds of datagrams at once; the default receive buffer
/// overflows if the reader is not scheduled immediately.
fn enlarge_buffers(socket: &UdpSocket) {
    let socket = socket2::SockRef::from(socket);
    let _ = socket.set_recv_buffer_size(RECEIVE_BUFFER);
    let _ = socket.set_send_buffer_size(SEND_BUFFER);
}

type Sessions = Arc<Mutex<HashMap<[u8; 16], (UserId, Arc<Session>)>>>;

pub struct ServerMedia {
    socket: Arc<UdpSocket>,
    sessions: Sessions,
    alive: Arc<AtomicBool>,
    receiver: Option<std::thread::JoinHandle<()>>,
}

impl ServerMedia {
    pub fn bind(
        address: SocketAddr,
        dispatch: impl Fn(UserId, ClientMsg) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let socket = Arc::new(UdpSocket::bind(address)?);
        enlarge_buffers(&socket);
        socket.set_read_timeout(Some(Duration::from_millis(100)))?;
        socket.set_write_timeout(Some(Duration::from_millis(100)))?;
        let sessions = Arc::new(Mutex::new(
            HashMap::<[u8; 16], (UserId, Arc<Session>)>::new(),
        ));
        let alive = Arc::new(AtomicBool::new(true));
        let (reader, entries, running) = (socket.clone(), sessions.clone(), alive.clone());
        let receiver = std::thread::Builder::new()
            .name("media-host".into())
            .spawn(move || {
                let mut packet = [0; 1201];
                while running.load(Ordering::Relaxed) {
                    let Ok((n, from)) = reader.recv_from(&mut packet) else {
                        for (_, session) in entries.lock().values() {
                            session
                                .assemblies
                                .lock()
                                .retain(|_, assembly| assembly.created.elapsed() < VIDEO_AGE);
                        }
                        continue;
                    };
                    if !(HEADER + 16..=1200).contains(&n) {
                        continue;
                    }
                    let Ok(token) = <[u8; 16]>::try_from(&packet[4..20]) else {
                        continue;
                    };
                    let Some((user, session)) = entries.lock().get(&token).cloned() else {
                        continue;
                    };
                    let opened = session.open(&packet[..n], from);
                    if session.verified_peer(from) {
                        for reply in session.replies() {
                            let _ = reader.send_to(&reply, from);
                        }
                    }
                    if let Some(plain) = opened {
                        if let Ok(message) =
                            read_packet_limit::<_, ClientMsg>(&mut plain.as_slice(), MAX_MESSAGE)
                        {
                            if let ClientMsg::Ping(value) = message {
                                let Some(value) = session.path_probe(from, value) else {
                                    continue;
                                };
                                let packet =
                                    crate::protocol::encode_packet(&ServerMsg::Pong(value));
                                let id = session.message.fetch_add(1, Ordering::Relaxed);
                                if let Some(packet) = session.seal(id, 0, 1, &packet) {
                                    let _ = reader.send_to(&packet, from);
                                }
                                continue;
                            }
                            if !session.verified_peer(from) {
                                continue;
                            }
                            if matches!(
                                message,
                                ClientMsg::AudioEncoded { .. }
                                    | ClientMsg::StreamAudio { .. }
                                    | ClientMsg::Audio { .. }
                                    | ClientMsg::Frame { .. }
                                    | ClientMsg::EncodedFrame { .. }
                                    | ClientMsg::Cursor(_)
                                    | ClientMsg::Speaking(_)
                                    | ClientMsg::Ping(_)
                            ) {
                                dispatch(user, message);
                            }
                        }
                    }
                }
            })?;
        Ok(Self {
            socket,
            sessions,
            alive,
            receiver: Some(receiver),
        })
    }

    pub fn register(&self, user: UserId) -> io::Result<(ServerMsg, MediaSender)> {
        self.unregister(user);
        let (mut token, mut key) = ([0; 16], [0; 32]);
        SystemRandom::new()
            .fill(&mut token)
            .map_err(|_| io::Error::other("session entropy unavailable"))?;
        SystemRandom::new()
            .fill(&mut key)
            .map_err(|_| io::Error::other("session entropy unavailable"))?;
        let session = Arc::new(Session::new(token, key, false, None));
        self.sessions.lock().insert(token, (user, session.clone()));
        Ok((
            ServerMsg::MediaSession {
                port: self.socket.local_addr()?.port(),
                token,
                key,
            },
            MediaSender::start(self.socket.clone(), session),
        ))
    }

    pub fn unregister(&self, user: UserId) {
        let mut removed = Vec::new();
        self.sessions.lock().retain(|_, (id, session)| {
            if *id == user {
                removed.push(session.clone());
                false
            } else {
                true
            }
        });
        for session in removed {
            session.stop();
        }
    }
}

impl Drop for ServerMedia {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Relaxed);
        for (_, session) in self.sessions.lock().values() {
            session.stop();
        }
        if let Some(thread) = self.receiver.take() {
            if thread.thread().id() != std::thread::current().id() {
                let _ = thread.join();
            }
        }
    }
}

#[cfg(feature = "gui")]
pub fn connect(
    address: SocketAddr,
    token: [u8; 16],
    key: [u8; 32],
    dispatch: impl Fn(ServerMsg) + Send + 'static,
) -> io::Result<MediaSender> {
    // Loopback targets bind to loopback so no firewall prompt is triggered.
    let bind = match (address.is_ipv4(), address.ip().is_loopback()) {
        (true, true) => "127.0.0.1:0",
        (true, false) => "0.0.0.0:0",
        (false, true) => "[::1]:0",
        (false, false) => "[::]:0",
    };
    let socket = Arc::new(UdpSocket::bind(bind)?);
    enlarge_buffers(&socket);
    socket.set_read_timeout(Some(Duration::from_millis(100)))?;
    socket.set_write_timeout(Some(Duration::from_millis(100)))?;
    let session = Arc::new(Session::new(token, key, true, Some(address)));
    let sender = MediaSender::start(socket.clone(), session.clone());
    std::thread::Builder::new()
        .name("media-reader".into())
        .spawn(move || {
            let mut packet = [0; 1201];
            while session.alive.load(Ordering::Relaxed) {
                let Ok((n, from)) = socket.recv_from(&mut packet) else {
                    session
                        .assemblies
                        .lock()
                        .retain(|_, assembly| assembly.created.elapsed() < VIDEO_AGE);
                    continue;
                };
                if from != address {
                    continue;
                }
                let opened = session.open(&packet[..n], from);
                for reply in session.replies() {
                    let _ = socket.send_to(&reply, address);
                }
                if let Some(plain) = opened {
                    if let Ok(message) =
                        read_packet_limit::<_, ServerMsg>(&mut plain.as_slice(), MAX_MESSAGE)
                    {
                        if let ServerMsg::Pong(value) = message {
                            if value & PATH_CHALLENGE != 0 {
                                let packet =
                                    crate::protocol::encode_packet(&ClientMsg::Ping(value));
                                let id = session.message.fetch_add(1, Ordering::Relaxed);
                                if let Some(packet) = session.seal(id, 0, 1, &packet) {
                                    let _ = socket.send_to(&packet, address);
                                }
                                continue;
                            }
                            // The host answers only once this address is proven, which
                            // this reply shows. Repeated until it does.
                            if !session.peer_repairs.load(Ordering::Relaxed) {
                                if let Some(hello) = session.control(CONTROL_HELLO, &[]) {
                                    let _ = socket.send_to(&hello, address);
                                }
                            }
                        }
                        dispatch(message);
                    }
                }
            }
        })?;
    sender.send(crate::protocol::encode_packet(&ClientMsg::Ping(0)), true);
    Ok(sender)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_window_matches_sequence_set_across_word_boundaries() {
        let mut replay = Replay::default();
        let mut seen = std::collections::HashSet::new();
        let mut highest = 0u64;
        let mut seed = 17u64;
        let mut values = vec![
            0, 1, 63, 64, 65, 127, 128, 1023, 1024, 1025, 64, 4096, 3073, 3072,
        ];
        for _ in 0..10_000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            highest += seed % 4;
            values.push(highest.saturating_sub((seed >> 32) % 1200));
        }
        highest = 0;
        for value in values {
            highest = highest.max(value);
            let expected = highest - value < 1024 && seen.insert(value);
            assert_eq!(
                replay.accept(value),
                expected,
                "sequence {value}, highest {highest}"
            );
        }
    }

    #[test]
    #[ignore = "manual CPU benchmark; reports throughput without network or capture"]
    fn benchmark_media_reassembly() {
        let client = Session::new([23; 16], [29; 32], true, None);
        let server = Session::new([23; 16], [29; 32], false, None);
        let address = "127.0.0.1:47800".parse().unwrap();
        for size in [25_000usize, 250_000, 1_000_000] {
            let data = vec![7u8; size];
            let started = Instant::now();
            let frames = 100;
            let mut completed = 0;
            for id in 0..frames {
                let count = size.div_ceil(CHUNK);
                for (index, chunk) in data.chunks(CHUNK).enumerate() {
                    let packet = client.seal(id, index as u16, count as u16, chunk).unwrap();
                    if let Some(complete) = server.open(&packet, address) {
                        assert_eq!(complete, data);
                        completed += 1;
                    }
                }
            }
            assert_eq!(completed, frames);
            eprintln!(
                "media reassembly {size} bytes: {:.1} fps, {:.1} Mb/s",
                frames as f64 / started.elapsed().as_secs_f64(),
                (frames as f64 * size as f64 * 8.0) / started.elapsed().as_secs_f64() / 1e6
            );
        }
    }

    #[test]
    #[ignore = "manual paced UDP sender benchmark; opens loopback sockets"]
    fn benchmark_media_sender() {
        let sink = UdpSocket::bind("127.0.0.1:0").unwrap();
        sink.set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let address = sink.local_addr().unwrap();
        let alive = Arc::new(AtomicBool::new(true));
        let receiving = alive.clone();
        let reader = std::thread::spawn(move || {
            let mut buffer = [0u8; 1500];
            let mut bytes = 0usize;
            while receiving.load(Ordering::Relaxed) {
                if let Ok(n) = sink.recv(&mut buffer) {
                    bytes += n;
                }
            }
            bytes
        });
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
        let session = Arc::new(Session::new([31; 16], [37; 32], true, Some(address)));
        let sender = MediaSender::start(socket, session);
        let start = Instant::now();
        for i in 0..120 {
            let due = start + Duration::from_secs_f64(i as f64 / 60.0);
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            sender.send(vec![7; 75_000], false);
        }
        while sender.stats().queued_bytes > 0 && start.elapsed() < Duration::from_secs(4) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let elapsed = start.elapsed();
        let stats = sender.stats();
        sender.close();
        alive.store(false, Ordering::Relaxed);
        let received = reader.join().unwrap();
        eprintln!(
            "paced sender: {:.3}s, {} sent, {} received, {} dropped",
            elapsed.as_secs_f64(),
            stats.sent_bytes,
            received,
            stats.dropped
        );
        assert_eq!(stats.dropped, 0);
        assert_eq!(stats.queued_bytes, 0);
    }

    #[test]
    fn authenticates_binds_direction_and_rejects_tampering_replay_and_other_sessions() {
        let client = Session::new([1; 16], [7; 32], true, None);
        let server = Session::new([1; 16], [7; 32], false, None);
        let address = "127.0.0.1:47800".parse().unwrap();
        let packet = client.seal(1, 0, 1, b"voice").unwrap();
        let mut tampered = packet.clone();
        tampered[HEADER] ^= 1;
        assert!(server.open(&tampered, address).is_none());
        assert!(client.open(&packet, address).is_none());
        assert_eq!(server.open(&packet, address).unwrap(), b"voice");
        assert!(server.open(&packet, address).is_none());
        let other = Session::new([2; 16], [7; 32], false, None);
        assert!(other.open(&packet, address).is_none());
    }

    #[test]
    fn assembles_reordered_fragments_and_drops_replayed_fragment() {
        let client = Session::new([3; 16], [9; 32], true, None);
        let server = Session::new([3; 16], [9; 32], false, None);
        let address = "127.0.0.1:47800".parse().unwrap();
        let first = client.seal(1, 0, 2, b"first").unwrap();
        let second = client.seal(1, 1, 2, b"second").unwrap();
        assert!(server.open(&second, address).is_none());
        assert!(server.open(&second, address).is_none());
        assert_eq!(server.open(&first, address).unwrap(), b"firstsecond");
    }

    #[test]
    fn duplicate_fragment_with_fresh_nonce_does_not_complete_assembly_early() {
        let client = Session::new([41; 16], [43; 32], true, None);
        let server = Session::new([41; 16], [43; 32], false, None);
        let address = "127.0.0.1:47800".parse().unwrap();
        for _ in 0..3 {
            let repeated = client.seal(1, 1, 3, b"middle").unwrap();
            assert!(server.open(&repeated, address).is_none());
        }
        let last = client.seal(1, 2, 3, b"last").unwrap();
        assert!(server.open(&last, address).is_none());
        let first = client.seal(1, 0, 3, b"first").unwrap();
        assert_eq!(server.open(&first, address).unwrap(), b"firstmiddlelast");
    }

    /// Both ends of a session that repairs losses, joined by hand.
    fn repairing_pair() -> (Session, Session, SocketAddr) {
        let address = "127.0.0.1:47800".parse().unwrap();
        let client = Session::new([6; 16], [5; 32], true, Some(address));
        let server = Session::new([6; 16], [5; 32], false, Some(address));
        server.peer_verified.store(true, Ordering::Relaxed);
        let hello = client.control(CONTROL_HELLO, &[]).unwrap();
        assert!(server.open(&hello, address).is_none());
        for reply in server.replies() {
            assert!(client.open(&reply, address).is_none());
        }
        assert!(client.peer_repairs.load(Ordering::Relaxed));
        assert!(server.peer_repairs.load(Ordering::Relaxed));
        (client, server, address)
    }

    fn fragments(from: &Session, id: u64, message: &Arc<Vec<u8>>) -> Vec<Vec<u8>> {
        let count = message.len().div_ceil(CHUNK) as u16;
        message
            .chunks(CHUNK)
            .enumerate()
            .map(|(index, piece)| {
                let packet = from.seal(id, index as u16, count, piece).unwrap();
                from.remember(&packet, id, index as u16, count, message);
                packet
            })
            .collect()
    }

    #[test]
    fn lost_fragments_are_sent_again_and_delivered_once() {
        let (viewer, host, address) = repairing_pair();
        let message: Arc<Vec<u8>> = Arc::new((0..CHUNK * 3 + 7).map(|n| n as u8).collect());
        let packets = fragments(&host, 1, &message);
        assert!(packets.iter().all(|packet| packet.len() <= 1200));
        for index in [0, 3] {
            assert!(viewer.open(&packets[index], address).is_none());
        }
        assert!(viewer.replies().is_empty(), "may only be out of order");
        std::thread::sleep(REORDER * 2);
        let requests = viewer.replies();
        assert_eq!(requests.len(), 1);
        assert!(viewer.replies().is_empty(), "asked again too soon");
        assert!(host.open(&requests[0], address).is_none());
        let again = host.replies();
        assert_eq!(again.len(), 2);
        assert!(again.iter().all(|packet| packet.len() <= 1200));
        assert!(viewer.open(&again[1], address).is_none());
        assert_eq!(viewer.open(&again[0], address).unwrap(), *message);
        // The originals were only late: nothing is delivered or kept twice.
        for index in [1, 2] {
            assert!(viewer.open(&packets[index], address).is_none());
        }
        assert!(viewer.assemblies.lock().is_empty());
        assert_eq!(viewer.counters.repaired.load(Ordering::Relaxed), 2);
        assert_eq!(viewer.counters.lost.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn unrepairable_losses_are_given_up_and_counted() {
        let (viewer, host, address) = repairing_pair();
        let voice = [1, 2, 3].map(|id| host.seal(id, 0, 1, b"voice").unwrap());
        assert!(viewer.open(&voice[0], address).is_some());
        assert!(viewer.open(&voice[2], address).is_some());
        std::thread::sleep(REORDER * 2);
        for request in viewer.replies() {
            host.open(&request, address);
        }
        assert!(host.replies().is_empty(), "voice is never sent again");
        std::thread::sleep(REPAIR_WINDOW);
        assert!(viewer.replies().is_empty());
        assert_eq!(viewer.counters.lost.load(Ordering::Relaxed), 1);
        assert!(viewer.repairs.lock().missing.is_empty());
    }

    #[test]
    fn repair_requests_are_bounded_and_need_a_verified_address() {
        let (viewer, host, address) = repairing_pair();
        let message = Arc::new(vec![7; CHUNK * 900]);
        let packets = fragments(&host, 1, &message);
        let everything: Vec<u8> = (0..packets.len() as u64 + 1)
            .flat_map(|seq| seq.to_le_bytes())
            .collect();
        let mut total = 0;
        for _ in 0..20 {
            let request = viewer
                .control(CONTROL_MISSING, &everything[..MAX_REQUEST * 8])
                .unwrap();
            host.open(&request, address);
            total += host.replies().len();
        }
        assert!(total >= RESEND_BURST as usize && total < RESEND_BURST as usize * 2);
        let elsewhere = "127.0.0.1:47801".parse().unwrap();
        let request = viewer.control(CONTROL_MISSING, &everything[..80]).unwrap();
        host.open(&request, elsewhere);
        assert!(host.replies().is_empty());
        // An outage is left to a new key picture.
        let mut repairs = Repairs::new();
        repairs.arrived(0, Instant::now());
        assert_eq!(repairs.arrived(100_000, Instant::now()), 99_999);
        assert!(repairs.missing.is_empty());
    }

    #[test]
    fn stopping_host_releases_udp_port_even_with_a_sender_clone() {
        let host = ServerMedia::bind("127.0.0.1:0".parse().unwrap(), |_, _| {}).unwrap();
        let address = host.socket.local_addr().unwrap();
        let (_, sender) = host.register(1).unwrap();
        drop(host);
        let rebound = UdpSocket::bind(address)
            .expect("media reader and writer must release their shared socket before stop returns");
        assert_eq!(rebound.local_addr().unwrap(), address);
        sender.close();
    }

    #[test]
    fn source_spoofing_and_rebinding_require_a_fresh_return_path_proof() {
        let server = Session::new([4; 16], [8; 32], false, None);
        let client = Session::new([4; 16], [8; 32], true, None);
        let first: SocketAddr = "127.0.0.1:40100".parse().unwrap();
        let second: SocketAddr = "127.0.0.1:40200".parse().unwrap();
        let challenge = server.path_probe(first, 42).unwrap();
        assert_ne!(challenge & PATH_CHALLENGE, 0);
        assert!(!server.verified_peer(first));
        assert_eq!(*server.peer.lock(), None);
        assert!(
            server.path_probe(first, 43).is_none(),
            "challenge requests must be rate limited"
        );
        assert!(
            server.path_probe(second, challenge).is_none(),
            "proof is bound to its source address"
        );
        assert_eq!(server.path_probe(first, challenge), Some(42));
        assert!(server.verified_peer(first));
        // A valid session ciphertext from a different source address is still
        // not evidence that its owner can receive packets at that address.
        let packet = client.seal(1, 0, 1, b"media").unwrap();
        assert!(server.open(&packet, second).is_some());
        assert!(!server.verified_peer(second));
        assert_eq!(*server.peer.lock(), Some(first));
        let next = server.path_probe(second, 99).unwrap();
        assert_eq!(server.path_probe(second, next), Some(99));
        assert!(server.verified_peer(second));
    }

    #[test]
    fn expired_path_proofs_are_replaced_instead_of_accepted() {
        let server = Session::new([5; 16], [9; 32], false, None);
        let address: SocketAddr = "127.0.0.1:40100".parse().unwrap();
        let old = server.path_probe(address, 1).unwrap();
        server.path_challenge.lock().as_mut().unwrap().created =
            Instant::now() - Duration::from_secs(4);
        let fresh = server.path_probe(address, old).unwrap();
        assert!(!server.verified_peer(address));
        assert_ne!(fresh, old);
        assert_eq!(server.path_probe(address, fresh), Some(1));
        assert!(server.verified_peer(address));
    }

    /// Sends video from a host to a client across a path that drops one datagram in
    /// `one_in`, and returns how many pictures of `total` arrive complete.
    #[cfg(feature = "gui")]
    fn pictures_across_lossy_path(one_in: u32, repair: bool, total: u32) -> (u32, MediaStats) {
        let host = ServerMedia::bind("127.0.0.1:0".parse().unwrap(), |_, _| {}).unwrap();
        let (ServerMsg::MediaSession { token, key, .. }, sender) = host.register(1).unwrap() else {
            panic!("media session")
        };
        let path = UdpSocket::bind("127.0.0.1:0").unwrap();
        path.set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let (entrance, host_address) = (
            path.local_addr().unwrap(),
            host.socket.local_addr().unwrap(),
        );
        let running = Arc::new(AtomicBool::new(true));
        let open = running.clone();
        let relay = std::thread::spawn(move || {
            let (mut buffer, mut client, mut random) = ([0; 1500], None, 7u32);
            while open.load(Ordering::Relaxed) {
                let Ok((n, from)) = path.recv_from(&mut buffer) else {
                    continue;
                };
                let to = if from == host_address {
                    client
                } else {
                    client = Some(from);
                    Some(host_address)
                };
                random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                if (random >> 8) % one_in == 0 {
                    continue;
                }
                if let Some(to) = to {
                    path.send_to(&buffer[..n], to).unwrap();
                }
            }
        });
        let (tx, rx) = crossbeam_channel::unbounded();
        let client = connect(entrance, token, key, move |message| {
            if let ServerMsg::EncodedFrame { frame, .. } = message {
                let _ = tx.send(frame.seq);
            }
        })
        .unwrap();
        let started = Instant::now();
        while !(client.stats().repairs && sender.stats().repairs && sender.stats().active) {
            assert!(started.elapsed() < Duration::from_secs(5), "no session");
            client.send(crate::protocol::encode_packet(&ClientMsg::Ping(1)), true);
            std::thread::sleep(Duration::from_millis(20));
        }
        client.session.peer_repairs.store(repair, Ordering::Relaxed);
        for seq in 0..total {
            sender.send(
                crate::protocol::encode_packet(&ServerMsg::EncodedFrame {
                    owner: 1,
                    kind: crate::model::StreamKind::Screen,
                    frame: crate::protocol::EncodedVideoFrame {
                        seq,
                        width: 1920,
                        height: 1080,
                        keyframe: false,
                        data: vec![seq as u8; 20_000],
                    },
                }),
                false,
            );
            std::thread::sleep(Duration::from_millis(8));
        }
        std::thread::sleep(REPAIR_WINDOW);
        let arrived: std::collections::HashSet<u32> = rx.try_iter().collect();
        let stats = client.stats();
        running.store(false, Ordering::Relaxed);
        relay.join().unwrap();
        client.close();
        (arrived.len() as u32, stats)
    }

    #[test]
    #[cfg(feature = "gui")]
    fn video_survives_a_path_that_loses_datagrams() {
        let (without, _) = pictures_across_lossy_path(50, false, 120);
        let (with, stats) = pictures_across_lossy_path(50, true, 120);
        eprintln!(
            "2% de perda: {without}/120 quadros sem reenvio, {with}/120 com; {} recuperados, {} perdidos",
            stats.repaired_packets, stats.lost_packets
        );
        assert!(without < 100, "the path must really lose pictures");
        // The last pictures have nothing after them to reveal a loss.
        assert!(with >= 117, "{with} of 120 arrived");
        assert!(stats.repaired_packets > 0);
    }

    #[test]
    #[cfg(feature = "gui")]
    fn encrypted_udp_sessions_exchange_real_media_after_authenticated_probe() {
        let (host_tx, host_rx) = crossbeam_channel::bounded(4);
        let host = ServerMedia::bind("127.0.0.1:0".parse().unwrap(), move |user, packet| {
            let _ = host_tx.send((user, packet));
        })
        .unwrap();
        let (ServerMsg::MediaSession { port, token, key }, sender) = host.register(42).unwrap()
        else {
            panic!("media session")
        };
        let (client_tx, client_rx) = crossbeam_channel::bounded(4);
        let client = connect(
            SocketAddr::from(([127, 0, 0, 1], port)),
            token,
            key,
            move |packet| {
                let _ = client_tx.send(packet);
            },
        )
        .unwrap();
        assert!(matches!(
            client_rx.recv_timeout(Duration::from_secs(3)).unwrap(),
            ServerMsg::Pong(0)
        ));
        assert!(client.stats().active);
        assert!(sender.stats().active);
        client.send(
            crate::protocol::encode_packet(&ClientMsg::AudioEncoded {
                seq: 8,
                sent_micros: 123,
                opus: vec![1, 2, 3],
            }),
            true,
        );
        let (user, message) = host_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(user, 42);
        assert!(matches!(message, ClientMsg::AudioEncoded { seq: 8, .. }));
        sender.send(
            crate::protocol::encode_packet(&ServerMsg::AudioEncoded {
                from: 42,
                seq: 8,
                sent_micros: 123,
                opus: vec![1, 2, 3],
            }),
            true,
        );
        assert!(matches!(
            client_rx.recv_timeout(Duration::from_secs(3)).unwrap(),
            ServerMsg::AudioEncoded {
                from: 42,
                seq: 8,
                ..
            }
        ));
        host.unregister(42);
        client.close();
    }
}
