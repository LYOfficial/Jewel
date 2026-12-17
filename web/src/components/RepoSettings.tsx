// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useEffect, useState, type FormEvent } from "react";
import { asError, useFeedback, useLanguage } from "../i18n";
import type { Api, DataState, ModelSelection, Repository } from "./JewelApp";
import { CardHead, Empty, Field } from "./RunShared";
import Webhooks from "./Webhooks";

function PathPolicyEditor({ endpoint, api }: { endpoint: string; api: Api }) {
  type Policy = { revision: number; rules: string };
  const { tr } = useLanguage();
  const [policy, setPolicy] = useState<Policy | null>(null);
  const [rules, setRules] = useState("");
  const [error, setError] = useFeedback();
  const [busy, setBusy] = useState(false);
  const [saved, setSaved] = useState(false);
  useEffect(() => {
    const controller = new AbortController();
    void api<Policy>(endpoint, { signal: controller.signal })
      .then((value) => {
        if (controller.signal.aborted) return;
        setPolicy(value);
        setRules(value.rules);
      })
      .catch((err) => {
        if (!controller.signal.aborted) setError(asError(err));
      });
    return () => controller.abort();
  }, [api, endpoint]);
  async function save(event: FormEvent) {
    event.preventDefault();
    if (!policy || busy) return;
    setBusy(true);
    setError(null);
    setSaved(false);
    try {
      const next = await api<Policy>(endpoint, {
        method: "PUT",
        body: JSON.stringify({ revision: policy.revision, rules }),
      });
      setPolicy(next);
      setRules(next.rules);
      setSaved(true);
    } catch (err) {
      setError(asError(err));
    } finally {
      setBusy(false);
    }
  }
  return (
    <form id="repo-policy" tabIndex={-1} className="j-card scroll-mt-20" onSubmit={save}>
      <CardHead title={tr("pathApprovals")} />
      <div className="space-y-3 p-5 text-sm">
        <p className="text-[var(--muted)] [overflow-wrap:anywhere]">{tr("pathApprovalHelp")}</p>
        <textarea
          className="j-input min-h-28 font-mono"
          aria-label={tr("pathApprovals")}
          spellCheck={false}
          disabled={!policy || busy}
          value={rules}
          placeholder="src/ @admin"
          onChange={(e) => {
            setRules(e.target.value);
            setSaved(false);
          }}
        />
        {error && (
          <p role="alert" className="text-[var(--bad)]">
            {error}
          </p>
        )}
        <button className="j-btn j-btn-primary" disabled={!policy || busy || rules === policy.rules}>
          {tr("saveChanges")}
        </button>
        {saved && (
          <span role="status" className="ml-3 text-[var(--ok)]">
            {tr("pathPolicySaved")}
          </span>
        )}
      </div>
    </form>
  );
}
export default function RepoSettings({
  repo,
  data,
  api,
}: {
  repo: Repository;
  data: Pick<DataState, "models" | "identity" | "organizations">;
  api: Api;
}) {
  const { tr } = useLanguage();
  const endpoint = `/api/v1/repositories/${repo.owner}/${repo.name}/models`;
  const [coder, setCoder] = useState("");
  const [reviewer, setReviewer] = useState("");
  const [busy, setBusy] = useState(true);
  const [ready, setReady] = useState(false);
  const [attempt, retry] = useState(0);
  const admin = !!data.identity?.is_superadmin;
  const [saved, setSaved] = useState(false);
  const [error, setError] = useFeedback();
  const scopes = ["instance", `repository:${repo.owner}/${repo.name}`];
  if (data.organizations.some((o) => o.slug === repo.owner)) scopes.push(`organization:${repo.owner}`);
  const eligible = data.models.filter(
    (m) => scopes.includes(m.scope) && ["openai_compatible", "anthropic"].includes(m.protocol),
  );
  useEffect(() => {
    const controller = new AbortController();
    void api<{ items: ModelSelection[] }>(endpoint, {
      signal: AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]),
    })
      .then(({ items }) => {
        if (controller.signal.aborted) return;
        setCoder(items.find((m) => m.role === "coder")?.model_id ?? "");
        setReviewer(items.find((m) => m.role === "reviewer")?.model_id ?? "");
        setReady(true);
      })
      .catch((e) => {
        if (!controller.signal.aborted) setError(asError(e));
      })
      .finally(() => {
        if (!controller.signal.aborted) setBusy(false);
      });
    return () => controller.abort();
  }, [api, endpoint, attempt]);
  async function save(e: FormEvent) {
    e.preventDefault();
    if (!admin || !ready || !coder || busy) return;
    setBusy(true);
    setError("");
    setSaved(false);
    try {
      await api(endpoint, { method: "PUT", body: JSON.stringify({ coder, reviewer: reviewer || null }) });
      setSaved(true);
    } catch (e) {
      setError(asError(e));
    } finally {
      setBusy(false);
    }
  }
  const options = eligible.map((m) => (
    <option value={m.id} key={m.id}>
      {m.name} · {m.model} · {m.harness}
    </option>
  ));
  const sections = [
    ["repo-general", tr("repositorySettings")],
    ["repo-models", tr("agentModels")],
    ...(admin
      ? [
          ["repo-policy", tr("pathApprovals")],
          ["repo-hooks", tr("hooksTitle")],
        ]
      : []),
    ...(repo.can_manage_members
      ? [
          ["repo-access", tr("visibility")],
          ["repo-members", tr("repoMembers")],
        ]
      : []),
  ];
  return (
    <>
      <nav
        aria-label={tr("repositorySettings")}
        className="flex min-w-0 gap-1 overflow-x-auto min-[960px]:sticky min-[960px]:top-20 min-[960px]:row-span-2 min-[960px]:flex-col min-[960px]:self-start"
      >
        {sections.map(([target, label]) => (
          <button
            key={target}
            type="button"
            className="min-h-11 shrink-0 rounded-lg px-3 text-left text-sm font-semibold text-[var(--muted)] hover:bg-[var(--brand-soft)] hover:text-[var(--brand)]"
            onClick={() => {
              const section = document.getElementById(target);
              section?.focus({ preventScroll: true });
              section?.scrollIntoView({ block: "start" });
            }}
          >
            {label}
          </button>
        ))}
      </nav>
      <div className="grid min-w-0 gap-4">
        <div id="repo-general" tabIndex={-1} className="j-card scroll-mt-20">
          <CardHead title={tr("repositorySettings")} />
          <div className="grid gap-4 p-[18px] min-[720px]:grid-cols-2">
            <div>
              <h3 className="font-semibold">{tr("defaultBranchLabel")}</h3>
              <p className="mt-1 text-sm text-[var(--muted)]">
                {tr("thisRepositorySDefaultBranchIs")} <b>{repo?.default_branch ?? "main"}</b>
                {tr("period")}
              </p>
            </div>
            <div>
              <h3 className="font-semibold">{tr("mergePolicy")}</h3>
              <p className="mt-1 text-sm text-[var(--muted)]">{tr("manualApprovalIsRequiredByDefaultFor")}</p>
            </div>
          </div>
        </div>
        <form
          id="repo-models"
          tabIndex={-1}
          className="j-card scroll-mt-20"
          onSubmit={save}
          onChange={() => setSaved(false)}
        >
          <CardHead title={tr("agentModels")} icon="cpu" link={tr("manageModels")} href="#/models" />
          <div className="space-y-4 p-5 text-sm">
            <p className="text-[var(--muted)]">{tr("changesApplyOnlyToNewRunsExisting")}</p>
            {error && (
              <p role="alert" className="text-[var(--bad)]">
                {error}
              </p>
            )}
            {!ready && !busy ? (
              <button
                type="button"
                className="j-btn"
                onClick={() => {
                  setBusy(true);
                  setError(null);
                  retry((n) => n + 1);
                }}
              >
                {tr("retry")}
              </button>
            ) : !eligible.length ? (
              <Empty
                title={tr("noModelsAvailable")}
                action={
                  <a className="j-btn" href="#/models">
                    {tr("addAModel")}
                  </a>
                }
              />
            ) : (
              <>
                <Field label={tr("codingAgent")}>
                  <select
                    required
                    disabled={busy || !admin}
                    className="j-input"
                    value={coder}
                    onChange={(e) => setCoder(e.target.value)}
                  >
                    <option value="">{tr("selectModel")}</option>
                    {options}
                  </select>
                </Field>
                <Field label={tr("independentReviewer")}>
                  <select
                    disabled={busy || !admin}
                    className="j-input"
                    value={reviewer}
                    onChange={(e) => setReviewer(e.target.value)}
                  >
                    <option value="">{tr("manualReviewOnly")}</option>
                    {options}
                  </select>
                </Field>
                {admin ? (
                  <button disabled={!coder || busy} className="j-btn j-btn-primary">
                    {tr("saveAssignments")}
                  </button>
                ) : (
                  <p>{tr("signInAsASuperAdministratorTo")}</p>
                )}
                {saved && (
                  <span role="status" className="ml-3 text-[var(--ok)]">
                    {tr("assignmentsSaved")}
                  </span>
                )}
              </>
            )}
          </div>
        </form>
        {admin && (
          <PathPolicyEditor
            key={repo.id}
            api={api}
            endpoint={`/api/v1/repositories/${repo.owner}/${repo.name}/path-approvals`}
          />
        )}
        {admin && <Webhooks key={repo.id} api={api} repository={repo.id} />}
      </div>
    </>
  );
}
