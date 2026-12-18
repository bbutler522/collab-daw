//! A tiny CLAP plugin for the plugin-hosting tests. Not shipped.
//!
//! Two plugins in one file, so scanning sees a bundle with several:
//!
//! * **Test Gain** (`app.collabdaw.test.gain`): stereo effect. Parameters:
//!   0 `Gain` in dB, 1 `Crash` (setting it to 1 aborts the process on the
//!   next block, for crash tests), 2 `Stall ms` (sleeps that long in every
//!   block, for deadline tests). Its state also carries a `tag` that only
//!   changes through state loads, to prove state travels separately from
//!   parameters.
//! * **Test Synth** (`app.collabdaw.test.synth`): instrument. A sine per held
//!   note at `Level`. Note 127 makes it report `Level = 0.25` as if someone
//!   turned the knob in its editor.
//!
//! Test Gain also has an (empty) embedded editor. Attaching it acts like a
//! person using it: `Gain` moves to -6 dB inside a gesture and the state
//! `tag` changes (reported through `mark_dirty`).

#![allow(clippy::missing_safety_doc)]

use clap_sys::audio_buffer::clap_audio_buffer;
use clap_sys::entry::clap_plugin_entry;
use clap_sys::events::*;
use clap_sys::ext::audio_ports::*;
use clap_sys::ext::gui::*;
use clap_sys::ext::latency::*;
use clap_sys::ext::note_ports::*;
use clap_sys::ext::params::*;
use clap_sys::ext::state::*;
use clap_sys::factory::plugin_factory::*;
use clap_sys::host::clap_host;
use clap_sys::id::clap_id;
use clap_sys::plugin::*;
use clap_sys::process::*;
use clap_sys::stream::*;
use clap_sys::version::CLAP_VERSION;
use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const GAIN_ID: &CStr = c"app.collabdaw.test.gain";
const SYNTH_ID: &CStr = c"app.collabdaw.test.synth";

struct Features([*const c_char; 3]);
unsafe impl Sync for Features {}
static GAIN_FEATURES: Features = Features([
    c"audio-effect".as_ptr(),
    c"stereo".as_ptr(),
    std::ptr::null(),
]);
static SYNTH_FEATURES: Features = Features([
    c"instrument".as_ptr(),
    c"synthesizer".as_ptr(),
    std::ptr::null(),
]);

struct Desc(clap_plugin_descriptor);
unsafe impl Sync for Desc {}

const fn descriptor(id: &'static CStr, name: &'static CStr, features: &'static Features) -> Desc {
    Desc(clap_plugin_descriptor {
        clap_version: CLAP_VERSION,
        id: id.as_ptr(),
        name: name.as_ptr(),
        vendor: c"Collab DAW".as_ptr(),
        url: c"".as_ptr(),
        manual_url: c"".as_ptr(),
        support_url: c"".as_ptr(),
        version: c"1.0.0".as_ptr(),
        description: c"Test fixture".as_ptr(),
        features: features.0.as_ptr(),
    })
}

static GAIN_DESC: Desc = descriptor(GAIN_ID, c"Test Gain", &GAIN_FEATURES);
static SYNTH_DESC: Desc = descriptor(SYNTH_ID, c"Test Synth", &SYNTH_FEATURES);

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Gain,
    Synth,
}

struct Param {
    name: &'static CStr,
    min: f64,
    max: f64,
    default: f64,
    stepped: bool,
}

const GAIN_PARAMS: [Param; 3] = [
    Param {
        name: c"Gain",
        min: -60.0,
        max: 12.0,
        default: 0.0,
        stepped: false,
    },
    Param {
        name: c"Crash",
        min: 0.0,
        max: 1.0,
        default: 0.0,
        stepped: true,
    },
    Param {
        name: c"Stall ms",
        min: 0.0,
        max: 200.0,
        default: 0.0,
        stepped: true,
    },
];
const SYNTH_PARAMS: [Param; 1] = [Param {
    name: c"Level",
    min: 0.0,
    max: 1.0,
    default: 0.5,
    stepped: false,
}];

struct Voice {
    key: i16,
    phase: f64,
    amp: f64,
}

struct Plugin {
    clap: clap_plugin,
    kind: Kind,
    host: *const clap_host,
    /// Parameter values as f64 bits: the audio and main threads both read.
    values: [AtomicU64; 3],
    /// State that isn't a parameter.
    tag: AtomicU64,
    /// The editor was "used": report the Gain move on the next block or flush.
    edited: AtomicBool,
    sample_rate: f64,
    voices: Vec<Voice>,
}

