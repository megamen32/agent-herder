import * as React from "react";

export type FileEditorTarget = { id: string; harness: string; hostId?: string };
type CommitEvidence = { id: string; author: string; authoredAt: string };
export type FileEditorFact = {
  path: string;
  identity?: { sessionId: string; harness: string; hostId: string };
  dirty?: boolean | null;
  committed?: CommitEvidence | null;
  lastEditor: { kind: "commit"; author: string; commit: string; at: string }
    | { kind: "session"; sessionId: string; at: string; proof: string }
    | { kind: "unknown"; reason?: string };
};

/** One explicit request, never background git work or another session's cwd. */
export async function readFileEditor(session: FileEditorTarget, path: string): Promise<FileEditorFact | undefined> {
  const query = new URLSearchParams({ file: path });
  if (session.hostId) query.set("hostId", session.hostId);
  try {
    const response = await fetch(`/api/sessions/${encodeURIComponent(session.harness)}/${encodeURIComponent(session.id)}/inspect?${query}`,
      { headers: { accept: "application/json" }, cache: "no-store" });
    if (!response.ok) return undefined;
    const fact = await response.json() as FileEditorFact;
    return fact && typeof fact === "object" && fact.lastEditor && sameFileEditorTarget(session, fact.identity) ? fact : undefined;
  } catch {
    return undefined;
  }
}

export function sameFileEditorTarget(session?: FileEditorTarget, identity?: FileEditorFact["identity"]): boolean {
  return Boolean(session?.hostId && identity && identity.sessionId === session.id
    && identity.harness === session.harness && identity.hostId === session.hostId);
}

export function editorLabel(fact?: FileEditorFact): string {
  const editor = fact?.lastEditor;
  if (editor?.kind === "commit") return `По Git: ${editor.author} · ${editor.commit.slice(0, 8)}`;
  if (editor?.kind === "session" && editor.proof === "recorded_edit_matches_current_bytes") {
    return "Правка этой сессии подтверждена; содержимое совпадает";
  }
  return "Последний редактор неизвестен";
}

export function FileEditorLookup({ session, path }: { session: FileEditorTarget; path: string }) {
  const [fact, setFact] = React.useState<FileEditorFact>();
  const [requested, setRequested] = React.useState(false);
  const [loading, setLoading] = React.useState(false);
  const read = async () => {
    setLoading(true);
    setRequested(true);
    setFact(undefined);
    try { setFact(await readFileEditor(session, path)); }
    finally { setLoading(false); }
  };
  return <div>
    <button className="quiet-button" type="button" disabled={loading} onClick={() => void read()}>
      {loading ? "Проверяю…" : "Проверить редактора"}
    </button>
    {requested && !loading && <div>
      <small>{editorLabel(fact)}</small>
      {fact?.committed && fact.lastEditor.kind !== "commit" && <small>
        Последний коммит: {fact.committed.author} · {fact.committed.id.slice(0, 8)}
      </small>}
    </div>}
  </div>;
}
