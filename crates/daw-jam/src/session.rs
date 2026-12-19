//! A jam session: WebRTC connections to the other players, the send loop
//! that encodes this player's audio, and the receive path that schedules
//! everyone else's audio into the engine's playout ring.

use crate::clock::{PeerClock, StreamClock};
use crate::codec::{packet_frames, CodecError, Decoder, Encoder};
use crate::delay::{playout_delay, Delay, JamMode, Lateness};
use crate::packet::{AudioPacket, Control, Stream};
use bytes::BytesMut;
use daw_engine::jam_io::{clock_micros, FrameRing, JamIo};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Duration;
use tokio::sync::Notify;
use webrtc::data_channel::{DataChannel, DataChannelEvent, RTCDataChannelInit};
use webrtc::peer_connection::{
    PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler, RTCConfigurationBuilder,
    RTCIceGatheringState, RTCIceServer, RTCPeerConnectionState, RTCSessionDescription,
};

/// How often the send loop looks for new audio.
const SEND_INTERVAL: Duration = Duration::from_millis(2);
/// Longest wait for ICE candidates before sending a description anyway.
const GATHER_TIMEOUT: Duration = Duration::from_secs(5);
/// Silent packets sent after sound stops, so the far decoder rings out.
const SILENCE_HANGOVER: u32 = 5;
/// Below this a packet counts as silence and isn't sent.
const SILENCE: f32 = 1e-5;
/// How far a packet may land from where the previous one ended and still
/// be laid end to end with it (instead of jumping to its exact time).
const CONTINUITY_US: i64 = 4_000;
/// Lost packets concealed by the decoder instead of left silent.
const MAX_CONCEALED: u32 = 3;
/// Lead time for a shared start, on top of the slowest round trip.
const START_LEAD_US: i64 = 150_000;

#[derive(Debug, thiserror::Error)]
pub enum JamError {
    #[error("connection: {0}")]
    WebRtc(String),
    #[error(transparent)]
    Codec(#[from] CodecError),
    #[error("bad session description: {0}")]
    Description(#[from] serde_json::Error),
    #[error("no such peer")]
    UnknownPeer,
    #[error("the jam session has ended")]
    Closed,
}

impl From<webrtc::error::Error> for JamError {
    fn from(e: webrtc::error::Error) -> Self {
        Self::WebRtc(e.to_string())
    }
}

/// A STUN or TURN server, as the sync server hands them out.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IceServer {
    pub urls: Vec<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub credential: Option<String>,
}

/// Another player, as the sync server describes them. `can_play` comes
/// from their project role (owners and editors play, viewers listen), and
/// is vouched for by the server, not by the peer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerInfo {
    pub id: String,
    pub name: String,
    pub can_play: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JamConfig {
    pub ice_servers: Vec<IceServer>,
    /// Whether this player may send audio and start the shared transport.
    pub can_play: bool,
    /// Send the audio input too (not only the live instrument track).
    pub send_input: bool,
    pub mode: JamMode,
    /// Volume of everyone else, linear.
    pub gain: f32,
    /// One bar at the song's tempo, for [`JamMode::Bar`].
    pub bar_seconds: f64,
}

/// What the session asks of the transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportCmd {
    /// Start at `device_frame` from `position` (frames).
    PlayAt {
        device_frame: u64,
        position: u64,
    },
    Stop,
}

