// SPDX-License-Identifier: GPL-3.0-or-later
import { ApiError, MessageError } from "../i18n";
import type { Api, DataState, PullRequest } from "./JewelApp";
import type { GroupEventData } from "./GroupHistory";
import type { DiffSummary, MergeMethod, MergePool, PrDetailState } from "./PullRequestPage";
import type { InlineReview, Review } from "./ReviewDiff";
import { validApproval } from "./pathApprovals";
import { sessionToken } from "./session";
import { count, oid, text, unique, uuid } from "./workflowTriggers";

type Detail = NonNullable<PrDetailState>;
export type ReloadPull = (id: string) => Promise<Detail | undefined>;
const endpoint = (id: string) => `/api/v1/pull-requests/${encodeURIComponent(id)}`;

export function validDiffFiles({
  files,
  patch,
  source_oid,
  target_oid,
}: Pick<DiffSummary, "files" | "patch" | "source_oid" | "target_oid">) {
  if (
    !oid(source_oid) ||
    !oid(target_oid) ||
    source_oid.length !== target_oid.length ||
    typeof patch !== "string" ||
    !Array.isArray(files) ||
    files.length > 10000
  )
    return false;
  if (!files.length) return patch === "";
  const lines = patch.split("\n");
  return (
    files.every(
      (file, i) =>
        text(file?.path) &&
        count(file.start) &&
        (i ? file.start > files[i - 1].start : file.start === 0) &&
        lines[file.start]?.startsWith("diff --git ") &&
        count(file.additions) &&
        count(file.deletions) &&
        typeof file.binary === "boolean",
    ) && unique(files.map((file) => file.path))
  );
}

export function validChildPatch(
  diff: Pick<DiffSummary, "files" | "patch" | "source_oid" | "target_oid"> & { role?: string; pr_id?: string },
  report: GroupEventData,
  base?: string,
) {
  const paths = report.changed_files;
  return (
    diff.pr_id === undefined &&
    (diff.role === "coder" || diff.role === "tester") &&
    diff.role === report.role &&
    diff.source_oid === report.patch_ref &&
    diff.target_oid === base &&
    diff.source_oid !== base &&
    Array.isArray(paths) &&
    paths.length >= 1 &&
    paths.length <= 16 &&
    diff.files?.length === paths.length &&
    typeof diff.patch === "string" &&
    diff.patch.endsWith("\n") &&
    !diff.patch.includes("\0") &&
    new TextEncoder().encode(diff.patch).length <= 256 * 1024 &&
    validDiffFiles(diff) &&
    diff.files.every((file, i) => !file.binary && file.path === paths[i])
  );
}

export function validPullDiff(
  diff: DiffSummary,
  pr: Pick<PullRequest, "id" | "edit_revision" | "source_branch" | "target_branch" | "state">,
) {
  if (
    diff?.pr_id !== pr.id ||
    diff.edit_revision !== pr.edit_revision ||
    diff.source_branch !== pr.source_branch ||
    diff.target_branch !== pr.target_branch ||
    !validDiffFiles(diff)
  )
    return false;
  const gate = diff.path_approvals;
  if (pr.state === "merged")
    return (
      gate === undefined && oid(diff.merge_oid ?? "") && ["merge", "squash", "rebase"].includes(diff.merge_method ?? "")
    );
  if (!gate || diff.merge_oid !== undefined || diff.merge_method !== undefined) return false;
  if (gate.invalid === true)
    return (
      gate.conflict === undefined &&
      gate.items === undefined &&
      gate.paths === undefined &&
      (gate.error === undefined || text(gate.error))
    );
  if (gate.conflict === true)
    return (
      gate.invalid === undefined && gate.items === undefined && Array.isArray(gate.paths) && gate.paths.every(text)
    );
  return (
    gate.invalid === undefined &&
    gate.conflict === undefined &&
    gate.paths === undefined &&
    Array.isArray(gate.items) &&
    gate.items.every(validApproval)
  );
}

