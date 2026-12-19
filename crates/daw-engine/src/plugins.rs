//! Hosted third-party plugins, as the engine sees them.
//!
//! [`PluginManager`] keeps one host process per plugin slot in the project
//! (an insert, or an instrument track's instrument), starting and stopping
//! them as the project changes. Loading happens on background threads; a
//! slot passes audio through (or, for an instrument, stays silent) until its
//! plugin is ready, then the engine recompiles with it in place.
//!
//! The project document is the source of truth for parameters and state:
//! [`PluginManager::sync`] sends each plugin the parameter values and state
//! the document holds. Changes a plugin makes itself (a knob turned in its
//! editor) come back as [`PluginEvent`]s for the UI to write into the
//! document, which then reaches every collaborator.

use crate::processor::{AudioBlock, Processor};
use daw_model::{PluginSlot, Project};
use daw_plugin_ipc::protocol::{
    Event, LoadedPlugin, ParamInfo, PluginFormat, PluginInfo, Reply, Request,
};
use daw_plugin_ipc::{HostError, HostEvent, HostProcess, RtOutcome, RtPlugin};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long a parameter the plugin changed itself ignores the document,
/// so the document's (slightly older) copy doesn't drag it back mid-drag.
const PLUGIN_OWNS_PARAM_FOR: Duration = Duration::from_millis(500);
const LOAD_TIMEOUT: Duration = Duration::from_secs(60);
const CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// Where a slot's plugin is at.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum SlotStatus {
    Loading,
    #[serde(rename_all = "camelCase")]
    Ready {
        has_editor: bool,
        latency_frames: u32,
    },
    /// This machine doesn't have the plugin.
    Missing,
    /// It's here but wouldn't load.
    Failed {
        error: String,
    },
    /// Its process died. `reload` brings it back from the document's state.
    Crashed,
}

impl SlotStatus {
    pub fn is_ready(&self) -> bool {
        matches!(self, SlotStatus::Ready { .. })
    }
}

/// Something the UI should know about.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum PluginEvent {
    Status {
        slot: String,
        status: SlotStatus,
    },
    /// The plugin changed a parameter itself: write it into the document.
    Param {
        slot: String,
        id: u32,
        value: f64,
    },
    Gesture {
        slot: String,
        id: u32,
        begin: bool,
    },
    /// State beyond the parameters changed: save it into the document.
    StateDirty {
        slot: String,
    },
    ParamsChanged {
        slot: String,
    },
    EditorClosed {
        slot: String,
    },
}

/// What a compile needs from the plugins.
pub trait PluginLookup {
    /// The audio-thread handle of a ready plugin.
    fn rt(&self, slot: &str) -> Option<RtPlugin>;
    /// Whether the slot's plugin will play on this machine (ready, or
    /// loading fine). A frozen render stands in where it won't.
    fn plays_live(&self, slot: &str) -> bool;
}

/// No plugins at all (tests, and projects before the manager is set up).
pub struct NoPlugins;

impl PluginLookup for NoPlugins {
    fn rt(&self, _: &str) -> Option<RtPlugin> {
        None
    }
    fn plays_live(&self, _: &str) -> bool {
        false
    }
}

/// An insert effect that runs in a host process.
pub struct PluginFx {
    rt: RtPlugin,
    /// Automation for the next block (capacity fixed up front).
    events: Vec<daw_plugin_ipc::ShmEvent>,
}

/// Automated parameters one plugin insert takes per block.
const MAX_AUTOMATED_PARAMS: usize = 64;

impl PluginFx {
    pub fn new(rt: RtPlugin) -> Self {
        Self {
            rt,
            events: Vec::with_capacity(MAX_AUTOMATED_PARAMS),
        }
    }
}