pub type TransportFn = Arc<dyn Fn(TransportCmd) + Send + Sync>;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerStats {
    pub id: String,
    pub name: String,
    pub can_play: bool,
    /// WebRTC connection state: new, connecting, connected, failed...
    pub state: String,
    pub rtt_ms: Option<f64>,
    /// Their jam clock minus ours.
    pub clock_offset_ms: Option<f64>,
    /// How far behind they're heard.
    pub delay_ms: Option<f64>,
    /// In bar mode, how many bars behind.
    pub bars: Option<u32>,
    /// Whether their audio arrived in the last half second.
    pub receiving: bool,
    /// Packets that arrived too late to play, and that never arrived.
    pub late_packets: u64,
    pub lost_packets: u64,
    /// Loudest sample received since the last stats call.
    pub peak: f32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JamStats {
    pub mode: JamMode,
    pub can_play: bool,
    pub send_input: bool,
    pub bar_ms: f64,
    pub output_latency_ms: f64,
    pub peers: Vec<PeerStats>,
}

#[derive(Debug, Clone)]
struct Settings {
    can_play: bool,
    send_input: bool,
    mode: JamMode,
    bar_us: i64,
}

struct Inner {
    io: JamIo,
    rate: u32,
    ice_servers: Vec<RTCIceServer>,
    settings: Mutex<Settings>,
    peers: Mutex<HashMap<String, Arc<Peer>>>,
    out_clock: Mutex<StreamClock>,
    transport: TransportFn,
    closed: AtomicBool,
}

struct Peer {
    info: PeerInfo,
    pc: Arc<dyn PeerConnection>,
    audio: Mutex<Option<Arc<dyn DataChannel>>>,
    control: Mutex<Option<Arc<dyn DataChannel>>>,
    rx: Mutex<PeerRx>,
}

#[derive(Default)]
struct PeerRx {
    state: String,
    clock: PeerClock,
    lateness: Lateness,
    delay: Delay,
    streams: [RxStream; 2],
    last_packet: Option<i64>,
    late: u64,
    lost: u64,
    peak: f32,
}

#[derive(Default)]
struct RxStream {
    decoder: Option<Decoder>,
    next_seq: Option<u32>,
    next_frame: Option<u64>,
    l: Vec<f32>,
    r: Vec<f32>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A running jam. Dropping it leaves the jam; prefer [`JamSession::close`]
/// first so the others hear about it at once.
pub struct JamSession {
    rt: Option<tokio::runtime::Runtime>,
    inner: Arc<Inner>,
}

impl JamSession {
    /// Joins the engine to a jam: starts the send loop and the taps.
    pub fn start(io: JamIo, config: JamConfig, transport: TransportFn) -> Result<Self, JamError> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("jam")
            .enable_all()
            .build()
            .map_err(|e| JamError::WebRtc(e.to_string()))?;
        let rate = io.sample_rate;
        io.set_gain(config.gain);
        io.set_active(true);
        let inner = Arc::new(Inner {
            ice_servers: config
                .ice_servers
                .iter()
                .map(|s| RTCIceServer {
                    urls: s.urls.clone(),
                    username: s.username.clone().unwrap_or_default(),
                    credential: s.credential.clone().unwrap_or_default(),
                })
                .collect(),
            settings: Mutex::new(Settings {
                can_play: config.can_play,
                send_input: config.send_input,
                mode: config.mode,
                bar_us: (config.bar_seconds * 1e6) as i64,
            }),
            peers: Mutex::new(HashMap::new()),
            out_clock: Mutex::new(StreamClock::new(rate)),
            transport,
            closed: AtomicBool::new(false),
            rate,
            io,
        });
        rt.spawn(send_loop(Arc::clone(&inner)));
        Ok(Self {
            rt: Some(rt),
            inner,
        })
    }

    fn rt(&self) -> &tokio::runtime::Runtime {
        self.rt.as_ref().expect("runtime lives until drop")
    }

    async fn run<T: Send + 'static>(
        &self,
        f: impl std::future::Future<Output = Result<T, JamError>> + Send + 'static,
    ) -> Result<T, JamError> {
        self.rt().spawn(f).await.map_err(|_| JamError::Closed)?
    }

    /// Starts a connection to `peer`; returns the offer to send them.
    pub async fn offer(&self, peer: PeerInfo) -> Result<String, JamError> {
        let inner = Arc::clone(&self.inner);
        self.run(async move { inner.offer(peer).await }).await
    }

    /// Answers `peer`'s offer; returns the answer to send back.
    pub async fn answer(&self, peer: PeerInfo, offer: String) -> Result<String, JamError> {
        let inner = Arc::clone(&self.inner);
        self.run(async move { inner.answer(peer, offer).await })
            .await
    }

    /// Completes a connection with the answer `peer` sent back.
    pub async fn accept(&self, peer_id: String, answer: String) -> Result<(), JamError> {
        let inner = Arc::clone(&self.inner);
        self.run(async move { inner.accept(&peer_id, &answer).await })
            .await
    }

    /// Drops the connection to a player who left.
    pub fn remove(&self, peer_id: &str) {
        if let Some(peer) = lock(&self.inner.peers).remove(peer_id) {
            self.rt().spawn(async move {
                let _ = peer.pc.close().await;
            });
        }
    }

    /// Starts everyone's transport together from `position` seconds.
    pub fn play(&self, position: f64) {
        let inner = Arc::clone(&self.inner);
        self.rt().spawn(async move { inner.play(position).await });
    }

    /// Stops everyone's transport.
    pub fn stop(&self) {
        let inner = Arc::clone(&self.inner);
        self.rt().spawn(async move { inner.stop().await });
    }

    pub fn set_mode(&self, mode: JamMode) {
        lock(&self.inner.settings).mode = mode;
    }

    pub fn set_send_input(&self, send: bool) {
        lock(&self.inner.settings).send_input = send;
    }

    pub fn set_can_play(&self, can_play: bool) {
        lock(&self.inner.settings).can_play = can_play;
    }

    pub fn set_gain(&self, gain: f32) {
        self.inner.io.set_gain(gain);
    }

    pub fn set_bar_seconds(&self, seconds: f64) {
        if seconds > 0.0 {
            lock(&self.inner.settings).bar_us = (seconds * 1e6) as i64;
        }
    }

    pub fn stats(&self) -> JamStats {
        self.inner.stats()
    }

    /// Leaves the jam, closing every connection.
    pub async fn close(&self) {
        self.inner.closed.store(true, Ordering::Relaxed);
        self.inner.io.set_active(false);
        let peers: Vec<_> = lock(&self.inner.peers).drain().map(|(_, p)| p).collect();
        let _ = self
            .run(async move {
                for p in peers {
                    let _ = p.pc.close().await;
                }
                Ok(())
            })
            .await;
    }
}

