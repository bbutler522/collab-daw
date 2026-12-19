//! The render-ready form of a project.
//!
//! [`Arrangement::compile`] turns the document (ticks, decibels, ids) into
//! what the audio thread needs (sample frames, linear gains, direct pointers
//! to decoded audio). It runs on a control thread and the result is handed to
//! the renderer whole, so the audio thread never sees a half-applied edit.

use crate::dsp::{create_effect, Synth};
use crate::plugins::{PluginFx, PluginLookup};
use crate::processor::Processor;
use crate::renderer::MAX_BLOCK;
use crate::AudioData;
use daw_model::automation::{self, LaneTarget, AUTOMATION_FLOOR_DB};
use daw_model::devices::{devices, ParamValues, MAX_PARAMS};
use daw_model::TempoMap;
use daw_model::{
    db_to_gain, instrument_slot, ordered_inserts, AutomationPoint, ClipSource, Id, Insert, Project,
    Track, TrackKind, PLUGIN_KIND,
};
use daw_plugin_ipc::{RtPlugin, ShmEvent, Transport, MAX_EVENTS};
use daw_stretch::Stretcher;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

#[derive(Debug)]
pub struct RtClip {
    /// The clip's id (a frozen render's is empty), to carry a running
    /// time-stretch over to the next arrangement.
    pub id: Id,
    /// First timeline frame of the clip.
    pub start: u64,
    /// Number of frames the clip plays.
    pub len: u64,
    /// First source frame played.
    pub src_offset: u64,
    pub gain: f32,
    /// Short fade in and out at the clip edges so cuts don't click.
    pub declick_frames: u64,
    pub audio: Arc<AudioData>,
    /// Set when the clip follows the tempo: then `src_offset` is unused.
    pub stretch: Option<RtStretch>,
}

impl RtClip {
    pub fn end(&self) -> u64 {
        self.start + self.len
    }
}

/// A clip that follows the tempo: which source frame each timeline frame
/// plays, and the stretcher that plays it there.
#[derive(Debug)]
pub struct RtStretch {
    /// Piecewise linear, sorted by timeline frame: (timeline frame, source
    /// frame, source frames per timeline frame).
    pub map: Vec<(f64, f64, f64)>,
    pub stretcher: Box<Stretcher>,
}

impl RtStretch {
    /// The source position for timeline frame `frame`.
    pub fn pos(map: &[(f64, f64, f64)], frame: f64) -> f64 {
        let i = map.partition_point(|s| s.0 <= frame);
        let (f0, s0, rate) = map[i.saturating_sub(1)];
        s0 + (frame - f0) * rate
    }

    /// The map for a clip from `start_tick` to `end_tick`, `offset_ticks`
    /// into a source played at `bpm`.
    pub fn map_for(
        tempo: &TempoMap,
        start_tick: i64,
        end_tick: i64,
        offset_ticks: i64,
        bpm: f64,
        sample_rate: f64,
    ) -> Vec<(f64, f64, f64)> {
        let src_secs_per_tick = 60.0 / (bpm * tempo.ticks_per_quarter());
        let src_frame =
            |tick: i64| (tick - start_tick + offset_ticks) as f64 * src_secs_per_tick * sample_rate;
        let mut map = Vec::new();
        for (i, &(seg_tick, _, spt)) in tempo.segments().iter().enumerate() {
            let next = tempo.segments().get(i + 1).map_or(i64::MAX, |s| s.0);
            if next <= start_tick || seg_tick >= end_tick {
                continue;
            }
            let tick = seg_tick.max(start_tick);
            let frame = tempo.tick_to_seconds(tick) * sample_rate;
            map.push((frame, src_frame(tick), src_secs_per_tick / spt));
        }
        map
    }
}

/// A note from a clip, in transport frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtNote {
    pub start: u64,
    pub end: u64,
    pub pitch: u8,
    pub velocity: u8,
}

/// An automation lane in transport frames, sorted by frame.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RtLane {
    pub points: Vec<(u64, f32)>,
}

impl RtLane {
    fn from_ticks(points: &[(i64, f64)], to_frame: impl Fn(i64) -> f64) -> Option<Self> {
        (!points.is_empty()).then(|| Self {
            points: points
                .iter()
                .map(|&(t, v)| (to_frame(t).max(0.0) as u64, v as f32))
                .collect(),
        })
    }

    /// Straight lines between points; holds before the first and after
    /// the last. No allocation, so the audio thread can call it.
    pub fn value_at(&self, frame: u64) -> f32 {
        let p = &self.points;
        let Some(first) = p.first() else {
            return 0.0;
        };
        if frame <= first.0 {
            return first.1;
        }
        let i = p.partition_point(|q| q.0 <= frame);
        let (f0, v0) = p[i - 1];
        match p.get(i) {
            None => v0,
            Some(&(f1, v1)) if f1 > f0 => v0 + (v1 - v0) * ((frame - f0) as f32 / (f1 - f0) as f32),
            Some(&(_, v1)) => v1,
        }
    }
}

/// Which parameter an automation lane drives.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ParamRef {
    /// A built-in device's parameter, by its index in the spec.
    Builtin(usize),
    /// A hosted plugin's parameter id.
    Plugin(u32),
}

#[derive(Debug, Clone, PartialEq)]
pub struct RtParamAuto {
    pub param: ParamRef,
    pub lane: RtLane,
}

/// Volume in dB as a gain, where the bottom of an automation lane is silence.
pub fn automated_gain(db: f32) -> f32 {
    if db <= AUTOMATION_FLOOR_DB {
        0.0
    } else {
        db_to_gain(db)
    }
}

