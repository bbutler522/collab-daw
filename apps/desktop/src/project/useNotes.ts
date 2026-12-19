import { useMemo, useSyncExternalStore } from "react";
import type * as Y from "yjs";
import { type NotesJSON, notesJSON } from "./notes";

/** The document's comments and chat, re-rendering when they change. */
export function useNotes(doc: Y.Doc): NotesJSON {
  const store = useMemo(() => {
    let snapshot = notesJSON(doc);
    const maps = [doc.getMap("comments"), doc.getMap("chat")];
    return {
      subscribe(cb: () => void) {
        const handler = () => {
          snapshot = notesJSON(doc);
          cb();
        };
        for (const m of maps) m.observeDeep(handler);
        return () => {
          for (const m of maps) m.unobserveDeep(handler);
        };
      },
      get: () => snapshot,
    };
  }, [doc]);
  return useSyncExternalStore(store.subscribe, store.get);
}
