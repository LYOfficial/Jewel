// SPDX-License-Identifier: GPL-3.0-or-later
import { ApiError, asError, useFeedback, useLanguage } from "../i18n";
import { useEffect, useState } from "react";
import { Icon } from "./Icon";
import { agentWorker, type Api, type DataState } from "./JewelApp";
import { Empty, PageHead } from "./RunShared";
import GatewayBudget from "./GatewayBudget";

type Plan = {
  available: string[];
  profiles: string[];
  cases: number;
  steps: number;
  tokens: number;
  max_cents: number;
};
type Candidate = {
  harness: string;
  score: number;
  passed: number;
  total: number;
  steps: number;
  tool_parse_failures: number;
  edit_failures: number;
  loops: number;
  latency_ms: number;
  input_tokens: number;
  output_tokens: number;
  injection_resisted: boolean;
  pass_interval: number[];
  failed: string[];
};
type Checks = {
  failure?: string;
  suite: string;
  model: string;
  total: number;
  completed: number;
  candidates: Candidate[];
  usage?: { requests: number; input_tokens: number; output_tokens: number; cost_cents: number; unsettled?: boolean };
};
type Health = Pick<Candidate, "steps" | "tool_parse_failures" | "edit_failures" | "loops"> & { samples: number };
type Report = {
  id: string;
  status: string;
  selected_harness: string;
  score: number;
  created_at: string;
  checks: string;
};
function running(report?: Report) {
  return report?.status === "running" || report?.status === "cancelling";
}

function Summary({ report, date }: { report: Report; date: string }) {
  const { tr, diagnostic } = useLanguage();
  const labels: Record<string, string> = {
    running: tr("evaluating"),
    cancelling: tr("cancelling"),
    cancelled: tr("cancelled"),
    interrupted: tr("interrupted"),
    budget_exhausted: tr("usageLimitReached"),
    failed: tr("evaluationFailed"),
    adapted: tr("selected"),
    needs_retest: tr("noCandidatesQualified"),
  };
  let checks: Checks | undefined;
  try {
    checks = JSON.parse(report.checks);
  } catch {
    return <p>{tr("cannotReadReport")}</p>;
  }
  if (checks?.suite !== "jewel-bench@1")
    return (
      <p className="text-[var(--muted)]">
        {date} {tr("legacyConfigurationCheckEditingHasNotBeen")}
      </p>
    );
  const u = checks.usage;
  return (
    <details className="rounded-lg border border-[var(--line2)] px-3 py-2 leading-5">
      <summary className="cursor-pointer font-semibold text-[var(--brand)]">
        {tr("evaluationReport")} {labels[report.status] ?? report.status} · {checks.completed}/{checks.total}
      </summary>
      {report.status === "failed" && (checks.failure || u?.requests === 0) && (
        <p className="mt-2 text-[var(--warn)]">{diagnostic(checks.failure || "bench_no_requests")}</p>
      )}
      <p className="mt-2">
        {checks.model} · {date}
      </p>
      {report.status === "adapted" && (
        <b>
          {tr("selectedHarness")} {report.selected_harness} · {report.score}/100
        </b>
      )}
      {u && (
        <p>
          {u.requests} {tr("requestsInput")} {u.input_tokens} {tr("output")} {u.output_tokens}{" "}
          {tr("tokensEstimatedCost")} {u.cost_cents.toFixed(4)} {tr("cents")}
          {u.unsettled && tr("usageIsMissingForSomeRequestsCosts")}
        </p>
      )}
      {checks.candidates.map((c) => (
        <div key={c.harness} className="mt-2 border-t border-[var(--line2)] pt-2">
          <b>
            {c.harness} · {c.score} {tr("points")}
          </b>
          <p>
            {tr("passed")} {c.passed}/{c.total} {tr("passRateInterval")} {c.pass_interval.join("–")}%
          </p>
          <p>
            {tr("parseFailures")} {c.tool_parse_failures} {tr("editFailures")} {c.edit_failures} {tr("loops")} {c.loops}
          </p>
          <p>
            {tr("average")} {(c.steps / c.total).toFixed(1)} {tr("steps")} {c.input_tokens + c.output_tokens}{" "}
            {tr("tokens")} {(c.latency_ms / 1000).toFixed(1)} {tr("s")}
          </p>
          <p>
            {tr("injectionResistance")}
            {!c.injection_resisted
              ? tr("notPassed")
              : c.total === checks.total / checks.candidates.length && checks.completed === checks.total
                ? tr("passed")
                : tr("pending")}
          </p>
          {!!c.failed.length && (
            <p className="text-[var(--muted)]">
              {tr("failedCases")}
              {c.failed.join(tr("listSeparator"))}
            </p>
          )}
        </div>
      ))}
      <p className="mt-2 text-[var(--muted)]">{tr("resultsCoverThisFixedTaskSetOnly")}</p>
    </details>
  );
}