thread_local! {
    /// When the current audio callback must be done with plugins, so that
    /// several slow ones can't add up to a glitch. Set by the renderer.
    static BLOCK_DEADLINE: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// Sets (or clears) the plugin deadline for this thread's callback.
pub(crate) fn set_block_deadline(deadline: Option<Instant>) {
    BLOCK_DEADLINE.with(|d| d.set(deadline));
}

/// Runs a block through a plugin by the callback's deadline.
pub(crate) fn process_plugin(
    rt: &RtPlugin,
    left: &mut [f32],
    right: &mut [f32],
    events: &[daw_plugin_ipc::ShmEvent],
    transport: &daw_plugin_ipc::Transport,
) -> RtOutcome {
    let deadline = BLOCK_DEADLINE.with(|d| d.get());
    rt.process_by(left, right, events, transport, deadline)
}

impl Processor for PluginFx {
    fn process(&mut self, block: &mut AudioBlock<'_>) {
        // Late or dead: the buffers are left as they were, so audio passes
        // through untouched for that block.
        let _: RtOutcome = process_plugin(
            &self.rt,
            block.left,
            block.right,
            &self.events,
            block.transport,
        );
        self.events.clear();
    }

    fn automate(&mut self, param: u32, value: f64) {
        // While bypassed nothing is sent, so keep one (the latest) per parameter.
        if let Some(e) = self.events.iter_mut().find(|e| e.param == param) {
            e.value = value;
        } else if self.events.len() < self.events.capacity() {
            self.events
                .push(daw_plugin_ipc::ShmEvent::param(0, param, value));
        }
    }

    fn latency_frames(&self) -> u32 {
        self.rt.latency()
    }
}

struct LoadResult {
    slot: String,
    generation: u64,
    result: Result<(Arc<HostProcess>, LoadedPlugin, Vec<ParamInfo>), String>,
}

struct Instance {
    key: String,
    generation: u64,
    status: SlotStatus,
    host: Option<Arc<HostProcess>>,
    params: Vec<ParamInfo>,
    /// Values last sent to (or reported by) the plugin.
    applied: HashMap<u32, f64>,
    /// When the plugin last changed each parameter itself.
    plugin_touched: HashMap<u32, Instant>,
    gestures: HashSet<u32>,
    /// The state key last loaded into (or saved from) the plugin.
    applied_state: Option<String>,
}

/// One slot's view for the UI.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotInfo {
    pub slot: String,
    pub key: String,
    pub status: SlotStatus,
    pub params: Vec<ParamInfo>,
}

/// Resolves a `state/<sha256>` key to a file on this machine, if it's
/// there yet.
pub type StateResolver = Box<dyn Fn(&str) -> Option<PathBuf> + Send + Sync>;

pub struct PluginManager {
    host: Option<PathBuf>,
    sample_rate: u32,
    offline: bool,
    registry: HashMap<String, PluginInfo>,
    instances: HashMap<String, Instance>,
    next_generation: u64,
    loads_tx: Sender<LoadResult>,
    loads_rx: Receiver<LoadResult>,
    events_tx: Sender<(String, u64, HostEvent)>,
    events_rx: Receiver<(String, u64, HostEvent)>,
    resolve_state: Option<StateResolver>,
    /// Events for the UI, collected by `poll`.
    outbox: Vec<PluginEvent>,
    /// The last project synced, for retries (state that wasn't downloaded
    /// yet, plugins that just loaded).
    last: Option<Project>,
    temp_dir: PathBuf,
}

impl PluginManager {
    pub fn new(sample_rate: u32) -> Self {
        let (loads_tx, loads_rx) = mpsc::channel();
        let (events_tx, events_rx) = mpsc::channel();
        Self {
            host: None,
            sample_rate,
            offline: false,
            registry: HashMap::new(),
            instances: HashMap::new(),
            next_generation: 1,
            loads_tx,
            loads_rx,
            events_tx,
            events_rx,
            resolve_state: None,
            outbox: Vec::new(),
            last: None,
            temp_dir: std::env::temp_dir(),
        }
    }

    /// Where the host binary is. Without one every plugin is missing.
    pub fn set_host(&mut self, host: Option<PathBuf>) {
        self.host = host;
    }

    /// For freezing: plugins render faster than real time and are waited for.
    pub fn set_offline(&mut self, offline: bool) {
        self.offline = offline;
    }

    pub fn set_state_resolver(&mut self, resolve: StateResolver) {
        self.resolve_state = Some(resolve);
    }

