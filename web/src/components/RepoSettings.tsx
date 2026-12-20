// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useCallback, useState, type FormEvent } from "react";
import { ApiError, MessageError, useFeedback, useLanguage } from "../i18n";
import type { Api, DataState, ModelSelection, Repository } from "./JewelApp";
import { type Bindings, modelProtocols, sameModels, validBindings, validProfile } from "./modelBindings";
import { CardHead, Empty, Field } from "./RunShared";
import Webhooks from "./Webhooks";
import { useResource } from "./useResource";
import { validBranches } from "./repositoryRead";
import RepositoryRename from "./RepositoryRename";
import { TrashSettings } from "./RepositoryTrash";
import { policyReviewer } from "./pathApprovals";

type Policy = { revision: number; rules: string };
const bytes = (s: string) => new TextEncoder().encode(s).length;

// The server removes comments, sorts on (pattern, username) and deduplicates.
// Compare entries, not line positions or locale-dependent sort order.
function policyEntries(text: string, organization?: string) {
  if (typeof text !== "string" || bytes(text) > 32768) return;
  const entries = new Set<string>();
  for (const raw of text.split("\n")) {
    const [pattern, user, extra] = raw.match(/\P{White_Space}+/gu) ?? [];
    if (!pattern || pattern.startsWith("#")) continue;
    if (
      extra ||
      !user?.startsWith("@") ||
      !policyReviewer(user.slice(1), organization) ||
      bytes(pattern) > 512 ||
      /\p{Cc}/u.test(pattern) ||
      (pattern !== "*" &&
        (/[?*\[\]\\]/.test(pattern) ||
          pattern
            .replace(/\/$/, "")
            .split("/")
            .some((p) => !p || p === "." || p === "..")))
    )
      return;
    entries.add(`${pattern} ${user}`);
    if (entries.size > 128) return;
  }
  return entries;
}

function validPolicy(value: Policy, organization?: string) {
  if (!Number.isSafeInteger(value?.revision) || value.revision < 0 || (!value.revision && value.rules !== ""))
    return false;
  const entries = policyEntries(value.rules, organization);
  return !!entries && [...entries].join("\n") === value.rules;
}

