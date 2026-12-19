//! CLAP hosting, written directly against the C API (`clap-sys`).

use crate::plugin::{AudioIo, EditorPlan, HostedPlugin, MainRequest};
use clap_sys::audio_buffer::clap_audio_buffer;
use clap_sys::entry::clap_plugin_entry;
use clap_sys::events::*;
use clap_sys::ext::audio_ports::*;
use clap_sys::ext::gui::*;
use clap_sys::ext::latency::*;
use clap_sys::ext::log::*;
use clap_sys::ext::note_ports::*;
use clap_sys::ext::params::*;
use clap_sys::ext::state::*;
use clap_sys::ext::thread_check::*;
use clap_sys::ext::timer_support::*;
use clap_sys::factory::plugin_factory::*;
use clap_sys::fixedpoint::{CLAP_BEATTIME_FACTOR, CLAP_SECTIME_FACTOR};
use clap_sys::host::clap_host;
use clap_sys::id::clap_id;
use clap_sys::plugin::*;
use clap_sys::process::*;
use clap_sys::stream::*;
use clap_sys::version::{clap_version_is_compatible, CLAP_VERSION};
use daw_plugin_ipc::protocol::{Event, LoadedPlugin, ParamInfo, PluginFormat, PluginInfo};
use daw_plugin_ipc::shm::EventKind;
use daw_plugin_ipc::MAX_BLOCK;
use raw_window_handle::RawWindowHandle;
use std::cell::UnsafeCell;
use std::ffi::{c_char, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The binary inside a plugin path: macOS `.clap` bundles keep it in
/// `Contents/MacOS`; elsewhere the path is the binary.
fn binary_path(path: &Path) -> PathBuf {
    if path.is_dir() {
        let macos = path.join("Contents/MacOS");
        if let Some(first) = std::fs::read_dir(&macos)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.is_file())
        {
            return first;
        }
    }
    path.to_path_buf()
}

unsafe fn cstr<'a>(p: *const c_char) -> &'a str {
    if p.is_null() {
        ""
    } else {
        CStr::from_ptr(p).to_str().unwrap_or("")
    }
}

/// An initialized CLAP entry point. Deinitialized and unloaded on drop.
struct Entry {
    entry: *const clap_plugin_entry,
    lib: Option<libloading::Library>,
}

impl Entry {
    fn open(path: &Path) -> Result<Self, String> {
        let binary = binary_path(path);
        // SAFETY: loading a plugin runs its initializers; that is the point.
        let lib = unsafe { libloading::Library::new(&binary) }
            .map_err(|e| format!("couldn't load {}: {e}", binary.display()))?;
        // SAFETY: CLAP's entry point is a static struct named clap_entry.
        let entry = unsafe {
            *lib.get::<*const clap_plugin_entry>(b"clap_entry\0")
                .map_err(|_| "not a CLAP plugin (no clap_entry)".to_string())?
        };
        if entry.is_null() {
            return Err("clap_entry is null".into());
        }
        // SAFETY: entry points at the plugin's static entry struct.
        unsafe {
            if !clap_version_is_compatible((*entry).clap_version) {
                return Err("made for an incompatible CLAP version".into());
            }
            let c_path = CString::new(path.to_string_lossy().as_bytes()).unwrap_or_default();
            let init = (*entry).init.ok_or("clap_entry has no init")?;
            if !init(c_path.as_ptr()) {
                return Err("the plugin failed to initialize".into());
            }
        }
        Ok(Self {
            entry,
            lib: Some(lib),
        })
    }

    fn factory(&self) -> Result<&clap_plugin_factory, String> {
        // SAFETY: initialized entry.
        unsafe {
            let get = (*self.entry).get_factory.ok_or("no get_factory")?;
            let f = get(CLAP_PLUGIN_FACTORY_ID.as_ptr()) as *const clap_plugin_factory;
            f.as_ref().ok_or_else(|| "no plugin factory".into())
        }
    }
}

impl Drop for Entry {
    fn drop(&mut self) {
        // SAFETY: initialized in open, deinitialized once.
        unsafe {
            if let Some(deinit) = (*self.entry).deinit {
                deinit();
            }
        }
        drop(self.lib.take());
    }
}

/// Lists the plugins in a CLAP file.
pub fn scan(path: &Path) -> Result<Vec<PluginInfo>, String> {
    let entry = Entry::open(path)?;
    let factory = entry.factory()?;
    let mut out = Vec::new();
    // SAFETY: the factory is valid while the entry is initialized.
    unsafe {
        let count = factory.get_plugin_count.map_or(0, |f| f(factory));
        for i in 0..count {
            let Some(d) = factory
                .get_plugin_descriptor
                .and_then(|f| f(factory, i).as_ref())
            else {
                continue;
            };
            let mut features = Vec::new();
            let mut f = d.features;
            while !f.is_null() && !(*f).is_null() {
                features.push(cstr(*f).to_string());
                f = f.add(1);
            }
            out.push(PluginInfo {
                format: PluginFormat::Clap,
                id: cstr(d.id).to_string(),
                name: cstr(d.name).to_string(),
                vendor: cstr(d.vendor).to_string(),
                version: cstr(d.version).to_string(),
                path: path.to_path_buf(),
                instrument: features.iter().any(|f| f == "instrument"),
                features,
            });
        }
    }
    Ok(out)
}

// ------------------------------------------------------------- host side

/// What the plugin can reach through `clap_host`. Boxed, so its address
/// stays put for the plugin's lifetime.
struct HostData {
    clap: clap_host,
    main_thread: ThreadId,
    audio_thread: OnceLock<ThreadId>,
    callback: AtomicBool,
    restart: AtomicBool,
    dirty: AtomicBool,
    rescan_params: AtomicBool,
    latency_changed: AtomicBool,
    gui_closed: AtomicBool,
    resize: Mutex<Option<(u32, u32)>>,
    timers: Mutex<Vec<Timer>>,
    next_timer: AtomicU32,
    /// Wakes our audio thread (to flush parameters when no block comes).
    wake: Box<dyn Fn() + Send + Sync>,
}

