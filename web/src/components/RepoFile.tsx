// SPDX-License-Identifier: GPL-3.0-or-later
import { useLayoutEffect, useRef, useState } from "react";
import { ApiError, asError, useFeedback, useLanguage } from "../i18n";
import { CodeEditor, lineEnding } from "./CodeEditor";
import { Icon } from "./Icon";

type Snapshot = { oid: string; content: string };
type Conflict = { base: Snapshot; mine: string; latest: Snapshot };
type Props = {
  file: Snapshot & { path: string; mode: string };
  branch: string;
  author: string;
  protectedRef: boolean;
  url: string;
  api: <T>(url: string, options: RequestInit) => Promise<T>;
  editing: boolean;
  loading: boolean;
  busy: boolean;
  setBusy: (busy: boolean) => void;
  committed: string;
  draft: string;
  setDraft: (content: string) => void;
  toggle: () => boolean;
  saved: (branch: string, oid: string, content: string, created: boolean) => void;
};

function Compare({
  path,
  branch,
  conflict,
  busy,
  error,
  close,
  submit,
}: {
  path: string;
  branch: string;
  conflict: Conflict;
  busy: boolean;
  error: string;
  close: () => void;
  submit: (result: string) => void;
}) {
  const { tr } = useLanguage();
  const dialog = useRef<HTMLDialogElement>(null);
  const { base, mine, latest } = conflict;
  const [result, setResult] = useState(mine);
  const dismiss = () => {
    if (!busy && (result === mine || window.confirm(tr("discardUncommittedChanges")))) close();
  };
  useLayoutEffect(() => {
    const el = dialog.current!;
    el.showModal();
    return () => el.close();
  }, []);
  return (
    <dialog
      className="j-edit-conflict"
      ref={dialog}
      aria-labelledby="edit-conflict-title"
      onCancel={(event) => {
        event.preventDefault();
        dismiss();
      }}
    >
      <header className="j-card-head">
        <h2 id="edit-conflict-title" className="flex items-center gap-2 font-bold">
          <Icon name="alert" size={18} />
          {tr("editConflict")}
        </h2>
        <button className="j-btn j-btn-sm" aria-label={tr("close")} disabled={busy} onClick={dismiss}>
          <Icon name="x" size={16} />
        </button>
      </header>
      <div className="space-y-3 overflow-auto p-4 text-sm">
        <p className="rounded-xl bg-[var(--warn-soft)] p-3 [overflow-wrap:anywhere]">
          {tr("editConflictHelp", branch, base.oid.slice(0, 8), latest.oid.slice(0, 8))}
        </p>
        <details>
          <summary className="cursor-pointer font-mono text-xs break-all">
            {tr("editBase")} · {base.oid.slice(0, 8)} · {path}
          </summary>
          <pre className="max-h-44 overflow-auto bg-[var(--code)] p-3 text-xs">{base.content}</pre>
        </details>
        <div className="j-edit-panes">
          <section>
            <h3>
              {tr("editMine")} <code>{base.oid.slice(0, 8)}</code>
            </h3>
            <CodeEditor compact path={path} text={mine} base={base.content} label={tr("editMine")} />
          </section>
          <section>
            <h3>
              {tr("editLatest")} <code>{latest.oid.slice(0, 8)}</code>
            </h3>
            <CodeEditor compact path={path} text={latest.content} base={base.content} label={tr("editLatest")} />
          </section>
          <section>
            <h3>{tr("editMerged")}</h3>
            <CodeEditor
              compact
              path={path}
              text={result}
              base={latest.content}
              label={tr("editMerged")}
              onChange={setResult}
              busy={busy}
            />
          </section>
        </div>
        {error && (
          <p role="alert" className="text-[var(--bad)]">
            {error}
          </p>
        )}
      </div>
      <footer className="flex flex-wrap justify-end gap-2 border-t border-[var(--line)] p-3">
        <button className="j-btn j-btn-sm" disabled={busy} onClick={() => setResult(latest.content)}>
          {tr("useLatest")}
        </button>
        <button className="j-btn j-btn-sm" disabled={busy} onClick={() => setResult(mine)}>
          {tr("useMine")}
        </button>
        <button className="j-btn j-btn-sm j-btn-primary" disabled={busy} onClick={() => submit(result)}>
          {busy ? tr("committing") : result === latest.content ? tr("adoptLatest") : tr("submitMerged")}
        </button>
      </footer>
    </dialog>
  );
}

