// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useEffect, useRef, useState } from "react";
import { ApiError, asError, useFeedback, useLanguage } from "../i18n";
import { Icon } from "./Icon";
import type { Api } from "./JewelApp";
import { Chip } from "./RunShared";

type Workflow = { path: string; matches: boolean; reason: string | null };
type Check = { path: string; instance: string; state: string; attempts: number; job_id: string; run_id: string };
type Watch = {
  id: string;
  run_id: string;
  path: string;
  due: number | null;
  failures: number;
  outcome: string | null;
  source_oid: string | null;
  target_oid: string | null;
};
type Preview = {
  edit_revision: number;
  watch?: Watch | null;
  source_oid: string;
  target_oid: string;
  dispatch: "closed" | "unlinked" | "forbidden" | "available" | "select_run";
  runs?: { id: string; title: string; state: string }[];
  workflow_changed?: boolean;
  discovery_pending: boolean;
  workflows: Workflow[];
  items: Check[];
};
type Props = {
  api: Api;
  id: string;
  editRevision: number;
  source: string;
  target: string;
  locked: boolean;
  refreshDiff: () => void;
};

const active = (job: Check) => job.state === "queued" || job.state === "running";

function Instance({ name }: { name: string }) {
  const start = name.indexOf("[");
  if (start < 0 || !name.endsWith("]")) return name;
  // Reserved punctuation in values is percent-escaped in the instance key.
  const parameters = name.slice(start + 1, -1).split(",");
  return (
    <>
      {name.slice(0, start)}
      <span className="j-muted flex flex-wrap gap-x-2 text-xs font-normal leading-5">
        {parameters.map((pair) => (
          <span key={pair}>{decodeURIComponent(pair)}</span>
        ))}
      </span>
    </>
  );
}