impl Drop for JamSession {
    fn drop(&mut self) {
        self.inner.closed.store(true, Ordering::Relaxed);
        self.inner.io.set_active(false);
        lock(&self.inner.peers).clear();
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}

struct PeerHandler {
    inner: Weak<Inner>,
    peer: Arc<OnceLock<Weak<Peer>>>,
    gathered: Arc<Notify>,
}

impl PeerHandler {
    fn parts(&self) -> Option<(Arc<Inner>, Arc<Peer>)> {
        Some((self.inner.upgrade()?, self.peer.get()?.upgrade()?))
    }
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for PeerHandler {
    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            self.gathered.notify_one();
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        if let Some((_, peer)) = self.parts() {
            log::info!("jam peer {}: {state}", peer.info.name);
            lock(&peer.rx).state = state.to_string();
        }
    }

    async fn on_data_channel(&self, dc: Arc<dyn DataChannel>) {
        if let Some((inner, peer)) = self.parts() {
            let label = dc.label().await.unwrap_or_default();
            inner.attach(&peer, &label, dc);
        }
    }
}

impl Inner {
    fn us(&self, frames: u32) -> i64 {
        i64::from(frames) * 1_000_000 / i64::from(self.rate.max(1))
    }

    fn peer(&self, id: &str) -> Option<Arc<Peer>> {
        lock(&self.peers).get(id).cloned()
    }