struct Timer {
    id: clap_id,
    period: Duration,
    next: Instant,
}

unsafe fn host_data<'a>(host: *const clap_host) -> &'a HostData {
    &*((*host).host_data as *const HostData)
}

unsafe extern "C" fn host_get_extension(_: *const clap_host, id: *const c_char) -> *const c_void {
    let id = CStr::from_ptr(id);
    if id == CLAP_EXT_THREAD_CHECK {
        &HOST_THREAD_CHECK as *const _ as *const c_void
    } else if id == CLAP_EXT_PARAMS {
        &HOST_PARAMS as *const _ as *const c_void
    } else if id == CLAP_EXT_STATE {
        &HOST_STATE as *const _ as *const c_void
    } else if id == CLAP_EXT_GUI {
        &HOST_GUI as *const _ as *const c_void
    } else if id == CLAP_EXT_LATENCY {
        &HOST_LATENCY as *const _ as *const c_void
    } else if id == CLAP_EXT_LOG {
        &HOST_LOG as *const _ as *const c_void
    } else if id == CLAP_EXT_TIMER_SUPPORT {
        &HOST_TIMER as *const _ as *const c_void
    } else if id == CLAP_EXT_AUDIO_PORTS {
        &HOST_AUDIO_PORTS as *const _ as *const c_void
    } else if id == CLAP_EXT_NOTE_PORTS {
        &HOST_NOTE_PORTS as *const _ as *const c_void
    } else {
        std::ptr::null()
    }
}

unsafe extern "C" fn host_request_restart(host: *const clap_host) {
    host_data(host).restart.store(true, Ordering::Release);
}
unsafe extern "C" fn host_request_process(_: *const clap_host) {
    // We process every block regardless.
}
unsafe extern "C" fn host_request_callback(host: *const clap_host) {
    host_data(host).callback.store(true, Ordering::Release);
}

unsafe extern "C" fn is_main_thread(host: *const clap_host) -> bool {
    std::thread::current().id() == host_data(host).main_thread
}
unsafe extern "C" fn is_audio_thread(host: *const clap_host) -> bool {
    host_data(host).audio_thread.get() == Some(&std::thread::current().id())
}
static HOST_THREAD_CHECK: clap_host_thread_check = clap_host_thread_check {
    is_main_thread: Some(is_main_thread),
    is_audio_thread: Some(is_audio_thread),
};

unsafe extern "C" fn params_rescan(host: *const clap_host, _: clap_param_rescan_flags) {
    host_data(host).rescan_params.store(true, Ordering::Release);
}
unsafe extern "C" fn params_clear(_: *const clap_host, _: clap_id, _: clap_param_clear_flags) {}
unsafe extern "C" fn params_request_flush(host: *const clap_host) {
    (host_data(host).wake)();
}
static HOST_PARAMS: clap_host_params = clap_host_params {
    rescan: Some(params_rescan),
    clear: Some(params_clear),
    request_flush: Some(params_request_flush),
};

unsafe extern "C" fn state_mark_dirty(host: *const clap_host) {
    host_data(host).dirty.store(true, Ordering::Release);
}
static HOST_STATE: clap_host_state = clap_host_state {
    mark_dirty: Some(state_mark_dirty),
};

unsafe extern "C" fn gui_resize_hints_changed(_: *const clap_host) {}
unsafe extern "C" fn gui_request_resize(host: *const clap_host, w: u32, h: u32) -> bool {
    *lock(&host_data(host).resize) = Some((w, h));
    true
}
unsafe extern "C" fn gui_request_show(_: *const clap_host) -> bool {
    false
}
unsafe extern "C" fn gui_request_hide(_: *const clap_host) -> bool {
    false
}
unsafe extern "C" fn gui_closed(host: *const clap_host, _was_destroyed: bool) {
    host_data(host).gui_closed.store(true, Ordering::Release);
}
static HOST_GUI: clap_host_gui = clap_host_gui {
    resize_hints_changed: Some(gui_resize_hints_changed),
    request_resize: Some(gui_request_resize),
    request_show: Some(gui_request_show),
    request_hide: Some(gui_request_hide),
    closed: Some(gui_closed),
};

unsafe extern "C" fn latency_changed(host: *const clap_host) {
    host_data(host)
        .latency_changed
        .store(true, Ordering::Release);
}
static HOST_LATENCY: clap_host_latency = clap_host_latency {
    changed: Some(latency_changed),
};

unsafe extern "C" fn log_log(_: *const clap_host, severity: clap_log_severity, msg: *const c_char) {
    if severity >= CLAP_LOG_WARNING {
        eprintln!("[plugin] {}", cstr(msg));
    }
}
static HOST_LOG: clap_host_log = clap_host_log { log: Some(log_log) };

unsafe extern "C" fn timer_register(
    host: *const clap_host,
    period_ms: u32,
    id: *mut clap_id,
) -> bool {
    let h = host_data(host);
    let new_id = h.next_timer.fetch_add(1, Ordering::Relaxed);
    let period = Duration::from_millis(u64::from(period_ms.max(5)));
    lock(&h.timers).push(Timer {
        id: new_id,
        period,
        next: Instant::now() + period,
    });
    *id = new_id;
    true
}
unsafe extern "C" fn timer_unregister(host: *const clap_host, id: clap_id) -> bool {
    lock(&host_data(host).timers).retain(|t| t.id != id);
    true
}
static HOST_TIMER: clap_host_timer_support = clap_host_timer_support {
    register_timer: Some(timer_register),
    unregister_timer: Some(timer_unregister),
};

unsafe extern "C" fn audio_ports_flag_supported(_: *const clap_host, _: u32) -> bool {
    true
}
unsafe extern "C" fn audio_ports_rescan(host: *const clap_host, _: u32) {
    host_data(host).restart.store(true, Ordering::Release);
}
static HOST_AUDIO_PORTS: clap_host_audio_ports = clap_host_audio_ports {
    is_rescan_flag_supported: Some(audio_ports_flag_supported),
    rescan: Some(audio_ports_rescan),
};