/// An insert effect slot. `fx` is `None` for kinds this version can't run,
/// which pass audio through.
pub struct RtInsert {
    pub id: String,
    pub kind: String,
    pub bypass: bool,
    pub params: ParamValues,
    pub fx: Option<Box<dyn Processor>>,
    /// Parameters following automation lanes.
    pub autos: Vec<RtParamAuto>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RtSend {
    /// Bus slot it feeds.
    pub bus: usize,
    pub gain: f32,
    pub pre_fader: bool,
    /// Level automation, in dB.
    pub level: Option<RtLane>,
}

impl RtSend {
    pub fn gain_at(&self, frame: u64) -> f32 {
        match &self.level {
            Some(l) => automated_gain(l.value_at(frame)),
            None => self.gain,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtKind {
    Audio,
    Instrument,
    /// A bus reading its input from this bus slot.
    Bus(usize),
}

pub struct RtTrack {
    pub id: String,
    pub kind: RtKind,
    /// Audio clips, sorted by start frame.
    pub clips: Vec<RtClip>,
    /// MIDI notes, sorted by start frame.
    pub notes: Vec<RtNote>,
    pub synth: Option<Box<Synth>>,
    pub synth_params: ParamValues,
    pub inserts: Vec<RtInsert>,
    pub gain_l: f32,
    pub gain_r: f32,
    /// The fader and pan, for when only one of them is automated.
    pub volume_db: f32,
    pub pan: f32,
    pub volume_auto: Option<RtLane>,
    pub pan_auto: Option<RtLane>,
    /// The synth's or instrument plugin's automated parameters.
    pub instrument_autos: Vec<RtParamAuto>,
    /// Bus slot this track feeds; `None` is the master.
    pub output: Option<usize>,
    pub sends: Vec<RtSend>,
    /// Index into [`Arrangement::meters`].
    pub meter: usize,
    /// Receives notes played live on a MIDI keyboard.
    pub live: bool,
    /// A hosted instrument plugin, instead of `synth`.
    pub plugin: Option<RtPlugin>,
    /// `notes` again, sorted by end frame, for the plugin's note-offs.
    pub note_offs: Vec<RtNote>,
    /// Scratch list of the block's events for the plugin (never grows on
    /// the audio thread).
    pub events: Vec<ShmEvent>,
    /// Live notes and releases waiting for the next block.
    pub pending: Vec<ShmEvent>,
    /// Sequenced notes the plugin is holding, per key.
    pub sounding: [u8; 128],
    /// Playing its frozen render because a plugin is missing here.
    pub frozen: bool,
}

/// Room for live events between blocks.
pub const PENDING_EVENTS: usize = 256;

impl RtTrack {
    /// Whether the fader or pan follows automation.
    pub fn gain_automated(&self) -> bool {
        self.volume_auto.is_some() || self.pan_auto.is_some()
    }

    /// Left and right gain (fader and pan) at a frame.
    pub fn gains_at(&self, frame: u64) -> (f32, f32) {
        let volume = match &self.volume_auto {
            Some(l) => automated_gain(l.value_at(frame)),
            None => db_to_gain(self.volume_db),
        };
        let pan = match &self.pan_auto {
            Some(l) => l.value_at(frame),
            None => self.pan,
        };
        let (pl, pr) = pan_gains(pan);
        (volume * pl, volume * pr)
    }

    /// Queues a note for the instrument plugin at the next block. If the
    /// queue is full, the oldest notes are replaced by "all notes off".
    pub fn queue_event(&mut self, e: ShmEvent) {
        if self.pending.len() < PENDING_EVENTS {
            self.pending.push(e);
        } else {
            self.pending.clear();
            self.pending.push(ShmEvent::all_notes_off(0));
        }
    }

    /// Releases the sequenced notes a plugin instrument is holding.
    pub fn release_plugin_notes(&mut self) {
        for key in 0..128u8 {
            if self.sounding[key as usize] > 0 {
                self.sounding[key as usize] = 0;
                self.queue_event(ShmEvent::note_off(0, key));
            }
        }
    }
}

/// Peak levels the audio thread publishes per track (and the master, last),
/// as f32 bits. Read-and-reset by the UI side.
#[derive(Debug, Default)]
pub struct Meters {
    pub ids: Vec<String>,
    pub peaks: Vec<AtomicU32>,
}

impl Meters {
    fn new(ids: Vec<String>) -> Self {
        let peaks = ids.iter().map(|_| AtomicU32::new(0)).collect();
        Self { ids, peaks }
    }

    #[inline]
    pub fn report(&self, index: usize, peak: f32) {
        if let Some(m) = self.peaks.get(index) {
            m.fetch_max(peak.to_bits(), Ordering::Relaxed);
        }
    }

    /// Loudest peak per id since the last call.
    pub fn take(&self) -> Vec<(String, f32)> {
        self.ids
            .iter()
            .zip(&self.peaks)
            .map(|(id, p)| (id.clone(), f32::from_bits(p.swap(0, Ordering::Relaxed))))
            .collect()
    }
}

/// The id the master's meter is published under.
pub const MASTER_METER: &str = "master";

/// A stretch of constant tempo and meter, for the metronome. Beat 0 of a
/// segment is a downbeat.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClickSegment {
    pub start_frame: f64,
    pub frames_per_beat: f64,
    pub beats_per_bar: u32,
}

/// Calls `f(frame, is_downbeat)` for every beat in `[from, to)` of `segments`
/// (sorted by start). Beats land on the nearest whole frame.
#[inline]
pub fn for_each_beat(segments: &[ClickSegment], from: u64, to: u64, mut f: impl FnMut(u64, bool)) {
    for (i, seg) in segments.iter().enumerate() {
        let seg_end = segments
            .get(i + 1)
            .map_or(f64::INFINITY, |next| next.start_frame);
        if seg_end <= from as f64 - 0.5
            || seg.start_frame >= to as f64
            || seg.frames_per_beat <= 0.0
        {
            continue;
        }
        let rel = (from as f64 - 0.5 - seg.start_frame).max(0.0);
        let mut k = (rel / seg.frames_per_beat).floor() as u64;
        loop {
            let exact = seg.start_frame + k as f64 * seg.frames_per_beat;
            if exact >= seg_end - 0.5 {
                break;
            }
            let frame = exact.round() as u64;
            if frame >= to {
                break;
            }
            if frame >= from {
                f(frame, k.is_multiple_of(u64::from(seg.beats_per_bar.max(1))));
            }
            k += 1;
        }
    }
}

/// The render graph. Tracks are in processing order: every source track
/// first, then buses ordered so each bus runs after everything feeding it.
pub struct Arrangement {
    pub sample_rate: u32,
    pub tracks: Vec<RtTrack>,
    /// Input buffers of the buses, [left, right], `MAX_BLOCK` long.
    pub buses: Vec<[Vec<f32>; 2]>,
    pub master_inserts: Vec<RtInsert>,
    pub master_gain: f32,
    /// Master volume automation, in dB.
    pub master_auto: Option<RtLane>,
    pub meters: Arc<Meters>,
    pub end_frame: u64,
    /// Beat grid for the metronome.
    pub clicks: Vec<ClickSegment>,
    /// Tempo and meter, for the transport plugins see.
    pub tempo: Vec<TempoSegment>,
}

/// A stretch of constant tempo, for working out the musical position.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TempoSegment {
    pub start_frame: f64,
    /// Quarter notes from the song start to this segment.
    pub start_beats: f64,
    pub bpm: f64,
    pub time_sig: [u16; 2],
    /// Bars before this segment.
    pub first_bar: i32,
}

/// Tempo segments of a project (each tempo point starts a bar).
pub fn tempo_segments(project: &Project, sample_rate: u32) -> Vec<TempoSegment> {
    let tempo = project.tempo();
    let tpq = f64::from(project.meta.ticks_per_quarter.max(1));
    let mut points: Vec<_> = project
        .tempo_map
        .iter()
        .filter(|p| p.bpm.is_finite() && p.bpm > 0.0)
        .copied()
        .collect();
    points.sort_by_key(|p| p.tick);
    points.dedup_by_key(|p| p.tick);
    if points.first().is_none_or(|p| p.tick > 0) {
        let bpm = points.first().map_or(120.0, |p| p.bpm);
        points.insert(
            0,
            daw_model::TempoPoint {
                tick: 0,
                bpm,
                time_sig: [4, 4],
            },
        );
    }
    let mut out: Vec<TempoSegment> = Vec::new();
    for p in points {
        let start_beats = p.tick as f64 / tpq;
        let first_bar = match out.last() {
            Some(prev) => {
                let bar = bar_quarters(prev.time_sig);
                prev.first_bar + ((start_beats - prev.start_beats) / bar).round() as i32
            }
            None => 0,
        };
        let den = if p.time_sig[1] == 0 { 4 } else { p.time_sig[1] };
        out.push(TempoSegment {
            start_frame: tempo.tick_to_seconds(p.tick) * f64::from(sample_rate),
            start_beats,
            bpm: p.bpm,
            time_sig: [p.time_sig[0].max(1) as u16, den as u16],
            first_bar,
        });
    }
    out
}

fn bar_quarters(sig: [u16; 2]) -> f64 {
    f64::from(sig[0].max(1)) * 4.0 / f64::from(sig[1].max(1))
}

/// The transport at `frame`.
pub fn transport_at(
    segments: &[TempoSegment],
    sample_rate: u32,
    frame: u64,
    playing: bool,
) -> Transport {
    let f = frame as f64;
    let Some(seg) = segments
        .iter()
        .rev()
        .find(|s| s.start_frame <= f)
        .or(segments.first())
    else {
        return Transport {
            playing,
            frame,
            tempo: 120.0,
            time_sig: [4, 4],
            ..Default::default()
        };
    };
    let beats = seg.start_beats
        + (f - seg.start_frame).max(0.0) / f64::from(sample_rate.max(1)) * seg.bpm / 60.0;
    let bar = bar_quarters(seg.time_sig);
    let bars = ((beats - seg.start_beats) / bar).floor();
    Transport {
        playing,
        frame,
        tempo: seg.bpm,
        beats,
        bar_start_beats: seg.start_beats + bars * bar,
        bar_number: seg.first_bar + bars as i32,
        time_sig: seg.time_sig,
    }
}

impl Default for Arrangement {
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
            tracks: Vec::new(),
            buses: Vec::new(),
            master_inserts: Vec::new(),
            master_gain: 1.0,
            master_auto: None,
            meters: Arc::new(Meters::new(vec![MASTER_METER.into()])),
            end_frame: 0,
            clicks: Vec::new(),
            tempo: Vec::new(),
        }
    }
}