    /// Where state files are written on their way to and from plugins.
    pub fn set_temp_dir(&mut self, dir: PathBuf) {
        self.temp_dir = dir;
    }

    /// The plugins this machine has (from a scan), keyed by `format:id`.
    /// Slots whose plugin appeared or went away are restarted.
    pub fn set_registry(&mut self, plugins: impl IntoIterator<Item = PluginInfo>) {
        self.registry = plugins.into_iter().map(|p| (p.key(), p)).collect();
        let stale: Vec<String> = self
            .instances
            .iter()
            .filter(|(_, i)| {
                matches!(i.status, SlotStatus::Missing) && self.registry.contains_key(&i.key)
            })
            .map(|(s, _)| s.clone())
            .collect();
        for slot in stale {
            self.remove(&slot);
        }
        if let Some(p) = self.last.take() {
            self.sync(&p);
        }
    }

    pub fn registry(&self) -> &HashMap<String, PluginInfo> {
        &self.registry
    }

    pub fn host(&self) -> Option<&Path> {
        self.host.as_deref()
    }

    pub fn status(&self, slot: &str) -> Option<&SlotStatus> {
        self.instances.get(slot).map(|i| &i.status)
    }

    pub fn slots(&self) -> Vec<SlotInfo> {
        let mut v: Vec<_> = self
            .instances
            .iter()
            .map(|(slot, i)| SlotInfo {
                slot: slot.clone(),
                key: i.key.clone(),
                status: i.status.clone(),
                params: i.params.clone(),
            })
            .collect();
        v.sort_by(|a, b| a.slot.cmp(&b.slot));
        v
    }

    /// Whether every slot has finished loading (or failed).
    pub fn settled(&self) -> bool {
        self.instances
            .values()
            .all(|i| !matches!(i.status, SlotStatus::Loading))
    }

    fn set_status(&mut self, slot: &str, status: SlotStatus) {
        if let Some(i) = self.instances.get_mut(slot) {
            if i.status != status {
                i.status = status.clone();
                self.outbox.push(PluginEvent::Status {
                    slot: slot.to_string(),
                    status,
                });
            }
        }
    }

    fn remove(&mut self, slot: &str) {
        if let Some(inst) = self.instances.remove(slot) {
            if let Some(host) = inst.host {
                shutdown_in_background(host);
            }
        }
    }

    /// Starts, stops and updates plugins to match `project`.
    pub fn sync(&mut self, project: &Project) {
        let slots = project.plugin_slots();
        let wanted: HashSet<&str> = slots.iter().map(|s| s.slot.as_str()).collect();
        let gone: Vec<String> = self
            .instances
            .keys()
            .filter(|s| !wanted.contains(s.as_str()))
            .cloned()
            .collect();
        for slot in gone {
            self.remove(&slot);
        }
        for s in &slots {
            let key = s.plugin.key();
            if self.instances.get(&s.slot).is_some_and(|i| i.key != key) {
                self.remove(&s.slot);
            }
            if !self.instances.contains_key(&s.slot) {
                self.start(&s.slot, &key);
            }
            self.apply(s);
        }
        self.last = Some(project.clone());
    }

    fn start(&mut self, slot: &str, key: &str) {
        let generation = self.next_generation;
        self.next_generation += 1;
        let info = self.registry.get(key).cloned();
        let status = match (&info, &self.host) {
            (Some(_), Some(_)) => SlotStatus::Loading,
            _ => SlotStatus::Missing,
        };
        self.instances.insert(
            slot.to_string(),
            Instance {
                key: key.to_string(),
                generation,
                status: status.clone(),
                host: None,
                params: Vec::new(),
                applied: HashMap::new(),
                plugin_touched: HashMap::new(),
                gestures: HashSet::new(),
                applied_state: None,
            },
        );
        self.outbox.push(PluginEvent::Status {
            slot: slot.to_string(),
            status,
        });
        let (Some(info), Some(host)) = (info, self.host.clone()) else {
            return;
        };
        let tx = self.loads_tx.clone();
        let events = self.events_tx.clone();
        let slot = slot.to_string();
        let rate = self.sample_rate;
        let offline = self.offline;
        std::thread::Builder::new()
            .name("plugin-load".into())
            .spawn(move || {
                let result = load(
                    &host,
                    &info,
                    rate,
                    offline,
                    slot.clone(),
                    generation,
                    events,
                );
                let _ = tx.send(LoadResult {
                    slot,
                    generation,
                    result,
                });
            })
            .expect("spawn loader");
    }

