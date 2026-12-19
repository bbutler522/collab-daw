//! Hosting one plugin instance for the app.
//!
//! Three threads:
//!
//! * **main**: owns the plugin's main-thread calls and its editor window.
//!   Runs a winit event loop where there is a display (always on macOS and
//!   Windows, where plugin UIs need the main thread's run loop), or a plain
//!   loop without one (headless Linux, tests).
//! * **stdin reader**: turns request lines into messages for the main loop.
//!   When the app goes away its pipe closes, and the host exits.
//! * **audio**: waits on the semaphore, runs each block the app hands over
//!   through the plugin and publishes it back.

use crate::plugin::{AudioIo, EditorPlan, HostedPlugin, MainRequest};
use daw_plugin_ipc::protocol::{Envelope, Event, Message, Reply, ReplyResult, Request};
use daw_plugin_ipc::shm::{Mapping, FLAG_OFFLINE};
use daw_plugin_ipc::signal::Signal;
use daw_plugin_ipc::PluginFormat;
use raw_window_handle::HasWindowHandle;
use std::fs::File;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::{StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowId};

const TICK: Duration = Duration::from_millis(16);

enum MainMsg {
    Request(Envelope),
    StdinClosed,
}

/// What the threads share.
struct Shared {
    map: Mapping,
    signal: Signal,
    plugin: OnceLock<Arc<dyn HostedPlugin>>,
    out: Mutex<File>,
    /// The loaded plugin's sample rate (0 before loading).
    sample_rate: std::sync::atomic::AtomicU32,
}

impl Shared {
    fn send(&self, msg: &Message) {
        let mut line = serde_json::to_string(msg).expect("serializable");
        line.push('\n');
        let mut out = self.out.lock().unwrap_or_else(|e| e.into_inner());
        // If the app is gone the stdin reader ends us shortly.
        let _ = out.write_all(line.as_bytes()).and_then(|_| out.flush());
    }

    fn reply(&self, id: u64, result: Result<Reply, String>) {
        self.send(&Message::Reply {
            id,
            result: ReplyResult::from(result),
        });
    }

    fn event(&self, event: Event) {
        self.send(&Message::Event { event });
    }
}

/// Keeps the protocol pipe for ourselves and points file descriptor 1 at
/// stderr, so a plugin that prints can't corrupt the protocol.
#[cfg(unix)]
fn take_stdout() -> File {
    use std::os::fd::FromRawFd;
    // SAFETY: plain descriptor juggling at startup, before other threads.
    unsafe {
        let fd = libc::dup(1);
        libc::dup2(2, 1);
        File::from_raw_fd(fd)
    }
}

#[cfg(windows)]
fn take_stdout() -> File {
    use std::os::windows::io::FromRawHandle;
    extern "C" {
        fn _dup(fd: i32) -> i32;
        fn _dup2(from: i32, to: i32) -> i32;
        fn _get_osfhandle(fd: i32) -> isize;
    }
    // SAFETY: CRT descriptor juggling at startup, before other threads.
    unsafe {
        let fd = _dup(1);
        _dup2(2, 1);
        File::from_raw_handle(_get_osfhandle(fd) as *mut std::ffi::c_void)
    }
}