    async fn new_peer(
        self: &Arc<Self>,
        info: PeerInfo,
    ) -> Result<(Arc<Peer>, Arc<Notify>), JamError> {
        if self.closed.load(Ordering::Relaxed) {
            return Err(JamError::Closed);
        }
        let old = lock(&self.peers).remove(&info.id);
        if let Some(old) = old {
            let _ = old.pc.close().await;
        }
        let gathered = Arc::new(Notify::new());
        let slot = Arc::new(OnceLock::new());
        let handler = Arc::new(PeerHandler {
            inner: Arc::downgrade(self),
            peer: Arc::clone(&slot),
            gathered: Arc::clone(&gathered),
        });
        let pc = PeerConnectionBuilder::new()
            .with_configuration(
                RTCConfigurationBuilder::new()
                    .with_ice_servers(self.ice_servers.clone())
                    .build(),
            )
            .with_handler(handler)
            .with_udp_addrs(vec!["0.0.0.0:0"])
            .build()
            .await?;
        let peer = Arc::new(Peer {
            info,
            pc: Arc::new(pc),
            audio: Mutex::new(None),
            control: Mutex::new(None),
            rx: Mutex::new(PeerRx {
                state: "new".into(),
                ..Default::default()
            }),
        });
        let _ = slot.set(Arc::downgrade(&peer));
        lock(&self.peers).insert(peer.info.id.clone(), Arc::clone(&peer));
        tokio::spawn(ping_loop(Arc::downgrade(self), Arc::downgrade(&peer)));
        Ok((peer, gathered))
    }

    /// The local description once candidates are gathered (no trickle ICE:
    /// one message each way through the sync server).
    async fn described(peer: &Peer, gathered: &Notify) -> Result<String, JamError> {
        let _ = tokio::time::timeout(GATHER_TIMEOUT, gathered.notified()).await;
        let desc = peer
            .pc
            .local_description()
            .await
            .ok_or_else(|| JamError::WebRtc("no local description".into()))?;
        Ok(serde_json::to_string(&desc)?)
    }

    async fn offer(self: &Arc<Self>, info: PeerInfo) -> Result<String, JamError> {
        let (peer, gathered) = self.new_peer(info).await?;
        let audio = peer
            .pc
            .create_data_channel(
                "audio",
                Some(RTCDataChannelInit {
                    ordered: false,
                    max_retransmits: Some(0),
                    ..Default::default()
                }),
            )
            .await?;
        let control = peer.pc.create_data_channel("control", None).await?;
        self.attach(&peer, "audio", audio);
        self.attach(&peer, "control", control);
        let offer = peer.pc.create_offer(None).await?;
        peer.pc.set_local_description(offer).await?;
        Self::described(&peer, &gathered).await
    }

    async fn answer(self: &Arc<Self>, info: PeerInfo, offer: String) -> Result<String, JamError> {
        let desc: RTCSessionDescription = serde_json::from_str(&offer)?;
        let (peer, gathered) = self.new_peer(info).await?;
        peer.pc.set_remote_description(desc).await?;
        let answer = peer.pc.create_answer(None).await?;
        peer.pc.set_local_description(answer).await?;
        Self::described(&peer, &gathered).await
    }

    async fn accept(self: &Arc<Self>, peer_id: &str, answer: &str) -> Result<(), JamError> {
        let desc: RTCSessionDescription = serde_json::from_str(answer)?;
        let peer = self.peer(peer_id).ok_or(JamError::UnknownPeer)?;
        peer.pc.set_remote_description(desc).await?;
        Ok(())
    }

    /// Keeps a data channel on the peer and handles what arrives on it.
    fn attach(self: &Arc<Self>, peer: &Arc<Peer>, label: &str, dc: Arc<dyn DataChannel>) {
        let control = match label {
            "audio" => false,
            "control" => true,
            _ => return,
        };
        *lock(if control { &peer.control } else { &peer.audio }) = Some(Arc::clone(&dc));
        let inner = Arc::downgrade(self);
        let peer = Arc::downgrade(peer);
        tokio::spawn(async move {
            while let Some(event) = dc.poll().await {
                let (Some(inner), Some(peer)) = (inner.upgrade(), peer.upgrade()) else {
                    break;
                };
                match event {
                    DataChannelEvent::OnMessage(msg) if control => {
                        if let Ok(m) = serde_json::from_slice::<Control>(&msg.data) {
                            inner.on_control(&peer, m).await;
                        }
                    }
                    DataChannelEvent::OnMessage(msg) => {
                        if let Some(p) = AudioPacket::decode(&msg.data) {
                            inner.on_audio(&peer, &p);
                        }
                    }
                    DataChannelEvent::OnClose => break,
                    _ => {}
                }
            }
        });
    }