    /// Sends the document's state and parameters to a ready plugin.
    fn apply(&mut self, s: &PluginSlot<'_>) {
        let Some(inst) = self.instances.get_mut(&s.slot) else {
            return;
        };
        let Some(host) = inst.host.clone().filter(|_| inst.status.is_ready()) else {
            return;
        };
        let wanted_state = s.state_key.map(str::to_string);
        if wanted_state.is_some() && wanted_state != inst.applied_state {
            let key = wanted_state.clone().unwrap();
            let file = self.resolve_state.as_ref().and_then(|r| r(&key));
            if let Some(file) = file {
                match host.call(Request::LoadState { path: file }, CALL_TIMEOUT) {
                    Ok(_) => {
                        inst.applied_state = wanted_state;
                        // The document's parameters apply on top of the state.
                        inst.applied.clear();
                        inst.plugin_touched.clear();
                    }
                    Err(e) => {
                        log::warn!("{}: couldn't load plugin state {key}: {e}", s.slot);
                        // Don't retry a state the plugin rejects.
                        inst.applied_state = wanted_state;
                    }
                }
            }
            // Not downloaded yet: the next sync or poll tries again.
        }
        let now = Instant::now();
        let mut changes = Vec::new();
        for (id, &value) in s.params {
            let Ok(id) = id.parse::<u32>() else { continue };
            if !value.is_finite() || inst.applied.get(&id) == Some(&value) {
                continue;
            }
            let plugin_owns = inst.gestures.contains(&id)
                || inst
                    .plugin_touched
                    .get(&id)
                    .is_some_and(|t| now.duration_since(*t) < PLUGIN_OWNS_PARAM_FOR);
            if plugin_owns {
                continue;
            }
            inst.applied.insert(id, value);
            changes.push((id, value));
        }
        if !changes.is_empty() {
            let _ = host.send(Request::SetParams { values: changes });
        }
    }

    /// Collects finished loads and plugin events. Returns the events for
    /// the UI and whether the engine should recompile (a plugin became
    /// ready, or stopped being).
    pub fn poll(&mut self) -> (Vec<PluginEvent>, bool) {
        let mut recompile = false;
        while let Ok(done) = self.loads_rx.try_recv() {
            let Some(inst) = self.instances.get_mut(&done.slot) else {
                if let Ok((host, ..)) = done.result {
                    shutdown_in_background(host);
                }
                continue;
            };
            if inst.generation != done.generation {
                if let Ok((host, ..)) = done.result {
                    shutdown_in_background(host);
                }
                continue;
            }
            match done.result {
                Ok((host, loaded, params)) => {
                    inst.host = Some(host);
                    inst.params = params;
                    self.set_status(
                        &done.slot,
                        SlotStatus::Ready {
                            has_editor: loaded.has_editor,
                            latency_frames: loaded.latency_frames,
                        },
                    );
                    recompile = true;
                }
                Err(error) => self.set_status(&done.slot, SlotStatus::Failed { error }),
            }
        }

        while let Ok((slot, generation, event)) = self.events_rx.try_recv() {
            let Some(inst) = self.instances.get_mut(&slot) else {
                continue;
            };
            if inst.generation != generation {
                continue;
            }
            match event {
                HostEvent::Exited => {
                    if inst.status.is_ready() || matches!(inst.status, SlotStatus::Loading) {
                        inst.host = None;
                        self.set_status(&slot, SlotStatus::Crashed);
                        recompile = true;
                    }
                }
                HostEvent::Plugin(Event::ParamChanged { id, value }) => {
                    inst.applied.insert(id, value);
                    inst.plugin_touched.insert(id, Instant::now());
                    if let Some(p) = inst.params.iter_mut().find(|p| p.id == id) {
                        p.value = value;
                    }
                    self.outbox.push(PluginEvent::Param { slot, id, value });
                }
                HostEvent::Plugin(Event::ParamGesture { id, begin }) => {
                    if begin {
                        inst.gestures.insert(id);
                    } else {
                        inst.gestures.remove(&id);
                        inst.plugin_touched.insert(id, Instant::now());
                    }
                    self.outbox.push(PluginEvent::Gesture { slot, id, begin });
                }
                HostEvent::Plugin(Event::StateDirty) => {
                    self.outbox.push(PluginEvent::StateDirty { slot })
                }
                HostEvent::Plugin(Event::ParamsChanged) => {
                    if let Some(host) = inst.host.clone() {
                        if let Ok(Reply::Params { params }) =
                            host.call(Request::Params, CALL_TIMEOUT)
                        {
                            inst.params = params;
                        }
                    }
                    self.outbox.push(PluginEvent::ParamsChanged { slot })
                }
                HostEvent::Plugin(Event::EditorClosed) => {
                    self.outbox.push(PluginEvent::EditorClosed { slot })
                }
                HostEvent::Plugin(Event::LatencyChanged { frames }) => {
                    if let SlotStatus::Ready { has_editor, .. } = inst.status {
                        self.set_status(
                            &slot,
                            SlotStatus::Ready {
                                has_editor,
                                latency_frames: frames,
                            },
                        );
                    }
                }
                HostEvent::Plugin(Event::Log { message }) => {
                    log::debug!("plugin {slot}: {message}");
                }
            }
        }

        // Plugins that just loaded need the document's values, and state
        // files may have finished downloading.
        if let Some(p) = self.last.take() {
            for s in p.plugin_slots() {
                self.apply(&s);
            }
            self.last = Some(p);
        }
        (std::mem::take(&mut self.outbox), recompile)
    }

