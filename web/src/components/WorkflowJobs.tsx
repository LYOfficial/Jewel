// SPDX-License-Identifier: GPL-3.0-or-later
import { lazy, Suspense, useEffect, useRef, useState } from "react";
import { ApiError, type Message, type Translator, useFeedback, useLanguage } from "../i18n";
import { Icon } from "./Icon";
import type { Api, Job, JobHistory, JobList, JobPage, WorkflowPreview } from "./JewelApp";
import { PageBoundary } from "./PageBoundary";
import {
  count,
  matchesManual,
  matchesTrigger,
  validManual,
  validPushes,
  validSchedules,
  type PushPreview,
  type SchedulePreview,
} from "./workflowTriggers";
import { CardHead, Chip, Empty, IconBox, shortId, statusKind, StreamNotice } from "./RunShared";
import { subscribe, type ReplayState } from "./replay";
import { requestId } from "./requestId";
import ArtifactList, { type JobArtifact } from "./ArtifactList";
import { useResource } from "./useResource";
import JobLogView, { type JobLog } from "./JobLogView";

const RetryGroup = lazy(() => import("./RetryGroup"));
const JobAttempts = lazy(() => import("./JobAttempts"));
const CheckPreview = lazy(() => import("./CheckPreview"));

type WorkflowUsage = {
  running?: number;
  parallel_limit?: number;
  artifact_bytes?: number;
  artifact_limit_bytes?: number;
  workspace_limit_bytes?: number;
  workspace_per_slot_bytes?: number;
};
type ArtifactPage = { items: JobArtifact[]; workflow_usage?: WorkflowUsage };

function validWorkflowUsage(usage: WorkflowUsage) {
  if (!usage || typeof usage !== "object" || Array.isArray(usage)) return false;
  const { running, parallel_limit: parallel, artifact_bytes: bytes, artifact_limit_bytes: limit } = usage;
  const { workspace_limit_bytes: workspace, workspace_per_slot_bytes: perSlot } = usage;
  const mib = 2 ** 20;
  return (
    (parallel !== undefined || limit !== undefined) &&
    (parallel === undefined
      ? running === undefined
      : running !== undefined && count(running) && count(parallel) && parallel >= 1 && parallel <= 256) &&
    (workspace === undefined
      ? perSlot === undefined
      : parallel !== undefined &&
        count(workspace) &&
        workspace % mib === 0 &&
        perSlot !== undefined &&
        count(perSlot) &&
        perSlot >= mib &&
        perSlot <= 2 ** 31 &&
        perSlot === Math.floor(workspace / parallel)) &&
    (limit === undefined
      ? bytes === undefined
      : bytes !== undefined && count(bytes) && count(limit) && limit >= mib && limit <= 2 ** 40 && limit % mib === 0)
  );
}

function validArtifacts(list: ArtifactPage) {
  const seen = new Set<string>();
  return (
    Array.isArray(list?.items) &&
    (list.workflow_usage === undefined || validWorkflowUsage(list.workflow_usage)) &&
    list.items.every((item) => {
      if (typeof item?.digest !== "string" || !/^[a-f0-9]{64}$/.test(item.digest) || seen.has(item.digest))
        return false;
      seen.add(item.digest);
      return (
        Number.isSafeInteger(item.size) &&
        item.size > 0 &&
        item.size <= 2 ** 32 &&
        typeof item.media_type === "string" &&
        !!item.media_type.trim() &&
        item.media_type.length <= 255 &&
        [item.created_at, item.retention_until].every(
          (value) => typeof value === "string" && Number.isFinite(Date.parse(value)),
        )
      );
    })
  );
}

function JobArtifacts({ api, job, showUsage }: { api: Api; job: Job; showUsage: boolean }) {
  const { tr } = useLanguage();
  const [revision, reload] = useState(0);
  const { value, error } = useResource<ArtifactPage>(
    api,
    `/api/v1/jobs/${encodeURIComponent(job.id)}/artifacts`,
    `${job.state_version}:${revision}`,
    15000,
    validArtifacts,
  );
  const usage = showUsage ? value?.workflow_usage : undefined;
  function usageRow(kind: "parallel" | "artifacts", used?: number, limit?: number) {
    if (used === undefined || limit === undefined) return null;
    return (
      <p data-usage={kind}>
        {tr(kind === "parallel" ? "workflowConcurrency" : "workflowArtifactUsage", used, limit)}
        {used >= limit && <strong className="ml-2 text-[var(--warn)]">{tr("workflowLimitReached")}</strong>}
      </p>
    );
  }
  return (
    <section
      aria-label={tr("artifacts")}
      className="mt-2 rounded-lg border px-3 py-2 text-xs"
      style={{ borderColor: "var(--line2)" }}
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <b className="text-[var(--muted)]">{tr("artifacts")}</b>
        <button
          className="j-btn j-btn-sm max-[820px]:min-h-11 max-[820px]:min-w-11"
          disabled={!value && !error}
          onClick={() => reload((n) => n + 1)}
        >
          {tr(error ? "retry" : "refresh")}
        </button>
      </div>
      {usage && (
        <div data-workflow-usage role="status" className="mt-1 leading-5 tabular-nums [overflow-wrap:anywhere]">
          {usageRow("parallel", usage.running, usage.parallel_limit)}
          {usageRow("artifacts", usage.artifact_bytes, usage.artifact_limit_bytes)}
          {usage.workspace_limit_bytes !== undefined && usage.workspace_per_slot_bytes !== undefined && (
            <p data-usage="workspace">
              {tr("workflowWorkspaceBudget", usage.workspace_limit_bytes, usage.workspace_per_slot_bytes)}
            </p>
          )}
        </div>
      )}
      {error ? (
        <p role="alert" className="mt-1 break-words text-[var(--warn)]">
          {error}
        </p>
      ) : !value ? (
        <p role="status" className="j-muted mt-1">
          {tr("loadingDetails")}
        </p>
      ) : value.items.length ? (
        <ArtifactList
          key={`${job.id}:${job.state_version}`}
          api={api}
          job={job.id}
          version={job.state_version}
          items={value.items}
        />
      ) : (
        <p className="j-muted mt-1">{tr("noLinkedArtifacts")}</p>
      )}
    </section>
  );
}