/// The metronome grid of a tempo map: one segment per tempo point, with
/// beats in the time signature's unit (eighths in 6/8).
pub fn click_segments(project: &Project, sample_rate: u32) -> Vec<ClickSegment> {
    let tempo = project.tempo();
    let sr = f64::from(sample_rate);
    let mut points: Vec<_> = project
        .tempo_map
        .iter()
        .filter(|p| p.bpm.is_finite() && p.bpm > 0.0)
        .copied()
        .collect();
    points.sort_by_key(|p| p.tick);
    points.dedup_by_key(|p| p.tick);
    if points.first().is_none_or(|p| p.tick > 0) {
        let mut first = points.first().copied().unwrap_or(daw_model::TempoPoint {
            tick: 0,
            bpm: 120.0,
            time_sig: [4, 4],
        });
        first.tick = 0;
        first.time_sig = [4, 4];
        points.insert(0, first);
    }
    points
        .iter()
        .map(|p| {
            let [num, den] = p.time_sig;
            let den = if den == 0 { 4 } else { den };
            ClickSegment {
                start_frame: tempo.tick_to_seconds(p.tick) * sr,
                frames_per_beat: 60.0 / p.bpm * 4.0 / f64::from(den) * sr,
                beats_per_bar: num.max(1),
            }
        })
        .collect()
}

