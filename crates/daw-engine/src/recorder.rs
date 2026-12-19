//! The recorder thread: drains the input ring and writes takes to disk.
//!
//! It always drains, recording or not, so the ring never fills, and keeps
//! the last second of input in memory. When a take starts it begins writing
//! from an exact input frame number, taking the first frames from that
//! history if they have already been drained. Takes are written as raw
//! interleaved little-endian `f32`; [`crate::recording`] turns them into
//! clips.

use rtrb::Consumer;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

/// How often the recorder wakes to drain the ring.
const DRAIN_INTERVAL: Duration = Duration::from_millis(5);

/// A finished raw take on disk.
#[derive(Debug, Clone, PartialEq)]
pub struct RawTake {
    pub path: PathBuf,
    pub channels: usize,
    pub sample_rate: u32,
    /// Input frame number of the file's first frame.
    pub first_input_frame: u64,
    pub frames: u64,
}

enum Cmd {
    /// A new input stream: its ring, channel count and rate, and the value
    /// of `captured_frames` before it started.
    Source {
        ring: Consumer<f32>,
        channels: usize,
        sample_rate: u32,
        base_frame: u64,
    },
    /// The input stream stopped.
    NoSource,
    Start {
        from_input_frame: u64,
        path: PathBuf,
        reply: Sender<io::Result<()>>,
    },
    /// Stop once input up to `until_input_frame` has been written (or
    /// `wait` has passed).
    Stop {
        until_input_frame: u64,
        wait: Duration,
        reply: Sender<io::Result<RawTake>>,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum RecorderError {
    #[error("no audio input is selected")]
    NoInput,
    #[error("not recording")]
    NotRecording,
    #[error("the recorder thread stopped")]
    Gone,
    #[error("could not write the recording: {0}")]
    Io(#[from] io::Error),
}

/// Handle to the recorder thread.
pub struct Recorder {
    cmds: Sender<Cmd>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Recorder {
    pub fn spawn() -> Self {
        let (tx, rx) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("recorder".into())
            .spawn(move || Worker::new().run(&rx))
            .expect("spawn recorder thread");
        Self {
            cmds: tx,
            thread: Some(thread),
        }
    }

    /// Switches to a new input stream's ring. `base_frame` is
    /// `captured_frames` read before the stream started.
    pub fn set_source(
        &self,
        ring: Consumer<f32>,
        channels: usize,
        sample_rate: u32,
        base_frame: u64,
    ) {
        let _ = self.cmds.send(Cmd::Source {
            ring,
            channels,
            sample_rate,
            base_frame,
        });
    }

    pub fn clear_source(&self) {
        let _ = self.cmds.send(Cmd::NoSource);
    }

    /// Starts writing a take to `path`, from input frame `from_input_frame`.
    pub fn start(&self, from_input_frame: u64, path: PathBuf) -> Result<(), RecorderError> {
        let (reply, rx) = mpsc::channel();
        self.cmds
            .send(Cmd::Start {
                from_input_frame,
                path,
                reply,
            })
            .map_err(|_| RecorderError::Gone)?;
        match rx.recv().map_err(|_| RecorderError::Gone)? {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotConnected => Err(RecorderError::NoInput),
            Err(e) => Err(e.into()),
        }
    }

    /// Finishes the take, waiting up to `wait` for input up to
    /// `until_input_frame` to arrive.
    pub fn stop(&self, until_input_frame: u64, wait: Duration) -> Result<RawTake, RecorderError> {
        let (reply, rx) = mpsc::channel();
        self.cmds
            .send(Cmd::Stop {
                until_input_frame,
                wait,
                reply,
            })
            .map_err(|_| RecorderError::Gone)?;
        match rx.recv().map_err(|_| RecorderError::Gone)? {
            Ok(take) => Ok(take),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Err(RecorderError::NotRecording),
            Err(e) if e.kind() == io::ErrorKind::NotConnected => Err(RecorderError::NoInput),
            Err(e) => Err(e.into()),
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        // Closing the channel ends the worker loop.
        let (tx, _) = mpsc::channel();
        drop(std::mem::replace(&mut self.cmds, tx));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Source {
    ring: Consumer<f32>,
    channels: usize,
    sample_rate: u32,
}

struct Take {
    out: BufWriter<File>,
    path: PathBuf,
    first_input_frame: u64,
    frames: u64,
}

impl Take {
    /// Appends the frames of `samples` (which start at input frame `at`)
    /// that belong to this take.
    fn write_from(&mut self, at: u64, samples: &[f32], channels: usize) -> io::Result<()> {
        let next = self.first_input_frame + self.frames;
        let frames = (samples.len() / channels) as u64;
        if at + frames <= next {
            return Ok(());
        }
        let skip = next.saturating_sub(at) as usize * channels;
        write_samples(&mut self.out, &samples[skip..])?;
        self.frames += frames - (skip / channels) as u64;
        Ok(())
    }
}

struct Worker {
    source: Option<Source>,
    /// Input frame number of the next frame drained from the ring.
    drained: u64,
    /// Recent input (interleaved), ending at `drained`.
    history: VecDeque<f32>,
    take: Option<Take>,
    /// First write error of the current take, reported at stop.
    error: Option<io::Error>,
    scratch: Vec<f32>,
}

impl Worker {
    fn new() -> Self {
        Self {
            source: None,
            drained: 0,
            history: VecDeque::new(),
            take: None,
            error: None,
            scratch: Vec::new(),
        }
    }

    fn run(mut self, cmds: &Receiver<Cmd>) {
        loop {
            match cmds.recv_timeout(DRAIN_INTERVAL) {
                Ok(cmd) => self.handle(cmd),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.drain();
        }
    }

    fn channels(&self) -> usize {
        self.source.as_ref().map_or(1, |s| s.channels)
    }

    fn history_frames(&self) -> u64 {
        (self.history.len() / self.channels()) as u64
    }

    fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Source {
                ring,
                channels,
                sample_rate,
                base_frame,
            } => {
                // A take can't span devices with different channel layouts.
                self.finish_take();
                self.source = Some(Source {
                    ring,
                    channels: channels.max(1),
                    sample_rate,
                });
                self.drained = base_frame;
                self.history.clear();
            }
            Cmd::NoSource => {
                self.drain();
                self.finish_take();
                self.source = None;
                self.history.clear();
            }
            Cmd::Start {
                from_input_frame,
                path,
                reply,
            } => {
                let _ = reply.send(self.start(from_input_frame, path));
            }
            Cmd::Stop {
                until_input_frame,
                wait,
                reply,
            } => {
                let deadline = Instant::now() + wait;
                while self.take.is_some()
                    && self.drained < until_input_frame
                    && Instant::now() < deadline
                {
                    self.drain();
                    thread::sleep(Duration::from_millis(1));
                }
                self.drain();
                let _ = reply.send(self.stop());
            }
        }
    }

    fn start(&mut self, from: u64, path: PathBuf) -> io::Result<()> {
        if self.source.is_none() {
            return Err(io::Error::new(io::ErrorKind::NotConnected, "no input"));
        }
        self.finish_take();
        self.error = None;
        let out = BufWriter::with_capacity(1 << 18, File::create(&path)?);
        let ch = self.channels();
        let oldest = self.drained - self.history_frames();
        // Frames before `oldest` are gone; frames after `drained` are written
        // as they arrive.
        let first = from.max(oldest);
        let mut take = Take {
            out,
            path,
            first_input_frame: first,
            frames: 0,
        };
        let history: Vec<f32> = self.history.iter().copied().collect();
        take.write_from(oldest, &history, ch)?;
        self.take = Some(take);
        Ok(())
    }

    fn stop(&mut self) -> io::Result<RawTake> {
        let Some(mut take) = self.take.take() else {
            return Err(io::Error::new(io::ErrorKind::NotFound, "not recording"));
        };
        take.out.flush()?;
        if let Some(e) = self.error.take() {
            return Err(e);
        }
        let source = self.source.as_ref();
        Ok(RawTake {
            path: take.path,
            channels: self.channels(),
            sample_rate: source.map_or(0, |s| s.sample_rate),
            first_input_frame: take.first_input_frame,
            frames: take.frames,
        })
    }

    fn finish_take(&mut self) {
        if let Some(mut take) = self.take.take() {
            let _ = take.out.flush();
        }
    }

    fn drain(&mut self) {
        let Some(source) = self.source.as_mut() else {
            return;
        };
        let ch = source.channels;
        // Only whole frames; the feed pushes whole frames, so the remainder
        // is always zero, but don't rely on it.
        let available = source.ring.slots() / ch * ch;
        if available == 0 {
            return;
        }
        let Ok(chunk) = source.ring.read_chunk(available) else {
            return;
        };
        self.scratch.clear();
        let (a, b) = chunk.as_slices();
        self.scratch.extend_from_slice(a);
        self.scratch.extend_from_slice(b);
        chunk.commit_all();

        let frames = (self.scratch.len() / ch) as u64;
        self.drained += frames;
        if let Some(take) = self.take.as_mut() {
            if let Err(e) = take.write_from(self.drained - frames, &self.scratch, ch) {
                self.error.get_or_insert(e);
            }
        }

        self.history.extend(self.scratch.iter().copied());
        let keep = source.sample_rate.max(1) as usize * ch;
        if self.history.len() > keep {
            self.history.drain(..self.history.len() - keep);
        }
    }
}

fn write_samples(out: &mut impl Write, samples: &[f32]) -> io::Result<()> {
    for s in samples {
        out.write_all(&s.to_le_bytes())?;
    }
    Ok(())
}

/// Reads a raw take back, all channels interleaved.
pub fn read_raw(path: &std::path::Path) -> io::Result<Vec<f32>> {
    let bytes = std::fs::read(path)?;
    Ok(bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&b| f32::from_le_bytes(b))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{input_ring, InputFeed, InputShared};
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    fn temp_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("daw-recorder-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    /// Feeds frames numbered by their input index (value = index) on
    /// channel 0 and minus that on channel 1.
    fn feed_frames(feed: &mut InputFeed, from: u64, count: u64) {
        let buf: Vec<f32> = (from..from + count)
            .flat_map(|i| [i as f32, -(i as f32)])
            .collect();
        feed.push(&buf, 0);
    }

    fn wait_for_drain() {
        thread::sleep(DRAIN_INTERVAL * 4);
    }

    #[test]
    fn records_from_an_exact_input_frame_including_already_drained_history() {
        let shared = Arc::new(InputShared::default());
        let recorder = Recorder::spawn();
        let (tx, rx) = input_ring(2, 1000);
        recorder.set_source(rx, 2, 1000, 0);
        let mut feed = InputFeed::new(tx, Arc::clone(&shared), 2);

        feed_frames(&mut feed, 0, 300);
        wait_for_drain();
        // Start from frame 250, which the recorder has already drained.
        let path = temp_path("history.raw");
        recorder.start(250, path.clone()).unwrap();
        feed_frames(&mut feed, 300, 200);
        let take = recorder.stop(500, Duration::from_secs(1)).unwrap();

        assert_eq!(take.first_input_frame, 250);
        assert_eq!(take.frames, 250);
        assert_eq!((take.channels, take.sample_rate), (2, 1000));
        let samples = read_raw(&path).unwrap();
        assert_eq!(samples.len(), 500);
        assert_eq!(&samples[..4], &[250.0, -250.0, 251.0, -251.0]);
        assert_eq!(samples[498], 499.0);
    }

    #[test]
    fn stop_waits_for_late_input() {
        let shared = Arc::new(InputShared::default());
        let recorder = Arc::new(Recorder::spawn());
        let (tx, rx) = input_ring(2, 1000);
        recorder.set_source(rx, 2, 1000, 0);
        let mut feed = InputFeed::new(tx, Arc::clone(&shared), 2);
        let path = temp_path("late.raw");
        recorder.start(0, path).unwrap();
        feed_frames(&mut feed, 0, 100);

        let late = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            feed_frames(&mut feed, 100, 100);
        });
        let take = recorder.stop(200, Duration::from_secs(2)).unwrap();
        late.join().unwrap();
        assert_eq!(take.frames, 200);
    }

    #[test]
    fn errors_without_input_or_take() {
        let recorder = Recorder::spawn();
        assert!(matches!(
            recorder.start(0, temp_path("none.raw")),
            Err(RecorderError::NoInput)
        ));
        assert!(matches!(
            recorder.stop(0, Duration::ZERO),
            Err(RecorderError::NotRecording)
        ));
    }

    #[test]
    fn a_new_source_continues_the_frame_count() {
        let shared = Arc::new(InputShared::default());
        let recorder = Recorder::spawn();
        let (tx, rx) = input_ring(2, 1000);
        recorder.set_source(rx, 2, 1000, 0);
        let mut feed = InputFeed::new(tx, Arc::clone(&shared), 2);
        feed_frames(&mut feed, 0, 100);
        drop(feed);
        wait_for_drain();

        let base = shared.captured_frames.load(Ordering::Acquire);
        let (tx, rx) = input_ring(1, 1000);
        recorder.set_source(rx, 1, 1000, base);
        let mut feed = InputFeed::new(tx, Arc::clone(&shared), 1);
        let path = temp_path("second.raw");
        recorder.start(base, path.clone()).unwrap();
        feed.push(&[7.0, 8.0, 9.0], 0);
        let take = recorder.stop(base + 3, Duration::from_secs(1)).unwrap();
        assert_eq!((take.first_input_frame, take.frames), (100, 3));
        assert_eq!(read_raw(&path).unwrap(), vec![7.0, 8.0, 9.0]);
    }
}
