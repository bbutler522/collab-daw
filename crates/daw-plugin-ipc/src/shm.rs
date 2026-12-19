//! The shared-memory block one plugin instance's audio goes through.
//!
//! The app maps a file, the host maps the same file, and both see one
//! [`Shared`] struct. The protocol is a single-slot handshake:
//!
//! 1. The app's audio thread writes the input audio, the events and the
//!    transport, then stores `request = n` (release) and posts the
//!    semaphore.
//! 2. The host wakes, sees `request` move (acquire), runs the plugin,
//!    writes the output and stores `response = n` (release).
//! 3. The app spins until `response == n` (acquire) or its deadline passes.
//!
//! The app only writes the block while `response == request`, so the host
//! never reads a half-written block, even after a late reply.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// Most frames in one block. Matches the renderer's block size.
pub const MAX_BLOCK: usize = 2048;
/// Most note events in one block; more are dropped.
pub const MAX_EVENTS: usize = 512;

const MAGIC: u32 = 0x5741_4443; // "CDAW"
pub const LAYOUT_VERSION: u32 = 2;

/// `Header::flags`: the transport is rolling.
pub const FLAG_PLAYING: u32 = 1;
/// `Header::flags`: rendering offline (freezing), not in real time.
pub const FLAG_OFFLINE: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum EventKind {
    #[default]
    NoteOn = 0,
    NoteOff = 1,
    /// Silence every voice (stop, seek), with no release tail.
    AllNotesOff = 2,
    /// Set parameter `param` to `value` (automation), in the plugin's own
    /// units (plain for CLAP, normalized for VST3).
    ParamValue = 3,
}

/// A note or parameter event at a frame offset into the block.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[repr(C)]
pub struct ShmEvent {
    pub offset: u32,
    pub kind: u8,
    pub channel: u8,
    pub key: u8,
    pub velocity: u8,
    /// [`EventKind::ParamValue`]: the parameter id.
    pub param: u32,
    pub _pad: u32,
    /// [`EventKind::ParamValue`]: the value.
    pub value: f64,
}

impl ShmEvent {
    pub fn note_on(offset: u32, key: u8, velocity: u8) -> Self {
        Self {
            offset,
            kind: EventKind::NoteOn as u8,
            channel: 0,
            key,
            velocity,
            ..Default::default()
        }
    }

    pub fn note_off(offset: u32, key: u8) -> Self {
        Self {
            offset,
            kind: EventKind::NoteOff as u8,
            channel: 0,
            key,
            velocity: 0,
            ..Default::default()
        }
    }

    pub fn all_notes_off(offset: u32) -> Self {
        Self {
            offset,
            kind: EventKind::AllNotesOff as u8,
            ..Default::default()
        }
    }

    pub fn param(offset: u32, param: u32, value: f64) -> Self {
        Self {
            offset,
            kind: EventKind::ParamValue as u8,
            param,
            value,
            ..Default::default()
        }
    }

    pub fn kind(&self) -> EventKind {
        match self.kind {
            1 => EventKind::NoteOff,
            2 => EventKind::AllNotesOff,
            3 => EventKind::ParamValue,
            _ => EventKind::NoteOn,
        }
    }
}

/// Where the song is at the start of a block, for tempo-synced plugins.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[repr(C)]
pub struct Transport {
    pub playing: bool,
    /// Timeline position in frames.
    pub frame: u64,
    pub tempo: f64,
    /// Position in quarter notes.
    pub beats: f64,
    /// Where the current bar started, in quarter notes.
    pub bar_start_beats: f64,
    /// Zero-based.
    pub bar_number: i32,
    pub time_sig: [u16; 2],
}

#[repr(C)]
pub struct Header {
    magic: u32,
    version: u32,
    /// Bumped by the app for each block (and once by the host to quit).
    pub request: AtomicU32,
    /// Set by the host to the request it finished.
    pub response: AtomicU32,
    /// Nonzero tells the host to exit its audio loop.
    pub quit: AtomicU32,
    pub frames: AtomicU32,
    pub event_count: AtomicU32,
    pub flags: AtomicU32,
    /// Latency the plugin reports, in frames (host writes).
    pub latency: AtomicU32,
    /// Blocks the plugin has processed (host writes).
    pub processed: AtomicU64,
}