impl Plugin {
    fn params(&self) -> &'static [Param] {
        match self.kind {
            Kind::Gain => &GAIN_PARAMS,
            Kind::Synth => &SYNTH_PARAMS,
        }
    }

    fn get(&self, id: usize) -> f64 {
        f64::from_bits(self.values[id].load(Ordering::Relaxed))
    }

    fn set(&self, id: usize, v: f64) {
        if let Some(p) = self.params().get(id) {
            self.values[id].store(v.clamp(p.min, p.max).to_bits(), Ordering::Relaxed);
        }
    }

    unsafe fn from<'a>(plugin: *const clap_plugin) -> &'a mut Plugin {
        &mut *((*plugin).plugin_data as *mut Plugin)
    }

    unsafe fn handle_events(&mut self, events: *const clap_input_events, frame: Option<u32>) {
        if events.is_null() {
            return;
        }
        let ev = &*events;
        let n = ev.size.map_or(0, |f| f(events));
        for i in 0..n {
            let h = ev.get.unwrap()(events, i);
            if h.is_null() || (*h).space_id != CLAP_CORE_EVENT_SPACE_ID {
                continue;
            }
            if let Some(f) = frame {
                if (*h).time != f {
                    continue;
                }
            }
            match (*h).type_ {
                CLAP_EVENT_PARAM_VALUE => {
                    let p = &*(h as *const clap_event_param_value);
                    self.set(p.param_id as usize, p.value);
                }
                CLAP_EVENT_NOTE_ON => {
                    let n = &*(h as *const clap_event_note);
                    self.note_on(n.key, n.velocity);
                }
                CLAP_EVENT_NOTE_OFF | CLAP_EVENT_NOTE_CHOKE => {
                    // Key -1 is a wildcard: every voice.
                    let n = &*(h as *const clap_event_note);
                    self.voices.retain(|v| v.key != n.key && n.key != -1);
                }
                CLAP_EVENT_MIDI => {
                    let m = &*(h as *const clap_event_midi);
                    match m.data[0] & 0xf0 {
                        0x90 if m.data[2] > 0 => {
                            self.note_on(m.data[1] as i16, f64::from(m.data[2]) / 127.0)
                        }
                        0x80 | 0x90 => self.voices.retain(|v| v.key != m.data[1] as i16),
                        0xb0 if m.data[1] == 123 => self.voices.clear(),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    fn note_on(&mut self, key: i16, velocity: f64) {
        if self.voices.len() < 64 {
            self.voices.push(Voice {
                key,
                phase: 0.0,
                amp: velocity,
            });
        }
    }
}

// ------------------------------------------------------------- plugin

unsafe extern "C" fn init(_: *const clap_plugin) -> bool {
    true
}

unsafe extern "C" fn destroy(plugin: *const clap_plugin) {
    drop(Box::from_raw((*plugin).plugin_data as *mut Plugin));
}

unsafe extern "C" fn activate(plugin: *const clap_plugin, sr: f64, _: u32, max: u32) -> bool {
    let p = Plugin::from(plugin);
    p.sample_rate = sr;
    p.voices.reserve(64);
    max > 0
}

unsafe extern "C" fn deactivate(_: *const clap_plugin) {}
unsafe extern "C" fn start_processing(_: *const clap_plugin) -> bool {
    true
}
unsafe extern "C" fn stop_processing(_: *const clap_plugin) {}
unsafe extern "C" fn reset(plugin: *const clap_plugin) {
    Plugin::from(plugin).voices.clear();
}

unsafe extern "C" fn process(
    plugin: *const clap_plugin,
    process: *const clap_process,
) -> clap_process_status {
    let p = Plugin::from(plugin);
    let pr = &*process;
    let frames = pr.frames_count as usize;
    let out: &clap_audio_buffer = &*pr.audio_outputs;
    let (ol, or) = (*out.data32, *out.data32.add(1));
    match p.kind {
        Kind::Gain => {
            p.handle_events(pr.in_events, None);
            p.report_edit(pr.out_events);
            if p.get(1) >= 0.5 {
                std::process::abort();
            }
            let stall = p.get(2);
            if stall > 0.0 {
                std::thread::sleep(std::time::Duration::from_secs_f64(stall / 1000.0));
            }
            let gain = 10f64.powf(p.get(0) / 20.0) as f32;
            let inp: &clap_audio_buffer = &*pr.audio_inputs;
            let (il, ir) = (*inp.data32, *inp.data32.add(1));
            for i in 0..frames {
                *ol.add(i) = *il.add(i) * gain;
                *or.add(i) = *ir.add(i) * gain;
            }
        }
        Kind::Synth => {
            for i in 0..frames {
                p.handle_events(pr.in_events, Some(i as u32));
                let level = p.get(0);
                let mut s = 0.0;
                for v in &mut p.voices {
                    let freq = 440.0 * 2f64.powf((f64::from(v.key) - 69.0) / 12.0);
                    s += (v.phase * std::f64::consts::TAU).sin() * v.amp * level;
                    v.phase = (v.phase + freq / p.sample_rate).fract();
                }
                *ol.add(i) = s as f32;
                *or.add(i) = s as f32;
            }
            // Note 127: pretend the editor's Level knob moved.
            if p.voices.iter().any(|v| v.key == 127) {
                p.voices.retain(|v| v.key != 127);
                p.set(0, 0.25);
                let ev = clap_event_param_value {
                    header: clap_event_header {
                        size: std::mem::size_of::<clap_event_param_value>() as u32,
                        time: 0,
                        space_id: CLAP_CORE_EVENT_SPACE_ID,
                        type_: CLAP_EVENT_PARAM_VALUE,
                        flags: 0,
                    },
                    param_id: 0,
                    cookie: std::ptr::null_mut(),
                    note_id: -1,
                    port_index: -1,
                    channel: -1,
                    key: -1,
                    value: 0.25,
                };
                let o = &*pr.out_events;
                o.try_push.unwrap()(pr.out_events, &ev.header);
            }
        }
    }
    CLAP_PROCESS_CONTINUE
}

/// Pushes a parameter change (in a gesture when `gesture`) to the host.
unsafe fn push_param(out: *const clap_output_events, id: clap_id, value: f64, gesture: bool) {
    if out.is_null() {
        return;
    }
    let o = &*out;
    let Some(push) = o.try_push else { return };
    let gesture_event = |type_| clap_event_param_gesture {
        header: clap_event_header {
            size: std::mem::size_of::<clap_event_param_gesture>() as u32,
            time: 0,
            space_id: CLAP_CORE_EVENT_SPACE_ID,
            type_,
            flags: 0,
        },
        param_id: id,
    };
    if gesture {
        let begin = gesture_event(CLAP_EVENT_PARAM_GESTURE_BEGIN);
        push(out, &begin.header);
    }
    let ev = clap_event_param_value {
        header: clap_event_header {
            size: std::mem::size_of::<clap_event_param_value>() as u32,
            time: 0,
            space_id: CLAP_CORE_EVENT_SPACE_ID,
            type_: CLAP_EVENT_PARAM_VALUE,
            flags: 0,
        },
        param_id: id,
        cookie: std::ptr::null_mut(),
        note_id: -1,
        port_index: -1,
        channel: -1,
        key: -1,
        value,
    };
    push(out, &ev.header);
    if gesture {
        let end = gesture_event(CLAP_EVENT_PARAM_GESTURE_END);
        push(out, &end.header);
    }
}

impl Plugin {
    /// Reports an editor edit, if one is pending.
    unsafe fn report_edit(&mut self, out: *const clap_output_events) {
        if self.edited.swap(false, Ordering::AcqRel) {
            self.set(0, -6.0);
            push_param(out, 0, -6.0, true);
        }
    }
}

unsafe extern "C" fn get_extension(plugin: *const clap_plugin, id: *const c_char) -> *const c_void {
    let id = CStr::from_ptr(id);
    let kind = Plugin::from(plugin).kind;
    if id == CLAP_EXT_PARAMS {
        &PARAMS as *const _ as *const c_void
    } else if id == CLAP_EXT_STATE {
        &STATE as *const _ as *const c_void
    } else if id == CLAP_EXT_AUDIO_PORTS {
        &AUDIO_PORTS as *const _ as *const c_void
    } else if id == CLAP_EXT_NOTE_PORTS && kind == Kind::Synth {
        &NOTE_PORTS as *const _ as *const c_void
    } else if id == CLAP_EXT_LATENCY && kind == Kind::Gain {
        &LATENCY as *const _ as *const c_void
    } else if id == CLAP_EXT_GUI && kind == Kind::Gain {
        &GUI as *const _ as *const c_void
    } else {
        std::ptr::null()
    }
}

unsafe extern "C" fn on_main_thread(_: *const clap_plugin) {}

// --------------------------------------------------------- extensions

unsafe extern "C" fn params_count(plugin: *const clap_plugin) -> u32 {
    Plugin::from(plugin).params().len() as u32
}

unsafe extern "C" fn params_info(
    plugin: *const clap_plugin,
    index: u32,
    info: *mut clap_param_info,
) -> bool {
    let Some(p) = Plugin::from(plugin).params().get(index as usize) else {
        return false;
    };
    let info = &mut *info;
    info.id = index;
    info.flags = CLAP_PARAM_IS_AUTOMATABLE | if p.stepped { CLAP_PARAM_IS_STEPPED } else { 0 };
    info.cookie = std::ptr::null_mut();
    write_str(&mut info.name, p.name);
    write_str(&mut info.module, c"");
    info.min_value = p.min;
    info.max_value = p.max;
    info.default_value = p.default;
    true
}

fn write_str(dst: &mut [c_char], src: &CStr) {
    let bytes = src.to_bytes_with_nul();
    let n = bytes.len().min(dst.len());
    for (d, s) in dst.iter_mut().zip(&bytes[..n]) {
        *d = *s as c_char;
    }
    dst[dst.len() - 1] = 0;
}

unsafe extern "C" fn params_value(plugin: *const clap_plugin, id: clap_id, out: *mut f64) -> bool {
    let p = Plugin::from(plugin);
    if (id as usize) < p.params().len() {
        *out = p.get(id as usize);
        true
    } else {
        false
    }
}

unsafe extern "C" fn params_to_text(
    _: *const clap_plugin,
    _: clap_id,
    v: f64,
    buf: *mut c_char,
    cap: u32,
) -> bool {
    let s = format!("{v:.2}\0");
    let n = s.len().min(cap as usize);
    std::ptr::copy_nonoverlapping(s.as_ptr() as *const c_char, buf, n);
    *buf.add(n.saturating_sub(1)) = 0;
    true
}

unsafe extern "C" fn params_from_text(
    _: *const clap_plugin,
    _: clap_id,
    _: *const c_char,
    _: *mut f64,
) -> bool {
    false
}

unsafe extern "C" fn params_flush(
    plugin: *const clap_plugin,
    input: *const clap_input_events,
    output: *const clap_output_events,
) {
    let p = Plugin::from(plugin);
    p.handle_events(input, None);
    p.report_edit(output);
}

// ---------------------------------------------------------------- gui

#[cfg(target_os = "macos")]
const GUI_API: &CStr = CLAP_WINDOW_API_COCOA;
#[cfg(target_os = "windows")]
const GUI_API: &CStr = CLAP_WINDOW_API_WIN32;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
const GUI_API: &CStr = CLAP_WINDOW_API_X11;

unsafe extern "C" fn gui_is_api_supported(
    _: *const clap_plugin,
    api: *const c_char,
    floating: bool,
) -> bool {
    !floating && CStr::from_ptr(api) == GUI_API
}
unsafe extern "C" fn gui_get_preferred_api(
    _: *const clap_plugin,
    api: *mut *const c_char,
    floating: *mut bool,
) -> bool {
    *api = GUI_API.as_ptr();
    *floating = false;
    true
}
unsafe extern "C" fn gui_create(_: *const clap_plugin, api: *const c_char, floating: bool) -> bool {
    gui_is_api_supported(std::ptr::null(), api, floating)
}
unsafe extern "C" fn gui_destroy(_: *const clap_plugin) {}
unsafe extern "C" fn gui_set_scale(_: *const clap_plugin, _: f64) -> bool {
    true
}
unsafe extern "C" fn gui_get_size(_: *const clap_plugin, w: *mut u32, h: *mut u32) -> bool {
    *w = 320;
    *h = 200;
    true
}
unsafe extern "C" fn gui_can_resize(_: *const clap_plugin) -> bool {
    false
}
unsafe extern "C" fn gui_get_resize_hints(
    _: *const clap_plugin,
    _: *mut clap_gui_resize_hints,
) -> bool {
    false
}
unsafe extern "C" fn gui_adjust_size(_: *const clap_plugin, _: *mut u32, _: *mut u32) -> bool {
    false
}
unsafe extern "C" fn gui_set_size(_: *const clap_plugin, _: u32, _: u32) -> bool {
    false
}
/// Attaching is where the "person" uses the editor.
unsafe extern "C" fn gui_set_parent(plugin: *const clap_plugin, _: *const clap_window) -> bool {
    let p = Plugin::from(plugin);
    p.tag.fetch_add(1, Ordering::AcqRel);
    p.edited.store(true, Ordering::Release);
    let host = &*p.host;
    if let Some(get) = host.get_extension {
        let state =
            get(p.host, CLAP_EXT_STATE.as_ptr()) as *const clap_sys::ext::state::clap_host_state;
        if let Some(mark_dirty) = state.as_ref().and_then(|s| s.mark_dirty) {
            mark_dirty(p.host);
        }
        let params = get(p.host, CLAP_EXT_PARAMS.as_ptr()) as *const clap_host_params;
        if let Some(flush) = params.as_ref().and_then(|s| s.request_flush) {
            flush(p.host);
        }
    }
    true
}
unsafe extern "C" fn gui_set_transient(_: *const clap_plugin, _: *const clap_window) -> bool {
    false
}
unsafe extern "C" fn gui_suggest_title(_: *const clap_plugin, _: *const c_char) {}
unsafe extern "C" fn gui_show(_: *const clap_plugin) -> bool {
    true
}
unsafe extern "C" fn gui_hide(_: *const clap_plugin) -> bool {
    true
}

static GUI: clap_plugin_gui = clap_plugin_gui {
    is_api_supported: Some(gui_is_api_supported),
    get_preferred_api: Some(gui_get_preferred_api),
    create: Some(gui_create),
    destroy: Some(gui_destroy),
    set_scale: Some(gui_set_scale),
    get_size: Some(gui_get_size),
    can_resize: Some(gui_can_resize),
    get_resize_hints: Some(gui_get_resize_hints),
    adjust_size: Some(gui_adjust_size),
    set_size: Some(gui_set_size),
    set_parent: Some(gui_set_parent),
    set_transient: Some(gui_set_transient),
    suggest_title: Some(gui_suggest_title),
    show: Some(gui_show),
    hide: Some(gui_hide),
};

static PARAMS: clap_plugin_params = clap_plugin_params {
    count: Some(params_count),
    get_info: Some(params_info),
    get_value: Some(params_value),
    value_to_text: Some(params_to_text),
    text_to_value: Some(params_from_text),
    flush: Some(params_flush),
};

unsafe extern "C" fn state_save(plugin: *const clap_plugin, stream: *const clap_ostream) -> bool {
    let p = Plugin::from(plugin);
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"CDTP");
    bytes.extend_from_slice(&p.tag.load(Ordering::Relaxed).to_le_bytes());
    for i in 0..p.params().len() {
        bytes.extend_from_slice(&p.get(i).to_le_bytes());
    }
    let s = &*stream;
    let mut off = 0;
    while off < bytes.len() {
        let n = s.write.unwrap()(
            stream,
            bytes[off..].as_ptr() as *const c_void,
            (bytes.len() - off) as u64,
        );
        if n <= 0 {
            return false;
        }
        off += n as usize;
    }
    true
}

unsafe extern "C" fn state_load(plugin: *const clap_plugin, stream: *const clap_istream) -> bool {
    let p = Plugin::from(plugin);
    let s = &*stream;
    let mut bytes = Vec::new();
    let mut buf = [0u8; 256];
    loop {
        let n = s.read.unwrap()(stream, buf.as_mut_ptr() as *mut c_void, buf.len() as u64);
        if n < 0 {
            return false;
        }
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..n as usize]);
    }
    if bytes.len() < 12 || &bytes[..4] != b"CDTP" {
        return false;
    }
    p.tag.store(
        u64::from_le_bytes(bytes[4..12].try_into().unwrap()),
        Ordering::Relaxed,
    );
    for (i, chunk) in bytes[12..]
        .as_chunks::<8>()
        .0
        .iter()
        .enumerate()
        .take(p.params().len())
    {
        p.set(i, f64::from_le_bytes(*chunk));
    }
    true
}

static STATE: clap_plugin_state = clap_plugin_state {
    save: Some(state_save),
    load: Some(state_load),
};

unsafe extern "C" fn audio_ports_count(plugin: *const clap_plugin, is_input: bool) -> u32 {
    match (Plugin::from(plugin).kind, is_input) {
        (Kind::Synth, true) => 0,
        _ => 1,
    }
}

unsafe extern "C" fn audio_ports_get(
    _: *const clap_plugin,
    index: u32,
    is_input: bool,
    info: *mut clap_audio_port_info,
) -> bool {
    if index != 0 {
        return false;
    }
    let info = &mut *info;
    info.id = if is_input { 0 } else { 1 };
    write_str(&mut info.name, if is_input { c"In" } else { c"Out" });
    info.flags = CLAP_AUDIO_PORT_IS_MAIN;
    info.channel_count = 2;
    info.port_type = CLAP_PORT_STEREO.as_ptr();
    info.in_place_pair = u32::MAX;
    true
}

static AUDIO_PORTS: clap_plugin_audio_ports = clap_plugin_audio_ports {
    count: Some(audio_ports_count),
    get: Some(audio_ports_get),
};

unsafe extern "C" fn note_ports_count(_: *const clap_plugin, is_input: bool) -> u32 {
    u32::from(is_input)
}

unsafe extern "C" fn note_ports_get(
    _: *const clap_plugin,
    index: u32,
    is_input: bool,
    info: *mut clap_note_port_info,
) -> bool {
    if index != 0 || !is_input {
        return false;
    }
    let info = &mut *info;
    info.id = 0;
    info.supported_dialects = CLAP_NOTE_DIALECT_CLAP | CLAP_NOTE_DIALECT_MIDI;
    info.preferred_dialect = CLAP_NOTE_DIALECT_CLAP;
    write_str(&mut info.name, c"Notes");
    true
}

static NOTE_PORTS: clap_plugin_note_ports = clap_plugin_note_ports {
    count: Some(note_ports_count),
    get: Some(note_ports_get),
};

unsafe extern "C" fn latency_get(_: *const clap_plugin) -> u32 {
    0
}

static LATENCY: clap_plugin_latency = clap_plugin_latency {
    get: Some(latency_get),
};

// ------------------------------------------------------------ factory

unsafe extern "C" fn factory_count(_: *const clap_plugin_factory) -> u32 {
    2
}

unsafe extern "C" fn factory_descriptor(
    _: *const clap_plugin_factory,
    index: u32,
) -> *const clap_plugin_descriptor {
    match index {
        0 => &GAIN_DESC.0,
        1 => &SYNTH_DESC.0,
        _ => std::ptr::null(),
    }
}

unsafe extern "C" fn factory_create(
    _: *const clap_plugin_factory,
    host: *const clap_host,
    id: *const c_char,
) -> *const clap_plugin {
    let id = CStr::from_ptr(id);
    let (kind, desc) = if id == GAIN_ID {
        (Kind::Gain, &GAIN_DESC.0)
    } else if id == SYNTH_ID {
        (Kind::Synth, &SYNTH_DESC.0)
    } else {
        return std::ptr::null();
    };
    let plugin = Box::into_raw(Box::new(Plugin {
        clap: clap_plugin {
            desc,
            plugin_data: std::ptr::null_mut(),
            init: Some(init),
            destroy: Some(destroy),
            activate: Some(activate),
            deactivate: Some(deactivate),
            start_processing: Some(start_processing),
            stop_processing: Some(stop_processing),
            reset: Some(reset),
            process: Some(process),
            get_extension: Some(get_extension),
            on_main_thread: Some(on_main_thread),
        },
        kind,
        host,
        values: Default::default(),
        tag: AtomicU64::new(0),
        edited: AtomicBool::new(false),
        sample_rate: 48_000.0,
        voices: Vec::new(),
    }));
    (*plugin).clap.plugin_data = plugin as *mut c_void;
    let p = &*plugin;
    for (i, param) in p.params().iter().enumerate() {
        p.set(i, param.default);
    }
    let _ = p.host;
    &(*plugin).clap
}

static FACTORY: clap_plugin_factory = clap_plugin_factory {
    get_plugin_count: Some(factory_count),
    get_plugin_descriptor: Some(factory_descriptor),
    create_plugin: Some(factory_create),
};

unsafe extern "C" fn entry_init(_: *const c_char) -> bool {
    true
}
unsafe extern "C" fn entry_deinit() {}
unsafe extern "C" fn entry_factory(id: *const c_char) -> *const c_void {
    if CStr::from_ptr(id) == CLAP_PLUGIN_FACTORY_ID {
        &FACTORY as *const _ as *const c_void
    } else {
        std::ptr::null()
    }
}

#[allow(non_upper_case_globals)]
#[no_mangle]
pub static clap_entry: clap_plugin_entry = clap_plugin_entry {
    clap_version: CLAP_VERSION,
    init: Some(entry_init),
    deinit: Some(entry_deinit),
    get_factory: Some(entry_factory),
};
