"use client";

import { FormEvent, ReactNode, useCallback, useEffect, useMemo, useState } from "react";
import { Icon, type IconName } from "./Icon";

type Repository = { id: string; owner: string; name: string; default_branch: string; visibility: string; created_at: string };
type TreeEntry = { name: string; kind: string; mode: string; object_id: string };
type EditorChange = { path: string; content: string | null; previous_path?: string };
type CommitSummary = { id: string; author_name: string; author_email: string; authored_at: string; subject: string };
type BranchSummary = { name: string; object_id: string; subject: string };
type Task = { id: string; repository_id: string; repository_owner: string; repository_name: string; title: string; description: string; mode: string; merge_policy: string; max_rework: number; created_at: string };
type Run = { id: string; task_id: string; state: string; rework_count: number; created_at: string; updated_at: string };
type RunEvent = { sequence: number; state: string; message: string; created_at: string };
type RunTakeover = { id: string; run_id: string; holder: string; status: string; expires_at: string; acquired_at: string; returned_at?: string | null; note?: string | null; commit_id?: string | null; diff_summary?: string | null };
type Job = { id: string; run_id: string; workflow_name: string; job_key: string; needs: string; matrix: string; state: string; trust_level: string; runner_server_id?: string | null; error?: string | null; created_at: string; started_at?: string | null; finished_at?: string | null };
type JobLog = { job_id: string; sequence: number; stream: string; content: string; created_at: string };
type JobArtifact = { digest: string; size: number; media_type: string; retention_until: string; created_at: string };
type Server = { id: string; name: string; host: string; port: number; user: string; role: string; region: string; status: string; host_key_confirmed: number; host_key_fingerprint: string };
type Model = { id: string; name: string; base_url: string; model: string; protocol: string; scope: string; harness: string; adaptation_status: string; api_key_last4: string };
type AdaptationReport = { id: string; model_id: string; selected_harness: string; status: string; score: number; checks: string; created_at: string };
type Deployment = { id: string; run_id: string; server_id: string; revision: string; state: string; health: string; rollback_revision?: string | null; created_at: string; updated_at: string };
type PullRequest = { id: string; repository_id: string; repository_owner: string; repository_name: string; title: string; body: string; source_branch: string; target_branch: string; state: string; created_at: string; updated_at: string };
type Issue = { id: string; repository_id: string; repository_owner: string; repository_name: string; title: string; body: string; state: string; author: string; created_at: string; updated_at: string };
type IssueComment = { id: string; issue_id: string; author: string; body: string; created_at: string };
type DiffSummary = { source_branch: string; target_branch: string; source_oid: string; target_oid: string; patch: string };
type Review = { id: string; pull_request_id: string; reviewer: string; decision: string; body: string; submitted_at: string; source_oid: string | null; target_oid: string | null };
type Status = { name: string; status: string; version: string };
type User = { id: string; username: string; display_name: string; kind: string; created_at: string };
type AuthResult = { token: string; user: User; is_superadmin: boolean; must_change_password: boolean };
type FormModalName = "task" | "repo" | "server" | "model";
type ModalName = FormModalName | "token" | "clone" | "notifications";

type DataState = { status: Status | null; repositories: Repository[]; tasks: Task[]; runs: Run[]; servers: Server[]; models: Model[]; deployments: Deployment[]; pullRequests: PullRequest[]; users: User[] };
type DetailState = { run: Run; events: RunEvent[]; jobs: Job[]; takeover: RunTakeover | null } | null;
type PrDetailState = { pullRequest: PullRequest; reviews: Review[] } | null;

const EMPTY_DATA: DataState = { status: null, repositories: [], tasks: [], runs: [], servers: [], models: [], deployments: [], pullRequests: [], users: [] };
const phaseNames = ["Created", "Queued", "Planning", "Working", "PR", "Review", "Merge", "Deploy"];
const navItems = [
  ["/", "home", "工作台"], ["/repos", "book", "仓库"], ["/runs", "play", "Run"], ["/servers", "server", "服务器"],
  ["/models", "cpu", "模型"], ["/deploys", "cloud", "部署"], ["/admin", "shield", "管理"],
] as const;