export default function RepoFile({
  file,
  branch,
  author,
  url,
  protectedRef,
  api,
  draft,
  setDraft,
  editing,
  toggle,
  busy,
  loading,
  setBusy,
  committed,
  saved,
}: Props) {
  const { tr } = useLanguage();
  const [error, setError] = useFeedback();
  const [message, setMessage] = useState("");
  const [conflict, setConflict] = useState<Conflict>();
  const card = useRef<HTMLElement>(null);
  useLayoutEffect(() => {
    card.current?.scrollIntoView({ block: "start" });
  }, [file.path, editing]);
  async function save(base: Snapshot, content: string) {
    if (busy || !message.trim()) return;
    setError("");
    if (content === base.content) {
      setConflict(undefined);
      saved(branch, base.oid, content, false);
      return;
    }
    setBusy(true);
    try {
      const result = await api<{ branch: string; commit_id: string }>(url + "/commit", {
        method: "POST",
        body: JSON.stringify({
          branch: protectedRef ? "web/" + author + "-" + Date.now() : branch,
          create_from: protectedRef ? branch : undefined,
          expected_head: base.oid,
          message,
          author,
          author_email: author + "@users.noreply.jewel",
          changes: [{ path: file.path, content }],
        }),
      });
      setConflict(undefined);
      saved(result.branch, result.commit_id, content, true);
    } catch (e) {
      if (e instanceof ApiError && e.status === 409 && e.code === "branch changed while editing") {
        const details = e.details as { current_head?: string; items?: { path: string; content: string | null }[] };
        const latest = details.items?.find((i) => i.path === file.path)?.content;
        if (details.current_head && typeof latest === "string" && lineEnding(latest) !== "mixed") {
          setConflict({ base, mine: content, latest: { oid: details.current_head, content: latest } });
        } else setError("theBranchChangedSaveYourDraftAnd");
      } else setError(asError(e));
    } finally {
      setBusy(false);
    }
  }
  const canEdit = ["100644", "100755"].includes(file.mode) && lineEnding(file.content) !== "mixed";
  return (
    <section ref={card} className="j-card j-repo-file mb-4 scroll-mt-20 overflow-hidden">
      <div className="j-card-head">
        <h2 className="min-w-0 font-mono text-sm font-semibold break-all">{file.path}</h2>
        {canEdit ? (
          <button
            className="j-btn j-btn-sm"
            disabled={busy || loading}
            onClick={() => {
              if (toggle()) {
                setError("");
                setMessage("");
              }
            }}
          >
            {editing ? tr("cancel") : tr("edit")}
          </button>
        ) : (
          <span className="j-chip">{tr("readOnly")}</span>
        )}
      </div>
      {!editing && committed && (
        <p role="status" className="px-4 py-2 text-sm break-all text-[var(--ok)]">
          {tr("committed")} {committed.slice(0, 8)} {tr("to")} {branch}
        </p>
      )}
      {editing && <p className="bg-[var(--warn-soft)] px-4 py-2 text-xs min-[820px]:hidden">{tr("mobileEditNote")}</p>}
      <CodeEditor
        key={file.oid}
        path={file.path}
        text={editing ? draft : file.content}
        base={editing ? file.content : undefined}
        label={editing ? tr("editFileContents") : file.path}
        busy={busy}
        onChange={editing ? setDraft : undefined}
      />
      {editing && (
        <div className="space-y-3 border-t border-[var(--line2)] p-4">
          <label className="block text-[13px] font-semibold">
            {tr("commitMessage")}
            <input
              className="j-input mt-1"
              value={message}
              disabled={busy}
              onChange={(event) => setMessage(event.target.value)}
            />
          </label>
          {error && !conflict && (
            <p role="alert" className="text-sm text-[var(--bad)]">
              {error}
            </p>
          )}
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="j-muted font-mono text-xs break-all">
              {branch} · {file.oid.slice(0, 8)}
            </span>
            <button
              className="j-btn j-btn-primary j-btn-sm"
              disabled={!message.trim() || busy || draft === file.content}
              onClick={() => void save(file, draft)}
            >
              {busy ? tr("committing") : protectedRef ? tr("createBranchAndCommit") : tr("commitToCurrentBranch")}
            </button>
          </div>
        </div>
      )}
      {conflict && (
        <Compare
          key={conflict.latest.oid}
          path={file.path}
          branch={branch}
          conflict={conflict}
          busy={busy}
          error={error}
          close={() => {
            setConflict(undefined);
            setError("");
          }}
          submit={(result) => void save(conflict.latest, result)}
        />
      )}
    </section>
  );
}