unsafe extern "C" fn note_ports_dialects(_: *const clap_host) -> clap_note_dialect {
    CLAP_NOTE_DIALECT_CLAP | CLAP_NOTE_DIALECT_MIDI
}
unsafe extern "C" fn note_ports_rescan(_: *const clap_host, _: u32) {}
static HOST_NOTE_PORTS: clap_host_note_ports = clap_host_note_ports {
    supported_dialects: Some(note_ports_dialects),
    rescan: Some(note_ports_rescan),
};

// ---------------------------------------------------------------- events

/// Storage for any event we send. Every variant starts with the header.
#[repr(C)]
#[derive(Clone, Copy)]
union AnyEvent {
    header: clap_event_header,
    note: clap_event_note,
    param: clap_event_param_value,
    midi: clap_event_midi,
}

fn header(type_: clap_event_type, size: usize, time: u32) -> clap_event_header {
    clap_event_header {
        size: size as u32,
        time,
        space_id: CLAP_CORE_EVENT_SPACE_ID,
        type_,
        flags: 0,
    }
}

impl AnyEvent {
    fn param(id: clap_id, value: f64, time: u32) -> Self {
        AnyEvent {
            param: clap_event_param_value {
                header: header(
                    CLAP_EVENT_PARAM_VALUE,
                    std::mem::size_of::<clap_event_param_value>(),
                    time,
                ),
                param_id: id,
                cookie: std::ptr::null_mut(),
                note_id: -1,
                port_index: -1,
                channel: -1,
                key: -1,
                value,
            },
        }
    }

    fn note(type_: clap_event_type, time: u32, channel: i16, key: i16, velocity: f64) -> Self {
        AnyEvent {
            note: clap_event_note {
                header: header(type_, std::mem::size_of::<clap_event_note>(), time),
                note_id: -1,
                port_index: 0,
                channel,
                key,
                velocity,
            },
        }
    }

    fn midi(time: u32, data: [u8; 3]) -> Self {
        AnyEvent {
            midi: clap_event_midi {
                header: header(
                    CLAP_EVENT_MIDI,
                    std::mem::size_of::<clap_event_midi>(),
                    time,
                ),
                port_index: 0,
                data,
            },
        }
    }

    fn time(&self) -> u32 {
        // SAFETY: every variant starts with the header.
        unsafe { self.header.time }
    }
}

const MAX_IN_EVENTS: usize = 2048;
const MAX_OUT_EVENTS: usize = 1024;

struct InEvents {
    list: Vec<AnyEvent>,
}

unsafe extern "C" fn in_size(list: *const clap_input_events) -> u32 {
    (*((*list).ctx as *const InEvents)).list.len() as u32
}
unsafe extern "C" fn in_get(list: *const clap_input_events, i: u32) -> *const clap_event_header {
    let l = &*((*list).ctx as *const InEvents);
    l.list
        .get(i as usize)
        .map_or(std::ptr::null(), |e| &e.header as *const _)
}

/// What the plugin pushed during a block, copied out of its events.
#[derive(Clone, Copy)]
enum OutEvent {
    Param(u32, f64),
    Gesture(u32, bool),
}

struct OutEvents {
    list: Vec<OutEvent>,
}

unsafe extern "C" fn out_try_push(
    list: *const clap_output_events,
    ev: *const clap_event_header,
) -> bool {
    let l = &mut *((*list).ctx as *mut OutEvents);
    if l.list.len() >= MAX_OUT_EVENTS || (*ev).space_id != CLAP_CORE_EVENT_SPACE_ID {
        return false;
    }
    match (*ev).type_ {
        CLAP_EVENT_PARAM_VALUE => {
            let p = &*(ev as *const clap_event_param_value);
            l.list.push(OutEvent::Param(p.param_id, p.value));
        }
        CLAP_EVENT_PARAM_GESTURE_BEGIN | CLAP_EVENT_PARAM_GESTURE_END => {
            let g = &*(ev as *const clap_event_param_gesture);
            l.list.push(OutEvent::Gesture(
                g.param_id,
                (*ev).type_ == CLAP_EVENT_PARAM_GESTURE_BEGIN,
            ));
        }
        _ => {}
    }
    true
}

// ---------------------------------------------------------------- plugin

#[derive(Clone, Copy, Default)]
struct Exts {
    params: Option<&'static clap_plugin_params>,
    state: Option<&'static clap_plugin_state>,
    gui: Option<&'static clap_plugin_gui>,
    audio_ports: Option<&'static clap_plugin_audio_ports>,
    note_ports: Option<&'static clap_plugin_note_ports>,
    latency: Option<&'static clap_plugin_latency>,
    timer: Option<&'static clap_plugin_timer_support>,
}

/// One audio port's buffers.
struct Port {
    channels: Vec<Vec<f32>>,
    ptrs: Vec<*mut f32>,
}

impl Port {
    fn new(channels: u32) -> Self {
        let mut channels: Vec<Vec<f32>> =
            (0..channels.max(1)).map(|_| vec![0.0; MAX_BLOCK]).collect();
        let ptrs = channels.iter_mut().map(|c| c.as_mut_ptr()).collect();
        Self { channels, ptrs }
    }
}

/// Audio-thread state.
struct AudioState {
    started: bool,
    inputs: Vec<Port>,
    outputs: Vec<Port>,
    in_buffers: Vec<clap_audio_buffer>,
    out_buffers: Vec<clap_audio_buffer>,
    in_events: Box<InEvents>,
    out_events: Box<OutEvents>,
    steady_time: i64,
    midi_dialect: bool,
}

struct GuiState {
    created: bool,
    floating: bool,
    api: &'static CStr,
}

