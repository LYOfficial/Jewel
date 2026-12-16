// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { ApiError, asError, useFeedback, useLanguage } from "../i18n";
import { CodeEditor, lineEnding } from "./CodeEditor";
import { Icon } from "./Icon";
import { EditorTree } from "./EditorTree";
import NewFile from "./NewFile";

type Snapshot = { oid: string; content: string };
export type SourceFile = Snapshot & {
  path: string;
  mode: string;
  added?: boolean;
  location?: import("./CodeSearch").Location;
};
type Draft = SourceFile & { draft: string };
const modifiedFile = (file: Draft) => file.added || file.draft !== file.content;
type Pair = { base: Draft; latest: SourceFile };
type Conflict = { pairs: Pair[]; index: number; results: string[] };
type Props = {
  file: SourceFile;
  branch: string;
  author: string;
  writable: boolean;
  protectedRef: boolean;
  url: string;
  api: <T>(url: string, options: RequestInit) => Promise<T>;
  editing: boolean;
  loading: boolean;
  committed: string;
  toggle: () => void;
  propose?: (draft: { source: string; target?: string; title?: string; body?: string }) => void;
  saved: (branch: string, file: SourceFile, created: boolean) => void;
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
  const unchanged = pairs.every((pair, i) => !pair.latest.added && pair.latest.content === results[i]);
  const dismiss = () => {
    if (
      !busy &&
      (results.every((s, i) => s === pairs[i].base.draft) || window.confirm(tr("discardUncommittedChanges")))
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
            <CodeEditor compact path={path} text={mine} base={base.content} label={tr("editMine")} />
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
        {index > 0 && (
          <button
            className="j-btn j-btn-sm mr-auto"
            disabled={busy}
            onClick={() => change({ ...conflict, index: index - 1 })}
          >
            {tr("editPrevFile")}
          </button>
        )}
        <button className="j-btn j-btn-sm" disabled={busy || latest.added} onClick={() => setResult(latest.content)}>
          {tr("useLatest")}
        </button>
        <button className="j-btn j-btn-sm" disabled={busy} onClick={() => setResult(mine)}>
          {tr("useMine")}
        </button>
        {index + 1 < pairs.length ? (
          <button className="j-btn j-btn-sm j-btn-primary" onClick={() => change({ ...conflict, index: index + 1 })}>
            {tr("editNextFile")}
          </button>
        ) : (
          <button
            className="j-btn j-btn-sm j-btn-primary"
            disabled={busy}
            onClick={() => submit(pairs.map(({ latest }, i) => ({ ...latest, draft: results[i] })))}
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

function Workspace({ file, branch, author, url, protectedRef, api, toggle, saved, propose, writable }: Props) {
  const { tr } = useLanguage();
  const [error, setError] = useFeedback();
  const [message, setMessage] = useState("");
  const [details, setDetails] = useState("");
  const [topic, setTopic] = useState(() => "web/" + author + "-" + Date.now());
  const initial = !file.oid;
  const [create, setCreate] = useState(protectedRef && !initial);
  const [review, setReview] = useState(false);
  const [busy, setBusy] = useState(false);
  const [opening, setOpening] = useState("");
  const [adding, setAdding] = useState(false);
  const [collision, setCollision] = useState<{ path: string; head: string }>();
  const pending = useRef<AbortController | null>(null);
  const [conflict, setConflict] = useState<Conflict>();
  const [tabs, setTabs] = useState<Draft[]>([{ ...file, draft: file.content }]);
  const [selected, select] = useState(file.path);
  const current = tabs.find((t) => t.path === selected)!;
  const changed = tabs.filter(modifiedFile);
  const dirty = new Set(changed.map((t) => t.path));
  const [preview, setPreview] = useState(false);
  const activeTab = useRef<HTMLButtonElement>(null);
  const focusTab = useRef(false);
  const [stats, setStats] = useState(new Map<string, { added: number; removed: number; precise: boolean }>());
  const counts = changed.map((t) => stats.get(t.path));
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
  function activate(path: string) {
    pending.current?.abort();
    setOpening("");
    select(path);
    setPreview(false);
    setError("");
  }
  async function open(path: string, mode: string) {
    if (tabs.some((t) => t.path === path)) {
      activate(path);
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
      const { content } = await api<{ content: string }>(
        url + "/blob?" + new URLSearchParams({ ref_name: file.oid, path }),
        { signal: controller.signal },
      );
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
    if (busy || !message.trim()) return;
    setError("");
    const edits = batch.filter(modifiedFile);
    const focus = edits.find((t) => t.path === selected) ?? edits[0] ?? batch[0];
    const view = { path: focus.path, mode: focus.mode, oid: focus.oid, content: focus.draft };
    if (!edits.length) {
      saved(branch, view, false);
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
      changes: edits.map(({ path, draft, added }) => ({ path, content: draft, create_only: added })),
    });
    if (new Blob([body]).size > 2 * 1024 * 1024) {
      setError("editTooLarge");
      return;
    }
    setBusy(true);
    try {
      const result = await api<{ branch: string; commit_id: string }>(url + "/commit", {
        method: "POST",
        body,
      });
      saved(result.branch, { ...view, oid: result.commit_id }, true);
      if (create && review && propose)
        propose({
          source: result.branch,
          target: branch.startsWith("agent/") ? undefined : branch,
          title: message.trim(),
          body: details.trim(),
        });
    } catch (e) {
      if (initial && e instanceof ApiError && e.status === 409) {
        setError("initialConflict");
      } else if (e instanceof ApiError && e.status === 409 && e.code === "branch changed while editing") {
        const snapshot = e.details as {
          current_head?: string;
          items?: { path: string; content: string | null; mode?: string; missing?: boolean }[];
        };
        const pairs: Pair[] = [];
        // Preserve manual resolutions even if a second push occupied a new path.
        if (conflict) {
          const resolved = new Map(batch.map((t) => [t.path, t.draft]));
          setTabs((prev) => prev.map((t) => ({ ...t, draft: resolved.get(t.path) ?? t.draft })));
        }
        for (const base of edits) {
          const item = snapshot.items?.find((i) => i.path === base.path);
          if (base.added && snapshot.current_head && item?.missing === true && item.content === null) {
            pairs.push({
              base,
              latest: { path: base.path, oid: snapshot.current_head, mode: "100644", content: "", added: true },
            });
            continue;
          }
          if (base.added) {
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
        setConflict({ pairs, index: 0, results: pairs.map((p) => p.base.draft) });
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
        <h2 className="mr-auto font-mono text-lg font-semibold break-all">{selected}</h2>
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
      <div className="j-ed-grid">
        <div className="j-ed-files min-w-0">
          <button
            className="j-btn mb-2 w-full"
            aria-haspopup="dialog"
            disabled={busy || !!opening || !!collision || tabs.length >= 12}
            onClick={() => setAdding(true)}
          >
            <Icon name="plus" size={15} />
            {tr("newFile")}
          </button>
          <EditorTree
            api={api}
            url={url}
            oid={file.oid}
            initial={file.path}
            selected={selected}
            dirty={dirty}
            overlay={tabs.some((t) => t.added)}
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
            rename={collision?.path}
            directory={selected.split("/").slice(0, -1).join("/")}
            paths={tabs.filter((t) => t.path !== collision?.path).map((t) => t.path)}
            close={() => setAdding(false)}
            open={(path) => {
              setAdding(false);
              if (collision) {
                // The latest head is for path validation only. Keep the original
                // base for the whole batch so the next save still requests review.
                setTabs((prev) => prev.map((t) => (t.path === collision.path ? { ...t, path } : t)));
                setStats((prev) => {
                  const next = new Map(prev);
                  next.delete(collision.path);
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
                  aria-label={tab.path}
                  title={tab.path}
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
                  <span className="truncate">{tab.path.split("/").pop()}</span>
                  {dirty.has(tab.path) && <i className="j-ed-mod" title={tr("editModified")} />}
                </button>
                <button disabled={busy} aria-label={tr("editCloseFile", tab.path)} onClick={() => closeTab(tab, i)}>
                  <Icon name="x" size={13} />
                </button>
              </div>
            ))}
          </div>
          {opening && (
            <p role="status" className="j-muted p-2 text-xs">
              {tr("loadingDetails")} {opening}
            </p>
          )}
          {tabs.map((tab) => (
            <div key={tab.path} role="tabpanel" aria-label={tab.path} hidden={selected !== tab.path || preview}>
              <CodeEditor
                path={tab.path}
                autoFocus={tab.added}
                location={tab.location}
                text={tab.draft}
                base={tab.content}
                label={editable(tab) ? tr("editFileContents") : tab.path}
                busy={busy}
                onStats={(value) => setStats((prev) => new Map(prev).set(tab.path, value))}
                onChange={
                  editable(tab)
                    ? (draft) => setTabs((prev) => prev.map((t) => (t.path === tab.path ? { ...t, draft } : t)))
                    : undefined
                }
              />
            </div>
          ))}
          {preview && (
            <CodeEditor
              key={selected}
              preview
              path={selected}
              text={current.draft}
              base={current.content}
              label={tr("editPreview")}
            />
          )}
          <div className="flex items-center justify-between gap-2 border-t border-[var(--line2)] p-2 text-xs">
            <button
              className="j-btn j-btn-sm"
              aria-pressed={preview}
              disabled={!dirty.has(selected)}
              onClick={() => setPreview(!preview)}
            >
              <Icon name="eye" size={15} />
              {preview ? tr("editBack") : tr("editPreview")}
            </button>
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
            {changed.length > 1 && (
              <ul className="j-ed-changes">
                {changed.map((t) => (
                  <li key={t.path}>
                    <button onClick={() => activate(t.path)}>{t.path}</button>
                  </li>
                ))}
              </ul>
            )}
            {error && !conflict && (
              <p role="alert" className="text-sm text-[var(--bad)]">
                {error}
              </p>
            )}
            {collision && (
              <div className="space-y-2 rounded-lg bg-[var(--warn-soft)] p-3">
                <p role="alert" className="break-all">
                  {tr("draftCollision", collision.path)}
                </p>
                <button
                  className="j-btn w-full"
                  aria-haspopup="dialog"
                  disabled={!!opening}
                  onClick={() => setAdding(true)}
                >
                  {tr("renameDraft")}
                </button>
              </div>
            )}
            <button
              className="j-btn j-btn-primary w-full"
              disabled={
                !message.trim() || busy || !!collision || !!opening || !changed.length || (create && !topic.trim())
              }
              onClick={() => void save(changed)}
            >
              {busy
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