/// Balance-style pan: centre is unity on both sides, so a stereo file is not
/// quieter at centre than when panned.
pub fn pan_gains(pan: f32) -> (f32, f32) {
    let pan = pan.clamp(-1.0, 1.0);
    ((1.0 - pan).min(1.0), (1.0 + pan).min(1.0))
}

/// Automation of one device's parameters, from its lanes (`param id -> points`).
fn param_autos(
    kind: &str,
    instrument: bool,
    lanes: &[(&str, &[(i64, f64)])],
    to_frame: &dyn Fn(i64) -> f64,
) -> Vec<RtParamAuto> {
    let spec = if instrument {
        devices().instruments.get(kind)
    } else {
        devices().effects.get(kind)
    };
    lanes
        .iter()
        .filter_map(|&(param, points)| {
            let (param, clamp) = if kind == PLUGIN_KIND {
                (ParamRef::Plugin(param.parse().ok()?), None)
            } else {
                let spec = spec?;
                let i = spec.params.iter().position(|p| p.id == param)?;
                let p = &spec.params[i];
                (ParamRef::Builtin(i), Some((p.min, p.max)))
            };
            let points: Vec<(i64, f64)> = points
                .iter()
                .map(|&(t, v)| (t, clamp.map_or(v, |(lo, hi)| v.clamp(lo, hi))))
                .collect();
            Some(RtParamAuto {
                param,
                lane: RtLane::from_ticks(&points, to_frame)?,
            })
        })
        .collect()
}

/// A track's or the master's automation, grouped by lane.
struct Lanes<'a> {
    by_key: BTreeMap<&'a str, Vec<(i64, f64)>>,
}

impl<'a> Lanes<'a> {
    fn new(points: &'a BTreeMap<Id, AutomationPoint>) -> Self {
        Self {
            by_key: automation::lanes(points),
        }
    }

    fn get(&self, target: &LaneTarget<'_>) -> Option<&[(i64, f64)]> {
        self.by_key
            .iter()
            .find(|(k, _)| LaneTarget::parse(k).as_ref() == Some(target))
            .map(|(_, v)| v.as_slice())
    }

    fn insert_params(&self, insert: &str) -> Vec<(&str, &[(i64, f64)])> {
        self.by_key
            .iter()
            .filter_map(|(k, v)| match LaneTarget::parse(k)? {
                LaneTarget::Insert { insert: i, param } if i == insert => {
                    Some((param, v.as_slice()))
                }
                _ => None,
            })
            .collect()
    }

    fn instrument_params(&self) -> Vec<(&str, &[(i64, f64)])> {
        self.by_key
            .iter()
            .filter_map(|(k, v)| match LaneTarget::parse(k)? {
                LaneTarget::Instrument(param) => Some((param, v.as_slice())),
                _ => None,
            })
            .collect()
    }
}

fn compile_inserts(
    inserts: &std::collections::BTreeMap<String, Insert>,
    sample_rate: u32,
    plugins: &dyn PluginLookup,
    skip_through: Option<&str>,
    lanes: &Lanes<'_>,
    to_frame: &dyn Fn(i64) -> f64,
) -> Vec<RtInsert> {
    let specs = &devices().effects;
    let mut list = ordered_inserts(inserts);
    if let Some(through) = skip_through {
        // A frozen render already includes these.
        if let Some(i) = list.iter().position(|(id, _)| id.as_str() == through) {
            list.drain(..=i);
        }
    }
    list.into_iter()
        .map(|(id, ins)| {
            if ins.kind == PLUGIN_KIND {
                return RtInsert {
                    id: id.clone(),
                    kind: ins.kind.clone(),
                    bypass: ins.bypass,
                    params: [0.0; MAX_PARAMS],
                    fx: plugins
                        .rt(id)
                        .map(|rt| Box::new(PluginFx::new(rt)) as Box<dyn Processor>),
                    autos: param_autos(&ins.kind, false, &lanes.insert_params(id), to_frame),
                };
            }
            let params = specs
                .get(&ins.kind)
                .map(|spec| spec.resolve(&ins.params))
                .unwrap_or([0.0; MAX_PARAMS]);
            RtInsert {
                id: id.clone(),
                kind: ins.kind.clone(),
                bypass: ins.bypass,
                params,
                fx: create_effect(&ins.kind, sample_rate, &params),
                autos: param_autos(&ins.kind, false, &lanes.insert_params(id), to_frame),
            }
        })
        .collect()
}

/// The plugin slots a track's frozen render covers: its instrument (if a
/// plugin) and its inserts up to `through_insert`.
pub fn frozen_slots(track_id: &str, track: &Track) -> Vec<String> {
    let Some(freeze) = &track.freeze else {
        return Vec::new();
    };
    let mut slots = Vec::new();
    if let Some(instr) = &track.instrument {
        if instr.kind == PLUGIN_KIND && track.kind == TrackKind::Instrument {
            slots.push(instrument_slot(track_id));
        }
    }
    if let Some(through) = &freeze.through_insert {
        for (id, ins) in track.ordered_inserts() {
            if ins.kind == PLUGIN_KIND {
                slots.push(id.clone());
            }
            if id == through {
                break;
            }
        }
    }
    slots
}

