//! VST3 hosting through the C++ shim in `vst3-shim/`.
//!
//! The VST3 API is C++ COM-style interfaces, so a small C++ layer built
//! against Steinberg's SDK (MIT licensed since October 2025) does the
//! hosting and exposes a flat C API that this module wraps. `build.rs`
//! compiles it when the SDK is present (`VST3_SDK_DIR`, or
//! `third_party/vst3sdk`; `scripts/fetch-vst3-sdk.sh` fetches it). Without
//! the SDK the host still builds, and VST3 plugins report that this build
//! can't load them.

#[cfg(has_vst3)]
pub use imp::{scan, Vst3Plugin};

#[cfg(not(has_vst3))]
pub use stub::{scan, Vst3Plugin};

#[cfg(not(has_vst3))]
mod stub {
    use crate::plugin::HostedPlugin;
    use daw_plugin_ipc::PluginInfo;
    use std::path::Path;
    use std::sync::Arc;

    const MISSING: &str = "this build of Collab DAW was made without the VST3 SDK";

    pub fn scan(_: &Path) -> Result<Vec<PluginInfo>, String> {
        Err(MISSING.into())
    }

    pub enum Vst3Plugin {}

    impl Vst3Plugin {
        pub fn load(_: &Path, _: &str, _: f64) -> Result<Arc<dyn HostedPlugin>, String> {
            Err(MISSING.into())
        }
    }
}

#[cfg(has_vst3)]
mod imp {
    use crate::plugin::{AudioIo, EditorPlan, HostedPlugin, MainRequest};
    use daw_plugin_ipc::protocol::{Event, LoadedPlugin, ParamInfo, PluginInfo};
    use daw_plugin_ipc::shm::EventKind;
    use raw_window_handle::RawWindowHandle;
    use std::ffi::{c_char, c_int, c_void, CStr, CString};
    use std::path::Path;
    use std::sync::Arc;

    #[repr(C)]
    struct Shim {
        _private: [u8; 0],
    }

    #[repr(C)]
    struct ShimInfo {
        latency: u32,
        input_channels: u32,
        output_channels: u32,
        accepts_notes: c_int,
        has_editor: c_int,
        name: [c_char; 256],
    }

    #[repr(C)]
    struct ShimParam {
        id: u32,
        name: [c_char; 256],
        module: [c_char; 256],
        default_normalized: f64,
        value_normalized: f64,
        step_count: i32,
        flags: i32,
    }

    #[repr(C)]
    struct ShimEvent {
        offset: i32,
        kind: i32,
        channel: i32,
        key: i32,
        velocity: f32,
        param: u32,
        value: f64,
    }

    #[repr(C)]
    struct ShimTransport {
        playing: c_int,
        frame: i64,
        tempo: f64,
        beats: f64,
        bar_start_beats: f64,
        num: c_int,
        den: c_int,
    }

    #[repr(C)]
    struct ShimOut {
        kind: c_int,
        id: u32,
        value: f64,
        width: c_int,
        height: c_int,
    }

    const OUT_PARAM: c_int = 0;
    const OUT_GESTURE_BEGIN: c_int = 1;
    const OUT_GESTURE_END: c_int = 2;
    const OUT_DIRTY: c_int = 3;
    const OUT_LATENCY: c_int = 4;
    const OUT_RESIZE: c_int = 5;
    const OUT_PARAMS_CHANGED: c_int = 6;

    // kIsReadOnly = 1 << 1, kIsHidden = 1 << 4 (ParameterInfo::ParameterFlags)
    const FLAG_AUTOMATE: i32 = 1;
    const FLAG_READ_ONLY: i32 = 1 << 1;
    const FLAG_HIDDEN: i32 = 1 << 4;
    const FLAG_BYPASS: i32 = 1 << 16;