// Repository check batches have a server-generated namespace. Display the
// workflow path and matrix instance, while keeping the exact job ID for logs.
export function jobInstance(key: string) {
  return key.replace(/^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}:/, "");
}
function jobMeta(job: Job, { tr, term }: Translator) {
  try {
    const needs = JSON.parse(job.needs) as string[];
    const matrix = JSON.parse(job.matrix) as Record<string, string>;
    const parts = [
      needs.length ? tr("dependsOn") + needs.map(jobInstance).join(tr("listSeparator")) : tr("noDependencies"),
    ];
    if (jobInstance(job.job_key) !== job.job_key) parts.unshift(job.workflow_name);
    if (job.merge_oid) parts.unshift(`${tr("mergeCommit")} ${job.merge_oid.slice(0, 8)}`);
    if (job.dispatch_oid) parts.unshift(`${tr("manualWorkflow")} · ${job.dispatch_oid.slice(0, 8)}`);
    if (job.run_oid) parts.unshift(`${tr("runBaseline")} · ${job.run_oid.slice(0, 8)}`);
    if (job.schedule_oid) parts.unshift(`${tr("scheduledVersion")} · ${job.schedule_oid.slice(0, 8)}`);
    if (job.push_oid) parts.unshift(`${tr("pushVersion")} · ${job.push_branch} · ${job.push_oid.slice(0, 8)}`);
    if (job.check_pr_id) parts.unshift(`${tr("repoChecks")} · ${shortId(job.check_source_oid ?? "")}`);
    const values = Object.entries(matrix).map(([key, value]) => key + "=" + value);
    if (values.length) parts.push(values.join(" · "));
    parts.push(term(job.trust_level));
    return parts.join(" · ");
  } catch {
    return term(job.trust_level);
  }
}

function WorkflowSchedules({ api, run }: { api: Api; run: string }) {
  const { tr, time, diagnostic } = useLanguage();
  const [open, setOpen] = useState(false);
  const [version, reload] = useState(0);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useFeedback();
  const url = `/api/v1/runs/${encodeURIComponent(run)}/schedules`;
  const read = useResource<SchedulePreview>(api, open ? url : undefined, version, 15000);
  const value = read.value && validSchedules(read.value, run) ? read.value : undefined;
  const readError = "value" in read && !value ? tr("couldNotLoadDataTryAgain") : read.error;
  const date = (n: number) => time(new Date(n * 1000).toISOString());
  const button = "j-btn j-btn-sm max-[820px]:min-h-11";
  const next = value?.schedules.reduce((n, s) => Math.min(n, s.due ?? Infinity), Infinity);
  useEffect(() => {
    if (!next || !Number.isFinite(next) || busy) return;
    const id = window.setTimeout(
      () => reload((v) => v + 1),
      Math.min(86400000, Math.max(10000, next * 1000 - Date.now() + 3000)),
    );
    return () => window.clearTimeout(id);
  }, [next, busy, version]);
  async function change(path: string, id?: string) {
    if (!value || busy || !window.confirm(tr(id ? "confirmStopSchedule" : "confirmSchedule", path))) return;
    setBusy(true);
    setError(null);
    try {
      const signal = AbortSignal.timeout(30000);
      const result = await api<{ stopped?: boolean }>(id ? `${url}/${encodeURIComponent(id)}/stop` : url, {
        method: "POST",
        body: id ? undefined : JSON.stringify({ branch: value.branch, revision: value.revision, path }),
        signal,
      });
      signal.throwIfAborted();
      if (id ? result?.stopped !== true : !matchesTrigger(result, run, value, path)) throw new Error();
    } catch (e) {
      setError(
        e instanceof ApiError && e.status === 409
          ? "scheduleConflict"
          : e instanceof ApiError && e.status === 403
            ? "checksForbidden"
            : "scheduleUnconfirmed",
      );
    } finally {
      setBusy(false);
      reload((v) => v + 1);
    }
  }
  return (
    <section className="j-schedules j-divider border-b px-[18px] py-2 text-[13px] [overflow-wrap:anywhere]">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <button
          className={button}
          aria-expanded={open}
          disabled={busy}
          onClick={() => {
            setOpen(!open);
            reload((v) => v + 1);
            setError(null);
          }}
        >
          <Icon name="clock" size={15} />
          {tr("scheduleWorkflows")}
        </button>
        {open && (
          <button
            className={`${button} max-[820px]:min-w-11`}
            aria-label={tr("refresh")}
            disabled={busy || (!value && !readError)}
            onClick={() => {
              reload((v) => v + 1);
              setError(null);
            }}
          >
            <Icon name="rotate" size={15} />
          </button>
        )}
      </div>
      {open && (
        <div className="space-y-2 py-2" aria-busy={busy}>
          {(error || readError) && (
            <p role="alert" className="text-[var(--warn)]">
              {error || readError}
            </p>
          )}
          {!value && !readError && <p role="status">{tr("loadingDetails")}</p>}
          {value && (
            <>
              <p className="j-muted text-xs leading-5">
                {tr("scheduleHint")}{" "}
                {value.unavailable ? (
                  tr("workflowNoBranch")
                ) : (
                  <code>
                    {value.branch} · {value.revision}
                  </code>
                )}
              </p>
              {value.schedules.map((s) => (
                <div key={s.id} className="j-divider flex flex-wrap items-center justify-between gap-2 border-t pt-2">
                  <div className="min-w-0">
                    <code>
                      {s.path} · {s.cron} UTC
                    </code>
                    <p role="status">{s.due ? tr("scheduleNext", date(s.due)) : tr("schedulePaused")}</p>
                    {s.last_at && s.due && (
                      <p className="j-muted text-xs">
                        {date(s.last_at)} · {s.outcome === "busy" ? tr("scheduleBusy") : tr("scheduleQueued")}
                      </p>
                    )}
                  </div>
                  <button className={button} disabled={busy} onClick={() => change(s.path, s.id)}>
                    {tr("remove")}
                  </button>
                </div>
              ))}
              {!value.unavailable && !value.items.length && !value.schedules.length && <p>{tr("noSchedules")}</p>}
              {value.items
                .filter((f) => !value.schedules.some((s) => s.path === f.path))
                .map((f) => (
                  <div
                    key={f.path}
                    className="j-divider flex flex-wrap items-center justify-between gap-2 border-t pt-2"
                  >
                    <code className="min-w-0">
                      {f.path}
                      {f.cron && ` · ${f.cron} UTC`}
                    </code>
                    {f.reason ? (
                      <span className="text-[var(--warn)]">{diagnostic(f.reason)}</span>
                    ) : (
                      <button className={button} disabled={busy} onClick={() => change(f.path)}>
                        {tr("enableSchedule", f.jobs!)}
                      </button>
                    )}
                  </div>
                ))}
            </>
          )}
        </div>
      )}
    </section>
  );
}