// The parent remounts this card for every new revision pair. Refresh checks
// independently so a long-running job cannot discard a review draft.
export default function RepositoryChecks({ api, id, editRevision, source, target, locked, refreshDiff }: Props) {
  const { tr, term } = useLanguage();
  const url = `/api/v1/pull-requests/${encodeURIComponent(id)}/checks`;
  const [preview, setPreview] = useState<Preview>();
  const [error, setError] = useFeedback();
  const [notice, setNotice] = useFeedback();
  const [revision, refresh] = useState(0);
  const [pending, setPending] = useState("");
  const [selected, select] = useState("");
  const [watchPath, setWatchPath] = useState("");
  const [fallback, setFallback] = useState<Watch | null>();
  const manual = preview?.dispatch === "select_run";
  const run = manual ? preview.runs?.find((r) => r.id === selected) : undefined;
  const [loading, setLoading] = useState(true);
  const reading = useRef<AbortController | null>(null);
  const stale =
    preview &&
    (preview.source_oid !== source || preview.target_oid !== target || preview.edit_revision !== editRevision);
  const watch = preview ? preview.watch : fallback;

  useEffect(() => {
    if (pending) return;
    const controller = new AbortController();
    reading.current = controller;
    let timer: number | undefined;
    let current: Preview | undefined;
    async function readWatch() {
      const data = await api<{ watch: Watch | null }>(`${url}/watch`, {
        signal: AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]),
      });
      if (!controller.signal.aborted) {
        setFallback(data.watch);
        if (!source) setError(null);
      }
    }
    async function read() {
      try {
        if (!source || !target) {
          await readWatch();
          return;
        }
        const result = await api<Preview>(current ? `${url}?results_only=true` : url, {
          signal: AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]),
        });
        if (controller.signal.aborted) return;
        const same =
          result.source_oid === source && result.target_oid === target && result.edit_revision === editRevision;
        current =
          current && same && result.dispatch !== "closed"
            ? {
                ...current,
                items: result.items,
                dispatch: result.dispatch,
                watch: result.watch,
                discovery_pending: result.discovery_pending,
              }
            : result;
        if (current.dispatch !== "select_run") {
          delete current.runs;
          select("");
        }
        setPreview(current);
        setFallback(undefined);
        setError(null);
        const watching = current.watch?.due != null;
        const updating =
          current.discovery_pending ||
          current.items.some(active) ||
          (watching &&
            (!current.watch?.outcome ||
              current.watch.failures ||
              (current.watch.outcome === "queued" && !current.items.some((j) => j.path === current?.watch?.path))));
        if (same && (updating || watching))
          timer = window.setTimeout(read, document.hidden || !updating ? 15000 : 3000);
      } catch (e) {
        if (controller.signal.aborted) return;
        setPreview(undefined);
        setFallback(undefined);
        setError(asError(e));
        if (source && target && e instanceof ApiError && [404, 413, 422].includes(e.status)) {
          await readWatch().catch(() => {
            if (!controller.signal.aborted) setFallback(undefined);
          });
        }
      } finally {
        if (!controller.signal.aborted) setLoading(false);
      }
    }
    void read();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [api, url, revision, pending, source, target, editRevision]);

  async function start(path: string, subscribe = false) {
    if (
      pending ||
      loading ||
      locked ||
      stale ||
      !preview ||
      (preview.dispatch !== "available" && !run) ||
      preview.discovery_pending
    )
      return;
    reading.current?.abort();
    setPending(path);
    setNotice(null);
    try {
      await api(subscribe ? `${url}/watch` : url, {
        method: "POST",
        body: JSON.stringify({
          path,
          source_oid: source,
          target_oid: target,
          run_id: run?.id,
          expected_revision: editRevision || undefined,
        }),
        signal: AbortSignal.timeout(30000),
      });
    } catch (e) {
      if (e instanceof ApiError && e.status === 409) setNotice("checksConflict");
      else if (e instanceof ApiError && e.status === 403) setNotice("checksForbidden");
      else setNotice(asError(e));
    } finally {
      // A lost receipt can still represent a committed batch. Read it back
      // before offering another action; never replay a POST automatically.
      setLoading(true);
      setWatchPath("");
      setPending("");
    }
  }

  async function stop(active: Watch) {
    if (pending || locked || loading) return;
    reading.current?.abort();
    setPending(active.id);
    setNotice(null);
    try {
      await api(`${url}/watch/${encodeURIComponent(active.id)}/stop`, {
        method: "POST",
        signal: AbortSignal.timeout(15000),
      });
      setFallback(undefined);
    } catch (e) {
      setNotice(asError(e));
    } finally {
      setLoading(true);
      setPending("");
    }
  }

  const paths = new Map<string, Workflow | undefined>();
  const jobs = new Map<string, Check[]>();
  if (preview && !stale) {
    for (const file of preview.workflows) paths.set(file.path, file);
    for (const row of preview.items) {
      if (!paths.has(row.path)) paths.set(row.path, undefined);
      if (!jobs.has(row.path)) jobs.set(row.path, []);
      jobs.get(row.path)!.push(row);
    }
  }
  if (!source && !watch && !notice) return null;
  const canWatch =
    manual && !watch && !stale && preview.workflows.some((f) => f.matches || f.reason === "paths_mismatch");
  const canStart = manual && preview.workflows.some((f) => f.matches && !jobs.has(f.path));
  return (
    <section
      className="j-card j-repo-checks min-w-0 text-[13px] [overflow-wrap:anywhere]"
      aria-label={tr("repoChecks")}
    >
      <div className="j-card-head">
        <h2 className="flex items-center gap-2 text-sm font-semibold">
          <Icon name="play" size={17} />
          {tr("repoChecks")}
        </h2>
        <button
          className="j-btn j-btn-sm max-[821px]:min-h-11 max-[821px]:min-w-11"
          aria-label={tr("refresh")}
          title={tr("refresh")}
          disabled={loading || !!pending}
          onClick={() => {
            setLoading(true);
            setNotice(null);
            setWatchPath("");
            refresh((n) => n + 1);
          }}
        >
          <Icon name="rotate" size={15} />
        </button>
      </div>
      <div className="space-y-2 p-4" aria-busy={loading || !!pending}>
        {watch && (
          <div className="space-y-1 rounded-lg bg-[var(--bg2)] p-3 text-xs leading-5">
            <p className="font-semibold">{tr("prWatchActive", watch.run_id.slice(-8))}</p>
            <code>{watch.path}</code>
            {watch.due === null ? (
              <p className="text-[var(--warn)]">
                {tr(watch.outcome === "limit_exceeded" ? "prWatchLimit" : "prWatchPaused")}
              </p>
            ) : (
              <p className="j-muted">
                {tr(
                  watch.failures
                    ? "prWatchRetry"
                    : !watch.outcome
                      ? "discoveringChecks"
                      : watch.outcome === "filtered"
                        ? "checksPaths"
                        : "prWatchHint",
                )}
              </p>
            )}
            <button
              className="j-btn j-btn-sm max-[821px]:min-h-11"
              disabled={loading || locked || !!pending}
              onClick={() => void stop(watch)}
            >
              {tr("prWatchStop")}
            </button>
          </div>
        )}
        {error && (
          <p role="alert" className="text-[var(--bad)]">
            {error}
          </p>
        )}
        {stale ? (
          <>
            <p role="alert" className="text-[var(--warn)]">
              {tr("branchesChangedReviewTheDiffAndApprovals")}
            </p>
            <button className="j-btn j-diff-refresh" disabled={locked} onClick={refreshDiff}>
              {tr("refreshDiff")}
            </button>
          </>
        ) : preview ? (
          <>
            <p className="j-muted text-xs leading-5">{tr("checksAdvisory", source.slice(0, 8), target.slice(0, 8))}</p>
            {preview.workflow_changed && (
              <p className="rounded-lg bg-[var(--warn-soft)] p-2 text-xs leading-5 text-[var(--warn)]">
                {tr("checksChanged")}
              </p>
            )}
            {preview.dispatch === "unlinked" && <p className="j-muted">{tr("checksUnlinked")}</p>}
            {preview.dispatch === "forbidden" && <p className="j-muted">{tr("checksForbidden")}</p>}
            {canWatch && (
              <label className="block text-xs font-semibold">
                {tr("prWatchLabel")}
                <select
                  className="j-input mt-1 w-full min-w-0 truncate font-normal max-[821px]:min-h-11"
                  value={watchPath}
                  disabled={loading || locked || !!pending}
                  onChange={(e) => setWatchPath(e.target.value)}
                >
                  <option value="">{tr("prWatchOff")}</option>
                  {preview.workflows
                    .filter((f) => f.matches || f.reason === "paths_mismatch")
                    .map((f) => (
                      <option key={f.path} value={f.path}>
                        {f.path}
                      </option>
                    ))}
                </select>
              </label>
            )}
            {(canStart || (canWatch && watchPath)) && (
              <div className="space-y-1">
                <label className="block font-semibold">
                  {tr("checkRunLabel")}
                  <select
                    className="j-input mt-1 w-full min-w-0 truncate font-normal max-[821px]:min-h-11"
                    value={run?.id ?? ""}
                    disabled={!!pending || locked || loading}
                    onChange={(e) => select(e.target.value)}
                  >
                    <option value="">{tr("chooseCheckRun")}</option>
                    {preview.runs?.map((r) => (
                      <option key={r.id} value={r.id}>
                        {r.id.slice(-8)} · {r.title} · {term(r.state)}
                      </option>
                    ))}
                  </select>
                </label>
                <p className="j-muted text-xs leading-5">{tr("checkRunHint")}</p>
                {canWatch && watchPath && (
                  <>
                    <p className="j-muted text-xs leading-5">{tr("prWatchHint")}</p>
                    <button
                      className="j-btn j-btn-sm max-[821px]:min-h-11"
                      disabled={!run || locked || !!pending || loading}
                      onClick={() => void start(watchPath, true)}
                    >
                      {tr("prWatchStart")}
                    </button>
                  </>
                )}
              </div>
            )}
            {preview.discovery_pending && (
              <p role="status" className="flex items-center gap-2 text-xs text-[var(--brand)]">
                <Icon name="rotate" size={14} />
                {tr("discoveringChecks")}
              </p>
            )}
            {!paths.size && !preview.discovery_pending && (
              <p className="j-muted">{tr(preview.dispatch === "closed" ? "checksNoResults" : "checksEmpty")}</p>
            )}
            {Array.from(paths, ([path, file]) => {
              const rows = jobs.get(path);
              const split = path.lastIndexOf("/") + 1;
              return (
                <div key={path} className="j-divider border-t pt-3 pb-1">
                  <h3 className="font-mono text-xs leading-5">
                    <span className="j-muted">{path.slice(0, split)}</span>
                    <b>{path.slice(split)}</b>
                  </h3>
                  {rows ? (
                    <ul className="mt-1 max-h-72 overflow-y-auto">
                      {rows.map((job) => (
                        <li key={job.job_id}>
                          <a
                            title={job.instance}
                            className="flex min-h-11 items-center gap-2 rounded-lg px-1 py-1.5 hover:bg-[var(--bg2)] focus-visible:outline-offset-[-2px]"
                            href={`#/run/${encodeURIComponent(job.run_id)}?job=${encodeURIComponent(job.job_id)}`}
                          >
                            <span className="min-w-0 flex-1 font-semibold">
                              <Instance name={job.instance} />
                            </span>
                            <Chip value={job.state} pulse={active(job)} />
                            <span className="sr-only">{tr("logs")}</span>
                            <span className="text-[var(--brand)]">
                              <Icon name="terminal" size={16} />
                            </span>
                          </a>
                        </li>
                      ))}
                    </ul>
                  ) : file?.matches ? (
                    (preview.dispatch === "available" || manual) &&
                    !preview.discovery_pending && (
                      <button
                        className="j-btn j-btn-sm mt-2 text-[var(--brand)] max-[821px]:min-h-11"
                        disabled={!!pending || locked || loading || (manual && !run)}
                        onClick={() => void start(path)}
                      >
                        <Icon name="play" size={15} />
                        {tr(pending === path ? "loadingDetails" : "startCheck")}
                      </button>
                    )
                  ) : file?.reason === "event_mismatch" || file?.reason === "paths_mismatch" ? (
                    <p className="j-muted mt-1 text-xs">
                      {tr(file.reason === "event_mismatch" ? "checksEvent" : "checksPaths")}
                    </p>
                  ) : (
                    <details className="mt-1 text-xs">
                      <summary className="cursor-pointer py-2 text-[var(--warn)]">{tr("checksInvalid")}</summary>
                      <code className="j-muted whitespace-pre-wrap">{file?.reason}</code>
                    </details>
                  )}
                </div>
              );
            })}
          </>
        ) : loading ? (
          <p role="status">{tr("loadingDetails")}</p>
        ) : null}
        {!stale && notice && (
          <p role="alert" className="text-[var(--warn)]">
            {notice}
          </p>
        )}
      </div>
    </section>
  );
}
