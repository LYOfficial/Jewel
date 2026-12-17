// SPDX-License-Identifier: GPL-3.0-or-later
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { ApiError, asError, useFeedback, useLanguage } from "../i18n";
import { CodeEditor, lineEnding } from "./CodeEditor";
import { Icon } from "./Icon";
import type { Api, LeaseState } from "./JewelApp";
import { validLease } from "./replay";
import "./workspace-editor.css";

export type Workspace = { attempt: string; takeover_id: string; base: string };
type FileSnapshot = { path: string; content: string; original: string | null; sha256: string; base: string };
type Directory = { path: string; truncated: boolean; items: { name: string; directory: boolean }[] };
type Props = {
  run: string;
  session: Workspace;
  holder?: string;
  current?: Workspace;
  stopped: boolean;
  receipt?: string;
  events: { message: string }[];
  api: Api;
  close: () => void;
  refresh: () => Promise<void>;
};

function recentFiles(events: Props["events"], session: Workspace) {
  const paths = new Set<string>();
  let active = false;
  for (const event of events) {
    if (!event.message.startsWith("{")) continue;
    try {
      const e = JSON.parse(event.message);
      if (e.kind === "agent.assigned") active = false;
      if (e.kind === "agent.checkout") active = e.attempt === session.attempt && e.data?.base === session.base;
      if (!active) continue;
      const path =
        e.kind === "workspace.saved" && e.takeover_id === session.takeover_id
          ? e.path
          : e.kind === "tool.requested" && ["write", "edit"].includes(e.data?.name)
            ? e.data.args?.path
            : null;
      if (typeof path === "string" && path) paths.add(path);
    } catch {
      /* Plain text event. */
    }
  }
  return [...paths].reverse().slice(0, 32);
}

const bytes = (s: string) => new TextEncoder().encode(s).length;

function text(value: string) {
  return typeof value === "string" && !value.includes("\0") && bytes(value) <= 128 * 1024;
}

async function verifyFile(file: Pick<FileSnapshot, "path" | "content" | "sha256">, path: string) {
  if (
    file?.path !== path ||
    !text(file.content) ||
    typeof file.sha256 !== "string" ||
    !/^[a-f0-9]{64}$/.test(file.sha256)
  )
    return false;
  // Plain HTTP installations lack Web Crypto. The worker and server also check the exact bytes.
  if (!crypto.subtle) return true;
  const hash = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(file.content));
  return Array.from(new Uint8Array(hash), (b) => b.toString(16).padStart(2, "0")).join("") === file.sha256;
}

type ChangedFile = { path: string; binary: boolean; additions: number; deletions: number };

