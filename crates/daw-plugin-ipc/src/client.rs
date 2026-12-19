//! Starting a host process and talking to it.

use crate::protocol::{Envelope, Event, Message, Reply, Request};
use crate::shm::{
    shm_dir, Mapping, ShmEvent, Transport, FLAG_OFFLINE, FLAG_PLAYING, MAX_BLOCK, MAX_EVENTS,
};
use crate::signal::Signal;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("couldn't start the plugin host: {0}")]
    Spawn(std::io::Error),
    #[error("the plugin host exited")]
    Exited,
    #[error("the plugin host didn't answer in time")]
    Timeout,
    #[error("{0}")]
    Plugin(String),
}

/// Something a host reported on its own.
#[derive(Debug, Clone, PartialEq)]
pub enum HostEvent {
    Plugin(Event),
    /// The process is gone (crashed, killed, or shut down).
    Exited,
}

type Pending = Arc<Mutex<HashMap<u64, mpsc::Sender<Result<Reply, String>>>>>;

/// What the audio side shares with the control side.
struct RtShared {
    map: Mapping,
    signal: Signal,
    /// The process is gone; the audio thread stops waiting for it.
    dead: AtomicBool,
    /// Blocks the host didn't finish in time.
    late: AtomicU32,
    sample_rate: AtomicU32,
}

/// A running host process with (at most) one plugin in it.
pub struct HostProcess {
    child: Mutex<Child>,
    stdin: Mutex<ChildStdin>,
    next_id: AtomicU64,
    pending: Pending,
    rt: Arc<RtShared>,
}

static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl HostProcess {
    /// Starts `exe` (the host binary). `on_event` runs on a reader thread
    /// for every event, and once with [`HostEvent::Exited`] at the end.
    pub fn spawn(
        exe: &Path,
        on_event: impl Fn(HostEvent) + Send + 'static,
    ) -> Result<Self, HostError> {
        let n = NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed);
        let path = shm_dir().join(format!("cdaw-{:x}-{n:x}.shm", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let map = Mapping::create(&path).map_err(HostError::Spawn)?;
        let (signal, signal_name) = Signal::create_unique(n).map_err(HostError::Spawn)?;

        let mut child = Command::new(exe)
            .arg("serve")
            .arg(&path)
            .arg(&signal_name)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(HostError::Spawn)?;
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let rt = Arc::new(RtShared {
            map,
            signal,
            dead: AtomicBool::new(false),
            late: AtomicU32::new(0),
            sample_rate: AtomicU32::new(48_000),
        });
        let pending: Pending = Arc::default();

        let reader_rt = Arc::clone(&rt);
        let reader_pending = Arc::clone(&pending);
        std::thread::Builder::new()
            .name("plugin-host-reader".into())
            .spawn(move || {
                let mut first = true;
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    if first {
                        // The host maps both before it says anything, so the
                        // names can go now (nothing leaks if the app dies).
                        reader_rt.map.unlink();
                        reader_rt.signal.unlink();
                        first = false;
                    }
                    match serde_json::from_str::<Message>(&line) {
                        Ok(Message::Reply { id, result }) => {
                            if let Some(tx) = lock(&reader_pending).remove(&id) {
                                let _ = tx.send(result.into());
                            }
                        }
                        Ok(Message::Event { event }) => on_event(HostEvent::Plugin(event)),
                        Err(e) => log::warn!("plugin host sent something unreadable ({e}): {line}"),
                    }
                }
                reader_rt.dead.store(true, Ordering::Release);
                // Fail every request still waiting.
                lock(&reader_pending).clear();
                on_event(HostEvent::Exited);
            })
            .map_err(HostError::Spawn)?;

        Ok(Self {
            child: Mutex::new(child),
            stdin: Mutex::new(stdin),
            next_id: AtomicU64::new(1),
            pending,
            rt,
        })
    }

    pub fn is_alive(&self) -> bool {
        !self.rt.dead.load(Ordering::Acquire)
    }

    /// Blocks the host didn't finish in time since the last call.
    pub fn take_late_blocks(&self) -> u32 {
        self.rt.late.swap(0, Ordering::Relaxed)
    }

    fn write(&self, id: u64, request: Request) -> Result<(), HostError> {
        let mut line = serde_json::to_string(&Envelope { id, request }).expect("serializable");
        line.push('\n');
        let mut stdin = lock(&self.stdin);
        stdin
            .write_all(line.as_bytes())
            .and_then(|_| stdin.flush())
            .map_err(|_| HostError::Exited)
    }

    /// Sends a request that has no reply (`SetParams`).
    pub fn send(&self, request: Request) -> Result<(), HostError> {
        if !self.is_alive() {
            return Err(HostError::Exited);
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.write(id, request)
    }

    /// Sends a request and waits for its reply.
    pub fn call(&self, request: Request, timeout: Duration) -> Result<Reply, HostError> {
        if !self.is_alive() {
            return Err(HostError::Exited);
        }
        if let Request::Load { sample_rate, .. } = &request {
            self.rt
                .sample_rate
                .store(*sample_rate as u32, Ordering::Relaxed);
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        lock(&self.pending).insert(id, tx);
        if let Err(e) = self.write(id, request) {
            lock(&self.pending).remove(&id);
            return Err(e);
        }
        match rx.recv_timeout(timeout) {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(message)) => Err(HostError::Plugin(message)),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(HostError::Exited),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                lock(&self.pending).remove(&id);
                Err(if self.is_alive() {
                    HostError::Timeout
                } else {
                    HostError::Exited
                })
            }
        }
    }

    /// The audio-thread handle. `offline` waits as long as the plugin
    /// needs instead of giving up at the block's deadline.
    pub fn rt(&self, offline: bool) -> RtPlugin {
        RtPlugin {
            shared: Arc::clone(&self.rt),
            offline,
        }
    }

    /// Asks the host to exit, then makes sure it has.
    pub fn shutdown(&self, grace: Duration) {
        if self.is_alive() {
            let _ = self.call(Request::Shutdown, grace);
        }
        self.wake_audio_loop_to_quit();
        let deadline = Instant::now() + grace;
        let mut child = lock(&self.child);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
            }
        }
    }

    /// Kills the process at once (a hung plugin).
    pub fn kill(&self) {
        let mut child = lock(&self.child);
        let _ = child.kill();
        let _ = child.wait();
    }

    fn wake_audio_loop_to_quit(&self) {
        self.rt.map.header().quit.store(1, Ordering::Release);
        self.rt.signal.post();
    }
}