const pushOutcomes = new Map<string, Message>([
  ["queued", "scheduleQueued"],
  ["filtered", "pushFiltered"],
  ["unavailable", "pushUnavailable"],
  ["unconfirmed", "pushNotVerified"],
  ["limit_exceeded", "pushLimit"],
]);

function PushWorkflows({ api, run }: { api: Api; run: string }) {
  const { tr, diagnostic } = useLanguage();
  const [open, setOpen] = useState(false);
  const [version, reload] = useState(0);
  const [busy, setBusy] = useState(false);
  const [watch, setWatch] = useState("");
  const [error, setError] = useFeedback();
  const url = `/api/v1/runs/${encodeURIComponent(run)}/pushes`;
  const read = useResource<PushPreview>(api, open ? url : undefined, version, 15000);
  const value = read.value && validPushes(read.value, run) ? read.value : undefined;
  const readError = "value" in read && !value ? tr("couldNotLoadDataTryAgain") : read.error;
  const button = "j-btn j-btn-sm max-[820px]:min-h-11";
  function refresh() {
    setError(null);
    reload((v) => v + 1);
  }
  async function change(path: string, branch: string, id?: string) {
    if (!value || busy || !window.confirm(tr(id ? "confirmStopPush" : "confirmPush", branch, path))) return;
    setBusy(true);
    setError(null);
    try {
      const signal = AbortSignal.timeout(30000);
      const result = await api<{ stopped?: boolean }>(id ? `${url}/${encodeURIComponent(id)}/stop` : url, {
        method: "POST",
        body: id ? undefined : JSON.stringify({ branch: value.branch, revision: value.revision, path, watch: branch }),
        signal,
      });
      signal.throwIfAborted();
      if (id ? result?.stopped !== true : !matchesTrigger(result, run, value, path, branch)) throw new Error();
    } catch (e) {
      const status = e instanceof ApiError ? e.status : 0;
      setError(
        status === 409
          ? "pushConflict"
          : status === 403
            ? "checksForbidden"
            : status === 400
              ? "pushInvalid"
              : "pushUnconfirmed",
      );
    } finally {
      setBusy(false);
      reload((v) => v + 1);
    }
  }
  return (
    <section className="j-pushes j-divider border-b px-[18px] py-2 text-[13px] [overflow-wrap:anywhere]">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <button
          className={button}
          aria-expanded={open}
          disabled={busy}
          onClick={() => {
            setOpen(!open);
            refresh();
          }}
        >
          <Icon name="branch" size={15} />
          {tr("pushWorkflows")}
        </button>
        {open && (
          <button
            className={`${button} max-[820px]:min-w-11`}
            aria-label={tr("refresh")}
            disabled={busy || (!value && !readError)}
            onClick={refresh}
          >
            <Icon name="rotate" size={15} />
          </button>
        )}
      </div>
      {open && (
        <div className="space-y-2 py-2" aria-busy={busy}>
          {(error || readError) && (
            <p role="alert" className="text-[var(--warn)]">
              {error || readError}
            </p>
          )}
          {!value && !readError && <p role="status">{tr("loadingDetails")}</p>}
          {value && (
            <>
              <p className="j-muted text-xs leading-5">
                {tr("pushHint")}{" "}
                {value.unavailable ? (
                  tr("workflowNoBranch")
                ) : (
                  <code>
                    {value.branch} · {value.revision}
                  </code>
                )}
              </p>
              {value.grants.map((s) => (
                <div key={s.id} className="j-divider flex flex-wrap items-center justify-between gap-2 border-t pt-2">
                  <div className="min-w-0">
                    <code>
                      {s.watch} · {s.path}
                    </code>
                    <div role="status" className="j-muted text-xs leading-5">
                      {s.pending > 0 && (
                        <p>
                          {tr("pushPending", s.pending)}
                          {s.unconfirmed > 0 && ` · ${tr("pushConfirming", s.unconfirmed)}`}
                          {s.retrying > 0 && ` · ${tr("pushRetrying", s.retrying)}`}
                        </p>
                      )}
                      {(s.outcome || !s.pending) && (
                        <p
                          className={
                            s.outcome === "unconfirmed" || s.outcome === "limit_exceeded"
                              ? "text-[var(--warn)]"
                              : undefined
                          }
                        >
                          {s.last_oid && `${s.last_oid.slice(0, 8)} · `}
                          {tr(s.paused ? "pushPaused" : (pushOutcomes.get(s.outcome ?? "") ?? "pushWaiting"))}
                        </p>
                      )}
                    </div>
                  </div>
                  <button className={button} disabled={busy} onClick={() => change(s.path, s.watch, s.id)}>
                    {tr("remove")}
                  </button>
                </div>
              ))}
              {!value.unavailable && !value.items.length && <p>{tr("noPushWorkflows")}</p>}
              {value.items.some((f) => f.jobs) && (
                <label className="block">
                  {tr("watchBranch")}
                  <input
                    className="j-input mt-1 w-full min-w-0 font-mono"
                    value={watch}
                    maxLength={255}
                    autoCapitalize="none"
                    spellCheck={false}
                    placeholder="feature/login"
                    disabled={busy}
                    onChange={(e) => {
                      setWatch(e.target.value);
                      setError(null);
                    }}
                  />
                </label>
              )}
              {value.items.map((f) => (
                <div key={f.path} className="j-divider flex flex-wrap items-center justify-between gap-2 border-t pt-2">
                  <code className="min-w-0">{f.path}</code>
                  {f.reason ? (
                    <span className="text-[var(--warn)]">{diagnostic(f.reason)}</span>
                  ) : (
                    <button
                      className={button}
                      disabled={
                        busy ||
                        !watch.trim() ||
                        watch === value.branch ||
                        watch === "main" ||
                        value.grants.some((s) => s.watch === watch && s.path === f.path)
                      }
                      onClick={() => change(f.path, watch)}
                    >
                      {tr("enablePush", f.jobs!)}
                    </button>
                  )}
                </div>
              ))}
            </>
          )}
        </div>
      )}
    </section>
  );
}