    fn ready_host(&self, slot: &str) -> Result<Arc<HostProcess>, String> {
        let inst = self
            .instances
            .get(slot)
            .ok_or_else(|| format!("no plugin in slot {slot}"))?;
        inst.host
            .clone()
            .filter(|h| inst.status.is_ready() && h.is_alive())
            .ok_or_else(|| "the plugin isn't running".to_string())
    }

    /// Opens the plugin's own editor window.
    pub fn open_editor(&self, slot: &str, title: &str) -> Result<bool, String> {
        let host = self.ready_host(slot)?;
        match host.call(
            Request::OpenEditor {
                title: title.to_string(),
            },
            CALL_TIMEOUT,
        ) {
            Ok(Reply::Editor { opened }) => Ok(opened),
            Ok(other) => Err(format!("unexpected reply {other:?}")),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn close_editor(&self, slot: &str) -> Result<(), String> {
        let host = self.ready_host(slot)?;
        host.call(Request::CloseEditor, CALL_TIMEOUT)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Saves the plugin's full state to a file and returns its path. The
    /// caller stores it (content-addressed) and records the key with
    /// [`PluginManager::state_saved`].
    pub fn save_state(&self, slot: &str) -> Result<PathBuf, String> {
        let host = self.ready_host(slot)?;
        let path = self.temp_dir.join(format!(
            "plugin-state-{}-{}.bin",
            std::process::id(),
            unique()
        ));
        host.call(Request::SaveState { path: path.clone() }, CALL_TIMEOUT)
            .map_err(|e| e.to_string())?;
        Ok(path)
    }

    /// Records that the plugin in `slot` already has the state stored under
    /// `key` (it was just saved from it), so syncing the document doesn't
    /// load it back.
    pub fn state_saved(&mut self, slot: &str, key: &str) {
        if let Some(inst) = self.instances.get_mut(slot) {
            inst.applied_state = Some(key.to_string());
        }
    }

    /// Fresh parameter values straight from the plugin.
    pub fn params(&mut self, slot: &str) -> Result<Vec<ParamInfo>, String> {
        let host = self.ready_host(slot)?;
        match host.call(Request::Params, CALL_TIMEOUT) {
            Ok(Reply::Params { params }) => {
                if let Some(inst) = self.instances.get_mut(slot) {
                    inst.params = params.clone();
                }
                Ok(params)
            }
            Ok(other) => Err(format!("unexpected reply {other:?}")),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Restarts a crashed or failed slot; it reloads the document's state.
    pub fn reload(&mut self, slot: &str) {
        let Some(key) = self.instances.get(slot).map(|i| i.key.clone()) else {
            return;
        };
        self.remove(slot);
        self.start(slot, &key);
        if let Some(p) = self.last.clone() {
            self.sync(&p);
        }
    }

    /// Late blocks per slot since the last call (the plugin couldn't keep
    /// up with real time).
    pub fn take_late_blocks(&self) -> Vec<(String, u32)> {
        self.instances
            .iter()
            .filter_map(|(slot, i)| {
                let n = i.host.as_ref()?.take_late_blocks();
                (n > 0).then(|| (slot.clone(), n))
            })
            .collect()
    }

    /// Stops every plugin.
    pub fn shutdown(&mut self) {
        let slots: Vec<String> = self.instances.keys().cloned().collect();
        for s in slots {
            if let Some(inst) = self.instances.remove(&s) {
                if let Some(h) = inst.host {
                    h.shutdown(Duration::from_secs(2));
                }
            }
        }
    }
}

impl Drop for PluginManager {
    fn drop(&mut self) {
        let slots: Vec<String> = self.instances.keys().cloned().collect();
        for s in slots {
            self.remove(&s);
        }
    }
}

impl PluginLookup for PluginManager {
    fn rt(&self, slot: &str) -> Option<RtPlugin> {
        let inst = self.instances.get(slot)?;
        if !inst.status.is_ready() {
            return None;
        }
        let host = inst.host.as_ref().filter(|h| h.is_alive())?;
        Some(host.rt(self.offline))
    }

    fn plays_live(&self, slot: &str) -> bool {
        self.instances
            .get(slot)
            .is_some_and(|i| i.status.is_ready() && i.host.as_ref().is_some_and(|h| h.is_alive()))
    }
}

fn unique() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    format!("{:x}", N.fetch_add(1, Ordering::Relaxed))
}

fn shutdown_in_background(host: Arc<HostProcess>) {
    let _ = std::thread::Builder::new()
        .name("plugin-shutdown".into())
        .spawn(move || host.shutdown(Duration::from_secs(2)));
}

fn load(
    host: &Path,
    info: &PluginInfo,
    sample_rate: u32,
    offline: bool,
    slot: String,
    generation: u64,
    events: Sender<(String, u64, HostEvent)>,
) -> Result<(Arc<HostProcess>, LoadedPlugin, Vec<ParamInfo>), String> {
    let process = HostProcess::spawn(host, move |e| {
        let _ = events.send((slot.clone(), generation, e));
    })
    .map_err(|e| e.to_string())?;
    let reply = process
        .call(
            Request::Load {
                format: info.format,
                path: info.path.clone(),
                id: info.id.clone(),
                sample_rate: f64::from(sample_rate),
                max_block: crate::renderer::MAX_BLOCK as u32,
                offline,
            },
            LOAD_TIMEOUT,
        )
        .map_err(|e| match e {
            HostError::Exited => "the plugin crashed while loading".to_string(),
            other => other.to_string(),
        })?;
    let Reply::Loaded(loaded) = reply else {
        return Err(format!("unexpected reply {reply:?}"));
    };
    let params = match process.call(Request::Params, CALL_TIMEOUT) {
        Ok(Reply::Params { params }) => params,
        _ => Vec::new(),
    };
    Ok((Arc::new(process), loaded, params))
}

/// Parameter values from a `ParamInfo` list, keyed the way the document
/// stores them.
pub fn params_for_doc(params: &[ParamInfo]) -> BTreeMap<String, f64> {
    params
        .iter()
        .filter(|p| !p.hidden)
        .map(|p| (p.id.to_string(), p.value))
        .collect()
}

/// The format a document's `PluginRef::format` names.
pub fn parse_format(s: &str) -> Option<PluginFormat> {
    match s {
        "clap" => Some(PluginFormat::Clap),
        "vst3" => Some(PluginFormat::Vst3),
        _ => None,
    }
}