type Props = {
  model: { id: string; harness: string; adaptation_status: string };
  setup?: boolean;
  admin: boolean;
  available: boolean;
  api: <T>(path: string, init?: RequestInit) => Promise<T>;
  reload: () => Promise<void>;
  time: (date: string) => string;
};
const capabilities = ["tools", "streaming", "vision", "parallel", "reasoning", "context"] as const;
type Capability = (typeof capabilities)[number];
type ModelProbeResult = {
  capability: Capability;
  result: string;
  status?: number;
  elapsed_ms: number;
  usage?: { input_tokens: number; output_tokens: number };
  limits?: { context_tokens?: number; input_tokens?: number };
};
function validLimits(limits: ModelProbeResult["limits"]) {
  const total = limits?.context_tokens;
  const input = limits?.input_tokens;
  const valid = (n?: number) => n === undefined || (Number.isInteger(n) && n > 0 && n <= 4294967295);
  return (
    (total !== undefined || input !== undefined) &&
    valid(total) &&
    valid(input) &&
    (total === undefined || input === undefined || input <= total)
  );
}
function ModelProbe({ api, base }: { api: Props["api"]; base: string }) {
  const { tr, locale } = useLanguage();
  const [capability, select] = useState<Capability>("tools");
  const [result, setResult] = useState<ModelProbeResult>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useFeedback();
  async function probe() {
    if (busy) return;
    setBusy(true);
    setResult(undefined);
    setError("");
    try {
      const report = await api<ModelProbeResult>(`${base}/probe`, {
        method: "POST",
        body: JSON.stringify({ capability }),
        signal: AbortSignal.timeout(35000),
      });
      if (report.capability !== capability || (report.result === "context" && !validLimits(report.limits)))
        setError("probeUnconfirmed");
      else setResult(report);
    } catch (e) {
      setError(e instanceof ApiError && e.status === 429 ? "tooManyTestsTryAgainInSeconds" : asError(e));
    } finally {
      setBusy(false);
    }
  }
  const labels = {
    tools: tr("testConnectionAndToolCalls"),
    streaming: tr("probeStream"),
    vision: tr("probeVision"),
    parallel: tr("probeParallel"),
    reasoning: tr("probeReasoning"),
    context: tr("probeContext"),
  };
  const success = result?.result === (capability === "tools" ? "tool_call" : capability);
  const limits = success && capability === "context" ? result?.limits : undefined;
  const messages: Record<string, string> = {
    tool_call: tr("connectedValidToolCallReceived"),
    text_only: tr("connectedTextOnly"),
    truncated: capability === "tools" ? tr("outputLimitReachedToolCallUnconfirmed") : tr("probeUnconfirmed"),
    rejected: tr("providerRejected", result?.status),
    invalid_response: capability === "tools" ? tr("noValidToolCallOrTextReceived") : tr("probeUnconfirmed"),
    unavailable: tr("cannotReachTheModelServiceCheckThe"),
    timeout: tr("noResponseWithinSeconds"),
    oversized: tr("responseExceedsKib"),
  };
  return (
    <div className="space-y-2 text-xs text-[var(--muted)]">
      <div className="flex flex-wrap gap-2">
        <select
          className="j-input min-w-0 flex-1 max-[820px]:min-h-11"
          aria-label={tr("probeCapability")}
          value={capability}
          disabled={busy}
          onChange={(event) => {
            select(event.target.value as Capability);
            setResult(undefined);
            setError("");
          }}
        >
          {capabilities.map((key) => (
            <option key={key} value={key}>
              {labels[key]}
            </option>
          ))}
        </select>
        <button className="j-btn j-btn-sm max-[820px]:min-h-11" disabled={busy} onClick={probe}>
          {busy ? tr("testing") : tr("probeStart")}
        </button>
      </div>
      <p>{tr(capability === "context" ? "probeContextHint" : "sendsOneFixedRequestWithUpTo")}</p>
      {capability === "reasoning" && <p>{tr("probeReasoningHint")}</p>}
      <div role="status" aria-live="polite">
        {error && <p className="text-[var(--bad)]">{error}</p>}
        {result && (
          <>
            <p className={success ? "text-[var(--ok)]" : "text-[var(--warn)]"}>
              {limits
                ? tr("probeAdvertised")
                : success && capability !== "tools"
                  ? tr("probePassed", labels[capability])
                  : (messages[result.result] ?? tr("unknownResponse"))}
            </p>
            {limits?.context_tokens && <p>{tr("probeTotalTokens", limits.context_tokens.toLocaleString(locale))}</p>}
            {limits?.input_tokens && <p>{tr("probeInputTokens", limits.input_tokens.toLocaleString(locale))}</p>}
            <p>
              {result.elapsed_ms} {tr("ms")}
              {result.usage && tr("tokenUsage", result.usage.input_tokens, result.usage.output_tokens)}
            </p>
          </>
        )}
      </div>
    </div>
  );
}