pub struct ClapPlugin {
    plugin: *const clap_plugin,
    exts: UnsafeCell<Exts>,
    host: Box<HostData>,
    loaded: UnsafeCell<LoadedPlugin>,
    sample_rate: f64,
    audio: UnsafeCell<AudioState>,
    params_in: Mutex<rtrb::Producer<(u32, f64)>>,
    params_in_rx: UnsafeCell<rtrb::Consumer<(u32, f64)>>,
    events_out: UnsafeCell<rtrb::Producer<OutEvent>>,
    events_out_rx: Mutex<rtrb::Consumer<OutEvent>>,
    /// Main thread asked the audio thread to stop for a restart.
    suspend: AtomicBool,
    /// The audio thread has stopped processing for the restart.
    suspended: AtomicBool,
    latency: AtomicU32,
    gui: UnsafeCell<GuiState>,
    // Last, so it unloads after the plugin is destroyed.
    _entry: Entry,
}

// The plugin pointer and cells are used per CLAP's threading rules (each
// method's doc in HostedPlugin says which thread), which keeps them sound.
unsafe impl Send for ClapPlugin {}
unsafe impl Sync for ClapPlugin {}

unsafe fn ext<T>(plugin: *const clap_plugin, id: &CStr) -> Option<&'static T> {
    let get = (*plugin).get_extension?;
    (get(plugin, id.as_ptr()) as *const T).as_ref()
}

impl ClapPlugin {
    pub fn load(
        path: &Path,
        id: &str,
        sample_rate: f64,
        wake: Box<dyn Fn() + Send + Sync>,
    ) -> Result<Arc<Self>, String> {
        let entry = Entry::open(path)?;
        let factory = entry.factory()?;
        let mut host = Box::new(HostData {
            clap: clap_host {
                clap_version: CLAP_VERSION,
                host_data: std::ptr::null_mut(),
                name: c"Collab DAW".as_ptr(),
                vendor: c"Collab DAW".as_ptr(),
                url: c"".as_ptr(),
                version: c"0.5.0".as_ptr(),
                get_extension: Some(host_get_extension),
                request_restart: Some(host_request_restart),
                request_process: Some(host_request_process),
                request_callback: Some(host_request_callback),
            },
            main_thread: std::thread::current().id(),
            audio_thread: OnceLock::new(),
            callback: AtomicBool::new(false),
            restart: AtomicBool::new(false),
            dirty: AtomicBool::new(false),
            rescan_params: AtomicBool::new(false),
            latency_changed: AtomicBool::new(false),
            gui_closed: AtomicBool::new(false),
            resize: Mutex::new(None),
            timers: Mutex::new(Vec::new()),
            next_timer: AtomicU32::new(1),
            wake,
        });
        host.clap.host_data = &*host as *const HostData as *mut c_void;

        let c_id = CString::new(id).map_err(|e| e.to_string())?;
        // SAFETY: factory and host are valid; the plugin is used per CLAP's rules.
        let plugin = unsafe {
            let create = factory
                .create_plugin
                .ok_or("factory can't create plugins")?;
            let p = create(factory, &host.clap, c_id.as_ptr());
            if p.is_null() {
                return Err(format!("this file has no plugin with id {id}"));
            }
            if !(*p).init.is_some_and(|f| f(p)) {
                if let Some(d) = (*p).destroy {
                    d(p);
                }
                return Err("the plugin failed to initialize".into());
            }
            p
        };
        let name = unsafe { cstr((*(*plugin).desc).name).to_string() };
        let (params_tx, params_rx) = rtrb::RingBuffer::new(4096);
        let (events_tx, events_rx) = rtrb::RingBuffer::new(4096);
        let me = Arc::new(Self {
            plugin,
            exts: UnsafeCell::new(Exts::default()),
            host,
            loaded: UnsafeCell::new(LoadedPlugin {
                name,
                latency_frames: 0,
                has_editor: false,
                input_channels: 0,
                output_channels: 0,
                accepts_notes: false,
            }),
            sample_rate,
            audio: UnsafeCell::new(AudioState {
                started: false,
                inputs: Vec::new(),
                outputs: Vec::new(),
                in_buffers: Vec::new(),
                out_buffers: Vec::new(),
                in_events: Box::new(InEvents {
                    list: Vec::with_capacity(MAX_IN_EVENTS),
                }),
                out_events: Box::new(OutEvents {
                    list: Vec::with_capacity(MAX_OUT_EVENTS),
                }),
                steady_time: 0,
                midi_dialect: false,
            }),
            params_in: Mutex::new(params_tx),
            params_in_rx: UnsafeCell::new(params_rx),
            events_out: UnsafeCell::new(events_tx),
            events_out_rx: Mutex::new(events_rx),
            suspend: AtomicBool::new(false),
            suspended: AtomicBool::new(false),
            latency: AtomicU32::new(0),
            gui: UnsafeCell::new(GuiState {
                created: false,
                floating: false,
                api: platform_api(),
            }),
            _entry: entry,
        });
        // SAFETY: main thread, plugin initialized, not yet active.
        unsafe {
            let p = me.plugin;
            *me.exts.get() = Exts {
                params: ext(p, CLAP_EXT_PARAMS),
                state: ext(p, CLAP_EXT_STATE),
                gui: ext(p, CLAP_EXT_GUI),
                audio_ports: ext(p, CLAP_EXT_AUDIO_PORTS),
                note_ports: ext(p, CLAP_EXT_NOTE_PORTS),
                latency: ext(p, CLAP_EXT_LATENCY),
                timer: ext(p, CLAP_EXT_TIMER_SUPPORT),
            };
            me.activate()?;
        }
        Ok(me)
    }

    fn exts(&self) -> Exts {
        // SAFETY: written once on the main thread before sharing.
        unsafe { *self.exts.get() }
    }