function validPool(pool: MergePool, pr: PullRequest) {
  if (pool?.pr_id !== pr.id) return false;
  const { run_id, held, state, candidate: c } = pool;
  if (run_id === null) return c === null && held === undefined && state === undefined;
  if (!text(run_id) || pr.source_branch !== `agent/${run_id}` || typeof held !== "boolean" || !state || !text(state))
    return false;
  if (c === null) return true;
  if (
    c?.pr_id !== pr.id ||
    c.run_id !== run_id ||
    state !== "Reviewing" ||
    c.held !== held ||
    !text(c.review_id) ||
    !oid(c.source_oid) ||
    !oid(c.target_oid) ||
    typeof c.awaiting_signatures !== "boolean" ||
    "command" in c
  )
    return false;
  const paused = held || c.awaiting_signatures || c.job_state === "failed" || c.job_state === "cancelled";
  if (paused ? c.position !== null : !c.position || !count(c.position)) return false;
  if (c.awaiting_signatures && c.job_state !== "succeeded") return false;
  return c.job_id === null
    ? c.job_state === null && c.tree_oid === null
    : text(c.job_id) &&
        c.tree_oid !== null &&
        oid(c.tree_oid) &&
        ["queued", "running", "succeeded", "failed", "cancelled"].includes(c.job_state ?? "");
}

export async function readPull(api: Api, id: string, signal = AbortSignal.timeout(15000)): Promise<Detail> {
  const url = endpoint(id);
  const options = { signal, cache: "no-store", redirect: "error" } as const;
  const [pr, reviews, pool] = await Promise.all([
    api<PullRequest>(url, options, 200),
    api<{ items: Review[] }>(url + "/reviews", options, 200),
    api<MergePool>(url + "/merge-pool", options, 200),
  ]);
  if (
    pr?.id !== id ||
    !count(pr.edit_revision) ||
    !text(pr.repository_id) ||
    !text(pr.repository_owner) ||
    !text(pr.repository_name) ||
    typeof pr.title !== "string" ||
    typeof pr.body !== "string" ||
    (pr.publication !== undefined &&
      (!text(pr.publication?.run_id) ||
        pr.source_branch !== `agent/${pr.publication.run_id}` ||
        !oid(pr.publication.source_oid) ||
        !oid(pr.publication.checkpoint))) ||
    !["open", "closed", "merged"].includes(pr.state) ||
    typeof pr.source_branch !== "string" ||
    typeof pr.target_branch !== "string" ||
    !validPool(pool, pr) ||
    !Array.isArray(reviews?.items) ||
    reviews.items.some((r) => r?.pull_request_id !== id || !text(r.id)) ||
    !unique(reviews.items.map((r) => r.id))
  )
    throw new MessageError("couldNotLoadDataTryAgain");
  return { pullRequest: pr, reviews: reviews.items, pool };
}

export function samePull(a: PullRequest, b: PullRequest) {
  return (
    a?.id === b.id &&
    a.repository_id === b.repository_id &&
    a.source_branch === b.source_branch &&
    a.target_branch === b.target_branch
  );
}

// readPull and validPullDiff validate each response. Also bind the publication
// to this exact diff, including when checking the detail read after a POST.
export function manualApproval(detail: Detail, diff: DiffSummary, username: string) {
  const { pullRequest: pr, pool, reviews } = detail;
  const publication = pr.publication;
  if (
    detail.refreshError || pr.source_provider != null || pr.state !== "open" || pool.run_id !== null ||
    !publication || !uuid(publication.run_id) || pr.source_branch !== `agent/${publication.run_id}` ||
    publication.source_oid !== diff.source_oid || publication.checkpoint.length !== diff.source_oid.length ||
    [diff.source_oid, diff.target_oid].includes(publication.checkpoint) ||
    [diff.source_oid, diff.target_oid, publication.checkpoint].some((id) => /^0+$/.test(id)) ||
    diff.pr_id !== pr.id || diff.edit_revision !== pr.edit_revision ||
    diff.source_branch !== pr.source_branch || diff.target_branch !== pr.target_branch ||
    diff.source_oid === diff.target_oid || diff.source_branch === diff.target_branch ||
    !diff.patch ||
    reviews.some((r) => !text(r.reviewer) || !count(r.edit_revision) ||
      !["approve", "request_changes", "comment", "escalate"].includes(r.decision) ||
      (r.decision !== "comment" && r.anchor !== undefined))
  ) return;

  // Reviews are in insertion order. Comments never supersede a decision.
  const decisions = new Map<string, Review>();
  for (const r of reviews) {
    if (r.edit_revision === pr.edit_revision && r.source_oid === diff.source_oid &&
      r.target_oid === diff.target_oid && r.decision !== "comment") decisions.set(r.reviewer, r);
  }
  const last = decisions.get(username);
  const gate = diff.path_approvals;
  const ready = gate?.error === undefined && !gate?.conflict && !gate?.invalid && gate?.items;
  if (last?.decision !== "approve") return ready ? { approved: undefined, canMerge: false } : undefined;
  // Keep the existing decision visible even when signatures are pending or
  // the merge preview reports a conflict. Never fall back to a second review.
  const canMerge = !!ready && ready.every((item) => item.approved === true) &&
    uuid(last.id) && last.id !== pr.id && last.id !== publication.run_id &&
    text(last.submitted_at) && typeof last.body === "string" &&
    last.confidence === undefined && last.findings === undefined &&
    !Array.from(decisions.values()).some((r) => r.decision === "request_changes");
  return { approved: last.id, canMerge };
}

