// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useEffect, useMemo, useRef, useState } from "react";
import { ApiError, asError, useFeedback, useLanguage } from "../i18n";
import { Icon } from "./Icon";
import type { Api, JobList, PullRequest } from "./JewelApp";
import { count, file, oid, slot, text, unique, uuid } from "./workflowTriggers";
import { Chip } from "./RunShared";

type Workflow = { path: string; matches: boolean; reason: string | null; jobs?: number; digest?: string };
type Check = { path: string; instance: string; state: string; attempts: number; job_id: string; run_id: string };
type Watch = {
  id: string;
  pr_id: string;
  source_branch: string;
  target_branch: string;
  digest: string;
  run_id: string;
  path: string;
  due: number | null;
  failures: number;
  outcome: string | null;
  source_oid: string | null;
  target_oid: string | null;
};
type Preview = {
  pr_id: string;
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
  pr: PullRequest;
  source: string;
  target: string;
  locked: boolean;
  refreshDiff: () => void;
};

const active = (job: Check) => job.state === "queued" || job.state === "running";
const digest = (value?: string) => typeof value === "string" && /^[a-f0-9]{64}$/.test(value);

type Branches = Pick<PullRequest, "id" | "source_branch" | "target_branch">;

function validWatch(value: Watch, pr: Branches) {
  if (value?.pr_id !== pr.id || value.source_branch !== pr.source_branch || value.target_branch !== pr.target_branch)
    return false;
  const { id, run_id, path, due, failures, outcome, source_oid, target_oid } = value;
  return (
    uuid(id) &&
    text(run_id) &&
    file(path) &&
    digest(value.digest) &&
    slot(due) &&
    count(failures) &&
    failures <= 5 &&
    ((source_oid === null && target_oid === null) || (oid(source_oid!) && oid(target_oid!))) &&
    (due === null
      ? ["changed", "ineligible", "limit_exceeded", "unavailable"].includes(outcome!)
      : outcome === null
        ? source_oid === null
        : source_oid !== null && ["filtered", "queued", "existing"].includes(outcome))
  );
}

function validPreview(v: Preview, pr: Branches, polling: boolean) {
  if (
    v?.pr_id !== pr.id ||
    !count(v.edit_revision) ||
    !oid(v.source_oid) ||
    !oid(v.target_oid) ||
    !["closed", "unlinked", "forbidden", "available", "select_run"].includes(v.dispatch) ||
    typeof v.discovery_pending !== "boolean" ||
    !Array.isArray(v.items) ||
    !Array.isArray(v.workflows)
  )
    return false;
  const manual = v.dispatch === "select_run";
  const agent = pr.source_branch.startsWith("agent/");
  if (manual ? agent || (v.watch !== null && !validWatch(v.watch!, pr)) : v.watch !== undefined) return false;
  if (v.dispatch === "available" && !agent) return false;
  if (manual && !polling) {
    if (
      !Array.isArray(v.runs) ||
      !v.runs.length ||
      v.runs.length > 50 ||
      !v.runs.every((r) => text(r?.id) && text(r.title) && text(r.state)) ||
      !unique(v.runs.map((r) => r.id))
    )
      return false;
  } else if (v.runs !== undefined) return false;
  if (polling || v.dispatch === "closed") {
    if (v.workflow_changed !== undefined || v.workflows.length) return false;
  } else if (
    typeof v.workflow_changed !== "boolean" ||
    v.workflows.length > 32 ||
    !v.workflows.every(
      (f) =>
        file(f?.path) &&
        (f.matches === true
          ? f.reason === null && digest(f.digest) && count(f.jobs!) && f.jobs! > 0 && f.jobs! <= 256
          : f.matches === false &&
            text(f.reason!) &&
            f.jobs === undefined &&
            (f.reason === "paths_mismatch" ? digest(f.digest) : f.digest === undefined)),
    ) ||
    !unique(v.workflows.map((f) => f.path))
  )
    return false;
  return (
    v.items.every(
      (j) =>
        uuid(j?.job_id) &&
        text(j.run_id) &&
        (!agent || `agent/${j.run_id}` === pr.source_branch) &&
        file(j.path) &&
        text(j.instance) &&
        count(j.attempts) &&
        ["queued", "running", "succeeded", "failed", "cancelled", "skipped"].includes(j.state),
    ) && unique(v.items.map((j) => j.job_id))
  );
}

type Batch = Pick<Preview, "pr_id" | "edit_revision" | "source_oid" | "target_oid"> & JobList & { workflow: string };