function ManualWorkflows({ api, run, refresh }: { api: Api; run: string; refresh: () => Promise<void> }) {
  const { tr, diagnostic } = useLanguage();
  const [open, setOpen] = useState(false);
  const [version, reload] = useState(0);
  const [busy, setBusy] = useState(false);
  const [retry, setRetry] = useState<{ path: string; body: string }>();
  const [error, setError] = useFeedback();
  const [receipt, setReceipt] = useState<{ path: string; count: number }>();
  const url = `/api/v1/runs/${encodeURIComponent(run)}/workflows`;
  const {
    value,
    error: readError,
    status,
  } = useResource<WorkflowPreview>(api, open ? url : undefined, version, 15000, validManual);
  async function launch(path: string) {
    if (!value || busy || (retry && retry.path !== path)) return;
    const body =
      retry?.body ?? JSON.stringify({ branch: value.branch, revision: value.revision, path, request_id: requestId() });
    setBusy(true);
    setError(null);
    setReceipt(undefined);
    try {
      const signal = AbortSignal.timeout(30000);
      const result = await api<JobList & { workflow: string }>(url, { method: "POST", body, signal });
      signal.throwIfAborted();
      if (!matchesManual(result, run, value, path)) throw new Error();
      setReceipt({ path, count: result.items.length });
      setRetry(undefined);
      void refresh();
    } catch (e) {
      if (!retry && e instanceof ApiError && [400, 403, 404, 409, 413, 422].includes(e.status)) {
        if (e.status === 409 || e.status === 404) {
          setError("workflowChanged");
          reload((v) => v + 1);
        } else setError(e.status === 403 ? "checksForbidden" : e);
      } else {
        setRetry({ path, body });
        setError("workflowUncertain");
      }
    } finally {
      setBusy(false);
    }
  }
  return (
    <section className="j-manual-workflow j-divider border-b px-[18px] py-2 text-[13px] [overflow-wrap:anywhere]">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <button
          className="j-btn j-btn-sm max-[820px]:min-h-11"
          aria-expanded={open}
          disabled={busy || !!retry}
          onClick={() => {
            setOpen(!open);
            reload((v) => v + 1);
            setReceipt(undefined);
            setError(null);
          }}
        >
          <Icon name="play" size={15} />
          {tr("manualWorkflow")}
        </button>
        {open && (
          <button
            aria-label={tr("refresh")}
            className="j-btn j-btn-sm max-[820px]:min-h-11 max-[820px]:min-w-11"
            disabled={busy || !!retry || (!value && !readError)}
            onClick={() => {
              reload((v) => v + 1);
              setError(null);
              setReceipt(undefined);
            }}
          >
            <Icon name="rotate" size={15} />
          </button>
        )}
      </div>
      {open && (
        <div className="space-y-2 py-2" aria-busy={busy}>
          {error && (
            <p role="alert" className="text-[var(--warn)]">
              {error}
            </p>
          )}
          {receipt && (
            <p role="status" className="text-[var(--good)]">
              {tr("workflowAccepted", receipt.path, receipt.count)}
            </p>
          )}
          {readError ? (
            <p role="alert">
              {status === 403 ? tr("checksForbidden") : status === 404 ? tr("workflowNoBranch") : readError}
            </p>
          ) : !value ? (
            <p role="status">{tr("loadingDetails")}</p>
          ) : (
            <>
              <p className="j-muted text-xs leading-5">
                {tr("manualWorkflowHint")}{" "}
                <code>
                  {value.branch} · {value.revision}
                </code>
              </p>
              {!value.items.length && <p>{tr("noManualWorkflows")}</p>}
              {value.items.map((f) => (
                <div key={f.path} className="j-divider flex flex-wrap items-center justify-between gap-2 border-t pt-2">
                  <code className="min-w-0 text-xs">{f.path}</code>
                  {f.reason ? (
                    <details className="min-w-0">
                      <summary className="cursor-pointer text-[var(--warn)]">{tr("checksInvalid")}</summary>
                      {diagnostic(f.reason)}
                    </details>
                  ) : (
                    <button
                      className="j-btn j-btn-sm max-[820px]:min-h-11"
                      disabled={busy || (!!retry && retry.path !== f.path)}
                      onClick={() => void launch(f.path)}
                    >
                      {retry?.path === f.path ? tr("retry") : tr("runWorkflowJobs", f.jobs ?? 0)}
                    </button>
                  )}
                </div>
              ))}
            </>
          )}
        </div>
      )}
    </section>
  );
}

