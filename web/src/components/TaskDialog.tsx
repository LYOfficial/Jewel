// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { ApiError, asError, LanguagePicker, MessageError, useFeedback, useLanguage } from "../i18n";
import type { Api, ModelSelection, Repository } from "./JewelApp";
import { Icon } from "./Icon";
import { IssuePicker, type IssueSummary } from "./IssuePicker";
import { useResource } from "./useResource";
import { requestId } from "./requestId";
import "./task-dialog.css";

const harnesses = [
  "jewel-native@1",
  "minimal@1",
  "text-tools@1",
  "edit-str-replace@1",
  "edit-apply-patch@1",
  "edit-unified-diff@1",
];
const roleChoices = {
  coder: harnesses,
  planner: ["jewel-native@1", "minimal@1", "text-tools@1"],
  reviewer: ["jewel-native@1", "minimal@1"],
};
type Role = keyof typeof roleChoices;
const bytes = (text: string) => new TextEncoder().encode(text).length;
type CodingOption = Omit<ModelSelection, "role"> & { name: string; scope: string };
function validProfile(profile: Omit<ModelSelection, "role">) {
  return [profile?.model_id, profile?.model, profile?.protocol, profile?.harness].every(
    (value) => typeof value === "string" && value.length > 0,
  );
}
type Props = {
  api: Api;
  repositories: Repository[];
  initialRepo?: string;
  initialIssue?: string;
  admin: boolean;
  signedIn: boolean;
  close: () => void;
  refresh: () => Promise<void>;
};

