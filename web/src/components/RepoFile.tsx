// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { ApiError, asError, MessageError, useFeedback, useLanguage } from "../i18n";
import { CodeDraftControls } from "./CodeDraftControls";
import { UnconfirmedDraft, useCodeDraft } from "./useCodeDraft";
import { oid } from "./workflowTriggers";
import { CodeEditor, lineEnding } from "./CodeEditor";
import { Icon } from "./Icon";
import { EditorTree } from "./EditorTree";
import { readBlob } from "./repositoryRead";
import type { Api } from "./JewelApp";
import NewFile from "./NewFile";

type Snapshot = { oid: string; content: string };
export type SourceFile = Snapshot & {
  path: string;
  mode: string;
  added?: boolean;
  location?: import("./CodeSearch").Location;
};
// Keep the original path as tab identity and as the conflict comparison key.
type Draft = SourceFile & { draft: string; destination?: string; deleting?: boolean };
const modifiedFile = (file: Draft) => file.added || file.destination || file.deleting || file.draft !== file.content;
const targetPath = (file: Draft) => file.destination ?? file.path;
type SnapshotItem = { path: string; content: string | null; mode?: string; missing?: boolean; previous?: SnapshotItem };
type Pair = { base: Draft; latest: SourceFile };
const initialResult = ({ base, latest }: Pair) =>
  base.destination && base.draft === base.content ? latest.content : base.draft;
type Conflict = { pairs: Pair[]; index: number; results: string[] };
type Props = {
  repository: string;
  file: SourceFile;
  branch: string;
  author: string;
  writable: boolean;
  protectedRef: boolean;
  url: string;
  api: Api;
  editing: boolean;
  loading: boolean;
  committed: string;
  toggle: () => void;
  propose?: (draft: { source: string; target?: string; title?: string; body?: string }) => void;
  saved: (branch: string, file: SourceFile | null, commit: string) => void;
};