pub fn serve(shm: PathBuf, signal_name: &str) -> i32 {
    let out = take_stdout();
    let map = match Mapping::open(&shm) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("[host] can't map {}: {e}", shm.display());
            return 1;
        }
    };
    let signal = match Signal::open(signal_name) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("[host] can't open signal {signal_name}: {e}");
            return 1;
        }
    };
    let shared = Arc::new(Shared {
        map,
        signal,
        plugin: OnceLock::new(),
        out: Mutex::new(out),
        sample_rate: std::sync::atomic::AtomicU32::new(0),
    });
    // The first line tells the app both names can be removed.
    shared.event(Event::Log {
        message: "host ready".into(),
    });

    let audio = {
        let shared = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("plugin-audio".into())
            .spawn(move || audio_loop(&shared))
            .expect("spawn audio thread")
    };

    let (tx, rx) = mpsc::channel::<MainMsg>();
    let mut host = Host {
        shared,
        audio: Some(audio),
        window: None,
        quit: false,
    };

    // winit panics (rather than failing) when X11 is there but a library it
    // loads at run time, such as libxkbcommon-x11, isn't. Treat that like
    // having no display.
    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let built = std::panic::catch_unwind(|| {
        EventLoop::<MainMsg>::with_user_event()
            .build_with_policy()
            .map_err(|e| e.to_string())
    })
    .unwrap_or_else(|panic| {
        let why = panic
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
            .unwrap_or_default();
        Err(format!("the window system failed to start: {why}"))
    });
    std::panic::set_hook(previous_hook);
    match built {
        Ok(event_loop) => {
            let proxy = event_loop.create_proxy();
            spawn_stdin_reader(move |m| proxy.send_event(m).is_ok());
            drop(tx);
            let mut app = WinitApp { host: &mut host };
            if let Err(e) = event_loop.run_app(&mut app) {
                eprintln!("[host] event loop failed: {e}");
            }
        }
        Err(e) => {
            // No display (headless Linux): no editors, everything else works.
            eprintln!("[host] no window system ({e}); editors are unavailable");
            spawn_stdin_reader(move |m| tx.send(m).is_ok());
            let mut next_tick = Instant::now() + TICK;
            while !host.quit {
                match rx.recv_timeout(next_tick.saturating_duration_since(Instant::now())) {
                    Ok(msg) => host.handle(msg, None),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        host.handle(MainMsg::StdinClosed, None)
                    }
                }
                if Instant::now() >= next_tick {
                    host.tick();
                    next_tick = Instant::now() + TICK;
                }
            }
        }
    }
    host.teardown();
    0
}

/// Builds the event loop, without a Dock icon on macOS: the host is a
/// helper, its windows belong to the app.
trait BuildWithPolicy {
    fn build_with_policy(&mut self) -> Result<EventLoop<MainMsg>, winit::error::EventLoopError>;
}

impl BuildWithPolicy for winit::event_loop::EventLoopBuilder<MainMsg> {
    fn build_with_policy(&mut self) -> Result<EventLoop<MainMsg>, winit::error::EventLoopError> {
        #[cfg(target_os = "macos")]
        {
            use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
            self.with_activation_policy(ActivationPolicy::Accessory);
        }
        self.build()
    }
}

fn spawn_stdin_reader(send: impl Fn(MainMsg) -> bool + Send + 'static) {
    std::thread::Builder::new()
        .name("plugin-stdin".into())
        .spawn(move || {
            let stdin = std::io::stdin();
            for line in stdin.lock().lines() {
                let Ok(line) = line else { break };
                if line.trim().is_empty() {
                    continue;
                }
                match serde_json::from_str::<Envelope>(&line) {
                    Ok(env) => {
                        if !send(MainMsg::Request(env)) {
                            return;
                        }
                    }
                    Err(e) => eprintln!("[host] unreadable request ({e}): {line}"),
                }
            }
            send(MainMsg::StdinClosed);
        })
        .expect("spawn stdin reader");
}

fn audio_loop(shared: &Shared) {
    let header = shared.map.header();
    let s = shared.map.ptr();
    // The last block answered, not the last one asked for: this thread can
    // start after the app has already sent its first block.
    let mut last = header.response.load(Ordering::Acquire);
    // Promoted on the first real-time block, when the block size is known.
    let mut realtime: Option<audio_thread_priority::RtPriorityHandle> = None;
    let mut tried_realtime = false;
    loop {
        if shared.signal.wait().is_err() {
            break;
        }
        if header.quit.load(Ordering::Acquire) != 0 {
            if let Some(p) = shared.plugin.get() {
                p.stop_processing();
            }
            break;
        }
        let req = header.request.load(Ordering::Acquire);
        if req == last {
            // Woken without a block: apply parameters now.
            if let Some(p) = shared.plugin.get() {
                p.flush();
            }
            continue;
        }
        last = req;
        let frames =
            (header.frames.load(Ordering::Relaxed) as usize).min(daw_plugin_ipc::MAX_BLOCK);
        let n_events =
            (header.event_count.load(Ordering::Relaxed) as usize).min(daw_plugin_ipc::MAX_EVENTS);
        let offline = header.flags.load(Ordering::Relaxed) & FLAG_OFFLINE != 0;
        let rate = shared.sample_rate.load(Ordering::Relaxed);
        if !offline && !tried_realtime && rate > 0 && frames > 0 {
            tried_realtime = true;
            match audio_thread_priority::promote_current_thread_to_real_time(frames as u32, rate) {
                Ok(handle) => realtime = Some(handle),
                Err(e) => eprintln!("[host] audio thread stays at normal priority: {e}"),
            }
        }
        // SAFETY: request != response, so the app has handed us the block
        // and won't touch it until we publish `response`.
        unsafe {
            let block = &mut *s;
            let [ol, or] = &mut block.output;
            let io = AudioIo {
                input: [&block.input[0][..frames], &block.input[1][..frames]],
                output: [&mut ol[..frames], &mut or[..frames]],
                events: &block.events[..n_events],
                transport: &block.transport,
                offline,
            };
            match shared.plugin.get() {
                Some(p) => {
                    p.process(io);
                    header.latency.store(p.latency(), Ordering::Relaxed);
                }
                None => {
                    let [ol, or] = io.output;
                    ol.copy_from_slice(io.input[0]);
                    or.copy_from_slice(io.input[1]);
                }
            }
        }
        header.processed.fetch_add(1, Ordering::Relaxed);
        header.response.store(req, Ordering::Release);
    }
    if let Some(handle) = realtime {
        let _ = audio_thread_priority::demote_current_thread_from_real_time(handle);
    }
}