export default function TaskDialog({
  api,
  repositories,
  initialRepo,
  initialIssue,
  admin,
  signedIn,
  close,
  refresh,
}: Props) {
  const { tr, term } = useLanguage();
  const dialog = useRef<HTMLDialogElement>(null);
  const [repoId, setRepoId] = useState(() =>
    initialRepo ? repositories.find((r) => `${r.owner}/${r.name}` === initialRepo)?.id : repositories[0]?.id,
  );
  const repo = repositories.find((r) => r.id === repoId);
  const [issueId, setIssueId] = useState(initialIssue);
  const [choosing, setChoosing] = useState(false);
  const [checkIssue, setCheckIssue] = useState(false);
  const [issueRevision, reloadIssue] = useState(0);
  const detail = useResource<IssueSummary & { repository_id: string; task_ids: string[]; pull_request_ids: string[] }>(
    api,
    issueId && `/api/v1/issues/${encodeURIComponent(issueId)}`,
    issueRevision,
  );
  const issue = detail.value?.repository_id === repo?.id ? detail.value : undefined;
  const full = issue && issue.task_ids.length + issue.pull_request_ids.length >= 64;
  const [title, setTitle] = useState("");
  const [description, setDescription] = useState("");
  const [group, setGroup] = useState(false);
  const [tester, setTester] = useState("");
  const [overrides, setOverrides] = useState<Partial<Record<Role, string>>>({});
  const [choice, setChoice] = useState("");
  const [policy, setPolicy] = useState("human_required");
  const [limit, setLimit] = useState("2");
  const [revision, reload] = useState(0);
  const [bindings, setBindings] = useState<{ key: string; items?: ModelSelection[] }>();
  const [error, setError] = useFeedback();
  const [busy, setBusy] = useState(false);
  const [retryBody, setRetryBody] = useState("");
  const key = JSON.stringify([repo?.id, repo?.default_branch, revision]);
  const url = repo && `/api/v1/repositories/${encodeURIComponent(repo.owner)}/${encodeURIComponent(repo.name)}/models`;
  const current = bindings?.key === key ? bindings : undefined;
  const options = useResource<{ items: CodingOption[] }>(
    api,
    signedIn && url ? url.replace(/\/models$/, "/coding-options") : undefined,
    key,
    12000,
  );
  const items = options.value?.items;
  const validOptions =
    Array.isArray(items) &&
    items.length <= 100 &&
    items.every((item) => validProfile(item) && typeof item.name === "string" && typeof item.scope === "string");
  // Invalid entries invalidate the entire order: never silently promote a lower-priority coder.
  const candidates = validOptions ? items : [];
  const optionError = options.error || (options.value && !validOptions ? tr("couldNotLoadDataTryAgain") : "");
  const selected = choice === "priority" ? candidates[0] : candidates.find((m) => m.model_id === choice);
  const bound = current?.items;
  const models =
    choice && selected && bound
      ? [
          {
            role: "coder",
            model_id: selected.model_id,
            model: selected.model,
            protocol: selected.protocol,
            harness: selected.harness,
          },
          ...bound.filter((m) => m.role !== "coder"),
        ]
      : choice
        ? undefined
        : bound;
  const coder = models?.find((m) => m.role === "coder");
  const reviewer = models?.find((m) => m.role === "reviewer");
  const roles: Role[] = admin && signedIn && coder ? ["coder"] : [];
  if (roles.length && group) roles.push("planner");
  if (roles.length && reviewer) roles.push("reviewer");
  const active = roles.filter((role) => overrides[role]);
  const codingHarness = (active.includes("coder") && overrides.coder) || coder?.harness;
  const problem = !models
    ? ""
    : policy === "auto" && (!coder || !reviewer || coder.model_id === reviewer.model_id)
      ? tr("assignDifferentCodingAndReviewModelsIn")
      : policy === "agent_plus_human" && (!reviewer || !coder)
        ? tr("taskReviewerNeeded")
        : group && !coder
          ? tr("assignACodingModelInRepositorySettings")
          : "";
  const titleSize = bytes(title.trim());
  const descriptionSize = bytes(description);
  const invalid =
    (!!issueId && (!issue || full || checkIssue)) ||
    !repo ||
    !models ||
    !!problem ||
    !titleSize ||
    titleSize > 200 ||
    descriptionSize > 100000 ||
    !/^(?:[0-9]|1[0-9]|20)$/.test(limit);
  const locked = busy || !!retryBody;
  const discard = tr(retryBody ? "taskLeaveUnconfirmed" : "taskDiscard");
  const dirty = !!(
    title ||
    description ||
    group ||
    choice ||
    tester ||
    active.length ||
    policy !== "human_required" ||
    limit !== "2" ||
    issueId !== initialIssue
  );
  const submitted = useRef(false);

  useLayoutEffect(() => {
    const el = dialog.current!;
    el.showModal();
    el.querySelector<HTMLInputElement>("input[name=title]")?.focus();
    return () => el.close();
  }, []);

  useEffect(() => {
    if (!url) return;
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]);
    void api<{ items: ModelSelection[] }>(url, { signal })
      .then(({ items }) => {
        signal.throwIfAborted();
        if (
          !Array.isArray(items) ||
          items.length > 2 ||
          !items.every((m, i) => validProfile(m) && m.role === (i ? "reviewer" : "coder"))
        )
          throw new Error();
        setBindings({ key, items });
      })
      .catch(() => {
        if (!controller.signal.aborted) setBindings({ key });
      });
    return () => controller.abort();
  }, [api, key, url]);

  useEffect(() => {
    if (!dirty && !locked) return;
    const unload = (e: BeforeUnloadEvent) => {
      e.preventDefault();
      e.returnValue = true;
    };
    const guard = (e: Event) => {
      if (!submitted.current && !e.defaultPrevented && (busy || !window.confirm(discard))) e.preventDefault();
    };
    window.addEventListener("beforeunload", unload);
    window.addEventListener("jewel:before-route", guard);
    return () => {
      window.removeEventListener("beforeunload", unload);
      window.removeEventListener("jewel:before-route", guard);
    };
  }, [dirty, locked, busy, discard]);

  function dismiss() {
    if (!busy && (!dirty || window.confirm(discard))) close();
  }

  async function submit() {
    if (busy || (!retryBody && invalid)) return;
    const body =
      retryBody ||
      JSON.stringify({
        request_id: requestId(),
        task: {
          owner: repo!.owner,
          repository: repo!.name,
          title: title.trim(),
          description,
          mode: group ? "group" : "single",
          merge_policy: policy,
          max_rework: Number(limit),
        },
        preview: {
          issue: issue ? { id: issue.id, expected_revision: issue.edit_revision } : undefined,
          repository_id: repo!.id,
          default_branch: repo!.default_branch,
          models,
          coder_choice: choice || undefined,
          tester_harness: group && tester ? tester : null,
          role_harnesses: active.length ? Object.fromEntries(active.map((role) => [role, overrides[role]])) : undefined,
        },
      });
    setBusy(true);
    setError(null);
    try {
      const run = await api<{ id: string }>("/api/v1/task-runs", {
        method: "POST",
        body,
        signal: AbortSignal.timeout(15000),
      });
      if (!run.id) throw new Error();
      if (!dialog.current?.open) return;
      submitted.current = true;
      close();
      location.hash = `#/run/${encodeURIComponent(run.id)}`;
      void refresh();
    } catch (e) {
      setBusy(false);
      if (e instanceof MessageError && e.key === "sessionChanged") {
        setError(e);
      } else if (e instanceof ApiError && e.status === 409 && e.code === "task_preview_changed") {
        setRetryBody("");
        setError(issueId ? "issueStale" : "taskChanged");
        if (issueId) {
          setCheckIssue(true);
          reloadIssue((n) => n + 1);
        }
        reload((n) => n + 1);
        void refresh();
      } else if (!retryBody && e instanceof ApiError && [400, 403, 404, 413, 422].includes(e.status)) {
        setError(asError(e));
      } else {
        // A proxy rejecting a retry does not settle the first request.
        setRetryBody(body);
        setError("taskUncertain");
      }
    }
  }

  return (
    <dialog
      ref={dialog}
      className="j-task j-card"
      aria-labelledby="task-heading"
      onCancel={(e) => {
        e.preventDefault();
        dismiss();
      }}
    >
      <form
        onSubmit={(e) => {
          e.preventDefault();
          void submit();
        }}
      >
        <header className="j-card-head">
          <h2 id="task-heading" className="mr-auto flex items-center gap-2 text-[17px] font-bold">
            <Icon name="sparkle" size={20} />
            {tr("newTask")}
          </h2>
          <LanguagePicker />
          <button
            type="button"
            disabled={busy}
            aria-label={tr("close")}
            onClick={dismiss}
            className="grid size-10 place-items-center rounded-lg hover:bg-[var(--bg2)]"
          >
            <Icon name="x" size={18} />
          </button>
        </header>
        <div className="j-task-scroll min-h-0 overflow-y-auto overscroll-contain">
          <fieldset className="min-w-0 space-y-4 p-5" disabled={locked}>
            <label>
              <span>
                {tr("title")}{" "}
                <small className={titleSize > 200 ? "text-[var(--bad)]" : ""}>
                  {tr("handoffBytes", titleSize, 200)}
                </small>
              </span>
              <input
                name="title"
                className="j-input"
                required
                value={title}
                onChange={(e) => setTitle(e.target.value)}
                aria-invalid={titleSize > 200}
                placeholder={tr("exampleAddAVersionToHealthz")}
              />
            </label>
            <label>
              <span>
                {tr("description")}{" "}
                {descriptionSize > 90000 && (
                  <small className={descriptionSize > 100000 ? "text-[var(--bad)]" : ""}>
                    {tr("handoffBytes", descriptionSize, 100000)}
                  </small>
                )}
              </span>
              <textarea
                className="j-input min-h-20 py-2"
                value={description}
                onChange={(e) => setDescription(e.target.value)}
                placeholder={tr("taskExample")}
                aria-invalid={descriptionSize > 100000}
              />
            </label>
            <fieldset className="min-w-0">
              <legend>{tr("executionMode")}</legend>
              <div className="j-task-grid mt-2">
                {[false, true].map((g) => (
                  <label key={String(g)} className="j-task-mode">
                    <input
                      className="sr-only"
                      type="radio"
                      name="mode"
                      checked={group === g}
                      value={g ? "group" : "single"}
                      onChange={() => setGroup(g)}
                    />
                    <Icon name={g ? "users" : "bot"} size={20} />
                    <span className="min-w-0 flex-1">
                      <strong>{tr(g ? "group" : "singleAgent")}</strong>
                      <small>{tr(g ? "taskParallel" : "taskSolo")}</small>
                    </span>
                    <i>{group === g && <Icon name="check" size={13} />}</i>
                  </label>
                ))}
              </div>
            </fieldset>
            <div className="j-task-grid">
              <label>
                {tr("repository")}
                <select
                  required
                  className="j-input"
                  name="repository"
                  value={repo?.id ?? ""}
                  onChange={(e) => {
                    setRepoId(e.target.value);
                    setChoice("");
                    setOverrides({});
                    setTester("");
                    setChoosing(false);
                    setIssueId(undefined);
                    setCheckIssue(false);
                    setError(null);
                  }}
                >
                  {!repo && (
                    <option value="">{repositories.length ? tr("repository") : tr("createARepositoryFirst")}</option>
                  )}
                  {repositories.map((r) => (
                    <option key={r.id} value={r.id}>
                      {r.owner}/{r.name}
                    </option>
                  ))}
                </select>
              </label>
              <div>
                <span className="j-muted text-xs font-semibold">{tr("targetBranch")}</span>
                <div className="mt-1.5 flex min-h-[38px] items-center gap-2 rounded-[10px] bg-[var(--bg)] px-3 font-mono">
                  <Icon name="branch" size={15} />
                  {repo?.default_branch ?? "—"}
                </div>
              </div>
            </div>
            {repo && (
              <div className="space-y-2">
                {issueId ? (
                  <section className="space-y-2 rounded-xl bg-[var(--bg)] p-3 text-sm break-all">
                    <b>{tr("linkIssue")}</b>
                    {issue ? (
                      <>
                        <p>
                          {issue.title} · {term(issue.state)} · {tr("revision")} {issue.edit_revision}
                        </p>
                        <code className="j-muted text-xs">{issue.id}</code>
                        <p className="j-muted text-xs">{tr("issueTaskHint")}</p>
                        {full && <p role="alert">{tr("issueLimit")}</p>}
                      </>
                    ) : (
                      <p>{detail.error ?? tr(detail.value ? "issueMissing" : "loadingDetails")}</p>
                    )}
                    <div className="flex flex-wrap gap-2">
                      <button
                        type="button"
                        className="j-btn j-btn-sm"
                        onClick={() => {
                          setIssueId(undefined);
                          setCheckIssue(false);
                          setError(null);
                        }}
                      >
                        {tr("unlink")}
                      </button>
                      {detail.error && (
                        <button type="button" className="j-btn j-btn-sm" onClick={() => reloadIssue((n) => n + 1)}>
                          {tr("retry")}
                        </button>
                      )}
                      {issue && checkIssue && !full && (
                        <button
                          type="button"
                          className="j-btn j-btn-sm"
                          onClick={() => {
                            setCheckIssue(false);
                            setError(null);
                          }}
                        >
                          {tr("issueCheck")}
                        </button>
                      )}
                    </div>
                  </section>
                ) : (
                  <>
                    <button
                      className="j-btn j-btn-sm"
                      type="button"
                      aria-expanded={choosing}
                      onClick={() => setChoosing(!choosing)}
                    >
                      {tr(choosing ? "cancel" : "linkIssue")}
                    </button>
                    {choosing && (
                      <IssuePicker
                        key={repo.id}
                        api={api}
                        repo={repo}
                        select={(id) => {
                          setIssueId(id);
                          setChoosing(false);
                          reloadIssue((n) => n + 1);
                        }}
                      />
                    )}
                  </>
                )}
              </div>
            )}
            {!repositories.length && (
              <a href="#/repos" className="underline">
                {tr("goToRepositories")}
              </a>
            )}
            {repo && (
              <section aria-live="polite" className="rounded-xl bg-[var(--bg)] p-3 text-xs">
                {!current ? (
                  tr("loadingDetails")
                ) : !bound ? (
                  <button className="j-btn" type="button" onClick={() => reload((n) => n + 1)}>
                    {tr("retry")} · {tr("modelsAndHarness")}
                  </button>
                ) : (
                  <>
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <strong>{tr("modelsAndHarness")}</strong>
                      <button
                        type="button"
                        className="j-muted flex items-center gap-1"
                        onClick={() => reload((n) => n + 1)}
                      >
                        <Icon name="rotate" size={14} />
                        {tr("refresh")}
                      </button>
                    </div>
                    {signedIn && (choice || candidates.length > 0 || optionError) && (
                      <label className="mt-2 min-w-0">
                        {tr("taskCodingChoice")}
                        <select
                          className="j-input min-w-0 max-w-full"
                          name="coder_choice"
                          value={choice}
                          onChange={(e) => {
                            setChoice(e.target.value);
                            setOverrides({});
                            setTester("");
                            setError(null);
                          }}
                        >
                          <option value="">{tr("taskUseBinding")}</option>
                          {choice && !selected && (
                            <option disabled value={choice}>
                              {tr(options.value || optionError ? "taskChanged" : "loadingDetails")}
                            </option>
                          )}
                          {candidates.length > 0 && (
                            <option value="priority">{tr("taskPriority", candidates[0].name)}</option>
                          )}
                          {candidates.map((m) => (
                            <option key={m.model_id} value={m.model_id}>
                              {m.name} · {term(m.scope.split(":")[0])}
                            </option>
                          ))}
                        </select>
                        <small>{optionError || tr("taskScopeOrder")}</small>
                      </label>
                    )}
                    {coder ? (
                      <dl className="mt-2 grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-1 [overflow-wrap:anywhere]">
                        {group && (
                          <>
                            <dt>{term("planner")}</dt>
                            <dd>
                              {coder.model} · {(active.includes("planner") && overrides.planner) || codingHarness}
                            </dd>
                          </>
                        )}
                        <dt>{term("coder")}</dt>
                        <dd>
                          {coder.model} · {codingHarness}
                        </dd>
                        {group && (
                          <>
                            <dt>{term("tester")}</dt>
                            <dd>
                              {coder.model} · {tester || codingHarness}
                            </dd>
                          </>
                        )}
                        {reviewer && (
                          <>
                            <dt>{term("reviewer")}</dt>
                            <dd>
                              {reviewer.model} ·{" "}
                              {(active.includes("reviewer") && overrides.reviewer) || reviewer.harness}
                            </dd>
                          </>
                        )}
                      </dl>
                    ) : (
                      !choice && !problem && <p className="mt-2">{tr("taskNoCoder")}</p>
                    )}
                    {group && <p className="j-muted mt-2">{tr("requiresTwoFreeSlotsOnTheSame")}</p>}
                    {active.includes("planner") && <p className="j-muted mt-1">{tr("plannerWorkerHint")}</p>}
                  </>
                )}
              </section>
            )}
            <details className="rounded-xl border border-[var(--line)]">
              <summary className="flex cursor-pointer flex-wrap items-center gap-2 p-3">
                <Icon name="gear" size={16} />
                <strong>{tr("taskAdvanced")}</strong>
                <span className="j-muted ml-auto text-xs">
                  {term(policy)} · {tr("rework")} {limit}
                </span>
                <Icon name="chevron" size={14} />
              </summary>
              <div className="j-task-grid border-t border-[var(--line)] p-3">
                <label>
                  {tr("mergePolicy")}
                  <select
                    className="j-input"
                    name="merge_policy"
                    value={policy}
                    onChange={(e) => setPolicy(e.target.value)}
                  >
                    <option value="human_required">{tr("manualApprovalDefault")}</option>
                    <option value="agent_plus_human">{term("agent_plus_human")}</option>
                    {admin && <option value="auto">{tr("automaticMergeConfirmAgainInTheRun")}</option>}
                  </select>
                </label>
                <label>
                  {tr("taskReworkLimit")}
                  <input
                    className="j-input"
                    name="max_rework"
                    type="number"
                    required
                    min={0}
                    max={20}
                    step={1}
                    value={limit}
                    onChange={(e) => setLimit(e.target.value)}
                  />
                </label>
                {roles.length > 0 && <p className="j-muted col-span-full text-xs">{tr("roleHarnessHint")}</p>}
                {roles.map((role) => (
                  <label key={role} className="min-w-0">
                    {term(role)} · Harness
                    <select
                      name={`${role}_harness`}
                      className="j-input min-w-0 max-w-full"
                      value={overrides[role] || ""}
                      onChange={(e) => setOverrides({ ...overrides, [role]: e.target.value })}
                    >
                      <option value="">
                        {role === "planner" ? tr("useTheCodingModelSHarness") : tr("useProfileHarness")}
                      </option>
                      {roleChoices[role].map((h) => (
                        <option key={h}>{h}</option>
                      ))}
                    </select>
                  </label>
                ))}
                {group && (
                  <label className="col-span-full">
                    {tr("testAgentHarness")}
                    <select
                      className="j-input"
                      name="tester_harness"
                      value={tester}
                      onChange={(e) => setTester(e.target.value)}
                    >
                      <option value="">{tr("useTheCodingModelSHarness")}</option>
                      {harnesses.map((h) => (
                        <option key={h}>{h}</option>
                      ))}
                    </select>
                  </label>
                )}
                {policy === "auto" && (
                  <p className="j-muted col-span-full text-xs">{tr("requiresSeparateCodingAndReviewModelsAnd")}</p>
                )}
              </div>
            </details>
          </fieldset>
        </div>
        {(error || problem) && (
          <p role="alert" className="mx-4 mb-3 rounded-lg bg-[var(--warn-soft)] p-2 text-xs">
            {problem || error}
          </p>
        )}
        <footer className="flex items-center justify-end gap-2 border-t border-[var(--line2)] px-4 py-3">
          <span className="j-muted mr-auto text-xs">{coder && tr("taskDispatchLater")}</span>
          <button className="j-btn" type="button" onClick={dismiss} disabled={busy}>
            {tr("cancel")}
          </button>
          <button className="j-btn j-btn-primary" disabled={busy || (!retryBody && invalid)} type="submit">
            {tr(busy ? "creating" : retryBody ? "retry" : "createTask")}
          </button>
        </footer>
      </form>
    </dialog>
  );
}