function esc(value: unknown) {
  return String(value ?? "");
}
function shortId(value: string) { return value ? value.slice(0, 8) : "—"; }
function time(value?: string) {
  if (!value) return "—";
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? value : date.toLocaleString("zh-CN", { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" });
}
function statusKind(value: string) {
  if (["Succeeded", "succeeded", "Completed", "healthy", "online", "merged", "approved"].includes(value)) return "ok";
  if (["NeedsHuman", "Paused", "Review", "pending", "degraded"].includes(value)) return "warn";
  if (["Failed", "failed", "VerifyFailed", "DeployFailed", "RolledBack", "Cancelled", "cancelled", "offline", "rejected"].includes(value)) return "bad";
  return "run";
}
function phaseIndex(value: string) {
  const map: Record<string, number> = { Created: 0, Queued: 1, Planning: 2, Working: 3, NeedsHuman: 3, PR: 4, Reviewing: 5, Review: 5, Merge: 6, Deploying: 7, Succeeded: 8, RolledBack: 7 };
  return map[value] ?? 1;
}
function jobMeta(job: Job) {
  try {
    const needs = JSON.parse(job.needs) as string[];
    const matrix = JSON.parse(job.matrix) as Record<string, string>;
    const parts = [needs.length ? "依赖 " + needs.join("、") : "无前置依赖"];
    const values = Object.entries(matrix).map(([key, value]) => key + "=" + value);
    if (values.length) parts.push(values.join(" · "));
    parts.push(job.trust_level);
    return parts.join(" · ");
  } catch {
    return job.trust_level;
  }
}

function Chip({ value, pulse = false }: { value: string; pulse?: boolean }) {
  const kind = statusKind(value);
  return <span className={`j-chip j-chip-${kind}`}>{pulse && <i className="j-pulse h-1.5 w-1.5 rounded-full bg-current" />} {value}</span>;
}

function IconBox({ children, kind = "run" }: { children: ReactNode; kind?: string }) {
  return <span className={`flex h-[34px] w-[34px] flex-none items-center justify-center rounded-[10px] ${kind === "ok" ? "bg-[var(--ok-soft)] text-[var(--ok)]" : kind === "warn" ? "bg-[var(--warn-soft)] text-[var(--warn)]" : kind === "bad" ? "bg-[var(--bad-soft)] text-[var(--bad)]" : "bg-[var(--brand-soft)] text-[var(--brand)]"}`}>{children}</span>;
}

function Layout({ path, children, onNewTask, onToken, onTheme, onNotifications, theme, tokenSet, search, setSearch }: { path: string; children: ReactNode; onNewTask: () => void; onToken: () => void; onTheme: () => void; onNotifications: () => void; theme: "light" | "dark"; tokenSet: boolean; search: string; setSearch: (value: string) => void }) {
  const active = path.startsWith("/r/") ? "/repos" : path.startsWith("/run") ? "/runs" : path.startsWith("/pr") ? "/repos" : path;
  return <div className="grid min-h-screen grid-cols-[88px_minmax(0,1fr)] bg-[var(--bg)] max-[820px]:block">
    <aside className="sticky top-0 z-20 flex h-screen flex-col items-center border-r bg-[var(--card)] py-3 max-[820px]:hidden" style={{ borderColor: "var(--line)" }}>
      <a href="#/" className="mb-4 flex w-[68px] flex-col items-center gap-1 font-extrabold tracking-wide"><img src="/logo.svg" alt="Jewel" className="h-[38px] w-[38px] object-contain" /><span className="text-xs">Jewel</span></a>
      <nav className="flex w-full flex-col items-center gap-1">{navItems.map(([href, icon, label]) => <a key={href} href={`#${href}`} className={`flex w-[68px] flex-col items-center gap-0.5 rounded-xl py-2 text-[11px] transition ${active === href ? "bg-[var(--brand-soft)] font-bold text-[var(--brand)]" : "text-[var(--muted)] hover:bg-[var(--bg2)] hover:text-[var(--text)]"}`}><Icon name={icon} size={21} /><span>{label}</span></a>)}</nav>
      <div className="mt-auto flex flex-col items-center gap-2"><button className="grid h-9 w-9 place-items-center rounded-[10px] border bg-[var(--card)] text-[var(--muted)]" style={{ borderColor: "var(--line)" }} onClick={onTheme} aria-label="切换主题"><Icon name={theme === "dark" ? "sun" : "moon"} size={18} /></button><button className="grid h-9 w-9 place-items-center rounded-full bg-gradient-to-br from-orange-300 to-pink-400 font-bold text-white" onClick={onToken} aria-label="访问令牌">刘</button></div>
    </aside>
    <main className="min-w-0">
      <header className="sticky top-0 z-10 flex items-center gap-3 border-b px-7 py-3 backdrop-blur-xl max-[820px]:px-4" style={{ borderColor: "var(--line2)", background: "color-mix(in srgb,var(--bg) 90%,transparent)" }}>
        <a href="#/" className="hidden items-center gap-1.5 font-bold max-[820px]:flex"><img src="/logo.svg" alt="Jewel" className="h-6 w-6 object-contain" /> Jewel</a>
        <label className="flex h-[38px] max-w-[560px] flex-1 items-center gap-2 rounded-xl border bg-[var(--card)] px-3 text-[var(--faint)]" style={{ borderColor: "var(--line)" }}><Icon name="search" size={17} /><input value={search} onChange={(event) => setSearch(event.target.value)} placeholder="搜索或输入命令" className="min-w-0 flex-1 border-0 bg-transparent outline-none" /><kbd className="rounded-md border px-1.5 py-0.5 font-mono text-[10px]" style={{ borderColor: "var(--line)", background: "var(--bg2)" }}>Ctrl K</kbd></label>
       <div className="ml-auto flex items-center gap-2 max-[820px]:hidden"><span className="rounded-full bg-[var(--warn-soft)] px-2 py-1 text-[11px] font-bold text-[var(--warn)]">UI · 数据实时</span><span className={`flex items-center gap-1 text-xs ${tokenSet ? "text-[var(--ok)]" : "text-[var(--bad)]"}`}><i className="h-1.5 w-1.5 rounded-full bg-current" /> {tokenSet ? "API 在线" : "需要令牌"}</span><button className="j-btn j-btn-primary" onClick={onNewTask}><Icon name="plus" size={16} />新建 Task</button><button className="relative grid h-9 w-9 place-items-center rounded-[10px] border bg-[var(--card)] text-[var(--muted)]" style={{ borderColor: "var(--line)" }} aria-label="通知" onClick={onNotifications}><Icon name="bell" size={18} /><i className="absolute right-1.5 top-1 h-1.5 w-1.5 rounded-full bg-[var(--bad)]" /></button><button className="grid h-9 w-9 place-items-center rounded-[10px] border bg-[var(--card)] text-[var(--muted)]" style={{ borderColor: "var(--line)" }} onClick={onToken} aria-label="访问令牌"><Icon name="key" size={18} /></button></div>
      </header>
      <div id="view" className="mx-auto w-full max-w-[1520px] px-7 pb-16 pt-6 max-[820px]:px-4 max-[820px]:pb-20">{children}</div>
       <button className="fixed bottom-[76px] right-4 z-20 hidden h-12 w-12 place-items-center rounded-full bg-gradient-to-br from-[var(--brand)] to-[var(--brand2)] text-white shadow-xl max-[820px]:grid" onClick={onNewTask} aria-label="新建 Task"><Icon name="plus" size={23} /></button><nav className="fixed bottom-0 left-0 right-0 z-20 hidden h-[60px] items-center justify-around border-t bg-[var(--card)]/95 backdrop-blur-xl max-[820px]:flex" style={{ borderColor: "var(--line)" }}>{navItems.slice(0, 5).map(([href, icon, label]) => <a key={href} href={`#${href}`} className={`flex min-w-[60px] flex-col items-center justify-center gap-0.5 text-[10px] ${active === href ? "font-bold text-[var(--brand)]" : "text-[var(--muted)]"}`}><Icon name={icon} size={17} />{label}</a>)}</nav>
    </main>
  </div>;
}

function PageHead({ title, description, action }: { title: string; description?: string; action?: ReactNode }) {
  return <div className="mb-[18px] flex flex-wrap items-end justify-between gap-4"><div><h1 className="text-[25px] font-bold tracking-tight max-[820px]:text-[23px]">{title}</h1>{description && <p className="mt-0.5 text-sm text-[var(--muted)]">{description}</p>}</div>{action}</div>;
}

function Empty({ title, detail, action }: { title: string; detail?: string; action?: ReactNode }) {
  return <div className="px-5 py-11 text-center text-[var(--muted)]"><strong className="mb-1 block text-[var(--text)]">{title}</strong>{detail && <span>{detail}</span>}{action && <div className="mt-4">{action}</div>}</div>;
}

function ApiNotice({ onToken, message }: { onToken: () => void; message: string }) {
  return <div className="mb-4 flex flex-wrap items-center justify-between gap-3 rounded-xl border px-4 py-3 text-sm" style={{ borderColor: "color-mix(in srgb,var(--warn) 35%,var(--line))", background: "var(--warn-soft)", color: "var(--warn)" }}><span>{message}</span><button className="j-btn j-btn-sm" onClick={onToken}>设置 API 令牌</button></div>;
}

function Dashboard({ data, onNewTask, onToken, apiError }: { data: DataState; onNewTask: () => void; onToken: () => void; apiError: string | null }) {
  const activeRuns = data.runs.filter((run) => !["Succeeded", "RolledBack", "Cancelled"].includes(run.state));
  const needs = data.runs.filter((run) => run.state === "NeedsHuman");
  const today = new Date().toDateString();
  const todayRuns = data.runs.filter((run) => new Date(run.created_at).toDateString() === today).length;
  const mergedPrs = data.pullRequests.filter((pullRequest) => ["merged", "Merged"].includes(pullRequest.state)).length;
  const successfulDeployments = data.deployments.filter((deployment) => ["succeeded", "success", "Succeeded"].includes(deployment.state)).length;
  const deploymentRate = data.deployments.length ? `${Math.round((successfulDeployments / data.deployments.length) * 100)}%` : "—";
  return <><PageHead title="工作台" description="早上好，LY。今天的变更、审校和部署都在这里。" action={<button className="j-btn j-btn-primary max-[820px]:hidden" onClick={onNewTask}><Icon name="plus" size={16} />新建 Task</button>} />{apiError && <ApiNotice onToken={onToken} message={apiError} />}<div className="mb-4 grid grid-cols-4 gap-3.5 max-[820px]:grid-cols-2"><Metric icon="play" value={String(todayRuns)} label="今日 Run" delta="实时" /><Metric icon="pr" value={String(mergedPrs)} label="合并 PR" delta="累计" kind="ok" /><Metric icon="cloud" value={deploymentRate} label="部署成功率" delta={data.deployments.length ? `${data.deployments.length} 次` : "暂无数据"} kind="ok" /><Metric icon="dollar" value="—" label="今日花费" delta="未接入计费" kind="warn" /></div><div className="mb-4 grid grid-cols-[minmax(0,5fr)_minmax(0,6fr)] gap-4 max-[820px]:block"><div className="j-card max-[820px]:mb-4"><CardHead icon="alert" title="待我处理" link={needs.length ? "查看全部" : undefined} />{needs.length ? needs.slice(0, 5).map((run) => <RunAttention key={run.id} run={run} data={data} />) : <Empty title="没有需要人工处理的 Run" detail="默认合并策略为 human_required，批准前会在这里提醒。" />}</div><div className="j-card"><CardHead icon="play" title="运行中" link="全部 Run" href="#/runs" />{activeRuns.length ? activeRuns.slice(0, 5).map((run) => <RunRow key={run.id} run={run} data={data} />) : <Empty title="暂无运行记录" detail="创建一个 Task 后启动 Run。" action={<button className="j-btn j-btn-primary j-btn-sm" onClick={onNewTask}><Icon name="plus" size={15} />创建 Task</button>} />}</div></div><div className="j-card"><CardHead icon="cloud" title="最近部署" link="部署中心" href="#/deploys" />{data.deployments.length ? <DeploymentLine deployments={data.deployments.slice(0, 4)} servers={data.servers} /> : <Empty title="暂无部署" detail="部署成功后会在这里显示目标、健康状态和回滚入口。" />}</div></>;
}

function Metric({ icon, value, label, delta, kind = "run" }: { icon: IconName; value: string; label: string; delta: string; kind?: string }) {
  return <div className="j-card flex items-center gap-3 p-4"><IconBox kind={kind}><Icon name={icon} size={19} /></IconBox><div><div className="text-2xl font-bold leading-none">{value}</div><div className="text-xs text-[var(--muted)]">{label}</div></div><span className="ml-auto self-start text-[11px] font-bold text-[var(--ok)]">{delta}</span></div>;
}
function CardHead({ icon, title, link, href = "#/runs" }: { icon?: IconName; title: string; link?: string; href?: string }) { return <div className="j-card-head"><h2 className="flex items-center gap-2 text-sm font-semibold">{icon && <Icon name={icon} size={17} />}{title}</h2>{link && <a href={href} className="text-xs font-semibold text-[var(--brand)]">{link}</a>}</div>; }
function RunAttention({ run, data }: { run: Run; data: DataState }) { const task = data.tasks.find((item) => item.id === run.task_id); return <a href={`#/run/${encodeURIComponent(run.id)}`} className="flex items-center gap-3 border-b px-[18px] py-3 last:border-0 hover:bg-[var(--bg2)]" style={{ borderColor: "var(--line2)" }}><IconBox kind={statusKind(run.state)}><Icon name="hand" size={18} /></IconBox><span className="min-w-0 flex-1"><b className="block truncate text-[13px]">{task?.title ?? `Run ${shortId(run.id)}`}</b><small className="block truncate text-xs text-[var(--muted)]">{task ? `${task.repository_owner}/${task.repository_name}` : "未关联 Task"} · {time(run.updated_at)}</small></span><Chip value={run.state} /></a>; }
function RunRow({ run, data }: { run: Run; data: DataState }) { const task = data.tasks.find((item) => item.id === run.task_id); const progress = Math.min(100, Math.max(8, phaseIndex(run.state) / 8 * 100)); return <a href={`#/run/${encodeURIComponent(run.id)}`} className="grid grid-cols-[minmax(0,1fr)_auto] gap-x-3 gap-y-1 border-b px-[18px] py-3 last:border-0 hover:bg-[var(--bg2)]" style={{ borderColor: "var(--line2)" }}><b className="truncate text-[13px]">{task?.title ?? `Run ${shortId(run.id)}`}</b><Chip value={run.state} pulse={!["Succeeded", "Cancelled", "RolledBack"].includes(run.state)} /><span className="flex flex-wrap gap-3 text-xs text-[var(--muted)]"><span className="font-mono">run-{shortId(run.id)}</span><span>{task ? `${task.repository_owner}/${task.repository_name}` : "—"}</span><span>{time(run.updated_at)}</span></span><span /><div className="col-span-full h-1.5 overflow-hidden rounded-full bg-[var(--bg2)]"><i className="block h-full rounded-full" style={{ width: `${progress}%`, background: "linear-gradient(90deg,var(--brand),var(--brand2))" }} /></div></a>; }
function DeploymentLine({ deployments, servers }: { deployments: Deployment[]; servers: Server[] }) { return <div className="grid grid-cols-4 gap-2 px-[18px] py-5 max-[820px]:grid-cols-2">{deployments.map((deployment) => { const server = servers.find((item) => item.id === deployment.server_id); const bad = ["failed", "rolled_back"].includes(deployment.state); return <div className="relative flex flex-col items-center gap-1.5 text-center" key={deployment.id}><span className={`z-[1] grid h-11 w-11 place-items-center rounded-full border-2 bg-[var(--card)] ${bad ? "border-[var(--bad)] text-[var(--bad)]" : "border-[var(--ok)] text-[var(--ok)]"}`}><Icon name={bad ? "rotate" : "check"} size={19} /></span><b className="text-[13px]">{server?.name ?? `服务器 ${shortId(deployment.server_id)}`}</b><small className={bad ? "text-[var(--bad)]" : "text-[var(--ok)]"}>{deployment.state} · {time(deployment.updated_at)}</small></div>; })}</div>; }

function RunsPage({ data, onNewTask, filter, setFilter }: { data: DataState; onNewTask: () => void; filter: string; setFilter: (value: string) => void }) {
  const items = data.runs.filter((run) => `${run.id} ${run.state} ${data.tasks.find((task) => task.id === run.task_id)?.title ?? ""}`.toLowerCase().includes(filter.toLowerCase()));
  return <><PageHead title="Runs" description="追踪每一次 Agent 编辑、审校、合并和部署。" action={<button className="j-btn j-btn-primary" onClick={onNewTask}><Icon name="plus" size={16} />新建 Task</button>} /><div className="mb-3 flex flex-wrap items-center gap-2"><button className={`rounded-full border px-3.5 py-1.5 text-xs font-semibold ${!filter ? "border-[var(--brand)] bg-[var(--brand)] text-white" : "bg-[var(--card)] text-[var(--muted)]"}`} style={{ borderColor: filter ? "var(--line)" : undefined }} onClick={() => setFilter("")}>全部 {data.runs.length}</button><span className="text-xs text-[var(--muted)]">搜索框也可筛选 Run、Task 和状态</span></div><div className="j-card">{items.length ? items.map((run) => <RunRow key={run.id} run={run} data={data} />) : <Empty title="没有匹配的 Run" detail="创建 Task 或清空筛选后再试。" action={<button className="j-btn j-btn-primary j-btn-sm" onClick={onNewTask}><Icon name="plus" size={15} />创建 Task</button>} />}</div></>;
}

function WorkflowJobs({ jobs, api }: { jobs: Job[]; api: <T,>(endpoint: string, options?: RequestInit) => Promise<T> }) {
  const [selected, setSelected] = useState<string | null>(null);
  const [logs, setLogs] = useState<JobLog[]>([]);
  const [artifacts, setArtifacts] = useState<JobArtifact[]>([]);
  useEffect(() => {
    if (!selected) { setLogs([]); setArtifacts([]); return; }
    let cancelled = false;
    const load = async () => {
      try {
        const [logResult, artifactResult] = await Promise.all([
          api<{ items: JobLog[] }>(`/api/v1/jobs/${encodeURIComponent(selected)}/logs`),
          api<{ items: JobArtifact[] }>(`/api/v1/jobs/${encodeURIComponent(selected)}/artifacts`),
        ]);
        if (!cancelled) { setLogs(logResult.items); setArtifacts(artifactResult.items); }
      } catch { if (!cancelled) { setLogs([]); setArtifacts([]); } }
    };
    void load();
    return () => { cancelled = true; };
  }, [selected]);
  return <div className="j-card mb-4"><CardHead icon="play" title="Workflow Jobs" link={jobs.length ? String(jobs.length) : undefined} /><div className="divide-y" style={{ borderColor: "var(--line2)" }}>{jobs.length ? jobs.map((job) => <div className="px-[18px] py-3" style={{ borderColor: "var(--line2)" }} key={job.id}><button className="flex w-full items-center gap-3 text-left" onClick={() => setSelected(selected === job.id ? null : job.id)}><IconBox kind={statusKind(job.state)}><Icon name={job.state === "succeeded" ? "check" : job.state === "failed" ? "alert" : "play"} size={16} /></IconBox><span className="min-w-0 flex-1"><b className="block truncate text-[13px]">{job.job_key}</b><small className="block truncate text-xs text-[var(--muted)]">{jobMeta(job)}</small></span><Chip value={job.state} pulse={["queued", "running"].includes(job.state)} /></button>{selected === job.id && <><pre className="j-scrollbar mt-3 max-h-48 overflow-auto rounded-lg bg-[var(--term)] p-3 font-mono text-xs leading-6 text-[var(--term-text)]">{logs.length ? logs.map((log) => <div key={`${log.sequence}-${log.created_at}`}><span className="text-[#7d89a7]">{log.stream} </span>{log.content}</div>) : <span className="text-[#7d89a7]">暂无日志分段</span>}</pre><div className="mt-2 rounded-lg border px-3 py-2 text-xs" style={{ borderColor: "var(--line2)" }}><b className="text-[var(--muted)]">产物</b>{artifacts.length ? <div className="mt-1 space-y-1">{artifacts.map((artifact) => <div className="flex flex-wrap gap-2" key={artifact.digest}><span className="font-mono">{artifact.digest.slice(0, 12)}…</span><span>{artifact.media_type}</span><span className="text-[var(--muted)]">{Math.ceil(artifact.size / 1024)} KiB · 保留至 {time(artifact.retention_until)}</span></div>)}</div> : <div className="mt-1 text-[var(--muted)]">暂无已绑定产物</div>}</div></>}</div>) : <Empty title="尚未生成 Workflow Job" detail="Run 绑定工作流后，矩阵实例和依赖状态会显示在这里。" />}</div></div>;
}

function RunDetailPage({ detail, data, api, onTransition, onTakeover, onReturnTakeover, onToken }: { detail: DetailState; data: DataState; api: <T,>(endpoint: string, options?: RequestInit) => Promise<T>; onTransition: (id: string, state: string) => void; onTakeover: (id: string) => void; onReturnTakeover: (id: string) => void; onToken: () => void }) {
  if (!detail) return <Empty title="Run 不存在" detail="请从 Runs 列表选择一个有效的运行记录。" />;
  const { run, events, jobs, takeover } = detail;
  const task = data.tasks.find((item) => item.id === run.task_id);
  const current = phaseIndex(run.state);
  const terminal = ["Succeeded", "RolledBack", "Cancelled"].includes(run.state);
  const takeoverActive = takeover?.status === "active";
  return <><WorkflowJobs jobs={jobs} api={api} /><div className="j-card mb-4 p-4"><div className="flex items-start justify-between gap-4 max-[820px]:block"><div><div className="mb-2 flex flex-wrap items-center gap-2 text-xs text-[var(--muted)]"><span>Run</span><span>/</span><span className="font-mono">run-{shortId(run.id)}</span><Chip value={run.state} pulse={!terminal} /><span className="j-chip">{task?.mode === "group" ? "群组" : "单 Agent"}</span></div><h1 className="text-xl font-bold">{task?.title ?? `Run ${shortId(run.id)}`}</h1><p className="mt-1 text-sm text-[var(--muted)]">{task ? `${task.repository_owner}/${task.repository_name}` : "未关联 Task"} · 更新于 {time(run.updated_at)}</p></div><div className="mt-0 flex gap-2 max-[820px]:mt-3"><button className="j-btn j-btn-sm" disabled={terminal} onClick={() => onTransition(run.id, run.state === "Paused" ? "Queued" : "Paused")}><Icon name={run.state === "Paused" ? "play" : "pause"} size={15} />{run.state === "Paused" ? "恢复" : "暂停"}</button><button className="j-btn j-btn-sm j-btn-danger" disabled={terminal} onClick={() => onTransition(run.id, "Cancelled")}><Icon name="x" size={15} />取消</button><button className="j-btn j-btn-sm j-btn-warn" disabled={terminal || takeoverActive} onClick={() => onTakeover(run.id)}><Icon name="hand" size={15} />接管</button>{takeoverActive && <button className="j-btn j-btn-sm j-btn-warn" onClick={() => onReturnTakeover(run.id)}><Icon name="hand" size={15} />归还工作区</button>}</div></div><div className="mt-6 flex items-start overflow-auto">{phaseNames.map((phase, index) => <div className={`relative flex min-w-[78px] flex-1 flex-col items-center gap-1.5 text-center text-xs font-semibold ${index < current ? "text-[var(--ok)]" : index === current ? "text-[var(--brand)]" : "text-[var(--faint)]"}`} key={phase}>{index > 0 && <span className={`absolute left-[-50%] top-3.5 h-0.5 w-full ${index <= current ? "bg-[var(--ok)]" : "bg-[var(--line)]"}`} />}<span className={`z-[1] grid h-7 w-7 place-items-center rounded-full border-2 bg-[var(--card)] ${index < current ? "border-[var(--ok)] bg-[var(--ok)] text-white" : index === current ? "border-[var(--brand)] shadow-[0_0_0_4px_rgba(47,107,255,.18)]" : "border-[var(--line)]"}`}>{index < current ? <Icon name="check" size={14} /> : index === current ? <i className="j-pulse block h-2 w-2 rounded-full bg-[var(--brand)]" /> : index + 1}</span>{phase}</div>)}</div></div><div className="grid grid-cols-[272px_minmax(0,1fr)_304px] items-start gap-4 max-[1180px]:grid-cols-[240px_minmax(0,1fr)] max-[820px]:block"><div className="j-card max-[820px]:mb-4"><CardHead title="计划 / 时间线" /><div className="p-4">{["阅读项目结构和约束", "修改目标文件并补充测试", "运行 cargo test / clippy", "提交并开启 Pull Request"].map((item, index) => <div className={`flex gap-2 py-1.5 text-[13px] ${index < Math.min(current, 3) ? "text-[var(--muted)]" : ""}`} key={item}><span className={`grid h-[18px] w-[18px] flex-none place-items-center rounded-full border-2 text-[11px] ${index < Math.min(current, 3) ? "border-[var(--ok)] bg-[var(--ok)] text-white" : index === Math.min(current, 3) ? "border-[var(--brand)]" : "border-[var(--line)]"}`}>{index < Math.min(current, 3) ? <Icon name="check" size={11} /> : null}</span><span>{item}</span></div>)}<div className="my-3 border-t" style={{ borderColor: "var(--line2)" }} />{["planner", "coder", "tester"].map((role, index) => <div className="flex items-center gap-2 rounded-lg p-2 hover:bg-[var(--bg2)]" key={role}><span className="grid h-7 w-7 place-items-center rounded-lg bg-[var(--brand-soft)] text-xs text-[var(--brand)]"><Icon name="sparkle" size={15} /></span><span className="min-w-0 flex-1"><b className="block text-xs">{index === 0 ? "主 Agent" : `${role}-${index}`}</b><small className="text-[11px] text-[var(--muted)]">{index < current ? "已完成" : index === 0 ? "规划与协调" : "等待执行"}</small></span><span className={`h-2 w-2 rounded-full ${index < current ? "bg-[var(--ok)]" : "bg-[var(--brand)]"}`} /></div>)}</div></div><div className="j-card overflow-hidden"><div className="flex gap-2 overflow-auto border-b px-3" style={{ borderColor: "var(--line2)" }}><button className="border-b-2 px-3 py-3 text-sm font-semibold text-[var(--brand)]" style={{ borderColor: "var(--brand)" }}>现场</button><button className="px-3 py-3 text-sm font-semibold text-[var(--muted)]">日志</button><button className="px-3 py-3 text-sm font-semibold text-[var(--muted)]">变更</button><button className="px-3 py-3 text-sm font-semibold text-[var(--muted)]">对话 / Checkpoint</button></div><div className="grid min-h-[310px] grid-cols-[190px_minmax(0,1fr)] max-[820px]:block"><div className="bg-[var(--bg2)] p-2 text-[13px] max-[820px]:hidden"><div className="tree-item sel"><Icon name="folder" size={14} /> src</div><div className="tree-indent"><div className="tree-item"><Icon name="folder" size={14} /> handlers</div><div className="tree-indent"><div className="tree-item sel"><Icon name="file" size={14} /> main.rs <span className="ml-auto h-2 w-2 rounded-full bg-[var(--brand)]" /></div></div></div><div className="tree-item"><Icon name="folder" size={14} /> tests</div><div className="tree-item"><Icon name="file" size={14} /> Cargo.toml</div></div><div className="min-w-0"><div className="flex items-center gap-2 border-b px-3 py-2 text-xs text-[var(--muted)]" style={{ borderColor: "var(--line2)" }}><Icon name="file" size={14} /><span className="font-mono">src/main.rs</span><span className="ml-auto">跟随 Agent <button className="switch on" aria-label="跟随 Agent" /></span></div><pre className="j-scrollbar m-0 max-h-[282px] overflow-auto bg-[var(--code)] p-3 font-mono text-xs leading-7"><CodePreview /></pre><div className="h-[158px] overflow-auto bg-[var(--term)] p-3 font-mono text-xs leading-7 text-[var(--term-text)]">{events.length ? events.slice(-7).map((event) => <div key={`${event.sequence}-${event.created_at}`}><span className="text-[#7d89a7]">{time(event.created_at)} </span><span className={statusKind(event.state) === "bad" ? "text-[#ff7a80]" : statusKind(event.state) === "ok" ? "text-[#4ade9a]" : "text-[#cbd6ee]"}>{event.message}</span></div>) : <div className="text-[#7d89a7]">等待 Run 事件…</div>}</div></div></div></div><div className="max-[1180px]:col-span-full max-[820px]:mt-4"><div className="j-card mb-4"><CardHead title="信息" /><dl className="grid grid-cols-[74px_1fr] gap-x-2 gap-y-2 px-[18px] py-4 text-[13px]"><dt className="text-[var(--muted)]">工作机</dt><dd className="m-0 font-semibold">未指定</dd><dt className="text-[var(--muted)]">模型</dt><dd className="m-0 font-semibold">由 Task 配置</dd><dt className="text-[var(--muted)]">分支</dt><dd className="m-0 font-mono text-xs">agent/run-{shortId(run.id)}</dd><dt className="text-[var(--muted)]">返工</dt><dd className="m-0 font-semibold">{run.rework_count} / {task?.max_rework ?? 0}</dd><dt className="text-[var(--muted)]">审校策略</dt><dd className="m-0 font-semibold">{task?.merge_policy ?? "human_required"}</dd></dl></div><div className="j-card"><CardHead title="门禁" /><div className="p-4 text-[13px]"><div className="flex gap-2 py-1.5"><Icon name="check" size={15} className="text-[var(--ok)]" /> 事件可回放</div><div className="flex gap-2 py-1.5"><Icon name="check" size={15} className="text-[var(--ok)]" /> 合并默认需人工批准</div><div className="flex gap-2 py-1.5"><Icon name="clock" size={15} className="text-[var(--muted)]" /> CI 状态由工作流提供</div><a href="#/pr" className="j-btn j-btn-sm mt-3 w-full"><Icon name="pr" size={15} />查看关联 PR</a></div></div></div></div></>;
}

function CodePreview() { return <>{["use axum::{extract::State, Json};", "use serde::Serialize;", "", "#[derive(Serialize)]", "pub struct Health {", "    status: &'static str,", "    version: &'static str,", "}", "", "pub async fn healthz(_: State<AppState>) -> Json<Health> {", "    Json(Health {", "        status: \"ok\",", "        version: env!(\"CARGO_PKG_VERSION\"),", "    })", "}"].map((line, index) => <div className={`flex whitespace-pre ${index === 6 || index === 12 ? "bg-[var(--ok-soft)]" : ""}`} key={`${index}-${line}`}><b className="w-11 flex-none pr-3 text-right font-normal text-[var(--faint)]">{index + 1}</b><span>{line}</span></div>)}</>; }

function RepositoriesPage({ data, onNewRepo }: { data: DataState; onNewRepo: () => void }) {
  return <><PageHead title="仓库" description="代码、Issue、Pull Request 和 Agent 运行都围绕仓库组织。" action={<button className="j-btn j-btn-primary" onClick={onNewRepo}><Icon name="plus" size={16} />新建仓库</button>} /><div className="j-card"><CardHead title="Repositories" />{data.repositories.length ? data.repositories.map((repo) => <a href={`#/r/${encodeURIComponent(`${repo.owner}~${repo.name}`)}`} className="flex items-center gap-3 border-b px-[18px] py-3 last:border-0 hover:bg-[var(--bg2)]" style={{ borderColor: "var(--line2)" }} key={repo.id}><span className="grid h-9 w-9 place-items-center rounded-[10px] bg-[var(--brand-soft)] text-[var(--brand)]"><Icon name="book" size={18} /></span><span className="min-w-0 flex-1"><b className="block text-sm">{repo.owner} / {repo.name}</b><small className="text-xs text-[var(--muted)]">{repo.visibility} · 默认分支 {repo.default_branch} · 创建于 {time(repo.created_at)}</small></span><span className="flex items-center gap-1 text-xs text-[var(--brand)]">查看仓库 <Icon name="chevron" size={14} /></span></a>) : <Empty title="还没有仓库" detail="创建第一个私有仓库，随后即可通过 Git Smart HTTP 推送。" action={<button className="j-btn j-btn-primary j-btn-sm" onClick={onNewRepo}><Icon name="plus" size={15} />新建仓库</button>} />}</div></>;
}

function RepositoryPage({ slug, data, onNewTask, onModal, api }: { slug: string; data: DataState; onNewTask: () => void; onModal: (modal: ModalName) => void; api: <T>(path: string, init?: RequestInit) => Promise<T> }) {
  const [owner, name] = decodeURIComponent(slug).split("~");
  const [following, setFollowing] = useState(false);
  const repo = data.repositories.find((item) => item.owner === owner && item.name === name);
  const subPath = typeof window === "undefined" ? "" : window.location.hash.split("?")[0].split("/").slice(3).join("/");
  const tab = subPath || "";
  const tabs: [string, string][] = [["", "代码"], ["issues", "Issue"], ["pulls", "拉取请求"], ["runs", "Run"], ["commits", "提交"], ["branches", "分支"], ["settings", "设置"]];
  return <><div className="mb-2"><div className="mb-1 text-xs text-[var(--brand)]">仓库 / {owner}</div><div className="flex flex-wrap items-center gap-2"><h1 className="flex items-center gap-2 text-[23px] font-bold"><Icon name="book" size={21} />{owner}/{name}</h1><span className="j-chip">{repo?.visibility ?? "private"}</span><span className="ml-auto flex gap-2"><button className="j-btn j-btn-sm" onClick={() => onModal("clone")}><Icon name="branch" size={15} />克隆</button><button className={`j-btn j-btn-sm ${following ? "bg-[var(--brand-soft)] text-[var(--brand)]" : ""}`} onClick={() => setFollowing((value) => !value)}><Icon name={following ? "check" : "eye"} size={15} />{following ? "已关注" : "关注"}</button><button className="j-btn j-btn-sm j-btn-primary" onClick={onNewTask}><Icon name="sparkle" size={15} />派发 Task</button></span></div></div><nav className="mb-[18px] flex gap-1 overflow-auto border-b" style={{ borderColor: "var(--line)" }}>{tabs.map(([href, label]) => <a href={`#/r/${encodeURIComponent(`${owner}~${name}`)}${href ? `/${href}` : ""}`} key={href} className={`whitespace-nowrap px-3.5 py-2.5 text-[13px] font-semibold ${tab === href ? "border-b-2 text-[var(--brand)]" : "text-[var(--muted)]"}`} style={tab === href ? { borderColor: "var(--brand)" } : undefined}>{label}{href === "pulls" && data.pullRequests.length ? ` ${data.pullRequests.length}` : ""}</a>)}</nav>{tab === "pulls" ? <PullRequestList data={data} owner={owner} name={name} /> : tab === "runs" ? <RunsPage data={data} onNewTask={onNewTask} filter="" setFilter={() => undefined} /> : tab === "settings" ? <RepoSettings repo={repo} /> : tab === "issues" ? <IssuesPage api={api} owner={owner} name={name} /> : tab === "commits" ? <RepositoryCommits api={api} owner={owner} name={name} /> : tab === "branches" ? <RepositoryBranches api={api} owner={owner} name={name} /> : <RepoCode repo={repo} data={data} api={api} owner={owner} name={name} />}</>;
}

function RepoCode({ repo, data, api, owner, name }: { repo?: Repository; data: DataState; api: <T>(path: string, init?: RequestInit) => Promise<T>; owner: string; name: string }) {
  const defaultRef = repo?.default_branch ?? "main";
  const [refName, setRefName] = useState(defaultRef);
  const [currentPath, setCurrentPath] = useState("");
  const [entries, setEntries] = useState<TreeEntry[]>([]);
  const [branchItems, setBranchItems] = useState<BranchSummary[]>([]);
  const [file, setFile] = useState<{ path: string; content: string } | null>(null);
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState("");
  const [message, setMessage] = useState("");
  const [head, setHead] = useState("");
  const [commitError, setCommitError] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const repositoryUrl = `/api/v1/repositories/${encodeURIComponent(owner)}/${encodeURIComponent(name)}`;
  useEffect(() => { setRefName(defaultRef); }, [defaultRef]);
  useEffect(() => { setError(null); setFile(null); void api<{ items: TreeEntry[]; ref: string }>(`${repositoryUrl}/tree?ref_name=${encodeURIComponent(refName)}&path=${encodeURIComponent(currentPath)}`).then((result) => setEntries(result.items)).catch((reason) => setError(String(reason))); void api<{ items: BranchSummary[] }>(`${repositoryUrl}/branches`).then((result) => { const branch = result.items.find((item) => item.name === refName); if (branch) setHead(branch.object_id); }).catch(() => undefined); }, [api, repositoryUrl, refName, currentPath]);
  useEffect(() => { void api<{ items: BranchSummary[] }>(`${repositoryUrl}/branches`).then((result) => setBranchItems(result.items)).catch(() => setBranchItems([])); }, [api, repositoryUrl]);
  const open = (entry: TreeEntry) => { const entryPath = currentPath ? `${currentPath}/${entry.name}` : entry.name; if (entry.kind === "tree") { setCurrentPath(entryPath); return; } void api<{ content: string }>(`${repositoryUrl}/blob?ref_name=${encodeURIComponent(refName)}&path=${encodeURIComponent(entryPath)}`).then((result) => { setFile({ path: entryPath, content: result.content }); setDraft(result.content); setEditing(false); setCommitError(null); }).catch((reason) => setError(String(reason))); };
  const goToPath = (path: string) => { setCurrentPath(path); setFile(null); };
  const startEditing = async () => { setCommitError(null); if (refName === defaultRef) { const branch = `web-user/${Date.now()}`; try { const created = await api<BranchSummary>(`${repositoryUrl}/branches`, { method: "POST", body: JSON.stringify({ name: branch, from_branch: refName }) }); setBranchItems((items) => [...items, created]); setRefName(created.name); setHead(created.object_id); setEditing(true); } catch (reason) { setCommitError(String(reason)); } } else { setEditing(true); } };
  const save = async () => { if (!file || !head || !message.trim()) return; setCommitError(null); try { const result = await api<{ commit_id: string }>(`${repositoryUrl}/commit`, { method: "POST", body: JSON.stringify({ branch: refName, expected_head: head, message, author: "web-user", author_email: "web-user@localhost", changes: [{ path: file.path, content: draft }] }) }); setHead(result.commit_id); setFile({ path: file.path, content: draft }); setMessage(""); setEditing(false); } catch (reason) { setCommitError(String(reason)); } };
  const parts = currentPath ? currentPath.split("/") : [];
  return <div className="grid grid-cols-[minmax(0,1fr)_320px] gap-4 max-[820px]:block"><div><div className="mb-3 flex flex-wrap items-center gap-3"><select className="j-input max-w-[220px]" value={refName} onChange={(event) => { setRefName(event.target.value); setCurrentPath(""); setFile(null); }}><option value={defaultRef}>{defaultRef}</option>{branchItems.filter((branch) => branch.name !== defaultRef).map((branch) => <option value={branch.name} key={branch.name}>{branch.name}</option>)}</select><span className="text-xs text-[var(--muted)]">来自 bare Git 提交的真实文件树</span></div><div className="mb-3 flex flex-wrap items-center gap-1 text-xs text-[var(--muted)]"><button className="font-semibold text-[var(--brand)]" onClick={() => goToPath("")}>{owner}/{name}</button>{parts.map((part, index) => { const path = parts.slice(0, index + 1).join("/"); return <span key={path}> / <button className="font-semibold text-[var(--brand)]" onClick={() => goToPath(path)}>{part}</button></span>; })}</div><div className="j-card mb-4 overflow-hidden">{error && <p className="px-[18px] py-3 text-sm text-[var(--bad)]">{error}</p>}{entries.length ? entries.map((entry) => <button className="flex w-full items-center gap-3 border-b px-[18px] py-3 text-left last:border-0 hover:bg-[var(--bg2)]" style={{ borderColor: "var(--line2)" }} key={entry.name} onClick={() => open(entry)}><Icon name={entry.kind === "tree" ? "folder" : "file"} size={16} /><span className="font-semibold text-[var(--brand)]">{entry.name}</span><span className="ml-auto text-xs text-[var(--muted)]">{entry.kind === "tree" ? "目录" : "查看"}</span></button>) : <Empty title={currentPath ? "目录为空" : "默认分支还没有提交"} detail="先通过 Git Smart HTTP 推送一个提交。" />}</div>{file && <div className="j-card"><div className="j-card-head"><h2 className="text-sm font-semibold">{file.path}</h2><button className="j-btn j-btn-sm" onClick={() => { if (editing) setEditing(false); else void startEditing(); }}>{editing ? "取消" : refName === defaultRef ? "编辑并创建分支" : "编辑"}</button></div>{commitError && <p className="px-[18px] py-2 text-sm text-[var(--bad)]">{commitError}</p>}{editing ? <><textarea className="min-h-[320px] w-full resize-y bg-[var(--code)] p-[18px] font-mono text-xs leading-6 outline-none" value={draft} onChange={(event) => setDraft(event.target.value)} /><div className="space-y-2 border-t p-[18px]" style={{ borderColor: "var(--line2)" }}><input className="j-input" placeholder="提交信息" value={message} onChange={(event) => setMessage(event.target.value)} /><button className="j-btn j-btn-primary j-btn-sm" disabled={!message.trim() || !head} onClick={() => void save()}>提交到 {refName}</button></div></> : <pre className="max-h-[480px] overflow-auto whitespace-pre-wrap bg-[var(--code)] p-[18px] font-mono text-xs leading-6">{file.content}</pre>}</div>}</div><div className="flex flex-col gap-4"><div className="j-card"><CardHead title="关于" /><div className="space-y-3 p-[18px] text-sm"><p>{repo?.visibility ?? "private"} · 默认分支 <b>{repo?.default_branch ?? "main"}</b></p><div className="flex gap-1.5"><span className="j-chip">git</span><span className="j-chip">agent</span><span className="j-chip">deploy</span></div></div></div><div className="j-card"><CardHead title="Agent 与部署" /><dl className="grid grid-cols-[1fr_auto] gap-2 px-[18px] py-4 text-[13px]"><dt className="text-[var(--muted)]">最近 Run</dt><dd className="m-0 font-semibold">{data.runs.filter((run) => data.tasks.some((task) => task.id === run.task_id && task.repository_name === repo?.name)).length}</dd></dl></div></div></div>;
}

function RepositoryCommits({ api, owner, name }: { api: <T>(path: string, init?: RequestInit) => Promise<T>; owner: string; name: string }) {
  const [refName, setRefName] = useState("main"); const [branches, setBranches] = useState<BranchSummary[]>([]); const [items, setItems] = useState<CommitSummary[]>([]); const [error, setError] = useState<string | null>(null); const base = `/api/v1/repositories/${encodeURIComponent(owner)}/${encodeURIComponent(name)}`;
  useEffect(() => { void api<{ items: BranchSummary[] }>(`${base}/branches`).then((result) => { setBranches(result.items); if (result.items[0]) setRefName(result.items[0].name); }).catch(() => setBranches([])); }, [api, base]);
  useEffect(() => { setError(null); void api<{ items: CommitSummary[] }>(`${base}/commits?ref_name=${encodeURIComponent(refName)}`).then((result) => setItems(result.items)).catch((reason) => { setItems([]); setError(String(reason)); }); }, [api, base, refName]);
  return <><div className="mb-3 flex items-center gap-3"><select className="j-input max-w-[220px]" value={refName} onChange={(event) => setRefName(event.target.value)}>{branches.length ? branches.map((branch) => <option key={branch.name}>{branch.name}</option>) : <option>main</option>}</select><span className="text-xs text-[var(--muted)]">按分支读取真实提交历史</span></div><div className="j-card">{error && <p className="px-[18px] py-3 text-sm text-[var(--bad)]">{error}</p>}{items.length ? items.map((item) => <div className="border-b px-[18px] py-3 last:border-0" style={{ borderColor: "var(--line2)" }} key={item.id}><b className="block text-sm">{item.subject}</b><small className="font-mono text-xs text-[var(--muted)]">{item.id.slice(0, 12)} · {item.author_name} &lt;{item.author_email}&gt; · {time(item.authored_at)}</small></div>) : <Empty title="暂无提交" detail="推送提交后，历史会显示在这里。" />}</div></>;
}
function RepositoryBranches({ api, owner, name }: { api: <T>(path: string, init?: RequestInit) => Promise<T>; owner: string; name: string }) { const [items, setItems] = useState<BranchSummary[]>([]); useEffect(() => { void api<{ items: BranchSummary[] }>(`/api/v1/repositories/${encodeURIComponent(owner)}/${encodeURIComponent(name)}/branches`).then((result) => setItems(result.items)); }, [api, owner, name]); return <div className="j-card">{items.length ? items.map((item) => <div className="flex items-center gap-3 border-b px-[18px] py-3 last:border-0" style={{ borderColor: "var(--line2)" }} key={item.name}><Icon name="branch" size={16} /><b className="flex-1">{item.name}</b><span className="font-mono text-xs text-[var(--muted)]">{item.object_id.slice(0, 12)}</span></div>) : <Empty title="暂无分支" detail="推送提交后，分支会显示在这里。" />}</div>; }

function PullRequestList({ data, owner, name }: { data: DataState; owner: string; name: string }) {
  const items = data.pullRequests.filter((pr) => pr.repository_owner === owner && pr.repository_name === name);
  return <div className="j-card">{items.length ? items.map((pr) => <a href={`#/pr/${encodeURIComponent(pr.id)}`} className="flex items-center gap-3 border-b px-[18px] py-3 last:border-0 hover:bg-[var(--bg2)]" style={{ borderColor: "var(--line2)" }} key={pr.id}><IconBox kind={statusKind(pr.state)}><Icon name="pr" size={18} /></IconBox><span className="min-w-0 flex-1"><b className="block truncate">{pr.title}</b><small className="text-xs text-[var(--muted)]">{pr.source_branch} → {pr.target_branch} · {time(pr.updated_at)}</small></span><Chip value={pr.state} /></a>) : <Empty title="暂无 Pull Request" detail="Agent 完成 Task 后，可以在这里查看变更和审校意见。" />}</div>;
}
function IssuesPage({ api, owner, name }: { api: <T>(path: string, init?: RequestInit) => Promise<T>; owner: string; name: string }) {
  const [items, setItems] = useState<Issue[]>([]);
  const [selected, setSelected] = useState<Issue | null>(null);
  const [comments, setComments] = useState<IssueComment[]>([]);
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [comment, setComment] = useState("");
  const [open, setOpen] = useState(false);
  const [editing, setEditing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const base = `/api/v1/repositories/${encodeURIComponent(owner)}/${encodeURIComponent(name)}/issues`;
  const load = useCallback(() => { setError(null); void api<{ items: Issue[] }>(base).then((result) => setItems(result.items)).catch((reason) => setError(String(reason))); }, [api, base]);
  const loadComments = useCallback((issue: Issue) => { setSelected(issue); setTitle(issue.title); setBody(issue.body); void api<{ items: IssueComment[] }>(`/api/v1/issues/${encodeURIComponent(issue.id)}/comments`).then((result) => setComments(result.items)).catch((reason) => setError(String(reason))); }, [api]);
  useEffect(() => { load(); }, [load]);
  const submit = async (event: FormEvent) => { event.preventDefault(); try { await api<Issue>(base, { method: "POST", body: JSON.stringify({ title, body }) }); setTitle(""); setBody(""); setOpen(false); load(); } catch (reason) { setError(String(reason)); } };
  const saveIssue = async () => { if (!selected) return; try { const updated = await api<Issue>(`/api/v1/issues/${encodeURIComponent(selected.id)}`, { method: "PATCH", body: JSON.stringify({ title, body, state: selected.state }) }); setSelected(updated); setEditing(false); load(); } catch (reason) { setError(String(reason)); } };
  const toggleState = async () => { if (!selected) return; try { const updated = await api<Issue>(`/api/v1/issues/${encodeURIComponent(selected.id)}`, { method: "PATCH", body: JSON.stringify({ title: selected.title, body: selected.body, state: selected.state === "open" ? "closed" : "open" }) }); setSelected(updated); load(); } catch (reason) { setError(String(reason)); } };
  const submitComment = async (event: FormEvent) => { event.preventDefault(); if (!selected || !comment.trim()) return; try { await api<IssueComment>(`/api/v1/issues/${encodeURIComponent(selected.id)}/comments`, { method: "POST", body: JSON.stringify({ body: comment }) }); setComment(""); loadComments(selected); } catch (reason) { setError(String(reason)); } };
  return <><div className="mb-3 flex items-center justify-between gap-3"><div className="text-sm text-[var(--muted)]">持久化 Issue · {items.length} 条</div><button className="j-btn j-btn-primary j-btn-sm" onClick={() => setOpen(true)}><Icon name="plus" size={15} />新建 Issue</button></div><div className="grid grid-cols-[minmax(0,1fr)_minmax(320px,0.9fr)] gap-4 max-[900px]:grid-cols-1"><div className="j-card overflow-hidden">{error && <p className="px-[18px] py-3 text-sm text-[var(--bad)]">{error}</p>}{items.length ? items.map((issue) => <button className={`block w-full border-b px-[18px] py-4 text-left last:border-0 hover:bg-[var(--bg2)] ${selected?.id === issue.id ? "bg-[var(--brand-soft)]" : ""}`} style={{ borderColor: "var(--line2)" }} key={issue.id} onClick={() => loadComments(issue)}><div className="flex items-center gap-2"><Chip value={issue.state} /><b>{issue.title}</b><span className="ml-auto text-xs text-[var(--muted)]">{time(issue.created_at)}</span></div><p className="mt-2 line-clamp-2 text-sm text-[var(--muted)]">{issue.body || "无描述"}</p><small className="mt-2 block text-xs text-[var(--faint)]">由 {issue.author} 创建</small></button>) : <Empty title="暂无 Issue" detail="记录问题、需求或与 Agent 任务相关的上下文。" />}</div>{selected && <div className="j-card overflow-hidden"><div className="flex items-center justify-between border-b px-[18px] py-4" style={{ borderColor: "var(--line2)" }}><div><Chip value={selected.state} /><small className="ml-2 text-xs text-[var(--muted)]">{time(selected.updated_at)}</small></div><div className="flex gap-2"><button className="j-btn j-btn-sm" onClick={() => setEditing((value) => !value)}>{editing ? "取消编辑" : "编辑"}</button><button className="j-btn j-btn-sm" onClick={toggleState}>{selected.state === "open" ? "关闭 Issue" : "重新打开"}</button></div></div><div className="space-y-3 p-[18px]"><h2 className="text-lg font-bold">{editing ? <input className="j-input" value={title} onChange={(event) => setTitle(event.target.value)} /> : selected.title}</h2>{editing ? <textarea className="j-input min-h-28 py-2" value={body} onChange={(event) => setBody(event.target.value)} /> : <p className="whitespace-pre-wrap text-sm text-[var(--muted)]">{selected.body || "无描述"}</p>}{editing && <button className="j-btn j-btn-primary j-btn-sm" onClick={saveIssue}>保存修改</button>}<div className="border-t pt-3" style={{ borderColor: "var(--line2)" }}><h3 className="text-sm font-semibold">评论 · {comments.length}</h3>{comments.map((item) => <div className="mt-2 rounded-lg bg-[var(--bg2)] p-3 text-sm" key={item.id}><b>{item.author}</b><small className="ml-2 text-xs text-[var(--muted)]">{time(item.created_at)}</small><p className="mt-1 whitespace-pre-wrap text-[var(--muted)]">{item.body}</p></div>)}<form className="mt-3 flex gap-2" onSubmit={submitComment}><input className="j-input" value={comment} onChange={(event) => setComment(event.target.value)} placeholder="写一条评论" /><button className="j-btn j-btn-sm" type="submit">发送</button></form></div></div></div>}</div>{open && <div className="fixed inset-0 z-[100] flex items-center justify-center bg-slate-950/50 p-5 backdrop-blur-sm"><form className="j-card w-full max-w-[560px] overflow-hidden" onSubmit={submit}><div className="flex items-center justify-between border-b px-6 py-[18px]" style={{ borderColor: "var(--line2)" }}><h2 className="text-[17px] font-bold">新建 Issue</h2><button type="button" className="text-xl text-[var(--muted)]" onClick={() => setOpen(false)}>×</button></div><div className="space-y-4 p-6"><Field label="标题"><input className="j-input" required value={title} onChange={(event) => setTitle(event.target.value)} autoFocus /></Field><Field label="描述"><textarea className="j-input min-h-32 py-2" value={body} onChange={(event) => setBody(event.target.value)} /></Field></div><div className="flex justify-end gap-2 border-t px-6 py-3.5" style={{ borderColor: "var(--line2)" }}><button type="button" className="j-btn" onClick={() => setOpen(false)}>取消</button><button className="j-btn j-btn-primary" type="submit">创建</button></div></form></div>}</>;
}
function HistoryPage({ tab }: { tab: string }) { return <div className="j-card"><Empty title={tab === "commits" ? "提交历史尚未接入浏览 API" : "分支与标签尚未接入浏览 API"} detail="Git Smart HTTP 已可用，网页浏览 API 将复用同一仓库存储。" /></div>; }
function RepoSettings({ repo }: { repo?: Repository }) { return <div className="grid grid-cols-[190px_minmax(0,1fr)] gap-4 max-[820px]:grid-cols-1"><div className="j-card p-2"><a className="block rounded-lg bg-[var(--brand-soft)] px-3 py-2 text-sm font-semibold text-[var(--brand)]">常规</a><a className="block rounded-lg px-3 py-2 text-sm text-[var(--muted)]">受保护分支</a><a className="block rounded-lg px-3 py-2 text-sm text-[var(--muted)]">模型与服务器</a><a className="block rounded-lg px-3 py-2 text-sm text-[var(--muted)]">成员与 Agent</a><a className="block rounded-lg px-3 py-2 text-sm text-[var(--muted)]">危险区</a></div><div className="j-card"><CardHead title="仓库设置" /><div className="space-y-5 p-[18px]"><div><h3 className="font-semibold">默认分支</h3><p className="mt-1 text-sm text-[var(--muted)]">当前仓库默认分支为 <b>{repo?.default_branch ?? "main"}</b>。</p></div><div><h3 className="font-semibold">合并策略</h3><p className="mt-1 text-sm text-[var(--muted)]">默认要求人工批准，自动合并保持关闭。</p></div><div><h3 className="font-semibold text-[var(--bad)]">危险区</h3><p className="mt-1 text-sm text-[var(--muted)]">删除仓库和清理数据需要额外的管理员操作。</p></div></div></div></div>; }

function PullRequestPage({ detail, onReview, onMerge, api }: { detail: PrDetailState; onReview: (id: string, decision: string, body: string, revision: DiffSummary) => Promise<void>; onMerge: (id: string) => Promise<void>; api: <T>(path: string, init?: RequestInit) => Promise<T> }) {
  const [diff, setDiff] = useState<DiffSummary | null>(null); const [diffError, setDiffError] = useState<string | null>(null);
  const pullRequestId = detail?.pullRequest.id;
  const [busy, setBusy] = useState(false);
  const [revision, refresh] = useState(0);
  const [comment, setComment] = useState("");
  useEffect(() => {
    const controller = new AbortController();
    setDiff(null); setDiffError(null);
    if (pullRequestId) void api<DiffSummary>(`/api/v1/pull-requests/${encodeURIComponent(pullRequestId)}/diff`, { signal: controller.signal })
      .then(value => { if (!controller.signal.aborted) setDiff(value); })
      .catch(reason => { if (!controller.signal.aborted) setDiffError(String(reason)); });
    return () => controller.abort();
  }, [api, pullRequestId, revision]);
  if (!detail) return <Empty title="Pull Request 不存在" detail="请从仓库的 Pull Request 列表选择有效记录。" />;
  const { pullRequest: pr, reviews } = detail;
  const current = (r: Review) => !!diff && r.source_oid === diff.source_oid && r.target_oid === diff.target_oid;
  const decide = async (decision: string) => {
    if (!diff || busy) return;
    setBusy(true);
    try {
      await onReview(pr.id, decision, comment, diff);
      setComment("");
      if (decision === "approve") await onMerge(pr.id);
    } catch (error) { setDiffError(String(error)); }
    finally { setBusy(false); }
  };
  return <><div className="mb-4"><div className="mb-1 text-xs text-[var(--brand)]">{pr.repository_owner}/{pr.repository_name} / Pull Request</div><h1 className="text-[25px] font-bold">{pr.title} <span className="text-[var(--faint)]">#{shortId(pr.id)}</span></h1><div className="mt-2 flex flex-wrap gap-2"><Chip value={pr.state} /><span className="j-chip">{pr.source_branch} → {pr.target_branch}</span></div></div>
    <div className="grid grid-cols-[minmax(0,1fr)_340px] gap-4 max-[820px]:block">
      <div className="j-card overflow-hidden"><div className="j-card-head"><h2 className="text-sm font-semibold">Git 变更</h2><button disabled={busy} className="j-btn j-btn-sm" onClick={() => refresh(n => n + 1)}>刷新差异</button></div>
        {diffError && <p role="alert" className="px-[18px] py-3 text-sm text-[var(--bad)]">{diffError}</p>}
        {diff ? <pre className="max-h-[620px] overflow-auto whitespace-pre-wrap bg-[var(--code)] p-[18px] font-mono text-xs leading-6">{diff.patch || "源分支与目标分支没有文件差异。"}</pre> : !diffError && <p className="px-[18px] py-8 text-center text-sm text-[var(--muted)]">正在读取分支差异…</p>}
      </div>
      <div className="flex flex-col gap-4 max-[820px]:mt-4">
        <div className="j-card"><CardHead title="门禁" /><div className="p-4 text-[13px]">{diff && <p className="font-mono">{shortId(diff.source_oid)} → {shortId(diff.target_oid)}</p>}<p>合并需要人工批准。任一分支更新后需重新审校。</p></div></div>
        <div className="j-card"><CardHead title="审校意见" /><div className="p-4 text-[13px]">{reviews.length ? reviews.map(r => <div className={`mt-2 rounded-lg p-3 ${r.decision === "approve" && current(r) ? "bg-[var(--ok-soft)]" : "bg-[var(--warn-soft)]"}`} key={r.id}><b>{r.reviewer} · {r.decision}{diff && !current(r) && " · 历史版本"}</b><p className="mt-1">{r.body || "未填写说明"}</p></div>) : <Empty title="暂无审校意见" detail="提交审校后结果会显示在这里。" />}</div></div>
        {pr.state === "open" && <><textarea className="j-input" aria-label="审校意见" placeholder="填写审校意见" value={comment} onChange={event => setComment(event.target.value)} />
          <div className="flex gap-2"><button className="j-btn flex-1" disabled={!diff || busy} onClick={() => void decide("request_changes")}><Icon name="alert" size={15} />请求修改</button><button className="j-btn flex-1 bg-[var(--ok)] text-white" disabled={!diff?.patch || busy} onClick={() => void decide("approve")}><Icon name="check" size={15} />批准并合并</button></div></>}
      </div>
    </div></>;
}
function DiffLine({ n, text, kind = "" }: { n: string; text: string; kind?: string }) { return <tr className={kind === "add" ? "bg-[var(--ok-soft)]" : kind === "hunk" ? "bg-[var(--bg2)] text-[var(--muted)]" : ""}><td className="w-12 px-2 text-right text-[var(--faint)]">{n}</td><td className="whitespace-pre px-3">{text}</td></tr>; }

function ServersPage({ data, onAdd, onProbe }: { data: DataState; onAdd: () => void; onProbe: (id: string) => void }) {
  return <><PageHead title="服务器池" description="通过 SSH 纳管，既可以作为 Agent 工作机，也可以作为部署目标。" action={<button className="j-btn j-btn-primary" onClick={onAdd}><Icon name="plus" size={16} />添加服务器</button>} /><div className="grid grid-cols-3 gap-4 max-[1180px]:grid-cols-2 max-[820px]:grid-cols-1">{data.servers.length ? data.servers.map((server) => <ServerCard server={server} onProbe={() => onProbe(server.id)} key={server.id} />) : <div className="j-card col-span-full"><Empty title="还没有纳管服务器" detail="添加服务器时需要确认 SSH 主机指纹，随后再进行能力探测。" action={<button className="j-btn j-btn-primary j-btn-sm" onClick={onAdd}><Icon name="plus" size={15} />添加第一台服务器</button>} /></div>}</div></>;
}
function ServerCard({ server, onProbe }: { server: Server; onProbe: () => void }) { const online = statusKind(server.status) === "ok" || server.status === "online"; return <div className="j-card flex flex-col gap-3 p-4"><div className="flex items-center justify-between"><h2 className="flex items-center gap-2 text-[15px] font-bold"><span className={`h-2 w-2 rounded-full ${online ? "bg-[var(--ok)]" : "bg-[var(--faint)]"}`} />{server.name}</h2><Chip value={server.status || "pending"} /></div><div className="font-mono text-xs text-[var(--muted)]">{server.user}@{server.host}:{server.port}</div><p className="text-xs text-[var(--muted)]">{server.region || "未填写区域"} · {server.role}</p><div className="flex flex-wrap gap-1.5"><span className="j-chip">{server.host_key_confirmed ? "指纹已确认" : "待确认指纹"}</span><span className="j-chip">SSH</span></div>{server.host_key_fingerprint && <p className="truncate font-mono text-[10px] text-[var(--faint)]" title={server.host_key_fingerprint}>{server.host_key_fingerprint}</p>}<div className="space-y-2"><Meter label="CPU" value={online ? 42 : 0} /><Meter label="MEM" value={online ? 61 : 0} kind="warn" /><Meter label="DISK" value={online ? 38 : 0} /></div><div className="grid grid-cols-2 gap-2"><button className="j-btn j-btn-sm">详情</button><button className="j-btn j-btn-sm" onClick={onProbe}>重新探测</button></div></div>; }
function Meter({ label, value, kind = "run" }: { label: string; value: number; kind?: string }) { return <div className="grid grid-cols-[36px_1fr_32px] items-center gap-2 text-xs text-[var(--muted)]"><span>{label}</span><span className="h-1.5 overflow-hidden rounded-full bg-[var(--bg2)]"><i className={`block h-full rounded-full ${kind === "warn" ? "bg-[var(--warn)]" : "bg-[var(--brand)]"}`} style={{ width: `${value}%` }} /></span><span>{value}%</span></div>; }

function ModelsPage({ data, onAdd, onAdapt, reports }: { data: DataState; onAdd: () => void; onAdapt: (id: string) => void; reports: Record<string, AdaptationReport> }) { return <><PageHead title="模型与 Harness" description="密钥只保存为服务端引用，适配状态来自离线评测和连接检查。" action={<button className="j-btn j-btn-primary" onClick={onAdd}><Icon name="plus" size={16} />添加模型</button>} /><div className="grid grid-cols-3 gap-4 max-[1180px]:grid-cols-2 max-[820px]:grid-cols-1">{data.models.length ? data.models.map((model) => { const report = reports[model.id]; return <div className="j-card flex flex-col gap-3 p-4" key={model.id}><div className="flex items-center justify-between"><h2 className="flex items-center gap-2 text-[15px] font-bold"><Icon name="cpu" size={18} />{model.name}</h2><Chip value={model.adaptation_status} /></div><div className="model-line flex justify-between text-xs"><span className="text-[var(--muted)]">模型</span><b>{model.model}</b></div><div className="model-line flex justify-between text-xs"><span className="text-[var(--muted)]">协议</span><b>{model.protocol}</b></div><div className="model-line flex justify-between text-xs"><span className="text-[var(--muted)]">Harness</span><b>{model.harness}</b></div><div className="model-line flex justify-between text-xs"><span className="text-[var(--muted)]">密钥</span><b>•••• {model.api_key_last4 || "未设置"}</b></div>{report && <details className="rounded-lg border px-3 py-2 text-xs" style={{ borderColor: "var(--line2)" }}><summary className="cursor-pointer font-semibold text-[var(--brand)]">预适配报告 · {report.score}/3</summary><p className="mt-2 text-[var(--muted)]">选择 {report.selected_harness} · {time(report.created_at)}</p><pre className="mt-2 max-h-32 overflow-auto whitespace-pre-wrap text-[10px] text-[var(--muted)]">{report.checks}</pre></details>}<button className="j-btn j-btn-sm" onClick={() => onAdapt(model.id)}><Icon name="sparkle" size={15} />运行离线预适配</button></div>; }) : <div className="j-card col-span-full"><Empty title="还没有模型配置" detail="添加 OpenAI 兼容端点或其他适配器后，Task 才能选择模型。" action={<button className="j-btn j-btn-primary j-btn-sm" onClick={onAdd}><Icon name="plus" size={15} />添加模型</button>} /></div>}</div></>; }

function DeploymentsPage({ data }: { data: DataState }) { return <><PageHead title="部署中心" description="查看部署目标、健康检查和回滚记录。" /><div className="j-card overflow-hidden"><div className="j-card-head"><h2 className="text-sm font-semibold">部署历史</h2><span className="text-xs text-[var(--muted)]">{data.deployments.length} 条记录</span></div>{data.deployments.length ? <div className="overflow-auto"><table className="w-full border-collapse text-sm"><thead><tr className="text-left text-xs text-[var(--faint)]"><th className="px-[18px] py-2.5">状态</th><th className="px-[18px] py-2.5">Run</th><th className="px-[18px] py-2.5">Revision</th><th className="px-[18px] py-2.5">健康</th><th className="px-[18px] py-2.5">更新时间</th></tr></thead><tbody>{data.deployments.map((item) => <tr className="border-t hover:bg-[var(--bg2)]" style={{ borderColor: "var(--line2)" }} key={item.id}><td className="px-[18px] py-3"><Chip value={item.state} /></td><td className="px-[18px] py-3 font-mono text-xs">run-{shortId(item.run_id)}</td><td className="px-[18px] py-3 font-mono text-xs">{item.revision.slice(0, 12)}</td><td className="px-[18px] py-3"><Chip value={item.health} /></td><td className="px-[18px] py-3 text-xs text-[var(--muted)]">{time(item.updated_at)}</td></tr>)}</tbody></table></div> : <Empty title="暂无部署记录" detail="Run 进入部署阶段后，目标和健康状态会显示在这里。" />}</div></>; }

function AdminPage({ data }: { data: DataState }) { return <><PageHead title="管理" description="审计、用户、组织和实例策略的管理入口。" /><div className="mb-4 grid grid-cols-4 gap-3.5 max-[820px]:grid-cols-2"><Metric icon="users" value={String(data.users.length)} label="用户" delta="持久化" /><Metric icon="book" value={String(data.repositories.length)} label="仓库" delta="实例" kind="ok" /><Metric icon="clock" value="—" label="今日用量" delta="待接入" kind="warn" /><Metric icon="shield" value="GPL" label="许可证" delta="v3-or-later" /></div><div className="grid grid-cols-2 gap-4 max-[820px]:grid-cols-1"><div className="j-card"><CardHead title="用户与组织" /><div className="p-[18px] text-sm">{data.users.length ? data.users.map((user) => <div className="flex items-center gap-3 border-b py-3 last:border-0" style={{ borderColor: "var(--line2)" }} key={user.id}><span className="grid h-8 w-8 place-items-center rounded-full bg-[var(--brand-soft)] text-[var(--brand)]"><Icon name="users" size={16} /></span><span className="flex-1"><b className="block">{user.display_name || user.username}</b><small className="text-xs text-[var(--muted)]">@{user.username} · {user.kind}</small></span></div>) : <Empty title="暂无用户记录" detail="用户 API 已预留，首次安装向导会创建管理员。" />}</div></div><div className="j-card"><CardHead title="全局策略" /><div className="space-y-4 p-[18px] text-sm"><div><b className="block">自动合并</b><span className="text-[var(--muted)]">默认关闭，策略值为 human_required。</span></div><div><b className="block">沙箱</b><span className="text-[var(--muted)]">默认 bubblewrap，无可用时降级 Docker。</span></div><div><b className="block">身份提供商</b><span className="text-[var(--muted)]">v1 使用本地账号和 OAuth，OIDC/LDAP 尚未启用。</span></div></div></div></div></>; }

function SettingsPage({ theme, onTheme, onToken, tokenSet, mustChangePassword, onChangePassword }: { theme: "light" | "dark"; onTheme: () => void; onToken: () => void; tokenSet: boolean; mustChangePassword: boolean; onChangePassword: (username: string, password: string) => void }) {
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const submit = (event: FormEvent) => { event.preventDefault(); onChangePassword(username, password); };
  return <><PageHead title="个人设置" description="令牌、外观和通知设置保存在当前浏览器。" />{mustChangePassword && <form className="j-card mb-4 border-2 p-5" style={{ borderColor: "var(--warn)" }} onSubmit={submit}><h2 className="text-lg font-bold">首次登录需要修改账号和密码</h2><p className="mt-1 text-sm text-[var(--muted)]">请设置新的管理员用户名和至少 12 位密码，完成后才能继续使用 Jewel。</p><div className="mt-4 grid grid-cols-2 gap-3 max-[620px]:grid-cols-1"><Field label="新用户名"><input className="j-input" required minLength={3} value={username} onChange={(event) => setUsername(event.target.value)} placeholder="例如 ly" /></Field><Field label="新密码"><input className="j-input" required minLength={12} type="password" value={password} onChange={(event) => setPassword(event.target.value)} placeholder="至少 12 位" /></Field></div><button className="j-btn j-btn-primary mt-4" type="submit">保存新凭据</button></form>}<div className="grid grid-cols-[190px_minmax(0,1fr)] gap-4 max-[820px]:grid-cols-1"><div className="j-card p-2"><a className="block rounded-lg bg-[var(--brand-soft)] px-3 py-2 text-sm font-semibold text-[var(--brand)]">资料</a><a className="block rounded-lg px-3 py-2 text-sm text-[var(--muted)]">令牌</a><a className="block rounded-lg px-3 py-2 text-sm text-[var(--muted)]">SSH 公钥</a><a className="block rounded-lg px-3 py-2 text-sm text-[var(--muted)]">通知</a><a className="block rounded-lg px-3 py-2 text-sm text-[var(--muted)]">外观与语言</a></div><div className="space-y-4"><div className="j-card"><CardHead title="访问令牌" /><div className="flex items-center gap-3 p-[18px] text-sm"><span className={`h-2 w-2 rounded-full ${tokenSet ? "bg-[var(--ok)]" : "bg-[var(--bad)]"}`} /><span className="flex-1">{tokenSet ? "当前浏览器已设置 API 令牌" : "尚未设置 API 令牌"}</span><button className="j-btn j-btn-sm" onClick={onToken}>更新令牌</button></div></div><div className="j-card"><CardHead title="外观" /><div className="flex items-center gap-3 p-[18px] text-sm"><span className="flex-1">主题</span><button className="j-btn j-btn-sm" onClick={onTheme}>{theme === "dark" ? "深色" : "浅色"} · 切换</button></div></div></div></div></>;
}

function LoginPage({ onLogin, onToken, error }: { onLogin: (username: string, password: string) => void; onToken: () => void; error: string | null }) {
  const [username, setUsername] = useState("admin");
  const [password, setPassword] = useState("");
  const submit = (event: FormEvent) => { event.preventDefault(); onLogin(username, password); };
  return <form className="j-card mx-auto mt-[12vh] max-w-[480px] p-8" onSubmit={submit}><img src="/logo.svg" alt="Jewel" className="mx-auto mb-3 h-12 w-12 object-contain" /><h1 className="text-center text-2xl font-bold">登录 Jewel</h1><p className="mt-1 text-center text-sm text-[var(--muted)]">使用本地管理员账号登录，首次登录后必须修改凭据。</p>{error && <div className="mt-4 rounded-lg bg-[var(--bad-soft)] px-3 py-2 text-sm text-[var(--bad)]">{error}</div>}<div className="mt-5 space-y-3"><Field label="用户名"><input className="j-input" required value={username} onChange={(event) => setUsername(event.target.value)} autoComplete="username" /></Field><Field label="密码"><input className="j-input" required type="password" value={password} onChange={(event) => setPassword(event.target.value)} autoComplete="current-password" /></Field></div><button className="j-btn j-btn-primary mt-5 w-full" type="submit">登录</button><button className="j-btn mt-2 w-full" type="button" onClick={onToken}>使用部署令牌连接</button><p className="mt-4 text-center text-xs text-[var(--muted)]">令牌登录用于自动化脚本和维护操作。</p></form>;
}
function SetupPage({ onToken }: { onToken: () => void }) { return <div className="j-card mx-auto mt-12 max-w-[720px] p-6"><h1 className="text-2xl font-bold">首次安装</h1><p className="mt-1 text-sm text-[var(--muted)]">创建管理员并确认主密钥后，开始使用 Jewel。</p><div className="mt-6 grid grid-cols-3 gap-3 max-[820px]:grid-cols-1">{[["1", "创建管理员", "设置本地登录账号"], ["2", "保护主密钥", "主密钥只在服务端使用"], ["3", "连接 API", "用令牌打开工作台"]].map(([n, title, detail]) => <div className="rounded-xl border p-4" style={{ borderColor: "var(--line)" }} key={n}><b className="text-[var(--brand)]">{n}</b><h2 className="mt-2 font-semibold">{title}</h2><p className="mt-1 text-xs text-[var(--muted)]">{detail}</p></div>)}</div><button className="j-btn j-btn-primary mt-6" onClick={onToken}>开始配置</button></div>; }
function StatesPage() { return <><PageHead title="状态组件" description="用于验证空、加载、403、出错、离线和沙箱降级状态。" /><div className="grid grid-cols-3 gap-4 max-[820px]:grid-cols-1">{[["空状态", "暂无数据", "创建第一个资源后会显示在这里。"], ["403", "没有访问权限", "请联系管理员授予仓库或服务器权限。"], ["离线", "API 暂时不可达", "检查服务状态和网络连接后重试。"]].map(([label, title, detail]) => <div className="j-card p-5" key={label}><span className="j-chip j-chip-warn">{label}</span><h2 className="mt-3 font-semibold">{title}</h2><p className="mt-1 text-sm text-[var(--muted)]">{detail}</p></div>)}</div></>; }

function TokenModal({ value, setValue, onClose, onSave }: { value: string; setValue: (value: string) => void; onClose: () => void; onSave: () => void }) { return <div className="fixed inset-0 z-[100] flex items-center justify-center bg-slate-950/50 p-5 backdrop-blur-sm"><div className="j-card w-full max-w-[460px] overflow-hidden"><div className="flex items-center justify-between border-b px-6 py-[18px]" style={{ borderColor: "var(--line2)" }}><h2 className="text-[17px] font-bold">连接 Jewel API</h2><button className="text-xl text-[var(--muted)]" onClick={onClose}>×</button></div><div className="space-y-3 p-6"><p className="text-sm text-[var(--muted)]">当前服务启用了 Bearer 令牌保护。请输入部署时生成的令牌，令牌只保存到当前浏览器的 localStorage。</p><input className="j-input font-mono text-xs" type="password" value={value} onChange={(event) => setValue(event.target.value)} placeholder="ao_..." autoFocus /></div><div className="flex justify-end gap-2 border-t px-6 py-3.5" style={{ borderColor: "var(--line2)" }}><button className="j-btn" onClick={onClose}>取消</button><button className="j-btn j-btn-primary" onClick={onSave} disabled={!value.trim()}>保存并连接</button></div></div></div>; }

function UtilityModal({ type, data, path, onClose }: { type: "clone" | "notifications"; data: DataState; path: string; onClose: () => void }) {
  const [owner, repository] = type === "clone" ? decodeURIComponent(path.slice(3)).split("~") : ["", ""];
  const clonePath = owner && repository ? `/git/${encodeURIComponent(owner)}/${encodeURIComponent(repository)}.git` : "/git/<owner>/<repository>.git";
  const cloneUrl = typeof window === "undefined" ? clonePath : `${window.location.origin}${clonePath}`;
  const title = type === "clone" ? "克隆仓库" : "通知中心";
  return <div className="fixed inset-0 z-[100] flex items-center justify-center bg-slate-950/50 p-5 backdrop-blur-sm"><div className="j-card w-full max-w-[520px] overflow-hidden"><div className="flex items-center justify-between border-b px-6 py-[18px]" style={{ borderColor: "var(--line2)" }}><h2 className="text-[17px] font-bold">{title}</h2><button className="text-xl text-[var(--muted)]" onClick={onClose} aria-label="关闭">×</button></div>{type === "clone" ? <div className="space-y-4 p-6"><p className="text-sm text-[var(--muted)]">使用 Git Smart HTTP 访问仓库。实际仓库路径会按当前仓库页生成。</p><div><label className="mb-1.5 block text-xs font-semibold text-[var(--muted)]">HTTPS 地址</label><code className="block break-all rounded-lg bg-[var(--code)] px-3 py-2 font-mono text-xs">{cloneUrl}</code></div><p className="text-xs text-[var(--faint)]">需要认证时，请使用已配置的 Jewel API 令牌作为凭据。</p></div> : <div className="p-6"><div className="rounded-xl bg-[var(--brand-soft)] p-4"><b className="block">当前实例数据</b><p className="mt-1 text-sm text-[var(--muted)]">{data.runs.filter((run) => run.state === "NeedsHuman").length ? "有 Run 等待人工处理。" : "暂无需要处理的通知。"}</p></div><div className="mt-4 space-y-2 text-sm"><a className="flex items-center justify-between rounded-lg border px-3 py-2 hover:bg-[var(--bg2)]" style={{ borderColor: "var(--line)" }} href="#/runs"><span>运行记录</span><b>{data.runs.length}</b></a><a className="flex items-center justify-between rounded-lg border px-3 py-2 hover:bg-[var(--bg2)]" style={{ borderColor: "var(--line)" }} href="#/deploys"><span>部署记录</span><b>{data.deployments.length}</b></a></div></div>}<div className="flex justify-end border-t px-6 py-3.5" style={{ borderColor: "var(--line2)" }}><button className="j-btn j-btn-primary" onClick={onClose}>完成</button></div></div></div>;
}

function FormModal({ type, data, onClose, onSubmit }: { type: "task" | "repo" | "server" | "model"; data: DataState; onClose: () => void; onSubmit: (payload: Record<string, string | number | boolean>) => void }) {
  const [values, setValues] = useState<Record<string, string | number | boolean>>({ owner: "acme", name: "", title: "", description: "", repository: data.repositories[0] ? `${data.repositories[0].owner}/${data.repositories[0].name}` : "", host: "", port: 22, user: "", role: "worker", region: "", host_key_confirmed: false, host_key_fingerprint: "", base_url: "", model: "", protocol: "openai_compatible", scope: "instance", harness: "jewel-native@1", api_key: "" });
  const set = (key: string, value: string | number | boolean) => setValues((current) => ({ ...current, [key]: value }));
  const submit = (event: FormEvent) => { event.preventDefault(); onSubmit(values); };
  const title = type === "task" ? "新建 Task" : type === "repo" ? "新建仓库" : type === "server" ? "添加服务器" : "添加模型";
  return <div className="fixed inset-0 z-[100] flex items-center justify-center bg-slate-950/50 p-5 backdrop-blur-sm"><form onSubmit={submit} className="j-card w-full max-w-[640px] overflow-hidden"><div className="flex items-center justify-between border-b px-6 py-[18px]" style={{ borderColor: "var(--line2)" }}><h2 className="text-[17px] font-bold">{title}</h2><button type="button" className="text-xl text-[var(--muted)]" onClick={onClose}>×</button></div><div className="grid max-h-[calc(100vh-190px)] grid-cols-2 gap-4 overflow-auto p-6 max-[620px]:grid-cols-1">{type === "task" && <><Field label="仓库"><select className="j-input" value={String(values.repository)} onChange={(event) => set("repository", event.target.value)}>{data.repositories.map((repo) => <option key={repo.id}>{repo.owner}/{repo.name}</option>)}{!data.repositories.length && <option value="acme/api">acme/api</option>}</select></Field><Field label="标题"><input className="j-input" required value={String(values.title)} onChange={(event) => set("title", event.target.value)} placeholder="例如：为 healthz 增加版本号" /></Field><Field label="描述" full><textarea className="j-input min-h-24 py-2" value={String(values.description)} onChange={(event) => set("description", event.target.value)} /></Field></>}{type === "repo" && <><Field label="所有者"><input className="j-input" required value={String(values.owner)} onChange={(event) => set("owner", event.target.value)} /></Field><Field label="仓库名"><input className="j-input" required value={String(values.name)} onChange={(event) => set("name", event.target.value)} /></Field><Field label="可见性"><select className="j-input" value={String(values.visibility || "private")} onChange={(event) => set("visibility", event.target.value)}><option>private</option><option>internal</option><option>public</option></select></Field></>}{type === "server" && <><Field label="名称"><input className="j-input" required value={String(values.name)} onChange={(event) => set("name", event.target.value)} placeholder="构建服务器 A" /></Field><Field label="主机"><input className="j-input" required value={String(values.host)} onChange={(event) => set("host", event.target.value)} placeholder="10.0.0.11" /></Field><Field label="SSH 端口"><input className="j-input" type="number" min="1" max="65535" value={String(values.port)} onChange={(event) => set("port", Number(event.target.value))} /></Field><Field label="用户"><input className="j-input" required value={String(values.user)} onChange={(event) => set("user", event.target.value)} placeholder="jewel" /></Field><Field label="角色"><select className="j-input" value={String(values.role)} onChange={(event) => set("role", event.target.value)}><option value="worker">Agent 工作机</option><option value="deploy">部署目标</option><option value="both">工作机与部署目标</option></select></Field><Field label="区域"><input className="j-input" value={String(values.region)} onChange={(event) => set("region", event.target.value)} placeholder="production" /></Field><Field label="主机指纹" full><input className="j-input font-mono text-xs" value={String(values.host_key_fingerprint)} onChange={(event) => set("host_key_fingerprint", event.target.value)} placeholder="SHA256:..." /></Field><label className="col-span-full flex items-center gap-2 text-sm"><input type="checkbox" checked={Boolean(values.host_key_confirmed)} onChange={(event) => set("host_key_confirmed", event.target.checked)} /> 我已核对并确认主机指纹</label></>}{type === "model" && <><Field label="名称"><input className="j-input" required value={String(values.name)} onChange={(event) => set("name", event.target.value)} placeholder="主模型" /></Field><Field label="模型"><input className="j-input" required value={String(values.model)} onChange={(event) => set("model", event.target.value)} placeholder="gpt-4.1" /></Field><Field label="Base URL" full><input className="j-input" required value={String(values.base_url)} onChange={(event) => set("base_url", event.target.value)} placeholder="https://api.example.com/v1" /></Field><Field label="协议"><select className="j-input" value={String(values.protocol)} onChange={(event) => set("protocol", event.target.value)}><option value="openai_compatible">OpenAI Compatible</option><option value="anthropic">Anthropic</option></select></Field><Field label="API Key"><input className="j-input" type="password" value={String(values.api_key)} onChange={(event) => set("api_key", event.target.value)} placeholder="只会保存末四位" /></Field></>}</div><div className="flex justify-end gap-2 border-t px-6 py-3.5" style={{ borderColor: "var(--line2)" }}><button type="button" className="j-btn" onClick={onClose}>取消</button><button className="j-btn j-btn-primary" type="submit">创建</button></div></form></div>; }
function Field({ label, children, full = false }: { label: string; children: ReactNode; full?: boolean }) { return <label className={`${full ? "col-span-full max-[620px]:col-span-1" : ""} flex flex-col gap-1.5 text-xs font-semibold text-[var(--muted)]`}>{label}{children}</label>; }

export default function JewelApp() {
  const [path, setPath] = useState("/");
  const [data, setData] = useState<DataState>(EMPTY_DATA);
  const [detail, setDetail] = useState<DetailState>(null);
  const [prDetail, setPrDetail] = useState<PrDetailState>(null);
  const [apiError, setApiError] = useState<string | null>(null);
  const [token, setToken] = useState("");
  const [tokenInput, setTokenInput] = useState("");
  const [modal, setModal] = useState<ModalName | null>(null);
  const [theme, setTheme] = useState<"light" | "dark">("light");
  const [search, setSearch] = useState("");
  const [filter, setFilter] = useState("");
  const [adaptationReports, setAdaptationReports] = useState<Record<string, AdaptationReport>>({});
  const [mustChangePassword, setMustChangePassword] = useState(false);

  const readRoute = useCallback(() => {
    const raw = window.location.hash.slice(1).split("?")[0] || "/";
    setPath(raw);
    setFilter("");
  }, []);

  const api = useCallback(async <T,>(endpoint: string, options: RequestInit = {}): Promise<T> => {
    const headers = new Headers(options.headers);
    headers.set("accept", "application/json");
    if (options.body) headers.set("content-type", "application/json");
    const currentToken = localStorage.getItem("jewel_token");
    if (currentToken) headers.set("authorization", `Bearer ${currentToken}`);
    const response = await fetch(endpoint, { ...options, headers });
    const body = await response.json().catch(() => ({}));
    if (!response.ok) throw new Error(typeof body.error === "string" ? body.error : `HTTP ${response.status}`);
    return body as T;
  }, []);

  const load = useCallback(async () => {
    try {
      const status = await api<Status>("/api/v1/status");
      const results = await Promise.allSettled([
        api<{ items: Repository[] }>("/api/v1/repositories"), api<{ items: Task[] }>("/api/v1/tasks"), api<{ items: Run[] }>("/api/v1/runs"),
        api<{ items: Server[] }>("/api/v1/servers"), api<{ items: Model[] }>("/api/v1/models"), api<{ items: Deployment[] }>("/api/v1/deployments"),
        api<{ items: PullRequest[] }>("/api/v1/pull-requests"), api<{ items: User[] }>("/api/v1/users"),
      ]);
      const items = <T,>(index: number): T[] => { const result = results[index]; return result.status === "fulfilled" ? (result.value as { items: T[] }).items : []; };
      const models = items<Model>(4);
      const reportResults = await Promise.allSettled(models.map((model) => api<{ items: AdaptationReport[] }>(`/api/v1/models/${encodeURIComponent(model.id)}/adaptation-reports`)));
      const reports: Record<string, AdaptationReport> = {};
      models.forEach((model, index) => { const result = reportResults[index]; if (result.status === "fulfilled" && result.value.items[0]) reports[model.id] = result.value.items[0]; });
      setAdaptationReports(reports);
      setData({ status, repositories: items<Repository>(0), tasks: items<Task>(1), runs: items<Run>(2), servers: items<Server>(3), models, deployments: items<Deployment>(5), pullRequests: items<PullRequest>(6), users: items<User>(7) });
      setApiError(null);
    } catch (error) {
      const message = error instanceof Error ? error.message : "API 请求失败";
      const authenticationError = message.includes("authentication") || message.includes("401");
      const passwordChangeRequired = message.includes("password change required");
      setMustChangePassword(passwordChangeRequired);
      setApiError(authenticationError ? "请使用管理员账号登录，或使用部署令牌连接。" : passwordChangeRequired ? "请先修改首次登录凭据。" : message);
      if (passwordChangeRequired && window.location.hash !== "#/settings") window.location.hash = "#/settings";
      else if (authenticationError && window.location.hash !== "#/login") window.location.hash = "#/login";
    }
  }, [api]);

  const loadRun = useCallback(async (id: string) => {
    try { const [run, events, jobs, takeover] = await Promise.all([api<Run>(`/api/v1/runs/${encodeURIComponent(id)}`), api<{ items: RunEvent[] }>(`/api/v1/runs/${encodeURIComponent(id)}/events`), api<{ items: Job[] }>(`/api/v1/runs/${encodeURIComponent(id)}/jobs`), api<{ takeover: RunTakeover | null }>(`/api/v1/runs/${encodeURIComponent(id)}/takeover`)]); setDetail({ run, events: events.items, jobs: jobs.items, takeover: takeover.takeover }); } catch { setDetail(null); }
  }, [api]);
  const loadPr = useCallback(async (id: string) => {
    try { const [pullRequest, reviews] = await Promise.all([api<PullRequest>(`/api/v1/pull-requests/${encodeURIComponent(id)}`), api<{ items: Review[] }>(`/api/v1/pull-requests/${encodeURIComponent(id)}/reviews`)]); setPrDetail({ pullRequest, reviews: reviews.items }); } catch { setPrDetail(null); }
  }, [api]);

  useEffect(() => {
    const storedToken = localStorage.getItem("jewel_token") || "";
    const storedTheme = localStorage.getItem("jewel_theme");
    setToken(storedToken); setTokenInput(storedToken); if (storedTheme === "dark") setTheme("dark");
    readRoute(); window.addEventListener("hashchange", readRoute); void load();
    return () => window.removeEventListener("hashchange", readRoute);
  }, [load, readRoute]);
  useEffect(() => { document.documentElement.dataset.theme = theme; localStorage.setItem("jewel_theme", theme); }, [theme]);
  useEffect(() => {
    if (path.startsWith("/run/")) {
      const id = decodeURIComponent(path.slice(5));
      void loadRun(id);
      const controller = new AbortController();
      void (async () => {
        try {
          const headers = new Headers({ accept: "text/event-stream" });
          const currentToken = localStorage.getItem("jewel_token");
          if (currentToken) headers.set("authorization", `Bearer ${currentToken}`);
          const response = await fetch(`/api/v1/runs/${encodeURIComponent(id)}/events/stream`, { headers, signal: controller.signal });
          if (!response.ok || !response.body) return;
          const reader = response.body.getReader();
          const decoder = new TextDecoder();
          let buffer = "";
          while (!controller.signal.aborted) {
            const chunk = await reader.read();
            if (chunk.done) break;
            buffer += decoder.decode(chunk.value, { stream: true });
            const lines = buffer.split("\n");
            buffer = lines.pop() || "";
            if (lines.some((line) => line.startsWith("data:"))) void loadRun(id);
          }
        } catch {
          // The initial event list remains available if the stream disconnects.
        }
      })();
      return () => controller.abort();
    }
    setDetail(null);
    return undefined;
  }, [loadRun, path]);
  useEffect(() => { if (path.startsWith("/pr/")) void loadPr(decodeURIComponent(path.slice(4))); else setPrDetail(null); }, [loadPr, path]);

  const saveToken = () => { const next = tokenInput.trim(); localStorage.setItem("jewel_token", next); setToken(next); setModal(null); void load(); };
  const login = async (username: string, password: string) => {
    try {
      const result = await api<AuthResult>("/api/v1/auth/login", { method: "POST", body: JSON.stringify({ username, password }) });
      localStorage.setItem("jewel_token", result.token); setToken(result.token); setTokenInput(result.token); setMustChangePassword(result.must_change_password); setApiError(null);
      window.location.hash = result.must_change_password ? "#/settings" : "#/";
      await load();
    } catch (error) { setApiError(error instanceof Error ? error.message : "登录失败"); }
  };
  const changePassword = async (username: string, password: string) => {
    try { await api("/api/v1/auth/change-password", { method: "POST", body: JSON.stringify({ username, password }) }); setMustChangePassword(false); setApiError(null); window.location.hash = "#/"; await load(); }
    catch (error) { setApiError(error instanceof Error ? error.message : "修改凭据失败"); }
  };
  const submit = async (type: "task" | "repo" | "server" | "model", payload: Record<string, string | number | boolean>) => {
    try {
      if (type === "task") { const [owner, repository] = String(payload.repository || "").split("/"); const task = await api<Task>("/api/v1/tasks", { method: "POST", body: JSON.stringify({ owner, repository, title: payload.title, description: payload.description, mode: "single", merge_policy: "human_required", max_rework: 2 }) }); await api(`/api/v1/tasks/${task.id}/runs`, { method: "POST", body: "{}" }); }
      if (type === "repo") await api("/api/v1/repositories", { method: "POST", body: JSON.stringify({ owner: payload.owner, name: payload.name, visibility: payload.visibility || "private", default_branch: "main" }) });
      if (type === "server") await api("/api/v1/servers", { method: "POST", body: JSON.stringify(payload) });
      if (type === "model") await api("/api/v1/models", { method: "POST", body: JSON.stringify(payload) });
      setModal(null); await load(); window.location.hash = type === "task" ? "#/runs" : type === "repo" ? "#/repos" : type === "server" ? "#/servers" : "#/models";
    } catch (error) { setApiError(error instanceof Error ? error.message : "操作失败"); setModal(null); }
  };
  const transition = async (id: string, state: string) => { try { await api(`/api/v1/runs/${encodeURIComponent(id)}/transition`, { method: "POST", body: JSON.stringify({ state, message: `界面操作：${state}` }) }); await load(); await loadRun(id); } catch (error) { setApiError(error instanceof Error ? error.message : "状态更新失败"); } };
  const takeover = async (id: string) => { try { await api(`/api/v1/runs/${encodeURIComponent(id)}/takeover`, { method: "POST", body: JSON.stringify({ holder: "web-user", lease_seconds: 1800 }) }); await load(); await loadRun(id); } catch (error) { setApiError(error instanceof Error ? error.message : "takeover failed"); } };
  const returnTakeover = async (id: string) => { const note = window.prompt("Return note (optional)", "Human review complete") ?? ""; try { await api(`/api/v1/runs/${encodeURIComponent(id)}/takeover/return`, { method: "POST", body: JSON.stringify({ holder: "web-user", note, diff_summary: "Human workspace changes returned to the run" }) }); await load(); await loadRun(id); } catch (error) { setApiError(error instanceof Error ? error.message : "return failed"); } };
  const review = async (id: string, decision: string, body: string, {source_oid, target_oid}: DiffSummary) => { await api(`/api/v1/pull-requests/${encodeURIComponent(id)}/reviews`, { method: "POST", body: JSON.stringify({ source_oid, target_oid, decision, body }) }); await loadPr(id); };
  const merge = async (id: string) => { await api(`/api/v1/pull-requests/${encodeURIComponent(id)}/merge`, { method: "POST", body: "{}" }); await load(); await loadPr(id); };
  const probeServer = async (id: string) => { try { await api(`/api/v1/servers/${encodeURIComponent(id)}/probe`, { method: "POST", body: "{}" }); await load(); } catch (error) { setApiError(error instanceof Error ? error.message : "服务器探测失败"); } };
  const adaptModel = async (id: string) => { try { const result = await api<{ report: AdaptationReport }>(`/api/v1/models/${encodeURIComponent(id)}/adapt`, { method: "POST", body: "{}" }); setAdaptationReports((current) => ({ ...current, [id]: result.report })); await load(); } catch (error) { setApiError(error instanceof Error ? error.message : "模型预适配失败"); } };

  let content: ReactNode;
  if (path === "/") content = <Dashboard data={data} onNewTask={() => setModal("task")} onToken={() => setModal("token")} apiError={apiError} />;
  else if (path === "/runs") content = <RunsPage data={data} onNewTask={() => setModal("task")} filter={filter || search} setFilter={setFilter} />;
  else if (path.startsWith("/run/")) content = <RunDetailPage detail={detail} data={data} api={api} onTransition={transition} onTakeover={takeover} onReturnTakeover={returnTakeover} onToken={() => setModal("token")} />;
  else if (path === "/repos") content = <RepositoriesPage data={data} onNewRepo={() => setModal("repo")} />;
  else if (path.startsWith("/r/")) content = <RepositoryPage slug={path.slice(3)} data={data} onNewTask={() => setModal("task")} onModal={(next) => setModal(next)} api={api} />;
  else if (path.startsWith("/pr/")) content = <PullRequestPage key={prDetail?.pullRequest.id} detail={prDetail} onReview={review} onMerge={merge} api={api} />;
  else if (path === "/servers") content = <ServersPage data={data} onAdd={() => setModal("server")} onProbe={probeServer} />;
  else if (path === "/models") content = <ModelsPage data={data} onAdd={() => setModal("model")} onAdapt={adaptModel} reports={adaptationReports} />;
  else if (path === "/deploys") content = <DeploymentsPage data={data} />;
  else if (path === "/admin") content = <AdminPage data={data} />;
  else if (path === "/settings") content = <SettingsPage theme={theme} onTheme={() => setTheme(theme === "dark" ? "light" : "dark")} onToken={() => setModal("token")} tokenSet={Boolean(token)} mustChangePassword={mustChangePassword} onChangePassword={changePassword} />;
  else if (path === "/login") content = <LoginPage onLogin={login} onToken={() => setModal("token")} error={apiError} />;
  else if (path === "/setup") content = <SetupPage onToken={() => setModal("token")} />;
  else if (path === "/states") content = <StatesPage />;
  else content = <Empty title="页面不存在" detail="请从左侧导航返回工作台。" action={<a className="j-btn j-btn-primary j-btn-sm" href="#/">返回工作台</a>} />;

  return <Layout path={path} onNewTask={() => setModal("task")} onToken={() => setModal("token")} onNotifications={() => setModal("notifications")} onTheme={() => setTheme(theme === "dark" ? "light" : "dark")} theme={theme} tokenSet={Boolean(token)} search={search} setSearch={setSearch}><>{content}</>{modal === "token" && <TokenModal value={tokenInput} setValue={setTokenInput} onClose={() => setModal(null)} onSave={saveToken} />}{modal && ["task", "repo", "server", "model"].includes(modal) && <FormModal type={modal as FormModalName} data={data} onClose={() => setModal(null)} onSubmit={(payload) => void submit(modal as FormModalName, payload)} />}{(modal === "clone" || modal === "notifications") && <UtilityModal type={modal} data={data} path={path} onClose={() => setModal(null)} />}</Layout>;
}
