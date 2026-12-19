// Version history: named snapshots of the project that anyone in a shared
// project can save, restore or open as a separate copy.

import { useEffect, useState } from "react";
import type * as Y from "yjs";
import { deleteVersion, listVersions, restoreVersion, saveVersion } from "../project/doc";
import type { Id, ProjectJSON, Version } from "../project/types";

interface Props {
  doc: Y.Doc;
  author: string;
  /** Opens a version as a new local project. */
  onOpenCopy(id: Id): void;
  onMessage(text: string): void;
}

function ago(ms: number): string {
  const s = Math.round((Date.now() - ms) / 1000);
  if (s < 60) return "just now";
  if (s < 3600) return `${Math.round(s / 60)} min ago`;
  if (s < 86400) return `${Math.round(s / 3600)} h ago`;
  return new Date(ms).toLocaleDateString();
}

function summary(v: Version): string {
  try {
    const p = JSON.parse(v.project) as ProjectJSON;
    const tracks = Object.values(p.tracks);
    const clips = tracks.reduce((n, t) => n + Object.keys(t.clips).length, 0);
    return `${tracks.length} track${tracks.length === 1 ? "" : "s"}, ${clips} clip${clips === 1 ? "" : "s"}`;
  } catch {
    return "unreadable";
  }
}

export function VersionsPanel({ doc, author, onOpenCopy, onMessage }: Props) {
  const [name, setName] = useState("");
  const [list, setList] = useState<[Id, Version][]>(() => listVersions(doc));
  // Versions aren't part of the project snapshot, so watch them directly.
  useEffect(() => {
    const versions = doc.getMap("versions");
    const update = () => setList(listVersions(doc));
    update();
    versions.observe(update);
    return () => versions.unobserve(update);
  }, [doc]);
  // Refresh "x min ago" now and then.
  const [, setNow] = useState(0);
  useEffect(() => {
    const id = window.setInterval(() => setNow((n) => n + 1), 30_000);
    return () => window.clearInterval(id);
  }, []);

  const save = () => {
    saveVersion(doc, name || `Version ${list.length + 1}`, author);
    setName("");
  };

  return (
    <div className="versions">
      <form
        className="versions-save"
        onSubmit={(e) => {
          e.preventDefault();
          save();
        }}
      >
        <input
          value={name}
          onChange={(e) => setName(e.target.value)}
          placeholder={`Version ${list.length + 1}, e.g. “before vocals”`}
          aria-label="Version name"
        />
        <button type="submit" className="primary">
          Save version
        </button>
        <span className="muted">Everyone in the project sees saved versions. Restoring can be undone.</span>
      </form>
      {list.length === 0 ? (
        <div className="empty-hint">No versions yet. Save one before a big change.</div>
      ) : (
        <ul className="version-list">
          {list.map(([id, v]) => (
            <li key={id} data-version={v.name}>
              <div className="version-main">
                <strong>{v.name}</strong>
                <span className="muted">
                  {v.author} · {ago(v.createdAt)} · {summary(v)}
                </span>
              </div>
              <button
                onClick={() => {
                  if (!window.confirm(`Restore “${v.name}”? The current state is saved as a version first.`)) return;
                  if (restoreVersion(doc, id, author)) onMessage(`Restored “${v.name}”.`);
                }}
              >
                Restore
              </button>
              <button onClick={() => onOpenCopy(id)} title="Open this version as a separate local project">
                Open copy
              </button>
              <button
                className="icon-button"
                onClick={() => window.confirm(`Delete “${v.name}” for everyone?`) && deleteVersion(doc, id)}
                aria-label={`Delete ${v.name}`}
                title="Delete"
              >
                ✕
              </button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