function PathPolicyEditor({ endpoint, api, organization }: { endpoint: string; api: Api; organization?: string }) {
  const { tr } = useLanguage();
  const [attempt, refresh] = useState(0);
  const [minimum, setMinimum] = useState(0);
  const validate = useCallback(
    (value: Policy) => validPolicy(value, organization) && value.revision >= minimum,
    [minimum, organization],
  );
  const snapshot = useResource<Policy>(api, endpoint, attempt, 15000, validate);
  const [receipt, setReceipt] = useState<Policy>();
  const [draft, edit] = useState<string>();
  const [compare, setCompare] = useState(false);
  const [error, setError] = useFeedback();
  const [busy, setBusy] = useState(false);
  const policy = receipt ?? snapshot.value;
  const rules = draft ?? policy?.rules ?? "";
  const locked = !policy || busy || compare;
  function resume(adopt: boolean) {
    if (adopt) edit(undefined);
    setCompare(false);
    setError(null);
  }
  async function save(event: FormEvent) {
    event.preventDefault();
    if (locked || rules === policy.rules) return;
    const entries = policyEntries(rules, organization);
    if (!entries) {
      setError(new ApiError("invalid value: path approval rules", 400));
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const next = await api<Policy>(
        endpoint,
        {
          method: "PUT",
          body: JSON.stringify({ revision: policy.revision, rules }),
          signal: AbortSignal.timeout(15000),
        },
        200,
      );
      if (
        !validPolicy(next, organization) ||
        next.revision !== policy.revision + 1 ||
        (next.rules ? next.rules.split("\n") : []).some((line) => !entries.delete(line)) ||
        entries.size
      )
        throw new MessageError("policyUnconfirmed");
      setReceipt(next);
      edit(undefined);
    } catch (err) {
      if (err instanceof ApiError && err.status >= 400 && err.status < 500 && ![403, 408, 409].includes(err.status)) {
        setError(err);
        return;
      }
      setError(
        err instanceof ApiError && [403, 409].includes(err.status)
          ? err
          : err instanceof MessageError && err.key === "sessionChanged"
            ? err
            : "policyUnconfirmed",
      );
      setCompare(true);
      setReceipt(undefined);
      setMinimum(policy.revision + (err instanceof ApiError && err.code === "path_policy_changed" ? 1 : 0));
      refresh((n) => n + 1);
    } finally {
      setBusy(false);
    }
  }
  return (
    <form id="repo-policy" tabIndex={-1} className="j-card scroll-mt-20" onSubmit={save}>
      <CardHead title={tr("pathApprovals")} />
      <div className="space-y-3 p-5 text-sm">
        <p id="policy-help" className="text-[var(--muted)] [overflow-wrap:anywhere]">
          {tr("pathApprovalHelp")} {organization && tr("teamRuleHelp", organization)}
        </p>
        <textarea
          className="j-input min-h-28 font-mono"
          aria-label={tr("pathApprovals")}
          spellCheck={false}
          readOnly={locked}
          aria-describedby="policy-help policy-feedback"
          value={rules}
          placeholder={organization ? `src/ @${organization}/team` : "src/ @admin"}
          autoCapitalize="none"
          autoCorrect="off"
          onChange={(e) => {
            edit(e.target.value);
            setError(null);
          }}
        />
        <div id="policy-feedback" className="space-y-2 [overflow-wrap:anywhere]">
          {error && (
            <p role="alert" className="text-[var(--bad)]">
              {error}
            </p>
          )}
          {snapshot.error ? (
            <div role="alert" className="flex flex-wrap items-center gap-2 text-[var(--bad)]">
              {snapshot.error}
              <button type="button" className="j-btn max-[821px]:min-h-11" onClick={() => refresh((n) => n + 1)}>
                {tr("retry")}
              </button>
            </div>
          ) : !policy ? (
            <p role="status">{tr("loadingDetails")}</p>
          ) : (
            compare && (
              <div className="space-y-2 rounded-lg bg-[var(--bg2)] p-3">
                <b>{tr("policyCurrent", policy.revision)}</b>
                <pre className="max-h-48 overflow-auto whitespace-pre-wrap text-xs" tabIndex={0}>
                  {policy.rules || tr("noneLabel")}
                </pre>
                <div className="flex flex-wrap gap-2">
                  <button type="button" className="j-btn max-[821px]:min-h-11" onClick={() => resume(true)}>
                    {tr("adoptLatest")}
                  </button>
                  {rules !== policy.rules && (
                    <button type="button" className="j-btn max-[821px]:min-h-11" onClick={() => resume(false)}>
                      {tr("policyKeepDraft")}
                    </button>
                  )}
                </div>
              </div>
            )
          )}
        </div>
        <button className="j-btn j-btn-primary max-[821px]:min-h-11" disabled={locked || rules === policy.rules}>
          {tr("saveChanges")}
        </button>
        {receipt && draft === undefined && (
          <span role="status" className="ml-3 text-[var(--ok)]">
            {tr("pathPolicySaved")}
          </span>
        )}
      </div>
    </form>
  );
}
type Catalog = { items: DataState["models"] };
function validCatalog(value: Catalog) {
  return (
    Array.isArray(value?.items) &&
    new Set(value.items.map((m) => m?.id)).size === value.items.length &&
    value.items.every((m) =>
      [m?.id, m?.name, m?.scope, m?.model, m?.protocol, m?.harness].every((s) => typeof s === "string" && !!s.trim()),
    )
  );
}

type Change = {
  repository_id: string;
  previous: string;
  previous_oid: string;
  target: string;
  target_oid: string;
  revision: string;
};
const digest = (value: unknown) => typeof value === "string" && /^[a-f0-9]{64}$/.test(value);