    /// Reads the ports, sizes buffers and activates. Main thread, while the
    /// audio thread isn't processing.
    unsafe fn activate(&self) -> Result<(), String> {
        let p = self.plugin;
        let exts = self.exts();
        let port_channels = |is_input: bool| -> Vec<u32> {
            let Some(ap) = exts.audio_ports else {
                // No audio-ports extension means no audio ports.
                return Vec::new();
            };
            let count = ap.count.map_or(0, |f| f(p, is_input));
            (0..count)
                .map(|i| {
                    let mut info: clap_audio_port_info = std::mem::zeroed();
                    if ap.get.is_some_and(|f| f(p, i, is_input, &mut info)) {
                        info.channel_count
                    } else {
                        0
                    }
                })
                .collect()
        };
        let ins = port_channels(true);
        let outs = port_channels(false);
        let a = &mut *self.audio.get();
        a.inputs = ins.iter().map(|&c| Port::new(c)).collect();
        a.outputs = outs.iter().map(|&c| Port::new(c)).collect();
        a.in_buffers = a
            .inputs
            .iter_mut()
            .zip(&ins)
            .map(|(port, &c)| clap_audio_buffer {
                data32: port.ptrs.as_mut_ptr(),
                data64: std::ptr::null_mut(),
                channel_count: c,
                latency: 0,
                constant_mask: 0,
            })
            .collect();
        a.out_buffers = a
            .outputs
            .iter_mut()
            .zip(&outs)
            .map(|(port, &c)| clap_audio_buffer {
                data32: port.ptrs.as_mut_ptr(),
                data64: std::ptr::null_mut(),
                channel_count: c,
                latency: 0,
                constant_mask: 0,
            })
            .collect();

        let mut accepts_notes = false;
        let mut midi_dialect = false;
        if let Some(np) = exts.note_ports {
            if np.count.map_or(0, |f| f(p, true)) > 0 {
                let mut info: clap_note_port_info = std::mem::zeroed();
                if np.get.is_some_and(|f| f(p, 0, true, &mut info)) {
                    accepts_notes = true;
                    midi_dialect = info.supported_dialects & CLAP_NOTE_DIALECT_CLAP == 0
                        && info.supported_dialects & CLAP_NOTE_DIALECT_MIDI != 0;
                }
            }
        }
        a.midi_dialect = midi_dialect;

        let activate = (*p).activate.ok_or("plugin has no activate")?;
        if !activate(p, self.sample_rate, 1, MAX_BLOCK as u32) {
            return Err("the plugin refused to activate".into());
        }
        let latency = exts.latency.and_then(|l| l.get).map_or(0, |f| f(p));
        self.latency.store(latency, Ordering::Relaxed);
        let loaded = &mut *self.loaded.get();
        loaded.latency_frames = latency;
        loaded.input_channels = ins.first().copied().unwrap_or(0);
        loaded.output_channels = outs.first().copied().unwrap_or(0);
        loaded.accepts_notes = accepts_notes;
        loaded.has_editor = exts.gui.is_some_and(|g| {
            let api = platform_api();
            g.is_api_supported
                .is_some_and(|f| f(p, api.as_ptr(), false) || f(p, api.as_ptr(), true))
        });
        Ok(())
    }

    /// Handles a restart request: stop the audio thread's processing,
    /// deactivate, reactivate. Main thread.
    fn restart(&self) {
        if !self.suspend.load(Ordering::Acquire) {
            self.suspend.store(true, Ordering::Release);
            (self.host.wake)();
            return;
        }
        if !self.suspended.load(Ordering::Acquire) {
            return; // the audio thread hasn't noticed yet
        }
        // SAFETY: the audio thread stopped processing and won't touch the
        // plugin or its buffers until `suspend` clears.
        unsafe {
            if let Some(d) = (*self.plugin).deactivate {
                d(self.plugin);
            }
            if let Err(e) = self.activate() {
                eprintln!("[host] plugin failed to restart: {e}");
            }
        }
        self.host.restart.store(false, Ordering::Release);
        self.suspended.store(false, Ordering::Release);
        self.suspend.store(false, Ordering::Release);
    }

    /// Audio thread: honors a pending suspend. Returns true if suspended.
    fn check_suspend(&self, a: &mut AudioState) -> bool {
        if self.suspend.load(Ordering::Acquire) {
            if a.started {
                // SAFETY: audio thread, processing was started here.
                unsafe {
                    if let Some(f) = (*self.plugin).stop_processing {
                        f(self.plugin);
                    }
                }
                a.started = false;
            }
            self.suspended.store(true, Ordering::Release);
            return true;
        }
        false
    }

    /// Moves queued parameter changes into the block's input events.
    fn drain_params(&self, a: &mut AudioState) {
        // SAFETY: the consumer is only used on the audio thread.
        let rx = unsafe { &mut *self.params_in_rx.get() };
        while let Ok((id, v)) = rx.pop() {
            if a.in_events.list.len() < MAX_IN_EVENTS {
                a.in_events.list.push(AnyEvent::param(id, v, 0));
            }
        }
    }

    fn forward_out_events(&self, a: &mut AudioState) {
        // SAFETY: the producer is only used on the audio thread.
        let tx = unsafe { &mut *self.events_out.get() };
        for e in a.out_events.list.drain(..) {
            let _ = tx.push(e);
        }
    }
}

fn platform_api() -> &'static CStr {
    if cfg!(target_os = "macos") {
        CLAP_WINDOW_API_COCOA
    } else if cfg!(windows) {
        CLAP_WINDOW_API_WIN32
    } else {
        CLAP_WINDOW_API_X11
    }
}

impl HostedPlugin for ClapPlugin {
    fn loaded(&self) -> LoadedPlugin {
        // SAFETY: main thread.
        unsafe { (*self.loaded.get()).clone() }
    }

