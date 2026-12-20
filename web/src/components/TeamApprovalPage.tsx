// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useCallback, useState } from "react";
import { ApiError, MessageError, useLanguage, type Message } from "../i18n";
import ApprovalList from "./ApprovalList";
import { Icon } from "./Icon";
import type { Api } from "./JewelApp";
import { teamName, validApproval, type PathApproval } from "./pathApprovals";
import type { DiffSummary } from "./PullRequestPage";
import { validDiffFiles } from "./pullRequests";
import { ReviewDiff } from "./ReviewDiff";
import { CardHead, shortId } from "./RunShared";
import { useResource } from "./useResource";
import { count, text, unique } from "./workflowTriggers";

type TeamApproval = DiffSummary & { policy_revision: number; assignment_revision: string; items: PathApproval[] };
const key = (r: PathApproval) => `${r.username}:${r.pattern}`;

function validSnapshot(value: TeamApproval, id: string) {
  return (
    value?.pr_id === id &&
    count(value.edit_revision) &&
    count(value.policy_revision) &&
    text(value.assignment_revision) && /^[0-9a-f]{64}$/.test(value.assignment_revision) &&
    text(value.source_branch) &&
    text(value.target_branch) &&
    value.source_branch !== value.target_branch &&
    Array.isArray(value.items) &&
    value.items.length > 0 &&
    value.items.every((r) => validApproval(r) && r.platform && teamName(r.username)) &&
    unique(value.items.map(key)) &&
    validDiffFiles(value) &&
    !!value.patch
  );
}

function confirms(next: TeamApproval, before: TeamApproval) {
  const expected = new Set(before.items.map(key));
  return (
    next.edit_revision === before.edit_revision &&
    next.policy_revision === before.policy_revision &&
    next.assignment_revision === before.assignment_revision &&
    next.source_oid === before.source_oid &&
    next.target_oid === before.target_oid &&
    next.source_branch === before.source_branch &&
    next.target_branch === before.target_branch &&
    next.patch === before.patch &&
    next.files.length === before.files.length &&
    next.files.every((file, i) => {
      const prior = before.files[i];
      return (
        file.path === prior.path &&
        file.start === prior.start &&
        file.binary === prior.binary &&
        file.additions === prior.additions &&
        file.deletions === prior.deletions
      );
    }) &&
    next.items.length === expected.size &&
    next.items.every((r) => r.approved && expected.has(key(r)))
  );
}

function failure(status?: number): Message {
  return status === 403 ? "accessDenied" : status === 409 ? "teamApprovalStale" : "couldNotLoadDataTryAgain";
}

export default function TeamApprovalPage({ api, id }: { api: Api; id: string }) {
  const { tr } = useLanguage();
  const url = `/api/v1/pull-requests/${encodeURIComponent(id)}/team-approval`;
  const [revision, reload] = useState(0);
  const [receipt, setReceipt] = useState<TeamApproval>();
  const [notice, setNotice] = useState<Message>();
  const [busy, setBusy] = useState(false);
  const validate = useCallback((value: TeamApproval) => validSnapshot(value, id), [id]);
  const snapshot = useResource(api, url, revision, 15000, validate);
  const diff = receipt ?? snapshot.value;
  const pending = diff?.items.some((r) => !r.approved);

  function refresh(message?: Message) {
    setReceipt(undefined);
    setNotice(message);
    reload((n) => n + 1);
  }

  async function sign() {
    if (busy || !diff || !pending) return;
    const { edit_revision, policy_revision, assignment_revision, source_oid, target_oid } = diff;
    setBusy(true);
    setNotice(undefined);
    try {
      const signal = AbortSignal.timeout(30000);
      const next = await api<TeamApproval>(
        url,
        {
          method: "POST",
          body: JSON.stringify({ expected_revision: edit_revision, policy_revision, assignment_revision, source_oid, target_oid }),
          signal,
        },
        200,
      );
      signal.throwIfAborted();
      if (!validate(next) || !confirms(next, diff)) throw new MessageError("teamApprovalUnknown");
      setReceipt(next);
    } catch (error) {
      // Drop the reviewed snapshot immediately. Only GET can restore the ability to sign.
      const status = error instanceof ApiError ? error.status : undefined;
      refresh(status === 403 || status === 409 ? failure(status) : "teamApprovalUnknown");
    } finally {
      setBusy(false);
    }
  }

  const readError = snapshot.error && failure(snapshot.status);
  return (
    <div className="min-w-0 space-y-4 text-sm">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h1 className="text-[25px] font-bold">
          {tr("teamApproval")} <span className="text-[var(--faint)]">#{shortId(id)}</span>
        </h1>
        <button className="j-btn min-h-11" disabled={busy || (!diff && !snapshot.error)} onClick={() => refresh()}>
          <Icon name="rotate" size={16} /> {tr("refreshDiff")}
        </button>
      </div>
      {(notice || readError) && (
        <div role="alert" className="space-y-1 text-[var(--bad)]">
          {notice && notice !== readError && <p>{tr(notice)}</p>}
          {readError && <p>{tr(readError)}</p>}
        </div>
      )}
      {!diff && !snapshot.error && <p role="status">{tr("loadingBranchDiff")}</p>}
      {diff && (
        <>
          <div className="j-card grid gap-4 p-4 min-[820px]:grid-cols-2">
            {(["source", "target"] as const).map((side) => (
              <div key={side} className="min-w-0">
                <p className="flex items-center gap-2 text-xs text-[var(--muted)]">
                  <Icon name="branch" size={15} /> {tr(side === "source" ? "sourceBranch" : "targetBranch")}
                </p>
                <bdi className="my-1 block font-semibold">{diff[`${side}_branch`]}</bdi>
                <code className="select-all text-xs text-[var(--muted)]">{diff[`${side}_oid`]}</code>
              </div>
            ))}
          </div>
          <section className="j-card">
            <CardHead icon="shield" title={tr("pathApprovals")} link={tr("policyCurrent", diff.policy_revision)} />
            <div className="space-y-3 p-4" aria-live="polite">
              <ApprovalList items={diff.items} />
              {pending && (
                <button className="j-btn j-btn-primary min-h-11" disabled={busy} onClick={sign}>
                  <Icon name="check" size={16} /> {tr("signTeamApproval")}
                </button>
              )}
            </div>
          </section>
          <section className="j-card overflow-hidden">
            <CardHead icon="file" title={tr("changedFiles")} link={String(diff.files.length)} />
            <ReviewDiff diff={diff} />
          </section>
        </>
      )}
    </div>
  );
}
