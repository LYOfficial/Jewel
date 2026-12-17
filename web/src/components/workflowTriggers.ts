// SPDX-License-Identifier: GPL-3.0-or-later
import type { GrantPreview, Job, JobList, JobPage, WorkflowPreview, WorkflowTarget } from "./JewelApp";

type Candidate = { path: string; jobs?: number; cron?: string; reason?: string };
type Discovery =
  | (WorkflowTarget & { unavailable?: never; items: Candidate[] })
  | {
      unavailable: true;
      branch?: never;
      revision?: never;
      items: [];
    };
type Trigger = WorkflowTarget & { id: string; actor: string; run_id: string; path: string; outcome: string | null };
type Schedule = Trigger & { cron: string; digest: string; due: number | null; last_at: number | null };
type PushGrant = Trigger & {
  watch: string;
  paused: boolean;
  pending: number;
  unconfirmed: number;
  retrying: number;
  last_oid: string | null;
};
export type SchedulePreview = Discovery & { schedules: Schedule[] };
export type PushPreview = Discovery & { grants: PushGrant[] };

const text = (s: string) => typeof s === "string" && s.length > 0;
const oid = (s: string) => text(s) && /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/.test(s);
const count = (n: number) => Number.isSafeInteger(n) && n >= 0;
const slot = (n: number | null) => n === null || (count(n) && n <= 8640000000000);
const unique = (keys: string[]) => new Set(keys).size === keys.length;
const file = (s: string) => text(s) && /^\.(jewel|github|gitea)\/workflows\/[^/]*\.ya?ml$/.test(s);
export { count, file, oid, slot, text, unique };
export const uuid = (s: string) => text(s) && /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/.test(s);
const variable = (s: string) => text(s) && /^(?!JEWEL_)[A-Z_][A-Z0-9_]{0,63}$/.test(s);

const levels = ["presubmit", "postsubmit", "periodic"];
const outcomes = [
  "pending",
  "matched",
  "no_match",
  "stale",
  "ineligible",
  "invalid_definition",
  "limit_exceeded",
  "unavailable",
];

function validSummary(job: Job, run: string) {
  if (job?.run_id !== run || !text(job.id) || !text(job.job_key) || !text(job.workflow_name)) return false;
  if (!text(job.needs) || !text(job.matrix)) return false;
  const needs = JSON.parse(job.needs);
  const matrix = JSON.parse(job.matrix);
  const pins = [job.merge_oid, job.dispatch_oid, job.run_oid, job.schedule_oid];
  return (
    Array.isArray(needs) &&
    needs.every(text) &&
    !!matrix &&
    typeof matrix === "object" &&
    !Array.isArray(matrix) &&
    Object.values(matrix).every((v) => typeof v === "string") &&
    !["commands", "env", "step_env", "required_labels"].some((k) => k in job) &&
    ["queued", "running", "succeeded", "failed", "cancelled", "skipped"].includes(job.state) &&
    count(job.state_version) &&
    count(job.attempts) &&
    count(job.max_attempts) &&
    job.max_attempts > 0 &&
    job.attempts <= job.max_attempts &&
    count(job.timeout_minutes) &&
    job.timeout_minutes > 0 &&
    slot(job.workflow_deadline) &&
    slot(job.attempt_deadline) &&
    slot(job.scheduled_at!) &&
    text(job.created_at) &&
    [job.started_at, job.finished_at, job.runner_server_id].every((s) => s === null || text(s!)) &&
    (job.error === null || typeof job.error === "string") &&
    (job.grouped === undefined || (job.grouped === true && ["cancelled", "failed"].includes(job.state))) &&
    (job.trusted === undefined || (job.trusted === true && !!job.merge_oid)) &&
    pins.every((p) => p === null || oid(p!)) &&
    [...pins, job.push_oid, job.check_pr_id].filter(Boolean).length <= 1 &&
    (!job.merge_oid || job.trust_level === "postsubmit") &&
    (!(job.dispatch_oid || job.run_oid) || job.trust_level === "presubmit") &&
    (job.schedule_oid === null
      ? job.scheduled_at === null
      : job.scheduled_at !== null && job.trust_level === "periodic") &&
    (job.push_oid === undefined
      ? job.push_branch === undefined
      : oid(job.push_oid) && text(job.push_branch!) && job.trust_level === "presubmit") &&
    (job.check_pr_id === undefined
      ? job.check_source_oid === undefined && job.check_target_oid === undefined
      : text(job.check_pr_id) &&
        oid(job.check_source_oid!) &&
        oid(job.check_target_oid!) &&
        job.trust_level === "presubmit")
  );
}