    fn params(&self) -> Vec<ParamInfo> {
        let Some(params) = self.exts().params else {
            return Vec::new();
        };
        let p = self.plugin;
        let mut out = Vec::new();
        // SAFETY: main thread; params ext is valid while the plugin lives.
        unsafe {
            let count = params.count.map_or(0, |f| f(p));
            for i in 0..count {
                let mut info: clap_param_info = std::mem::zeroed();
                if !params.get_info.is_some_and(|f| f(p, i, &mut info)) {
                    continue;
                }
                let mut value = info.default_value;
                if let Some(get) = params.get_value {
                    get(p, info.id, &mut value);
                }
                out.push(ParamInfo {
                    id: info.id,
                    name: cstr(info.name.as_ptr()).to_string(),
                    module: cstr(info.module.as_ptr()).to_string(),
                    min: info.min_value,
                    max: info.max_value,
                    default: info.default_value,
                    value,
                    stepped: info.flags & CLAP_PARAM_IS_STEPPED != 0,
                    automatable: info.flags & CLAP_PARAM_IS_AUTOMATABLE != 0,
                    hidden: info.flags & (CLAP_PARAM_IS_HIDDEN | CLAP_PARAM_IS_READONLY) != 0,
                });
            }
        }
        out
    }

    fn queue_params(&self, values: &[(u32, f64)]) {
        let mut tx = lock(&self.params_in);
        for &v in values {
            let _ = tx.push(v);
        }
    }

    fn save_state(&self) -> Result<Vec<u8>, String> {
        let state = self
            .exts()
            .state
            .ok_or("this plugin can't save its state")?;
        unsafe extern "C" fn write(s: *const clap_ostream, buf: *const c_void, size: u64) -> i64 {
            let out = &mut *((*s).ctx as *mut Vec<u8>);
            out.extend_from_slice(std::slice::from_raw_parts(buf as *const u8, size as usize));
            size as i64
        }
        let mut bytes: Vec<u8> = Vec::new();
        let stream = clap_ostream {
            ctx: &mut bytes as *mut Vec<u8> as *mut c_void,
            write: Some(write),
        };
        // SAFETY: main thread; the stream outlives the call.
        let ok = unsafe { state.save.is_some_and(|f| f(self.plugin, &stream)) };
        if ok {
            Ok(bytes)
        } else {
            Err("the plugin failed to save its state".into())
        }
    }

