// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { lazy, Suspense, useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { asError, MessageError, useErrorText, useFeedback, useLanguage } from "../i18n";
import ApprovalList from "./ApprovalList";
import { Icon } from "./Icon";
import type { Api, PullRequest } from "./JewelApp";
import { PageBoundary } from "./PageBoundary";
import { teamName, type PathApproval } from "./pathApprovals";
import { ReviewBody, ReviewDiff, type DiffFile, type DiffJump, type Review } from "./ReviewDiff";
import { CardHead, Chip, Empty, shortId } from "./RunShared";
import {
  manualApproval, matchesApprovedMerge, mergePull, samePull, sendReview, validPullDiff, verifyManualApproval, type ReloadPull,
} from "./pullRequests";
import { sessionToken } from "./session";
import { useResource } from "./useResource";
import { useSummaryDraft } from "./useReviewDraft";
import { SummaryDraftControls } from "./SummaryDraftControls";

const PullRequestActions = lazy(() => import("./PullRequestActions"));
const RepositoryChecks = lazy(() => import("./RepositoryChecks"));
const HistoricalPull = lazy(() => import("./ImportPage").then((m) => ({ default: m.HistoricalPull })));

const mergeLabels = { merge: "mergeCommit", squash: "squashMerge", rebase: "rebaseMerge" } as const;
const mergeHints = { merge: "mergeHint", squash: "squashHint", rebase: "rebaseHint" } as const;
export type MergeMethod = keyof typeof mergeLabels;
export type DiffSummary = {
  pr_id: string;
  edit_revision: number;
  merge_method?: MergeMethod;
  path_approvals?: {
    invalid?: boolean;
    error?: string;
    conflict?: boolean;
    paths?: string[];
    items?: PathApproval[];
  };
  merge_oid?: string;
  source_branch: string;
  target_branch: string;
  source_oid: string;
  target_oid: string;
  patch: string;
  files: DiffFile[];
};
export type MergePool = {
  pr_id: string;
  run_id: string | null;
  state?: string;
  held?: boolean;
  candidate: null | {
    pr_id: string;
    run_id: string;
    review_id: string;
    held: boolean;
    position: number | null;
    awaiting_signatures: boolean;
    source_oid: string;
    target_oid: string;
    job_id: string | null;
    job_state: string | null;
    tree_oid: string | null;
  };
};

export type PrDetailState = {
  pullRequest: PullRequest;
  reviews: Review[];
  pool: MergePool;
  refreshError?: Error;
} | null;

function CopyTeamLink({ id }: { id: string }) {
  const { tr } = useLanguage();
  const [copied, setCopied] = useState<boolean>();
  const link = `${location.origin}${location.pathname}#/team-approval/${encodeURIComponent(id)}`;
  return (
    <div className="space-y-1">
      <button
        className="j-btn min-h-11 max-w-full whitespace-normal"
        onClick={async () => {
          try {
            await navigator.clipboard.writeText(link);
            setCopied(true);
          } catch {
            setCopied(false);
          }
        }}
      >
        {tr("copyTeamLink")}
      </button>
      {copied !== undefined && (
        <div role="status">
          {copied ? (
            tr("copied")
          ) : (
            <>
              {tr("yourBrowserCannotAccessTheClipboardCopy")}
              <code className="block select-all">{link}</code>
            </>
          )}
        </div>
      )}
    </div>
  );
}