/// Everything in the mapping. Plain fields are only touched by the side
/// that currently owns the block (see the module docs).
#[repr(C)]
pub struct Shared {
    pub header: Header,
    pub transport: Transport,
    pub events: [ShmEvent; MAX_EVENTS],
    pub input: [[f32; MAX_BLOCK]; 2],
    pub output: [[f32; MAX_BLOCK]; 2],
}

pub const SHARED_SIZE: usize = std::mem::size_of::<Shared>();

/// A mapped [`Shared`] block.
pub struct Mapping {
    map: memmap2::MmapMut,
    path: PathBuf,
    /// Delete the file when dropped (the side that created it).
    owner: AtomicBool,
    _file: File,
}

// The mapping is only reached through raw pointers whose use the handshake
// orders; the struct itself is just an owner.
unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

/// A folder for mappings: RAM-backed `/dev/shm` on Linux, else the temp dir.
pub fn shm_dir() -> PathBuf {
    let dev_shm = Path::new("/dev/shm");
    if cfg!(target_os = "linux") && dev_shm.is_dir() {
        dev_shm.to_path_buf()
    } else {
        std::env::temp_dir()
    }
}

impl Mapping {
    /// Creates and zeroes a new block at `path`.
    pub fn create(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)?;
        file.set_len(SHARED_SIZE as u64)?;
        // SAFETY: we just created the file; nobody else maps it yet.
        let mut map = unsafe { memmap2::MmapMut::map_mut(&file)? };
        map.fill(0);
        let m = Self {
            map,
            path: path.to_path_buf(),
            owner: AtomicBool::new(true),
            _file: file,
        };
        // SAFETY: the mapping is SHARED_SIZE bytes, page aligned and zeroed.
        unsafe {
            let s = m.ptr();
            (*s).header.magic = MAGIC;
            (*s).header.version = LAYOUT_VERSION;
        }
        Ok(m)
    }

    /// Maps a block another process created.
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        if file.metadata()?.len() < SHARED_SIZE as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "mapping too small",
            ));
        }
        // SAFETY: the creator sized it; access is ordered by the handshake.
        let map = unsafe { memmap2::MmapMut::map_mut(&file)? };
        let m = Self {
            map,
            path: path.to_path_buf(),
            owner: AtomicBool::new(false),
            _file: file,
        };
        // SAFETY: size checked above.
        let (magic, version) = unsafe { ((*m.ptr()).header.magic, (*m.ptr()).header.version) };
        if magic != MAGIC || version != LAYOUT_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "mapping is from a different version of the app",
            ));
        }
        Ok(m)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The shared block. Callers follow the handshake in the module docs.
    pub fn ptr(&self) -> *mut Shared {
        self.map.as_ptr() as *mut Shared
    }

    pub fn header(&self) -> &Header {
        // SAFETY: the header is only atomics after creation.
        unsafe { &(*self.ptr()).header }
    }

    /// Removes the file early (unix keeps the mapping alive). Safe to call
    /// once the other side has mapped it.
    pub fn unlink(&self) {
        if self.owner.swap(false, Ordering::AcqRel) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        self.unlink();
    }
}

impl Header {
    pub fn is_idle(&self) -> bool {
        self.request.load(Ordering::Acquire) == self.response.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_and_open_share_memory() {
        let path = shm_dir().join(format!("cdaw-test-{}.shm", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let a = Mapping::create(&path).unwrap();
        let b = Mapping::open(&path).unwrap();
        a.header().request.store(5, Ordering::Release);
        unsafe { (*a.ptr()).input[1][3] = 0.25 };
        assert_eq!(b.header().request.load(Ordering::Acquire), 5);
        assert_eq!(unsafe { (*b.ptr()).input[1][3] }, 0.25);
        drop(b);
        drop(a);
        assert!(!path.exists(), "the creator removes the file");
    }

    #[test]
    fn refuses_foreign_files() {
        let path = shm_dir().join(format!("cdaw-test-bad-{}.shm", std::process::id()));
        std::fs::write(&path, vec![1u8; SHARED_SIZE]).unwrap();
        assert!(Mapping::open(&path).is_err());
        std::fs::remove_file(&path).unwrap();
    }
}