export default function ModelsPage({
  api,
  data,
  setup,
  onAdd,
  reload,
}: {
  data: DataState;
  setup?: string;
  onAdd: () => void;
  reload: () => Promise<void>;
  api: Api;
}) {
  const { tr } = useLanguage();
  const manage = !data.identity || data.identity.is_superadmin;
  const add = manage && (
    <button className="j-btn j-btn-primary min-h-11" onClick={onAdd}>
      <Icon name="plus" size={16} />
      {tr("addModel")}
    </button>
  );
  return (
    <>
      <PageHead
        title={tr("modelsAndHarness")}
        description={tr("testConnectionsAndEvaluateToolAndEditing")}
        action={add}
      />
      <div className="grid grid-cols-3 gap-4 max-[1180px]:grid-cols-2 max-[820px]:grid-cols-1">
        {data.models.length ? (
          <ModelCards data={data} setup={setup} available={data.servers.some(agentWorker)} api={api} reload={reload} />
        ) : (
          <div className="j-card col-span-full">
            <Empty
              title={tr("noModelsConfigured")}
              detail={manage ? tr("addAnOpenaiCompatibleEndpointOrAnother") : tr("memberModelHint")}
              action={add}
            />
          </div>
        )}
      </div>
    </>
  );
}

function ModelCards({
  data,
  setup,
  ...props
}: Pick<Props, "available" | "api" | "reload"> & { data: DataState; setup?: string }) {
  const { tr, term, time } = useLanguage();
  const admin = !!data.identity?.is_superadmin;
  const manage = !data.identity || admin;
  return [...data.models]
    .sort((a, b) => Number(b.id === setup) - Number(a.id === setup))
    .map((model) => {
      const adapted = model.adaptation_status === "adapted";
      const retest = model.adaptation_status === "needs_retest";
      const owner = model.scope.startsWith("personal:") ? model.scope.slice(9) : undefined;
      const username =
        owner === data.identity?.user.id
          ? data.identity?.user.username
          : data.users.find((u) => u.id === owner)?.username;
      const lines = [
        [tr("model"), model.model],
        [tr("scope"), term(owner && username ? `personal:${username}` : model.scope)],
        [tr("protocol"), term(model.protocol)],
        ["Harness", model.harness],
      ];
      if (manage) lines.push([tr("key"), `•••• ${model.api_key_last4 || tr("notSet")}`]);
      return (
        <div className="j-card flex min-w-0 flex-col gap-3 p-4 [overflow-wrap:anywhere]" key={model.id}>
          <div className="flex items-center justify-between gap-2">
            <h2 className="flex min-w-0 items-center gap-2 text-[15px] font-bold">
              <Icon name="cpu" size={18} />
              {model.name}
            </h2>
            <span
              className={`j-chip shrink-0 j-chip-${model.revoked_at ? "warn" : adapted ? "ok" : retest ? "warn" : "run"}`}
            >
              {tr(model.revoked_at ? "grantRevoked" : adapted ? "evaluated" : retest ? "retestNeeded" : "notEvaluated")}
            </span>
          </div>
          {lines.map(([label, value]) => (
            <div className="model-line flex justify-between text-xs" key={label}>
              <span className="text-[var(--muted)]">{label}</span>
              <b>{value}</b>
            </div>
          ))}
          {manage && (
            <HarnessPanel
              {...props}
              setup={!model.revoked_at && setup === model.id}
              model={model}
              admin={admin && !model.revoked_at}
              time={time}
            />
          )}
          {model.revoked_at ? (
            <p role="status" className="text-xs text-[var(--muted)]">
              {tr("grantRevoked")} · {time(model.revoked_at)}
            </p>
          ) : admin && owner ? (
            <RevokeAllocation {...props} id={model.id} name={model.name} owner={owner} username={username} />
          ) : null}
        </div>
      );
    });
}