    fn load_state(&self, data: &[u8]) -> Result<(), String> {
        let state = self.exts().state.ok_or("this plugin can't load state")?;
        struct Reader<'a> {
            data: &'a [u8],
            pos: usize,
        }
        unsafe extern "C" fn read(s: *const clap_istream, buf: *mut c_void, size: u64) -> i64 {
            let r = &mut *((*s).ctx as *mut Reader);
            let n = (size as usize).min(r.data.len() - r.pos);
            std::ptr::copy_nonoverlapping(r.data[r.pos..].as_ptr(), buf as *mut u8, n);
            r.pos += n;
            n as i64
        }
        let mut reader = Reader { data, pos: 0 };
        let stream = clap_istream {
            ctx: &mut reader as *mut Reader as *mut c_void,
            read: Some(read),
        };
        // SAFETY: main thread; the stream outlives the call.
        let ok = unsafe { state.load.is_some_and(|f| f(self.plugin, &stream)) };
        if ok {
            Ok(())
        } else {
            Err("the plugin rejected the saved state".into())
        }
    }

    fn create_editor(&self, title: &str, scale: f64) -> Result<Option<EditorPlan>, String> {
        let Some(gui) = self.exts().gui else {
            return Ok(None);
        };
        let p = self.plugin;
        // SAFETY: main thread.
        unsafe {
            let g = &mut *self.gui.get();
            if g.created {
                self.close_editor();
            }
            let api = g.api;
            let supported = |floating| {
                gui.is_api_supported
                    .is_some_and(|f| f(p, api.as_ptr(), floating))
            };
            let floating = if supported(false) {
                false
            } else if supported(true) {
                true
            } else {
                return Ok(None);
            };
            if !gui.create.is_some_and(|f| f(p, api.as_ptr(), floating)) {
                return Err("the plugin couldn't create its editor".into());
            }
            g.created = true;
            g.floating = floating;
            if floating {
                let t = CString::new(title).unwrap_or_default();
                if let Some(f) = gui.suggest_title {
                    f(p, t.as_ptr());
                }
                if let Some(f) = gui.show {
                    f(p);
                }
                return Ok(Some(EditorPlan::Floating));
            }
            if !cfg!(target_os = "macos") {
                if let Some(f) = gui.set_scale {
                    f(p, scale);
                }
            }
            let (mut w, mut h) = (0u32, 0u32);
            if !gui.get_size.is_some_and(|f| f(p, &mut w, &mut h)) || w == 0 || h == 0 {
                (w, h) = (640, 400);
            }
            let resizable = gui.can_resize.is_some_and(|f| f(p));
            Ok(Some(EditorPlan::Embedded {
                width: w,
                height: h,
                resizable,
            }))
        }
    }

    fn attach_editor(&self, parent: RawWindowHandle) -> Result<(), String> {
        let gui = self.exts().gui.ok_or("no editor")?;
        let p = self.plugin;
        let g = unsafe { &*self.gui.get() };
        let specific = match parent {
            RawWindowHandle::AppKit(h) => clap_window_handle {
                cocoa: h.ns_view.as_ptr(),
            },
            RawWindowHandle::Win32(h) => clap_window_handle {
                win32: h.hwnd.get() as *mut c_void,
            },
            RawWindowHandle::Xlib(h) => clap_window_handle {
                x11: h.window as std::ffi::c_ulong,
            },
            RawWindowHandle::Xcb(h) => clap_window_handle {
                x11: h.window.get() as std::ffi::c_ulong,
            },
            _ => return Err("this window system isn't supported for plugin editors".into()),
        };
        let window = clap_window {
            api: g.api.as_ptr(),
            specific,
        };
        // SAFETY: main thread; editor created in create_editor.
        unsafe {
            if !gui.set_parent.is_some_and(|f| f(p, &window)) {
                return Err("the plugin couldn't attach its editor".into());
            }
            if let Some(f) = gui.show {
                f(p);
            }
        }
        Ok(())
    }

    fn editor_resized(&self, width: u32, height: u32) -> (u32, u32) {
        let Some(gui) = self.exts().gui else {
            return (width, height);
        };
        let p = self.plugin;
        // SAFETY: main thread.
        unsafe {
            if !gui.can_resize.is_some_and(|f| f(p)) {
                let (mut w, mut h) = (width, height);
                if let Some(f) = gui.get_size {
                    f(p, &mut w, &mut h);
                }
                return (w, h);
            }
            let (mut w, mut h) = (width, height);
            if let Some(f) = gui.adjust_size {
                f(p, &mut w, &mut h);
            }
            if let Some(f) = gui.set_size {
                f(p, w, h);
            }
            (w, h)
        }
    }

    fn close_editor(&self) {
        let Some(gui) = self.exts().gui else { return };
        // SAFETY: main thread.
        unsafe {
            let g = &mut *self.gui.get();
            if !g.created {
                return;
            }
            if let Some(f) = gui.hide {
                f(self.plugin);
            }
            if let Some(f) = gui.destroy {
                f(self.plugin);
            }
            g.created = false;
        }
    }

    fn idle(&self) -> Vec<MainRequest> {
        let mut out = Vec::new();
        let p = self.plugin;
        let h = &self.host;
        if h.callback.swap(false, Ordering::AcqRel) {
            // SAFETY: main thread, as requested by the plugin.
            unsafe {
                if let Some(f) = (*p).on_main_thread {
                    f(p);
                }
            }
        }
        if h.restart.load(Ordering::Acquire) {
            self.restart();
        }
        if let Some(timer) = self.exts().timer.and_then(|t| t.on_timer) {
            let now = Instant::now();
            let due: Vec<clap_id> = {
                let mut timers = lock(&h.timers);
                timers
                    .iter_mut()
                    .filter(|t| t.next <= now)
                    .map(|t| {
                        t.next = now + t.period;
                        t.id
                    })
                    .collect()
            };
            for id in due {
                // SAFETY: main thread.
                unsafe { timer(p, id) };
            }
        }
        if h.dirty.swap(false, Ordering::AcqRel) {
            out.push(MainRequest::Event(Event::StateDirty));
        }
        if h.rescan_params.swap(false, Ordering::AcqRel) {
            out.push(MainRequest::Event(Event::ParamsChanged));
        }
        if h.latency_changed.swap(false, Ordering::AcqRel) {
            // The new value is read on reactivation; report it then.
            let frames = self.latency.load(Ordering::Relaxed);
            out.push(MainRequest::Event(Event::LatencyChanged { frames }));
        }
        if let Some((w, hgt)) = lock(&h.resize).take() {
            out.push(MainRequest::ResizeEditor(w, hgt));
        }
        if h.gui_closed.swap(false, Ordering::AcqRel) {
            // SAFETY: main thread.
            unsafe {
                let g = &mut *self.gui.get();
                if g.created {
                    if let Some(f) = self.exts().gui.and_then(|g| g.destroy) {
                        f(p);
                    }
                    g.created = false;
                }
            }
            out.push(MainRequest::EditorGone);
        }
        let mut rx = lock(&self.events_out_rx);
        // Keep only the last value per parameter from this batch.
        let mut last: Vec<(u32, f64)> = Vec::new();
        while let Ok(e) = rx.pop() {
            match e {
                OutEvent::Param(id, v) => match last.iter_mut().find(|(i, _)| *i == id) {
                    Some(slot) => slot.1 = v,
                    None => last.push((id, v)),
                },
                OutEvent::Gesture(id, begin) => {
                    out.push(MainRequest::Event(Event::ParamGesture { id, begin }))
                }
            }
        }
        out.extend(
            last.into_iter()
                .map(|(id, value)| MainRequest::Event(Event::ParamChanged { id, value })),
        );
        out
    }

    fn process(&self, io: AudioIo<'_>) {
        // SAFETY: audio thread only.
        let a = unsafe { &mut *self.audio.get() };
        let frames = io.output[0].len().min(io.output[1].len()).min(MAX_BLOCK);
        let _ = self.host.audio_thread.set(std::thread::current().id());
        let passthrough = |io: AudioIo<'_>| {
            let [ol, or] = io.output;
            ol[..frames].copy_from_slice(&io.input[0][..frames]);
            or[..frames].copy_from_slice(&io.input[1][..frames]);
        };
        if self.check_suspend(a) {
            passthrough(io);
            return;
        }
        let p = self.plugin;
        if !a.started {
            // SAFETY: audio thread, plugin active.
            a.started = unsafe { (*p).start_processing.is_some_and(|f| f(p)) };
            if !a.started {
                passthrough(io);
                return;
            }
        }

        a.in_events.list.clear();
        self.drain_params(a);
        for e in io.events {
            let t = e.offset.min(frames.saturating_sub(1) as u32);
            let ev = match (e.kind(), a.midi_dialect) {
                (EventKind::NoteOn, false) => AnyEvent::note(
                    CLAP_EVENT_NOTE_ON,
                    t,
                    i16::from(e.channel),
                    i16::from(e.key),
                    f64::from(e.velocity) / 127.0,
                ),
                (EventKind::NoteOff, false) => AnyEvent::note(
                    CLAP_EVENT_NOTE_OFF,
                    t,
                    i16::from(e.channel),
                    i16::from(e.key),
                    0.0,
                ),
                // Wildcard key and channel: every voice.
                (EventKind::AllNotesOff, false) => {
                    AnyEvent::note(CLAP_EVENT_NOTE_CHOKE, t, -1, -1, 0.0)
                }
                (EventKind::NoteOn, true) => {
                    AnyEvent::midi(t, [0x90 | e.channel, e.key, e.velocity.max(1)])
                }
                (EventKind::NoteOff, true) => AnyEvent::midi(t, [0x80 | e.channel, e.key, 0]),
                (EventKind::AllNotesOff, true) => AnyEvent::midi(t, [0xb0, 123, 0]),
                (EventKind::ParamValue, _) => AnyEvent::param(e.param, e.value, t),
            };
            if a.in_events.list.len() < MAX_IN_EVENTS {
                a.in_events.list.push(ev);
            }
        }
        // Events must be in time order; parameters at 0 stay first.
        a.in_events.list.sort_by_key(AnyEvent::time);

        // Main input: our stereo in, folded to the port's channel count.
        for (i, port) in a.inputs.iter_mut().enumerate() {
            let n = port.channels.len();
            for (c, ch) in port.channels.iter_mut().enumerate() {
                let dst = &mut ch[..frames];
                if i != 0 {
                    dst.fill(0.0); // side-chains get silence
                } else if n == 1 {
                    for (k, d) in dst.iter_mut().enumerate() {
                        *d = 0.5 * (io.input[0][k] + io.input[1][k]);
                    }
                } else if c < 2 {
                    dst.copy_from_slice(&io.input[c][..frames]);
                } else {
                    dst.fill(0.0);
                }
            }
        }
        for port in &mut a.outputs {
            for ch in &mut port.channels {
                ch[..frames].fill(0.0);
            }
        }

        let t = io.transport;
        let mut flags = CLAP_TRANSPORT_HAS_TEMPO
            | CLAP_TRANSPORT_HAS_BEATS_TIMELINE
            | CLAP_TRANSPORT_HAS_SECONDS_TIMELINE
            | CLAP_TRANSPORT_HAS_TIME_SIGNATURE;
        if t.playing {
            flags |= CLAP_TRANSPORT_IS_PLAYING;
        }
        let transport = clap_event_transport {
            header: header(
                CLAP_EVENT_TRANSPORT,
                std::mem::size_of::<clap_event_transport>(),
                0,
            ),
            flags,
            song_pos_beats: (t.beats * CLAP_BEATTIME_FACTOR as f64).round() as i64,
            song_pos_seconds: (t.frame as f64 / self.sample_rate * CLAP_SECTIME_FACTOR as f64)
                .round() as i64,
            tempo: t.tempo,
            tempo_inc: 0.0,
            loop_start_beats: 0,
            loop_end_beats: 0,
            loop_start_seconds: 0,
            loop_end_seconds: 0,
            bar_start: (t.bar_start_beats * CLAP_BEATTIME_FACTOR as f64).round() as i64,
            bar_number: t.bar_number,
            tsig_num: t.time_sig[0].max(1),
            tsig_denom: t.time_sig[1].max(1),
        };
        let in_events = clap_input_events {
            ctx: &mut *a.in_events as *mut InEvents as *mut c_void,
            size: Some(in_size),
            get: Some(in_get),
        };
        a.out_events.list.clear();
        let out_events = clap_output_events {
            ctx: &mut *a.out_events as *mut OutEvents as *mut c_void,
            try_push: Some(out_try_push),
        };
        let process = clap_process {
            steady_time: a.steady_time,
            frames_count: frames as u32,
            transport: &transport,
            audio_inputs: a.in_buffers.as_ptr(),
            audio_outputs: a.out_buffers.as_mut_ptr(),
            audio_inputs_count: a.in_buffers.len() as u32,
            audio_outputs_count: a.out_buffers.len() as u32,
            in_events: &in_events,
            out_events: &out_events,
        };
        // SAFETY: audio thread, processing started; buffers sized MAX_BLOCK.
        let status = unsafe { (*p).process.map_or(CLAP_PROCESS_ERROR, |f| f(p, &process)) };
        a.steady_time += frames as i64;
        self.forward_out_events(a);

        let [ol, or] = io.output;
        match a.outputs.first() {
            Some(port) if status != CLAP_PROCESS_ERROR => {
                let l = &port.channels[0];
                let r = port.channels.get(1).unwrap_or(l);
                ol[..frames].copy_from_slice(&l[..frames]);
                or[..frames].copy_from_slice(&r[..frames]);
            }
            _ if a.outputs.is_empty() => {
                // A note effect or analyzer: audio passes through.
                ol[..frames].copy_from_slice(&io.input[0][..frames]);
                or[..frames].copy_from_slice(&io.input[1][..frames]);
            }
            _ => {
                ol[..frames].fill(0.0);
                or[..frames].fill(0.0);
            }
        }
    }

    fn flush(&self) {
        // SAFETY: audio thread only.
        let a = unsafe { &mut *self.audio.get() };
        if self.check_suspend(a) {
            return;
        }
        let Some(flush) = self.exts().params.and_then(|p| p.flush) else {
            return;
        };
        a.in_events.list.clear();
        self.drain_params(a);
        a.out_events.list.clear();
        let in_events = clap_input_events {
            ctx: &mut *a.in_events as *mut InEvents as *mut c_void,
            size: Some(in_size),
            get: Some(in_get),
        };
        let out_events = clap_output_events {
            ctx: &mut *a.out_events as *mut OutEvents as *mut c_void,
            try_push: Some(out_try_push),
        };
        let _ = self.host.audio_thread.set(std::thread::current().id());
        // SAFETY: audio thread, not inside process.
        unsafe { flush(self.plugin, &in_events, &out_events) };
        self.forward_out_events(a);
    }

    fn stop_processing(&self) {
        // SAFETY: audio thread only.
        let a = unsafe { &mut *self.audio.get() };
        if a.started {
            // SAFETY: started on this thread.
            unsafe {
                if let Some(f) = (*self.plugin).stop_processing {
                    f(self.plugin);
                }
            }
            a.started = false;
        }
    }

    fn latency(&self) -> u32 {
        self.latency.load(Ordering::Relaxed)
    }
}

impl Drop for ClapPlugin {
    fn drop(&mut self) {
        self.close_editor();
        // SAFETY: main thread; the audio thread has stopped.
        unsafe {
            if let Some(f) = (*self.plugin).deactivate {
                f(self.plugin);
            }
            if let Some(f) = (*self.plugin).destroy {
                f(self.plugin);
            }
        }
    }
}