function GrantReceipt({
  api,
  run,
  receipt,
  discovery,
  refresh,
}: {
  api: Api;
  run: string;
  receipt: NonNullable<JobPage["workflow_grant"]>;
  discovery?: string;
  refresh: () => void;
}) {
  const { tr } = useLanguage();
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  const { branch, path, revision, revoked, attached } = receipt;
  const unused = !!discovery && discovery !== "pending" && !attached;
  async function revoke() {
    if (busy || !window.confirm(tr("grantRevokeConfirm", path))) return;
    setBusy(true);
    setFailed(false);
    try {
      const signal = AbortSignal.timeout(15000);
      const result = await api<{ revoked: boolean }>(`/api/v1/runs/${encodeURIComponent(run)}/workflow-grant/revoke`, {
        method: "POST",
        body: JSON.stringify({ branch, revision, path }),
        signal,
      });
      signal.throwIfAborted();
      if (result?.revoked !== true) throw new Error();
    } catch {
      setFailed(true);
    } finally {
      setBusy(false);
      refresh();
    }
  }
  return (
    <section
      aria-label={tr("grantTitle")}
      className="j-divider flex flex-wrap items-center justify-between gap-2 border-t px-[18px] py-3 text-[13px] [overflow-wrap:anywhere]"
    >
      <div className="min-w-0">
        <strong>
          {tr("grantTitle")} · {revoked ? tr("grantRevoked") : unused ? tr("grantUnused") : tr("hasAccess")}
        </strong>
        <code className="j-muted block text-xs">
          {path} · {branch} @ {revision.slice(0, 10)}
        </code>
      </div>
      {!revoked && !unused && (
        <button
          className="j-btn j-btn-sm j-btn-danger max-[820px]:min-h-11"
          disabled={busy}
          onClick={() => void revoke()}
        >
          {tr("grantRevoke")}
        </button>
      )}
      {failed && !revoked && <p role="alert">{tr("jobUnconfirmed")}</p>}
    </section>
  );
}