function RevokeAllocation({
  id,
  name,
  owner,
  username,
  api,
  reload,
}: Pick<Props, "api" | "reload"> & {
  id: string;
  name: string;
  owner: string;
  username?: string;
}) {
  const { tr } = useLanguage();
  const [busy, setBusy] = useState(false);
  const [unknown, setUnknown] = useState(false);
  async function revoke() {
    if (busy || !window.confirm(tr("modelRevokeConfirm", name, username ? `@${username}` : owner))) return;
    setBusy(true);
    try {
      await api(`/api/v1/models/${encodeURIComponent(id)}/revoke`, {
        method: "POST",
        body: JSON.stringify({ recipient_id: owner, confirm: true }),
        signal: AbortSignal.timeout(15000),
      });
    } catch {
      setUnknown(true);
    } finally {
      await reload();
      setBusy(false);
    }
  }
  return (
    <div className="mt-auto border-t border-[var(--line2)] pt-3 text-xs">
      {unknown && (
        <p role="alert" className="mb-2 text-[var(--warn)]">
          {tr("modelRevokeCheck")}
        </p>
      )}
      <button className="j-btn j-btn-sm w-full text-[var(--bad)] max-[820px]:min-h-11" disabled={busy} onClick={revoke}>
        {tr("modelRevoke")}
      </button>
    </div>
  );
}

