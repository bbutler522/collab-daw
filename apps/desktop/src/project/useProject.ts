import { useCallback, useEffect, useMemo, useState, useSyncExternalStore } from "react";
import type * as Y from "yjs";
import { engine } from "../engine/bridge";
import { createProjectDoc, createUndoManager, docToJSON } from "./doc";
import { onlyNotesChanged } from "./notes";
import { TempoMap } from "./tempo";
import type { ProjectJSON } from "./types";

/**
 * Holds the current Y.Doc and exposes an immutable JSON snapshot that
 * re-renders React on every change. Every change is also forwarded to the
 * engine, whoever made it (this user now; collaborators from milestone 2).
 */
export function useProjectDoc() {
  const [doc, setDoc] = useState<Y.Doc>(() => createProjectDoc());
  // Created in an effect (not useMemo) so StrictMode's mount/unmount/mount
  // cycle can't leave us holding a destroyed manager.
  const [undo, setUndo] = useState<Y.UndoManager | null>(null);

  const store = useMemo(() => {
    let snapshot = docToJSON(doc);
    return {
      subscribe(cb: () => void) {
        const handler = (tr: Y.Transaction) => {
          // Comments and chat aren't the song: don't rebuild it (or the
          // engine's copy) for every message.
          if (onlyNotesChanged(doc, tr)) return;
          snapshot = docToJSON(doc);
          cb();
        };
        doc.on("afterTransaction", handler);
        return () => doc.off("afterTransaction", handler);
      },
      get: () => snapshot,
    };
  }, [doc]);

  const project: ProjectJSON = useSyncExternalStore(store.subscribe, store.get);
  const tempo = useMemo(
    () => new TempoMap(project.meta.ticksPerQuarter, project.tempoMap),
    [project.meta.ticksPerQuarter, project.tempoMap],
  );

  // Push every new snapshot to the engine.
  useEffect(() => {
    engine.updateProject(project).catch((e) => console.error("engine update failed", e));
  }, [project]);

  // Undo/redo availability for the toolbar.
  const [undoState, setUndoState] = useState({ canUndo: false, canRedo: false });
  useEffect(() => {
    const manager = createUndoManager(doc);
    const update = () =>
      setUndoState({
        canUndo: manager.undoStack.length > 0,
        canRedo: manager.redoStack.length > 0,
      });
    manager.on("stack-item-added", update);
    manager.on("stack-item-popped", update);
    manager.on("stack-cleared", update);
    update();
    setUndo(manager);
    return () => manager.destroy();
  }, [doc]);

  // Dev builds expose the document for scripted end-to-end checks.
  useEffect(() => {
    if (import.meta.env.DEV) (window as unknown as { __collabDawDoc?: Y.Doc }).__collabDawDoc = doc;
  }, [doc]);

  const replaceDoc = useCallback((next: Y.Doc) => setDoc(next), []);

  return { doc, project, tempo, undo, ...undoState, replaceDoc };
}