function JobControls({ job, api, refresh }: { job: Job; api: Api; refresh: () => Promise<void> }) {
  const { tr } = useLanguage();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useFeedback();
  const [receipt, setReceipt] = useState<Pick<Job, "state_version" | "state"> & { count?: number }>();
  const [preview, setPreview] = useState<number>();
  const cancel = job.state === "queued" || job.state === "running";
  const retry = job.state === "failed" || job.state === "cancelled";
  const required = job.workflow_name === "Jewel required" && job.job_key === `required-${job.id}`;
  const expired = job.workflow_deadline !== null && job.workflow_deadline * 1000 <= Date.now();
  const pending = receipt && receipt.state_version > job.state_version;
  const grouped = retry && job.grouped && !required && !expired && job.attempts < job.max_attempts;
  const reviewing = grouped && preview === job.state_version;
  async function act() {
    if (busy || pending || !Number.isSafeInteger(job.state_version)) return;
    if (cancel && !window.confirm(tr("confirmCancelJob", jobInstance(job.job_key)))) return;
    setBusy(true);
    setError(null);
    setReceipt(undefined);
    try {
      const result = await api<Job>(
        `/api/v1/jobs/${encodeURIComponent(job.id)}/${cancel ? "cancel" : "retry"}`,
        {
          method: "POST",
          body: JSON.stringify({ expected_version: job.state_version }),
          signal: AbortSignal.timeout(30000),
        },
        200,
      );
      if (
        result.id !== job.id ||
        result.run_id !== job.run_id ||
        result.job_key !== job.job_key ||
        result.workflow_name !== job.workflow_name ||
        result.trust_level !== job.trust_level ||
        result.timeout_minutes !== job.timeout_minutes ||
        result.created_at !== job.created_at ||
        result.matrix !== job.matrix ||
        result.needs !== job.needs ||
        result.runner_server_id !== job.runner_server_id ||
        (result.scheduled_at ?? null) !== (job.scheduled_at ?? null) ||
        result.state !== (cancel ? "cancelled" : "queued") ||
        !Number.isSafeInteger(result.state_version) ||
        result.state_version !== job.state_version + 1 ||
        result.attempts !== job.attempts ||
        result.max_attempts !== job.max_attempts ||
        (job.workflow_deadline !== null && result.workflow_deadline !== job.workflow_deadline) ||
        (["dispatch_oid", "merge_oid", "run_oid", "schedule_oid", "push_oid", "push_branch"] as const).some(
          (pin) => (result[pin] ?? null) !== (job[pin] ?? null),
        )
      )
        throw new Error();
      setReceipt({ state: result.state, state_version: result.state_version });
    } catch (e) {
      setError(
        e instanceof ApiError && e.status === 409
          ? "jobChanged"
          : e instanceof ApiError && e.status === 403
            ? "checksForbidden"
            : "jobUnconfirmed",
      );
    } finally {
      setBusy(false);
      void refresh();
    }
  }
  if (!cancel && !retry && !error) return null;
  return (
    <div className="mt-2 flex flex-wrap items-center gap-2 text-xs" aria-busy={busy}>
      {retry && required ? (
        <span className="j-muted">{tr("requiredJobRetry")}</span>
      ) : retry && job.attempts >= job.max_attempts ? (
        <span className="j-muted">{tr("attemptsExhausted")}</span>
      ) : (cancel || retry) &&
        !expired &&
        job.error !== "job has no commands" &&
        Number.isSafeInteger(job.state_version) ? (
        <button
          className={`j-btn j-btn-sm max-[820px]:min-h-11 ${cancel ? "j-btn-danger" : ""}`}
          disabled={busy || pending || reviewing}
          onClick={() => void act()}
        >
          <Icon name={cancel ? "x" : "rotate"} size={14} />
          {tr(cancel ? "cancelJob" : "retryJob")}
        </button>
      ) : null}
      {reviewing ? (
        <Suspense fallback={<span>{tr("working")}</span>}>
          <RetryGroup
            api={api}
            job={job}
            busy={busy}
            setBusy={setBusy}
            close={() => setPreview(undefined)}
            finish={(result) => {
              setPreview(undefined);
              if (typeof result === "string") setError(result);
              else setReceipt({ ...result, state: "queued" });
              void refresh();
            }}
          />
        </Suspense>
      ) : grouped ? (
        <button
          className="j-btn j-btn-sm max-[820px]:min-h-11"
          disabled={busy || pending}
          onClick={() => {
            setError(null);
            setReceipt(undefined);
            setPreview(job.state_version);
          }}
        >
          {tr("retryGroup")}
        </button>
      ) : null}
      {error && (
        <span role="alert" className="text-[var(--warn)]">
          {error}
        </span>
      )}
      {receipt && receipt.state_version >= job.state_version && (
        <span role="status" className="j-muted">
          {receipt.count
            ? tr("groupRequeued", receipt.count)
            : tr(receipt.state === "queued" ? "jobRequeued" : "jobCancelled")}
        </span>
      )}
    </div>
  );
}