impl Drop for HostProcess {
    fn drop(&mut self) {
        self.shutdown(Duration::from_secs(2));
    }
}

/// What happened to one block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtOutcome {
    /// The plugin's output is in the buffers.
    Processed,
    /// The plugin didn't finish in time (or is still busy with an earlier
    /// block); the buffers are untouched.
    Late,
    /// The host process is gone; the buffers are untouched.
    Dead,
}

/// The audio thread's handle on one plugin. Cheap to clone; every clone
/// drives the same instance, so only one thread may process at a time.
#[derive(Clone)]
pub struct RtPlugin {
    shared: Arc<RtShared>,
    offline: bool,
}

/// How long the audio thread waits, as a share of the block's duration.
const REALTIME_BUDGET: f64 = 0.75;
const OFFLINE_TIMEOUT: Duration = Duration::from_secs(20);

impl RtPlugin {
    pub fn is_dead(&self) -> bool {
        self.shared.dead.load(Ordering::Acquire)
    }

    /// The block counters (request, response, blocks processed), for
    /// diagnosing a host that stopped answering.
    pub fn counters(&self) -> (u32, u32, u64) {
        let h = self.shared.map.header();
        (
            h.request.load(Ordering::Acquire),
            h.response.load(Ordering::Acquire),
            h.processed.load(Ordering::Relaxed),
        )
    }

    /// Latency the plugin last reported, in frames.
    pub fn latency(&self) -> u32 {
        self.shared.map.header().latency.load(Ordering::Relaxed)
    }