function Compare({
  branch,
  conflict,
  change,
  busy,
  error,
  close,
  submit,
}: {
  branch: string;
  conflict: Conflict;
  change: (next: Conflict) => void;
  busy: boolean;
  error: string;
  close: () => void;
  submit: (result: Draft[]) => void;
}) {
  const { tr } = useLanguage();
  const dialog = useRef<HTMLDialogElement>(null);
  const { pairs, index, results } = conflict;
  const { base, latest } = pairs[index];
  const { path, draft: mine } = base;
  const result = results[index];
  const setResult = (value: string) =>
    change({ ...conflict, results: results.map((s, i) => (i === index ? value : s)) });
  const [confirmed, setConfirmed] = useState(new Set<string>());
  const unchanged = pairs.every(
    ({ base, latest }, i) => !base.destination && !base.deleting && !latest.added && latest.content === results[i],
  );
  const dismiss = () => {
    if (
      !busy &&
      (results.every((s, i) => s === initialResult(pairs[i])) || window.confirm(tr("discardUncommittedChanges")))
    )
      close();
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
          {pairs.length > 1 && (
            <span className="j-chip">
              {index + 1} / {pairs.length}
            </span>
          )}
        </h2>
        <button className="j-btn j-btn-sm" aria-label={tr("close")} disabled={busy} onClick={dismiss}>
          <Icon name="x" size={16} />
        </button>
      </header>
      <div className="space-y-3 overflow-auto p-4 text-sm">
        <p className="rounded-xl bg-[var(--warn-soft)] p-3 [overflow-wrap:anywhere]">
          {tr("editConflictHelp", branch, base.oid.slice(0, 8), latest.oid.slice(0, 8))}
        </p>
        {base.destination && (
          <code className="block break-all">
            {path} → {base.destination}
          </code>
        )}
        <details>
          <summary className="cursor-pointer font-mono text-xs break-all">
            {tr("editBase")} · {base.oid.slice(0, 8)} · {path} {base.added && tr("editMissing")}
          </summary>
          <pre className="max-h-44 overflow-auto bg-[var(--code)] p-3 text-xs">{base.content}</pre>
        </details>
        <div className="j-edit-panes" key={path}>
          <section>
            <h3>
              {tr("editMine")} <code>{base.oid.slice(0, 8)}</code>
            </h3>
            {base.deleting ? (
              <p className="break-all p-3 text-[var(--bad)]">{tr("stagedDeletion", path)}</p>
            ) : (
              <CodeEditor compact path={path} text={mine} base={base.content} label={tr("editMine")} />
            )}
          </section>
          <section>
            <h3>
              {tr("editLatest")} <code>{latest.oid.slice(0, 8)}</code>
            </h3>
            {latest.added ? (
              <p className="j-muted p-3 text-sm">{tr("editMissing")}</p>
            ) : (
              <CodeEditor compact path={path} text={latest.content} base={base.content} label={tr("editLatest")} />
            )}
          </section>
          <section>
            <h3>{tr(base.deleting ? "delete" : "editMerged")}</h3>
            {base.deleting ? (
              <label className="flex items-start gap-2 p-3 text-[var(--bad)]">
                <input
                  type="checkbox"
                  className="mt-1"
                  disabled={busy}
                  checked={confirmed.has(path)}
                  onChange={(event) => {
                    const next = new Set(confirmed);
                    if (event.target.checked) next.add(path);
                    else next.delete(path);
                    setConfirmed(next);
                  }}
                />
                <span className="break-all">{tr("confirmLatestDeletion", path)}</span>
              </label>
            ) : (
              <CodeEditor
                compact
                path={path}
                text={result}
                base={latest.content}
                label={tr("editMerged")}
                onChange={setResult}
                busy={busy}
              />
            )}
          </section>
        </div>
        {error && (
          <p role="alert" className="text-[var(--bad)]">
            {error}
          </p>
        )}
      </div>
      <footer className="flex flex-wrap justify-end gap-2 border-t border-[var(--line)] p-3">
        {index > 0 && (
          <button
            className="j-btn j-btn-sm mr-auto"
            disabled={busy}
            onClick={() => change({ ...conflict, index: index - 1 })}
          >
            {tr("editPrevFile")}
          </button>
        )}
        {!base.deleting && (
          <button className="j-btn j-btn-sm" disabled={busy || latest.added} onClick={() => setResult(latest.content)}>
            {tr("useLatest")}
          </button>
        )}
        {!base.deleting && (
          <button className="j-btn j-btn-sm" disabled={busy} onClick={() => setResult(mine)}>
            {tr("useMine")}
          </button>
        )}
        {index + 1 < pairs.length ? (
          <button
            className="j-btn j-btn-sm j-btn-primary"
            disabled={busy || (base.deleting && !confirmed.has(path))}
            onClick={() => change({ ...conflict, index: index + 1 })}
          >
            {tr("editNextFile")}
          </button>
        ) : (
          <button
            className="j-btn j-btn-sm j-btn-primary"
            disabled={busy || pairs.some(({ base }) => base.deleting && !confirmed.has(base.path))}
            onClick={() =>
              submit(
                pairs.map(({ base, latest }, i) => ({
                  ...latest,
                  destination: base.destination,
                  deleting: base.deleting,
                  draft: results[i],
                })),
              )
            }
          >
            {busy ? tr("committing") : unchanged ? tr("adoptLatest") : tr("submitMerged")}
          </button>
        )}
      </footer>
    </dialog>
  );
}

function editable(file: SourceFile) {
  return ["100644", "100755"].includes(file.mode) && lineEnding(file.content) !== "mixed";
}