    extern "C" {
        fn cdaw_vst3_scan(path: *const c_char, error: *mut *mut c_char) -> *mut c_char;
        fn cdaw_vst3_free_string(s: *mut c_char);
        fn cdaw_vst3_load(
            path: *const c_char,
            class_id: *const c_char,
            sample_rate: f64,
            max_block: c_int,
            error: *mut *mut c_char,
        ) -> *mut Shim;
        fn cdaw_vst3_destroy(h: *mut Shim);
        fn cdaw_vst3_info(h: *mut Shim, out: *mut ShimInfo);
        fn cdaw_vst3_param_count(h: *mut Shim) -> c_int;
        fn cdaw_vst3_param_info(h: *mut Shim, index: c_int, out: *mut ShimParam) -> c_int;
        fn cdaw_vst3_set_param(h: *mut Shim, id: u32, value: f64);
        fn cdaw_vst3_save_state(h: *mut Shim, data: *mut *mut u8, len: *mut usize) -> c_int;
        fn cdaw_vst3_load_state(h: *mut Shim, data: *const u8, len: usize) -> c_int;
        fn cdaw_vst3_free_data(data: *mut u8);
        fn cdaw_vst3_process(
            h: *mut Shim,
            in_l: *const f32,
            in_r: *const f32,
            out_l: *mut f32,
            out_r: *mut f32,
            frames: c_int,
            events: *const ShimEvent,
            n_events: c_int,
            transport: *const ShimTransport,
            offline: c_int,
        );
        fn cdaw_vst3_flush(h: *mut Shim);
        fn cdaw_vst3_stop_processing(h: *mut Shim);
        fn cdaw_vst3_poll(h: *mut Shim, out: *mut ShimOut) -> c_int;
        fn cdaw_vst3_latency(h: *mut Shim) -> u32;
        fn cdaw_vst3_editor_create(
            h: *mut Shim,
            platform: *const c_char,
            w: *mut c_int,
            hgt: *mut c_int,
            resizable: *mut c_int,
        ) -> c_int;
        fn cdaw_vst3_editor_attach(
            h: *mut Shim,
            parent: *mut c_void,
            platform: *const c_char,
        ) -> c_int;
        fn cdaw_vst3_editor_resized(h: *mut Shim, w: *mut c_int, hgt: *mut c_int);
        fn cdaw_vst3_editor_close(h: *mut Shim);
    }

    fn take_error(e: *mut c_char) -> String {
        if e.is_null() {
            return "unknown error".into();
        }
        // SAFETY: the shim returns a malloc'd C string.
        let s = unsafe { CStr::from_ptr(e).to_string_lossy().into_owned() };
        unsafe { cdaw_vst3_free_string(e) };
        s
    }

    fn c_path(path: &Path) -> CString {
        CString::new(path.to_string_lossy().as_bytes()).unwrap_or_default()
    }

    fn chars(c: &[c_char]) -> String {
        let bytes: Vec<u8> = c
            .iter()
            .take_while(|&&b| b != 0)
            .map(|&b| b as u8)
            .collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    pub fn scan(path: &Path) -> Result<Vec<PluginInfo>, String> {
        let p = c_path(path);
        let mut err = std::ptr::null_mut();
        // SAFETY: valid C strings; the shim returns malloc'd JSON or an error.
        let json = unsafe { cdaw_vst3_scan(p.as_ptr(), &mut err) };
        if json.is_null() {
            return Err(take_error(err));
        }
        let s = unsafe { CStr::from_ptr(json).to_string_lossy().into_owned() };
        unsafe { cdaw_vst3_free_string(json) };
        let mut plugins: Vec<PluginInfo> = serde_json::from_str(&s).map_err(|e| e.to_string())?;
        for p in &mut plugins {
            p.path = path.to_path_buf();
        }
        Ok(plugins)
    }

    pub struct Vst3Plugin {
        h: *mut Shim,
        loaded: LoadedPlugin,
    }

    // The shim follows VST3's threading rules: the methods documented as
    // main-thread are only called there, process/flush on the audio thread.
    unsafe impl Send for Vst3Plugin {}
    unsafe impl Sync for Vst3Plugin {}

    fn platform() -> &'static CStr {
        if cfg!(target_os = "macos") {
            c"NSView"
        } else if cfg!(windows) {
            c"HWND"
        } else {
            c"X11EmbedWindowID"
        }
    }