    /// Runs one block through the plugin in place. `left`/`right` carry
    /// the input (silence for an instrument) and receive the output.
    ///
    /// Real-time safe: no allocation or locks; one `sem_post`, then a
    /// bounded spin (most of one block's duration).
    pub fn process(
        &self,
        left: &mut [f32],
        right: &mut [f32],
        events: &[ShmEvent],
        transport: &Transport,
    ) -> RtOutcome {
        self.process_by(left, right, events, transport, None)
    }

    /// Like [`RtPlugin::process`], but gives up at `deadline` if that comes
    /// first. The engine passes one deadline for the whole audio callback,
    /// so several slow plugins can't add up to a missed callback.
    pub fn process_by(
        &self,
        left: &mut [f32],
        right: &mut [f32],
        events: &[ShmEvent],
        transport: &Transport,
        deadline: Option<Instant>,
    ) -> RtOutcome {
        if self.is_dead() {
            return RtOutcome::Dead;
        }
        let map = &self.shared.map;
        let header = map.header();
        let frames = left.len().min(right.len()).min(MAX_BLOCK);
        // A late block may still be in the host's hands.
        let mut prev = header.request.load(Ordering::Relaxed);
        if header.response.load(Ordering::Acquire) != prev {
            if !self.offline || !self.wait_for(prev) {
                self.shared.late.fetch_add(1, Ordering::Relaxed);
                return RtOutcome::Late;
            }
            prev = header.request.load(Ordering::Relaxed);
        }

        let s = map.ptr();
        let n_events = events.len().min(MAX_EVENTS);
        // SAFETY: response == request, so the host isn't touching the block.
        unsafe {
            let shared = &mut *s;
            shared.input[0][..frames].copy_from_slice(&left[..frames]);
            shared.input[1][..frames].copy_from_slice(&right[..frames]);
            shared.events[..n_events].copy_from_slice(&events[..n_events]);
            shared.transport = *transport;
        }
        header.frames.store(frames as u32, Ordering::Relaxed);
        header.event_count.store(n_events as u32, Ordering::Relaxed);
        let mut flags = 0;
        if transport.playing {
            flags |= FLAG_PLAYING;
        }
        if self.offline {
            flags |= FLAG_OFFLINE;
        }
        header.flags.store(flags, Ordering::Relaxed);
        let seq = prev.wrapping_add(1);
        header.request.store(seq, Ordering::Release);
        self.shared.signal.post();

        let done = if self.offline {
            self.wait_for(seq)
        } else {
            let rate = self.shared.sample_rate.load(Ordering::Relaxed).max(1);
            let own = Instant::now()
                + Duration::from_secs_f64(frames as f64 / f64::from(rate) * REALTIME_BUDGET);
            self.spin_until(seq, deadline.map_or(own, |d| d.min(own)))
        };
        if !done {
            if self.is_dead() {
                return RtOutcome::Dead;
            }
            self.shared.late.fetch_add(1, Ordering::Relaxed);
            return RtOutcome::Late;
        }
        // SAFETY: the host published `seq`, so the output is complete and
        // it won't touch the block until the next request.
        unsafe {
            let shared = &*s;
            left[..frames].copy_from_slice(&shared.output[0][..frames]);
            right[..frames].copy_from_slice(&shared.output[1][..frames]);
        }
        RtOutcome::Processed
    }

    fn spin_until(&self, seq: u32, deadline: Instant) -> bool {
        let header = self.shared.map.header();
        let mut spins = 0u32;
        loop {
            if header.response.load(Ordering::Acquire) == seq {
                return true;
            }
            spins = spins.wrapping_add(1);
            if spins.is_multiple_of(64) && (Instant::now() > deadline || self.is_dead()) {
                return false;
            }
            std::hint::spin_loop();
        }
    }

    /// Offline: wait without burning a core.
    fn wait_for(&self, seq: u32) -> bool {
        let header = self.shared.map.header();
        let start = Instant::now();
        let mut spins = 0u32;
        while header.response.load(Ordering::Acquire) != seq {
            if self.is_dead() || start.elapsed() > OFFLINE_TIMEOUT {
                return false;
            }
            spins += 1;
            if spins < 2000 {
                std::hint::spin_loop();
            } else {
                std::thread::yield_now();
            }
        }
        true
    }
}