// Object field order is immaterial; review, file and signature order is not.
function sameSnapshot(a: unknown, b: unknown): boolean {
  if (a === b) return true;
  if (!a || !b || typeof a !== "object" || typeof b !== "object" || Array.isArray(a) !== Array.isArray(b))
    return false;
  return Object.keys(a).length === Object.keys(b).length && Object.entries(a).every(
    ([key, value]) => Object.hasOwn(b, key) && sameSnapshot(value, Reflect.get(b, key)),
  );
}

function sameDiffContent(a: DiffSummary, b: DiffSummary) {
  return a.source_oid === b.source_oid && a.target_oid === b.target_oid &&
    a.patch === b.patch && sameSnapshot(a.files, b.files);
}

export function matchesApprovedMerge(merged: DiffSummary, shown: DiffSummary, checkpoint?: string) {
  const id = merged.merge_oid;
  return merged.merge_method === "merge" && !!id && id.length === shown.source_oid.length &&
    !/^0+$/.test(id) && id !== checkpoint && id !== shown.source_oid && id !== shown.target_oid &&
    sameDiffContent(merged, shown);
}

// Manual PRs do not poll. Recheck the publication, permissions and latest
// decision before either write. Merging also requires the exact signed preview.
export async function verifyManualApproval(
  api: Api, shown: Detail, diff: DiffSummary, username: string, signal: AbortSignal, approved?: string,
) {
  const pr = shown.pullRequest;
  const url = endpoint(pr.id);
  const options = {
    cache: "no-store", redirect: "error", signal: AbortSignal.any([signal, AbortSignal.timeout(15000)]),
  } as const;
  const [detail, fresh, me] = await Promise.all([
    readPull(api, pr.id, options.signal),
    api<DiffSummary>(url + "/diff", options, 200),
    api<Pick<DataState, "identity">>("/api/v1/auth/me", options, 200),
  ]);
  options.signal.throwIfAborted();
  const actor = me?.identity;
  if (
    actor?.is_superadmin !== true || actor.must_change_password !== false ||
    actor.user?.kind !== "human" || !text(actor.user.id) || actor.user.username !== username
  )
    throw new MessageError("accessDenied");
  const latest = detail.pullRequest;
  if (
    !samePull(latest, pr) || latest.edit_revision !== pr.edit_revision ||
    latest.publication?.checkpoint !== pr.publication?.checkpoint ||
    !validPullDiff(fresh, latest) || !sameDiffContent(fresh, diff)
  )
    throw new MessageError("branchesChangedReviewTheDiffAndApprovals");
  const approval = manualApproval(detail, fresh, username);
  if (!approval || approval.approved !== approved || (approved &&
    (!approval.canMerge || !sameSnapshot(detail, shown) || !sameSnapshot(fresh.path_approvals, diff.path_approvals))))
    throw new MessageError("branchesChangedReviewTheDiffAndApprovals");
  return detail;
}

