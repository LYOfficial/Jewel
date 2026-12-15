// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useState } from "react";
import { subscribe } from "./replay";

type Api = <T>(path: string, init?: RequestInit) => Promise<T>;
export type Origin = {
  source_provider?: string;
  original_number?: string;
  original_login?: string;
  local_author?: string;
  source_url?: string;
  author?: string;
};
export function attribution(row: Origin) {
  return row.source_provider
    ? `${row.source_provider} · @${row.original_login} · ${row.local_author ? `已关联 @${row.local_author}` : "待认领"}`
    : row.author;
}
type Note = Origin & { kind: string; body: string; created_at: string; detail: string };
type Pull = Origin & {
  id: string;
  title: string;
  body: string;
  created_at: string;
  state: string;
  source_branch: string;
  target_branch: string;
};
export function HistoricalPull({ api, pr }: { api: Api; pr: Pull }) {
  const [notes, setNotes] = useState<Note[]>();
  const [error, setError] = useState("");
  useEffect(() => {
    void api<{ items: Note[] }>(`/api/v1/pull-requests/${pr.id}/history`)
      .then((r) => setNotes(r.items))
      .catch((e) => setError(String(e)));
  }, [api, pr.id]);
  return (
    <div className="grid min-w-0 gap-4 break-words text-sm">
      <h1 className="text-2xl font-bold">
        #{pr.original_number} · {pr.title}
      </h1>
      <section className="j-card grid gap-3 p-[18px]">
        <div className="flex flex-wrap items-center gap-2">
          <span className="j-chip">历史归档 · {pr.state}</span>
          {pr.source_branch} → {pr.target_branch}
          <a className="j-btn j-btn-sm ml-auto" href={pr.source_url} target="_blank" rel="noreferrer">
            查看原文
          </a>
        </div>
        <p className="text-[var(--muted)]">
          {attribution(pr)} · {pr.created_at}
        </p>
        <p className="whitespace-pre-wrap">{pr.body}</p>
      </section>
      <section className="j-card grid gap-3 p-[18px]">
        <h2 className="font-bold">历史评论与审阅</h2>
        <p className="text-[var(--muted)]">这些记录只用于查阅，不参与 Jewel 审批。</p>
        {error && <p role="alert">{error}</p>}
        {notes?.length === 0 && <p>没有历史评论。</p>}
        {notes?.map((n, i) => {
          const d = JSON.parse(n.detail);
          return (
            <div key={i} className="rounded-lg bg-[var(--bg2)] p-3">
              <b>{attribution(n)}</b> · {n.created_at}
              <p className="text-xs text-[var(--muted)]">
                {[n.kind, d.state, d.path, d.line].filter(Boolean).join(" · ")}
              </p>
              <p className="mt-2 whitespace-pre-wrap">{n.body}</p>
            </div>
          );
        })}
      </section>
    </div>
  );
}

type Repo = {
  source: string;
  owner: string;
  name: string;
  permission: "owner" | "admin" | "write" | "read";
  private: boolean;
  archived: boolean;
  fork: boolean;
  imported: boolean;
  size_kib: number;
  updated: string;
};
type Catalog = { items: Repo[]; owners: string[]; default_owner: string; diagnostics: string[]; max_mib: number };
type Selection = { source: string; owner: string; name: string; allow_readonly: boolean };
type Preview = { items: (Selection & { skip: boolean; branch: string })[]; confirmation: string; size_kib: number };
type Job = {
  id: string;
  provider: string;
  created_at: string;
  state: string;
  cursor?: string;
  imported: number;
  skipped: number;
  failed: number;
};
type Summary = {
  refs: number;
  commits: number;
  pulls: number;
  issues: number;
  comments: number;
  lfs: boolean;
  history: boolean;
  branch: string;
  contributors: { email: string; commits: number; user: string | null }[];
  unclaimed: string[];
  missing: string[];
};
type Report = {
  job: Job;
  items: {
    item: { id: string; target_owner: string; target_name: string; state: string; error?: string; source_url: string };
    summary: Summary | null;
  }[];
  excluded: string[];
};
const root = "/api/v1/import-jobs";
const steps = ["来源授权", "选择仓库", "目标映射", "预览确认", "迁入进度", "迁入报告"];
const states: Record<string, string> = {
  queued: "排队中",
  running: "迁入中",
  cancelled: "已取消",
  succeeded: "成功",
  failed: "失败",
  skipped: "跳过",
};
const permissions = { owner: "所有者", admin: "管理", write: "写入", read: "只读" };
const size = (k: number) => (k >= 1024 ? `${(k / 1024).toFixed(1)} MiB` : `${k} KiB`);
const active = (j: Job) => ["queued", "running"].includes(j.state);