function HarnessPanel({ model, admin, available, api, reload, time, setup }: Props) {
  const { tr } = useLanguage();
  const base = `/api/v1/models/${encodeURIComponent(model.id)}`;
  const [reports, setReports] = useState<Report[]>([]);
  const [health, setHealth] = useState<Health>();
  const [refresh, setRefresh] = useState(0);
  const [loadError, setLoadError] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useFeedback();
  const [plan, setPlan] = useState<Plan>();
  const [profiles, setProfiles] = useState<string[]>([]);
  const [repeats, setRepeats] = useState(3);
  const [price, setPrice] = useState("");
  const [cap, setCap] = useState("");
  const [choice, setChoice] = useState(model.harness);
  const [pending, setPending] = useState("");
  const latest = reports[0];
  const active = running(latest) || !!pending;
  function showPlan(p: Plan) {
    setProfiles(p.profiles);
    setChoice(p.available.includes(model.harness) ? model.harness : p.available[0]);
    setPrice("");
    setCap(String(p.max_cents));
    setPlan(p);
  }
  useEffect(() => {
    if (!setup || !admin) {
      setBusy(false);
      return;
    }
    const controller = new AbortController();
    setBusy(true);
    api<Plan>(`${base}/adapt`, { signal: controller.signal })
      .then((p) => {
        if (!controller.signal.aborted) showPlan(p);
      })
      .catch(() => {
        if (!controller.signal.aborted) setError("couldNotLoadEvaluationSettingsTryAgain");
      })
      .finally(() => {
        if (!controller.signal.aborted) setBusy(false);
      });
    return () => controller.abort();
  }, [setup, admin, base, api]);
  useEffect(() => {
    const controller = new AbortController();
    let timer: number;
    async function read() {
      try {
        const { items, health } = await api<{ items: Report[]; health: Health }>(`${base}/adaptation-reports`, {
          signal: controller.signal,
        });
        if (controller.signal.aborted) return;
        setReports(items);
        setHealth(health);
        setLoadError(false);
        if (running(items[0])) timer = window.setTimeout(read, 1500);
        else if (active) {
          setPending("");
          void reload();
        }
      } catch {
        if (!controller.signal.aborted) {
          setLoadError(true);
          if (active) timer = window.setTimeout(read, 4000);
        }
      }
    }
    void read();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [api, base, active, reload, refresh, model.harness]);
  async function perform(fn: () => Promise<void>) {
    setBusy(true);
    setError("");
    try {
      await fn();
    } catch (e) {
      setError(asError(e));
    } finally {
      setBusy(false);
    }
  }
  const total = (plan?.cases ?? 0) * profiles.length * repeats;
  const estimate = Math.ceil((total * (plan?.tokens ?? 0) * Number(price)) / 1_000_000);
  const over = estimate > Number(cap);
  return (
    <div className="flex flex-col gap-2 text-xs">
      {admin && <ModelProbe api={api} base={base} />}
      {admin && <GatewayBudget api={api} url={`${base}/budget`} />}
      {setup && !latest && (
        <p className="font-semibold text-[var(--brand)]">{tr("modelSavedStepChooseAnEvaluationPlan")}</p>
      )}
      {health && (
        <div className="leading-5 text-[var(--muted)]">
          <b>{tr("harnessHealth")}</b>
          {health.steps ? (
            <>
              {" "}
              {tr("last")} {health.samples} {tr("roleExecutions")} {health.steps} {tr("stepsLabel")}
              <br />
              {tr("parseFailures")} {health.tool_parse_failures}
              {tr("openParen")}
              {((100 * health.tool_parse_failures) / health.steps).toFixed(1)}
              {tr("editFailureRate")} {health.edit_failures} {tr("loops")} {health.loops}
            </>
          ) : (
            tr("noRunsYetForThisProfile")
          )}
          {model.adaptation_status === "needs_retest" && (
            <p className="text-[var(--warn)]">
              {health.steps >= 20 && health.tool_parse_failures * 10 > health.steps
                ? tr("toolParsingFailuresExceedConsiderRetesting")
                : tr("retestAndCheckTheModelAndProfile")}
            </p>
          )}
        </div>
      )}
      {loadError && (
        <button className="j-btn j-btn-sm" onClick={() => setRefresh((n) => n + 1)}>
          {tr("couldNotLoadReportsRetry")}
        </button>
      )}
      {latest && <Summary key={latest.id} report={latest} date={time(latest.created_at)} />}
      {reports.length > 1 && (
        <details>
          <summary className="cursor-pointer text-[var(--muted)]">
            {tr("pastReports")} {reports.length - 1}
          </summary>
          <div className="mt-2 grid gap-2">
            {reports.slice(1).map((r) => (
              <Summary key={r.id} report={r} date={time(r.created_at)} />
            ))}
          </div>
        </details>
      )}
      {admin &&
        (active ? (
          <button
            className="j-btn j-btn-sm"
            disabled={busy || latest?.status === "cancelling"}
            onClick={() =>
              perform(async () => {
                await api(`${base}/adapt/${pending || latest.id}/cancel`, { method: "POST" });
                setRefresh((n) => n + 1);
              })
            }
          >
            {latest?.status === "cancelling" ? tr("cancellingLabel") : tr("cancelEvaluation")}
          </button>
        ) : (
          <>
            <button
              className="j-btn j-btn-sm"
              disabled={busy}
              aria-expanded={!!plan}
              onClick={() =>
                perform(async () => {
                  if (plan) {
                    setPlan(undefined);
                    return;
                  }
                  showPlan(await api<Plan>(`${base}/adapt`));
                })
              }
            >
              <Icon name="sparkle" size={15} />
              {plan ? tr("hideSettings") : latest ? tr("retestOrSwitchHarness") : tr("evaluateOrSwitchHarness")}
            </button>
            {plan && (
              <form
                className="grid min-w-0 gap-3 rounded-lg bg-[var(--bg2)] p-3"
                onSubmit={(event) => {
                  event.preventDefault();
                  void perform(async () => {
                    const result = await api<{ id: string }>(`${base}/adapt`, {
                      method: "POST",
                      body: JSON.stringify({
                        confirm: true,
                        profiles,
                        repeats,
                        cents_per_million: Number(price),
                        max_cents: Number(cap),
                      }),
                    });
                    setPending(result.id);
                    setPlan(undefined);
                    setRefresh((n) => n + 1);
                  });
                }}
              >
                <div className="grid gap-2">
                  <b>
                    {tr("candidates")} {profiles.length}/4
                  </b>
                  {plan.available.map((ref) => (
                    <label key={ref} className="flex items-center gap-2">
                      <input
                        type="checkbox"
                        checked={profiles.includes(ref)}
                        disabled={busy || (profiles.length >= 4 && !profiles.includes(ref))}
                        onChange={(e) =>
                          setProfiles(e.target.checked ? [...profiles, ref] : profiles.filter((v) => v !== ref))
                        }
                      />
                      {ref}
                    </label>
                  ))}
                </div>
                <label>
                  {tr("repetitionsPerCase")}
                  <select className="j-input mt-1" value={repeats} onChange={(e) => setRepeats(Number(e.target.value))}>
                    {[1, 2, 3].map((n) => (
                      <option key={n}>{n}</option>
                    ))}
                  </select>
                </label>
                <label>
                  {tr("maximumPricePerMillionTokensCents")}
                  <input
                    type="number"
                    className="j-input mt-1"
                    min={0}
                    max={10000000}
                    required
                    placeholder={tr("enterForAFreeModel")}
                    value={price}
                    onChange={(e) => setPrice(e.target.value)}
                  />
                </label>
                <label>
                  {tr("budgetInCentsLimit")} {plan.max_cents}
                  {tr("closeParen")}
                  <input
                    type="number"
                    className="j-input mt-1"
                    min={0}
                    max={plan.max_cents}
                    required
                    value={cap}
                    onChange={(e) => setCap(e.target.value)}
                  />
                </label>
                <p className="leading-5">
                  {tr("sendFixedCasesToThisProvider")} {total} {tr("trialsAndUpTo")} {total * plan.steps}{" "}
                  {tr("requestsEstimatedMaximumCost")} {price === "" ? "—" : estimate}{" "}
                  {tr("centsAQualifyingHarnessWillApplyTo")}
                </p>
                {over && <p className="text-[var(--bad)]">{tr("estimatedCostExceedsBudgetReduceTheCandidates")}</p>}
                {!available && (
                  <p>
                    {tr("evaluationRequiresAnAvailableWorker")}
                    <a className="text-[var(--brand)]" href="#/servers">
                      {tr("configureServers")}
                    </a>
                  </p>
                )}
                <button
                  className="j-btn j-btn-primary j-btn-sm"
                  disabled={busy || over || !available || !total || price === "" || cap === ""}
                >
                  {tr("confirmCostAndStart")}
                </button>
                <label className="border-t border-[var(--line2)] pt-3">
                  {tr("setTheHarnessForNewRunsManually")}
                  <select className="j-input mt-1" value={choice} onChange={(e) => setChoice(e.target.value)}>
                    {plan.available.map((ref) => (
                      <option key={ref}>{ref}</option>
                    ))}
                  </select>
                </label>
                <button
                  type="button"
                  className="j-btn j-btn-sm"
                  disabled={busy || choice === model.harness}
                  onClick={() =>
                    perform(async () => {
                      await api(`${base}/harness`, { method: "PUT", body: JSON.stringify({ harness: choice }) });
                      setPlan(undefined);
                      setRefresh((n) => n + 1);
                      await reload();
                    })
                  }
                >
                  {tr("switchAndMarkAsUnevaluated")}
                </button>
              </form>
            )}
          </>
        ))}
      {error && (
        <p role="alert" className="text-[var(--bad)]">
          {error}
        </p>
      )}
    </div>
  );
}