/// Orders bus ids so that a bus comes after every bus feeding it. Buses
/// caught in a cycle (which the UI prevents, but two people can create
/// concurrently) keep display order, and the edges that would loop are
/// dropped by the caller.
fn order_buses(project: &Project, buses: &[&Id]) -> Vec<Id> {
    let feeds = |id: &Id| -> Vec<&Id> {
        let t = &project.tracks[id];
        t.output
            .iter()
            .chain(t.sends.values().map(|s| &s.target))
            .filter(|target| *target != id && buses.contains(target))
            .collect()
    };
    let mut indegree: HashMap<&Id, usize> = buses.iter().map(|b| (*b, 0)).collect();
    for b in buses {
        for t in feeds(b) {
            *indegree.get_mut(t).unwrap() += 1;
        }
    }
    let mut order: Vec<Id> = Vec::with_capacity(buses.len());
    let mut done: Vec<bool> = vec![false; buses.len()];
    while let Some(i) = (0..buses.len()).find(|&i| !done[i] && indegree[buses[i]] == 0) {
        done[i] = true;
        order.push(buses[i].clone());
        for t in feeds(buses[i]) {
            *indegree.get_mut(t).unwrap() -= 1;
        }
    }
    for (i, b) in buses.iter().enumerate() {
        if !done[i] {
            order.push((*b).clone());
        }
    }
    order
}

