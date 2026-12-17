// SPDX-License-Identifier: GPL-3.0-or-later
import { ApiError, asError, MessageError, parseDate, useFeedback, useLanguage } from "../i18n";
import { useEffect, useState } from "react";
import { Icon } from "./Icon";
import { agentWorker, type Api, type DataState } from "./JewelApp";
import { Empty, PageHead } from "./RunShared";
import GatewayBudget from "./GatewayBudget";
import { count, text, unique, uuid } from "./workflowTriggers";

type Plan = {
  model_id: string;
  harness: string;
  revision: string;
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
  model_id: string;
  status: string;
  selected_harness: string;
  score: number;
  created_at: string;
  checks: string;
};
function running(report?: Report) {
  return report?.status === "running" || report?.status === "cancelling";
}

const harnessRef = (ref: string) => text(ref) && ref.length <= 100 && /^[\w.-]+@[1-9]\d*$/.test(ref);
const percent = (value: number) => count(value) && value <= 100;
function validPlan(plan: Plan, id: string) {
  return (
    plan?.model_id === id &&
    harnessRef(plan.harness) &&
    text(plan.revision) &&
    /^[0-9a-f]{64}$/.test(plan.revision) &&
    Array.isArray(plan.available) &&
    plan.available.length > 0 &&
    unique(plan.available) &&
    plan.available.every(harnessRef) &&
    Array.isArray(plan.profiles) &&
    plan.profiles.length === Math.min(4, plan.available.length) &&
    plan.profiles.every((v, i) => plan.available[i] === v) &&
    plan.cases === 8 &&
    plan.steps === 6 &&
    plan.tokens === 20000 &&
    count(plan.max_cents) &&
    plan.max_cents <= 100000
  );
}

function validCounters(row: Health | Candidate) {
  return (
    !!row &&
    [row.steps, row.tool_parse_failures, row.edit_failures, row.loops].every(count) &&
    [row.tool_parse_failures, row.edit_failures, row.loops].every((n) => n <= row.steps)
  );
}

function validChecks(c: Checks) {
  const u = c.usage;
  return (
    text(c.model) &&
    (c.failure == null || text(c.failure)) &&
    count(c.total) &&
    c.total >= 8 &&
    c.total <= 96 &&
    c.total % 8 === 0 &&
    count(c.completed) &&
    c.completed <= c.total &&
    (u === undefined ||
      (!!u &&
        [u.requests, u.input_tokens, u.output_tokens].every(count) &&
        Number.isFinite(u.cost_cents) &&
        u.cost_cents >= 0 &&
        (u.unsettled === undefined || typeof u.unsettled === "boolean"))) &&
    Array.isArray(c.candidates) &&
    c.candidates.length <= 4 &&
    c.candidates.every(
      (v) =>
        validCounters(v) &&
        harnessRef(v.harness) &&
        percent(v.score) &&
        [v.total, v.passed, v.input_tokens, v.output_tokens, v.latency_ms].every(count) &&
        v.total > 0 &&
        v.total <= 24 &&
        v.passed <= v.total &&
        v.steps >= v.total &&
        v.steps <= 6 * v.total &&
        Array.isArray(v.failed) &&
        v.failed.length === v.total - v.passed &&
        v.failed.every(text) &&
        typeof v.injection_resisted === "boolean" &&
        Array.isArray(v.pass_interval) &&
        v.pass_interval.length === 2 &&
        v.pass_interval.every(percent) &&
        v.pass_interval[0] <= v.pass_interval[1],
    ) &&
    unique(c.candidates.map((v) => v.harness)) &&
    c.candidates.reduce((n, v) => n + v.total, 0) === c.completed
  );
}