// Mount one reader per expanded job. Closing or switching jobs discards both
// the buffer and any pending updates from the previous subscription.
function JobOutput({ api, job, admin, human, showHistory }: {
  api: Api;
  job: Job;
  admin: boolean;
  human: boolean;
  showHistory: boolean;
}) {
  const { tr } = useLanguage();
  const [logs, setLogs] = useState<JobLog[]>([]);
  const [stream, setStream] = useState<ReplayState>();
  const showUsage = admin && human && showHistory;
  useEffect(() => {
    const expired = (row: JobLog) => row.stream === "expired" && row.content === "" && row.attempt == null;
    return subscribe<JobLog>(
      `/api/v1/jobs/${encodeURIComponent(job.id)}/logs/stream`,
      -1,
      (rows) => {
        const boundary = rows.findLastIndex(expired);
        setLogs((current) => (boundary < 0 ? current.concat(rows) : rows.slice(boundary)));
      },
      (state) => {
        if (state === "stopped") setLogs([]);
        setStream(state);
      },
      expired,
      (row) =>
        row.job_id === job.id &&
        typeof row.created_at === "string" &&
        !!row.created_at &&
        typeof row.content === "string" &&
        (expired(row) ||
          (["stdout", "stderr", "system"].includes(row.stream) &&
            (row.attempt == null || (Number.isSafeInteger(row.attempt) && row.attempt > 0)))),
    );
  }, [job.id]);
  return (
    <>
      {admin && showHistory && stream !== "stopped" && (
        <PageBoundary inline>
          <JobAttempts key={`${job.run_id}:${job.state_version}:${job.attempts}`} api={api} job={job} />
        </PageBoundary>
      )}
      {human && showHistory && stream !== "stopped" && !job.trusted && job.trust_level === "presubmit" &&
        job.state === "succeeded" && job.attempts > 0 && job.runner_server_id && job.check_pr_id &&
        job.check_source_oid && job.check_target_oid && (
          <PageBoundary inline>
            <CheckPreview
              key={JSON.stringify([job.id, job.run_id, job.state_version, job.attempts, job.check_pr_id,
                job.check_source_oid, job.check_target_oid, logs[0]?.stream === "expired" ? logs[0].sequence : null])}
              api={api}
              job={job}
            />
          </PageBoundary>
        )}
      <StreamNotice state={stream} />
      {logs.length ? (
        // Only a retention boundary changes the first sequence within a job.
        <JobLogView key={logs[0].sequence} logs={logs} />
      ) : stream === "live" ? (
        <p className="j-muted py-3 text-xs">{tr("noLogSegmentsYet")}</p>
      ) : null}
      {stream !== "stopped" && <JobArtifacts key={String(showUsage)} api={api} job={job} showUsage={showUsage} />}
    </>
  );
}

