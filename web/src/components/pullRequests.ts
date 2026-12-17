// SPDX-License-Identifier: GPL-3.0-or-later
import { ApiError, MessageError } from "../i18n";
import type { Api, PullRequest } from "./JewelApp";
import type { GroupEventData } from "./GroupHistory";
import type { DiffSummary, MergeMethod, MergePool, PrDetailState } from "./PullRequestPage";
import type { InlineReview, Review } from "./ReviewDiff";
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
    gate.items.every(
      (item) =>
        text(item?.pattern) &&
        text(item.username) &&
        typeof item.platform === "boolean" &&
        typeof item.approved === "boolean",
    )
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

export async function readPull(api: Api, id: string): Promise<Detail> {
  const url = endpoint(id);
  const options = { signal: AbortSignal.timeout(15000) };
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
      { method: path ? "POST" : "PATCH", body: JSON.stringify(body), signal: AbortSignal.timeout(30000) },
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
  if (!current || !current.reviews.some((r) => r.id === result.id && valid(r)))
    throw new MessageError("pullUnconfirmed");
  return { current, session };
}

export async function mergePull(
  api: Api,
  reload: ReloadPull,
  { current, session }: Awaited<ReturnType<typeof sendReview>>,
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
    window.location.hash.split("?")[0] !== `#/pr/${encodeURIComponent(pr.id)}`
  )
    throw new MessageError("pullUnconfirmed");
  await writePull<PullRequest>(
    api,
    reload,
    pr,
    "/merge",
    { expected_revision: pr.edit_revision, source_oid, target_oid, method },
    (result) => samePull(result, pr) && result.state === "merged" && result.edit_revision === pr.edit_revision,
  );
}