impl Arrangement {
    /// Compiles `project` against decoded assets.
    ///
    /// `assets` must already be resampled to `sample_rate`. Clips whose asset
    /// isn't loaded yet are skipped rather than failing the whole compile: in
    /// a shared project that is normal while a file downloads.
    /// `live_target` is the instrument track that plays MIDI input.
    /// `plugins` supplies hosted plugins; where one won't play here, a
    /// track's frozen render (if any) stands in for it.
    pub fn compile(
        project: &Project,
        assets: &HashMap<String, Arc<AudioData>>,
        sample_rate: u32,
        live_target: Option<&str>,
        plugins: &dyn PluginLookup,
    ) -> Self {
        let sr = f64::from(sample_rate);
        let tempo = project.tempo();
        let any_solo = project
            .tracks
            .values()
            .any(|t| t.solo && t.kind != TrackKind::Bus);
        let declick = u64::from(sample_rate / 500); // 2 ms
        let to_frame = |tick: i64| (tempo.tick_to_seconds(tick) * sr).round();

        let ordered = project.ordered_tracks();
        let bus_ids: Vec<&Id> = ordered
            .iter()
            .filter(|(_, t)| t.kind == TrackKind::Bus)
            .map(|(id, _)| *id)
            .collect();
        let bus_order = order_buses(project, &bus_ids);
        let slot_of = |id: &Id| bus_order.iter().position(|b| b == id);

        let mut tracks = Vec::new();
        let mut end_frame = 0;
        let sources = ordered.iter().filter(|(_, t)| t.kind != TrackKind::Bus);
        let buses = bus_order.iter().map(|id| (id, &project.tracks[id]));
        for (id, track) in sources.map(|(id, t)| (*id, *t)).chain(buses) {
            let my_slot = slot_of(id);
            // Play the frozen render if a plugin it covers won't play here.
            let frozen_audio = track
                .freeze
                .as_ref()
                .filter(|_| track.kind != TrackKind::Bus)
                .filter(|_| {
                    frozen_slots(id, track)
                        .iter()
                        .any(|slot| !plugins.plays_live(slot))
                })
                .and_then(|f| assets.get(&f.asset_id).map(|a| (f, a)));
            let silenced = match track.kind {
                TrackKind::Bus => false,
                _ => track.mute || (any_solo && !track.solo),
            };
            if silenced {
                continue;
            }
            let lanes = Lanes::new(&track.automation);
            let volume = if track.mute {
                0.0
            } else {
                db_to_gain(track.volume_db)
            };
            let (pl, pr) = pan_gains(track.pan);
            // A bus may only feed buses after it, or audio would loop.
            let reachable = |target: &Id| -> Option<usize> {
                let slot = slot_of(target)?;
                match my_slot {
                    Some(me) if slot <= me => None,
                    _ => Some(slot),
                }
            };
            let output = track.output.as_ref().and_then(reachable);
            let sends = if track.mute {
                Vec::new()
            } else {
                track
                    .sends
                    .iter()
                    .filter_map(|(send_id, s)| {
                        let gain = db_to_gain(s.level_db);
                        let level = lanes
                            .get(&LaneTarget::Send(send_id))
                            .and_then(|p| RtLane::from_ticks(p, to_frame));
                        (gain > 0.0 || level.is_some()).then_some(RtSend {
                            bus: reachable(&s.target)?,
                            gain,
                            pre_fader: s.pre_fader,
                            level,
                        })
                    })
                    .collect()
            };

            let mut clips = Vec::new();
            let mut notes = Vec::new();
            if let Some((_, audio)) = frozen_audio {
                let len = audio.frames() as u64;
                if len > 0 {
                    clips.push(RtClip {
                        id: Id::new(),
                        start: 0,
                        len,
                        src_offset: 0,
                        gain: 1.0,
                        declick_frames: 0,
                        audio: Arc::clone(audio),
                        stretch: None,
                    });
                }
            }
            for (clip_id, clip) in &track.clips {
                if clip.length_ticks <= 0 || track.kind == TrackKind::Bus || frozen_audio.is_some()
                {
                    continue;
                }
                match &clip.source {
                    ClipSource::Audio { asset_id } if track.kind == TrackKind::Audio => {
                        let Some(audio) = assets.get(asset_id) else {
                            continue;
                        };
                        if let Some(bpm) = clip.stretch.map(|s| s.bpm).filter(|b| *b > 0.0) {
                            let map = RtStretch::map_for(
                                &tempo,
                                clip.start_tick,
                                clip.end_tick(),
                                clip.offset_ticks.max(0),
                                bpm,
                                sr,
                            );
                            let start = to_frame(clip.start_tick).max(0.0).round();
                            let end = to_frame(clip.end_tick()).round();
                            if map.is_empty() || end <= start {
                                continue;
                            }
                            let len = (end - start) as u64;
                            clips.push(RtClip {
                                id: clip_id.clone(),
                                start: start as u64,
                                len,
                                src_offset: 0,
                                gain: db_to_gain(clip.gain_db),
                                declick_frames: declick.min(len / 2),
                                audio: Arc::clone(audio),
                                stretch: Some(RtStretch {
                                    map,
                                    stretcher: Box::new(Stretcher::new(
                                        audio.channels.len().min(2),
                                        sample_rate,
                                        MAX_BLOCK,
                                    )),
                                }),
                            });
                            continue;
                        }
                        let start_secs = tempo.tick_to_seconds(clip.start_tick);
                        let end_secs = tempo.tick_to_seconds(clip.end_tick());
                        let offset_secs = clip.offset_ticks.max(0) as f64
                            * tempo.seconds_per_tick_at(clip.start_tick);

                        let mut start = (start_secs * sr).round();
                        let mut src_offset = (offset_secs * sr).round();
                        let mut len = ((end_secs - start_secs) * sr).round();
                        // A clip dragged before zero plays from where it crosses zero.
                        if start < 0.0 {
                            src_offset -= start;
                            len += start;
                            start = 0.0;
                        }
                        let available = audio.frames() as f64 - src_offset;
                        let len = len.min(available);
                        if len <= 0.0 {
                            continue;
                        }
                        let len = len as u64;
                        clips.push(RtClip {
                            id: clip_id.clone(),
                            start: start as u64,
                            len,
                            src_offset: src_offset as u64,
                            gain: db_to_gain(clip.gain_db),
                            declick_frames: declick.min(len / 2),
                            audio: Arc::clone(audio),
                            stretch: None,
                        });
                    }
                    ClipSource::Midi { notes: clip_notes }
                        if track.kind == TrackKind::Instrument =>
                    {
                        let source_start = clip.start_tick - clip.offset_ticks;
                        let gain = db_to_gain(clip.gain_db);
                        for n in clip_notes.values() {
                            let start_tick = source_start + n.start_tick;
                            let end_tick = (start_tick + n.length_ticks).min(clip.end_tick());
                            if start_tick < clip.start_tick || start_tick >= end_tick {
                                continue;
                            }
                            let (start, end) = (to_frame(start_tick), to_frame(end_tick));
                            if start < 0.0 || end <= start {
                                continue;
                            }
                            let velocity = (n.velocity * gain).round().clamp(1.0, 127.0) as u8;
                            notes.push(RtNote {
                                start: start as u64,
                                end: end as u64,
                                pitch: n.pitch.round().clamp(0.0, 127.0) as u8,
                                velocity,
                            });
                        }
                    }
                    _ => {}
                }
            }
            clips.sort_by_key(|c| c.start);
            notes.sort_by_key(|n| (n.start, n.pitch));
            let last = clips
                .iter()
                .map(RtClip::end)
                .chain(notes.iter().map(|n| n.end))
                .max();
            if let Some(end) = last {
                end_frame = end_frame.max(end);
            }

            let mut plugin = None;
            let (synth, synth_params) = match track.kind {
                _ if frozen_audio.is_some() => (None, [0.0; MAX_PARAMS]),
                TrackKind::Instrument
                    if track
                        .instrument
                        .as_ref()
                        .is_some_and(|i| i.kind == PLUGIN_KIND) =>
                {
                    plugin = plugins.rt(&instrument_slot(id));
                    (None, [0.0; MAX_PARAMS])
                }
                TrackKind::Instrument => {
                    let kind = track
                        .instrument
                        .as_ref()
                        .map_or("synth", |i| i.kind.as_str());
                    match devices().instruments.get(kind) {
                        Some(spec) if kind == "synth" => {
                            let params = spec.resolve(
                                &track
                                    .instrument
                                    .as_ref()
                                    .map(|i| i.params.clone())
                                    .unwrap_or_default(),
                            );
                            let mut synth = Box::new(Synth::new(sample_rate));
                            synth.set_params(&params);
                            (Some(synth), params)
                        }
                        _ => (None, [0.0; MAX_PARAMS]),
                    }
                }
                _ => (None, [0.0; MAX_PARAMS]),
            };

            let mut note_offs = if plugin.is_some() {
                notes.clone()
            } else {
                Vec::new()
            };
            note_offs.sort_by_key(|n| (n.end, n.pitch));
            let skip_through = frozen_audio.and_then(|(f, _)| f.through_insert.as_deref());
            let instrument_autos = match (&track.instrument, track.kind) {
                (Some(instr), TrackKind::Instrument) if frozen_audio.is_none() => {
                    param_autos(&instr.kind, true, &lanes.instrument_params(), &to_frame)
                }
                _ => Vec::new(),
            };
            tracks.push(RtTrack {
                id: id.clone(),
                kind: match (track.kind, my_slot) {
                    (TrackKind::Bus, Some(slot)) => RtKind::Bus(slot),
                    (TrackKind::Instrument, _) if frozen_audio.is_none() => RtKind::Instrument,
                    _ => RtKind::Audio,
                },
                clips,
                notes,
                synth,
                synth_params,
                inserts: compile_inserts(
                    &track.inserts,
                    sample_rate,
                    plugins,
                    skip_through,
                    &lanes,
                    &to_frame,
                ),
                gain_l: volume * pl,
                gain_r: volume * pr,
                volume_db: track.volume_db,
                pan: track.pan,
                volume_auto: lanes
                    .get(&LaneTarget::Volume)
                    .and_then(|p| RtLane::from_ticks(p, to_frame)),
                pan_auto: lanes
                    .get(&LaneTarget::Pan)
                    .and_then(|p| RtLane::from_ticks(p, to_frame))
                    .map(|mut l| {
                        for p in &mut l.points {
                            p.1 = p.1.clamp(-1.0, 1.0);
                        }
                        l
                    }),
                instrument_autos,
                output,
                sends,
                meter: tracks.len(),
                live: track.kind == TrackKind::Instrument && live_target == Some(id.as_str()),
                events: if plugin.is_some() {
                    Vec::with_capacity(MAX_EVENTS)
                } else {
                    Vec::new()
                },
                pending: if plugin.is_some() {
                    Vec::with_capacity(PENDING_EVENTS)
                } else {
                    Vec::new()
                },
                plugin,
                note_offs,
                sounding: [0; 128],
                frozen: frozen_audio.is_some(),
            });
        }

        let master_lanes = Lanes::new(&project.master.automation);
        let mut meter_ids: Vec<String> = tracks.iter().map(|t| t.id.clone()).collect();
        meter_ids.push(MASTER_METER.into());
        Self {
            sample_rate,
            buses: bus_order
                .iter()
                .map(|_| [vec![0.0; MAX_BLOCK], vec![0.0; MAX_BLOCK]])
                .collect(),
            tracks,
            master_inserts: compile_inserts(
                &project.master.inserts,
                sample_rate,
                plugins,
                None,
                &master_lanes,
                &to_frame,
            ),
            master_gain: db_to_gain(project.master.volume_db),
            master_auto: master_lanes
                .get(&LaneTarget::Volume)
                .and_then(|p| RtLane::from_ticks(p, to_frame)),
            meters: Arc::new(Meters::new(meter_ids)),
            end_frame,
            clicks: click_segments(project, sample_rate),
            tempo: tempo_segments(project, sample_rate),
        }
    }