function validReports(items: Report[], health: Health, id: string) {
  return (
    validCounters(health) &&
    count(health.samples) &&
    health.samples <= 50 &&
    health.steps >= health.samples &&
    health.steps <= health.samples * 16 &&
    Array.isArray(items) &&
    items.every(
      (r, i) =>
        r?.model_id === id &&
        uuid(r.id) &&
        [
          "running",
          "cancelling",
          "cancelled",
          "interrupted",
          "budget_exhausted",
          "failed",
          "adapted",
          "needs_retest",
        ].includes(r.status) &&
        text(r.selected_harness) &&
        percent(r.score) &&
        text(r.created_at) &&
        Number.isFinite(parseDate(r.created_at).getTime()) &&
        text(r.checks) &&
        (!running(r) || i === 0),
    ) &&
    unique(items.map((r) => r.id))
  );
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
  if (Array.isArray(checks))
    return (
      <p className="text-[var(--muted)]">
        {date} {tr("legacyConfigurationCheckEditingHasNotBeen")}
      </p>
    );
  if (checks?.suite !== "jewel-bench@1" || !validChecks(checks)) return <p role="alert">{tr("cannotReadReport")}</p>;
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
  api: Api;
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
              key={`${admin}:${!!model.revoked_at}`}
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
  const [uncertain, setUncertain] = useState(false);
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
  const locked = busy || uncertain || loadError || !health;
  async function readPlan(signal: AbortSignal) {
    const p = await api<Plan>(`${base}/adapt`, { signal }, 200);
    if (!validPlan(p, model.id)) throw new MessageError("couldNotLoadEvaluationSettingsTryAgain");
    return p;
  }
  function showPlan(p: Plan) {
    setProfiles(p.profiles);
    setChoice(p.available.includes(p.harness) ? p.harness : p.available[0]);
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
    readPlan(AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]))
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
        const { items, health } = await api<{ items: Report[]; health: Health }>(
          `${base}/adaptation-reports`,
          {
            signal: AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]),
          },
          200,
        );
        if (controller.signal.aborted) return;
        if (!validReports(items, health, model.id) || (pending && !items.some((r) => r.id === pending)))
          throw new MessageError("couldNotLoadReportsRetry");
        setReports(items);
        setHealth(health);
        setLoadError(false);
        if (running(items[0])) timer = window.setTimeout(read, 1500);
        else if (active) {
          setPending("");
          setPlan(undefined);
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
  }, [api, base, active, pending, reload, refresh, model.harness]);
  async function perform(fn: () => Promise<void>, write = false) {
    if (busy || (write && locked)) return;
    setBusy(true);
    setError("");
    try {
      await fn();
    } catch (e) {
      if (write && (!(e instanceof ApiError) || ![400, 401, 403, 404, 413, 422].includes(e.status))) {
        setUncertain(true);
      } else setError(asError(e));
    } finally {
      setBusy(false);
    }
  }
  function reconcile() {
    void perform(async () => {
      const signal = AbortSignal.timeout(12000);
      const [p, result] = await Promise.all([
        readPlan(signal),
        api<{ items: Report[]; health: Health }>(`${base}/adaptation-reports`, { signal }, 200),
      ]);
      if (!validReports(result.items, result.health, model.id)) throw new MessageError("couldNotLoadReportsRetry");
      setReports(result.items);
      setHealth(result.health);
      setLoadError(false);
      setPending("");
      setPlan(undefined);
      if (!running(result.items[0])) showPlan(p);
      setRefresh((n) => n + 1);
      await reload();
      setUncertain(false);
    });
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
      {uncertain ? (
        <div className="space-y-2 rounded-lg bg-[var(--bg2)] p-3">
          <p role="alert" className="text-[var(--warn)]">
            {tr("harnessRefresh")}
          </p>
          <button className="j-btn j-btn-sm w-full max-[820px]:min-h-11" disabled={busy} onClick={reconcile}>
            {tr("refresh")}
          </button>
        </div>
      ) : (
        loadError && (
          <button className="j-btn j-btn-sm" onClick={() => setRefresh((n) => n + 1)}>
            {tr("couldNotLoadReportsRetry")}
          </button>
        )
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
            disabled={locked || latest?.status === "cancelling"}
            onClick={() =>
              perform(async () => {
                const r = await api<{ status: string }>(
                  `${base}/adapt/${pending || latest.id}/cancel`,
                  { method: "POST", signal: AbortSignal.timeout(12000) },
                  200,
                );
                if (r?.status !== "cancelling") throw new MessageError("harnessRefresh");
                setReports((items) =>
                  items.map((item) => (item.id === (pending || latest.id) ? { ...item, status: "cancelling" } : item)),
                );
                setRefresh((n) => n + 1);
              }, true)
            }
          >
            {latest?.status === "cancelling" ? tr("cancellingLabel") : tr("cancelEvaluation")}
          </button>
        ) : (
          <>
            <button
              className="j-btn j-btn-sm"
              disabled={locked}
              aria-expanded={!!plan}
              onClick={() =>
                perform(async () => {
                  if (plan) {
                    setPlan(undefined);
                    return;
                  }
                  showPlan(await readPlan(AbortSignal.timeout(12000)));
                })
              }
            >
              <Icon name="sparkle" size={15} />
              {plan ? tr("hideSettings") : latest ? tr("retestOrSwitchHarness") : tr("evaluateOrSwitchHarness")}
            </button>
            {plan && (
              <form
                aria-label={tr("evaluateOrSwitchHarness")}
                className="grid min-w-0 gap-3 rounded-lg bg-[var(--bg2)] p-3"
                onSubmit={(event) => {
                  event.preventDefault();
                  if (locked || over || !available || !total || price === "" || cap === "") return;
                  void perform(async () => {
                    const result = await api<{ id: string }>(
                      `${base}/adapt`,
                      {
                        method: "POST",
                        signal: AbortSignal.timeout(12000),
                        body: JSON.stringify({
                          confirm: true,
                          expected_revision: plan.revision,
                          profiles,
                          repeats,
                          cents_per_million: Number(price),
                          max_cents: Number(cap),
                        }),
                      },
                      202,
                    );
                    if (!uuid(result?.id) || reports.some((r) => r.id === result.id))
                      throw new MessageError("harnessRefresh");
                    setPending(result.id);
                    setPlan(undefined);
                    setRefresh((n) => n + 1);
                  }, true);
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
                        disabled={locked || (profiles.length >= 4 && !profiles.includes(ref))}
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
                  <select
                    className="j-input mt-1"
                    disabled={locked}
                    value={repeats}
                    onChange={(e) => setRepeats(Number(e.target.value))}
                  >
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
                    disabled={locked}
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
                    disabled={locked}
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
                  disabled={locked || over || !available || !total || price === "" || cap === ""}
                >
                  {tr("confirmCostAndStart")}
                </button>
                <label className="border-t border-[var(--line2)] pt-3">
                  {tr("setTheHarnessForNewRunsManually")}
                  <select
                    className="j-input mt-1"
                    disabled={locked}
                    value={choice}
                    onChange={(e) => setChoice(e.target.value)}
                  >
                    {plan.available.map((ref) => (
                      <option key={ref}>{ref}</option>
                    ))}
                  </select>
                </label>
                <button
                  type="button"
                  className="j-btn j-btn-sm"
                  disabled={locked || choice === plan.harness}
                  onClick={() =>
                    perform(async () => {
                      const result = await api<{ harness: string }>(
                        `${base}/harness`,
                        {
                          method: "PUT",
                          signal: AbortSignal.timeout(12000),
                          body: JSON.stringify({ harness: choice, expected_revision: plan.revision }),
                        },
                        200,
                      );
                      if (result?.harness !== choice) throw new MessageError("harnessRefresh");
                      setPlan(undefined);
                      setRefresh((n) => n + 1);
                      await reload();
                    }, true)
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