    async fn send_control(peer: &Peer, m: &Control) {
        let dc = lock(&peer.control).clone();
        if let (Some(dc), Ok(text)) = (dc, serde_json::to_string(m)) {
            let _ = dc.send_text(&text).await;
        }
    }

    async fn on_control(&self, peer: &Peer, m: Control) {
        match m {
            Control::Ping { id, t0 } => {
                let pong = Control::Pong {
                    id,
                    t0,
                    t1: clock_micros(),
                };
                Self::send_control(peer, &pong).await;
            }
            Control::Pong { t0, t1, .. } => lock(&peer.rx).clock.add(t0, t1, clock_micros()),
            // Only players may drive everyone's transport.
            Control::Play { at, position } if peer.info.can_play => {
                let local = lock(&peer.rx)
                    .clock
                    .to_local(at)
                    .unwrap_or_else(clock_micros);
                self.schedule(local, position);
            }
            Control::Stop if peer.info.can_play => (self.transport)(TransportCmd::Stop),
            Control::Play { .. } | Control::Stop => {}
        }
    }

    /// Starts this machine's transport so `position` comes out of the
    /// speakers at `at` (our jam clock).
    fn schedule(&self, at: i64, position: f64) {
        let out_latency = self.us(self.io.output_latency_frames());
        let device_frame = lock(&self.out_clock)
            .frame_at(at - out_latency)
            .unwrap_or(0);
        (self.transport)(TransportCmd::PlayAt {
            device_frame,
            position: (position.max(0.0) * f64::from(self.rate)).round() as u64,
        });
    }

    fn connected(&self) -> Vec<Arc<Peer>> {
        lock(&self.peers)
            .values()
            .filter(|p| lock(&p.rx).state == "connected")
            .cloned()
            .collect()
    }

    async fn play(&self, position: f64) {
        if !lock(&self.settings).can_play {
            // Listeners play along locally only.
            self.schedule(clock_micros(), position);
            return;
        }
        let peers = self.connected();
        let slowest = peers
            .iter()
            .filter_map(|p| lock(&p.rx).clock.rtt())
            .max()
            .unwrap_or(0);
        let at = clock_micros() + START_LEAD_US + slowest.min(1_000_000);
        for p in &peers {
            Self::send_control(p, &Control::Play { at, position }).await;
        }
        self.schedule(at, position);
    }

    async fn stop(&self) {
        if lock(&self.settings).can_play {
            for p in self.connected() {
                Self::send_control(&p, &Control::Stop).await;
            }
        }
        (self.transport)(TransportCmd::Stop);
    }