export function ImportPage({ api, id, refresh }: { api: Api; id?: string; refresh: () => Promise<void> }) {
  const [step, setStep] = useState(id ? 4 : 0);
  const [provider, setProvider] = useState("github");
  const [pat, setPat] = useState("");
  const [catalog, setCatalog] = useState<Catalog>();
  const [selected, select] = useState<Selection[]>([]);
  const [history, setHistory] = useState(true);
  const [collision, setCollision] = useState("skip");
  const [preview, setPreview] = useState<Preview>();
  const [report, setReport] = useState<Report>();
  const [jobs, setJobs] = useState<Job[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const access = { provider, pat };
  const plan = { access, repositories: selected, history, collision };
  useEffect(() => {
    let ignore = false;
    let stop: (() => void) | undefined;
    if (!id) {
      void api<{ items: Job[] }>(root)
        .then((r) => setJobs(r.items))
        .catch((e) => setError(String(e)));
      return;
    }
    const path = `${root}/${encodeURIComponent(id)}`;
    async function load() {
      try {
        const r = await api<Report>(path);
        if (ignore) return;
        setReport(r);
        if (!active(r.job)) {
          setStep(5);
          void refresh();
          return;
        }
        stop = subscribe<Job & { sequence: number }>(path + "/events", -1, (rows) => {
          const job = rows.at(-1)!;
          setReport((old) => (old ? { ...old, job } : old));
          if (!active(job)) {
            stop?.();
            void load();
          }
        });
      } catch (e) {
        if (!ignore) setError(String(e));
      }
    }
    void load();
    return () => {
      ignore = true;
      stop?.();
    };
  }, [api, id, refresh]);
  async function advance() {
    setBusy(true);
    setError("");
    const post = <T,>(suffix: string, body: unknown) =>
      api<T>(root + suffix, { method: "POST", body: JSON.stringify(body) });
    try {
      if (step === 0) {
        setCatalog(await post<Catalog>("/discover", access));
        select([]);
      }
      if (step === 2) setPreview(await post<Preview>("/preview", plan));
      if (step === 3) {
        const job = await post<{ id: string }>("", { ...plan, confirmation: preview?.confirmation });
        setPat("");
        location.hash = `/imports/${job.id}`;
        return;
      }
      if (step === 4) {
        if (confirm("取消尚未发布的仓库？已迁入的仓库会保留。")) await post(`/${id}/cancel`, {});
        return;
      }
      setStep(step + 1);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }
  const change = (s: Selection, patch: Partial<Selection>) =>
    select(selected.map((v) => (v === s ? { ...v, ...patch } : v)));
  const disabled =
    busy ||
    (!step && !pat.trim()) ||
    (step === 1 && !selected.length) ||
    (step === 2 && selected.some((s) => !s.name.trim()));
  return (
    <div className="grid min-w-0 gap-4 break-words text-sm">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h1 className="text-[25px] font-bold">迁入仓库</h1>
        <a className="j-btn" href="#/repos">
          返回仓库
        </a>
      </div>
      <div className="j-card overflow-hidden">
        <ol className="grid grid-cols-6 gap-2 border-b border-[var(--line2)] p-4 max-[820px]:grid-cols-3">
          {steps.map((label, i) => (
            <li
              key={label}
              aria-current={step === i ? "step" : undefined}
              className={`rounded-lg px-2 py-2 text-center text-xs ${step === i ? "bg-[var(--brand-soft)] font-bold text-[var(--brand)]" : "text-[var(--muted)]"}`}
            >
              {i + 1} · {label}
            </li>
          ))}
        </ol>
        {step < 4 && (
          <p className="hidden p-4 max-[700px]:block">请在桌面端继续配置。已有任务的进度和报告可在下方查看。</p>
        )}
        {error && (
          <p role="alert" className="p-4 text-[var(--bad)]">
            {error}
          </p>
        )}
        <div className={`grid min-w-0 gap-4 p-[18px] ${step < 4 ? "max-[700px]:hidden" : ""}`}>
          <h2 className="font-bold">{steps[step]}</h2>
          {step === 0 && (
            <>
              <div className="flex gap-2">
                {["GitHub", "Gitee"].map((name) => (
                  <button
                    className={`j-btn ${provider === name.toLowerCase() ? "j-btn-primary" : ""}`}
                    key={name}
                    onClick={() => {
                      setProvider(name.toLowerCase());
                      setPat("");
                    }}
                  >
                    {name}
                  </button>
                ))}
              </div>
              <label className="grid max-w-xl gap-2">
                个人访问令牌 (PAT)
                <input
                  className="j-input"
                  type="password"
                  autoComplete="off"
                  placeholder="仅授予所选仓库的读取权限"
                  value={pat}
                  onChange={(e) => setPat(e.target.value)}
                />
              </label>
              <p className="max-w-2xl leading-6 text-[var(--muted)]">
                使用能读取代码、组织成员关系、Issue 和 PR 的令牌。仅本次迁入使用，任务结束即删除。迁入仓库默认私有；Git
                LFS 仅保留指针。
              </p>
            </>
          )}
          {step === 1 && catalog && (
            <>
              {catalog.diagnostics.map((d) => (
                <p className="text-[var(--muted)]" key={d}>
                  {d}
                </p>
              ))}
              {!catalog.items.length && <p>没有可迁入的仓库，请检查令牌权限。</p>}
              {[...new Set(catalog.items.map((r) => r.owner))].map((owner) => (
                <fieldset key={owner} className="min-w-0">
                  <legend className="font-bold">{owner}</legend>
                  {catalog.items
                    .filter((r) => r.owner === owner)
                    .map((r) => {
                      const checked = selected.some((s) => s.source === r.source);
                      return (
                        <label className="flex items-center gap-3 border-b border-[var(--line2)] py-3" key={r.source}>
                          <input
                            type="checkbox"
                            checked={checked}
                            disabled={!checked && (selected.length >= 20 || r.size_kib > catalog.max_mib * 1024)}
                            onChange={() => {
                              if (checked) {
                                select(selected.filter((s) => s.source !== r.source));
                                return;
                              }
                              if (
                                r.permission === "read" &&
                                !confirm(`我有权复制 ${r.owner}/${r.name} 的只读代码。确认继续？`)
                              )
                                return;
                              select([
                                ...selected,
                                {
                                  source: r.source,
                                  owner: catalog.owners.includes(r.owner) ? r.owner : catalog.default_owner,
                                  name: r.name,
                                  allow_readonly: r.permission === "read",
                                },
                              ]);
                            }}
                          />
                          <span className="min-w-0 flex-1">
                            <b>{r.name}</b>
                            <small className="block text-[var(--muted)]">
                              {[
                                permissions[r.permission],
                                r.private ? "私有" : "公开",
                                r.fork && "Fork",
                                r.archived && "归档",
                                r.imported && "已迁入",
                                r.updated,
                              ]
                                .filter(Boolean)
                                .join(" · ")}
                            </small>
                          </span>
                          {size(r.size_kib)}
                        </label>
                      );
                    })}
                </fieldset>
              ))}
              <p>
                已选 {selected.length} / 20 · 单仓库上限 {catalog.max_mib} MiB · LFS 对象不会迁入
              </p>
            </>
          )}
          {step === 2 && catalog && (
            <>
              {selected.map((s) => (
                <div key={s.source} className="grid grid-cols-[1.4fr_1fr_1fr] items-center gap-3">
                  <span>{s.source}</span>
                  <select
                    aria-label="目标所有者"
                    className="j-input"
                    value={s.owner}
                    onChange={(e) => change(s, { owner: e.target.value })}
                  >
                    {catalog.owners.map((o) => (
                      <option key={o}>{o}</option>
                    ))}
                  </select>
                  <input
                    aria-label="目标仓库名"
                    className="j-input"
                    value={s.name}
                    onChange={(e) => change(s, { name: e.target.value })}
                  />
                </div>
              ))}
              <label className="grid max-w-sm gap-2">
                重名处理
                <select className="j-input" value={collision} onChange={(e) => setCollision(e.target.value)}>
                  <option value="skip">跳过</option>
                  <option value="rename">添加数字后缀</option>
                  <option value="fail">停止并提示</option>
                </select>
              </label>
              <label>
                <input type="checkbox" checked={history} onChange={(e) => setHistory(e.target.checked)} /> 同时迁入
                PR、Issue 和评论
              </label>
            </>
          )}
          {step === 3 && preview && (
            <>
              <p>
                {preview.items.length} 个仓库 · 预计 {size(preview.size_kib)} · 私有 ·{" "}
                {history ? "含讨论历史" : "仅 Git"}
              </p>
              {preview.items.map((s) => (
                <div className="rounded-lg bg-[var(--bg2)] p-3" key={s.source}>
                  {s.source} →{" "}
                  <b>
                    {s.owner}/{s.name}
                  </b>{" "}
                  · {s.skip ? "跳过" : s.branch}
                </div>
              ))}
              <p className="text-[var(--muted)]">
                一次性迁入，不触发工作流、审校和部署。限流时将等待后重试。Wiki、Release、LFS 对象与 Secrets 不会迁入。
              </p>
            </>
          )}
          {report && (
            <>
              <p>
                {report.job.provider} · {states[report.job.state]} ·{" "}
                {report.job.cursor ||
                  `迁入 ${report.job.imported} · 跳过 ${report.job.skipped} · 失败 ${report.job.failed}`}
              </p>
              {report.items.map(({ item, summary: s }) => (
                <section key={item.id} className="grid min-w-0 gap-2 rounded-lg bg-[var(--bg2)] p-4">
                  <b>
                    {item.target_owner}/{item.target_name} · {states[item.state]}
                  </b>
                  <small>{item.source_url}</small>
                  {item.error && <p className="text-[var(--bad)]">{item.error}</p>}
                  {s && (
                    <>
                      <a className="text-[var(--brand)]" href={`#/r/${item.target_owner}~${item.target_name}`}>
                        查看仓库 →
                      </a>
                      <p>
                        {s.branch} · {s.refs} 个分支和标签 · {s.commits} 次提交 ·{" "}
                        {s.history
                          ? `${s.pulls} 个 PR · ${s.issues} 个 Issue · ${s.comments} 条评论与审阅`
                          : "未选择讨论历史"}
                      </p>
                      {s.lfs && <p className="text-[var(--warn)]">检测到 Git LFS，仅保留指针。</p>}
                      <b>贡献者映射 · 默认分支</b>
                      {s.contributors.map((c) => (
                        <div className="flex flex-wrap justify-between gap-1" key={c.email}>
                          <span className="min-w-0">
                            {c.email} · {c.commits} 次
                          </span>
                          <span>{c.user ? `@${c.user}` : "待认领"}</span>
                        </div>
                      ))}
                      {!!s.unclaimed.length && <p>待认领作者：{s.unclaimed.join("、")}</p>}
                      {!!s.missing.length && <p>未迁入：{s.missing.join("、")}</p>}
                    </>
                  )}
                </section>
              ))}
              {step === 5 && (
                <>
                  <p className="leading-6 text-[var(--muted)]">未迁移项：{report.excluded.join("、")}</p>
                  <a href="#/imports" className="j-btn w-fit">
                    返回迁入列表
                  </a>
                </>
              )}
            </>
          )}
          {step < 5 && (
            <div className="flex justify-end gap-2">
              {step > 0 && step < 4 && (
                <button
                  disabled={busy}
                  className="j-btn"
                  onClick={() => {
                    setStep(step - 1);
                    setError("");
                  }}
                >
                  上一步
                </button>
              )}
              <button disabled={disabled} className="j-btn j-btn-primary" onClick={() => void advance()}>
                {busy ? "处理中…" : ["发现仓库", "下一步", "生成预览", "确认迁入", "取消迁入"][step]}
              </button>
            </div>
          )}
        </div>
      </div>
      {step === 0 && !!jobs.length && (
        <div className="j-card grid gap-3 p-[18px]">
          <h2 className="font-bold">我的迁入记录</h2>
          {jobs.map((job) => (
            <a
              key={job.id}
              className="flex flex-wrap justify-between gap-2 text-[var(--brand)]"
              href={`#/imports/${job.id}`}
            >
              <span>
                {job.provider} · {job.created_at}
              </span>
              {states[job.state]} →
            </a>
          ))}
        </div>
      )}
    </div>
  );
}
