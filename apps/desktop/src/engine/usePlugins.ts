// This machine's plugins: what's installed, how each slot in the project
// is doing, and the link between a plugin's own editor and the document.
//
// The document is the source of truth for every collaborator, so whatever
// someone does in a plugin's window has to end up in it:
//   * parameter moves the plugin reports are written as parameter values;
//   * everything else (presets, sample choices, internal state) is
//     captured as a state blob, stored by hash like audio, and its key
//     written to the slot. Collaborators' copies load it.
// Only the person with the editor open writes, so two machines never
// argue over a plugin's echo of what the other one set.

import { useCallback, useEffect, useRef, useState } from "react";
import type * as Y from "yjs";
import { LOCAL_ORIGIN, setPluginParams, setPluginState } from "../project/doc";
import { findSlot } from "../project/plugins";
import type { ProjectJSON } from "../project/types";
import {
  type ParamInfo,
  type PluginList,
  type SlotStatus,
  engine,
} from "./bridge";

/** Wait this long after a plugin says its state changed before capturing it. */
const STATE_CAPTURE_DEBOUNCE_MS = 800;
/** Don't repeat "can't keep up" warnings for a slot more often than this. */
const LATE_WARNING_MS = 15_000;

const EMPTY_LIST: PluginList = { hostFound: true, scanning: false, plugins: [], failures: [] };

export interface PluginsApi {
  list: PluginList;
  /** The file being scanned now, while scanning. */
  scanningPath: string | null;
  status: Map<string, SlotStatus>;
  /** Track ids playing their frozen render here. */
  frozen: Set<string>;
  /** Slots whose own window is open on this machine. */
  openEditors: Set<string>;
  /** Parameters by slot, fetched when the generic editor is opened. */
  params: Map<string, ParamInfo[]>;
  rescan(force: boolean): Promise<void>;
  openEditor(slot: string, title: string): Promise<void>;
  closeEditor(slot: string): Promise<void>;
  reload(slot: string): Promise<void>;
  loadParams(slot: string): Promise<void>;
  /** Captures the slot's state into the document now. */
  captureState(slot: string): Promise<void>;
  /** Captures the state once the plugin has loaded (for newly added plugins). */
  captureWhenReady(slot: string): void;
}