    /// Track ids playing their frozen render instead of live plugins.
    pub fn frozen_tracks(&self) -> Vec<&str> {
        self.tracks
            .iter()
            .filter(|t| t.frozen)
            .map(|t| t.id.as_str())
            .collect()
    }

    /// Takes over the running effect and synth instances (and so their
    /// tails and held notes) from `old` wherever the same insert or track
    /// is still there, then applies this arrangement's parameters to them.
    /// Runs on the audio thread: only pointer swaps and coefficient math.
    /// `position` is the transport frame, to tell which held plugin notes
    /// are still in the song.
    pub fn adopt_state(&mut self, old: &mut Arrangement, position: u64) {
        for track in &mut self.tracks {
            let Some(prev) = old.tracks.iter_mut().find(|t| t.id == track.id) else {
                continue;
            };
            if track.plugin.is_some() && prev.plugin.is_some() {
                // Same instrument process: carry its held notes across and
                // release any whose note is gone from the new arrangement.
                std::mem::swap(&mut track.pending, &mut prev.pending);
                for key in 0..128usize {
                    let held = prev.sounding[key];
                    if held == 0 {
                        continue;
                    }
                    let still_there = track.notes.iter().any(|n| {
                        n.pitch as usize == key && n.start < position && n.end >= position
                    });
                    if still_there {
                        track.sounding[key] = held;
                    } else {
                        track.queue_event(ShmEvent::note_off(0, key as u8));
                    }
                }
                if prev.live && !track.live {
                    track.queue_event(ShmEvent::all_notes_off(0));
                }
            }
            if let (Some(new), Some(running)) = (track.synth.as_mut(), prev.synth.as_mut()) {
                std::mem::swap(new, running);
                new.set_params(&track.synth_params);
            }
            if let Some(synth) = track.synth.as_mut() {
                if !track.live {
                    synth.release_live();
                }
            }
            adopt_inserts(&mut track.inserts, &mut prev.inserts);
            // A time-stretch keeps streaming; it re-positions itself if the
            // clip now maps differently.
            for clip in &mut track.clips {
                let Some(new) = clip.stretch.as_mut() else {
                    continue;
                };
                let running = prev
                    .clips
                    .iter_mut()
                    .find(|c| c.id == clip.id)
                    .and_then(|c| c.stretch.as_mut());
                if let Some(running) = running {
                    if running.stretcher.channels() == new.stretcher.channels() {
                        std::mem::swap(&mut new.stretcher, &mut running.stretcher);
                        if running.map != new.map {
                            new.stretcher.invalidate();
                        }
                    }
                }
            }
        }
        adopt_inserts(&mut self.master_inserts, &mut old.master_inserts);
    }
}