    /// Decodes a peer's packet and schedules it at the device frame where
    /// it should be heard.
    fn on_audio(&self, peer: &Peer, p: &AudioPacket) {
        if !peer.info.can_play {
            // Listeners (viewers) never send; ignore anything that claims to.
            return;
        }
        let now = clock_micros();
        let out = lock(&self.out_clock).clone();
        let settings = lock(&self.settings).clone();
        let out_latency = self.us(self.io.output_latency_frames());
        let n = packet_frames(self.rate);
        let max_delay = (self.io.playout.capacity() as i64 - 2 * n as i64) * 1_000_000
            / i64::from(self.rate)
            - 500_000;

        let mut rx = lock(&peer.rx);
        let PeerRx {
            clock,
            lateness,
            delay,
            streams,
            last_packet,
            late,
            lost,
            peak,
            ..
        } = &mut *rx;
        *last_packet = Some(now);
        let Some(played) = clock.to_local(p.time) else {
            return; // No clock sync yet: can't place it.
        };
        lateness.observe(now, now - played);
        let target = playout_delay(
            settings.mode,
            lateness.worst().unwrap_or(0),
            out_latency,
            settings.bar_us,
        );
        let d = delay.update(target.min(max_delay));
        let Some(frame) = out.frame_at(played + d - out_latency) else {
            return;
        };

        let st = &mut streams[p.stream.index()];
        if st.decoder.is_none() {
            match Decoder::new() {
                Ok(dec) => st.decoder = Some(dec),
                Err(_) => return,
            }
            st.l = vec![0.0; n];
            st.r = vec![0.0; n];
        }
        if let Some(expected) = st.next_seq {
            let behind = expected.wrapping_sub(p.seq);
            if behind != 0 && behind < u32::MAX / 2 {
                *late += 1; // Older than one already played.
                return;
            }
            let missing = p.seq.wrapping_sub(expected);
            if missing > 0 {
                *lost += u64::from(missing);
                if missing <= MAX_CONCEALED {
                    if let (Some(mut at), Some(dec)) = (st.next_frame, st.decoder.as_mut()) {
                        for _ in 0..missing {
                            if dec.decode(None, &mut st.l, &mut st.r).is_ok() {
                                self.io.playout.add(at, &st.l, &st.r);
                            }
                            at += n as u64;
                        }
                        st.next_frame = Some(at);
                    }
                } else {
                    st.next_frame = None;
                }
            }
        }
        let Some(dec) = st.decoder.as_mut() else {
            return;
        };
        if dec.decode(Some(p.opus), &mut st.l, &mut st.r).is_err() {
            return;
        }
        let tolerance = (CONTINUITY_US * i64::from(self.rate) / 1_000_000) as u64;
        let at = match st.next_frame {
            Some(next) if next.abs_diff(frame) <= tolerance => next,
            _ => frame,
        };
        if self.io.playout.add(at, &st.l, &st.r) > 0 {
            *late += 1;
        }
        st.next_frame = Some(at + n as u64);
        st.next_seq = Some(p.seq.wrapping_add(1));
        for s in st.l.iter().chain(st.r.iter()) {
            *peak = peak.max(s.abs());
        }
    }

    fn stats(&self) -> JamStats {
        let settings = lock(&self.settings).clone();
        let now = clock_micros();
        let mut peers: Vec<PeerStats> = lock(&self.peers)
            .values()
            .map(|p| {
                let mut rx = lock(&p.rx);
                let delay = rx.delay.get();
                PeerStats {
                    id: p.info.id.clone(),
                    name: p.info.name.clone(),
                    can_play: p.info.can_play,
                    state: rx.state.clone(),
                    rtt_ms: rx.clock.rtt().map(|r| r as f64 / 1000.0),
                    clock_offset_ms: rx.clock.offset().map(|o| o as f64 / 1000.0),
                    delay_ms: delay.map(|d| d as f64 / 1000.0),
                    bars: match (settings.mode, delay) {
                        (JamMode::Bar, Some(d)) => {
                            Some((d as f64 / settings.bar_us.max(1) as f64).round() as u32)
                        }
                        _ => None,
                    },
                    receiving: rx.last_packet.is_some_and(|t| now - t < 500_000),
                    late_packets: rx.late,
                    lost_packets: rx.lost,
                    peak: std::mem::take(&mut rx.peak),
                }
            })
            .collect();
        peers.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
        JamStats {
            mode: settings.mode,
            can_play: settings.can_play,
            send_input: settings.send_input,
            bar_ms: settings.bar_us as f64 / 1000.0,
            output_latency_ms: self.us(self.io.output_latency_frames()) as f64 / 1000.0,
            peers,
        }
    }
}

/// Measures the clock offset to a peer: quickly at first, then once a second.
async fn ping_loop(inner: Weak<Inner>, peer: Weak<Peer>) {
    let mut id = 0u32;
    loop {
        let wait = if id < 20 { 100 } else { 1000 };
        tokio::time::sleep(Duration::from_millis(wait)).await;
        let (Some(inner), Some(peer)) = (inner.upgrade(), peer.upgrade()) else {
            return;
        };
        if inner.closed.load(Ordering::Relaxed) {
            return;
        }
        if lock(&peer.control).is_none() {
            continue;
        }
        id = id.wrapping_add(1);
        Inner::send_control(
            &peer,
            &Control::Ping {
                id,
                t0: clock_micros(),
            },
        )
        .await;
    }
}

/// One of this player's outgoing streams.
struct TxStream {
    stream: Stream,
    cursor: Option<u64>,
    encoder: Option<Encoder>,
    seq: u32,
    silent_run: u32,
    l: Vec<f32>,
    r: Vec<f32>,
}

impl TxStream {
    fn new(stream: Stream, frames: usize) -> Self {
        Self {
            stream,
            cursor: None,
            encoder: None,
            seq: 0,
            silent_run: 0,
            l: vec![0.0; frames],
            r: vec![0.0; frames],
        }
    }