struct EditorWindow {
    window: Window,
    resizable: bool,
}

struct Host {
    shared: Arc<Shared>,
    audio: Option<JoinHandle<()>>,
    window: Option<EditorWindow>,
    quit: bool,
}

impl Host {
    fn plugin(&self) -> Result<&Arc<dyn HostedPlugin>, String> {
        self.shared
            .plugin
            .get()
            .ok_or_else(|| "no plugin loaded".to_string())
    }

    fn handle(&mut self, msg: MainMsg, el: Option<&ActiveEventLoop>) {
        let env = match msg {
            MainMsg::StdinClosed => {
                self.quit = true;
                return;
            }
            MainMsg::Request(env) => env,
        };
        let id = env.id;
        let result = match env.request {
            Request::Load {
                format,
                path,
                id: plugin_id,
                sample_rate,
                max_block: _,
                offline: _,
            } => self.load(format, &path, &plugin_id, sample_rate),
            Request::Params => self.plugin().map(|p| Reply::Params { params: p.params() }),
            Request::SetParams { values } => {
                if let Ok(p) = self.plugin() {
                    p.queue_params(&values);
                    // Wake the audio thread in case no block is coming.
                    self.shared.signal.post();
                }
                return;
            }
            Request::SaveState { path } => self
                .plugin()
                .and_then(|p| p.save_state())
                .and_then(|bytes| std::fs::write(&path, bytes).map_err(|e| e.to_string()))
                .map(|_| Reply::Done),
            Request::LoadState { path } => std::fs::read(&path)
                .map_err(|e| e.to_string())
                .and_then(|bytes| self.plugin().and_then(|p| p.load_state(&bytes)))
                .map(|_| Reply::Done),
            Request::OpenEditor { title } => self.open_editor(&title, el),
            Request::CloseEditor => {
                self.close_editor();
                Ok(Reply::Done)
            }
            Request::Shutdown => {
                self.quit = true;
                Ok(Reply::Done)
            }
        };
        self.shared.reply(id, result);
    }

    fn load(
        &mut self,
        format: PluginFormat,
        path: &std::path::Path,
        id: &str,
        sample_rate: f64,
    ) -> Result<Reply, String> {
        if self.shared.plugin.get().is_some() {
            return Err("a plugin is already loaded".into());
        }
        let wake = {
            let shared = Arc::clone(&self.shared);
            Box::new(move || shared.signal.post()) as Box<dyn Fn() + Send + Sync>
        };
        let plugin: Arc<dyn HostedPlugin> = match format {
            PluginFormat::Clap => crate::clap::ClapPlugin::load(path, id, sample_rate, wake)?,
            PluginFormat::Vst3 => crate::vst3::Vst3Plugin::load(path, id, sample_rate)?,
        };
        let loaded = plugin.loaded();
        self.shared
            .sample_rate
            .store(sample_rate.round() as u32, Ordering::Relaxed);
        self.shared
            .map
            .header()
            .latency
            .store(loaded.latency_frames, Ordering::Relaxed);
        let _ = self.shared.plugin.set(plugin);
        Ok(Reply::Loaded(loaded))
    }