export function validHistory(page: JobPage, run: string, params: URLSearchParams) {
  const {
    items,
    counts,
    newer,
    older,
    missing,
    workers,
    queued,
    workflow_grant: grant,
    post_merge_discovery: discovery,
  } = page;
  if (
    !Array.isArray(items) ||
    !counts ||
    typeof counts !== "object" ||
    Array.isArray(counts) ||
    ![newer, older, missing, queued].every((v) => typeof v === "boolean") ||
    !Array.isArray(workers) ||
    !workers.every(text) ||
    !unique(workers) ||
    (discovery !== undefined && !outcomes.includes(discovery)) ||
    (grant !== undefined &&
      (!text(grant?.branch) ||
        !oid(grant.revision) ||
        !file(grant.path) ||
        typeof grant.attached !== "boolean" ||
        typeof grant.revoked !== "boolean"))
  )
    return false;
  const level = params.get("level");
  const before = params.get("before"),
    after = params.get("after"),
    focus = params.get("focus");
  const cursor = before ?? after ?? focus;
  const limit = Number(params.get("limit"));
  const remaining = new Map(Object.entries(counts));
  let total = 0;
  for (const [key, n] of remaining) {
    if (!levels.includes(key) || !count(n) || !n) return false;
    total += n;
  }
  if (!count(total) || workers.length > total || (!total && queued)) return false;
  const size = level ? (remaining.get(level) ?? 0) : total;
  if (
    items.length > limit ||
    items.length + Number(newer) + Number(older) > size ||
    (!newer && !older && items.length !== size) ||
    (missing && !cursor) ||
    ((!cursor || missing) && newer) ||
    (!missing && ((before && !newer) || (after && !older) || (focus && items[0]?.id !== focus))) ||
    (items.length < limit && (after && !missing ? newer : older))
  )
    return false;
  for (const [i, job] of items.entries()) {
    const prior = items[i - 1];
    if (
      !validSummary(job, run) ||
      (level && job.trust_level !== level) ||
      (job.id === cursor && (missing || !focus)) ||
      (job.state === "queued" && !queued) ||
      (job.started_at && job.runner_server_id && !workers.includes(job.runner_server_id)) ||
      (prior && (prior.created_at < job.created_at || (prior.created_at === job.created_at && prior.id <= job.id)))
    )
      return false;
    const left = remaining.get(job.trust_level);
    if (!left) return false;
    remaining.set(job.trust_level, left - 1);
  }
  return unique(items.map((job) => job.id)) && unique(items.map((job) => job.job_key));
}

function validTrigger(s: Trigger, run: string) {
  return s?.run_id === run && uuid(s.id) && text(s.actor) && text(s.branch) && oid(s.revision) && file(s.path);
}

function validSchedule(s: Schedule, run: string) {
  return (
    validTrigger(s, run) &&
    text(s.cron) &&
    text(s.digest) &&
    /^[a-f0-9]{64}$/.test(s.digest) &&
    slot(s.due) &&
    slot(s.last_at) &&
    (s.due === null
      ? s.outcome === "changed" || s.outcome === "revoked"
      : s.outcome === null || s.outcome === "busy" || s.outcome === "queued")
  );
}

function validGrant(s: PushGrant, run: string) {
  return (
    validTrigger(s, run) &&
    text(s.watch) &&
    s.watch !== "main" &&
    s.watch !== s.branch &&
    typeof s.paused === "boolean" &&
    (s.last_oid === null || oid(s.last_oid)) &&
    (s.paused
      ? s.outcome === "changed" || s.outcome === "revoked"
      : s.outcome === null
        ? s.last_oid === null
        : s.last_oid !== null &&
          ["queued", "filtered", "limit_exceeded", "unconfirmed", "unavailable"].includes(s.outcome)) &&
    count(s.pending) &&
    count(s.retrying) &&
    count(s.unconfirmed) &&
    s.unconfirmed + s.retrying <= s.pending
  );
}