    /// Encodes every whole packet written to `ring` since last time.
    /// `time_of` stamps a packet by its first frame.
    fn pump(
        &mut self,
        ring: &FrameRing,
        enabled: bool,
        time_of: impl Fn(u64) -> Option<i64>,
        out: &mut Vec<Vec<u8>>,
    ) {
        let written = ring.written();
        if !enabled {
            self.cursor = None;
            return;
        }
        let n = self.l.len() as u64;
        let cursor = self.cursor.get_or_insert(written);
        if written.saturating_sub(*cursor) > ring.capacity() / 2 {
            *cursor = written; // Fell far behind (a stall): skip to now.
        }
        while *cursor + n <= written {
            let start = *cursor;
            if !ring.read(start, &mut self.l, &mut self.r) {
                *cursor = ring.written();
                break;
            }
            *cursor += n;
            let loud = self
                .l
                .iter()
                .chain(self.r.iter())
                .any(|s| s.abs() > SILENCE);
            if loud {
                self.silent_run = 0;
            } else {
                self.silent_run += 1;
                if self.silent_run > SILENCE_HANGOVER {
                    continue;
                }
            }
            let Some(time) = time_of(start) else {
                continue;
            };
            if self.encoder.is_none() {
                match Encoder::new() {
                    Ok(e) => self.encoder = Some(e),
                    Err(e) => {
                        log::error!("jam encoder: {e}");
                        return;
                    }
                }
            }
            let Some(enc) = self.encoder.as_mut() else {
                return;
            };
            let time = time - enc.delay_us();
            if let Ok(opus) = enc.encode(&self.l, &self.r) {
                out.push(
                    AudioPacket {
                        stream: self.stream,
                        seq: self.seq,
                        time,
                        opus,
                    }
                    .encode(),
                );
                self.seq = self.seq.wrapping_add(1);
            }
        }
    }
}

/// Every few ms: follow the device clocks, encode new audio, send it.
async fn send_loop(inner: Arc<Inner>) {
    let n = packet_frames(inner.rate);
    let mut live = TxStream::new(Stream::Live, n);
    let mut input = TxStream::new(Stream::Input, n);
    let mut in_clock = StreamClock::new(inner.rate);
    let mut tick = tokio::time::interval(SEND_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut packets = Vec::new();
    loop {
        tick.tick().await;
        if inner.closed.load(Ordering::Relaxed) {
            return;
        }
        let io = &inner.io;
        if let Some((frame, time)) = io.output_clock.read() {
            lock(&inner.out_clock).observe(frame, time);
        }
        if let Some((frame, time)) = io.input_clock.read() {
            in_clock.observe(frame, time);
        }
        let settings = lock(&inner.settings).clone();
        let targets: Vec<Arc<dyn DataChannel>> = inner
            .connected()
            .iter()
            .filter_map(|p| lock(&p.audio).clone())
            .collect();
        let sending = settings.can_play && !targets.is_empty();
        let out_clock = lock(&inner.out_clock).clone();
        let out_latency = inner.us(io.output_latency_frames());
        let in_latency = inner.us(io.input_latency_frames());

        packets.clear();
        // The live track is stamped when it reaches the speakers...
        live.pump(
            &io.live,
            sending,
            |f| out_clock.time_of(f).map(|t| t + out_latency),
            &mut packets,
        );
        // ...the input when it was played, which is when the player heard
        // the song they were playing along to.
        input.pump(
            &io.input,
            sending && settings.send_input && io.input_active(),
            |f| in_clock.time_of(f).map(|t| t - in_latency),
            &mut packets,
        );
        for p in &packets {
            for dc in &targets {
                let _ = dc.send(BytesMut::from(&p[..])).await;
            }
        }
    }
}