    impl Vst3Plugin {
        pub fn load(
            path: &Path,
            id: &str,
            sample_rate: f64,
        ) -> Result<Arc<dyn HostedPlugin>, String> {
            let p = c_path(path);
            let class = CString::new(id).map_err(|e| e.to_string())?;
            let mut err = std::ptr::null_mut();
            // SAFETY: valid arguments; returns null and an error on failure.
            let h = unsafe {
                cdaw_vst3_load(
                    p.as_ptr(),
                    class.as_ptr(),
                    sample_rate,
                    daw_plugin_ipc::MAX_BLOCK as c_int,
                    &mut err,
                )
            };
            if h.is_null() {
                return Err(take_error(err));
            }
            // SAFETY: zeroed POD out-struct.
            let mut info: ShimInfo = unsafe { std::mem::zeroed() };
            unsafe { cdaw_vst3_info(h, &mut info) };
            let loaded = LoadedPlugin {
                name: chars(&info.name),
                latency_frames: info.latency,
                has_editor: info.has_editor != 0,
                input_channels: info.input_channels,
                output_channels: info.output_channels,
                accepts_notes: info.accepts_notes != 0,
            };
            Ok(Arc::new(Vst3Plugin { h, loaded }))
        }
    }

    impl HostedPlugin for Vst3Plugin {
        fn loaded(&self) -> LoadedPlugin {
            self.loaded.clone()
        }

        fn params(&self) -> Vec<ParamInfo> {
            let n = unsafe { cdaw_vst3_param_count(self.h) };
            (0..n)
                .filter_map(|i| {
                    // SAFETY: zeroed POD out-struct.
                    let mut p: ShimParam = unsafe { std::mem::zeroed() };
                    if unsafe { cdaw_vst3_param_info(self.h, i, &mut p) } == 0 {
                        return None;
                    }
                    // VST3 parameters are normalized 0..1 everywhere, so the
                    // project stores normalized values.
                    Some(ParamInfo {
                        id: p.id,
                        name: chars(&p.name),
                        module: chars(&p.module),
                        min: 0.0,
                        max: 1.0,
                        default: p.default_normalized,
                        value: p.value_normalized,
                        stepped: p.step_count > 0,
                        automatable: p.flags & FLAG_AUTOMATE != 0,
                        hidden: p.flags & (FLAG_READ_ONLY | FLAG_HIDDEN | FLAG_BYPASS) != 0,
                    })
                })
                .collect()
        }

        fn queue_params(&self, values: &[(u32, f64)]) {
            for &(id, v) in values {
                unsafe { cdaw_vst3_set_param(self.h, id, v) };
            }
        }

        fn save_state(&self) -> Result<Vec<u8>, String> {
            let mut data = std::ptr::null_mut();
            let mut len = 0usize;
            if unsafe { cdaw_vst3_save_state(self.h, &mut data, &mut len) } == 0 {
                return Err("the plugin failed to save its state".into());
            }
            // SAFETY: the shim returns a malloc'd buffer of `len` bytes.
            let bytes = unsafe { std::slice::from_raw_parts(data, len).to_vec() };
            unsafe { cdaw_vst3_free_data(data) };
            Ok(bytes)
        }

        fn load_state(&self, data: &[u8]) -> Result<(), String> {
            if unsafe { cdaw_vst3_load_state(self.h, data.as_ptr(), data.len()) } == 0 {
                return Err("the plugin rejected the saved state".into());
            }
            Ok(())
        }

        fn create_editor(&self, _title: &str, _scale: f64) -> Result<Option<EditorPlan>, String> {
            let (mut w, mut h, mut r) = (0, 0, 0);
            let ok = unsafe {
                cdaw_vst3_editor_create(self.h, platform().as_ptr(), &mut w, &mut h, &mut r)
            };
            if ok == 0 {
                return Ok(None);
            }
            Ok(Some(EditorPlan::Embedded {
                width: w.max(1) as u32,
                height: h.max(1) as u32,
                resizable: r != 0,
            }))
        }

        fn attach_editor(&self, parent: RawWindowHandle) -> Result<(), String> {
            let ptr: *mut c_void = match parent {
                RawWindowHandle::AppKit(h) => h.ns_view.as_ptr(),
                RawWindowHandle::Win32(h) => h.hwnd.get() as *mut c_void,
                RawWindowHandle::Xlib(h) => h.window as *mut c_void,
                RawWindowHandle::Xcb(h) => h.window.get() as usize as *mut c_void,
                _ => return Err("this window system isn't supported for plugin editors".into()),
            };
            if unsafe { cdaw_vst3_editor_attach(self.h, ptr, platform().as_ptr()) } == 0 {
                return Err("the plugin couldn't attach its editor".into());
            }
            Ok(())
        }