function validDiscovery(v: Discovery, timer: boolean) {
  if (!Array.isArray(v?.items) || v.items.length > 32) return false;
  if (v.unavailable === true) return !v.items.length && v.branch === undefined && v.revision === undefined;
  return (
    v.unavailable === undefined &&
    text(v.branch) &&
    oid(v.revision) &&
    v.items.every(
      (f) =>
        file(f?.path) &&
        (f.reason !== undefined
          ? text(f.reason) && f.jobs === undefined && f.cron === undefined
          : count(f.jobs!) && f.jobs! > 0 && f.jobs! <= 256 && (timer ? text(f.cron!) : f.cron === undefined)),
    ) &&
    unique(v.items.map((f) => f.path))
  );
}

export function validManual(v: WorkflowPreview) {
  return validDiscovery(v, false) && !("unavailable" in v);
}

export function validBaseline(v: WorkflowPreview) {
  return validManual(v) && v.items.reduce((sum, item) => sum + (item.jobs ?? 0), 0) <= 256;
}

export function validGrantPreview(v: GrantPreview) {
  if (!text(v?.branch) || !oid(v.revision) || !Array.isArray(v.items) || v.items.length > 32) return false;
  return (
    v.items.every((item) => {
      if (!item) return false;
      const { path, reason, bindings } = item;
      if (!file(path)) return false;
      if (reason !== undefined)
        return bindings === undefined && (reason === "invalid_definition" || reason === "unavailable");
      if (!Array.isArray(bindings) || !bindings.length || bindings.length > 128) return false;
      return (
        bindings.every(
          (b) =>
            text(b?.job) &&
            /^[a-zA-Z0-9_.-]+$/.test(b.job) &&
            Object.keys(b).length === 6 &&
            variable(b.env) &&
            variable(b.name) &&
            (b.kind === "secret" || b.kind === "variable") &&
            uuid(b.revision) &&
            text(b.scope) &&
            (b.scope === "instance" || /^(organization|repository):[^:]+$/.test(b.scope)),
        ) && unique(bindings.map((b) => `${b.job}:${b.env}`))
      );
    }) && unique(v.items.map((f) => f.path))
  );
}

export function matchesManual(
  result: JobList & { workflow: string },
  run: string,
  preview: WorkflowPreview,
  path: string,
) {
  return (
    result?.workflow === path &&
    Array.isArray(result.items) &&
    result.items.length === preview.items.find((f) => f.path === path)?.jobs &&
    result.items.every(
      (j) =>
        j?.run_id === run &&
        uuid(j.id) &&
        text(j.job_key) &&
        j.trust_level === "presubmit" &&
        j.dispatch_oid === preview.revision &&
        j.workflow_name === path,
    ) &&
    unique(result.items.map((j) => j.id)) &&
    unique(result.items.map((j) => j.job_key))
  );
}

export function validSchedules(v: SchedulePreview, run: string) {
  return (
    validDiscovery(v, true) &&
    Array.isArray(v.schedules) &&
    v.schedules.every((s) => validSchedule(s, run)) &&
    unique(v.schedules.map((s) => s.id)) &&
    unique(v.schedules.map((s) => s.path))
  );
}

export function validPushes(v: PushPreview, run: string) {
  return (
    validDiscovery(v, false) &&
    Array.isArray(v.grants) &&
    v.grants.length <= 32 &&
    v.grants.every((s) => validGrant(s, run)) &&
    unique(v.grants.map((s) => s.id)) &&
    unique(v.grants.map((s) => JSON.stringify([s.watch, s.path])))
  );
}

export function matchesTrigger(
  result: unknown,
  run: string,
  preview: SchedulePreview | PushPreview,
  path: string,
  watch?: string,
) {
  if (!result || typeof result !== "object" || preview.unavailable) return false;
  const receipt = result as Trigger;
  if (
    receipt.branch !== preview.branch ||
    receipt.revision !== preview.revision ||
    receipt.path !== path ||
    receipt.outcome !== null
  )
    return false;
  if ("schedules" in preview) {
    const timer = receipt as Schedule;
    return (
      validSchedule(timer, run) &&
      timer.due !== null &&
      timer.last_at === null &&
      timer.cron === preview.items.find((f) => f.path === path)?.cron &&
      !preview.schedules.some((s) => s.id === timer.id)
    );
  }
  const grant = receipt as PushGrant;
  return (
    validGrant(grant, run) &&
    grant.watch === watch &&
    !grant.paused &&
    grant.last_oid === null &&
    !grant.pending &&
    !preview.grants.some((s) => s.id === grant.id)
  );
}
