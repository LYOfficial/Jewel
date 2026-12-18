// SPDX-License-Identifier: GPL-3.0-or-later
import { useLayoutEffect, useRef, useState } from "react";
import { ApiError, asError, useFeedback, useLanguage } from "../i18n";
import { Icon } from "./Icon";
import { readBlob } from "./repositoryRead";
import { count, text, unique } from "./workflowTriggers";
import type { Api } from "./JewelApp";

type Hit = { path: string; mode: string; line: number; before: string; after: string };
type Result = { head: string; items: Hit[]; skipped: number; scanned: number; truncated: boolean };

function validResults(reply: Result, head: string, scope: string) {
  return (
    reply?.head === head &&
    count(reply.skipped) &&
    count(reply.scanned) &&
    reply.scanned + reply.skipped <= 8192 &&
    typeof reply.truncated === "boolean" &&
    Array.isArray(reply.items) &&
    reply.items.length <= 100 &&
    (!reply.items.length || reply.scanned > 0) &&
    reply.items.every(
      (h) =>
        text(h?.path) &&
        !/[\\\0]/.test(h.path) &&
        !h.path.split("/").some((p) => !p || p === "." || p === "..") &&
        (!scope || h.path.startsWith(scope + "/")) &&
        (h.mode === "100644" || h.mode === "100755") &&
        count(h.line) &&
        h.line > 0 &&
        h.line <= 1048576 &&
        typeof h.before === "string" &&
        [...h.before].length <= 57 &&
        typeof h.after === "string" &&
        [...h.after].length <= 111,
    ) &&
    unique(reply.items.map((h) => `${h.path}:${h.line}`))
  );
}
export type Location = { line: number; query: string };
type Props = {
  api: Api;
  url: string;
  branch: string;
  head: string;
  directory: string;
  open: (file: { path: string; mode: string; oid: string; content: string; location: Location }) => void;
  refresh: () => void;
  close: () => void;
};