export function usePlugins(doc: Y.Doc, project: ProjectJSON, onError: (message: string) => void): PluginsApi {
  const [list, setList] = useState<PluginList>(EMPTY_LIST);
  const [scanningPath, setScanningPath] = useState<string | null>(null);
  const [status, setStatus] = useState<Map<string, SlotStatus>>(new Map());
  const [frozen, setFrozen] = useState<Set<string>>(new Set());
  const [openEditors, setOpenEditors] = useState<Set<string>>(new Set());
  const [params, setParams] = useState<Map<string, ParamInfo[]>>(new Map());

  const projectRef = useRef(project);
  projectRef.current = project;
  const openRef = useRef(openEditors);
  openRef.current = openEditors;
  const paramsRef = useRef(params);
  paramsRef.current = params;
  const onErrorRef = useRef(onError);
  onErrorRef.current = onError;
  const captureTimers = useRef(new Map<string, number>());
  const captureWhenReadySlots = useRef(new Set<string>());
  const lateWarned = useRef(new Map<string, number>());

  const captureState = useCallback(
    async (slot: string) => {
      const timer = captureTimers.current.get(slot);
      if (timer !== undefined) {
        window.clearTimeout(timer);
        captureTimers.current.delete(slot);
      }
      try {
        const saved = await engine.savePluginState(slot);
        const at = findSlot(projectRef.current, slot);
        if (at) setPluginState(doc, at.address, saved.stateKey, saved.params, LOCAL_ORIGIN);
      } catch (e) {
        onErrorRef.current(`Couldn't save the plugin's settings: ${e}`);
      }
    },
    [doc],
  );

  const loadParams = useCallback(async (slot: string) => {
    try {
      const p = await engine.pluginParams(slot);
      setParams((prev) => new Map(prev).set(slot, p));
    } catch {
      // Not running; the panel shows its status instead.
    }
  }, []);

  useEffect(() => {
    if (!engine.native) return;
    let live = true;
    engine.pluginList().then((l) => live && setList(l), () => {});
    engine.pluginSlots().then(
      (slots) => live && setStatus(new Map(slots.map((s) => [s.slot, s.status]))),
      () => {},
    );
    const offs = [
      engine.onPluginList((l) => {
        setList(l);
        setScanningPath(null);
      }),
      engine.onPluginScan((path) => setScanningPath(path)),
      engine.onPluginSummary((s) => {
        setFrozen((prev) => {
          const next = new Set(s.frozen);
          return next.size === prev.size && [...next].every((x) => prev.has(x)) ? prev : next;
        });
        const now = performance.now();
        for (const [slot, blocks] of s.late) {
          if (now - (lateWarned.current.get(slot) ?? -Infinity) < LATE_WARNING_MS) continue;
          lateWarned.current.set(slot, now);
          const name = findSlot(projectRef.current, slot)?.plugin.name ?? "A plugin";
          onErrorRef.current(`${name} couldn't keep up (${blocks} late blocks); its audio was skipped.`);
        }
      }),
      engine.onPluginEvent((e) => {
        switch (e.type) {
          case "status":
            setStatus((prev) => new Map(prev).set(e.slot, e.status));
            if (e.status.state === "ready" && captureWhenReadySlots.current.delete(e.slot)) {
              void captureState(e.slot);
            }
            if (e.status.state !== "ready") {
              setOpenEditors((prev) => {
                if (!prev.has(e.slot)) return prev;
                const next = new Set(prev);
                next.delete(e.slot);
                return next;
              });
            }
            if (e.status.state === "ready" && paramsRef.current.has(e.slot)) void loadParams(e.slot);
            break;
          case "param": {
            setParams((prev) => {
              const list = prev.get(e.slot);
              if (!list) return prev;
              return new Map(prev).set(
                e.slot,
                list.map((p) => (p.id === e.id ? { ...p, value: e.value } : p)),
              );
            });
            // Only the person working in the plugin's window writes its
            // moves into the document.
            if (!openRef.current.has(e.slot)) break;
            const at = findSlot(projectRef.current, e.slot);
            if (at) setPluginParams(doc, at.address, { [String(e.id)]: e.value }, LOCAL_ORIGIN);
            break;
          }
          case "stateDirty": {
            if (!openRef.current.has(e.slot)) break;
            const old = captureTimers.current.get(e.slot);
            if (old !== undefined) window.clearTimeout(old);
            captureTimers.current.set(
              e.slot,
              window.setTimeout(() => void captureState(e.slot), STATE_CAPTURE_DEBOUNCE_MS),
            );
            break;
          }
          case "paramsChanged":
            if (paramsRef.current.has(e.slot)) void loadParams(e.slot);
            break;
          case "editorClosed":
            if (openRef.current.has(e.slot)) {
              setOpenEditors((prev) => {
                const next = new Set(prev);
                next.delete(e.slot);
                return next;
              });
              void captureState(e.slot);
            }
            break;
          case "gesture":
            break;
        }
      }),
    ];
    return () => {
      live = false;
      for (const off of offs) off();
      for (const t of captureTimers.current.values()) window.clearTimeout(t);
      captureTimers.current.clear();
    };
  }, [doc, captureState, loadParams]);

  // Forget slots that left the project.
  useEffect(() => {
    const present = new Set(
      Object.entries(project.tracks).flatMap(([id, t]) => [
        `instrument:${id}`,
        ...Object.keys(t.inserts ?? {}),
      ]).concat(Object.keys(project.master.inserts)),
    );
    const prune = <T,>(m: Map<string, T>) =>
      [...m.keys()].some((k) => !present.has(k)) ? new Map([...m].filter(([k]) => present.has(k))) : m;
    setStatus(prune);
    setParams(prune);
    setOpenEditors((prev) =>
      [...prev].some((k) => !present.has(k)) ? new Set([...prev].filter((k) => present.has(k))) : prev,
    );
  }, [project]);

  const rescan = useCallback(async (force: boolean) => {
    setList((l) => ({ ...l, scanning: true }));
    try {
      setList(await engine.rescanPlugins(force));
    } catch (e) {
      onErrorRef.current(`Plugin scan: ${e}`);
    } finally {
      setScanningPath(null);
    }
  }, []);

  const openEditor = useCallback(async (slot: string, title: string) => {
    try {
      const opened = await engine.openPluginEditor(slot, title);
      if (opened) setOpenEditors((prev) => new Set(prev).add(slot));
      else onErrorRef.current("This plugin has no window of its own; use the controls here.");
    } catch (e) {
      onErrorRef.current(`Couldn't open the plugin's window: ${e}`);
    }
  }, []);

  const closeEditor = useCallback(
    async (slot: string) => {
      await engine.closePluginEditor(slot).catch(() => {});
      if (openRef.current.has(slot)) {
        setOpenEditors((prev) => {
          const next = new Set(prev);
          next.delete(slot);
          return next;
        });
        await captureState(slot);
      }
    },
    [captureState],
  );

  const reload = useCallback(async (slot: string) => {
    await engine.reloadPlugin(slot).catch(() => {});
  }, []);

  const captureWhenReady = useCallback(
    (slot: string) => {
      captureWhenReadySlots.current.add(slot);
    },
    [],
  );

  return {
    list,
    scanningPath,
    status,
    frozen,
    openEditors,
    params,
    rescan,
    openEditor,
    closeEditor,
    reload,
    loadParams,
    captureState,
    captureWhenReady,
  };
}