export default function WorkflowJobs({
  history,
  api,
  refresh,
  initial,
  run,
  admin,
  human,
  trustedReady,
  canLaunch,
}: {
  history: JobHistory;
  api: Api;
  refresh: () => Promise<void>;
  initial: string;
  run: string;
  admin: boolean;
  human: boolean;
  trustedReady: boolean;
  canLaunch: boolean;
}) {
  const { tr, term, time, diagnostic } = useLanguage();
  const { page, query, go, failed, retry, reading } = history;
  const discovery = page?.post_merge_discovery;
  const jobs = page?.items ?? [];
  const total = Object.values(page?.counts ?? {}).reduce((sum, n) => sum + n, 0);
  const active = query.level ?? "";
  const categories = ["presubmit", "postsubmit", "periodic"]
    .map((level) => ({
      level,
      count: page?.counts[level] ?? 0,
    }))
    .filter(({ count, level }) => count || active === level);
  const [selected, setSelected] = useState<string | null>(null);
  const pendingAnchor = useRef(initial);
  const anchor = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (!page || !pendingAnchor.current) return;
    if (page.items.some((job) => job.id === pendingAnchor.current)) setSelected(pendingAnchor.current);
    pendingAnchor.current = "";
    anchor.current?.scrollIntoView({ block: "center" });
  }, [page]);
  const viewed = jobs.find((job) => job.id === selected);
  useEffect(() => {
    reading.current = viewed && page ? { query, first: page.items[0].id } : undefined;
    if (selected && !viewed) setSelected(null);
  }, [selected, viewed, query, page, reading]);
  return (
    <div className="j-card mb-4">
      <CardHead icon="play" title={tr("workflowJobs")} link={total ? String(total) : undefined} />
      {admin && page?.workflow_grant && (
        <GrantReceipt api={api} run={run} receipt={page.workflow_grant} discovery={discovery} refresh={retry} />
      )}
      {admin && !trustedReady && jobs.some((j) => j.trusted && j.state === "queued") && (
        <p role="status" className="j-muted px-[18px] py-3 text-sm">
          {tr("grantWaiting")}
        </p>
      )}
      {canLaunch && <ManualWorkflows api={api} run={run} refresh={refresh} />}
      {admin && <WorkflowSchedules api={api} run={run} />}
      {admin && <PushWorkflows api={api} run={run} />}
      {failed ? (
        <p role="alert" className="flex items-center justify-between gap-2 p-4 text-sm">
          {tr("couldNotLoadDataTryAgain")}
          <button className="j-btn j-btn-sm max-[820px]:min-h-11" onClick={retry}>
            {tr("retry")}
          </button>
        </p>
      ) : (
        !page && (
          <p role="status" className="j-muted p-4 text-sm">
            {tr("loadingDetails")}
          </p>
        )
      )}
      {page && (categories.length > 1 || active) && (
        <div className="j-group-filter flex-wrap" role="group" aria-label={tr("workflowJobs")}>
          {[{ level: "", count: total }, ...categories].map(({ level, count }) => (
            <button
              key={level}
              className="min-w-fit px-2"
              aria-pressed={active === level}
              onClick={() => {
                if (active !== level) go(level ? { level } : {});
              }}
            >
              {level ? term(level) : tr("all")} <span className="ml-1 tabular-nums">{count}</span>
            </button>
          ))}
        </div>
      )}
      {discovery && discovery !== "matched" && (
        <p role="status" className="px-[18px] py-3 text-[13px] text-[var(--muted)]">
          {discovery === "pending"
            ? tr("discoveringChecks")
            : discovery === "no_match"
              ? tr("noPostMergeChecks")
              : discovery === "invalid_definition"
                ? tr("invalidPostMergeChecks")
                : tr("postMergeChecksFailed")}
        </p>
      )}
      {page?.missing && (
        <p role="status" className="p-4 text-sm">
          {tr("inboxExpired")}
        </p>
      )}
      {page && (page.newer || page.older || page.missing) && (
        <nav
          aria-label={tr("jobHistory")}
          className="flex flex-wrap items-center justify-between gap-2 px-[18px] py-2 text-xs"
        >
          <button
            className="j-btn j-btn-sm max-[820px]:min-h-11"
            disabled={!page.newer || !jobs.length}
            onClick={() => go({ ...(active ? { level: active } : {}), after: jobs[0].id })}
          >
            {tr("newerJobs")}
          </button>
          <button
            className="j-btn j-btn-sm max-[820px]:min-h-11"
            disabled={!page.newer && !page.missing && !query.after && !query.focus && !query.before}
            onClick={() => go(active ? { level: active } : {})}
          >
            {tr("latestJobs")}
          </button>
          <button
            className="j-btn j-btn-sm max-[820px]:min-h-11"
            disabled={!page.older || !jobs.length}
            onClick={() => go({ ...(active ? { level: active } : {}), before: jobs.at(-1)!.id })}
          >
            {tr("olderJobs")}
          </button>
        </nav>
      )}
      {page && (
        <div className="divide-y" style={{ borderColor: "var(--line2)" }}>
          {jobs.length ? (
            jobs.map((job) => (
              <div className="px-[18px] py-3" style={{ borderColor: "var(--line2)" }} key={job.id}>
                <button
                  ref={job.id === initial ? anchor : undefined}
                  aria-expanded={selected === job.id}
                  className="flex min-h-11 w-full items-center gap-3 text-left"
                  onClick={() => setSelected(selected === job.id ? null : job.id)}
                >
                  <IconBox kind={statusKind(job.state)}>
                    <Icon
                      name={job.state === "succeeded" ? "check" : job.state === "failed" ? "alert" : "play"}
                      size={16}
                    />
                  </IconBox>
                  <span className="min-w-0 flex-1">
                    <b className="block truncate text-[13px]" title={job.job_key}>
                      {jobInstance(job.job_key)}
                    </b>
                    <small className="block truncate text-xs text-[var(--muted)]">
                      {job.scheduled_at ? `${time(new Date(job.scheduled_at * 1000).toISOString())} · ` : ""}
                      {jobMeta(job, { tr, term })}
                    </small>
                  </span>
                  <Chip value={job.state} pulse={["queued", "running"].includes(job.state)} />
                </button>
                {job.error && diagnostic(job.error) !== job.error && (
                  <p className="mt-2 text-xs text-[var(--muted)]">{diagnostic(job.error)}</p>
                )}
                {selected === job.id && (
                  <>
                    {job.check_pr_id && (
                      <div className="mt-2 grid gap-1 text-xs text-[var(--muted)]">
                        <a
                          className="w-fit text-[var(--brand)] hover:underline"
                          href={`#/pr/${encodeURIComponent(job.check_pr_id)}`}
                        >
                          {tr("pullRequestsTab")} #{shortId(job.check_pr_id)}
                        </a>
                        <p>
                          {tr("sourceBranch")} <code className="break-all">{job.check_source_oid}</code>
                        </p>
                        <p>
                          {tr("targetBranch")} <code className="break-all">{job.check_target_oid}</code>
                        </p>
                      </div>
                    )}
                    {(job.merge_oid || job.dispatch_oid || job.run_oid || job.schedule_oid || job.push_oid) && (
                      <p className="mt-2 text-xs text-[var(--muted)]">
                        {tr(
                          job.merge_oid
                            ? "mergeCommit"
                            : job.run_oid
                              ? "runBaseline"
                              : job.schedule_oid
                                ? "scheduledVersion"
                                : job.push_oid
                                  ? "pushVersion"
                                  : "manualWorkflow",
                        )}{" "}
                        <code className="break-all">
                          {job.merge_oid ?? job.dispatch_oid ?? job.run_oid ?? job.schedule_oid ?? job.push_oid}
                        </code>
                        {job.scheduled_at && ` · ${time(new Date(job.scheduled_at * 1000).toISOString())}`}
                      </p>
                    )}
                    {job.workflow_deadline && job.state !== "skipped" && (
                      <p className="j-muted mt-2 flex flex-wrap gap-x-3 gap-y-1 text-xs">
                        <span>{tr("jobBudget", job.attempts, job.timeout_minutes)}</span>
                        {job.attempt_deadline && (
                          <span>{tr("attemptEnd", time(new Date(job.attempt_deadline * 1000).toISOString()))}</span>
                        )}
                        <span>{tr("workflowEnd", time(new Date(job.workflow_deadline * 1000).toISOString()))}</span>
                      </p>
                    )}
                    {job.trusted && (
                      <p className="j-muted mt-2 text-xs">
                        {tr("trustedWorker")} · {tr("grantTitle")}
                      </p>
                    )}
                    {!(job.trusted && page?.workflow_grant?.revoked) && (
                      <JobControls job={job} api={api} refresh={refresh} />
                    )}
                    <JobOutput api={api} job={job} admin={admin} human={human} showHistory={!failed && job.run_id === run} />
                  </>
                )}
              </div>
            ))
          ) : !discovery && !page.missing ? (
            <Empty title={tr("noWorkflowJobsYet")} detail={tr("matrixJobsAndDependencyStatusAppearOnce")} />
          ) : null}
        </div>
      )}
    </div>
  );
}