export default function CodeSearch({ api, url, branch, head, directory, open, close, refresh }: Props) {
  const { tr } = useLanguage();
  const dialog = useRef<HTMLDialogElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const pending = useRef<AbortController | null>(null);
  const [query, setQuery] = useState("");
  const [scope, setScope] = useState("");
  const [result, setResult] = useState<Result>();
  const [busy, setBusy] = useState(false);
  const [stale, setStale] = useState(false);
  const [error, setError] = useFeedback();
  useLayoutEffect(() => {
    const el = dialog.current!;
    const trigger = document.activeElement;
    el.showModal();
    input.current?.focus();
    return () => {
      pending.current?.abort();
      el.close();
      if (trigger instanceof HTMLElement && trigger.isConnected) trigger.focus({ preventScroll: true });
    };
  }, []);

  function reset() {
    pending.current?.abort();
    setBusy(false);
    setError("");
    setResult(undefined);
  }

  async function run(hit?: Hit) {
    if (stale || busy || !query.trim()) return;
    const controller = new AbortController();
    pending.current = controller;
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]);
    setBusy(true);
    setError("");
    try {
      if (hit) {
        const content = await readBlob(api, url, head, hit.path, signal);
        if (controller.signal.aborted) return;
        const line = content.split(/\r\n?|\n/, hit.line)[hit.line - 1];
        if (!line?.includes(query)) throw new ApiError("search_failed", 502);
        open({ path: hit.path, mode: hit.mode, oid: head, content, location: { line: hit.line, query } });
      } else {
        setResult(undefined);
        const reply = await api<Result>(
          url + "/search",
          {
            method: "POST",
            signal,
            body: JSON.stringify({ branch, expected_head: head, query, directory: scope }),
          },
          200,
        );
        signal.throwIfAborted();
        if (!validResults(reply, head, scope)) throw new ApiError("search_failed", 502);
        setResult(reply);
      }
    } catch (e) {
      if (controller.signal.aborted) return;
      if (e instanceof ApiError && e.status === 409) setStale(true);
      setError(asError(e));
    } finally {
      if (!controller.signal.aborted) setBusy(false);
    }
  }

  return (
    <dialog
      ref={dialog}
      aria-labelledby="search-title"
      onCancel={close}
      className="j-card m-auto max-h-[88dvh] w-[min(720px,94vw)] max-w-none overflow-hidden text-[var(--text)] shadow-2xl backdrop:bg-slate-950/50 backdrop:backdrop-blur-sm open:flex open:flex-col"
    >
      <header className="flex shrink-0 items-center gap-3 px-4 pt-2">
        <Icon name="search" />
        <h2 id="search-title" className="shrink-0 font-bold">
          {tr("codeSearch")}
        </h2>
        <code className="j-muted truncate text-xs" title={branch}>
          {branch}
        </code>
        <code className="j-chip">{head.slice(0, 8)}</code>
        <button className="ml-auto size-11 shrink-0" onClick={close} aria-label={tr("close")}>
          <Icon name="x" />
        </button>
      </header>
      <form
        className="shrink-0 space-y-2 px-4 py-3"
        role="search"
        onSubmit={(e) => {
          e.preventDefault();
          void run();
        }}
      >
        <div className="flex items-center gap-2">
          <input
            className="j-input min-h-11 font-mono text-sm"
            aria-label={tr("codeQuery")}
            placeholder={tr("codeQuery")}
            ref={input}
            autoComplete="off"
            spellCheck={false}
            value={query}
            maxLength={128}
            onChange={(e) => {
              reset();
              setQuery(e.target.value);
            }}
          />
          {stale ? (
            <button className="j-btn min-h-11" type="button" onClick={refresh}>
              {tr("refresh")}
            </button>
          ) : (
            <button className="j-btn j-btn-primary min-h-11" disabled={busy || !query.trim()}>
              {tr("search")}
            </button>
          )}
        </div>
        <div className="j-muted flex flex-wrap items-center justify-between gap-x-3 text-xs">
          <span>{tr("codeSearchHint")}</span>
          {directory && (
            <label className="flex min-h-11 min-w-0 items-center gap-2">
              <input
                type="checkbox"
                checked={!!scope}
                onChange={(e) => {
                  reset();
                  setScope(e.target.checked ? directory : "");
                }}
              />
              <span className="truncate" title={directory}>
                {tr("codeWithin", directory)}
              </span>
            </label>
          )}
        </div>
      </form>
      {error && (
        <p role="alert" className="px-4 pb-3 text-sm text-[var(--bad)]">
          {error}
        </p>
      )}
      <div role="status" className="shrink-0 px-4 text-sm">
        {busy ? (
          <p className="pb-3">{tr("loadingDetails")}</p>
        ) : (
          result && (
            <p className="pb-3">
              {result.items.length ? tr("codeMatches", result.items.length) : tr("noMatches")}{" "}
              <span className="j-muted">{tr("codeScanned", result.scanned, result.skipped)}</span>
            </p>
          )
        )}
        {result?.truncated && (
          <p className="mb-3 rounded-lg bg-[var(--warn-soft)] p-2 text-xs">{tr("codeTruncated")}</p>
        )}
      </div>
      {result && (
        <ul className="j-scrollbar overflow-y-auto overscroll-contain" aria-label={tr("codeSearch")}>
          {result.items.map((hit) => (
            <li key={hit.path + ":" + hit.line}>
              <button
                disabled={busy}
                onClick={() => void run(hit)}
                className="block w-full border-t border-[var(--line2)] px-4 py-3 text-left text-[13px] hover:bg-[var(--bg2)] focus-visible:outline-offset-[-3px]"
              >
                <span className="flex items-center gap-2 font-semibold">
                  <Icon name="file" size={15} />
                  <span className="break-all">{hit.path}</span>
                  <span className="j-chip ml-auto">{tr("codeLine", hit.line)}</span>
                </span>
                <code className="mt-1 block whitespace-pre-wrap break-all">
                  {hit.before}
                  <mark className="rounded-sm bg-[var(--warn-soft)] font-bold text-[var(--text)] underline decoration-[var(--warn)]">
                    {query}
                  </mark>
                  {hit.after}
                </code>
              </button>
            </li>
          ))}
        </ul>
      )}
    </dialog>
  );
}