        fn editor_resized(&self, width: u32, height: u32) -> (u32, u32) {
            let (mut w, mut h) = (width as c_int, height as c_int);
            unsafe { cdaw_vst3_editor_resized(self.h, &mut w, &mut h) };
            (w.max(1) as u32, h.max(1) as u32)
        }

        fn close_editor(&self) {
            unsafe { cdaw_vst3_editor_close(self.h) };
        }

        fn idle(&self) -> Vec<MainRequest> {
            let mut out = Vec::new();
            let mut last: Vec<(u32, f64)> = Vec::new();
            loop {
                // SAFETY: zeroed POD out-struct.
                let mut e: ShimOut = unsafe { std::mem::zeroed() };
                if unsafe { cdaw_vst3_poll(self.h, &mut e) } == 0 {
                    break;
                }
                match e.kind {
                    OUT_PARAM => match last.iter_mut().find(|(i, _)| *i == e.id) {
                        Some(slot) => slot.1 = e.value,
                        None => last.push((e.id, e.value)),
                    },
                    OUT_GESTURE_BEGIN | OUT_GESTURE_END => {
                        out.push(MainRequest::Event(Event::ParamGesture {
                            id: e.id,
                            begin: e.kind == OUT_GESTURE_BEGIN,
                        }))
                    }
                    OUT_DIRTY => out.push(MainRequest::Event(Event::StateDirty)),
                    OUT_LATENCY => out.push(MainRequest::Event(Event::LatencyChanged {
                        frames: e.value as u32,
                    })),
                    OUT_RESIZE => out.push(MainRequest::ResizeEditor(
                        e.width.max(1) as u32,
                        e.height.max(1) as u32,
                    )),
                    OUT_PARAMS_CHANGED => out.push(MainRequest::Event(Event::ParamsChanged)),
                    _ => {}
                }
            }
            out.extend(
                last.into_iter()
                    .map(|(id, value)| MainRequest::Event(Event::ParamChanged { id, value })),
            );
            out
        }

        fn process(&self, io: AudioIo<'_>) {
            let frames = io.output[0].len().min(io.output[1].len());
            // On the stack: no allocation on the audio thread.
            let mut buf = [const {
                ShimEvent {
                    offset: 0,
                    kind: 0,
                    channel: 0,
                    key: 0,
                    velocity: 0.0,
                    param: 0,
                    value: 0.0,
                }
            }; daw_plugin_ipc::MAX_EVENTS];
            let n = io.events.len().min(buf.len());
            for (dst, e) in buf.iter_mut().zip(io.events) {
                *dst = ShimEvent {
                    offset: e.offset as i32,
                    kind: match e.kind() {
                        EventKind::NoteOn => 0,
                        EventKind::NoteOff => 1,
                        EventKind::AllNotesOff => 2,
                        EventKind::ParamValue => 3,
                    },
                    channel: i32::from(e.channel),
                    key: i32::from(e.key),
                    velocity: f32::from(e.velocity) / 127.0,
                    param: e.param,
                    value: e.value,
                };
            }
            let t = io.transport;
            let transport = ShimTransport {
                playing: c_int::from(t.playing),
                frame: t.frame as i64,
                tempo: t.tempo,
                beats: t.beats,
                bar_start_beats: t.bar_start_beats,
                num: c_int::from(t.time_sig[0].max(1)),
                den: c_int::from(t.time_sig[1].max(1)),
            };
            let [ol, or] = io.output;
            // SAFETY: audio thread; all buffers are `frames` long.
            unsafe {
                cdaw_vst3_process(
                    self.h,
                    io.input[0].as_ptr(),
                    io.input[1].as_ptr(),
                    ol.as_mut_ptr(),
                    or.as_mut_ptr(),
                    frames as c_int,
                    buf.as_ptr(),
                    n as c_int,
                    &transport,
                    c_int::from(io.offline),
                )
            };
        }

        fn flush(&self) {
            unsafe { cdaw_vst3_flush(self.h) };
        }

        fn stop_processing(&self) {
            unsafe { cdaw_vst3_stop_processing(self.h) };
        }

        fn latency(&self) -> u32 {
            unsafe { cdaw_vst3_latency(self.h) }
        }
    }

    impl Drop for Vst3Plugin {
        fn drop(&mut self) {
            unsafe { cdaw_vst3_destroy(self.h) };
        }
    }
}