// A lost or malformed receipt can still mean the transaction committed. Only read back.
export async function writePull<T>(
  api: Api,
  reload: ReloadPull,
  pr: PullRequest,
  path: string,
  body: unknown,
  valid: (value: T) => boolean,
) {
  const status = path === "/reviews" ? 201 : 200;
  let result: T;
  try {
    result = await api<T>(
      endpoint(pr.id) + path,
      { method: path ? "POST" : "PATCH", body: JSON.stringify(body), signal: AbortSignal.timeout(30000), redirect: "error" },
      status,
    );
    if (!valid(result)) throw new MessageError("pullUnconfirmed");
  } catch (error) {
    if (error instanceof ApiError && error.status >= 400 && error.status < 500 && error.status !== 408) {
      if ([403, 409].includes(error.status)) await reload(pr.id);
      throw error;
    }
    if (error instanceof MessageError && error.key === "sessionChanged") throw error;
    await reload(pr.id);
    throw new MessageError("pullUnconfirmed");
  }
  return { result, current: await reload(pr.id) };
}

export async function sendReview(
  api: Api,
  reload: ReloadPull,
  pr: PullRequest,
  username: string | undefined,
  decision: string,
  body: string,
  { source_oid, target_oid }: DiffSummary,
  inline?: InlineReview,
) {
  const session = sessionToken();
  const valid = (r: Review) => {
    if (
      r?.pull_request_id !== pr.id ||
      !uuid(r.id) ||
      !username ||
      r.reviewer !== username ||
      !text(r.submitted_at) ||
      r.edit_revision !== pr.edit_revision ||
      r.source_oid !== source_oid ||
      r.target_oid !== target_oid ||
      r.decision !== decision ||
      r.body !== body ||
      r.confidence !== undefined
    )
      return false;
    const { anchor, annotation } = inline ?? {};
    if (
      anchor
        ? r.anchor?.path !== anchor.path || r.anchor.side !== anchor.side || r.anchor.line !== anchor.line
        : r.anchor !== undefined
    )
      return false;
    if (!annotation) return r.findings === undefined;
    const note = r.findings?.[0];
    return (
      Array.isArray(r.findings) &&
      r.findings.length === 1 &&
      note?.severity === annotation.severity &&
      note.suggestion === annotation.suggestion &&
      note.message === body &&
      note.file === anchor?.path &&
      note.line === anchor.line
    );
  };
  const { result, current } = await writePull(
    api,
    reload,
    pr,
    "/reviews",
    { source_oid, target_oid, decision, body, ...inline, expected_revision: pr.edit_revision },
    valid,
  );
  if (!current || !current.reviews.some((r) => r.id === result.id && r.submitted_at === result.submitted_at && valid(r)))
    throw new MessageError("pullUnconfirmed");
  return { current, session, review: result };
}

export async function mergePull(
  api: Api,
  reload: ReloadPull,
  { current, session, approved }: { current: Detail; session: string | null; approved?: string },
  pr: PullRequest,
  { source_oid, target_oid }: DiffSummary,
  method: MergeMethod,
) {
  const latest = current.pullRequest;
  if (!session || sessionToken() !== session) throw new MessageError("sessionChanged");
  if (
    !samePull(latest, pr) ||
    latest.edit_revision !== pr.edit_revision ||
    latest.state !== "open" ||
    current.pool.run_id !== null ||
    (approved !== undefined && (method !== "merge" || !current.reviews.some((r) => r.id === approved && r.decision === "approve"))) ||
    window.location.hash.split("?")[0] !== `#/pr/${encodeURIComponent(pr.id)}`
  )
    throw new MessageError("pullUnconfirmed");
  // POST returns the flat PR record; GET adds the publication back. Only the
  // state and update timestamp may change when merging an approved version.
  const { publication, ...record } = pr;
  const { result, current: after } = await writePull<PullRequest>(
    api,
    reload,
    pr,
    "/merge",
    { expected_revision: pr.edit_revision, source_oid, target_oid, method },
    (result) => samePull(result, pr) && result.state === "merged" && result.edit_revision === pr.edit_revision &&
      (!approved || (text(result.updated_at) && sameSnapshot(result, { ...record, state: "merged", updated_at: result.updated_at }))),
  );
  if (approved && (
    !after || after.refreshError || !sameSnapshot(after.pullRequest, { ...result, publication }) ||
    !sameSnapshot(after.pool, current.pool) || !sameSnapshot(after.reviews, current.reviews)
  )) throw new MessageError("pullUnconfirmed");
}