export default function WorkspaceEditor({
  session,
  holder,
  current,
  stopped,
  receipt,
  run,
  api,
  close,
  refresh,
  events,
}: Props) {
  const { tr } = useLanguage();
  const dialog = useRef<HTMLDialogElement>(null);
  const back = useRef<HTMLButtonElement>(null);
  const heading = useRef<HTMLDivElement>(null);
  const messageInput = useRef<HTMLInputElement>(null);
  const reviewButton = useRef<HTMLButtonElement>(null);
  const wasReviewing = useRef(false);
  const opened = useRef(false);
  const active = useRef(true);
  const [error, setError] = useFeedback();
  const [dir, setDir] = useState<Directory>();
  const [limit, setLimit] = useState(100);
  const [path, setPath] = useState("");
  const [file, setFile] = useState<FileSnapshot>();
  const [draft, setDraft] = useState("");
  const [preview, setPreview] = useState(false);
  const [saved, setSaved] = useState(false);
  const [reselect, setReselect] = useState(false);
  const [selected, setSelected] = useState<FileSnapshot[]>([]);
  const [review, setReview] = useState<number>();
  const [message, setMessage] = useState("");
  const [note, setNote] = useState("");
  const [busy, setBusy] = useState(false);
  const [uncertain, setUncertain] = useState(false);
  const [phone, setPhone] = useState(() => matchMedia("(width < 820px)").matches);
  useLayoutEffect(() => {
    const media = matchMedia("(width < 820px)");
    const resize = () => setPhone(media.matches);
    resize();
    media.addEventListener("change", resize);
    return () => media.removeEventListener("change", resize);
  }, []);
  const recent = useMemo(() => recentFiles(events, session), [events, session]);
  const stale =
    session.takeover_id !== current?.takeover_id ||
    session.attempt !== current.attempt ||
    session.base !== current.base;
  const locked = stale || busy || uncertain || !!receipt;
  const dirty = !!file && draft !== file.content;
  const guarded = !!(dirty || message || note || selected.length);
  const included = selected.some((s) => s.path === file?.path);
  const reviewing = review !== undefined;
  const shown = reviewing ? selected[review] : file;
  const mixed = file && lineEnding(file.content) === "mixed";
  const mobileReadOnly = phone && (selected.length > 1 || (selected.length === 1 && !included));
  const oversized = bytes(draft) > 128 * 1024;
  const ready =
    !locked &&
    !stopped &&
    !dirty &&
    !!selected.length &&
    (!phone || selected.length === 1) &&
    !!message.trim() &&
    bytes(message) <= 500 &&
    bytes(note) <= 20000;
  const request = useCallback(
    <T,>(method: string, params: object, signal?: AbortSignal) =>
      api<T>(
        `/api/v1/runs/${encodeURIComponent(run)}/takeover/${method}`,
        {
          method: "POST",
          body: JSON.stringify({ takeover_id: session.takeover_id, attempt: session.attempt, ...params }),
          signal: signal ? AbortSignal.any([signal, AbortSignal.timeout(15000)]) : AbortSignal.timeout(15000),
        },
        200,
      ),
    [run, api, session],
  );

  useLayoutEffect(() => {
    const el = dialog.current!;
    el.showModal();
    return () => el.close();
  }, []);
  useLayoutEffect(() => {
    active.current = !stale;
    return () => {
      active.current = false;
    };
  }, [stale]);
  useLayoutEffect(() => {
    if (reviewing) back.current?.focus();
    else if (wasReviewing.current) reviewButton.current?.focus();
    wasReviewing.current = reviewing;
  }, [reviewing]);
  useLayoutEffect(() => {
    if (opened.current && file && matchMedia("(width < 1000px)").matches) {
      heading.current?.focus({ preventScroll: true });
      heading.current?.scrollIntoView({ block: "start" });
    }
    opened.current = false;
  }, [file]);
  useEffect(() => {
    if (!guarded && !busy) return;
    const unload = (e: BeforeUnloadEvent) => {
      e.preventDefault();
      e.returnValue = true;
    };
    const guard = (e: Event) => {
      if (!e.defaultPrevented && (busy || !window.confirm(tr("discardUncommittedChanges")))) e.preventDefault();
    };
    window.addEventListener("beforeunload", unload);
    window.addEventListener("jewel:before-route", guard);
    return () => {
      window.removeEventListener("beforeunload", unload);
      window.removeEventListener("jewel:before-route", guard);
    };
  }, [guarded, busy, tr]);

  function dismiss() {
    if (busy) return;
    if (reviewing) setReview(undefined);
    else if (!guarded || window.confirm(tr("discardUncommittedChanges"))) close();
  }

  const browse = useCallback(
    async (path: string, signal?: AbortSignal) => {
      setBusy(true);
      setError(null);
      try {
        const page = await request<Directory>("list", { path }, signal);
        if (
          page?.path !== path ||
          typeof page.truncated !== "boolean" ||
          !Array.isArray(page.items) ||
          page.items.length > 2048 ||
          page.items.some(
            (item) =>
              typeof item?.directory !== "boolean" ||
              typeof item.name !== "string" ||
              !item.name ||
              [".", ".."].includes(item.name) ||
              /[\\/\p{Cc}]/u.test(item.name),
          ) ||
          new Set(page.items.map((item) => item.name)).size !== page.items.length
        )
          throw new Error("Failed to fetch");
        if (!signal?.aborted && active.current) {
          setDir(page);
          setLimit(100);
        }
      } catch (e) {
        if (!signal?.aborted) setError(e instanceof ApiError && e.status === 422 ? "workspaceUnavailable" : asError(e));
      } finally {
        if (!signal?.aborted) setBusy(false);
      }
    },
    [request, setError],
  );
  useEffect(() => {
    if (stale) {
      setBusy(false);
      return;
    }
    const controller = new AbortController();
    void browse("", controller.signal);
    return () => controller.abort();
  }, [browse, stale]);

  async function act(operation: () => Promise<void>) {
    if (locked) return;
    setBusy(true);
    setError(null);
    try {
      await operation();
    } catch (e) {
      if (e instanceof ApiError && e.status === 409) setError("workspaceConflict");
      else if (e instanceof ApiError && e.status === 422) setError("workspaceUnavailable");
      else setError(asError(e));
      void refresh();
    } finally {
      setBusy(false);
    }
  }

  function open(name: string) {
    if (!name || (dirty && !window.confirm(tr("discardUncommittedChanges")))) return;
    void act(async () => {
      const next = await request<FileSnapshot>("file", { path: name, compare: true });
      if (
        next?.base !== session.base ||
        (next.original !== null && !text(next.original)) ||
        !(await verifyFile(next, name))
      )
        throw new ApiError("workspace_changed", 409);
      if (!active.current) return;
      // A newer worker copy must be selected explicitly. Never silently change a reviewed digest.
      setReselect(selected.some((s) => s.path === name && s.sha256 !== next.sha256));
      setSelected((items) => items.filter((s) => s.path !== name || s.sha256 === next.sha256));
      opened.current = true;
      setFile(next);
      setDraft(next.content);
      setSaved(false);
      setPreview(false);
      setPath(name);
    });
  }

  function save() {
    if (!file || mixed || mobileReadOnly || !dirty || oversized) return;
    void act(async () => {
      const next = await request<Pick<FileSnapshot, "path" | "sha256" | "content">>("file", {
        path: file.path,
        expected_sha256: file.sha256,
        content: draft,
      });
      if (next?.content !== draft || !(await verifyFile(next, file.path))) throw new ApiError("workspace_changed", 409);
      if (!active.current) return;
      setFile({ ...file, content: draft, sha256: next.sha256 });
      setSaved(true);
      setReselect(included);
      setSelected((items) => items.filter((s) => s.path !== file.path));
    });
  }

  function commit() {
    if (!reviewing || !ready) return;
    void act(async () => {
      try {
        const result = await request<LeaseState & { files: ChangedFile[] }>("commit", {
          base: session.base,
          files: Object.fromEntries(selected.map((s) => [s.path, s.sha256])),
          message,
          note,
        });
        const { takeover, files } = result;
        if (
          !validLease(result, run) ||
          takeover?.id !== session.takeover_id ||
          takeover.holder !== holder ||
          takeover.note !== note ||
          takeover.workspace_attempt !== session.attempt ||
          takeover.status !== "returned" ||
          !takeover.commit_id ||
          takeover.commit_id === session.base ||
          !Array.isArray(files) ||
          files.length !== selected.length ||
          files.some(
            (file) =>
              file?.binary !== false ||
              ![file.additions, file.deletions].every((n) => Number.isSafeInteger(n) && n >= 0),
          ) ||
          !selected.every((s) => files.some((file) => file.path === s.path)) ||
          takeover.diff_summary !== files.map((f) => `${f.path} +${f.additions} -${f.deletions}`).join("\n")
        )
          throw new Error();
      } catch (e) {
        if (!(e instanceof ApiError && e.status >= 400 && e.status < 500 && e.status !== 408)) setUncertain(true);
        throw e;
      }
      close();
      void refresh();
    });
  }

  const fileActions = !reviewing && file && (
    <div className="j-workspace-save">
      <label>
        <input
          type="checkbox"
          checked={included}
          disabled={
            locked || dirty || (!included && (selected.length >= (phone ? 1 : 16) || file.content === file.original))
          }
          onChange={() => {
            setReselect(false);
            setSelected(included ? selected.filter((s) => s.path !== file.path) : [...selected, file]);
          }}
        />
        {tr("workspaceSelect")}
      </label>
      <span role="status" className={oversized ? "text-[var(--bad)]" : "j-muted"}>
        {oversized
          ? tr("workspaceLimit")
          : dirty
            ? tr("workspaceUnsaved")
            : reselect && file.content !== file.original
              ? tr("workspaceReselect")
              : saved
                ? tr("workspaceSaved")
                : ""}
      </span>
      <button
        className="j-btn j-btn-sm"
        disabled={locked || !dirty || oversized || !!mixed || mobileReadOnly}
        onClick={save}
      >
        {tr("workspaceSave")}
      </button>
    </div>
  );
  const row = (name: string, folder = false, label = name) => (
    <button
      key={name}
      className="j-tree-row"
      title={name}
      disabled={locked}
      aria-current={file?.path === name || undefined}
      onClick={() => (folder ? void browse(name) : open(name))}
    >
      <Icon name={folder ? "folder" : "file"} size={15} />
      <span className="truncate">{label}</span>
      {selected.some((s) => s.path === name) && <Icon name="check" size={14} />}
    </button>
  );
  return (
    <dialog
      className="j-workspace j-repo-file"
      ref={dialog}
      aria-labelledby="workspace-title"
      onCancel={(e) => {
        e.preventDefault();
        dismiss();
      }}
    >
      <header className="j-card-head">
        <h2 id="workspace-title" className="flex items-center gap-2 font-semibold">
          <Icon name="hand" size={18} />
          {tr(reviewing ? "workspaceReview" : "workspaceEdit")}
        </h2>
        <code className="j-muted mr-auto text-xs">{session.base.slice(0, 8)}</code>
        <button
          ref={back}
          className="j-btn j-btn-sm"
          disabled={busy}
          onClick={dismiss}
          aria-label={tr(reviewing ? "editBack" : "close")}
        >
          {reviewing ? tr("editBack") : <Icon name="x" size={16} />}
        </button>
      </header>
      <div className="min-h-0 overflow-y-auto overscroll-contain">
        {phone && !reviewing && (
          <p className="bg-[var(--warn-soft)] px-4 py-2 text-xs">
            {tr(selected.length > 1 ? "workspaceMultiple" : "mobileEditNote")}
          </p>
        )}
        <div className="j-workspace-body">
          <nav aria-label={tr(reviewing ? "changedFiles" : "editTree")}>
            {reviewing ? (
              <>
                <h3>
                  {tr("changedFiles")} · {selected.length}
                </h3>
                {selected.map((s, i) => (
                  <button
                    key={s.path}
                    className="j-tree-row"
                    aria-current={review === i || undefined}
                    disabled={busy}
                    title={s.path}
                    onClick={() => setReview(i)}
                  >
                    <Icon name="file" size={15} />
                    <span className="truncate">{s.path}</span>
                  </button>
                ))}
              </>
            ) : (
              <>
                {!!recent.length && (
                  <>
                    <h3>{tr("workspaceRecent")}</h3>
                    {recent.map((p) => row(p))}
                  </>
                )}
                <h3>
                  {tr("editTree")}
                  <button disabled={locked} onClick={() => void browse(dir?.path ?? "")} aria-label={tr("refresh")}>
                    <Icon name="rotate" size={14} />
                  </button>
                </h3>
                {dir?.path && row(dir.path.split("/").slice(0, -1).join("/"), true, "../ " + dir.path)}
                {dir?.items
                  .slice(0, limit)
                  .map((e) => row((dir.path ? dir.path + "/" : "") + e.name, e.directory, e.name))}
                {dir && !dir.items.length && <p className="j-muted p-2">{tr("emptyDirectory")}</p>}
                {dir && dir.items.length > limit && (
                  <button className="j-btn j-btn-sm" onClick={() => setLimit(limit + 100)}>
                    {tr("nextFiles")}
                  </button>
                )}
                {dir?.truncated && <p className="p-2 text-xs">{tr("workspaceTruncated")}</p>}
              </>
            )}
          </nav>
          <section className="min-w-0">
            {!reviewing && (
              <form
                className="flex gap-2 p-3"
                onSubmit={(e) => {
                  e.preventDefault();
                  open(path);
                }}
              >
                <input
                  className="j-input min-w-0 flex-1"
                  value={path}
                  onChange={(e) => setPath(e.target.value)}
                  disabled={locked}
                  aria-label={tr("workspacePath")}
                  placeholder={tr("workspacePath")}
                  spellCheck={false}
                />
                <button className="j-btn j-btn-sm" disabled={!path || locked}>
                  {tr("workspaceOpen")}
                </button>
              </form>
            )}
            {shown ? (
              <>
                <div
                  ref={heading}
                  tabIndex={-1}
                  className="flex flex-wrap items-center gap-2 border-y border-[var(--line)] px-3 py-2 text-xs"
                >
                  <strong className="mr-auto font-mono break-all">{shown.path}</strong>
                  {reviewing ? (
                    <code>{shown.sha256.slice(0, 12)}</code>
                  ) : (
                    <>
                      {(mixed || mobileReadOnly) && <span>{tr("readOnly")}</span>}
                      <button className="j-btn j-btn-sm" disabled={locked} onClick={() => open(shown.path)}>
                        {tr("workspaceReopen")}
                      </button>
                      <button className="j-btn j-btn-sm" aria-pressed={preview} onClick={() => setPreview(!preview)}>
                        {tr(preview ? "editBack" : "editPreview")}
                      </button>
                    </>
                  )}
                </div>
                <CodeEditor
                  path={shown.path}
                  text={reviewing ? shown.content : draft}
                  label={shown.path}
                  base={shown.original ?? ""}
                  preview={reviewing || preview}
                  busy={locked || preview || mobileReadOnly}
                  onChange={reviewing || mixed ? undefined : setDraft}
                />
                {!phone && fileActions}
              </>
            ) : (
              <div className="j-muted grid min-h-36 place-content-center gap-3 p-6 text-center text-sm">
                <span className="mx-auto">
                  <Icon name="file" size={30} />
                </span>
                {tr("workspaceIntro")}
              </div>
            )}
          </section>
          <aside className="space-y-4 p-4">
            {reviewing ? (
              <>
                {!stopped && (
                  <p className="rounded-lg bg-[var(--warn-soft)] p-3 leading-relaxed">
                    {tr("workspaceConfirm", selected.length)}
                  </p>
                )}
                <strong className="block break-all">{message}</strong>
                <p className="whitespace-pre-wrap break-all">{note}</p>
              </>
            ) : (
              <>
                <div>
                  <h3>
                    {tr("changedFiles")} · {selected.length}
                    {phone ? "" : "/16"}
                  </h3>
                  {!phone && <p className="j-muted text-xs">{tr("workspaceLimit")}</p>}
                  {selected.map((s) => (
                    <div className="flex items-center gap-1" key={s.path}>
                      {row(s.path)}
                      <button
                        disabled={locked}
                        aria-label={tr("editCloseFile", s.path)}
                        onClick={() => setSelected(selected.filter((f) => f !== s))}
                      >
                        <Icon name="x" size={15} />
                      </button>
                    </div>
                  ))}
                </div>
                <label>
                  {tr("commitMessage")}
                  <input
                    ref={messageInput}
                    className="j-input"
                    value={message}
                    readOnly={locked}
                    onChange={(e) => setMessage(e.target.value)}
                    aria-invalid={bytes(message) > 500}
                  />
                  {bytes(message) > 500 && (
                    <span className="text-[var(--bad)]">{tr("handoffBytes", bytes(message), 500)}</span>
                  )}
                </label>
                <label>
                  {tr("handoffNote")}
                  <textarea
                    className="j-input min-h-24 resize-y py-2"
                    value={note}
                    readOnly={locked}
                    onChange={(e) => setNote(e.target.value)}
                    aria-invalid={bytes(note) > 20000}
                  />
                  <span className={bytes(note) > 20000 ? "text-[var(--bad)]" : "j-muted"}>
                    {tr("handoffBytes", bytes(note), 20000)}
                  </span>
                </label>
              </>
            )}
          </aside>
        </div>
      </div>
      <footer className="j-divider flex flex-wrap items-center justify-end gap-2 border-t px-4 py-3">
        {phone && fileActions}
        {receipt ? (
          <p className="mr-auto break-all text-sm" role="status">
            {tr("workspaceReceipt", receipt)}
          </p>
        ) : (
          (error || stale || uncertain || stopped) && (
            <p className="mr-auto text-sm text-[var(--bad)]" role="alert">
              {stale
                ? tr("workspaceLost")
                : uncertain
                  ? tr("workspaceUncertain")
                  : stopped
                    ? tr("workspaceStopped")
                    : error}
            </p>
          )
        )}
        {!reviewing && (
          <button
            className="j-btn j-workspace-jump"
            onClick={() => {
              messageInput.current?.focus({ preventScroll: true });
              messageInput.current?.scrollIntoView({ block: "center" });
            }}
          >
            <Icon name="git" size={15} />
            {tr("commitMessage")} · {selected.length}
          </button>
        )}
        <button
          ref={reviewButton}
          key={reviewing ? "commit" : "review"}
          className="j-btn j-btn-primary"
          disabled={!ready}
          onClick={() => (reviewing ? commit() : setReview(0))}
        >
          <Icon name={reviewing ? "git" : "eye"} size={16} />
          {tr(busy ? "working" : reviewing ? "workspaceCommit" : "workspaceReview")}
        </button>
        {reviewing && (
          <button className="j-btn min-w-36" disabled={busy} onClick={dismiss}>
            {tr("cancel")}
          </button>
        )}
      </footer>
    </dialog>
  );
}