export default function PullRequestPage({
  detail,
  admin,
  human,
  username,
  reload,
  onMerged,
  api,
}: {
  detail: PrDetailState;
  admin: boolean;
  human: boolean;
  username?: string;
  reload: ReloadPull;
  onMerged: () => Promise<void>;
  api: Api;
}) {
  const { tr, term, diagnostic } = useLanguage();
  const errorText = useErrorText();
  const [jump, setJump] = useState<DiffJump>();
  const [actionError, setActionError] = useFeedback();
  const [editing, setEditing] = useState(false);
  const [changing, setChanging] = useState(false);
  const pullRequestId = detail?.pullRequest.source_provider ? undefined : detail?.pullRequest.id;
  const [busy, setBusy] = useState(false);
  const approving = useRef(false);
  const [approvalFailed, setApprovalFailed] = useState(false);
  const expectedMerge = useRef<DiffSummary | null>(null);
  const [revision, refresh] = useState(0);
  const [comment, setComment] = useState("");
  const editor = useRef<HTMLTextAreaElement>(null);
  const [restored, setRestored] = useState(false);
  const [method, setMethod] = useState<MergeMethod>("merge");
  const pool = detail?.pool;
  const auto = !!pool?.run_id;
  const candidate = pool?.candidate;
  const open = detail?.pullRequest.state === "open";
  const checkpoint = detail?.pullRequest.publication?.checkpoint;
  const { id, edit_revision, source_branch, target_branch, state } = detail?.pullRequest ?? {};
  const validate = useCallback(
    (value: DiffSummary) =>
      !!id &&
      edit_revision !== undefined &&
      !!source_branch &&
      !!target_branch &&
      !!state &&
      validPullDiff(value, { id, edit_revision, source_branch, target_branch, state }) &&
      (state !== "merged" || !expectedMerge.current || matchesApprovedMerge(value, expectedMerge.current, checkpoint)),
    [id, edit_revision, source_branch, target_branch, state, checkpoint],
  );
  const diffKey = JSON.stringify([
    revision,
    state,
    edit_revision,
    source_branch,
    target_branch,
    detail?.pullRequest.publication?.source_oid,
    checkpoint,
    candidate?.source_oid,
    candidate?.target_oid,
    candidate?.awaiting_signatures,
    detail?.reviews.filter((r) => !r.anchor).length,
  ]);
  const { value: diff, error: diffError } = useResource<DiffSummary>(
    api,
    pullRequestId ? `/api/v1/pull-requests/${encodeURIComponent(pullRequestId)}/diff` : undefined,
    diffKey,
    15000,
    validate,
  );
  const draftId = open && human && username ? pullRequestId : undefined;
  const scope = draftId && diff ? {
    id: draftId, source: diff.source_oid, target: diff.target_oid, revision: diff.edit_revision,
  } : undefined;
  const summary = useSummaryDraft(draftId, scope);
  const working = busy || summary.working;
  const manual = username && detail && diff ? manualApproval(detail, diff, username) : undefined;
  const approval = admin && human ? manual : undefined;
  const approvalCheck = useRef<AbortController | null>(null);
  useLayoutEffect(() => () => approvalCheck.current?.abort(), [
    admin, human, username, detail, diff, restored, editing, changing, summary.status, summary.working, comment,
  ]);
  const focusAfterDraft = useRef<"editor" | "restore" | null>(null);
  // An animation frame can fire before React re-enables the editor. Focus only
  // once, in the commit that applies the successful draft action to this PR.
  useLayoutEffect(() => {
    const target = focusAfterDraft.current;
    if (!target || working) return;
    focusAfterDraft.current = null;
    if (!draftId || changing || editing || summary.status === "uncertain") return;
    if (target === "editor") editor.current?.focus();
    else editor.current?.parentElement?.querySelector<HTMLButtonElement>('[data-testid="summary-draft-restore"]')?.focus();
  });
  useEffect(() => {
    if (!auto || !open || !pullRequestId || working || editing) return;
    let stopped = false;
    async function poll() {
      if (!document.hidden) await reload(pullRequestId!);
      if (!stopped) timer = window.setTimeout(poll, 5000);
    }
    let timer = window.setTimeout(poll, 5000);
    return () => {
      stopped = true;
      window.clearTimeout(timer);
    };
  }, [auto, open, pullRequestId, working, editing, reload]);
  useEffect(() => {
    setJump(undefined);
    setEditing(false);
  }, [pullRequestId, diffKey]);
  if (!detail) return <Empty title={tr("pullRequestNotFound")} detail={tr("selectAValidPullRequestFromThe")} />;
  const { pullRequest: pr, reviews } = detail;
  if (pr.source_provider) return <HistoricalPull api={api} pr={pr} key={pr.id} />;
  const publication = pr.publication;
  const runLink = publication && `#/run/${encodeURIComponent(publication.run_id)}`;
  const current = (r: Review) =>
    !!diff &&
    r.edit_revision === pr.edit_revision &&
    r.source_oid === diff.source_oid &&
    r.target_oid === diff.target_oid;
  const gate = diff?.path_approvals;
  const requirements = gate?.items ?? [];
  const pending = requirements.filter((r) => !r.approved);
  const signatureOnly = auto || pending.some((r) => r.username !== username);
  const ordinary = !auto && !publication && !pr.source_branch.startsWith("agent/");
  const chooseMethod = !signatureOnly && ordinary;
  const blocked = (ordinary && gate?.conflict) || (!auto && publication && (!manual || !!manual.approved));
  const trimmed = comment.replace(/\u0085/g, " ").trim();
  const reserved = ["/hold", "/unhold", "/retest"].includes(trimmed);
  const canSign = pending.some((r) => r.username === username);
  const locked = working || !!detail.refreshError || approvalFailed;
  const uncertain = summary.status === "uncertain";
  const preventDecision = restored || uncertain || summary.loading;
  const invalidComment = reserved || !trimmed || /[\0\ud800-\udfff]/u.test(comment) ||
    comment.length > 100000 || new TextEncoder().encode(comment).length > 100000;
  const preventComment = invalidComment || uncertain || summary.loading || (restored && !summary.saved);
  const preventApproval = locked || editing || changing || preventDecision || !!approval?.approved ||
    (comment !== "" && invalidComment);
  const preventMerge = locked || editing || changing || preventDecision || comment !== "" ||
    !approval?.canMerge || !!actionError || !!summary.failure || summary.status === "invalid";
  const manualDecision = async (action: "approve" | "merge") => {
    if (!approval || !diff || !username || approving.current) return;
    const approved = approval.approved;
    if (action === "merge" ? !approved || preventMerge || editor.current?.value !== "" : preventApproval) return;
    approving.current = true;
    const check = new AbortController();
    approvalCheck.current = check;
    setBusy(true);
    setActionError(null);
    try {
      const session = sessionToken();
      if (!session) throw new MessageError("sessionChanged");
      const before = await verifyManualApproval(api, detail, diff, username, check.signal, approved);
      if (check.signal.aborted || location.hash.split("?")[0] !== `#/pr/${encodeURIComponent(pr.id)}`) return;
      if (sessionToken() !== session) throw new MessageError("sessionChanged");
      approvalCheck.current = null;
      if (action === "merge") {
        if (!approved || editor.current?.value !== "") return;
        expectedMerge.current = diff;
        await mergePull(api, reload, { current: before, session, approved }, pr, diff, "merge");
        await onMerged();
        return;
      }
      const { current, review } = await sendReview(api, reload, pr, username, "approve", comment, diff);
      if (
        before.reviews.some((r) => r.id === review.id) || !samePull(current.pullRequest, pr) ||
        current.pullRequest.publication?.checkpoint !== publication?.checkpoint ||
        manualApproval(current, diff, username)?.approved !== review.id
      ) throw new MessageError("pullUnconfirmed");
      setComment("");
    } catch (error) {
      if (check.signal.aborted) return;
      // writePull already reads back ambiguous writes. Keep the text and
      // require an explicit refresh before any further review or merge.
      setApprovalFailed(true);
      setActionError(asError(error));
    } finally {
      approvalCheck.current = null;
      approving.current = false;
      setBusy(false);
    }
  };
  const refreshDiff = async () => {
    if (busy || editing || approving.current) return;
    setBusy(true);
    try {
      if (await reload(pr.id)) {
        expectedMerge.current = null;
        setApprovalFailed(false);
        setActionError(null);
        refresh((n) => n + 1);
      }
    } finally {
      setBusy(false);
    }
  };
  const verifyDraft = async () => {
    if (!diff) return false;
    const path = `/api/v1/pull-requests/${encodeURIComponent(pr.id)}`;
    const options = { cache: "no-store", signal: AbortSignal.timeout(15000) } as const;
    const [current, fresh] = await Promise.all([
      api<PullRequest>(path, options, 200),
      api<DiffSummary>(path + "/diff", options, 200),
    ]);
    return (
      samePull(current, pr) && !current.source_provider && current.state === "open" &&
      current.edit_revision === pr.edit_revision && validate(fresh) &&
      fresh.source_oid === diff.source_oid && fresh.target_oid === diff.target_oid && fresh.patch === diff.patch
    );
  };
  const saveSummary = async () => {
    if (!scope || locked || editing || changing || preventComment || !["none", "ready"].includes(summary.status)) return;
    setActionError(null);
    if (await summary.save({ source: scope.source, target: scope.target, revision: scope.revision, body: comment })) {
      focusAfterDraft.current = "restore";
      setComment("");
      setRestored(false);
    }
  };
  const restoreSummary = () => {
    if (comment || restored || locked || editing || changing) return;
    setActionError(null);
    void summary.restore(verifyDraft, (draft) => {
      if (!editor.current || editor.current.value) return;
      focusAfterDraft.current = "editor";
      setRestored(true);
      setComment(draft.body);
    });
  };
  const decide = async (decision: string, command?: string) => {
    if (!diff || locked || editing || changing || approving.current) return;
    if (decision === "approve" && blocked) return;
    const plain = decision === "comment" && !command;
    if (plain ? preventComment : preventDecision) return;
    setBusy(true);
    try {
      setActionError(null);
      if (restored) {
        if (!plain || !scope) return;
        const value = { source: scope.source, target: scope.target, revision: scope.revision, body: comment };
        if (await summary.publish(value, async () => {
          await sendReview(api, reload, pr, username, "comment", comment, diff);
        })) {
          setRestored(false);
          setComment("");
        }
        return;
      }
      const current = await sendReview(api, reload, pr, username, decision, command ?? comment, diff);
      if (!command) setComment("");
      if (decision === "approve") {
        if (!signatureOnly) {
          await mergePull(api, reload, current, pr, diff, chooseMethod ? method : "merge");
          await onMerged();
        } else refresh((n) => n + 1);
      }
    } catch (error) {
      setActionError(asError(error));
    } finally {
      setBusy(false);
    }
  };
  return (
    <>
      <div className="mb-4">
        <div className="mb-1 text-xs text-[var(--muted)]">
          <a
            className="hover:underline"
            href={`#/r/${encodeURIComponent(`${pr.repository_owner}~${pr.repository_name}`)}/pulls`}
          >
            {pr.repository_owner}/{pr.repository_name}
          </a>{" "}
          {tr("pullRequest")}
        </div>
        <h1 className="text-[25px] font-bold [overflow-wrap:anywhere]">
          {pr.title} <span className="text-[var(--faint)]">#{shortId(pr.id)}</span>
        </h1>
        <div className="mt-2 flex flex-wrap gap-2">
          <Chip value={pr.state} />
          <span className="j-chip h-auto max-w-full whitespace-normal py-1 [overflow-wrap:anywhere]">
            {pr.source_branch} → {pr.target_branch}
          </span>
          {publication && (
            <>
              <a className="j-chip j-chip-run hover:underline" href={runLink} title={publication.run_id}>
                {tr("runLabel")} {shortId(publication.run_id)}
              </a>
              <span className="j-chip" title={publication.source_oid}>
                {tr("codeCommit")} {shortId(publication.source_oid)}
              </span>
              <a
                className="j-chip j-chip-run hover:underline"
                href={`${runLink}?checkpoint=${encodeURIComponent(publication.checkpoint)}`}
                title={publication.checkpoint}
              >
                {tr("checkpointLabel")} {shortId(publication.checkpoint)}
              </a>
            </>
          )}
        </div>
      </div>
      {!publication && pr.body && (
        <p className="mb-4 whitespace-pre-wrap text-sm [overflow-wrap:anywhere]">{pr.body}</p>
      )}
      {ordinary && (changing || open || pr.state === "closed") && (
        <PageBoundary inline>
          <PullRequestActions
            api={api}
            pr={pr}
            reload={reload}
            locked={locked || editing || !!comment}
            setBusy={setBusy}
            setChanging={setChanging}
          />
        </PageBoundary>
      )}
      {detail.refreshError && (
        <p role="alert" className="mb-3 text-sm text-[var(--warn)]">
          {tr("refreshFailedShowingPreviousStatus")}
          {errorText(detail.refreshError)}
          <button className="j-btn j-btn-sm ml-2 max-[821px]:min-h-11" onClick={() => void reload(pr.id)}>
            {tr("retry")}
          </button>
        </p>
      )}
      <div className="grid grid-cols-[minmax(0,1fr)_340px] gap-4 max-[820px]:block">
        <div className="j-card self-start overflow-hidden">
          <div className="j-card-head">
            <h2 className="flex items-center gap-2 text-sm font-semibold">
              <Icon name="file" size={16} />
              {tr(diff?.merge_oid ? "reviewedChanges" : "changedFiles")}
              {diff && <span className="j-chip">{diff.files.length}</span>}
            </h2>
            <div className="flex items-center gap-3">
              {diff && (
                <span className="font-mono text-xs text-[var(--muted)] max-[820px]:hidden">
                  +{diff.files.reduce((n, f) => n + f.additions, 0)} −{diff.files.reduce((n, f) => n + f.deletions, 0)}
                </span>
              )}
              <button
                disabled={busy || editing}
                className="j-btn j-btn-sm j-diff-refresh"
                onClick={() => void refreshDiff()}
              >
                {tr("refreshDiff")}
              </button>
            </div>
          </div>
          {diffError && (
            <p role="alert" className="px-[18px] py-3 text-sm text-[var(--bad)]">
              {diffError}
            </p>
          )}
          {diff ? (
            <ReviewDiff
              key={`${pr.id}:${pr.edit_revision}:${diff.source_oid}:${diff.target_oid}:${pr.state}:${username}`}
              diff={diff}
              draftScope={
                open && username
                  ? { id: pr.id, revision: pr.edit_revision, source: diff.source_oid, target: diff.target_oid }
                  : undefined
              }
              verifyDraft={verifyDraft}
              reviews={reviews.filter(current)}
              jump={jump}
              busy={locked || changing}
              onEditing={setEditing}
              send={
                open
                  ? async (inline, body) => {
                      setBusy(true);
                      try {
                        await sendReview(api, reload, pr, username, "comment", body, diff, inline);
                      } finally {
                        setBusy(false);
                      }
                    }
                  : undefined
              }
            />
          ) : (
            !diffError && (
              <p className="px-[18px] py-8 text-center text-sm text-[var(--muted)]">{tr("loadingBranchDiff")}</p>
            )
          )}
        </div>
        <div className="flex flex-col gap-4 max-[820px]:mt-4">
          <div className="j-card">
            <CardHead icon="shield" title={tr("mergeChecks")} />
            <div className="p-4 text-[13px]">
              {diff && (
                <p className="font-mono" title={`${diff.source_oid} → ${diff.target_oid}`}>
                  {shortId(diff.source_oid)} → {shortId(diff.target_oid)}
                </p>
              )}
              {diff?.merge_oid && (
                <p title={diff.merge_oid}>
                  {tr(mergeLabels[diff.merge_method ?? "merge"])} <code>{shortId(diff.merge_oid)}</code>
                </p>
              )}
              {gate?.invalid && (
                <p role="alert" className="my-2 text-[var(--bad)]">
                  {gate.error ? diagnostic(gate.error) : tr("pathPolicyUnavailable")}
                </p>
              )}
              {gate?.conflict && (
                <section
                  className="my-3 rounded-lg bg-[var(--warn-soft)] p-3 [overflow-wrap:anywhere]"
                  aria-label={term("MergeConflict")}
                >
                  <h3 className="flex items-center gap-2 font-semibold text-[var(--warn)]">
                    <Icon name="alert" size={15} /> {term("MergeConflict")}
                  </h3>
                  {blocked && open && <p className="mt-1">{tr("resolveBeforeMerge")}</p>}
                  {!!gate.paths?.length && (
                    <>
                      <p className="my-2 text-xs text-[var(--muted)]">{tr("conflictPreview")}</p>
                      <ul className="max-h-64 overflow-y-auto j-scrollbar">
                        {gate.paths.map((path, i) => (
                          <li key={i}>
                            {Array.from(path).length < 512 && diff?.files.some((f) => f.path === path) ? (
                              <button
                                className="j-anchor w-full whitespace-pre-wrap"
                                disabled={editing}
                                onClick={() => setJump({ path })}
                              >
                                <bdi>{path}</bdi>
                              </button>
                            ) : (
                              <code className="block py-2 whitespace-pre-wrap">
                                <bdi>{path}</bdi>
                              </code>
                            )}
                          </li>
                        ))}
                      </ul>
                    </>
                  )}
                </section>
              )}
              {requirements.length > 0 && (
                <section className="my-3 space-y-2 border-y border-[var(--line)] py-3 [overflow-wrap:anywhere]">
                  <h3 className="font-semibold">{tr("pathApprovals")}</h3>
                  <ApprovalList items={requirements} />
                  {admin && open && requirements.some((r) => teamName(r.username)) && <CopyTeamLink id={pr.id} />}
                </section>
              )}
              {!auto ? (
                <p>{open ? tr("mergingRequiresManualApprovalChangesOnEither") : tr("thisPullRequestHasEnded")}</p>
              ) : (
                <div className="mt-2 space-y-2">
                  <a className="text-[var(--brand)]" href={`#/run/${pool?.run_id}`}>
                    {tr("automaticMergeQueueViewRunAndLogs")}
                  </a>
                  <p role="status">
                    {!open
                      ? tr("mergeQueueClosed")
                      : pool?.held
                        ? tr("onHoldTheQueueWillSkipThis")
                        : pool?.state !== "Reviewing"
                          ? tr("runStatus", term(pool?.state))
                          : !candidate
                            ? tr("waitingForIndependentApproval")
                            : candidate.job_state === "failed" || candidate.job_state === "cancelled"
                              ? tr("requiredTestsFailedWaitingForRetest")
                              : candidate.awaiting_signatures
                                ? tr("awaitingSignature")
                                : candidate.position === 1
                                  ? tr("firstInQueueVerifying")
                                  : tr("queuePosition", candidate.position)}
                  </p>
                  {candidate && (
                    <>
                      <p>
                        {tr("requiredTests")}
                        {candidate.job_state ? <Chip value={candidate.job_state} /> : tr("notScheduled")}
                      </p>
                      {candidate.job_id && (
                        <p className="font-mono text-xs">
                          {tr("job")} {shortId(candidate.job_id)} {tr("tree")}{" "}
                          {candidate.tree_oid && shortId(candidate.tree_oid)}
                        </p>
                      )}
                      {diff &&
                        (candidate.source_oid !== diff.source_oid || candidate.target_oid !== diff.target_oid) && (
                          <p className="text-[var(--warn)]">{tr("branchesChangedReviewTheDiffAndApprovals")}</p>
                        )}
                    </>
                  )}
                  {admin && open && (
                    <div className="flex flex-wrap gap-2">
                      <button
                        className="j-btn j-btn-sm"
                        disabled={!diff || locked || editing || preventDecision}
                        onClick={() => void decide("comment", pool?.held ? "/unhold" : "/hold")}
                      >
                        {pool?.held ? tr("releaseHold") : tr("hold")}
                      </button>
                      <button
                        className="j-btn j-btn-sm"
                        disabled={!diff || locked || editing || preventDecision || !candidate?.job_id}
                        onClick={() => void decide("comment", "/retest")}
                      >
                        {tr("retest")}
                      </button>
                    </div>
                  )}
                </div>
              )}
            </div>
          </div>
          {(diff || (diffError && open && !pr.source_branch.startsWith("agent/") && pullRequestId)) && (
            <Suspense fallback={<p className="j-muted p-4 text-sm">{tr("loadingDetails")}</p>}>
              <RepositoryChecks
                key={`${pr.id}:${diff?.source_oid}:${diff?.target_oid}:${pr.state}:${pr.edit_revision}`}
                api={api}
                pr={pr}
                source={diff?.source_oid ?? ""}
                target={diff?.target_oid ?? ""}
                locked={locked || editing || changing}
                refreshDiff={() => void refreshDiff()}
              />
            </Suspense>
          )}
          <div className="j-card">
            <CardHead icon="eye" title={tr("reviews")} />
            <div className="p-4 text-[13px]">
              {reviews.length ? (
                reviews.map((r) => (
                  <div
                    data-review-id={r.id}
                    data-current={current(r)}
                    data-decision={r.decision}
                    className={`mb-2 rounded-lg p-3 last:mb-0 ${!current(r) || r.decision === "comment" ? "bg-[var(--bg2)]" : r.decision === "approve" ? "bg-[var(--ok-soft)]" : "bg-[var(--warn-soft)]"}`}
                    key={r.id}
                  >
                    <b>
                      {r.reviewer === "jewel[reviewer]" ? tr("independentReviewer") : r.reviewer} · {term(r.decision)}
                      {diff && !current(r) && tr("olderVersion")}
                    </b>
                    <ReviewBody review={r} jump={current(r) && !editing ? (a) => setJump({ ...a }) : undefined} />
                  </div>
                ))
              ) : (
                <Empty title={tr("noReviewsYet")} detail={tr("submittedReviewsWillAppearHere")} />
              )}
            </div>
          </div>
          {approvalFailed && (
            <div role="alert" className="space-y-2 text-sm text-[var(--bad)]">
              <p>{actionError}</p>
              <button type="button" className="j-btn min-h-11" disabled={busy} onClick={() => void refreshDiff()}>
                {tr("refresh")}
              </button>
            </div>
          )}
          {!open && comment && (
            <textarea readOnly className="j-input min-h-24 py-2 text-sm" aria-label={tr("reviews")} value={comment} />
          )}
          {pr.state === "open" && (
            <>
              <textarea
                ref={editor}
                className="j-input min-h-24 py-2 text-sm"
                aria-label={tr("reviews")}
                disabled={changing || working || uncertain}
                placeholder={tr("writeAReview")}
                value={comment}
                onChange={(event) => setComment(event.target.value)}
              />
              {reserved && <p className="text-sm text-[var(--warn)]">{tr("reservedReviewCommand")}</p>}
              {draftId && !summary.loading && (scope || summary.status === "uncertain") && (
                <SummaryDraftControls
                  status={restored && summary.saved ? "restored" : summary.status}
                  busy={locked || editing || changing}
                  canSave={!preventComment && !!scope}
                  canRestore={!comment && !restored && !!summary.saved}
                  save={() => void saveSummary()}
                  restore={restoreSummary}
                  discard={() => {
                    if (!summary.discard()) return;
                    focusAfterDraft.current = "editor";
                    if (restored) setComment("");
                    setRestored(false);
                    setActionError(null);
                  }}
                  failure={summary.failure}
                />
              )}
              {(!auto || canSign) && (
                <button
                  className="j-btn min-h-11 self-end"
                  disabled={preventComment || editing || changing || !diff || locked}
                  onClick={() => void decide("comment")}
                >
                  {tr("comment")}
                </button>
              )}
              {actionError && !approvalFailed && (
                <p role="alert" className="text-sm text-[var(--bad)]">
                  {actionError}
                </p>
              )}
              {approval && (
                <div className="space-y-2">
                  <button
                    type="button"
                    data-approve-only
                    className="j-btn h-auto min-h-11 w-full whitespace-normal py-2"
                    disabled={preventApproval}
                    onClick={() => void manualDecision("approve")}
                  >
                    <Icon name="check" size={15} />
                    {tr("approveOnly")}
                  </button>
                  {approval.approved && !approvalFailed && (
                    <p role="status" className="text-sm text-[var(--ok)]">{tr("approvedCurrentVersion")}</p>
                  )}
                </div>
              )}
              {chooseMethod && (
                <label className="grid min-w-0 gap-1 text-[13px]">
                  {tr("mergeMethod")}
                  <select
                    className="j-input"
                    aria-label={tr("mergeMethod")}
                    value={method}
                    disabled={editing || changing || working || preventDecision || !diff || blocked}
                    onChange={(e) => setMethod(e.target.value as MergeMethod)}
                  >
                    {Object.entries(mergeLabels).map(([value, label]) => (
                      <option key={value} value={value}>
                        {tr(label)}
                      </option>
                    ))}
                  </select>
                  <span className="text-xs text-[var(--muted)]">{tr(mergeHints[method])}</span>
                </label>
              )}
              <fieldset disabled={locked || editing || changing} className="j-review-actions flex min-w-0 gap-2">
                <button
                  className="j-btn j-btn-danger flex-1"
                  disabled={!diff || busy || preventDecision}
                  onClick={() => void decide("request_changes")}
                >
                  <Icon name="alert" size={15} />
                  {tr("requestChanges")}
                </button>
                {auto && !canSign ? (
                  <button
                    className="j-btn flex-1"
                    disabled={preventComment || !diff || busy}
                    onClick={() => void decide("comment")}
                  >
                    {tr("comment")}
                  </button>
                ) : approval?.approved ? (
                  <button
                    type="button"
                    data-merge-approved
                    className="j-btn flex-1 bg-[var(--ok-fill)] text-white hover:bg-[var(--ok-fill)] hover:brightness-95"
                    disabled={preventMerge}
                    onClick={() => void manualDecision("merge")}
                  >
                    <Icon name="check" size={15} />
                    {tr("mergeApproved")}
                  </button>
                ) : (
                  <button
                    className="j-btn flex-1 bg-[var(--ok-fill)] text-white hover:bg-[var(--ok-fill)] hover:brightness-95"
                    disabled={!diff?.patch || busy || preventDecision || !!gate?.invalid || blocked || (signatureOnly && !canSign)}
                    onClick={() => void decide("approve")}
                  >
                    <Icon name="check" size={15} />
                    {signatureOnly ? term("approve") : tr("approveAndMerge")}
                  </button>
                )}
              </fieldset>
            </>
          )}
        </div>
      </div>
    </>
  );
}