    fn open_editor(&mut self, title: &str, el: Option<&ActiveEventLoop>) -> Result<Reply, String> {
        let plugin = Arc::clone(self.plugin()?);
        if let Some(w) = &self.window {
            w.window.focus_window();
            return Ok(Reply::Editor { opened: true });
        }
        let Some(el) = el else {
            return Err("plugin editors need a display".into());
        };
        let scale = el.primary_monitor().map_or(1.0, |m| m.scale_factor());
        let Some(plan) = plugin.create_editor(title, scale)? else {
            return Ok(Reply::Editor { opened: false });
        };
        let EditorPlan::Embedded {
            width,
            height,
            resizable,
        } = plan
        else {
            return Ok(Reply::Editor { opened: true });
        };
        let size: winit::dpi::Size = if cfg!(target_os = "macos") {
            winit::dpi::LogicalSize::new(width, height).into()
        } else {
            winit::dpi::PhysicalSize::new(width, height).into()
        };
        let attrs = Window::default_attributes()
            .with_title(title)
            .with_inner_size(size)
            .with_resizable(resizable)
            .with_visible(true);
        let window = el.create_window(attrs).map_err(|e| {
            plugin.close_editor();
            e.to_string()
        })?;
        let handle = window.window_handle().map_err(|e| e.to_string())?.as_raw();
        if let Err(e) = plugin.attach_editor(handle) {
            plugin.close_editor();
            return Err(e);
        }
        window.focus_window();
        self.window = Some(EditorWindow { window, resizable });
        Ok(Reply::Editor { opened: true })
    }

    fn close_editor(&mut self) {
        if let Some(p) = self.shared.plugin.get() {
            p.close_editor();
        }
        self.window = None;
    }

    fn tick(&mut self) {
        let Some(plugin) = self.shared.plugin.get().cloned() else {
            return;
        };
        for req in plugin.idle() {
            match req {
                MainRequest::Event(e) => self.shared.event(e),
                MainRequest::ResizeEditor(w, h) => {
                    if let Some(win) = &self.window {
                        let size: winit::dpi::Size = if cfg!(target_os = "macos") {
                            winit::dpi::LogicalSize::new(w, h).into()
                        } else {
                            winit::dpi::PhysicalSize::new(w, h).into()
                        };
                        let _ = win.window.request_inner_size(size);
                    }
                }
                MainRequest::EditorGone => {
                    self.window = None;
                    self.shared.event(Event::EditorClosed);
                }
            }
        }
    }

    fn window_event(&mut self, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => {
                self.close_editor();
                self.shared.event(Event::EditorClosed);
            }
            WindowEvent::Resized(size) => {
                let Some(win) = &self.window else { return };
                if !win.resizable {
                    return;
                }
                let (w, h) = if cfg!(target_os = "macos") {
                    let l = size.to_logical::<u32>(win.window.scale_factor());
                    (l.width, l.height)
                } else {
                    (size.width, size.height)
                };
                if let Some(p) = self.shared.plugin.get() {
                    let (aw, ah) = p.editor_resized(w, h);
                    if (aw, ah) != (w, h) {
                        let size: winit::dpi::Size = if cfg!(target_os = "macos") {
                            winit::dpi::LogicalSize::new(aw, ah).into()
                        } else {
                            winit::dpi::PhysicalSize::new(aw, ah).into()
                        };
                        let _ = win.window.request_inner_size(size);
                    }
                }
            }
            _ => {}
        }
    }

    /// Stops the audio thread and unloads the plugin, on the main thread.
    fn teardown(&mut self) {
        self.close_editor();
        let header = self.shared.map.header();
        header.quit.store(1, Ordering::Release);
        self.shared.signal.post();
        if let Some(audio) = self.audio.take() {
            let _ = audio.join();
        }
        // Dropping the last reference deactivates and destroys the plugin.
        // `exit` follows, so OnceLock's value is simply leaked if another
        // reference is still around.
    }
}

struct WinitApp<'a> {
    host: &'a mut Host,
}

impl ApplicationHandler<MainMsg> for WinitApp<'_> {
    fn resumed(&mut self, _: &ActiveEventLoop) {}

    fn new_events(&mut self, el: &ActiveEventLoop, cause: StartCause) {
        if matches!(
            cause,
            StartCause::ResumeTimeReached { .. } | StartCause::Init
        ) {
            self.host.tick();
            el.set_control_flow(ControlFlow::WaitUntil(Instant::now() + TICK));
        }
    }

    fn user_event(&mut self, el: &ActiveEventLoop, msg: MainMsg) {
        self.host.handle(msg, Some(el));
        if self.host.quit {
            el.exit();
        }
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        self.host.window_event(event);
    }
}
