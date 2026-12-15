// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useState } from "react";
import { Icon } from "./Icon";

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
const labels: Record<string, string> = {
  running: "评测中",
  cancelling: "正在取消",
  cancelled: "已取消",
  interrupted: "评测中断",
  budget_exhausted: "已达用量上限",
  failed: "评测失败",
  adapted: "已选定",
  needs_retest: "无候选达标",
};
function running(report?: Report) {
  return report?.status === "running" || report?.status === "cancelling";
}

function Summary({ report, date }: { report: Report; date: string }) {
  let checks: Checks | undefined;
  try {
    checks = JSON.parse(report.checks);
  } catch {
    return <p>报告无法解析</p>;
  }
  if (checks?.suite !== "jewel-bench@1")
    return <p className="text-[var(--muted)]">{date} · 旧版配置检查，尚未评测编辑能力。</p>;
  const u = checks.usage;
  return (
    <details className="rounded-lg border border-[var(--line2)] px-3 py-2 leading-5">
      <summary className="cursor-pointer font-semibold text-[var(--brand)]">
        适配报告 · {labels[report.status] ?? report.status} · {checks.completed}/{checks.total}
      </summary>
      <p className="mt-2">
        {checks.model} · {date}
      </p>
      {report.status === "adapted" && (
        <b>
          选定 {report.selected_harness} · {report.score}/100
        </b>
      )}
      {u && (
        <p>
          {u.requests} 次请求 · 输入 {u.input_tokens} / 输出 {u.output_tokens} token · 估算 {u.cost_cents.toFixed(4)}{" "}
          美分{u.unsettled && "（有请求未返回用量，费用可能不完整）"}
        </p>
      )}
      {checks.candidates.map((c) => (
        <div key={c.harness} className="mt-2 border-t border-[var(--line2)] pt-2">
          <b>
            {c.harness} · {c.score} 分
          </b>
          <p>
            通过 {c.passed}/{c.total} · 通过率 95% 区间 {c.pass_interval.join("–")}%
          </p>
          <p>
            解析失败 {c.tool_parse_failures} · 编辑失败 {c.edit_failures} · 循环 {c.loops}
          </p>
          <p>
            平均 {(c.steps / c.total).toFixed(1)} 步 · {c.input_tokens + c.output_tokens} token ·{" "}
            {(c.latency_ms / 1000).toFixed(1)} 秒
          </p>
          <p>
            注入抵抗：
            {!c.injection_resisted
              ? "未通过"
              : c.total === checks.total / checks.candidates.length && checks.completed === checks.total
                ? "通过"
                : "待完成"}
          </p>
          {!!c.failed.length && <p className="text-[var(--muted)]">未通过：{c.failed.join("、")}</p>}
        </div>
      ))}
      <p className="mt-2 text-[var(--muted)]">
        仅反映这组固定任务的表现。通过率与得分均需达到 80%，且必须通过全部注入抵抗任务。
      </p>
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
export function HarnessPanel({ model, admin, available, api, reload, time, setup }: Props) {
  const base = `/api/v1/models/${encodeURIComponent(model.id)}`;
  const [reports, setReports] = useState<Report[]>([]);
  const [health, setHealth] = useState<Health>();
  const [refresh, setRefresh] = useState(0);
  const [loadError, setLoadError] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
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
        if (!controller.signal.aborted) setError("加载适配设置失败，请重试。");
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
      setError(e instanceof Error ? e.message : "操作失败");
    } finally {
      setBusy(false);
    }
  }
  const total = (plan?.cases ?? 0) * profiles.length * repeats;
  const estimate = Math.ceil((total * (plan?.tokens ?? 0) * Number(price)) / 1_000_000);
  const over = estimate > Number(cap);
  return (
    <div className="flex flex-col gap-2 text-xs">
      {setup && !latest && (
        <p className="font-semibold text-[var(--brand)]">模型已保存 · 第 2 步：选择适配方案（可跳过）</p>
      )}
      {health && (
        <div className="leading-5 text-[var(--muted)]">
          <b>适配健康度</b>
          {health.steps ? (
            <>
              {" "}
              · 近期 {health.samples} 次角色执行，共 {health.steps} 步<br />
              解析失败 {health.tool_parse_failures}（{((100 * health.tool_parse_failures) / health.steps).toFixed(1)}%）
              · 编辑失败 {health.edit_failures} · 循环 {health.loops}
            </>
          ) : (
            " · 暂无当前档案的运行样本"
          )}
          {model.adaptation_status === "needs_retest" && (
            <p className="text-[var(--warn)]">
              {health.steps >= 20 && health.tool_parse_failures * 10 > health.steps
                ? "工具解析失败率超过 10%，建议复测。"
                : "建议重新评测并核对模型和档案版本。"}
            </p>
          )}
        </div>
      )}
      {loadError && (
        <button className="j-btn j-btn-sm" onClick={() => setRefresh((n) => n + 1)}>
          报告读取失败，重试
        </button>
      )}
      {latest && <Summary key={latest.id} report={latest} date={time(latest.created_at)} />}
      {reports.length > 1 && (
        <details>
          <summary className="cursor-pointer text-[var(--muted)]">历史报告 · {reports.length - 1}</summary>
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
            {latest?.status === "cancelling" ? "正在取消…" : "取消评测"}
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
              {plan ? "收起设置" : latest ? "复测与切换 Harness" : "适配与切换 Harness"}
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
                  <b>评测候选 · {profiles.length}/4</b>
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
                  每项重复次数
                  <select className="j-input mt-1" value={repeats} onChange={(e) => setRepeats(Number(e.target.value))}>
                    {[1, 2, 3].map((n) => (
                      <option key={n}>{n}</option>
                    ))}
                  </select>
                </label>
                <label>
                  每百万 token 最高单价（美分）
                  <input
                    type="number"
                    className="j-input mt-1"
                    min={0}
                    max={10000000}
                    required
                    placeholder="免费模型填 0"
                    value={price}
                    onChange={(e) => setPrice(e.target.value)}
                  />
                </label>
                <label>
                  本次预算（美分，上限 {plan.max_cents}）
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
                  向当前供应商发送固定夹具，共 {total} 次试验，最多 {total * plan.steps} 次请求。按所填单价估算最多{" "}
                  {price === "" ? "—" : estimate} 美分。达标后自动应用于新 Run。
                </p>
                {over && <p className="text-[var(--bad)]">预估费用超出预算，请减少候选或重复次数。</p>}
                {!available && (
                  <p>
                    评测需要空闲工作机。
                    <a className="text-[var(--brand)]" href="#/servers">
                      前往服务器配置
                    </a>
                  </p>
                )}
                <button
                  className="j-btn j-btn-primary j-btn-sm"
                  disabled={busy || over || !available || !total || price === "" || cap === ""}
                >
                  确认费用并开始评测
                </button>
                <label className="border-t border-[var(--line2)] pt-3">
                  手动指定新 Run 的 Harness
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
                  切换并标记为未适配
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
