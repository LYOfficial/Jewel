// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useState, type FormEvent } from "react";
import { ApiError, asError, useFeedback, useLanguage } from "../i18n";
import type { Api, PullDraft, PullRequest, Repository } from "./JewelApp";
import { Field, shortId } from "./RunShared";
import { useResource } from "./useResource";

export default function NewPullRequest({
  api,
  repo,
  initial,
  onCreated,
  onClose,
}: {
  api: Api;
  repo: Repository;
  initial: PullDraft;
  onCreated: (pr: PullRequest) => void;
  onClose: () => void;
}) {
  const { tr } = useLanguage();
  const branches = useResource<{ items: { name: string; object_id: string }[] }>(
    api,
    `/api/v1/repositories/${repo.owner}/${repo.name}/branches`,
    undefined,
    15000,
  );
  const choices = branches.value?.items.filter((b) => !b.name.startsWith("agent/")) ?? [];
  const [source, setSource] = useState(initial.source);
  const [target, setTarget] = useState(initial.target ?? repo.default_branch);
  const [error, setError] = useFeedback();
  const [busy, setBusy] = useState(false);
  const [uncertain, setUncertain] = useState(false);
  const valid = !uncertain && source !== target && [source, target].every((ref) => choices.some((b) => b.name === ref));
  async function create(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!valid || busy) return;
    const fields = new FormData(event.currentTarget);
    const title = String(fields.get("title")).trim();
    const body = fields.get("body");
    setBusy(true);
    setError("");
    try {
      const pr = await api<PullRequest>(
        "/api/v1/pull-requests",
        {
          method: "POST",
          signal: AbortSignal.timeout(15000),
          body: JSON.stringify({
            owner: repo.owner,
            repository: repo.name,
            source_branch: source,
            target_branch: target,
            title,
            body,
          }),
        },
        201,
      );
      if (
        !pr?.id ||
        typeof pr.id !== "string" ||
        pr.repository_id !== repo.id ||
        pr.source_branch !== source ||
        pr.target_branch !== target ||
        pr.state !== "open" ||
        pr.title !== title ||
        pr.body !== body
      )
        throw new Error();
      onCreated(pr);
    } catch (e) {
      if (e instanceof ApiError && e.status >= 400 && e.status < 500 && e.status !== 408) setError(asError(e));
      else {
        setUncertain(true);
        setError("pullUnconfirmed");
      }
      setBusy(false);
    }
  }
  const options = choices.map((b) => (
    <option key={b.name} value={b.name}>
      {b.name} · {shortId(b.object_id)}
    </option>
  ));
  return (
    <div className="fixed inset-0 z-[100] flex items-center justify-center bg-slate-950/50 p-5 backdrop-blur-sm">
      <form
        role="dialog"
        aria-label={tr("newPullRequest")}
        className="j-card max-h-[92dvh] w-full max-w-[600px] space-y-4 overflow-auto p-5"
        onSubmit={create}
        onKeyDown={(e) => {
          if (e.key === "Escape" && !busy) onClose();
        }}
      >
        <h2 className="text-[17px] font-bold">
          {tr("newPullRequestFor")} {repo.owner}/{repo.name}
        </h2>
        {branches.error || error ? (
          <p className="text-sm text-[var(--bad)]" role="alert">
            {branches.error || error}
          </p>
        ) : null}
        {!branches.value ? (
          !branches.error && <p>{tr("loadingBranches")}</p>
        ) : choices.length < 2 ? (
          <p>{tr("chooseTwoDifferentNonAgentBranchesYou")}</p>
        ) : (
          <fieldset disabled={busy || uncertain} className="min-w-0 space-y-4">
            <div className="grid grid-cols-2 gap-3 max-[620px]:grid-cols-1">
              <Field label={tr("sourceBranch")}>
                <select className="j-input" required value={source} onChange={(e) => setSource(e.target.value)}>
                  <option value="">{tr("selectBranch")}</option>
                  {options}
                </select>
              </Field>
              <Field label={tr("targetBranch")}>
                <select className="j-input" required value={target} onChange={(e) => setTarget(e.target.value)}>
                  <option value="">{tr("selectBranch")}</option>
                  {options}
                </select>
              </Field>
            </div>
            {source === target && (
              <p className="text-sm text-[var(--warn)]">{tr("chooseDifferentSourceAndTargetBranches")}</p>
            )}
            <Field label={tr("title")}>
              <input className="j-input" required autoFocus name="title" maxLength={200} defaultValue={initial.title} />
            </Field>
            <Field label={tr("description")}>
              <textarea className="j-input min-h-24 py-2" name="body" defaultValue={initial.body} />
            </Field>
          </fieldset>
        )}
        <div className="flex justify-end gap-2">
          <button className="j-btn" disabled={busy} type="button" onClick={onClose}>
            {tr("cancel")}
          </button>
          <button className="j-btn j-btn-primary" type="submit" disabled={!valid || busy}>
            {tr("create")}
          </button>
        </div>
      </form>
    </div>
  );
}