function DefaultBranch({ repo, api, refresh }: { repo: Repository; api: Api; refresh: () => Promise<void> }) {
  const { tr } = useLanguage();
  const [open, setOpen] = useState(false);
  const [attempt, retry] = useState(0);
  const [target, choose] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useFeedback();
  const [saved, setSaved] = useState("");
  const endpoint = `/api/v1/repositories/${repo.id}/default-branch`;
  const list = useResource(
    api,
    open ? `/api/v1/repositories/${repo.owner}/${repo.name}/branches` : undefined,
    JSON.stringify([repo.default_branch, attempt]),
    15000,
    validBranches,
  );
  const items = list.value?.items ?? [];
  const current = items.find((b) => b.name === repo.default_branch);
  const choices = items.filter(
    (b) =>
      b !== current &&
      !/^(?:agent(?:\/|$)|HEAD$|-)|\s/u.test(b.name) &&
      [...b.name].length <= 128 &&
      b.name.split("/").every((part) => bytes(part) <= 250),
  );
  const next = choices.find((b) => b.name === target);
  const validate = useCallback(
    (pin: Change) =>
      !!current &&
      !!next &&
      pin?.repository_id === repo.id &&
      pin.previous === current.name &&
      pin.previous_oid === current.object_id &&
      pin.target === next.name &&
      pin.target_oid === next.object_id &&
      digest(pin.revision) &&
      Object.keys(pin).length === 6,
    [current, next, repo.id],
  );
  const preview = useResource(
    api,
    current && next ? endpoint + "?" + new URLSearchParams({ target }) : undefined,
    attempt,
    15000,
    validate,
  );
  const pin = preview.value;
  const failure = error || list.error || preview.error;
  function reset(editing: boolean) {
    choose("");
    setError(null);
    setSaved("");
    setOpen(editing);
    retry((n) => n + 1);
  }
  async function save() {
    if (!pin || busy || failure || !validate(pin)) return;
    setBusy(true);
    try {
      const signal = AbortSignal.timeout(15000);
      const receipt = await api<{ change: Change; revision: string }>(
        endpoint,
        { method: "PUT", body: JSON.stringify(pin), signal },
        200,
      );
      signal.throwIfAborted();
      if (
        !validate(receipt?.change) ||
        receipt.change.revision !== pin.revision ||
        !digest(receipt.revision) ||
        receipt.revision === pin.revision
      )
        throw new MessageError("branchUnconfirmed");
      reset(false);
      setSaved(pin.target);
    } catch (err) {
      reset(true);
      setError(err instanceof ApiError && [400, 403, 409, 429, 507].includes(err.status) ? err : "branchUnconfirmed");
    } finally {
      await refresh();
      setBusy(false);
    }
  }
  return (
    <div className="min-w-0 space-y-2 text-sm [overflow-wrap:anywhere]">
      <div className="flex flex-wrap items-center gap-2">
        <h3 className="font-semibold">{tr("defaultBranchLabel")}</h3>
        <bdi className="rounded-md bg-[var(--brand-soft)] px-2 py-1 font-mono text-[var(--brand)]">
          {repo.default_branch}
        </bdi>
        {!open && (
          <button
            type="button"
            className="j-btn j-btn-sm max-[821px]:min-h-11"
            disabled={busy}
            onClick={() => reset(true)}
          >
            {tr("switchDefault")}
          </button>
        )}
      </div>
      {saved &&
        !busy &&
        (saved === repo.default_branch ? (
          <p role="status">{tr("defaultSaved", saved)}</p>
        ) : (
          <p role="alert">{tr("branchUnconfirmed")}</p>
        ))}
      {open && (
        <>
          {failure ? (
            <p role="alert" className="text-[var(--bad)]">
              {failure}
            </p>
          ) : !list.value ? (
            <p role="status">{tr("loadingBranches")}</p>
          ) : !current || !choices.length ? (
            <p>{tr("chooseTwoDifferentNonAgentBranchesYou")}</p>
          ) : (
            <>
              <select
                value={target}
                className="j-input w-full min-w-0 max-w-full"
                aria-label={tr("targetBranch")}
                disabled={busy}
                onChange={(e) => {
                  choose(e.target.value);
                  retry((n) => n + 1);
                }}
              >
                <option value="">{tr("selectBranch")}</option>
                {choices.map((b) => (
                  <option key={b.name} value={b.name}>
                    {b.name}
                  </option>
                ))}
              </select>
              {next &&
                (pin && validate(pin) ? (
                  <div aria-live="polite" className="space-y-2 rounded-lg bg-[var(--bg2)] p-3">
                    {[current, next].map((b) => (
                      <div key={b.name} className="flex flex-wrap items-center justify-between gap-1">
                        <span>
                          {tr(b === current ? "currentBranch" : "targetBranch")} · <bdi>{b.name}</bdi>
                        </span>
                        <code title={b.object_id}>{b.object_id.slice(0, 12)}</code>
                      </div>
                    ))}
                    <p className="text-[var(--muted)]">{tr("defaultImpact")}</p>
                  </div>
                ) : (
                  <p role="status">{tr("loadingDetails")}</p>
                ))}
            </>
          )}
          <div className="flex flex-wrap gap-2">
            <button className="j-btn max-[821px]:min-h-11" disabled={busy} onClick={() => reset(false)}>
              {tr("cancel")}
            </button>
            {failure || (list.value && (!current || !choices.length)) ? (
              <button
                className="j-btn max-[821px]:min-h-11"
                disabled={busy}
                onClick={() => {
                  reset(true);
                  void refresh();
                }}
              >
                {tr("refresh")}
              </button>
            ) : (
              <button
                className="j-btn j-btn-primary max-[821px]:min-h-11"
                disabled={busy || !pin || !validate(pin)}
                onClick={save}
              >
                {tr("confirmAction", tr("switchDefault"))}
              </button>
            )}
          </div>
        </>
      )}
    </div>
  );
}