function matchesBatch(result: Batch, preview: Preview, definition: Workflow, run: string) {
  return (
    result?.pr_id === preview.pr_id &&
    result.edit_revision === preview.edit_revision &&
    result.source_oid === preview.source_oid &&
    result.target_oid === preview.target_oid &&
    result.workflow === definition.path &&
    Array.isArray(result.items) &&
    result.items.length === definition.jobs &&
    result.items.every(
      (j) =>
        uuid(j?.id) &&
        j.run_id === run &&
        text(j.job_key) &&
        j.workflow_name === definition.path &&
        j.trust_level === "presubmit" &&
        (j.state === "queued" || j.state === "skipped"),
    ) &&
    unique(result.items.map((j) => j.id)) &&
    unique(result.items.map((j) => j.job_key))
  );
}

function Instance({ name }: { name: string }) {
  const start = name.indexOf("[");
  if (start < 0 || !name.endsWith("]")) return name;
  // Reserved punctuation in values is percent-escaped in the instance key.
  let parameters: string[];
  try {
    parameters = name
      .slice(start + 1, -1)
      .split(",")
      .map(decodeURIComponent);
  } catch {
    return name;
  }
  return (
    <>
      {name.slice(0, start)}
      <span className="j-muted flex flex-wrap gap-x-2 text-xs font-normal leading-5">
        {parameters.map((pair) => (
          <span key={pair}>{pair}</span>
        ))}
      </span>
    </>
  );
}

// The parent remounts this card for every new revision pair. Refresh checks
// independently so a long-running job cannot discard a review draft.
export default function RepositoryChecks({ api, pr, source, target, locked, refreshDiff }: Props) {
  const { id, edit_revision: editRevision, source_branch, target_branch } = pr;
  const branches = useMemo(() => ({ id, source_branch, target_branch }), [id, source_branch, target_branch]);
  const { tr, term, diagnostic } = useLanguage();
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
      const data = await api<{ watch: Watch | null }>(
        `${url}/watch`,
        {
          signal: AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]),
        },
        200,
      );
      if (data?.watch !== null && !validWatch(data?.watch, branches)) throw new ApiError("Failed to fetch", 0);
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
        const result = await api<Preview>(
          current ? `${url}?results_only=true` : url,
          {
            signal: AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]),
          },
          200,
        );
        if (controller.signal.aborted) return;
        if (!validPreview(result, branches, !!current)) throw new ApiError("Failed to fetch", 0);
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
  }, [api, url, revision, pending, source, target, branches, editRevision]);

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
    const definition = preview.workflows.find((f) => f.path === path);
    if (!definition || (subscribe ? !run || watch || !definition.digest : !definition.matches)) return;
    reading.current?.abort();
    setPending(path);
    setNotice(null);
    try {
      const options = {
        method: "POST",
        body: JSON.stringify({
          path,
          source_oid: source,
          target_oid: target,
          run_id: run?.id,
          expected_revision: editRevision || undefined,
        }),
        signal: AbortSignal.timeout(30000),
      };
      if (subscribe) {
        const saved = await api<Watch>(`${url}/watch`, options, 201);
        if (
          !validWatch(saved, pr) ||
          saved.run_id !== run?.id ||
          saved.path !== path ||
          saved.digest !== definition.digest ||
          saved.due === null ||
          saved.outcome !== null ||
          saved.failures !== 0
        )
          setNotice("checksUnconfirmed");
      } else {
        const batch = await api<Batch>(url, options, 201);
        if (!matchesBatch(batch, preview, definition, run?.id ?? pr.source_branch.slice(6)))
          setNotice("checksUnconfirmed");
      }
    } catch (e) {
      if (e instanceof ApiError && e.status === 409) setNotice("checksConflict");
      else if (e instanceof ApiError && e.status === 403) setNotice("checksForbidden");
      else if (e instanceof ApiError && (e.status < 400 || e.status === 408 || e.status >= 500))
        setNotice("checksUnconfirmed");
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
      const result = await api<{ stopped: boolean; pr_id: string; watch_id: string }>(
        `${url}/watch/${encodeURIComponent(active.id)}/stop`,
        {
          method: "POST",
          signal: AbortSignal.timeout(15000),
        },
        200,
      );
      if (result?.stopped !== true || result.pr_id !== id || result.watch_id !== active.id)
        setNotice("checksUnconfirmed");
      setFallback(undefined);
    } catch (e) {
      setNotice(
        e instanceof ApiError && (e.status < 400 || e.status === 408 || e.status >= 500)
          ? "checksUnconfirmed"
          : asError(e),
      );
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
  if (!source && !watch && !notice && !error) return null;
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
                      <p className="j-muted whitespace-pre-wrap">{file?.reason && diagnostic(file.reason)}</p>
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