export default function RepoFile(props: Props) {
  const { tr } = useLanguage();
  const { file, editing, toggle, loading, committed, branch } = props;
  const card = useRef<HTMLElement>(null);
  useLayoutEffect(() => {
    card.current?.scrollIntoView({ block: "start" });
  }, [file.path, file.location, editing]);
  return (
    <section ref={card} className="j-repo-file mb-4 scroll-mt-20">
      {editing ? (
        <Workspace {...props} />
      ) : (
        <div className="j-card overflow-hidden">
          <div className="j-card-head">
            <h2 className="min-w-0 font-mono text-sm font-semibold break-all">{file.path}</h2>
            {file.location && <span className="j-chip ml-auto">{tr("codeLine", file.location.line)}</span>}
            {props.writable && editable(file) ? (
              <button className="j-btn j-btn-sm" disabled={loading} onClick={toggle}>
                {tr("edit")}
              </button>
            ) : (
              <span className="j-chip">{tr("readOnly")}</span>
            )}
          </div>
          {committed && (
            <p role="status" className="px-4 py-2 text-sm break-all text-[var(--ok)]">
              {tr("committed")} {committed.slice(0, 8)} {tr("to")} {branch}
            </p>
          )}
          <CodeEditor key={file.oid} path={file.path} text={file.content} label={file.path} location={file.location} />
        </div>
      )}
    </section>
  );
}