export default function RepoSettings({
  repo,
  data,
  api,
  refresh,
  onRenamed,
  onTrashed,
}: {
  repo: Repository;
  data: Pick<DataState, "identity" | "organizations">;
  api: Api;
  refresh: () => Promise<void>;
  onRenamed: (next: Repository) => void;
  onTrashed: () => void;
}) {
  const { tr, term } = useLanguage();
  const endpoint = `/api/v1/repositories/${repo.owner}/${repo.name}/models`;
  const [draft, edit] = useState<{ coder: string; reviewer: string }>();
  const [busy, setBusy] = useState(false);
  const [compare, setCompare] = useState<ModelSelection[]>();
  const [receipt, setReceipt] = useState<Bindings>();
  const [attempt, retry] = useState(0);
  const admin = !!data.identity?.is_superadmin;
  const humanAdmin = data.identity?.is_superadmin === true && data.identity.user.kind === "human";
  const [error, setError] = useFeedback();
  const validate = useCallback((value: Bindings) => validBindings(value, repo.id), [repo.id]);
  const snapshot = useResource(api, endpoint, attempt, 15000, validate);
  // Refresh candidates too: a Harness can change independently of a binding.
  const catalog = useResource(api, "/api/v1/models", `${endpoint}:${attempt}`, 15000, validCatalog);
  const current = receipt ?? snapshot.value;
  const coder = draft?.coder ?? current?.items[0]?.model_id ?? "";
  const reviewer = draft?.reviewer ?? current?.items[1]?.model_id ?? "";
  const scopes = ["instance", `repository:${repo.owner}/${repo.name}`];
  const organization = data.organizations.find((o) => o.slug === repo.owner)?.slug;
  if (organization) scopes.push(`organization:${organization}`);
  const eligible = (catalog.value?.items ?? []).filter(
    (m) => scopes.includes(m.scope) && modelProtocols.includes(m.protocol),
  );
  const mismatch =
    catalog.value &&
    current?.items.some(
      (m) =>
        !eligible.some(
          (p) => m.model_id === p.id && m.model === p.model && m.protocol === p.protocol && m.harness === p.harness,
        ),
    );
  const failure = snapshot.error || catalog.error || (mismatch && tr("couldNotLoadDataTryAgain"));
  const locked = busy || !admin || !!compare || !current || !catalog.value || !!failure;
  const items = [coder, reviewer].flatMap((id, index) => {
    const profile = eligible.find((m) => m.id === id);
    if (!profile) return [];
    const { model, protocol, harness } = profile;
    return [{ role: index ? "reviewer" : "coder", model_id: id, model, protocol, harness }];
  });
  const changed =
    !!draft &&
    !!coder &&
    items.length === (reviewer ? 2 : 1) &&
    items.every(validProfile) &&
    !!current &&
    !sameModels(items, current.items);
  function resume(adopt: boolean) {
    if (adopt) edit(undefined);
    setError(null);
    setCompare(undefined);
  }
  async function save(e: FormEvent) {
    e.preventDefault();
    if (locked || !changed || !current) return;
    setBusy(true);
    setError("");
    try {
      const next = await api<Bindings>(
        endpoint,
        {
          method: "PUT",
          signal: AbortSignal.timeout(15000),
          body: JSON.stringify({ expected_revision: current.revision, items }),
        },
        200,
      );
      if (!validate(next) || next.revision === current.revision || !sameModels(items, next.items))
        throw new MessageError("bindingsUnconfirmed");
      setReceipt(next);
      edit(undefined);
    } catch (err) {
      if (
        err instanceof ApiError &&
        err.status >= 400 &&
        err.status < 500 &&
        ![400, 403, 408, 409].includes(err.status)
      ) {
        setError(err);
        return;
      }
      setError(
        err instanceof ApiError && [400, 403, 409].includes(err.status)
          ? err
          : err instanceof MessageError && err.key === "sessionChanged"
            ? err
            : "bindingsUnconfirmed",
      );
      setCompare(items);
      setReceipt(undefined);
      retry((n) => n + 1);
    } finally {
      setBusy(false);
    }
  }
  function profileLabel({ model, protocol, harness }: Pick<ModelSelection, "model" | "protocol" | "harness">) {
    return protocol === "openai_responses" ? `${model} · ${term(protocol)} · ${harness}` : `${model} · ${harness}`;
  }
  const options = eligible.map((m) => (
    <option value={m.id} key={m.id}>
      {m.name} · {profileLabel(m)}
    </option>
  ));
  function selection(id: string) {
    const profile = eligible.find((m) => m.id === id);
    return profile?.protocol === "openai_responses" ? (
      <small className="block text-[var(--muted)] [overflow-wrap:anywhere]">
        {profile.name} · {profileLabel(profile)}
      </small>
    ) : null;
  }
  function describe(profiles: ModelSelection[]) {
    return profiles.length ? (
      profiles.map((m) => (
        <p key={m.role}>
          {tr(m.role === "coder" ? "codingAgent" : "independentReviewer")} ·{" "}
          {eligible.find((p) => p.id === m.model_id)?.name ?? m.model_id} · {profileLabel(m)}
        </p>
      ))
    ) : (
      <p>{tr("notLinked")}</p>
    );
  }
  const sections = [
    ["repo-general", tr("repositorySettings")],
    ...(humanAdmin ? [["repo-rename", tr("renameRepository")]] : []),
    ["repo-models", tr("agentModels")],
    ...(admin
      ? [
          ["repo-policy", tr("pathApprovals")],
          ["repo-hooks", tr("hooksTitle")],
        ]
      : []),
    ...(humanAdmin ? [["repo-trash", tr("trashRepository")]] : []),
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
            <DefaultBranch repo={repo} api={api} refresh={refresh} />
            <div>
              <h3 className="font-semibold">{tr("mergePolicy")}</h3>
              <p className="mt-1 text-sm text-[var(--muted)]">{tr("manualApprovalIsRequiredByDefaultFor")}</p>
            </div>
          </div>
        </div>
        {humanAdmin && <RepositoryRename repo={repo} api={api} onRenamed={onRenamed} />}
        <form
          id="repo-models"
          tabIndex={-1}
          className="j-card scroll-mt-20"
          onSubmit={save}
          onChange={() => setError(null)}
        >
          <CardHead title={tr("agentModels")} icon="cpu" link={tr("manageModels")} href="#/models" />
          <div className="space-y-4 p-5 text-sm">
            <p className="text-[var(--muted)]">{tr("changesApplyOnlyToNewRunsExisting")}</p>
            {error && (
              <p role="alert" className="text-[var(--bad)]">
                {error}
              </p>
            )}
            {failure ? (
              <div role="alert" className="flex flex-wrap items-center gap-2 text-[var(--bad)]">
                {failure}
                <button type="button" className="j-btn" onClick={() => retry((n) => n + 1)}>
                  {tr("retry")}
                </button>
              </div>
            ) : !current || !catalog.value ? (
              <p role="status">{tr("loadingDetails")}</p>
            ) : (
              compare && (
                <div className="space-y-2 rounded-lg bg-[var(--bg2)] p-3 [overflow-wrap:anywhere]">
                  <b>{tr("bindingsCurrent")}</b>
                  {describe(current.items)}
                  <b>{tr("bindingsDraft")}</b>
                  {describe(compare)}
                  <div className="flex flex-wrap gap-2">
                    <button type="button" className="j-btn max-[821px]:min-h-11" onClick={() => resume(true)}>
                      {tr("adoptLatest")}
                    </button>
                    {!sameModels(current.items, compare) && (
                      <button type="button" className="j-btn max-[821px]:min-h-11" onClick={() => resume(false)}>
                        {tr("policyKeepDraft")}
                      </button>
                    )}
                  </div>
                </div>
              )
            )}
            {!eligible.length && !draft && !current?.items.length ? (
              current &&
              catalog.value &&
              !failure && (
                <Empty
                  title={tr("noModelsAvailable")}
                  action={
                    <a className="j-btn" href="#/models">
                      {tr("addAModel")}
                    </a>
                  }
                />
              )
            ) : (
              <>
                <Field label={tr("codingAgent")}>
                  <select
                    name="coder"
                    required
                    disabled={locked}
                    className="j-input min-w-0 max-[821px]:min-h-11"
                    value={coder}
                    onChange={(e) => edit({ coder: e.target.value, reviewer })}
                  >
                    <option value="">{tr("selectModel")}</option>
                    {coder && !eligible.some((m) => m.id === coder) && (
                      <option disabled value={coder}>
                        {compare?.[0]?.model ?? coder}
                      </option>
                    )}
                    {options}
                  </select>
                  {selection(coder)}
                </Field>
                <Field label={tr("independentReviewer")}>
                  <select
                    name="reviewer"
                    disabled={locked}
                    className="j-input min-w-0 max-[821px]:min-h-11"
                    value={reviewer}
                    onChange={(e) => edit({ coder, reviewer: e.target.value })}
                  >
                    <option value="">{tr("manualReviewOnly")}</option>
                    {reviewer && !eligible.some((m) => m.id === reviewer) && (
                      <option disabled value={reviewer}>
                        {compare?.[1]?.model ?? reviewer}
                      </option>
                    )}
                    {options}
                  </select>
                  {selection(reviewer)}
                </Field>
                {changed && items.some((m) => m.protocol === "openai_responses") && (
                  <p role="status" className="text-xs text-[var(--muted)]">
                    {tr("responsesLegacyHint")}
                  </p>
                )}
                {admin ? (
                  <button disabled={locked || !changed} className="j-btn j-btn-primary max-[821px]:min-h-11">
                    {tr("saveAssignments")}
                  </button>
                ) : (
                  <p>{tr("signInAsASuperAdministratorTo")}</p>
                )}
                {receipt && !draft && (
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
            organization={organization}
            endpoint={`/api/v1/repositories/${repo.owner}/${repo.name}/path-approvals`}
          />
        )}
        {admin && <Webhooks key={repo.id} api={api} repository={repo.id} />}
        {humanAdmin && (
          <TrashSettings
            key={JSON.stringify([data.identity?.user.id, repo.id, repo.owner, repo.name])}
            repo={repo}
            api={api}
            onTrashed={onTrashed}
          />
        )}
      </div>
    </>
  );
}