fn adopt_inserts(new: &mut [RtInsert], old: &mut [RtInsert]) {
    for ins in new {
        let Some(prev) = old
            .iter_mut()
            .find(|o| o.id == ins.id && o.kind == ins.kind)
        else {
            continue;
        };
        if prev.fx.is_some() && ins.fx.is_some() {
            std::mem::swap(&mut ins.fx, &mut prev.fx);
            if let Some(fx) = ins.fx.as_mut() {
                fx.set_params(&ins.params);
                // Re-enabled after a bypass: don't replay a stale tail.
                if prev.bypass && !ins.bypass {
                    fx.reset();
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use daw_model::{Asset, Clip, Track, TrackKind};

    pub fn project_with_clip(start_tick: i64, length_ticks: i64, offset_ticks: i64) -> Project {
        let mut p = Project::new("test");
        p.assets.insert(
            "a".into(),
            Asset {
                name: "a.wav".into(),
                sha256: "a".into(),
                duration_samples: 1000,
                sample_rate: 1000,
                channels: 1,
                storage_key: String::new(),
                peaks_key: None,
            },
        );
        let mut track = Track {
            name: "T".into(),
            kind: TrackKind::Audio,
            color: "#fff".into(),
            order: 0.0,
            volume_db: 0.0,
            pan: 0.0,
            mute: false,
            solo: false,
            clips: Default::default(),
            output: None,
            sends: Default::default(),
            inserts: Default::default(),
            instrument: None,
            freeze: None,
            automation: Default::default(),
        };
        track.clips.insert(
            "c".into(),
            Clip {
                start_tick,
                length_ticks,
                offset_ticks,
                gain_db: 0.0,
                source: ClipSource::Audio {
                    asset_id: "a".into(),
                },
                stretch: None,
            },
        );
        p.tracks.insert("t".into(), track);
        p
    }

    pub fn ramp_assets(frames: usize, rate: u32) -> HashMap<String, Arc<AudioData>> {
        let ramp = (0..frames).map(|i| i as f32).collect();
        HashMap::from([("a".to_string(), Arc::new(AudioData::new(rate, vec![ramp])))])
    }

    #[test]
    fn converts_ticks_to_frames() {
        // 120 BPM, 960 tpq: 960 ticks = 0.5 s = 500 frames at 1 kHz.
        let p = project_with_clip(960, 480, 96);
        let a = Arrangement::compile(
            &p,
            &ramp_assets(1000, 1000),
            1000,
            None,
            &crate::plugins::NoPlugins,
        );
        let c = &a.tracks[0].clips[0];
        assert_eq!((c.start, c.len, c.src_offset), (500, 250, 50));
        assert_eq!(a.end_frame, 750);
    }

    #[test]
    fn clamps_to_source_length_and_timeline_start() {
        // Clip asks for 2 s of a 1 s file.
        let p = project_with_clip(0, 3840, 0);
        let a = Arrangement::compile(
            &p,
            &ramp_assets(1000, 1000),
            1000,
            None,
            &crate::plugins::NoPlugins,
        );
        assert_eq!(a.tracks[0].clips[0].len, 1000);

        // Starts 0.25 s before zero.
        let p = project_with_clip(-480, 960, 0);
        let a = Arrangement::compile(
            &p,
            &ramp_assets(1000, 1000),
            1000,
            None,
            &crate::plugins::NoPlugins,
        );
        let c = &a.tracks[0].clips[0];
        assert_eq!((c.start, c.len, c.src_offset), (0, 250, 250));
    }

    #[test]
    fn skips_missing_assets_and_muted_or_unsoloed_tracks() {
        let p = project_with_clip(0, 960, 0);
        assert!(
            Arrangement::compile(&p, &HashMap::new(), 1000, None, &crate::plugins::NoPlugins)
                .tracks[0]
                .clips
                .is_empty()
        );

        let mut muted = p.clone();
        muted.tracks.get_mut("t").unwrap().mute = true;
        assert!(Arrangement::compile(
            &muted,
            &ramp_assets(10, 1000),
            1000,
            None,
            &crate::plugins::NoPlugins
        )
        .tracks
        .is_empty());

        let mut soloed = p.clone();
        let mut other = soloed.tracks["t"].clone();
        other.solo = true;
        other.clips.clear();
        soloed.tracks.insert("s".into(), other);
        let a = Arrangement::compile(
            &soloed,
            &ramp_assets(10, 1000),
            1000,
            None,
            &crate::plugins::NoPlugins,
        );
        assert_eq!(a.tracks.len(), 1);
        assert!(
            a.tracks[0].clips.is_empty(),
            "only the soloed track remains"
        );
    }

    #[test]
    fn beat_grid_follows_tempo_and_meter() {
        let mut p = project_with_clip(0, 960, 0);
        // 120 BPM 4/4 for one bar (2 s), then 60 BPM in 6/8 (eighths, 0.5 s).
        p.tempo_map.push(daw_model::TempoPoint {
            tick: 3840,
            bpm: 60.0,
            time_sig: [6, 8],
        });
        let segs = click_segments(&p, 1000);
        assert_eq!(segs.len(), 2);
        let mut beats = Vec::new();
        for_each_beat(&segs, 0, 4000, |f, down| beats.push((f, down)));
        assert_eq!(
            beats,
            vec![
                (0, true),
                (500, false),
                (1000, false),
                (1500, false),
                (2000, true),
                (2500, false),
                (3000, false),
                (3500, false),
            ]
        );
        // Block boundaries never drop or repeat a beat.
        let mut split = Vec::new();
        for (a, b) in [(0, 499), (499, 501), (501, 2000), (2000, 4000)] {
            for_each_beat(&segs, a, b, |f, down| split.push((f, down)));
        }
        assert_eq!(split, beats);
    }

    #[test]
    fn pan_law() {
        assert_eq!(pan_gains(0.0), (1.0, 1.0));
        assert_eq!(pan_gains(-1.0), (1.0, 0.0));
        assert_eq!(pan_gains(0.5), (0.5, 1.0));
    }
}