function Workspace({ file, branch, repository, author, url, protectedRef, api, toggle, saved, propose, writable }: Props) {
  const { tr } = useLanguage();
  const [error, setError] = useFeedback();
  const [message, setMessage] = useState("");
  const [details, setDetails] = useState("");
  const [topic, setTopic] = useState(() => "web/" + author + "-" + Date.now());
  const initial = !file.oid;
  const [create, setCreate] = useState(protectedRef && !initial);
  const [review, setReview] = useState(false);
  const [posting, setBusy] = useState(false);
  const draftEnabled = writable && !initial && !file.added && editable(file);
  const draft = useCodeDraft(api, repository, url, branch, file, draftEnabled);
  const busy = posting || draft.working;
  const preventCommit = draftEnabled && (!draft.status || draft.status === "uncertain");
  const [opening, setOpening] = useState("");
  const [adding, setAdding] = useState<"new" | "rename">();
  const [collision, setCollision] = useState<{ path: string; head: string }>();
  const pending = useRef<AbortController | null>(null);
  const [conflict, setConflict] = useState<Conflict>();
  const [tabs, setTabs] = useState<Draft[]>([{ ...file, draft: file.content }]);
  const [selected, select] = useState(file.path);
  const current = tabs.find((t) => t.path === selected)!;
  const single = tabs.length === 1 && current.path === file.path && !current.destination && !current.deleting && !current.added;
  const workspace = useRef<HTMLDivElement>(null);
  const restored = useRef(false);
  useLayoutEffect(() => {
    if (!busy && restored.current) {
      restored.current = false;
      workspace.current?.querySelector<HTMLElement>('[role="tabpanel"]:not([hidden]) .cm-content')?.focus();
    }
  }, [busy]);
  const blocked = collision && tabs.find((t) => t.path === collision.path);
  const renaming = adding === "rename" ? (blocked ?? current) : undefined;
  const changed = tabs.filter(modifiedFile);
  const dirty = new Set(changed.map((t) => t.path));
  const treePaths = new Set([...dirty, ...changed.map(targetPath)]);
  const [preview, setPreview] = useState(false);
  const [showFiles, setShowFiles] = useState(false);
  const activeTab = useRef<HTMLButtonElement>(null);
  const focusTab = useRef(false);
  const [stats, setStats] = useState(new Map<string, { added: number; removed: number; precise: boolean }>());
  const counts = changed.map((t) => (t.deleting ? undefined : stats.get(t.path)));
  const modified = !!(changed.length || message || details);
  useEffect(() => () => pending.current?.abort(), []);
  useLayoutEffect(() => {
    // Finish keyboard navigation in the selection commit. A later animation
    // frame could steal focus back from an already active editor.
    if (focusTab.current) activeTab.current?.focus({ preventScroll: true });
    focusTab.current = false;
    activeTab.current?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }, [selected]);
  useEffect(() => {
    if (!modified && !busy) return;
    const beforeUnload = (event: BeforeUnloadEvent) => {
      event.preventDefault();
      event.returnValue = true;
    };
    const guard = (event: Event) => {
      if (busy || !window.confirm(tr("discardUncommittedChanges"))) event.preventDefault();
    };
    window.addEventListener("beforeunload", beforeUnload);
    window.addEventListener("jewel:before-route", guard);
    return () => {
      window.removeEventListener("beforeunload", beforeUnload);
      window.removeEventListener("jewel:before-route", guard);
    };
  }, [busy, modified, tr]);

  function cancel() {
    if (!busy && (!modified || window.confirm(tr("discardUncommittedChanges")))) toggle();
  }
  function stage(tab: Draft, destination?: string, deleting = false) {
    setTabs((prev) => prev.map((t) => (t.path === tab.path ? { ...t, destination, deleting } : t)));
    if (collision?.path === tab.path) setCollision(undefined);
    activate(tab.path);
  }
  function activate(path: string) {
    pending.current?.abort();
    setOpening("");
    select(path);
    setPreview(false);
    setShowFiles(false);
    setError("");
  }
  async function open(path: string, mode: string) {
    const existing = tabs.find((t) => t.path === path || t.destination === path);
    if (existing) {
      activate(existing.path);
      return;
    }
    if (tabs.length >= 12) {
      setError("editTabLimit");
      return;
    }
    pending.current?.abort();
    const controller = new AbortController();
    pending.current = controller;
    setOpening(path);
    setError("");
    try {
      const content = await readBlob(api, url, file.oid, path, controller.signal);
      if (controller.signal.aborted) return;
      setTabs((prev) => [...prev, { path, mode, oid: file.oid, content, draft: content }]);
      activate(path);
    } catch (e) {
      if (!controller.signal.aborted) setError(asError(e));
    } finally {
      if (!controller.signal.aborted) setOpening("");
    }
  }
  function closeTab(tab: Draft, index: number) {
    if (tabs.length === 1) {
      cancel();
      return;
    }
    if (dirty.has(tab.path) && !window.confirm(tr("discardUncommittedChanges"))) return;
    if (tab.path === file.path) draft.detach();
    if (tab.path === collision?.path) setCollision(undefined);
    if (tab.path === selected) activate(tabs[index + 1]?.path ?? tabs[index - 1].path);
    setTabs((prev) => prev.filter((t) => t.path !== tab.path));
    setStats((prev) => {
      const next = new Map(prev);
      next.delete(tab.path);
      return next;
    });
  }
  async function save(batch: Draft[]) {
    if (!writable) return setError("accessDenied");
    if (busy || preventCommit || !message.trim()) return;
    setError("");
    const edits = batch.filter(modifiedFile);
    const focus = edits.find((t) => !t.deleting && t.path === selected) ?? edits.find((t) => !t.deleting) ?? batch[0];
    const view = focus.deleting
      ? null
      : { path: targetPath(focus), mode: focus.mode, oid: focus.oid, content: focus.draft };
    if (!edits.length) {
      saved(branch, view, "");
      return;
    }
    const target = create ? topic.trim() : branch;
    if (create && (!target || target === branch || target.startsWith("agent/"))) {
      setError("editChooseBranch");
      return;
    }
    const body = JSON.stringify({
      branch: target,
      initialize: initial || undefined,
      create_from: create ? branch : undefined,
      expected_head: focus.oid,
      message: message.trim() + (details.trim() ? "\n\n" + details.trim() : ""),
      changes: edits.map((t) => ({
        path: targetPath(t),
        previous_path: t.destination ? t.path : undefined,
        content: t.deleting ? null : t.draft,
        create_only: t.added,
      })),
    });
    if (new Blob([body]).size > 2 * 1024 * 1024) {
      setError("editTooLarge");
      return;
    }
    setBusy(true);
    try {
      const includesFile = edits.some((t) => t.path === file.path);
      const result = await draft.commit(includesFile, target, async () => {
        const receipt = await api<{ branch: string; commit_id: string; previous_head: string }>(
          url + "/commit",
          { method: "POST", body, signal: AbortSignal.timeout(60000) },
          201,
        );
        if (receipt?.branch !== target || receipt.previous_head !== focus.oid || !oid(receipt.commit_id) ||
            receipt.commit_id === focus.oid || (focus.oid && receipt.commit_id.length !== focus.oid.length))
          throw new MessageError("codeDraftUnconfirmed");
        return receipt;
      });
      saved(result.branch, view && { ...view, oid: result.commit_id }, result.commit_id);
      if (create && review && propose)
        propose({
          source: result.branch,
          target: branch.startsWith("agent/") ? undefined : branch,
          title: message.trim(),
          body: details.trim(),
        });
    } catch (e) {
      if (e instanceof UnconfirmedDraft) {
        setConflict(undefined);
      } else if (initial && e instanceof ApiError && e.status === 409) {
        setError("initialConflict");
      } else if (e instanceof ApiError && e.status === 409 && e.code === "branch changed while editing") {
        const snapshot = e.details as {
          current_head?: string;
          items?: SnapshotItem[];
        };
        const pairs: Pair[] = [];
        // Preserve manual resolutions even if a second push occupied a new path.
        if (conflict) {
          const resolved = new Map(batch.map((t) => [t.path, t.draft]));
          setTabs((prev) => prev.map((t) => ({ ...t, draft: resolved.get(t.path) ?? t.draft })));
        }
        for (const base of edits) {
          const target = snapshot.items?.find((i) => i.path === targetPath(base));
          const item = base.destination ? target?.previous : target;
          if (base.destination && (item?.path !== base.path || !item.mode)) {
            setError("theBranchChangedSaveYourDraftAnd");
            return;
          }
          if (base.added && snapshot.current_head && item?.missing === true && item.content === null) {
            pairs.push({
              base,
              latest: { path: base.path, oid: snapshot.current_head, mode: "100644", content: "", added: true },
            });
            continue;
          }
          if (base.added || (base.destination && target?.missing !== true)) {
            if (!snapshot.current_head || !item) {
              setError("theBranchChangedSaveYourDraftAnd");
              return;
            }
            setConflict(undefined);
            setCollision({ path: base.path, head: snapshot.current_head });
            return;
          }
          if (
            !snapshot.current_head ||
            typeof item?.content !== "string" ||
            lineEnding(item.content) === "mixed" ||
            (item.mode && !["100644", "100755"].includes(item.mode))
          ) {
            setError("theBranchChangedSaveYourDraftAnd");
            return;
          }
          pairs.push({
            base,
            latest: {
              oid: snapshot.current_head,
              path: base.path,
              mode: item.mode ?? base.mode,
              content: item.content,
            },
          });
        }
        setConflict({
          pairs,
          index: 0,
          results: pairs.map(initialResult),
        });
      } else if (create && e instanceof ApiError && e.status === 409 && e.code === "compare-and-swap update rejected") {
        setError("editChooseBranch");
      } else setError(asError(e));
    } finally {
      setBusy(false);
    }
  }
  return (
    <>
      <div className="j-ed-heading mb-3 flex flex-wrap items-center gap-3">
        <h2 className="mr-auto font-mono text-lg font-semibold break-all">{targetPath(current)}</h2>
        {current.added && <span className="j-chip j-chip-ok">{tr("newFile")}</span>}
        {!editable(current) && <span className="j-chip">{tr("readOnly")}</span>}
        <code className="j-muted text-xs break-all">
          {branch} · {initial ? tr("firstCommit") : file.oid.slice(0, 8)}
        </code>
        <button className="j-btn j-btn-sm" disabled={busy} onClick={cancel}>
          {tr("cancel")}
        </button>
      </div>
      <p className="mb-3 rounded-xl bg-[var(--warn-soft)] px-4 py-2 text-xs min-[820px]:hidden">
        {tr("mobileEditNote")}
      </p>
      {draftEnabled && draft.status && (single || draft.status === "uncertain") && (
        <>
          <CodeDraftControls
            status={draft.status}
            busy={busy || !!opening || !!adding || !!collision || !!conflict}
            dirty={dirty.has(file.path)}
            save={() => void draft.edit(current.draft)}
            restore={() => void draft.edit(current.draft, (text) => {
              restored.current = true;
              setPreview(false);
              setTabs((prev) => prev.map((t) => t === current && !modifiedFile(t) ? { ...t, draft: text } : t));
            })}
            discard={draft.discard}
          />
          {draft.feedback && <p className="mb-2 text-sm" role="status">{draft.feedback}</p>}
          {draft.observed && <code className="mb-2 block text-xs break-all">{draft.observed}</code>}
        </>
      )}
      <div className="j-ed-grid" ref={workspace}>
        <div className="j-ed-files min-w-0" data-expanded={showFiles}>
          {!initial && (
            <button
              type="button"
              className="j-btn j-ed-browse"
              aria-expanded={showFiles}
              disabled={busy}
              onClick={() => setShowFiles(!showFiles)}
            >
              <Icon name="folder" size={15} />
              {tr("editTree")}
            </button>
          )}
          <button
            className="j-btn mb-2 w-full"
            aria-haspopup="dialog"
            disabled={busy || !!opening || !!collision || tabs.length >= 12}
            onClick={() => setAdding("new")}
          >
            <Icon name="plus" size={15} />
            {tr("newFile")}
          </button>
          <EditorTree
            api={api}
            url={url}
            oid={file.oid}
            initial={file.path}
            selected={targetPath(current)}
            dirty={treePaths}
            overlay={tabs.some((t) => t.added || t.destination)}
            removed={new Set(tabs.filter((t) => t.deleting || t.destination).map((t) => t.path))}
            open={open}
            disabled={busy}
          />
        </div>
        {adding && (
          <NewFile
            api={api}
            url={url}
            branch={branch}
            head={collision?.head ?? file.oid}
            rename={renaming && targetPath(renaming)}
            existing={!!renaming && !renaming.added}
            directory={selected.split("/").slice(0, -1).join("/")}
            paths={tabs.flatMap((t) =>
              t === renaming && t.added ? [] : [t.path, ...(t.destination && t !== renaming ? [t.destination] : [])],
            )}
            close={() => setAdding(undefined)}
            open={(path) => {
              setAdding(undefined);
              if (renaming && !renaming.added) {
                stage(renaming, path);
                return;
              }
              if (renaming) {
                // The latest head is for path validation only. Keep the original
                // base for the whole batch so the next save still requests review.
                setTabs((prev) => prev.map((t) => (t.path === renaming.path ? { ...t, path } : t)));
                setStats((prev) => {
                  const next = new Map(prev);
                  next.delete(renaming.path);
                  return next;
                });
                setCollision(undefined);
                activate(path);
                return;
              }
              setTabs((prev) => [
                ...prev,
                { path, oid: file.oid, mode: "100644", content: "", draft: "", added: true },
              ]);
              activate(path);
            }}
          />
        )}
        <section className="j-card overflow-hidden">
          <div className="j-ed-tabs" role="tablist" aria-label={tr("editOpenFiles")}>
            {tabs.map((tab, i) => (
              <div key={tab.path} data-selected={tab.path === selected}>
                <button
                  ref={tab.path === selected ? activeTab : undefined}
                  role="tab"
                  aria-selected={tab.path === selected}
                  aria-label={targetPath(tab)}
                  title={targetPath(tab)}
                  disabled={busy}
                  tabIndex={tab.path === selected ? 0 : -1}
                  onClick={() => activate(tab.path)}
                  onKeyDown={(event) => {
                    const next = (
                      {
                        ArrowLeft: (i + tabs.length - 1) % tabs.length,
                        ArrowRight: (i + 1) % tabs.length,
                        Home: 0,
                        End: tabs.length - 1,
                      } as Record<string, number>
                    )[event.key];
                    if (typeof next !== "number") return;
                    event.preventDefault();
                    focusTab.current = tabs[next].path !== selected;
                    activate(tabs[next].path);
                  }}
                >
                  <span className={tab.deleting ? "truncate line-through" : "truncate"}>
                    {targetPath(tab).split("/").pop()}
                  </span>
                  {dirty.has(tab.path) && <i className="j-ed-mod" title={tr("editModified")} />}
                </button>
                <button
                  disabled={busy}
                  aria-label={tr("editCloseFile", targetPath(tab))}
                  onClick={() => closeTab(tab, i)}
                >
                  <Icon name="x" size={13} />
                </button>
              </div>
            ))}
          </div>
          {!current.added && writable && editable(current) && (
            <div className="flex flex-wrap items-center gap-2 border-b border-[var(--line2)] p-2 text-xs">
              {(current.destination || current.deleting) && (
                <span role="status" className="mr-auto break-all">
                  {current.deleting ? tr("stagedDeletion", selected) : `${selected} → ${current.destination}`}
                </span>
              )}
              {!current.deleting && !collision && (
                <button
                  className="j-btn j-btn-sm"
                  aria-haspopup="dialog"
                  disabled={busy || !!opening}
                  onClick={() => setAdding("rename")}
                >
                  {tr("renameFile")}
                </button>
              )}
              {current.destination || current.deleting ? (
                <button className="j-btn j-btn-sm" disabled={busy || !!opening} onClick={() => stage(current)}>
                  <Icon name="rotate" size={14} />
                  {tr(current.destination ? "undoRename" : "undoDeletion")}
                </button>
              ) : (
                <button
                  className="j-btn j-btn-sm"
                  style={{ color: "var(--bad)" }}
                  disabled={busy || !!opening || !!collision}
                  onClick={() => {
                    if (window.confirm(tr("stageDeletion", selected))) stage(current, undefined, true);
                  }}
                >
                  {tr("delete")}
                </button>
              )}
            </div>
          )}
          {opening && (
            <p role="status" className="j-muted p-2 text-xs">
              {tr("loadingDetails")} {opening}
            </p>
          )}
          {tabs.map((tab) => (
            <div
              key={tab.path}
              role="tabpanel"
              aria-label={targetPath(tab)}
              hidden={selected !== tab.path || preview || tab.deleting}
            >
              <CodeEditor
                path={tab.path}
                autoFocus={tab.added}
                location={tab.location}
                text={tab.draft}
                base={tab.content}
                label={editable(tab) ? tr("editFileContents") : tab.path}
                actions={writable && selected === tab.path && !preview && !tab.deleting && !conflict && !adding}
                busy={busy || tab.deleting || !writable}
                onStats={(value) => setStats((prev) => new Map(prev).set(tab.path, value))}
                onChange={
                  editable(tab)
                    ? (text) => {
                        if (draft.feedback) draft.reset();
                        setTabs((prev) => prev.map((t) => (t.path === tab.path ? { ...t, draft: text } : t)));
                      }
                    : undefined
                }
              />
            </div>
          ))}
          {(preview || current.deleting) && (
            <CodeEditor
              key={selected}
              preview
              path={targetPath(current)}
              text={current.deleting ? "" : current.draft}
              base={current.content}
              label={tr("editPreview")}
            />
          )}
          <div className="flex items-center justify-between gap-2 border-t border-[var(--line2)] p-2 text-xs">
            {!current.deleting && (
              <button
                className="j-btn j-btn-sm"
                aria-pressed={preview}
                disabled={busy || !dirty.has(selected)}
                onClick={() => setPreview(!preview)}
              >
                <Icon name="eye" size={15} />
                {preview ? tr("editBack") : tr("editPreview")}
              </button>
            )}
            <span className="j-muted">
              {tr("editCount", changed.length)}{" "}
              {counts.every(Boolean) && (
                <code>
                  {counts.some((s) => !s?.precise) ? "≈ " : ""}+{counts.reduce((n, s) => n + (s?.added ?? 0), 0)} −
                  {counts.reduce((n, s) => n + (s?.removed ?? 0), 0)}
                </code>
              )}
            </span>
          </div>
        </section>
        <section className="j-card j-ed-submit">
          <div className="j-card-head">
            <h3 className="font-semibold">{tr("editSubmit")}</h3>
            {protectedRef && (
              <span className="j-chip j-chip-warn">
                <Icon name="lock" size={13} />
                {tr("editProtected")}
              </span>
            )}
          </div>
          {!writable && <p role="alert">{tr("readOnly")}</p>}
          <fieldset className="min-w-0 space-y-3 p-4 text-[13px]" disabled={busy || !writable}>
            <label className="block text-[13px] font-semibold">
              {tr("commitMessage")}
              <input
                className="j-input mt-1"
                value={message}
                maxLength={200}
                onChange={(event) => setMessage(event.target.value)}
              />
            </label>
            <label className="block font-semibold">
              {tr("editDescription")}
              <textarea
                className="j-input mt-1 min-h-16 py-2 font-normal"
                value={details}
                onChange={(e) => setDetails(e.target.value)}
              />
            </label>
            {initial ? (
              <p className="rounded-lg bg-[var(--bg2)] p-3 [overflow-wrap:anywhere]">{tr("firstCommitHint", branch)}</p>
            ) : (
              <>
                <label className="j-ed-choice">
                  <input type="radio" name="editTo" checked={create} onChange={() => setCreate(true)} />
                  {tr("editNewBranch")}
                </label>
                {create && (
                  <input
                    aria-label={tr("editNewBranch")}
                    className="j-input font-mono"
                    value={topic}
                    onChange={(e) => setTopic(e.target.value)}
                  />
                )}
                <label className="j-ed-choice">
                  <input
                    type="radio"
                    name="editTo"
                    disabled={protectedRef}
                    checked={!create}
                    onChange={() => setCreate(false)}
                  />
                  {tr("editDirect", branch)}
                </label>
              </>
            )}
            {create && propose && (
              <label className="flex items-center gap-2">
                <input type="checkbox" checked={review} onChange={(e) => setReview(e.target.checked)} />
                {tr("editPropose")}
              </label>
            )}
            {(changed.length > 1 || changed.some((t) => t.destination || t.deleting)) && (
              <ul className="j-ed-changes">
                {changed.map((t) => (
                  <li key={t.path}>
                    <button onClick={() => activate(t.path)}>
                      {t.deleting
                        ? tr("stagedDeletion", t.path)
                        : t.destination
                          ? `${t.path} → ${t.destination}`
                          : t.path}
                    </button>
                  </li>
                ))}
              </ul>
            )}
            {error && !conflict && (
              <p role="alert" className="text-sm text-[var(--bad)]">
                {error}
              </p>
            )}
            {blocked && (
              <div className="space-y-2 rounded-lg bg-[var(--warn-soft)] p-3">
                <p role="alert" className="break-all">
                  {tr("draftCollision", targetPath(blocked))}
                </p>
                <button
                  className="j-btn w-full"
                  aria-haspopup="dialog"
                  disabled={!!opening}
                  onClick={() => setAdding("rename")}
                >
                  {tr(blocked.added ? "renameDraft" : "renameFile")}
                </button>
              </div>
            )}
            <button
              className="j-btn j-btn-primary w-full"
              disabled={
                !message.trim() || busy || preventCommit || !!collision || !!opening || !changed.length || (create && !topic.trim())
              }
              onClick={() => void save(changed)}
            >
              {posting
                ? tr("committing")
                : initial
                  ? tr("firstCommit")
                  : create
                    ? tr("createBranchAndCommit")
                    : tr("commitToCurrentBranch")}
            </button>
          </fieldset>
        </section>
      </div>
      {conflict && (
        <Compare
          key={conflict.pairs[0].latest.oid}
          branch={branch}
          conflict={conflict}
          change={setConflict}
          busy={busy}
          error={error}
          close={() => {
            setConflict(undefined);
            setError("");
          }}
          submit={(result) => void save(result)}
        />
      )}
    </>
  );
}
