"use client";

import { FormEvent, ReactNode, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Icon, type IconName } from "./Icon";
import { subscribe } from "./replay";
import { HarnessPanel } from "./HarnessPanel";
import { EnginePanel } from "./EnginePanel";
import { ProxyPanel } from "./ProxyPanel";
import { finishOAuth, OAuthAdmin, OAuthButtons } from "./OAuthPanel";
import { ImportPage, HistoricalPull, type Origin, attribution } from "./ImportPage";

type Repository = {
  id: string;
  owner: string;
  name: string;
  default_branch: string;
  visibility: string;
  created_at: string;
};
type TreeEntry = { name: string; kind: string; mode: string; object_id: string };
type Api = <T>(path: string, init?: RequestInit) => Promise<T>;
declare global {
  interface Window {
    jewelBootstrap?: (token: string | null) => Promise<Response | null> | null;
  }
}
type ModelSelection = { role: string; model_id: string; model: string; protocol: string; harness: string };
type Probe = { node: unknown; link: unknown };
type CommitSummary = { id: string; author_name: string; author_email: string; authored_at: string; subject: string };
type BranchSummary = { name: string; object_id: string; subject: string };
type Task = {
  id: string;
  repository_id: string;
  repository_owner: string;
  repository_name: string;
  title: string;
  description: string;
  mode: string;
  merge_policy: string;
  max_rework: number;
  created_at: string;
};
type Run = { id: string; task_id: string; state: string; rework_count: number; created_at: string; updated_at: string };
type RunEvent = { sequence: number; state: string; message: string; created_at: string };
type RunTakeover = {
  id: string;
  run_id: string;
  holder: string;
  status: string;
  expires_at: string;
  acquired_at: string;
  returned_at?: string | null;
  note?: string | null;
  commit_id?: string | null;
  diff_summary?: string | null;
};
type Job = {
  id: string;
  run_id: string;
  workflow_name: string;
  job_key: string;
  needs: string;
  matrix: string;
  state: string;
  trust_level: string;
  runner_server_id?: string | null;
  error?: string | null;
  created_at: string;
  started_at?: string | null;
  finished_at?: string | null;
};
type JobLog = { job_id: string; sequence: number; stream: string; content: string; created_at: string };
type JobArtifact = { digest: string; size: number; media_type: string; retention_until: string; created_at: string };
type Server = {
  id: string;
  name: string;
  host: string;
  port: number;
  user: string;
  role: string;
  region: string;
  status: string;
  host_key_confirmed: number;
  host_key_fingerprint: string;
  labels: string;
  capacity: number;
};
type Model = {
  id: string;
  name: string;
  base_url: string;
  model: string;
  protocol: string;
  scope: string;
  harness: string;
  adaptation_status: string;
  api_key_last4: string;
};
type Deployment = {
  id: string;
  run_id: string;
  server_id: string;
  revision: string;
  state: string;
  health: string;
  rollback_revision?: string | null;
  created_at: string;
  updated_at: string;
};
type PullRequest = Origin & {
  id: string;
  repository_id: string;
  repository_owner: string;
  repository_name: string;
  title: string;
  body: string;
  source_branch: string;
  target_branch: string;
  state: string;
  created_at: string;
  updated_at: string;
};
type Issue = Origin & {
  id: string;
  repository_id: string;
  repository_owner: string;
  repository_name: string;
  title: string;
  body: string;
  state: string;
  author: string;
  created_at: string;
  updated_at: string;
};
type IssueComment = Origin & { id: string; issue_id: string; author: string; body: string; created_at: string };
type DiffSummary = {
  source_branch: string;
  target_branch: string;
  source_oid: string;
  target_oid: string;
  patch: string;
};
type Review = {
  id: string;
  pull_request_id: string;
  reviewer: string;
  decision: string;
  body: string;
  submitted_at: string;
  source_oid: string | null;
  target_oid: string | null;
};
type Status = { name: string; status: string; version: string; git_ssh?: { port: number; fingerprint: string } | null };
type User = { id: string; username: string; display_name: string; kind: string; created_at: string };
type AuthResult = { token: string; user: User; is_superadmin: boolean; must_change_password: boolean };
type FormModalName = "task" | "repo" | "server" | "model";
type ModalName = FormModalName | "token" | "clone" | "notifications";

type DataState = {
  identity: Omit<AuthResult, "token"> | null;
  status: Status | null;
  repositories: Repository[];
  tasks: Task[];
  runs: Run[];
  servers: Server[];
  models: Model[];
  deployments: Deployment[];
  pullRequests: PullRequest[];
  users: User[];
  organizations: { id: string; slug: string; name: string }[];
};
type DetailState = {
  run: Run;
  events: RunEvent[];
  jobs: Job[];
  takeover: RunTakeover | null;
  refreshError?: string;
} | null;
type MergePool = {
  run_id: string | null;
  state?: string;
  held?: boolean;
  candidate: null | {
    position: number | null;
    source_oid: string;
    target_oid: string;
    job_id: string | null;
    job_state: string | null;
    tree_oid: string | null;
  };
};
type PrDetailState = { pullRequest: PullRequest; reviews: Review[]; pool: MergePool; refreshError?: string } | null;

const EMPTY_DATA: DataState = {
  identity: null,
  status: null,
  repositories: [],
  tasks: [],
  runs: [],
  servers: [],
  models: [],
  deployments: [],
  pullRequests: [],
  users: [],
  organizations: [],
};
const phaseNames = ["Created", "Queued", "Planning", "Working", "PR", "Review", "Merge", "Deploy"];
const navItems = [
  ["/", "home", "工作台"],
  ["/repos", "book", "仓库"],
  ["/runs", "play", "Run"],
  ["/servers", "server", "服务器"],
  ["/models", "cpu", "模型"],
  ["/deploys", "cloud", "部署"],
  ["/admin", "shield", "管理"],
] as const;

function parseDate(value: string) {
  return new Date(/^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d$/.test(value) ? value.replace(" ", "T") + "Z" : value);
}
function shortId(value: string) {
  return value ? value.slice(0, 8) : "—";
}
function time(value?: string) {
  if (!value) return "—";
  const date = parseDate(value);
  return Number.isNaN(date.getTime())
    ? value
    : date.toLocaleString("zh-CN", { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" });
}
function statusKind(value: string) {
  if (
    ["Succeeded", "succeeded", "Completed", "healthy", "online", "ready", "merged", "approved", "approve"].includes(
      value,
    )
  )
    return "ok";
  if (["NeedsHuman", "Paused", "Review", "pending", "degraded"].includes(value)) return "warn";
  if (
    [
      "Failed",
      "failed",
      "VerifyFailed",
      "DeployFailed",
      "RolledBack",
      "Cancelled",
      "cancelled",
      "offline",
      "rejected",
      "request_changes",
      "rolled_back",
      "rollback_failed",
      "MergeConflict",
    ].includes(value)
  )
    return "bad";
  return "run";
}
function phaseIndex(value: string) {
  const map: Record<string, number> = {
    Created: 0,
    Queued: 1,
    Planning: 2,
    Working: 3,
    Rework: 3,
    PrCreated: 4,
    Approved: 6,
    Merging: 6,
    Merged: 6,
    MergeConflict: 6,
    Verifying: 7,
    VerifyFailed: 7,
    DeployFailed: 7,
    RollingBack: 7,
    NeedsHuman: 3,
    PR: 4,
    Reviewing: 5,
    Review: 5,
    Merge: 6,
    Deploying: 7,
    Succeeded: 8,
    RolledBack: 7,
  };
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
  return (
    <span className={`j-chip j-chip-${kind}`}>
      {pulse && <i className="j-pulse h-1.5 w-1.5 rounded-full bg-current" />} {value}
    </span>
  );
}

function IconBox({ children, kind = "run" }: { children: ReactNode; kind?: string }) {
  return (
    <span
      className={`flex h-[34px] w-[34px] flex-none items-center justify-center rounded-[10px] ${kind === "ok" ? "bg-[var(--ok-soft)] text-[var(--ok)]" : kind === "warn" ? "bg-[var(--warn-soft)] text-[var(--warn)]" : kind === "bad" ? "bg-[var(--bad-soft)] text-[var(--bad)]" : "bg-[var(--brand-soft)] text-[var(--brand)]"}`}
    >
      {children}
    </span>
  );
}

function QuickSearch({ data }: { data: DataState }) {
  const input = useRef<HTMLInputElement>(null);
  const [query, setQuery] = useState("");
  const [open, setOpen] = useState(false);
  const [index, setIndex] = useState(0);
  useEffect(() => {
    const shortcut = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k" && !document.querySelector('[role="dialog"]')) {
        e.preventDefault();
        input.current?.focus();
        input.current?.select();
      }
    };
    window.addEventListener("keydown", shortcut);
    return () => window.removeEventListener("keydown", shortcut);
  }, []);
  const results = useMemo(() => {
    const tasks = new Map(data.tasks.map((t) => [t.id, t]));
    return [
      ...navItems.map(([href, , label]) => ({ href, label, group: "导航" })),
      { href: "/settings", label: "个人设置", group: "导航" },
      ...data.repositories.map((r) => ({
        href: `/r/${r.owner}~${r.name}`,
        label: `${r.owner}/${r.name}`,
        group: "仓库",
      })),
      ...data.runs.map((r) => ({
        href: `/run/${r.id}`,
        label: `${tasks.get(r.task_id)?.title ?? shortId(r.id)} · ${r.state}`,
        group: "Run",
      })),
      ...data.pullRequests.map((p) => ({
        href: `/pr/${p.id}`,
        label: `${p.repository_owner}/${p.repository_name} · ${p.title}`,
        group: "PR",
      })),
    ]
      .filter((r) => `${r.label} ${r.href} ${r.group}`.toLowerCase().includes(query.toLowerCase().trim()))
      .slice(0, 10);
  }, [query, data]);
  function close() {
    setQuery("");
    setOpen(false);
    setIndex(0);
    input.current?.blur();
  }
  return (
    <div
      className="relative min-w-0 flex-1 max-w-[560px]"
      onBlur={(e) => {
        if (!e.currentTarget.contains(e.relatedTarget)) close();
      }}
    >
      <label className="flex h-[38px] items-center gap-2 rounded-xl border border-[var(--line)] bg-[var(--card)] px-3 text-[var(--faint)] focus-within:border-[var(--brand)]">
        <Icon name="search" size={17} />
        <input
          ref={input}
          value={query}
          aria-label="全局搜索"
          placeholder="搜索仓库、Run、PR"
          className="w-0 flex-1 bg-transparent text-sm text-[var(--text)] outline-none"
          onFocus={() => setOpen(true)}
          onChange={(e) => {
            setQuery(e.target.value);
            setIndex(0);
            setOpen(true);
          }}
          onKeyDown={(e) => {
            if (e.nativeEvent.isComposing) return;
            if (e.key === "Escape") close();
            if (e.key === "Enter" && results[index]) {
              window.location.hash = results[index].href;
              close();
            }
            if (["ArrowUp", "ArrowDown"].includes(e.key) && results.length) {
              e.preventDefault();
              const next = (index + (e.key === "ArrowUp" ? -1 : 1) + results.length) % results.length;
              setIndex(next);
              document.getElementById(`quick-${next}`)?.scrollIntoView({ block: "nearest" });
            }
          }}
        />
        <kbd className="rounded-md bg-[var(--bg2)] px-1.5 py-0.5 text-[10px] max-[620px]:hidden">Ctrl K</kbd>
      </label>
      {open && (
        <div className="j-card absolute inset-x-0 top-11 max-h-[55vh] overflow-auto p-1.5 shadow-xl max-[620px]:fixed max-[620px]:inset-x-3 max-[620px]:top-14">
          {results.map((r, i) => (
            <a
              id={`quick-${i}`}
              href={`#${r.href}`}
              key={r.href}
              onClick={close}
              className={`flex items-center gap-3 rounded-lg px-3 py-2 text-sm hover:bg-[var(--bg2)] ${i === index ? "bg-[var(--brand-soft)] text-[var(--brand)]" : ""}`}
            >
              <small className="w-8 shrink-0 text-[var(--muted)]">{r.group}</small>
              <span className="truncate">{r.label}</span>
            </a>
          ))}
          {!results.length && <p className="p-3 text-sm text-[var(--muted)]">未找到匹配项</p>}
        </div>
      )}
    </div>
  );
}

function Layout({
  path,
  children,
  onNewTask,
  onToken,
  onTheme,
  onNotifications,
  theme,
  data,
  username,
}: {
  path: string;
  children: ReactNode;
  onNewTask: () => void;
  onToken: () => void;
  onTheme: () => void;
  onNotifications: () => void;
  theme: "light" | "dark";
  data: DataState;
  username: string;
}) {
  const [menu, setMenu] = useState(false);
  useEffect(() => setMenu(false), [path]);
  const avatar = Array.from(username)[0]?.toUpperCase() || "J";
  const active =
    path.startsWith("/r/") || path.startsWith("/imports")
      ? "/repos"
      : path.startsWith("/run")
        ? "/runs"
        : path.startsWith("/pr")
          ? "/repos"
          : path;
  return (
    <div className="grid min-h-screen grid-cols-[88px_minmax(0,1fr)] bg-[var(--bg)] max-[820px]:block">
      <aside
        className="sticky top-0 z-20 flex h-screen flex-col items-center overflow-y-auto border-r bg-[var(--card)] py-3 max-[820px]:hidden"
        style={{ borderColor: "var(--line)" }}
      >
        <a href="#/" className="mb-4 flex w-[68px] flex-col items-center gap-1 font-extrabold tracking-wide">
          <img src="/logo.svg" alt="Jewel" className="h-[38px] w-[38px] object-contain" />
          <span className="text-xs">Jewel</span>
        </a>
        <nav className="flex w-full flex-col items-center gap-1">
          {navItems.map(([href, icon, label]) => (
            <a
              key={href}
              href={`#${href}`}
              className={`flex w-[68px] flex-col items-center gap-0.5 rounded-xl py-2 text-[11px] transition ${active === href ? "bg-[var(--brand-soft)] font-bold text-[var(--brand)]" : "text-[var(--muted)] hover:bg-[var(--bg2)] hover:text-[var(--text)]"}`}
            >
              <Icon name={icon} size={21} />
              <span>{label}</span>
            </a>
          ))}
        </nav>
        <div className="mt-auto flex flex-col items-center gap-2">
          <button
            className="grid h-9 w-9 place-items-center rounded-[10px] border bg-[var(--card)] text-[var(--muted)]"
            style={{ borderColor: "var(--line)" }}
            onClick={onTheme}
            aria-label="切换主题"
          >
            <Icon name={theme === "dark" ? "sun" : "moon"} size={18} />
          </button>
          <a
            href="#/settings"
            title={username}
            aria-label="个人设置"
            className="grid h-9 w-9 place-items-center rounded-full bg-linear-to-br from-orange-300 to-pink-400 font-bold text-white"
          >
            {avatar}
          </a>
        </div>
      </aside>
      <main className="min-w-0">
        <header
          className="sticky top-0 z-10 flex items-center gap-3 border-b px-7 py-3 backdrop-blur-xl max-[820px]:px-4"
          style={{ borderColor: "var(--line2)", background: "color-mix(in srgb,var(--bg) 90%,transparent)" }}
        >
          <a href="#/" className="hidden shrink-0 items-center gap-1.5 font-bold max-[820px]:flex">
            <img src="/logo.svg" alt="" className="h-6 w-6 object-contain" /> Jewel
          </a>
          <QuickSearch data={data} />
          <div
            className="hidden max-[820px]:block"
            onBlur={(e) => {
              if (!e.currentTarget.contains(e.relatedTarget)) setMenu(false);
            }}
            onKeyDown={(e) => {
              if (e.key === "Escape") setMenu(false);
            }}
          >
            <button
              className="grid h-9 w-9 place-items-center rounded-full bg-linear-to-br from-orange-300 to-pink-400 font-bold text-white"
              onClick={() => setMenu(!menu)}
              aria-label="更多导航"
              aria-expanded={menu}
            >
              {avatar}
            </button>
            {menu && (
              <div
                className="j-card absolute right-3 top-14 flex w-48 flex-col gap-1 p-2 text-sm shadow-xl"
                onClick={() => setMenu(false)}
              >
                <b className="truncate border-b border-[var(--line)] p-2">{username}</b>
                <a className="p-2" href="#/settings">
                  个人设置
                </a>
                <a className="p-2" href="#/deploys">
                  部署中心
                </a>
                <a className="p-2" href="#/admin">
                  管理
                </a>
                <button className="p-2 text-left" onClick={onNotifications}>
                  通知
                </button>
                <button className="p-2 text-left" onClick={onTheme}>
                  切换主题
                </button>
              </div>
            )}
          </div>
          <div className="ml-auto flex items-center gap-2 max-[820px]:hidden">
            <button className="j-btn j-btn-primary" onClick={onNewTask}>
              <Icon name="plus" size={16} />
              新建 Task
            </button>
            <button
              className="relative grid h-9 w-9 place-items-center rounded-[10px] border bg-[var(--card)] text-[var(--muted)]"
              style={{ borderColor: "var(--line)" }}
              aria-label="通知"
              onClick={onNotifications}
            >
              <Icon name="bell" size={18} />
              {data.runs.some((r) => r.state === "NeedsHuman") && (
                <i className="absolute right-1.5 top-1 h-1.5 w-1.5 rounded-full bg-[var(--bad)]" />
              )}
            </button>
            <button
              className="grid h-9 w-9 place-items-center rounded-[10px] border bg-[var(--card)] text-[var(--muted)]"
              style={{ borderColor: "var(--line)" }}
              onClick={onToken}
              aria-label="访问令牌"
            >
              <Icon name="key" size={18} />
            </button>
          </div>
        </header>
        <div id="view" className="mx-auto w-full max-w-[1520px] px-7 pb-16 pt-6 max-[820px]:px-4 max-[820px]:pb-36">
          {children}
        </div>
        <button
          className="fixed bottom-[76px] right-4 z-20 hidden h-12 w-12 place-items-center rounded-full bg-gradient-to-br from-[var(--brand)] to-[var(--brand2)] text-white shadow-xl max-[820px]:grid"
          onClick={onNewTask}
          aria-label="新建 Task"
        >
          <Icon name="plus" size={23} />
        </button>
        <nav
          className="fixed bottom-0 left-0 right-0 z-20 hidden h-[60px] items-center justify-around border-t bg-[var(--card)]/95 backdrop-blur-xl max-[820px]:flex"
          style={{ borderColor: "var(--line)" }}
        >
          {navItems.slice(0, 5).map(([href, icon, label]) => (
            <a
              key={href}
              href={`#${href}`}
              className={`flex min-w-[60px] flex-col items-center justify-center gap-0.5 text-[10px] ${active === href ? "font-bold text-[var(--brand)]" : "text-[var(--muted)]"}`}
            >
              <Icon name={icon} size={17} />
              {label}
            </a>
          ))}
        </nav>
      </main>
    </div>
  );
}

function PageHead({ title, description, action }: { title: string; description?: string; action?: ReactNode }) {
  return (
    <div className="mb-[18px] flex flex-wrap items-end justify-between gap-4">
      <div>
        <h1 className="text-[25px] font-bold tracking-tight max-[820px]:text-[23px]">{title}</h1>
        {description && <p className="mt-0.5 text-sm text-[var(--muted)]">{description}</p>}
      </div>
      {action}
    </div>
  );
}

function Empty({ title, detail, action }: { title: string; detail?: string; action?: ReactNode }) {
  return (
    <div className="px-5 py-11 text-center text-[var(--muted)]">
      <strong className="mb-1 block text-[var(--text)]">{title}</strong>
      {detail && <span>{detail}</span>}
      {action && <div className="mt-4">{action}</div>}
    </div>
  );
}

function PageSkeleton() {
  return (
    <div aria-busy="true" className="space-y-4 motion-safe:animate-pulse">
      <div className="h-8 w-36 rounded-lg bg-[var(--line)]" />
      <div className="h-4 w-1/2 rounded bg-[var(--line)]" />
      <div className="grid grid-cols-4 gap-3.5 max-[820px]:grid-cols-2">
        {[0, 1, 2, 3].map((i) => (
          <div key={i} className="j-card h-24" />
        ))}
      </div>
      <div className="grid grid-cols-2 gap-4 max-[820px]:grid-cols-1">
        {[0, 1].map((i) => (
          <div key={i} className="j-card space-y-6 p-5">
            {[1, 2, 3, 4].map((j) => (
              <div className="h-4 rounded bg-[var(--bg2)] last:w-2/3" key={j} />
            ))}
          </div>
        ))}
      </div>
    </div>
  );
}

function Dashboard({ data, onNewTask, username }: { data: DataState; onNewTask: () => void; username: string }) {
  const needs = data.runs.filter((run) => ["NeedsHuman", "Reviewing", "MergeConflict"].includes(run.state));
  const today = new Date().toDateString();
  const todayRuns = data.runs.filter((run) => parseDate(run.created_at).toDateString() === today).length;
  const mergedPrs = data.pullRequests.filter((pullRequest) => ["merged", "Merged"].includes(pullRequest.state)).length;
  const successfulDeployments = data.deployments.filter((deployment) =>
    ["succeeded", "success", "Succeeded"].includes(deployment.state),
  ).length;
  const deploymentRate = data.deployments.length
    ? `${Math.round((successfulDeployments / data.deployments.length) * 100)}%`
    : "—";
  return (
    <>
      <PageHead title="工作台" description={`你好，${username}。这里是最近的变更、审校和部署。`} />
      <div className="mb-4 grid grid-cols-4 gap-3.5 max-[820px]:grid-cols-2">
        <Metric icon="play" value={String(todayRuns)} label="今日 Run" delta="" />
        <Metric icon="pr" value={String(mergedPrs)} label="合并 PR" delta="累计" kind="ok" />
        <Metric
          icon="cloud"
          value={deploymentRate}
          label="部署成功率"
          delta={data.deployments.length ? `${data.deployments.length} 次` : "暂无数据"}
          kind="ok"
        />
        <Metric
          icon="server"
          value={String(data.servers.filter((s) => s.status === "ready").length)}
          label="就绪服务器"
          delta={`共 ${data.servers.length} 台`}
        />
      </div>
      <div className="mb-4 grid grid-cols-[minmax(0,5fr)_minmax(0,6fr)] gap-4 max-[820px]:block">
        <div className="j-card max-[820px]:mb-4">
          <CardHead icon="alert" title="待我处理" href="#/runs" link={needs.length ? "查看全部" : undefined} />
          {needs.length ? (
            needs.slice(0, 5).map((run) => <RunAttention key={run.id} run={run} data={data} />)
          ) : (
            <Empty title="没有待处理的 Run" detail="需要审校或人工介入的任务会显示在这里。" />
          )}
        </div>
        <div className="j-card">
          <CardHead icon="play" title="最近 Run" link="全部 Run" href="#/runs" />
          {data.runs.length ? (
            data.runs.slice(0, 5).map((run) => <RunRow key={run.id} run={run} data={data} />)
          ) : (
            <Empty
              title="暂无运行记录"
              detail="创建一个 Task 后启动 Run。"
              action={
                <button className="j-btn j-btn-primary j-btn-sm" onClick={onNewTask}>
                  <Icon name="plus" size={15} />
                  创建 Task
                </button>
              }
            />
          )}
        </div>
      </div>
      <div className="j-card">
        <CardHead icon="cloud" title="最近部署" link="部署中心" href="#/deploys" />
        {data.deployments.length ? (
          <DeploymentLine deployments={data.deployments.slice(0, 4)} servers={data.servers} />
        ) : (
          <Empty title="暂无部署" detail="部署成功后会在这里显示目标、健康状态和回滚入口。" />
        )}
      </div>
    </>
  );
}

function Metric({
  icon,
  value,
  label,
  delta,
  kind = "run",
}: {
  icon: IconName;
  value: string;
  label: string;
  delta: string;
  kind?: string;
}) {
  return (
    <div className="j-card flex flex-wrap items-center gap-x-3 gap-y-1 p-4 max-[620px]:gap-x-2 max-[620px]:p-3">
      <IconBox kind={kind}>
        <Icon name={icon} size={19} />
      </IconBox>
      <div>
        <div className="text-2xl font-bold leading-none">{value}</div>
        <div className="text-xs text-[var(--muted)]">{label}</div>
      </div>
      {delta && (
        <span className="ml-auto self-start whitespace-nowrap text-[11px] text-[var(--muted)] max-[620px]:hidden">
          {delta}
        </span>
      )}
    </div>
  );
}
function CardHead({ icon, title, link, href }: { icon?: IconName; title: string; link?: string; href?: string }) {
  return (
    <div className="j-card-head">
      <h2 className="flex items-center gap-2 text-sm font-semibold">
        {icon && <Icon name={icon} size={17} />}
        {title}
      </h2>
      {link && !href && <span className="text-xs text-[var(--muted)]">{link}</span>}
      {link && href && (
        <a href={href} className="text-xs font-semibold text-[var(--brand)]">
          {link}
        </a>
      )}
    </div>
  );
}
function RunAttention({ run, data }: { run: Run; data: DataState }) {
  const task = data.tasks.find((item) => item.id === run.task_id);
  return (
    <a
      href={`#/run/${encodeURIComponent(run.id)}`}
      className="flex items-center gap-3 border-b px-[18px] py-3 last:border-0 hover:bg-[var(--bg2)]"
      style={{ borderColor: "var(--line2)" }}
    >
      <IconBox kind={statusKind(run.state)}>
        <Icon name="hand" size={18} />
      </IconBox>
      <span className="min-w-0 flex-1">
        <b className="block truncate text-[13px]">{task?.title ?? `Run ${shortId(run.id)}`}</b>
        <small className="block truncate text-xs text-[var(--muted)]">
          {task ? `${task.repository_owner}/${task.repository_name}` : "未关联 Task"} · {time(run.updated_at)}
        </small>
      </span>
      <Chip value={run.state} />
    </a>
  );
}
function RunRow({ run, data }: { run: Run; data: DataState }) {
  const task = data.tasks.find((item) => item.id === run.task_id);
  const progress = (phaseIndex(run.state) / 8) * 100;
  return (
    <a
      href={`#/run/${encodeURIComponent(run.id)}`}
      className="grid grid-cols-[minmax(0,1fr)_auto] gap-x-3 gap-y-1 border-b px-[18px] py-3 last:border-0 hover:bg-[var(--bg2)]"
      style={{ borderColor: "var(--line2)" }}
    >
      <b className="truncate text-[13px]">{task?.title ?? `Run ${shortId(run.id)}`}</b>
      <Chip value={run.state} pulse={!["Succeeded", "Cancelled", "RolledBack"].includes(run.state)} />
      <span className="flex flex-wrap gap-3 text-xs text-[var(--muted)]">
        <span className="font-mono">run-{shortId(run.id)}</span>
        <span>{task ? `${task.repository_owner}/${task.repository_name}` : "—"}</span>
        <span>{time(run.updated_at)}</span>
      </span>
      <span />
      <div className="col-span-full h-1.5 overflow-hidden rounded-full bg-[var(--bg2)]">
        <i
          className="block h-full rounded-full"
          style={{ width: `${progress}%`, background: "linear-gradient(90deg,var(--brand),var(--brand2))" }}
        />
      </div>
    </a>
  );
}
function DeploymentLine({ deployments, servers }: { deployments: Deployment[]; servers: Server[] }) {
  return (
    <div className="grid grid-cols-4 gap-2 px-[18px] py-5 max-[820px]:grid-cols-2">
      {deployments.map((deployment) => {
        const server = servers.find((item) => item.id === deployment.server_id);
        const bad = ["failed", "rolled_back"].includes(deployment.state);
        return (
          <div className="relative flex flex-col items-center gap-1.5 text-center" key={deployment.id}>
            <span
              className={`z-[1] grid h-11 w-11 place-items-center rounded-full border-2 bg-[var(--card)] ${bad ? "border-[var(--bad)] text-[var(--bad)]" : "border-[var(--ok)] text-[var(--ok)]"}`}
            >
              <Icon name={bad ? "rotate" : "check"} size={19} />
            </span>
            <b className="text-[13px]">{server?.name ?? `服务器 ${shortId(deployment.server_id)}`}</b>
            <small className={bad ? "text-[var(--bad)]" : "text-[var(--ok)]"}>
              {deployment.state} · {time(deployment.updated_at)}
            </small>
          </div>
        );
      })}
    </div>
  );
}

function RunsPage({
  data,
  onNewTask,
  filter,
  setFilter,
}: {
  data: DataState;
  onNewTask: () => void;
  filter: string;
  setFilter: (value: string) => void;
}) {
  const items = data.runs.filter((run) =>
    `${run.id} ${run.state} ${data.tasks.find((task) => task.id === run.task_id)?.title ?? ""}`
      .toLowerCase()
      .includes(filter.toLowerCase()),
  );
  return (
    <>
      <PageHead
        title="Runs"
        description="追踪每一次 Agent 编辑、审校、合并和部署。"
        action={
          <button className="j-btn j-btn-primary" onClick={onNewTask}>
            <Icon name="plus" size={16} />
            新建 Task
          </button>
        }
      />
      <div className="mb-3 flex flex-wrap items-center gap-2">
        <button
          className={`rounded-full border px-3.5 py-1.5 text-xs font-semibold ${!filter ? "border-[var(--brand)] bg-[var(--brand)] text-white" : "bg-[var(--card)] text-[var(--muted)]"}`}
          style={{ borderColor: filter ? "var(--line)" : undefined }}
          onClick={() => setFilter("")}
        >
          全部 {data.runs.length}
        </button>
        <input
          className="j-input max-w-[310px] flex-1 text-sm"
          aria-label="筛选 Run"
          placeholder="按任务、状态或 Run ID 筛选"
          value={filter}
          onChange={(e) => setFilter(e.target.value)}
        />
      </div>
      <div className="j-card">
        {items.length ? (
          items.map((run) => <RunRow key={run.id} run={run} data={data} />)
        ) : (
          <Empty
            title="没有匹配的 Run"
            detail="创建 Task 或清空筛选后再试。"
            action={
              <button className="j-btn j-btn-primary j-btn-sm" onClick={onNewTask}>
                <Icon name="plus" size={15} />
                创建 Task
              </button>
            }
          />
        )}
      </div>
    </>
  );
}

function WorkflowJobs({ jobs, api }: { jobs: Job[]; api: <T>(endpoint: string, options?: RequestInit) => Promise<T> }) {
  const [selected, setSelected] = useState<string | null>(null);
  const [logs, setLogs] = useState<JobLog[]>([]);
  const [artifacts, setArtifacts] = useState<JobArtifact[]>([]);
  useEffect(() => {
    setLogs([]);
    setArtifacts([]);
    if (!selected) return;
    const url = `/api/v1/jobs/${encodeURIComponent(selected)}`;
    const controller = new AbortController();
    void api<{ items: JobArtifact[] }>(`${url}/artifacts`, { signal: controller.signal })
      .then(({ items }) => {
        if (!controller.signal.aborted) setArtifacts(items);
      })
      .catch(() => {});
    const stop = subscribe<JobLog>(`${url}/logs/stream`, -1, (rows) => setLogs((current) => current.concat(rows)));
    return () => {
      controller.abort();
      stop();
    };
  }, [selected, api]);
  return (
    <div className="j-card mb-4">
      <CardHead icon="play" title="Workflow Jobs" link={jobs.length ? String(jobs.length) : undefined} />
      <div className="divide-y" style={{ borderColor: "var(--line2)" }}>
        {jobs.length ? (
          jobs.map((job) => (
            <div className="px-[18px] py-3" style={{ borderColor: "var(--line2)" }} key={job.id}>
              <button
                className="flex w-full items-center gap-3 text-left"
                onClick={() => setSelected(selected === job.id ? null : job.id)}
              >
                <IconBox kind={statusKind(job.state)}>
                  <Icon
                    name={job.state === "succeeded" ? "check" : job.state === "failed" ? "alert" : "play"}
                    size={16}
                  />
                </IconBox>
                <span className="min-w-0 flex-1">
                  <b className="block truncate text-[13px]">{job.job_key}</b>
                  <small className="block truncate text-xs text-[var(--muted)]">{jobMeta(job)}</small>
                </span>
                <Chip value={job.state} pulse={["queued", "running"].includes(job.state)} />
              </button>
              {selected === job.id && (
                <>
                  <pre className="j-scrollbar mt-3 max-h-48 overflow-auto rounded-lg bg-[var(--term)] p-3 font-mono text-xs leading-6 text-[var(--term-text)]">
                    {logs.length ? (
                      logs.map((log) => (
                        <div key={`${log.sequence}-${log.created_at}`}>
                          <span className="text-[#7d89a7]">{log.stream} </span>
                          {log.content}
                        </div>
                      ))
                    ) : (
                      <span className="text-[#7d89a7]">暂无日志分段</span>
                    )}
                  </pre>
                  <div className="mt-2 rounded-lg border px-3 py-2 text-xs" style={{ borderColor: "var(--line2)" }}>
                    <b className="text-[var(--muted)]">产物</b>
                    {artifacts.length ? (
                      <div className="mt-1 space-y-1">
                        {artifacts.map((artifact) => (
                          <div className="flex flex-wrap gap-2" key={artifact.digest}>
                            <span className="font-mono">{artifact.digest.slice(0, 12)}…</span>
                            <span>{artifact.media_type}</span>
                            <span className="text-[var(--muted)]">
                              {Math.ceil(artifact.size / 1024)} KiB · 保留至 {time(artifact.retention_until)}
                            </span>
                          </div>
                        ))}
                      </div>
                    ) : (
                      <div className="mt-1 text-[var(--muted)]">暂无已绑定产物</div>
                    )}
                  </div>
                </>
              )}
            </div>
          ))
        ) : (
          <Empty title="尚未生成 Workflow Job" detail="Run 绑定工作流后，矩阵实例和依赖状态会显示在这里。" />
        )}
      </div>
    </div>
  );
}

type Resource<T> = { value?: T; error?: string };
function useResource<T>(api: Api, url: string | undefined, revision?: string | number): Resource<T> {
  const [snapshot, setSnapshot] = useState<Resource<T> & { key: string }>({ key: "" });
  const key = JSON.stringify([url, revision]);
  useEffect(() => {
    if (!url) return;
    const controller = new AbortController();
    const { signal } = controller;
    void api<T>(url, { signal })
      .then((value) => {
        if (!signal.aborted) setSnapshot({ key, value });
      })
      .catch((reason) => {
        if (!signal.aborted) setSnapshot({ key, error: String(reason) });
      });
    return () => controller.abort();
  }, [api, key, url]);
  return snapshot.key === key ? snapshot : {};
}

type Activity = {
  kind: string;
  worker?: string;
  pull_request_id?: string;
  source_oid?: string;
  checkpoint?: string;
  data?: {
    coder?: { brief: string };
    tester?: { brief: string };
    role?: string;
    summary?: string;
    changed_files?: string[];
    paths?: string[];
    name?: string;
    call_id?: string;
    args?: { path?: string; content?: string };
    text?: string;
    result?: unknown;
  };
};
function parseActivity(event: RunEvent): Activity {
  try {
    const payload = JSON.parse(event.message);
    if (typeof payload?.kind === "string") return payload;
  } catch {
    /* Older lifecycle events contain plain text. */
  }
  return { kind: event.message };
}
function RunActivity({
  detail,
  data,
  api,
  models,
}: {
  detail: NonNullable<DetailState>;
  data: DataState;
  api: Api;
  models: Resource<{ items: ModelSelection[] }>;
}) {
  const { run, events } = detail;
  const task = data.tasks.find((t) => t.id === run.task_id);
  const base = `/api/v1/runs/${encodeURIComponent(run.id)}`;
  const [tab, setTab] = useState("现场");
  const [follow, setFollow] = useState(true);
  const [selected, setSelected] = useState<number>();
  const [checkpoint, setCheckpoint] = useState("");
  const [filename, setFilename] = useState("plan.md");
  const log = useRef<HTMLDivElement>(null);
  const activity = useMemo(() => events.map((event) => ({ ...event, info: parseActivity(event) })), [events]);
  const worker = activity.findLast((e) => e.info.kind === "agent.assigned")?.info.worker;
  const group = task?.mode === "group";
  const children = useResource<{ items: { role: "coder" | "tester"; state: string }[] }>(
    api,
    group ? `${base}/children` : undefined,
    events.at(-1)?.sequence,
  );
  const attempt = group
    ? activity.slice(
        Math.max(
          0,
          activity.findLastIndex(
            (e) => ["agent.assigned", "agent.queued"].includes(e.info.kind) || e.state === "Rework",
          ),
        ),
      )
    : [];
  const plan = attempt.find((e) => e.info.kind === "group.plan")?.info.data;
  const conflict = attempt.find((e) => e.info.kind === "group.conflict")?.info.data?.paths;
  const published = activity.findLast((e) => e.info.kind === "agent.published")?.info;
  const pr =
    published?.pull_request_id ??
    data.pullRequests.find((p) => p.repository_id === task?.repository_id && p.source_branch === `agent/${run.id}`)?.id;
  const checkpointHead = activity.findLast((e) => e.info.kind === "checkpoint.appended")?.info.checkpoint;
  const history = useResource<{ items: CommitSummary[] }>(
    api,
    tab === "对话 / Checkpoint" ? `${base}/checkpoints/history` : undefined,
    checkpointHead,
  );
  const commit = checkpoint || history.value?.items[0]?.id;
  const replay = useResource<{ files: Record<string, string> }>(
    api,
    commit && tab === "对话 / Checkpoint" ? `${base}/checkpoints/${encodeURIComponent(commit)}` : undefined,
  );
  const diff = useResource<DiffSummary>(
    api,
    pr && tab === "变更" ? `/api/v1/pull-requests/${encodeURIComponent(pr)}/diff` : undefined,
    `${published?.source_oid}:${run.state}`,
  );
  const tools = activity.filter((e) => e.info.kind === "tool.requested");
  const tool = follow ? tools.at(-1) : (tools.find((e) => e.sequence === selected) ?? tools.at(-1));
  const args = tool?.info.data?.args;
  const response =
    tool?.info.data?.call_id &&
    activity.find(
      (e) =>
        e.sequence > tool.sequence &&
        e.info.kind === "tool.result" &&
        e.info.data?.call_id === tool.info.data?.call_id &&
        e.info.data?.name === tool.info.data?.name,
    );
  const output = response && response.info.data?.result;
  const messages = activity.filter((e) => e.info.kind === "message" && typeof e.info.data?.text === "string");
  const timeline = activity.filter((row, i) => row.state !== activity[i - 1]?.state);
  useEffect(() => {
    if (follow && log.current) log.current.scrollTop = log.current.scrollHeight;
  }, [follow, events, tab]);
  const failure =
    tab === "变更" ? diff.error : tab === "对话 / Checkpoint" ? (history.error ?? replay.error) : undefined;
  return (
    <div className="mb-4 grid grid-cols-[228px_minmax(0,1fr)_264px] items-start gap-4 max-[1180px]:grid-cols-[208px_minmax(0,1fr)] max-[820px]:grid-cols-1">
      <section className="j-card">
        <CardHead title="任务 / 时间线" icon="clock" />
        <div className="max-h-[440px] space-y-3 overflow-auto p-4 text-[13px] max-[820px]:max-h-48">
          {task?.description && <p className="whitespace-pre-wrap">{task.description}</p>}
          {group && (
            <div className="space-y-3 border-b border-[var(--line)] pb-3 [overflow-wrap:anywhere]">
              <b>群组计划</b>
              {children.error && <p role="alert">{children.error}</p>}
              {children.value?.items.map((child) => {
                const report = attempt.find((e) => e.info.kind === "child.finished" && e.info.data?.role === child.role)
                  ?.info.data;
                return (
                  <div key={child.role} className="space-y-1">
                    <div className="flex flex-wrap items-center justify-between gap-1">
                      <strong>{child.role}</strong>
                      <Chip value={child.state} />
                    </div>
                    <p>{plan?.[child.role]?.brief ?? "等待任务拆分"}</p>
                    {report && (
                      <p className="j-muted">
                        {report.summary}
                        <br />
                        {report.changed_files?.join(" · ")}
                      </p>
                    )}
                  </div>
                );
              })}
              {conflict?.length && <p className="text-[var(--bad)]">补丁冲突，需人工处理：{conflict.join("、")}</p>}
            </div>
          )}
          {timeline.map((e) => (
            <div key={e.sequence} className="flex flex-wrap items-center justify-between gap-1">
              <Chip value={e.state} />
              <small className="text-[var(--muted)]">{time(e.created_at)}</small>
            </div>
          ))}
        </div>
      </section>
      <section className="j-card overflow-hidden">
        <div className="flex flex-wrap items-center gap-x-1 border-b border-[var(--line)] px-3">
          {["现场", "日志", "变更", "对话 / Checkpoint"].map((label) => (
            <button
              key={label}
              onClick={() => setTab(label)}
              aria-pressed={tab === label}
              className={`border-b-2 px-2 py-3 text-sm font-semibold ${tab === label ? "border-[var(--brand)] text-[var(--brand)]" : "border-transparent text-[var(--muted)]"}`}
            >
              {label}
            </button>
          ))}
          {["现场", "日志"].includes(tab) && (
            <label className="ml-auto flex items-center gap-2 py-2 text-xs">
              <input
                type="checkbox"
                checked={follow}
                onChange={(e) => {
                  setSelected(tool?.sequence);
                  setFollow(e.target.checked);
                }}
              />
              跟随 Agent
            </label>
          )}
        </div>
        {failure && (
          <p role="alert" className="p-4 text-sm text-[var(--bad)]">
            {failure}
          </p>
        )}
        {tab === "现场" &&
          (tools.length ? (
            <div className="grid grid-cols-[155px_minmax(0,1fr)] max-[620px]:grid-cols-1">
              <div className="max-h-80 overflow-auto bg-[var(--bg2)] p-2 max-[620px]:max-h-32">
                {tools.map((t) => (
                  <button
                    key={t.sequence}
                    onClick={() => {
                      setFollow(false);
                      setSelected(t.sequence);
                    }}
                    className={`block w-full rounded-md p-2 text-left text-xs ${t === tool ? "bg-[var(--card)] text-[var(--brand)]" : ""}`}
                  >
                    <b>
                      #{t.sequence} · {group && `${t.info.data?.call_id?.split(":")[0]} · `}
                      {String(t.info.data?.name ?? "工具")}
                    </b>
                    <br />
                    {String(t.info.data?.args?.path ?? "")}
                  </button>
                ))}
              </div>
              <div className="max-h-80 overflow-auto bg-[var(--code)] p-4 text-xs leading-6">
                <b>调用参数</b>
                <pre className="whitespace-pre-wrap">
                  {typeof args?.content === "string" ? args.content : JSON.stringify(args, null, 2)}
                </pre>
                <b>返回结果</b>
                <pre className="whitespace-pre-wrap">
                  {response ? (typeof output === "string" ? output : JSON.stringify(output, null, 2)) : "未收到结果"}
                </pre>
              </div>
            </div>
          ) : (
            <Empty
              title="暂无工具调用"
              detail={run.state === "Created" ? "此 Run 尚未派发。" : "此 Run 尚未记录工具调用。"}
            />
          ))}
        {["现场", "日志"].includes(tab) && (
          <div
            ref={log}
            className={`j-scrollbar overflow-auto bg-[var(--term)] p-4 font-mono text-xs leading-6 text-[var(--term-text)] ${tab === "现场" ? "h-40" : "h-[420px]"}`}
          >
            {activity.map((e) => (
              <div key={e.sequence} className="whitespace-pre-wrap">
                <span className="text-slate-400">
                  #{e.sequence} {time(e.created_at)}{" "}
                </span>
                {e.state} · {tab === "日志" ? e.message : e.info.kind}
              </div>
            ))}
          </div>
        )}
        {tab === "变更" &&
          !failure &&
          (!pr ? (
            <Empty title="尚无关联拉取请求" />
          ) : diff.value ? (
            <pre className="max-h-[500px] overflow-auto bg-[var(--code)] p-4 font-mono text-xs leading-6">
              {diff.value.patch || "当前分支无差异"}
            </pre>
          ) : (
            <Empty title="正在读取差异…" />
          ))}
        {tab === "对话 / Checkpoint" && (
          <div className="space-y-3 p-4 text-sm">
            {messages.map((e) => (
              <p key={e.sequence} className="whitespace-pre-wrap rounded-lg bg-[var(--bg2)] p-3">
                {e.info.data?.text}
              </p>
            ))}
            {history.value?.items.length ? (
              <>
                <select
                  aria-label="选择 Checkpoint"
                  className="j-input"
                  value={commit}
                  onChange={(e) => setCheckpoint(e.target.value)}
                >
                  {history.value.items.map((c) => (
                    <option key={c.id} value={c.id}>
                      {time(c.authored_at)} · {shortId(c.id)} · {c.subject}
                    </option>
                  ))}
                </select>
                {replay.value ? (
                  <>
                    <select
                      className="j-input"
                      aria-label="快照文件"
                      value={filename}
                      onChange={(e) => setFilename(e.target.value)}
                    >
                      {Object.keys(replay.value.files).map((name) => (
                        <option key={name}>{name}</option>
                      ))}
                    </select>
                    <pre className="max-h-96 overflow-auto whitespace-pre-wrap bg-[var(--code)] p-3 text-xs leading-6">
                      {replay.value.files[filename] || "空文件"}
                    </pre>
                  </>
                ) : (
                  !failure && <p>正在读取快照…</p>
                )}
              </>
            ) : (
              !failure && <Empty title={history.value ? "暂无 Checkpoint" : "正在读取历史…"} />
            )}
          </div>
        )}
      </section>
      <section className="j-card max-[1180px]:col-span-full">
        <CardHead title="运行信息" icon="play" />
        <dl className="grid grid-cols-[70px_minmax(0,1fr)] gap-2 p-4 text-[13px]">
          <dt className="j-muted">工作机</dt>
          <dd>{data.servers.find((s) => s.id === worker)?.name ?? String(worker ?? "未分配")}</dd>
          <dt className="j-muted">模型快照</dt>
          <dd>
            {models.value?.items.length
              ? models.value.items.map((m) => (
                  <p key={m.role}>
                    {m.role} · {m.model}
                    <br />
                    <small>{m.harness}</small>
                  </p>
                ))
              : models.value
                ? "未绑定"
                : "—"}
          </dd>
          <dt className="j-muted">返工</dt>
          <dd>
            {run.rework_count} / {task?.max_rework ?? "—"}
          </dd>
          <dt className="j-muted">审校策略</dt>
          <dd>{task?.merge_policy ?? "—"}</dd>
          {published?.source_oid && (
            <>
              <dt className="j-muted">业务提交</dt>
              <dd className="font-mono">{String(published.source_oid)}</dd>
            </>
          )}
          {pr && (
            <>
              <dt className="j-muted">分支</dt>
              <dd className="font-mono">agent/{run.id}</dd>
              <a className="j-btn j-btn-sm col-span-full mt-2" href={`#/pr/${encodeURIComponent(pr)}`}>
                查看关联 PR
              </a>
            </>
          )}
        </dl>
      </section>
    </div>
  );
}

type AutoConfig = { command: string[]; held: boolean };
function AutoMergeSetup({ url, api, onConfirmed }: { url: string; api: Api; onConfirmed: () => void }) {
  const [command, setCommand] = useState("");
  const [held, setHeld] = useState(true);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  async function confirm(e: FormEvent) {
    e.preventDefault();
    if (saving) return;
    const args = command.trim().split(/\r?\n/);
    if (!args[0] || args.length > 64 || args.some((a) => !a.trim())) {
      setError("请输入程序名及参数，每行一项，最多 64 项。 ");
      return;
    }
    if (
      !window.confirm(
        `确认启用自动合并？审校与必需测试通过后无需人工批准。\n命令确认后不可修改：${JSON.stringify(args)}\n${held ? "先挂起，需在 PR 中解除。" : "通过后将自动合并。"}`,
      )
    )
      return;
    setSaving(true);
    setError("");
    try {
      await api(url, { method: "POST", body: JSON.stringify({ command: args, held, confirm: true }) });
      onConfirmed();
    } catch (e) {
      setError(String(e));
    } finally {
      setSaving(false);
    }
  }
  return (
    <form className="mt-4 space-y-3 border-t border-[var(--line)] pt-4 text-sm" onSubmit={confirm}>
      <b>确认自动合并</b>
      <p className="text-xs text-[var(--muted)]">
        配置工作机必需测试。首行填程序名，其余每行一个参数，不经过 Shell。请勿填写密钥。
      </p>
      <textarea
        required
        aria-label="必需测试命令"
        className="j-input min-h-20 py-2 font-mono"
        placeholder={"python3\ntest_health.py"}
        value={command}
        onChange={(e) => setCommand(e.target.value)}
      />
      <label className="flex items-center gap-2">
        <input type="checkbox" checked={held} onChange={(e) => setHeld(e.target.checked)} />
        先挂起，待管理员在 PR 解除后再测试和合并
      </label>
      {error && (
        <p role="alert" className="text-[var(--bad)]">
          {error}
        </p>
      )}
      <button className="j-btn j-btn-sm" disabled={saving || !command.trim()}>
        锁定命令并确认
      </button>
    </form>
  );
}

function RunDetailPage({
  detail,
  data,
  api,
  onTransition,
  onTakeover,
  onReturnTakeover,
}: {
  detail: NonNullable<DetailState>;
  data: DataState;
  api: <T>(endpoint: string, options?: RequestInit) => Promise<T>;
  onTransition: (id: string, state: string) => Promise<void>;
  onTakeover: (id: string) => Promise<void>;
  onReturnTakeover: (id: string) => Promise<void>;
}) {
  const { run, events, jobs, takeover } = detail;
  const [busy, setBusy] = useState(false);
  async function act(action: () => Promise<void>) {
    if (busy) return;
    setBusy(true);
    try {
      await action();
    } finally {
      setBusy(false);
    }
  }
  const models = useResource<{ items: ModelSelection[] }>(api, `/api/v1/runs/${encodeURIComponent(run.id)}/models`);
  const coder = models.value?.items.some((m) => m.role === "coder");
  const task = data.tasks.find((item) => item.id === run.task_id);
  const current = phaseIndex(
    events.findLast((e) => !["Cancelled", "Paused", "NeedsHuman"].includes(e.state))?.state ?? run.state,
  );
  const terminal = ["Succeeded", "RolledBack", "Cancelled"].includes(run.state);
  const takeoverActive = takeover?.status === "active";
  const isAuto = task?.merge_policy === "auto";
  const eligible = run.state === "Created" && task && coder && data.identity?.is_superadmin;
  const dual = models.value?.items.some(
    (m) => m.role === "reviewer" && m.model_id !== models.value?.items.find((c) => c.role === "coder")?.model_id,
  );
  const [configVersion, reloadConfig] = useState(0);
  const autoUrl = `/api/v1/runs/${encodeURIComponent(run.id)}/auto-merge`;
  const config = useResource<{ configuration: AutoConfig | null }>(
    api,
    eligible && isAuto && dual ? autoUrl : undefined,
    configVersion,
  );
  const canDispatch = eligible && (!isAuto || !!config.value?.configuration);
  const canPause =
    !takeoverActive && ["Queued", "Planning", "Working", "Reviewing", "Paused", "Rework"].includes(run.state);
  const canTakeover =
    data.identity &&
    !takeoverActive &&
    ["Queued", "Planning", "Working", "Reviewing", "Rework", "NeedsHuman", "MergeConflict"].includes(run.state);
  const canCancel = !takeoverActive && (canPause || run.state === "Created");
  return (
    <>
      <div className="j-card mb-4 p-4">
        <div className="flex items-start justify-between gap-4 max-[820px]:block">
          <div>
            <div className="mb-2 flex flex-wrap items-center gap-2 text-xs text-[var(--muted)]">
              <span>Run</span>
              <span>/</span>
              <span className="font-mono">run-{shortId(run.id)}</span>
              <Chip value={run.state} pulse={!terminal && !["Created", "Paused", "NeedsHuman"].includes(run.state)} />
              <span className="j-chip">{task?.mode === "group" ? "群组" : "单 Agent"}</span>
            </div>
            <h1 className="text-xl font-bold">{task?.title ?? `Run ${shortId(run.id)}`}</h1>
            <p className="mt-1 text-sm text-[var(--muted)]">
              {task ? `${task.repository_owner}/${task.repository_name}` : "未关联 Task"} · 更新于{" "}
              {time(run.updated_at)}
            </p>
          </div>
          <div className="flex flex-wrap gap-2 max-[820px]:mt-3">
            {canDispatch && (
              <button
                className="j-btn j-btn-sm j-btn-primary"
                disabled={busy}
                onClick={() => act(() => onTransition(run.id, "dispatch"))}
              >
                派发 Agent
              </button>
            )}
            {canPause && (
              <button
                className="j-btn j-btn-sm"
                disabled={busy}
                onClick={() => act(() => onTransition(run.id, run.state === "Paused" ? "Queued" : "Paused"))}
              >
                {run.state === "Paused" ? "恢复" : "暂停"}
              </button>
            )}
            {canTakeover && (
              <button
                className="j-btn j-btn-sm j-btn-warn"
                disabled={busy}
                onClick={() => act(() => onTakeover(run.id))}
              >
                接管
              </button>
            )}
            {takeoverActive && takeover.holder === data.identity?.user.username && (
              <button
                className="j-btn j-btn-sm j-btn-warn"
                disabled={busy}
                onClick={() => act(() => onReturnTakeover(run.id))}
              >
                归还工作区
              </button>
            )}
            {canCancel && (
              <button
                className="j-btn j-btn-sm j-btn-danger"
                disabled={busy}
                onClick={() => act(() => onTransition(run.id, "Cancelled"))}
              >
                取消
              </button>
            )}
          </div>
        </div>
        {detail.refreshError && (
          <p role="alert" className="mt-3 text-sm text-[var(--warn)]">
            刷新失败，显示上次结果，将自动重试：{detail.refreshError}
          </p>
        )}
        {task?.mode === "group" &&
          ["Created", "Queued"].includes(run.state) &&
          !data.servers.some((s) => s.role === "worker" && s.status === "ready" && s.capacity >= 2) && (
            <p className="mt-3 text-sm text-[var(--warn)]">
              群组需要一台并发容量至少为 2 的就绪工作机。派发后将等待可用容量。
            </p>
          )}
        {eligible &&
          isAuto &&
          (!dual ? (
            <p className="mt-3 text-sm text-[var(--warn)]">
              自动合并需要不同的工作和审校模型。请修改仓库绑定后重新创建任务。
            </p>
          ) : config.error ? (
            <p role="alert">
              {config.error}{" "}
              <button className="j-btn j-btn-sm" onClick={() => reloadConfig((v) => v + 1)}>
                重试
              </button>
            </p>
          ) : config.value?.configuration ? (
            <p className="mt-3 break-all text-xs">
              自动合并已确认 · {config.value.configuration.held ? "先挂起" : "自动入队"} · 必需测试{" "}
              {JSON.stringify(config.value.configuration.command)}
            </p>
          ) : config.value ? (
            <AutoMergeSetup api={api} url={autoUrl} onConfirmed={() => reloadConfig((v) => v + 1)} />
          ) : (
            <p>正在读取合并配置…</p>
          ))}
        {models.error && (
          <p className="mt-3 text-sm text-[var(--bad)]" role="alert">
            {models.error}
          </p>
        )}
        {run.state === "Created" && task && !models.error && models.value && !coder && (
          <p className="mt-3 text-sm text-[var(--muted)]">
            此 Run 创建时未绑定工作模型。请在{" "}
            <a
              className="text-[var(--brand)]"
              href={"#/r/" + task.repository_owner + "~" + task.repository_name + "/settings"}
            >
              仓库设置
            </a>{" "}
            中绑定模型后新建任务。
          </p>
        )}
        {canDispatch && !data.servers.some((s) => s.status === "ready" && s.role === "worker") && (
          <p className="mt-3 text-sm text-[var(--warn)]">
            暂无就绪工作机。派发后将排队等待{" "}
            <a href="#/servers" className="underline">
              服务器
            </a>
            。
          </p>
        )}
        {takeoverActive && (
          <p className="mt-3 text-sm text-[var(--warn)]">
            {takeover.holder} 正在接管，租约至 {time(takeover.expires_at)}
          </p>
        )}
        <div className="mt-6 flex items-start overflow-auto">
          {phaseNames.map((phase, index) => (
            <div
              className={`relative flex min-w-[78px] flex-1 flex-col items-center gap-1.5 text-center text-xs font-semibold ${index < current ? "text-[var(--ok)]" : index === current ? "text-[var(--brand)]" : "text-[var(--faint)]"}`}
              key={phase}
            >
              {index > 0 && (
                <span
                  className={`absolute left-[-50%] top-3.5 h-0.5 w-full ${index <= current ? "bg-[var(--ok)]" : "bg-[var(--line)]"}`}
                />
              )}
              <span
                className={`z-[1] grid h-7 w-7 place-items-center rounded-full border-2 bg-[var(--card)] ${index < current ? "border-[var(--ok)] bg-[var(--ok)] text-white" : index === current ? "border-[var(--brand)] shadow-[0_0_0_4px_rgba(47,107,255,.18)]" : "border-[var(--line)]"}`}
              >
                {index < current ? (
                  <Icon name="check" size={14} />
                ) : index === current ? (
                  <i className="j-pulse block h-2 w-2 rounded-full bg-[var(--brand)]" />
                ) : (
                  index + 1
                )}
              </span>
              {phase}
            </div>
          ))}
        </div>
      </div>
      <RunActivity detail={detail} data={data} api={api} models={models} />
      <WorkflowJobs jobs={jobs} api={api} />
    </>
  );
}

function RepositoriesPage({ data, onNewRepo }: { data: DataState; onNewRepo: () => void }) {
  return (
    <>
      <PageHead
        title="仓库"
        description="代码、Issue、Pull Request 和 Agent 运行都围绕仓库组织。"
        action={
          <div className="flex flex-wrap gap-2">
            {data.identity && (
              <a className="j-btn" href="#/imports">
                迁入仓库
              </a>
            )}
            <button className="j-btn j-btn-primary" onClick={onNewRepo}>
              <Icon name="plus" size={16} />
              新建仓库
            </button>
          </div>
        }
      />
      <div className="j-card">
        <CardHead title="Repositories" />
        {data.repositories.length ? (
          data.repositories.map((repo) => (
            <a
              href={`#/r/${encodeURIComponent(`${repo.owner}~${repo.name}`)}`}
              className="flex items-center gap-3 border-b px-[18px] py-3 last:border-0 hover:bg-[var(--bg2)]"
              style={{ borderColor: "var(--line2)" }}
              key={repo.id}
            >
              <span className="grid h-9 w-9 place-items-center rounded-[10px] bg-[var(--brand-soft)] text-[var(--brand)]">
                <Icon name="book" size={18} />
              </span>
              <span className="min-w-0 flex-1">
                <b className="block text-sm">
                  {repo.owner} / {repo.name}
                </b>
                <small className="text-xs text-[var(--muted)]">
                  {repo.visibility} · 默认分支 {repo.default_branch} · 创建于 {time(repo.created_at)}
                </small>
              </span>
              <span className="flex items-center gap-1 text-xs text-[var(--brand)]">
                查看仓库 <Icon name="chevron" size={14} />
              </span>
            </a>
          ))
        ) : (
          <Empty
            title="还没有仓库"
            detail="创建第一个私有仓库，随后即可通过 Git Smart HTTP 推送。"
            action={
              <button className="j-btn j-btn-primary j-btn-sm" onClick={onNewRepo}>
                <Icon name="plus" size={15} />
                新建仓库
              </button>
            }
          />
        )}
      </div>
    </>
  );
}

function RepositoryPage({
  slug,
  data,
  onCreated,
  onNewTask,
  onModal,
  api,
}: {
  slug: string;
  data: DataState;
  onCreated: (pr: PullRequest) => void;
  onNewTask: () => void;
  onModal: (modal: ModalName) => void;
  api: <T>(path: string, init?: RequestInit) => Promise<T>;
}) {
  const [repoSlug, tab = ""] = slug.split("/");
  const [owner, name] = decodeURIComponent(repoSlug).split("~");
  const [filter, setFilter] = useState("");
  const [proposed, setProposed] = useState<string>();
  const repo = data.repositories.find((item) => item.owner === owner && item.name === name);
  if (!repo) return <Empty title="找不到该仓库" action={<a href="#/repos">返回仓库列表</a>} />;
  const tasks = data.tasks.filter((t) => t.repository_id === repo.id);
  const runs = data.runs.filter((r) => tasks.some((t) => t.id === r.task_id));
  const prCount = data.pullRequests.filter((p) => p.repository_id === repo.id).length;
  const tabs: [string, string][] = [
    ["", "代码"],
    ["issues", "Issue"],
    ["pulls", "拉取请求"],
    ["runs", "Run"],
    ["commits", "提交"],
    ["branches", "分支"],
    ["settings", "设置"],
  ];
  return (
    <>
      <div className="mb-2">
        <div className="mb-1 text-xs text-[var(--brand)]">仓库 / {owner}</div>
        <div className="flex flex-wrap items-center gap-2">
          <h1 className="flex items-center gap-2 text-[23px] font-bold">
            <Icon name="book" size={21} />
            {owner}/{name}
          </h1>
          <span className="j-chip">{repo?.visibility ?? "private"}</span>
          <span className="ml-auto flex gap-2">
            <button className="j-btn j-btn-sm" onClick={() => onModal("clone")}>
              <Icon name="branch" size={15} />
              克隆
            </button>
            <button className="j-btn j-btn-sm j-btn-primary" onClick={onNewTask}>
              <Icon name="sparkle" size={15} />
              新建 Task
            </button>
          </span>
        </div>
      </div>
      <nav className="mb-[18px] flex gap-1 overflow-auto border-b" style={{ borderColor: "var(--line)" }}>
        {tabs.map(([href, label]) => (
          <a
            href={`#/r/${encodeURIComponent(`${owner}~${name}`)}${href ? `/${href}` : ""}`}
            key={href}
            className={`whitespace-nowrap px-3.5 py-2.5 text-[13px] font-semibold ${tab === href ? "border-b-2 text-[var(--brand)]" : "text-[var(--muted)]"}`}
            style={tab === href ? { borderColor: "var(--brand)" } : undefined}
          >
            {label}
            {href === "pulls" && prCount ? ` ${prCount}` : ""}
          </a>
        ))}
      </nav>
      {tab === "pulls" ? (
        <>
          <div className="mb-3 flex justify-end">
            <button className="j-btn j-btn-primary j-btn-sm" onClick={() => setProposed("")}>
              新建拉取请求
            </button>
          </div>
          <PullRequestList data={data} owner={owner} name={name} />
        </>
      ) : tab === "runs" ? (
        <RunsPage data={{ ...data, tasks, runs }} onNewTask={onNewTask} filter={filter} setFilter={setFilter} />
      ) : tab === "settings" ? (
        <RepoSettings repo={repo} data={data} api={api} />
      ) : tab === "issues" ? (
        <IssuesPage api={api} owner={owner} name={name} />
      ) : tab === "commits" ? (
        <RepositoryCommits api={api} owner={owner} name={name} defaultBranch={repo.default_branch} />
      ) : tab === "branches" ? (
        <RepositoryBranches api={api} owner={owner} name={name} />
      ) : (
        <RepoCode
          repo={repo}
          data={{ ...data, tasks, runs }}
          api={api}
          owner={owner}
          name={name}
          propose={setProposed}
        />
      )}
      {proposed !== undefined && (
        <NewPullRequest
          api={api}
          repo={repo}
          initial={proposed}
          onCreated={onCreated}
          onClose={() => setProposed(undefined)}
        />
      )}
    </>
  );
}

function NewPullRequest({
  api,
  repo,
  initial,
  onCreated,
  onClose,
}: {
  api: Api;
  repo: Repository;
  initial: string;
  onCreated: (pr: PullRequest) => void;
  onClose: () => void;
}) {
  const branches = useResource<{ items: BranchSummary[] }>(
    api,
    `/api/v1/repositories/${repo.owner}/${repo.name}/branches`,
  );
  const choices = branches.value?.items.filter((b) => !b.name.startsWith("agent/")) ?? [];
  const [source, setSource] = useState(initial);
  const [target, setTarget] = useState(repo.default_branch);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const valid = source !== target && [source, target].every((ref) => choices.some((b) => b.name === ref));
  async function create(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!valid || busy) return;
    const fields = new FormData(event.currentTarget);
    setBusy(true);
    setError("");
    try {
      const pr = await api<PullRequest>("/api/v1/pull-requests", {
        method: "POST",
        body: JSON.stringify({
          owner: repo.owner,
          repository: repo.name,
          source_branch: source,
          target_branch: target,
          title: String(fields.get("title")).trim(),
          body: fields.get("body"),
        }),
      });
      onCreated(pr);
    } catch (e) {
      setError(String(e));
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
        aria-label="新建拉取请求"
        className="j-card max-h-[92dvh] w-full max-w-[600px] space-y-4 overflow-auto p-5"
        onSubmit={create}
        onKeyDown={(e) => {
          if (e.key === "Escape" && !busy) onClose();
        }}
      >
        <h2 className="text-[17px] font-bold">
          新建拉取请求 · {repo.owner}/{repo.name}
        </h2>
        {branches.error || error ? (
          <p className="text-sm text-[var(--bad)]" role="alert">
            {branches.error || error}
          </p>
        ) : null}
        {!branches.value ? (
          !branches.error && <p>正在读取分支…</p>
        ) : choices.length < 2 ? (
          <p>需要两个不同的非 Agent 分支。可先在代码页编辑并提交到新分支。</p>
        ) : (
          <>
            <div className="grid grid-cols-2 gap-3 max-[620px]:grid-cols-1">
              <Field label="源分支">
                <select className="j-input" required value={source} onChange={(e) => setSource(e.target.value)}>
                  <option value="">选择分支</option>
                  {options}
                </select>
              </Field>
              <Field label="目标分支">
                <select className="j-input" required value={target} onChange={(e) => setTarget(e.target.value)}>
                  <option value="">选择分支</option>
                  {options}
                </select>
              </Field>
            </div>
            {source === target && <p className="text-sm text-[var(--warn)]">请选择不同的源分支和目标分支。</p>}
            <Field label="标题">
              <input className="j-input" required autoFocus name="title" maxLength={200} />
            </Field>
            <Field label="描述">
              <textarea className="j-input min-h-24 py-2" name="body" />
            </Field>
          </>
        )}
        <div className="flex justify-end gap-2">
          <button className="j-btn" disabled={busy} type="button" onClick={onClose}>
            取消
          </button>
          <button className="j-btn j-btn-primary" type="submit" disabled={!valid || busy}>
            创建
          </button>
        </div>
      </form>
    </div>
  );
}

function RepoCode({
  propose,
  repo,
  data,
  api,
  owner,
  name,
}: {
  repo?: Repository;
  propose: (branch: string) => void;
  data: DataState;
  api: <T>(path: string, init?: RequestInit) => Promise<T>;
  owner: string;
  name: string;
}) {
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
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [commitError, setCommitError] = useState("");
  const [error, setError] = useState("");
  const [committed, setCommitted] = useState("");
  const [reload, refresh] = useState(0);
  const pendingFile = useRef<AbortController | null>(null);
  const repositoryUrl = "/api/v1/repositories/" + encodeURIComponent(owner) + "/" + encodeURIComponent(name);
  const protectedRef = refName === defaultRef || refName === "main" || refName.startsWith("agent/");
  const author = data.identity?.user.username ?? "api";
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    setLoading(true);
    setError("");
    setEntries([]);
    setHead("");
    void (async () => {
      const { items } = await api<{ items: BranchSummary[] }>(repositoryUrl + "/branches", { signal });
      if (signal.aborted) return;
      setBranchItems(items);
      const branch = items.find((b) => b.name === refName);
      if (!branch) {
        if (items.length) {
          setRefName(items[0].name);
          setCurrentPath("");
        }
        return;
      }
      const tree = await api<{ items: TreeEntry[] }>(
        repositoryUrl + "/tree?" + new URLSearchParams({ ref_name: branch.object_id, path: currentPath }),
        { signal },
      );
      if (!signal.aborted) {
        setEntries(tree.items);
        setHead(branch.object_id);
      }
    })()
      .catch((e) => {
        if (!signal.aborted) setError(String(e));
      })
      .finally(() => {
        if (!signal.aborted) setLoading(false);
      });
    return () => {
      controller.abort();
      pendingFile.current?.abort();
    };
  }, [api, repositoryUrl, refName, currentPath, reload]);
  const discard = () => !busy && (!editing || draft === file?.content || window.confirm("放弃未提交的修改？"));
  function goToPath(path: string) {
    if (!discard()) return false;
    pendingFile.current?.abort();
    setCurrentPath(path);
    setFile(null);
    setEditing(false);
    setCommitError("");
    setMessage("");
    setCommitted("");
    setError("");
    return true;
  }
  async function open(entry: TreeEntry) {
    const path = currentPath ? currentPath + "/" + entry.name : entry.name;
    if (entry.kind === "tree") {
      goToPath(path);
      return;
    }
    if (!goToPath(currentPath)) return;
    const controller = new AbortController();
    pendingFile.current = controller;
    try {
      const { content } = await api<{ content: string }>(
        repositoryUrl + "/blob?" + new URLSearchParams({ ref_name: head, path }),
        { signal: controller.signal },
      );
      if (!controller.signal.aborted) {
        setFile({ path, content });
        setDraft(content);
      }
    } catch (e) {
      if (!controller.signal.aborted) setError(String(e));
    }
  }
  async function save() {
    if (!file || !head || !message.trim() || busy) return;
    setBusy(true);
    setCommitError("");
    try {
      let branch = refName;
      if (protectedRef) {
        const created = await api<BranchSummary>(repositoryUrl + "/branches", {
          method: "POST",
          body: JSON.stringify({ name: "web/" + author + "-" + Date.now(), from_branch: refName }),
        });
        if (created.object_id !== head) throw Error("原分支已更新，请保留草稿并重新加载后核对内容。");
        branch = created.name;
        setBranchItems((current) => current.concat(created));
      }
      const result = await api<{ commit_id: string }>(repositoryUrl + "/commit", {
        method: "POST",
        body: JSON.stringify({
          branch,
          expected_head: head,
          message,
          author,
          author_email: author + "@users.noreply.jewel",
          changes: [{ path: file.path, content: draft }],
        }),
      });
      setRefName(branch);
      setHead(result.commit_id);
      setFile({ path: file.path, content: draft });
      setMessage("");
      setEditing(false);
      setCommitted(result.commit_id);
    } catch (e) {
      setCommitError(String(e));
    } finally {
      setBusy(false);
    }
  }
  const parts = currentPath ? currentPath.split("/") : [];
  return (
    <div className="grid grid-cols-[minmax(0,1fr)_320px] gap-4 max-[820px]:block">
      <div>
        <div className="mb-3 flex flex-wrap items-center gap-3">
          <select
            className="j-input max-w-[220px]"
            value={refName}
            disabled={busy}
            aria-label="当前分支"
            onChange={(event) => {
              if (goToPath("")) setRefName(event.target.value);
            }}
          >
            <option value={defaultRef}>{defaultRef}</option>
            {branchItems
              .filter((branch) => branch.name !== defaultRef)
              .map((branch) => (
                <option value={branch.name} key={branch.name}>
                  {branch.name}
                </option>
              ))}
          </select>
          {head && <span className="font-mono text-xs text-[var(--muted)]">{shortId(head)}</span>}
          {head && !protectedRef && !editing && (
            <button className="j-btn j-btn-primary j-btn-sm" onClick={() => propose(refName)}>
              新建拉取请求
            </button>
          )}
          <button
            className="j-btn j-btn-sm"
            disabled={loading || busy}
            onClick={() => {
              if (goToPath(currentPath)) refresh((n) => n + 1);
            }}
          >
            刷新
          </button>
        </div>
        <div className="mb-3 flex flex-wrap items-center gap-1 text-xs text-[var(--muted)]">
          <button className="font-semibold text-[var(--brand)]" onClick={() => goToPath("")}>
            {owner}/{name}
          </button>
          {parts.map((part, index) => {
            const path = parts.slice(0, index + 1).join("/");
            return (
              <span key={path}>
                {" "}
                /{" "}
                <button className="font-semibold text-[var(--brand)]" onClick={() => goToPath(path)}>
                  {part}
                </button>
              </span>
            );
          })}
        </div>
        <div className="j-card mb-4 overflow-hidden">
          {error && <p className="px-[18px] py-3 text-sm text-[var(--bad)]">{error}</p>}
          {loading ? (
            <Empty title="正在读取文件树…" />
          ) : entries.length ? (
            entries.map((entry) => (
              <button
                className="flex w-full items-center gap-3 border-b px-[18px] py-3 text-left last:border-0 hover:bg-[var(--bg2)]"
                style={{ borderColor: "var(--line2)" }}
                key={entry.name}
                onClick={() => open(entry)}
              >
                <Icon name={entry.kind === "tree" ? "folder" : "file"} size={16} />
                <span className="font-semibold text-[var(--brand)]">{entry.name}</span>
                <span className="ml-auto text-xs text-[var(--muted)]">{entry.kind === "tree" ? "目录" : "查看"}</span>
              </button>
            ))
          ) : (
            <Empty
              title={error ? "无法读取文件树" : head ? "目录为空" : "仓库还没有提交"}
              detail={!head && !error ? "使用上方克隆地址，通过 Git 推送第一个提交。" : undefined}
            />
          )}
        </div>
        {file && (
          <div className="j-card mb-4 overflow-hidden">
            <div className="j-card-head">
              <h2 className="text-sm font-semibold">{file.path}</h2>
              <button
                className="j-btn j-btn-sm"
                disabled={busy || loading}
                onClick={() => {
                  if (!discard()) return;
                  setDraft(file.content);
                  setMessage("");
                  setCommitError("");
                  setEditing(!editing);
                }}
              >
                {editing ? "取消" : "编辑"}
              </button>
            </div>
            {commitError && <p className="px-[18px] py-2 text-sm text-[var(--bad)]">{commitError}</p>}
            {!editing && committed && (
              <p role="status" className="px-4 py-2 text-sm text-[var(--ok)]">
                已提交 {shortId(committed)} 至 {refName}
              </p>
            )}
            {editing ? (
              <>
                <textarea
                  className="min-h-[320px] w-full resize-y bg-[var(--code)] p-[18px] font-mono text-xs leading-6 outline-none"
                  value={draft}
                  disabled={busy}
                  aria-label="编辑文件内容"
                  onChange={(event) => setDraft(event.target.value)}
                />
                <div className="space-y-2 border-t p-[18px]" style={{ borderColor: "var(--line2)" }}>
                  <input
                    className="j-input"
                    placeholder="提交信息"
                    value={message}
                    onChange={(event) => setMessage(event.target.value)}
                  />
                  <button
                    className="j-btn j-btn-primary j-btn-sm"
                    disabled={!message.trim() || !head || busy || draft === file.content}
                    onClick={() => void save()}
                  >
                    {busy ? "提交中…" : protectedRef ? "创建分支并提交" : "提交到当前分支"}
                  </button>
                </div>
              </>
            ) : (
              <pre className="max-h-[480px] overflow-auto whitespace-pre-wrap bg-[var(--code)] p-[18px] font-mono text-xs leading-6">
                {file.content}
              </pre>
            )}
          </div>
        )}
      </div>
      <div className="flex flex-col gap-4">
        <div className="j-card">
          <CardHead title="关于" />
          <div className="space-y-3 p-[18px] text-sm">
            <p>
              {repo?.visibility ?? "private"} · 默认分支 <b>{repo?.default_branch ?? "main"}</b>
            </p>
            <p className="text-xs text-[var(--muted)]">
              {branchItems.length} 个分支 · 创建于 {time(repo?.created_at)}
            </p>
          </div>
        </div>
        <div className="j-card">
          <CardHead title="Agent" />
          <dl className="grid grid-cols-[1fr_auto] gap-2 px-[18px] py-4 text-[13px]">
            <dt className="text-[var(--muted)]">Run 总数</dt>
            <dd className="m-0 font-semibold">
              {
                data.runs.filter((run) =>
                  data.tasks.some((task) => task.id === run.task_id && task.repository_name === repo?.name),
                ).length
              }
            </dd>
          </dl>
        </div>
      </div>
    </div>
  );
}

function RepositoryCommits({
  api,
  owner,
  name,
  defaultBranch,
}: {
  defaultBranch: string;
  api: <T>(path: string, init?: RequestInit) => Promise<T>;
  owner: string;
  name: string;
}) {
  const [refName, setRefName] = useState(defaultBranch);
  const [branches, setBranches] = useState<BranchSummary[]>([]);
  const [items, setItems] = useState<CommitSummary[]>([]);
  const [error, setError] = useState<string | null>(null);
  const base = `/api/v1/repositories/${encodeURIComponent(owner)}/${encodeURIComponent(name)}`;
  useEffect(() => {
    void api<{ items: BranchSummary[] }>(`${base}/branches`)
      .then((result) => {
        setBranches(result.items);
        if (result.items[0] && !result.items.some((b) => b.name === defaultBranch)) setRefName(result.items[0].name);
      })
      .catch((reason) => setError(String(reason)));
  }, [api, base, defaultBranch]);
  useEffect(() => {
    if (!branches.length) return;
    const controller = new AbortController();
    setError(null);
    setItems([]);
    void api<{ items: CommitSummary[] }>(`${base}/commits?ref_name=${encodeURIComponent(refName)}`, {
      signal: controller.signal,
    })
      .then((result) => {
        if (!controller.signal.aborted) setItems(result.items);
      })
      .catch((reason) => {
        if (controller.signal.aborted) return;
        setItems([]);
        setError(String(reason));
      });
    return () => controller.abort();
  }, [api, base, refName, branches]);
  return (
    <>
      <div className="mb-3 flex items-center gap-3">
        <select className="j-input max-w-[220px]" value={refName} onChange={(event) => setRefName(event.target.value)}>
          {branches.length ? (
            branches.map((branch) => <option key={branch.name}>{branch.name}</option>)
          ) : (
            <option>{defaultBranch}</option>
          )}
        </select>
        <span className="text-xs text-[var(--muted)]">按分支读取真实提交历史</span>
      </div>
      <div className="j-card">
        {error && <p className="px-[18px] py-3 text-sm text-[var(--bad)]">{error}</p>}
        {items.length ? (
          items.map((item) => (
            <div
              className="border-b px-[18px] py-3 last:border-0"
              style={{ borderColor: "var(--line2)" }}
              key={item.id}
            >
              <b className="block text-sm">{item.subject}</b>
              <small className="font-mono text-xs text-[var(--muted)]">
                {item.id.slice(0, 12)} · {item.author_name} &lt;
                {item.author_email}&gt; · {time(item.authored_at)}
              </small>
            </div>
          ))
        ) : (
          <Empty title="暂无提交" detail="推送提交后，历史会显示在这里。" />
        )}
      </div>
    </>
  );
}
function RepositoryBranches({
  api,
  owner,
  name,
}: {
  api: <T>(path: string, init?: RequestInit) => Promise<T>;
  owner: string;
  name: string;
}) {
  const [items, setItems] = useState<BranchSummary[]>([]);
  const [error, setError] = useState("");
  useEffect(() => {
    void api<{ items: BranchSummary[] }>(
      `/api/v1/repositories/${encodeURIComponent(owner)}/${encodeURIComponent(name)}/branches`,
    )
      .then((result) => setItems(result.items))
      .catch((reason) => setError(String(reason)));
  }, [api, owner, name]);
  if (error) return <Empty title="无法读取分支" detail={error} />;
  return (
    <div className="j-card">
      {items.length ? (
        items.map((item) => (
          <div
            className="flex items-center gap-3 border-b px-[18px] py-3 last:border-0"
            style={{ borderColor: "var(--line2)" }}
            key={item.name}
          >
            <Icon name="branch" size={16} />
            <b className="flex-1">{item.name}</b>
            <span className="font-mono text-xs text-[var(--muted)]">{item.object_id.slice(0, 12)}</span>
          </div>
        ))
      ) : (
        <Empty title="暂无分支" detail="推送提交后，分支会显示在这里。" />
      )}
    </div>
  );
}

function PullRequestList({ data, owner, name }: { data: DataState; owner: string; name: string }) {
  const items = data.pullRequests.filter((pr) => pr.repository_owner === owner && pr.repository_name === name);
  return (
    <div className="j-card">
      {items.length ? (
        items.map((pr) => (
          <a
            href={`#/pr/${encodeURIComponent(pr.id)}`}
            className="flex items-center gap-3 border-b px-[18px] py-3 last:border-0 hover:bg-[var(--bg2)]"
            style={{ borderColor: "var(--line2)" }}
            key={pr.id}
          >
            <IconBox kind={statusKind(pr.state)}>
              <Icon name="pr" size={18} />
            </IconBox>
            <span className="min-w-0 flex-1">
              <b className="block truncate">
                {pr.original_number && `#${pr.original_number} · `}
                {pr.title}
              </b>
              {pr.source_provider && <small className="block text-[var(--muted)]">{attribution(pr)}</small>}
              <small className="text-xs text-[var(--muted)]">
                {pr.source_branch} → {pr.target_branch} · {time(pr.updated_at)}
              </small>
            </span>
            <Chip value={pr.state} />
          </a>
        ))
      ) : (
        <Empty title="暂无 Pull Request" detail="Agent 完成 Task 后，可以在这里查看变更和审校意见。" />
      )}
    </div>
  );
}
function IssuesPage({
  api,
  owner,
  name,
}: {
  api: <T>(path: string, init?: RequestInit) => Promise<T>;
  owner: string;
  name: string;
}) {
  const [items, setItems] = useState<Issue[]>([]);
  const [selected, setSelected] = useState<Issue | null>(null);
  const [comments, setComments] = useState<IssueComment[]>([]);
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [comment, setComment] = useState("");
  const [open, setOpen] = useState(false);
  const [editing, setEditing] = useState(false);
  const [draftTitle, setDraftTitle] = useState("");
  const [draftBody, setDraftBody] = useState("");
  const commentsVersion = useRef(0);
  const [error, setError] = useState<string | null>(null);
  const base = `/api/v1/repositories/${encodeURIComponent(owner)}/${encodeURIComponent(name)}/issues`;
  const load = useCallback(() => {
    setError(null);
    void api<{ items: Issue[] }>(base)
      .then((result) => setItems(result.items))
      .catch((reason) => setError(String(reason)));
  }, [api, base]);
  const loadComments = useCallback(
    (issue: Issue) => {
      const version = ++commentsVersion.current;
      setComments([]);
      setComment("");
      setEditing(false);
      setSelected(issue);
      setTitle(issue.title);
      setBody(issue.body);
      void api<{ items: IssueComment[] }>(`/api/v1/issues/${encodeURIComponent(issue.id)}/comments`)
        .then((result) => {
          if (version === commentsVersion.current) setComments(result.items);
        })
        .catch((reason) => {
          if (version === commentsVersion.current) setError(String(reason));
        });
    },
    [api],
  );
  useEffect(() => {
    load();
  }, [load]);
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    try {
      const issued = await api<Issue>(base, {
        method: "POST",
        body: JSON.stringify({ title: draftTitle, body: draftBody }),
      });
      setDraftTitle("");
      setDraftBody("");
      loadComments(issued);
      setOpen(false);
      load();
    } catch (reason) {
      setError(String(reason));
    }
  };
  const saveIssue = async () => {
    if (!selected) return;
    try {
      const updated = await api<Issue>(`/api/v1/issues/${encodeURIComponent(selected.id)}`, {
        method: "PATCH",
        body: JSON.stringify({ title, body, state: selected.state }),
      });
      setSelected(updated);
      setEditing(false);
      load();
    } catch (reason) {
      setError(String(reason));
    }
  };
  const toggleState = async () => {
    if (!selected) return;
    try {
      const updated = await api<Issue>(`/api/v1/issues/${encodeURIComponent(selected.id)}`, {
        method: "PATCH",
        body: JSON.stringify({
          title: selected.title,
          body: selected.body,
          state: selected.state === "open" ? "closed" : "open",
        }),
      });
      setSelected(updated);
      load();
    } catch (reason) {
      setError(String(reason));
    }
  };
  const submitComment = async (event: FormEvent) => {
    event.preventDefault();
    if (!selected || !comment.trim()) return;
    try {
      await api<IssueComment>(`/api/v1/issues/${encodeURIComponent(selected.id)}/comments`, {
        method: "POST",
        body: JSON.stringify({ body: comment }),
      });
      setComment("");
      loadComments(selected);
    } catch (reason) {
      setError(String(reason));
    }
  };
  return (
    <>
      <div className="mb-3 flex items-center justify-between gap-3">
        <div className="text-sm text-[var(--muted)]">持久化 Issue · {items.length} 条</div>
        <button
          className="j-btn j-btn-primary j-btn-sm"
          onClick={() => {
            setError(null);
            setOpen(true);
          }}
        >
          <Icon name="plus" size={15} />
          新建 Issue
        </button>
      </div>
      <div className="grid grid-cols-[minmax(0,1fr)_minmax(320px,0.9fr)] gap-4 max-[900px]:grid-cols-1">
        <div className="j-card overflow-hidden">
          {error && <p className="px-[18px] py-3 text-sm text-[var(--bad)]">{error}</p>}
          {items.length ? (
            items.map((issue) => (
              <button
                className={`block w-full border-b px-[18px] py-4 text-left last:border-0 hover:bg-[var(--bg2)] ${selected?.id === issue.id ? "bg-[var(--brand-soft)]" : ""}`}
                style={{ borderColor: "var(--line2)" }}
                key={issue.id}
                onClick={() => loadComments(issue)}
              >
                <div className="flex items-center gap-2">
                  <Chip value={issue.state} />
                  <b className="min-w-0 break-words">
                    {issue.original_number && `#${issue.original_number} · `}
                    {issue.title}
                  </b>
                  <span className="ml-auto text-xs text-[var(--muted)]">{time(issue.created_at)}</span>
                </div>
                <p className="mt-2 line-clamp-2 text-sm text-[var(--muted)]">{issue.body || "无描述"}</p>
                <small className="mt-2 block text-xs text-[var(--faint)]">由 {attribution(issue)} 创建</small>
              </button>
            ))
          ) : (
            <Empty title="暂无 Issue" detail="记录问题、需求或与 Agent 任务相关的上下文。" />
          )}
        </div>
        {selected && (
          <div className="j-card overflow-hidden">
            <div
              className="flex items-center justify-between border-b px-[18px] py-4"
              style={{ borderColor: "var(--line2)" }}
            >
              <div>
                <Chip value={selected.state} />
                <small className="ml-2 text-xs text-[var(--muted)]">{time(selected.updated_at)}</small>
              </div>
              {selected.source_provider ? (
                <a className="j-btn j-btn-sm" href={selected.source_url} target="_blank" rel="noreferrer">
                  查看原文
                </a>
              ) : (
                <div className="flex gap-2">
                  <button className="j-btn j-btn-sm" onClick={() => setEditing((value) => !value)}>
                    {editing ? "取消编辑" : "编辑"}
                  </button>
                  <button className="j-btn j-btn-sm" onClick={toggleState}>
                    {selected.state === "open" ? "关闭 Issue" : "重新打开"}
                  </button>
                </div>
              )}
            </div>
            <div className="space-y-3 p-[18px]">
              <h2 className="text-lg font-bold">
                {editing ? (
                  <input className="j-input" value={title} onChange={(event) => setTitle(event.target.value)} />
                ) : (
                  selected.title
                )}
              </h2>
              {editing ? (
                <textarea
                  className="j-input min-h-28 py-2"
                  value={body}
                  onChange={(event) => setBody(event.target.value)}
                />
              ) : (
                <p className="whitespace-pre-wrap text-sm text-[var(--muted)]">{selected.body || "无描述"}</p>
              )}
              {editing && (
                <button className="j-btn j-btn-primary j-btn-sm" onClick={saveIssue}>
                  保存修改
                </button>
              )}
              <div className="border-t pt-3" style={{ borderColor: "var(--line2)" }}>
                <h3 className="text-sm font-semibold">评论 · {comments.length}</h3>
                {comments.map((item) => (
                  <div className="mt-2 rounded-lg bg-[var(--bg2)] p-3 text-sm" key={item.id}>
                    <b>{attribution(item)}</b>
                    <small className="ml-2 text-xs text-[var(--muted)]">{time(item.created_at)}</small>
                    <p className="mt-1 whitespace-pre-wrap text-[var(--muted)]">{item.body}</p>
                  </div>
                ))}
                <form className="mt-3 flex gap-2" onSubmit={submitComment}>
                  <input
                    className="j-input"
                    value={comment}
                    onChange={(event) => setComment(event.target.value)}
                    placeholder="写一条评论"
                  />
                  <button className="j-btn j-btn-sm" type="submit">
                    发送
                  </button>
                </form>
              </div>
            </div>
          </div>
        )}
      </div>
      {open && (
        <div className="fixed inset-0 z-[100] flex items-center justify-center bg-slate-950/50 p-5 backdrop-blur-sm">
          <form
            role="dialog"
            aria-label="新建 Issue"
            className="j-card max-h-[90dvh] w-full max-w-[560px] overflow-auto"
            onSubmit={submit}
            onKeyDown={(e) => {
              if (e.key === "Escape") setOpen(false);
            }}
          >
            <div
              className="flex items-center justify-between border-b px-6 py-[18px]"
              style={{ borderColor: "var(--line2)" }}
            >
              <h2 className="text-[17px] font-bold">新建 Issue</h2>
              <button type="button" className="text-xl text-[var(--muted)]" onClick={() => setOpen(false)}>
                ×
              </button>
            </div>
            <div className="space-y-4 p-6">
              {error && (
                <p role="alert" className="text-sm text-[var(--bad)]">
                  {error}
                </p>
              )}
              <Field label="标题">
                <input
                  className="j-input"
                  required
                  value={draftTitle}
                  onChange={(event) => setDraftTitle(event.target.value)}
                  autoFocus
                />
              </Field>
              <Field label="描述">
                <textarea
                  className="j-input min-h-32 py-2"
                  value={draftBody}
                  onChange={(event) => setDraftBody(event.target.value)}
                />
              </Field>
            </div>
            <div className="flex justify-end gap-2 border-t px-6 py-3.5" style={{ borderColor: "var(--line2)" }}>
              <button type="button" className="j-btn" onClick={() => setOpen(false)}>
                取消
              </button>
              <button className="j-btn j-btn-primary" type="submit">
                创建
              </button>
            </div>
          </form>
        </div>
      )}
    </>
  );
}
function RepoSettings({ repo, data, api }: { repo: Repository; data: DataState; api: Api }) {
  const endpoint = `/api/v1/repositories/${repo.owner}/${repo.name}/models`;
  const [coder, setCoder] = useState("");
  const [reviewer, setReviewer] = useState("");
  const [busy, setBusy] = useState(true);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useState("");
  const scopes = ["instance", `repository:${repo.owner}/${repo.name}`];
  if (data.organizations.some((o) => o.slug === repo.owner)) scopes.push(`organization:${repo.owner}`);
  const eligible = data.models.filter(
    (m) => scopes.includes(m.scope) && ["openai_compatible", "anthropic"].includes(m.protocol),
  );
  useEffect(() => {
    const controller = new AbortController();
    void api<{ items: ModelSelection[] }>(endpoint, { signal: controller.signal })
      .then(({ items }) => {
        setCoder(items.find((m) => m.role === "coder")?.model_id ?? "");
        setReviewer(items.find((m) => m.role === "reviewer")?.model_id ?? "");
      })
      .catch((e) => {
        if (!controller.signal.aborted) setError(String(e));
      })
      .finally(() => {
        if (!controller.signal.aborted) setBusy(false);
      });
    return () => controller.abort();
  }, [api, endpoint]);
  async function save(e: FormEvent) {
    e.preventDefault();
    setBusy(true);
    setError("");
    setSaved(false);
    try {
      await api(endpoint, { method: "PUT", body: JSON.stringify({ coder, reviewer: reviewer || null }) });
      setSaved(true);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }
  const options = eligible.map((m) => (
    <option value={m.id} key={m.id}>
      {m.name} · {m.model} · {m.harness}
    </option>
  ));
  return (
    <div className="grid grid-cols-[minmax(240px,1fr)_2fr] gap-4 items-start max-[820px]:grid-cols-1">
      <div className="j-card">
        <CardHead title="仓库设置" />
        <div className="space-y-5 p-[18px]">
          <div>
            <h3 className="font-semibold">默认分支</h3>
            <p className="mt-1 text-sm text-[var(--muted)]">
              当前仓库默认分支为 <b>{repo?.default_branch ?? "main"}</b>。
            </p>
          </div>
          <div>
            <h3 className="font-semibold">合并策略</h3>
            <p className="mt-1 text-sm text-[var(--muted)]">
              默认要求人工批准。自动合并需管理员为每个 Run 确认必需测试。
            </p>
          </div>
        </div>
      </div>
      <form className="j-card" onSubmit={save} onChange={() => setSaved(false)}>
        <CardHead title="Agent 模型" icon="cpu" link="管理模型" href="#/models" />
        <div className="space-y-4 p-5 text-sm">
          <p className="text-[var(--muted)]">绑定仅用于新建的 Run。已有 Run 保留创建时的模型和 Harness。</p>
          {error && (
            <p role="alert" className="text-[var(--bad)]">
              {error}
            </p>
          )}
          {!eligible.length ? (
            <Empty
              title="没有可用的模型"
              action={
                <a className="j-btn" href="#/models">
                  前往添加模型
                </a>
              }
            />
          ) : (
            <>
              <Field label="工作 Agent">
                <select
                  required
                  disabled={busy}
                  className="j-input"
                  value={coder}
                  onChange={(e) => setCoder(e.target.value)}
                >
                  <option value="">选择模型</option>
                  {options}
                </select>
              </Field>
              <Field label="独立审校 Agent">
                <select
                  disabled={busy}
                  className="j-input"
                  value={reviewer}
                  onChange={(e) => setReviewer(e.target.value)}
                >
                  <option value="">仅人工审校</option>
                  {options}
                </select>
              </Field>
              {data.identity?.is_superadmin ? (
                <button disabled={!coder || busy} className="j-btn j-btn-primary">
                  保存绑定
                </button>
              ) : (
                <p>需要超级管理员登录后保存。</p>
              )}
              {saved && (
                <span role="status" className="ml-3 text-[var(--ok)]">
                  绑定已保存
                </span>
              )}
            </>
          )}
        </div>
      </form>
    </div>
  );
}

function PullRequestPage({
  detail,
  admin,
  reload,
  onReview,
  onMerge,
  api,
}: {
  detail: PrDetailState;
  admin: boolean;
  reload: (id: string) => Promise<void>;
  onReview: (id: string, decision: string, body: string, revision: DiffSummary) => Promise<void>;
  onMerge: (id: string) => Promise<void>;
  api: <T>(path: string, init?: RequestInit) => Promise<T>;
}) {
  const [diff, setDiff] = useState<DiffSummary | null>(null);
  const [diffError, setDiffError] = useState<string | null>(null);
  const pullRequestId = detail?.pullRequest.source_provider ? undefined : detail?.pullRequest.id;
  const [busy, setBusy] = useState(false);
  const [revision, refresh] = useState(0);
  const [comment, setComment] = useState("");
  const pool = detail?.pool;
  const auto = !!pool?.run_id;
  const candidate = pool?.candidate;
  const open = detail?.pullRequest.state === "open";
  useEffect(() => {
    if (!auto || !open || !pullRequestId || busy) return;
    const timer = window.setInterval(() => {
      if (!document.hidden) void reload(pullRequestId);
    }, 5000);
    return () => window.clearInterval(timer);
  }, [auto, open, pullRequestId, busy, reload]);
  useEffect(() => {
    const controller = new AbortController();
    setDiff(null);
    setDiffError(null);
    if (pullRequestId)
      void api<DiffSummary>(`/api/v1/pull-requests/${encodeURIComponent(pullRequestId)}/diff`, {
        signal: controller.signal,
      })
        .then((value) => {
          if (!controller.signal.aborted) setDiff(value);
        })
        .catch((reason) => {
          if (!controller.signal.aborted) setDiffError(String(reason));
        });
    return () => controller.abort();
  }, [api, pullRequestId, revision, open, candidate?.source_oid, candidate?.target_oid]);
  if (!detail) return <Empty title="Pull Request 不存在" detail="请从仓库的 Pull Request 列表选择有效记录。" />;
  const { pullRequest: pr, reviews } = detail;
  if (pr.source_provider) return <HistoricalPull api={api} pr={pr} key={pr.id} />;
  const current = (r: Review) => !!diff && r.source_oid === diff.source_oid && r.target_oid === diff.target_oid;
  const decide = async (decision: string, command?: string) => {
    if (!diff || busy) return;
    setBusy(true);
    try {
      setDiffError(null);
      await onReview(pr.id, decision, command ?? comment, diff);
      if (!command) setComment("");
      if (!auto && decision === "approve") await onMerge(pr.id);
    } catch (error) {
      setDiffError(String(error));
    } finally {
      setBusy(false);
    }
  };
  return (
    <>
      <div className="mb-4">
        <div className="mb-1 text-xs text-[var(--brand)]">
          {pr.repository_owner}/{pr.repository_name} / Pull Request
        </div>
        <h1 className="text-[25px] font-bold">
          {pr.title} <span className="text-[var(--faint)]">#{shortId(pr.id)}</span>
        </h1>
        <div className="mt-2 flex flex-wrap gap-2">
          <Chip value={pr.state} />
          <span className="j-chip h-auto max-w-full whitespace-normal py-1">
            {pr.source_branch} → {pr.target_branch}
          </span>
        </div>
      </div>
      {pr.body && <p className="mb-4 whitespace-pre-wrap break-words text-sm">{pr.body}</p>}
      {detail.refreshError && (
        <p role="alert" className="mb-3 text-sm text-[var(--warn)]">
          刷新失败，保留上次状态：{detail.refreshError}
        </p>
      )}
      <div className="grid grid-cols-[minmax(0,1fr)_340px] gap-4 max-[820px]:block">
        <div className="j-card overflow-hidden">
          <div className="j-card-head">
            <h2 className="text-sm font-semibold">Git 变更</h2>
            <button
              disabled={busy}
              className="j-btn j-btn-sm"
              onClick={() => {
                void reload(pr.id);
                refresh((n) => n + 1);
              }}
            >
              刷新差异
            </button>
          </div>
          {diffError && (
            <p role="alert" className="px-[18px] py-3 text-sm text-[var(--bad)]">
              {diffError}
            </p>
          )}
          {diff ? (
            <pre className="max-h-[620px] overflow-auto whitespace-pre-wrap bg-[var(--code)] p-[18px] font-mono text-xs leading-6">
              {diff.patch || "源分支与目标分支没有文件差异。"}
            </pre>
          ) : (
            !diffError && <p className="px-[18px] py-8 text-center text-sm text-[var(--muted)]">正在读取分支差异…</p>
          )}
        </div>
        <div className="flex flex-col gap-4 max-[820px]:mt-4">
          <div className="j-card">
            <CardHead title="门禁" />
            <div className="p-4 text-[13px]">
              {diff && (
                <p className="font-mono">
                  {shortId(diff.source_oid)} → {shortId(diff.target_oid)}
                </p>
              )}
              {!auto ? (
                <p>{open ? "合并需要人工批准。任一分支更新后需重新审校。" : "拉取请求已结束。"}</p>
              ) : (
                <div className="mt-2 space-y-2">
                  <a className="text-[var(--brand)]" href={`#/run/${pool?.run_id}`}>
                    自动合并池 · 查看 Run 与日志 →
                  </a>
                  <p role="status">
                    {!open
                      ? "合并池已结束"
                      : pool?.held
                        ? "已挂起，合并池将跳过此 PR"
                        : pool?.state !== "Reviewing"
                          ? `Run 状态：${pool?.state}`
                          : !candidate
                            ? "等待独立审校通过"
                            : candidate.job_state === "failed" || candidate.job_state === "cancelled"
                              ? "必需测试未通过，等待重测"
                              : candidate.position === 1
                                ? "队列第 1 位 · 正在验证"
                                : `队列第 ${candidate.position} 位 · 等待前序合并`}
                  </p>
                  {candidate && (
                    <>
                      <p>
                        必需测试：
                        {candidate.job_state ? <Chip value={candidate.job_state} /> : "尚未安排"}
                      </p>
                      {candidate.job_id && (
                        <p className="font-mono text-xs">
                          Job {shortId(candidate.job_id)} · tree {candidate.tree_oid && shortId(candidate.tree_oid)}
                        </p>
                      )}
                      {diff &&
                        (candidate.source_oid !== diff.source_oid || candidate.target_oid !== diff.target_oid) && (
                          <p className="text-[var(--warn)]">分支已变化，需重新核对差异和审校结果。</p>
                        )}
                    </>
                  )}
                  {admin && open && (
                    <div className="flex flex-wrap gap-2">
                      <button
                        className="j-btn j-btn-sm"
                        disabled={!diff || busy}
                        onClick={() => void decide("comment", pool?.held ? "/unhold" : "/hold")}
                      >
                        {pool?.held ? "解除挂起" : "挂起"}
                      </button>
                      <button
                        className="j-btn j-btn-sm"
                        disabled={!diff || busy || !candidate?.job_id}
                        onClick={() => void decide("comment", "/retest")}
                      >
                        重新测试
                      </button>
                    </div>
                  )}
                </div>
              )}
            </div>
          </div>
          <div className="j-card">
            <CardHead title="审校意见" />
            <div className="p-4 text-[13px]">
              {reviews.length ? (
                reviews.map((r) => (
                  <div
                    className={`mt-2 rounded-lg p-3 ${r.decision === "approve" && current(r) ? "bg-[var(--ok-soft)]" : "bg-[var(--warn-soft)]"}`}
                    key={r.id}
                  >
                    <b>
                      {r.reviewer} · {r.decision}
                      {diff && !current(r) && " · 历史版本"}
                    </b>
                    <p className="mt-1 whitespace-pre-wrap [overflow-wrap:anywhere]">{r.body || "未填写说明"}</p>
                  </div>
                ))
              ) : (
                <Empty title="暂无审校意见" detail="提交审校后结果会显示在这里。" />
              )}
            </div>
          </div>
          {pr.state === "open" && (
            <>
              <textarea
                className="j-input"
                aria-label="审校意见"
                placeholder="填写审校意见"
                value={comment}
                onChange={(event) => setComment(event.target.value)}
              />
              <div className="flex gap-2">
                <button
                  className="j-btn flex-1"
                  disabled={!diff || busy}
                  onClick={() => void decide("request_changes")}
                >
                  <Icon name="alert" size={15} />
                  请求修改
                </button>
                {auto ? (
                  <button
                    className="j-btn flex-1"
                    disabled={!comment.trim() || !diff || busy}
                    onClick={() => void decide("comment")}
                  >
                    评论
                  </button>
                ) : (
                  <button
                    className="j-btn flex-1 bg-[var(--ok)] text-white"
                    disabled={!diff?.patch || busy}
                    onClick={() => void decide("approve")}
                  >
                    <Icon name="check" size={15} />
                    批准并合并
                  </button>
                )}
              </div>
            </>
          )}
        </div>
      </div>
    </>
  );
}
function ServersPage({
  data,
  onAdd,
  onProbe,
}: {
  data: DataState;
  onAdd: () => void;
  onProbe: (id: string) => Promise<Probe>;
}) {
  return (
    <>
      <PageHead
        title="服务器池"
        description="通过 SSH 纳管，既可以作为 Agent 工作机，也可以作为部署目标。"
        action={
          data.identity?.is_superadmin && (
            <div className="flex flex-wrap gap-2">
              <a className="j-btn" href="#/servers/proxy">
                域名与证书
              </a>
              <button className="j-btn j-btn-primary" onClick={onAdd}>
                <Icon name="plus" size={16} />
                添加服务器
              </button>
            </div>
          )
        }
      />
      <div className="grid grid-cols-3 gap-4 max-[1180px]:grid-cols-2 max-[820px]:grid-cols-1">
        {data.servers.length ? (
          data.servers.map((server) => (
            <ServerCard
              server={server}
              admin={!!data.identity?.is_superadmin}
              onProbe={() => onProbe(server.id)}
              key={server.id}
            />
          ))
        ) : (
          <div className="j-card col-span-full">
            <Empty
              title="还没有纳管服务器"
              detail={
                data.identity?.is_superadmin
                  ? "使用密码或私钥首次连接。Jewel 会自动读取服务器身份，并为每台服务器创建专用密钥。"
                  : "请联系超级管理员添加服务器。"
              }
              action={
                data.identity?.is_superadmin && (
                  <button className="j-btn j-btn-primary j-btn-sm" onClick={onAdd}>
                    <Icon name="plus" size={15} />
                    添加第一台服务器
                  </button>
                )
              }
            />
          </div>
        )}
      </div>
    </>
  );
}
function ServerCard({ server, onProbe, admin }: { server: Server; onProbe: () => Promise<Probe>; admin: boolean }) {
  const [expanded, setExpanded] = useState(false);
  const [result, setResult] = useState<Probe | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  async function probe() {
    setBusy(true);
    setError("");
    setExpanded(true);
    setResult(null);
    try {
      setResult(await onProbe());
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }
  const online = statusKind(server.status) === "ok" || server.status === "online";
  return (
    <div className="j-card flex flex-col gap-3 p-4">
      <div className="flex items-center justify-between">
        <h2 className="flex items-center gap-2 text-[15px] font-bold">
          <span className={`h-2 w-2 rounded-full ${online ? "bg-[var(--ok)]" : "bg-[var(--faint)]"}`} />
          {server.name}
        </h2>
        <Chip value={server.status || "pending"} />
      </div>
      <div className="font-mono text-xs text-[var(--muted)]">
        {server.user}@{server.host}:{server.port}
      </div>
      <p className="text-xs text-[var(--muted)]">
        {server.region || "未填写区域"} · {server.role}
      </p>
      <div className="flex flex-wrap gap-1.5">
        <span className="j-chip">{server.host_key_confirmed ? "指纹已确认" : "待确认指纹"}</span>
        <span className="j-chip">SSH</span>
      </div>
      {server.host_key_fingerprint && (
        <p className="truncate font-mono text-[10px] text-[var(--faint)]" title={server.host_key_fingerprint}>
          {server.host_key_fingerprint}
        </p>
      )}
      {expanded && (
        <div className="space-y-2 rounded-lg bg-[var(--bg2)] p-3 text-xs">
          <p>
            并发容量：{server.capacity} · 标签：
            {server.labels === "[]" ? "无" : server.labels}
          </p>
          <p>主机指纹：{server.host_key_fingerprint || "未设置"}</p>
          {result && (
            <pre className="max-h-64 overflow-auto whitespace-pre-wrap">
              {JSON.stringify({ node: result.node, link: result.link }, null, 2)}
            </pre>
          )}
          {error && (
            <p role="alert" className="text-[var(--bad)]">
              {error}
            </p>
          )}
        </div>
      )}
      <div className="grid grid-cols-2 gap-2">
        <button className="j-btn j-btn-sm" aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>
          {expanded ? "收起" : "详情"}
        </button>
        {admin && (
          <button className="j-btn j-btn-sm" disabled={busy || !server.host_key_confirmed} onClick={probe}>
            {busy ? "探测中…" : "探测能力"}
          </button>
        )}
        {admin && server.role === "deploy" && server.status === "ready" && (
          <a className="j-btn j-btn-sm col-span-full" href={`#/servers/${server.id}/engine`}>
            容器与镜像
          </a>
        )}
      </div>
    </div>
  );
}

type ModelProbeResult = {
  result: string;
  status?: number;
  elapsed_ms: number;
  usage?: { input_tokens: number; output_tokens: number };
};
function ModelProbe({ api, id }: { api: Api; id: string }) {
  const [result, setResult] = useState<ModelProbeResult>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  async function probe() {
    if (busy) return;
    setBusy(true);
    setResult(undefined);
    setError("");
    try {
      setResult(await api<ModelProbeResult>(`/api/v1/models/${encodeURIComponent(id)}/probe`, { method: "POST" }));
    } catch (e) {
      setError(String(e).includes("429") ? "测试过于频繁，请在 30 秒后重试。" : String(e));
    } finally {
      setBusy(false);
    }
  }
  const messages: Record<string, string> = {
    tool_call: "连接成功，工具调用有效",
    text_only: "连接成功，仅返回文本",
    truncated: "响应达到输出上限，无法确认工具调用",
    rejected: `供应商拒绝请求（HTTP ${result?.status}）`,
    invalid_response: "未收到有效的工具调用或文本",
    unavailable: "无法连接模型服务，请检查端点和网络",
    timeout: "模型在 30 秒内未响应",
    oversized: "响应超出 128 KiB 限制",
  };
  return (
    <div className="space-y-2 text-xs text-[var(--muted)]">
      <button className="j-btn j-btn-sm w-full" disabled={busy} onClick={probe}>
        {busy ? "测试中…" : "测试连接与工具调用"}
      </button>
      <p>向供应商发送 1 次固定请求，最多输出 256 token。</p>
      <div role="status" aria-live="polite">
        {error && <p className="text-[var(--bad)]">{error}</p>}
        {result && (
          <>
            <p className={result.result === "tool_call" ? "text-[var(--ok)]" : "text-[var(--warn)]"}>
              {messages[result.result] ?? "未知响应"}
            </p>
            <p>
              {result.elapsed_ms} ms
              {result.usage && ` · 输入 ${result.usage.input_tokens} / 输出 ${result.usage.output_tokens} token`}
            </p>
          </>
        )}
      </div>
    </div>
  );
}
function ModelsPage({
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
  return (
    <>
      <PageHead
        title="模型与 Harness"
        description="测试模型连接，评测工具与编辑格式。在仓库设置中绑定工作和审校模型。"
        action={
          <button className="j-btn j-btn-primary" onClick={onAdd}>
            <Icon name="plus" size={16} />
            添加模型
          </button>
        }
      />
      <div className="grid grid-cols-3 gap-4 max-[1180px]:grid-cols-2 max-[820px]:grid-cols-1">
        {data.models.length ? (
          [...data.models]
            .sort((a, b) => Number(b.id === setup) - Number(a.id === setup))
            .map((model) => {
              return (
                <div className="j-card flex min-w-0 flex-col gap-3 p-4 [overflow-wrap:anywhere]" key={model.id}>
                  <div className="flex items-center justify-between gap-2">
                    <h2 className="flex min-w-0 items-center gap-2 text-[15px] font-bold">
                      <Icon name="cpu" size={18} />
                      {model.name}
                    </h2>
                    <span
                      className={`j-chip shrink-0 j-chip-${model.adaptation_status === "adapted" ? "ok" : model.adaptation_status === "needs_retest" ? "warn" : "run"}`}
                    >
                      {model.adaptation_status === "adapted"
                        ? "已适配"
                        : model.adaptation_status === "needs_retest"
                          ? "需复测"
                          : "未适配"}
                    </span>
                  </div>
                  <div className="model-line flex justify-between text-xs">
                    <span className="text-[var(--muted)]">模型</span>
                    <b>{model.model}</b>
                  </div>
                  <div className="model-line flex justify-between text-xs">
                    <span className="text-[var(--muted)]">作用域</span>
                    <b>{model.scope}</b>
                  </div>
                  <div className="model-line flex justify-between text-xs">
                    <span className="text-[var(--muted)]">协议</span>
                    <b>{model.protocol}</b>
                  </div>
                  <div className="model-line flex justify-between text-xs">
                    <span className="text-[var(--muted)]">Harness</span>
                    <b>{model.harness}</b>
                  </div>
                  <div className="model-line flex justify-between text-xs">
                    <span className="text-[var(--muted)]">密钥</span>
                    <b>•••• {model.api_key_last4 || "未设置"}</b>
                  </div>
                  {data.identity?.is_superadmin && <ModelProbe api={api} id={model.id} />}
                  <HarnessPanel
                    setup={setup === model.id}
                    model={model}
                    admin={!!data.identity?.is_superadmin}
                    available={data.servers.some((s) => s.role === "worker" && s.status === "ready")}
                    api={api}
                    reload={reload}
                    time={time}
                  />
                </div>
              );
            })
        ) : (
          <div className="j-card col-span-full">
            <Empty
              title="还没有模型配置"
              detail="添加 OpenAI 兼容端点或其他适配器后，Task 才能选择模型。"
              action={
                <button className="j-btn j-btn-primary j-btn-sm" onClick={onAdd}>
                  <Icon name="plus" size={15} />
                  添加模型
                </button>
              }
            />
          </div>
        )}
      </div>
    </>
  );
}

function DeploymentsPage({ data }: { data: DataState }) {
  return (
    <>
      <PageHead title="部署中心" description="查看部署目标、健康检查和回滚记录。" />
      <div className="j-card overflow-hidden">
        <div className="j-card-head">
          <h2 className="text-sm font-semibold">部署历史</h2>
          <span className="text-xs text-[var(--muted)]">{data.deployments.length} 条记录</span>
        </div>
        {data.deployments.length ? (
          <div className="overflow-auto">
            <table className="w-full border-collapse text-sm">
              <thead>
                <tr className="text-left text-xs text-[var(--faint)]">
                  <th className="px-[18px] py-2.5">状态</th>
                  <th className="px-[18px] py-2.5">Run</th>
                  <th className="px-[18px] py-2.5">Revision</th>
                  <th className="px-[18px] py-2.5">健康</th>
                  <th className="px-[18px] py-2.5">更新时间</th>
                </tr>
              </thead>
              <tbody>
                {data.deployments.map((item) => (
                  <tr className="border-t hover:bg-[var(--bg2)]" style={{ borderColor: "var(--line2)" }} key={item.id}>
                    <td className="px-[18px] py-3">
                      <Chip value={item.state} />
                    </td>
                    <td className="px-[18px] py-3 font-mono text-xs">run-{shortId(item.run_id)}</td>
                    <td className="px-[18px] py-3 font-mono text-xs">{item.revision.slice(0, 12)}</td>
                    <td className="px-[18px] py-3">
                      <Chip value={item.health} />
                    </td>
                    <td className="px-[18px] py-3 text-xs text-[var(--muted)]">{time(item.updated_at)}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        ) : (
          <Empty title="暂无部署记录" detail="Run 进入部署阶段后，目标和健康状态会显示在这里。" />
        )}
      </div>
    </>
  );
}

function AdminPage({ data, api }: { data: DataState; api: Api }) {
  return (
    <>
      <PageHead title="管理" description={`Jewel ${data.status?.version} · 当前实例的用户和组织`} />
      <div className="mb-4 grid grid-cols-4 gap-3.5 max-[820px]:grid-cols-2">
        <Metric icon="users" value={String(data.users.length)} label="用户" delta="持久化" />
        <Metric icon="book" value={String(data.repositories.length)} label="仓库" delta="实例" kind="ok" />
        <Metric icon="users" value={String(data.organizations.length)} label="组织" delta="" kind="warn" />
        <Metric icon="shield" value="GPL" label="许可证" delta="v3-or-later" />
      </div>
      <div className="grid grid-cols-2 gap-4 max-[820px]:grid-cols-1">
        <div className="j-card">
          <CardHead title="用户" />
          <div className="p-[18px] text-sm">
            {data.users.length ? (
              data.users.map((user) => (
                <div
                  className="flex items-center gap-3 border-b py-3 last:border-0"
                  style={{ borderColor: "var(--line2)" }}
                  key={user.id}
                >
                  <span className="grid h-8 w-8 place-items-center rounded-full bg-[var(--brand-soft)] text-[var(--brand)]">
                    <Icon name="users" size={16} />
                  </span>
                  <span className="flex-1">
                    <b className="block">{user.display_name || user.username}</b>
                    <small className="text-xs text-[var(--muted)]">
                      @{user.username} · {user.kind}
                    </small>
                  </span>
                </div>
              ))
            ) : (
              <Empty title="暂无用户记录" />
            )}
          </div>
        </div>
        <div className="j-card">
          <CardHead title="组织" />
          <div className="space-y-4 p-[18px] text-sm">
            {data.organizations.length ? (
              data.organizations.map((org) => (
                <p key={org.id}>
                  <b>{org.name}</b> · {org.slug}
                </p>
              ))
            ) : (
              <Empty title="暂无组织" />
            )}
          </div>
        </div>
      </div>
      {data.identity?.is_superadmin && <OAuthAdmin api={api} />}
    </>
  );
}

type GitKey = { id: string; title: string; fingerprint: string; created_at: string };

function GitKeys({ api, enabled }: { api: Api; enabled: boolean }) {
  const [keys, setKeys] = useState<GitKey[]>([]);
  const [adding, setAdding] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const endpoint = "/api/v1/git-keys";
  const load = useCallback(
    async (signal?: AbortSignal) => {
      const response = await api<{ items: GitKey[] }>(endpoint, { signal });
      if (!signal?.aborted) setKeys(response.items);
    },
    [api],
  );
  useEffect(() => {
    const controller = new AbortController();
    load(controller.signal).catch((e) => {
      if (!controller.signal.aborted) setError(e.message);
    });
    return () => controller.abort();
  }, [load]);
  async function change(key?: GitKey, form?: FormData) {
    if (key && !confirm(`移除“${key.title}”？使用这把公钥的新连接将无法访问仓库。`)) return;
    const public_key = String(form?.get("public_key") ?? "").trim();
    if (form && !/^ssh-ed25519 [A-Za-z0-9+/=]+(?: [^\r\n]*)?$/.test(public_key)) {
      setError("请粘贴以 ssh-ed25519 开头的一行公钥，切勿填写私钥。");
      return;
    }
    setBusy(true);
    setError("");
    try {
      await api(key ? `${endpoint}/${key.id}/remove` : endpoint, {
        method: "POST",
        body: form ? JSON.stringify({ title: form.get("title"), public_key }) : undefined,
      });
      setAdding(false);
      await load();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  }
  return (
    <section className="j-card min-w-0">
      <CardHead title="SSH 公钥" />
      <div className="space-y-3 p-[18px] text-sm">
        <div className="flex flex-wrap items-center gap-3">
          <span className="flex-1 text-[var(--muted)]">
            {enabled ? "使用 Ed25519 公钥克隆和推送仓库。" : "此实例尚未启用 Git SSH，可先登记公钥。"}
          </span>
          {!adding && (
            <button
              className="j-btn j-btn-sm"
              disabled={busy}
              onClick={() => {
                setError("");
                setAdding(true);
              }}
            >
              添加公钥
            </button>
          )}
        </div>
        {keys.map((key) => (
          <div className="flex items-center gap-3 border-t border-[var(--line2)] pt-3" key={key.id}>
            <div className="min-w-0 flex-1 break-all">
              <b>{key.title}</b>
              <div className="mt-1 font-mono text-xs text-[var(--muted)]">{key.fingerprint}</div>
            </div>
            <button className="j-btn j-btn-sm" disabled={busy} onClick={() => void change(key)}>
              移除
            </button>
          </div>
        ))}
        {adding && (
          <form
            className="space-y-3"
            onSubmit={(event) => {
              event.preventDefault();
              void change(undefined, new FormData(event.currentTarget));
            }}
          >
            <Field label="公钥名称">
              <input name="title" className="j-input" required maxLength={80} placeholder="例如：工作电脑" />
            </Field>
            <Field label="Ed25519 公钥">
              <textarea
                name="public_key"
                className="j-input font-mono text-xs"
                rows={3}
                required
                maxLength={4096}
                placeholder="ssh-ed25519 AAAA…"
              />
            </Field>
            <div className="flex justify-end gap-2">
              <button
                type="button"
                className="j-btn j-btn-sm"
                disabled={busy}
                onClick={() => {
                  setAdding(false);
                  setError("");
                }}
              >
                取消
              </button>
              <button className="j-btn j-btn-sm j-btn-primary" disabled={busy}>
                保存公钥
              </button>
            </div>
          </form>
        )}
        {error && (
          <p role="alert" className="text-[var(--bad)]">
            {error}
          </p>
        )}
      </div>
    </section>
  );
}

function SettingsPage({
  api,
  sshEnabled,
  theme,
  onTheme,
  onToken,
  username: account,
  mustChangePassword,
  onChangePassword,
}: {
  api?: Api;
  sshEnabled: boolean;
  theme: "light" | "dark";
  onTheme: () => void;
  onToken: () => void;
  username: string;
  mustChangePassword: boolean;
  onChangePassword: (username: string, password: string) => void;
}) {
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const submit = (event: FormEvent) => {
    event.preventDefault();
    onChangePassword(username, password);
  };
  return (
    <>
      <PageHead title="个人设置" description="管理当前浏览器的连接和外观。" />
      {mustChangePassword && (
        <form className="j-card mb-4 border-2 p-5" style={{ borderColor: "var(--warn)" }} onSubmit={submit}>
          <h2 className="text-lg font-bold">首次登录需要修改账号和密码</h2>
          <p className="mt-1 text-sm text-[var(--muted)]">
            请设置新的管理员用户名和至少 12 位密码，完成后才能继续使用 Jewel。
          </p>
          <div className="mt-4 grid grid-cols-2 gap-3 max-[620px]:grid-cols-1">
            <Field label="新用户名">
              <input
                className="j-input"
                required
                minLength={3}
                value={username}
                onChange={(event) => setUsername(event.target.value)}
                placeholder="例如 ly"
              />
            </Field>
            <Field label="新密码">
              <input
                className="j-input"
                required
                minLength={12}
                type="password"
                value={password}
                onChange={(event) => setPassword(event.target.value)}
                placeholder="至少 12 位"
              />
            </Field>
          </div>
          <button className="j-btn j-btn-primary mt-4" type="submit">
            保存新凭据
          </button>
        </form>
      )}
      <div className="grid grid-cols-[190px_minmax(0,1fr)] gap-4 max-[820px]:grid-cols-1">
        <div className="j-card space-y-3 p-4 text-sm">
          <b>{mustChangePassword ? "首次登录" : account}</b>
          <button
            className="j-btn j-btn-sm w-full"
            onClick={() => {
              localStorage.removeItem("jewel_token");
              location.hash = "/login";
              location.reload();
            }}
          >
            退出此浏览器
          </button>
        </div>
        <div className="space-y-4">
          <div className="j-card">
            <CardHead title="访问令牌" />
            <div className="flex items-center gap-3 p-[18px] text-sm">
              <span className="flex-1">可改用部署令牌连接</span>
              <button className="j-btn j-btn-sm" onClick={onToken}>
                更新令牌
              </button>
            </div>
          </div>
          {api && !mustChangePassword && <OAuthButtons api={api} link />}
          {api && !mustChangePassword && <GitKeys api={api} enabled={sshEnabled} />}
          <div className="j-card">
            <CardHead title="外观" />
            <div className="flex items-center gap-3 p-[18px] text-sm">
              <span className="flex-1">主题</span>
              <button className="j-btn j-btn-sm" onClick={onTheme}>
                {theme === "dark" ? "深色" : "浅色"} · 切换
              </button>
            </div>
          </div>
        </div>
      </div>
    </>
  );
}

function LoginPage({
  api,
  onLogin,
  onToken,
  error,
}: {
  api: Api;
  onLogin: (username: string, password: string) => void;
  onToken: () => void;
  error: string | null;
}) {
  const [username, setUsername] = useState("admin");
  const [password, setPassword] = useState("");
  const submit = (event: FormEvent) => {
    event.preventDefault();
    onLogin(username, password);
  };
  return (
    <form className="j-card mx-auto mt-[12vh] max-w-[480px] p-8" onSubmit={submit}>
      <img src="/logo.svg" alt="Jewel" className="mx-auto mb-3 h-12 w-12 object-contain" />
      <h1 className="text-center text-2xl font-bold">登录 Jewel</h1>
      <p className="mt-1 text-center text-sm text-[var(--muted)]">使用本地管理员账号登录，首次登录后必须修改凭据。</p>
      {error && <div className="mt-4 rounded-lg bg-[var(--bad-soft)] px-3 py-2 text-sm text-[var(--bad)]">{error}</div>}
      <div className="mt-5 space-y-3">
        <Field label="用户名">
          <input
            className="j-input"
            required
            value={username}
            onChange={(event) => setUsername(event.target.value)}
            autoComplete="username"
          />
        </Field>
        <Field label="密码">
          <input
            className="j-input"
            required
            type="password"
            value={password}
            onChange={(event) => setPassword(event.target.value)}
            autoComplete="current-password"
          />
        </Field>
      </div>
      <button className="j-btn j-btn-primary mt-5 w-full" type="submit">
        登录
      </button>
      <OAuthButtons api={api} />
      <button className="j-btn mt-2 w-full" type="button" onClick={onToken}>
        使用部署令牌连接
      </button>
      <p className="mt-4 text-center text-xs text-[var(--muted)]">令牌登录用于自动化脚本和维护操作。</p>
    </form>
  );
}
function SetupPage({ onToken }: { onToken: () => void }) {
  return (
    <div className="j-card mx-auto mt-12 max-w-[720px] p-6">
      <h1 className="text-2xl font-bold">首次安装</h1>
      <p className="mt-1 text-sm text-[var(--muted)]">创建管理员并确认主密钥后，开始使用 Jewel。</p>
      <div className="mt-6 grid grid-cols-3 gap-3 max-[820px]:grid-cols-1">
        {[
          ["1", "创建管理员", "设置本地登录账号"],
          ["2", "保护主密钥", "主密钥只在服务端使用"],
          ["3", "连接 API", "用令牌打开工作台"],
        ].map(([n, title, detail]) => (
          <div className="rounded-xl border p-4" style={{ borderColor: "var(--line)" }} key={n}>
            <b className="text-[var(--brand)]">{n}</b>
            <h2 className="mt-2 font-semibold">{title}</h2>
            <p className="mt-1 text-xs text-[var(--muted)]">{detail}</p>
          </div>
        ))}
      </div>
      <button className="j-btn j-btn-primary mt-6" onClick={onToken}>
        开始配置
      </button>
    </div>
  );
}
function StatesPage() {
  return (
    <>
      <PageHead title="状态组件" description="用于验证空、加载、403、出错、离线和沙箱降级状态。" />
      <div className="grid grid-cols-3 gap-4 max-[820px]:grid-cols-1">
        {[
          ["空状态", "暂无数据", "创建第一个资源后会显示在这里。"],
          ["403", "没有访问权限", "请联系管理员授予仓库或服务器权限。"],
          ["离线", "API 暂时不可达", "检查服务状态和网络连接后重试。"],
        ].map(([label, title, detail]) => (
          <div className="j-card p-5" key={label}>
            <span className="j-chip j-chip-warn">{label}</span>
            <h2 className="mt-3 font-semibold">{title}</h2>
            <p className="mt-1 text-sm text-[var(--muted)]">{detail}</p>
          </div>
        ))}
      </div>
    </>
  );
}

function TokenModal({
  value,
  setValue,
  onClose,
  onSave,
}: {
  value: string;
  setValue: (value: string) => void;
  onClose: () => void;
  onSave: () => void;
}) {
  return (
    <div className="fixed inset-0 z-[100] flex items-center justify-center bg-slate-950/50 p-5 backdrop-blur-sm">
      <div
        role="dialog"
        aria-label="连接 Jewel API"
        className="j-card max-h-[90dvh] w-full max-w-[460px] overflow-auto"
      >
        <div
          className="flex items-center justify-between border-b px-6 py-[18px]"
          style={{ borderColor: "var(--line2)" }}
        >
          <h2 className="text-[17px] font-bold">连接 Jewel API</h2>
          <button className="text-xl text-[var(--muted)]" onClick={onClose}>
            ×
          </button>
        </div>
        <div className="space-y-3 p-6">
          <p className="text-sm text-[var(--muted)]">
            当前服务启用了 Bearer 令牌保护。请输入部署时生成的令牌，令牌只保存到当前浏览器的 localStorage。
          </p>
          <input
            className="j-input font-mono text-xs"
            type="password"
            value={value}
            onChange={(event) => setValue(event.target.value)}
            placeholder="部署令牌"
            autoFocus
          />
        </div>
        <div className="flex justify-end gap-2 border-t px-6 py-3.5" style={{ borderColor: "var(--line2)" }}>
          <button className="j-btn" onClick={onClose}>
            取消
          </button>
          <button className="j-btn j-btn-primary" onClick={onSave} disabled={!value.trim()}>
            保存并连接
          </button>
        </div>
      </div>
    </div>
  );
}

function UtilityModal({
  type,
  data,
  path,
  onClose,
}: {
  type: "clone" | "notifications";
  data: DataState;
  path: string;
  onClose: () => void;
}) {
  const [owner, repository] = type === "clone" ? decodeURIComponent(path.split("/")[2]).split("~") : ["", ""];
  const clonePath =
    owner && repository
      ? `/git/${encodeURIComponent(owner)}/${encodeURIComponent(repository)}.git`
      : "/git/<owner>/<repository>.git";
  const cloneUrl = typeof window === "undefined" ? clonePath : `${window.location.origin}${clonePath}`;
  const ssh = data.status?.git_ssh;
  const title = type === "clone" ? "克隆仓库" : "通知中心";
  return (
    <div className="fixed inset-0 z-[100] flex items-center justify-center bg-slate-950/50 p-5 backdrop-blur-sm">
      <div role="dialog" aria-label={title} className="j-card max-h-[90dvh] w-full max-w-[520px] overflow-auto">
        <div
          className="flex items-center justify-between border-b px-6 py-[18px]"
          style={{ borderColor: "var(--line2)" }}
        >
          <h2 className="text-[17px] font-bold">{title}</h2>
          <button className="text-xl text-[var(--muted)]" onClick={onClose} aria-label="关闭">
            ×
          </button>
        </div>
        {type === "clone" ? (
          <div className="space-y-4 p-6">
            <p className="text-sm text-[var(--muted)]">推送首个提交后，请通过拉取请求更新默认分支。</p>
            <div>
              <label className="mb-1.5 block text-xs font-semibold text-[var(--muted)]">
                Git Smart HTTP
                <input
                  className="j-input mt-2 font-mono text-xs"
                  readOnly
                  value={cloneUrl}
                  onFocus={(e) => e.target.select()}
                />
              </label>
            </div>
            <p className="text-xs text-[var(--faint)]">HTTP 请求需携带 Jewel Bearer 令牌。</p>
            {ssh && owner && repository && (
              <div className="space-y-2">
                <label className="block text-xs font-semibold text-[var(--muted)]">
                  Git SSH
                  <input
                    readOnly
                    className="j-input mt-2 font-mono text-xs"
                    value={`ssh://git@${location.hostname}:${ssh.port}/${owner}/${repository}.git`}
                    onFocus={(e) => e.target.select()}
                  />
                </label>
                <p className="break-all text-xs text-[var(--muted)]">主机指纹：{ssh.fingerprint}</p>
                <a href="#/settings" className="text-xs text-[var(--brand)]">
                  管理 SSH 公钥
                </a>
              </div>
            )}
          </div>
        ) : (
          <div className="p-6">
            <div className="rounded-xl bg-[var(--brand-soft)] p-4">
              <b className="block">当前实例数据</b>
              <p className="mt-1 text-sm text-[var(--muted)]">
                {data.runs.filter((run) => run.state === "NeedsHuman").length
                  ? "有 Run 等待人工处理。"
                  : "暂无需要处理的通知。"}
              </p>
            </div>
            <div className="mt-4 space-y-2 text-sm" onClick={onClose}>
              {data.runs
                .filter((r) => r.state === "NeedsHuman")
                .map((r) => (
                  <RunAttention run={r} data={data} key={r.id} />
                ))}
              <a
                className="flex items-center justify-between rounded-lg border px-3 py-2 hover:bg-[var(--bg2)]"
                style={{ borderColor: "var(--line)" }}
                href="#/runs"
              >
                <span>运行记录</span>
                <b>{data.runs.length}</b>
              </a>
              <a
                className="flex items-center justify-between rounded-lg border px-3 py-2 hover:bg-[var(--bg2)]"
                style={{ borderColor: "var(--line)" }}
                href="#/deploys"
              >
                <span>部署记录</span>
                <b>{data.deployments.length}</b>
              </a>
            </div>
          </div>
        )}
        <div className="flex justify-end border-t px-6 py-3.5" style={{ borderColor: "var(--line2)" }}>
          <button className="j-btn j-btn-primary" onClick={onClose}>
            完成
          </button>
        </div>
      </div>
    </div>
  );
}

type FormPayload = Record<
  string,
  string | number | boolean | { method: string; password?: string; private_key?: string; passphrase?: string }
>;
function FormModal({
  type,
  api,
  data,
  initialRepo,
  error,
  saving,
  onClose,
  onSubmit,
}: {
  type: "task" | "repo" | "server" | "model";
  api: Api;
  initialRepo?: string;
  error: string;
  saving: boolean;
  data: DataState;
  onClose: () => void;
  onSubmit: (payload: FormPayload) => void;
}) {
  const [values, setValues] = useState<Record<string, string | number | boolean>>({
    owner: data.identity?.user.username ?? "",
    name: "",
    title: "",
    description: "",
    repository:
      initialRepo ?? (data.repositories[0] ? `${data.repositories[0].owner}/${data.repositories[0].name}` : ""),
    host: "",
    port: 22,
    user: "",
    role: "worker",
    region: "",
    host_key_confirmed: false,
    host_key_fingerprint: "",
    base_url: "",
    model: "",
    protocol: "openai_compatible",
    scope: "instance",
    harness: "jewel-native@1",
    api_key: "",
  });
  const [checking, setChecking] = useState(false);
  const [identityError, setIdentityError] = useState("");
  const [method, setMethod] = useState("password");
  const set = (key: string, value: string | number | boolean) =>
    setValues((current) => ({
      ...current,
      [key]: value,
      ...(["host", "port", "user"].includes(key) ? { host_key_confirmed: false, host_key_fingerprint: "" } : {}),
    }));
  const identify = type === "server" && !values.host_key_fingerprint;
  const submit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (checking || saving) return;
    if (identify) {
      setIdentityError("");
      setChecking(true);
      try {
        const { fingerprint } = await api<{ fingerprint: string }>("/api/v1/servers/identity", {
          method: "POST",
          body: JSON.stringify({ host: values.host, port: values.port }),
        });
        set("host_key_fingerprint", fingerprint);
        requestAnimationFrame(() => document.getElementById("server-identity")?.scrollIntoView({ block: "start" }));
      } catch (e) {
        setIdentityError(e instanceof Error ? e.message : "无法读取服务器身份。");
      } finally {
        setChecking(false);
      }
      return;
    }
    if (type === "server") {
      if (!window.isSecureContext || !values.host_key_confirmed) return;
      const form = new FormData(event.currentTarget);
      const login =
        method === "password"
          ? { method, password: String(form.get("password") ?? "") }
          : {
              method,
              private_key: String(form.get("private_key") ?? ""),
              passphrase: String(form.get("passphrase") ?? ""),
            };
      for (const input of event.currentTarget.querySelectorAll<HTMLInputElement | HTMLTextAreaElement>("[name]")) {
        input.value = "";
      }
      onSubmit({ ...values, login });
      return;
    }
    onSubmit(values);
  };
  const title =
    type === "task" ? "新建 Task" : type === "repo" ? "新建仓库" : type === "server" ? "添加服务器" : "添加模型";
  return (
    <div className="fixed inset-0 z-[100] flex items-center justify-center bg-slate-950/50 p-5 backdrop-blur-sm">
      <form
        role="dialog"
        aria-label={title}
        onSubmit={submit}
        className="j-card flex max-h-[92dvh] w-full max-w-[640px] flex-col overflow-hidden"
      >
        <div
          className="flex items-center justify-between border-b px-6 py-[18px]"
          style={{ borderColor: "var(--line2)" }}
        >
          <h2 className="text-[17px] font-bold">{title}</h2>
          <button
            type="button"
            aria-label="关闭"
            disabled={saving}
            className="text-xl text-[var(--muted)]"
            onClick={onClose}
          >
            ×
          </button>
        </div>
        <div className="grid max-h-[calc(100vh-190px)] grid-cols-2 gap-4 overflow-auto p-6 max-[620px]:grid-cols-1">
          {type === "task" && (
            <>
              <Field label="仓库">
                <select
                  className="j-input"
                  value={String(values.repository)}
                  onChange={(event) => set("repository", event.target.value)}
                >
                  {data.repositories.map((repo) => (
                    <option key={repo.id}>
                      {repo.owner}/{repo.name}
                    </option>
                  ))}
                  {!data.repositories.length && <option value="">请先创建仓库</option>}
                </select>
                {!data.repositories.length && (
                  <a href="#/repos" className="text-[var(--brand)]">
                    前往仓库
                  </a>
                )}
              </Field>
              <Field label="标题">
                <input
                  className="j-input"
                  required
                  value={String(values.title)}
                  onChange={(event) => set("title", event.target.value)}
                  placeholder="例如：为 healthz 增加版本号"
                />
              </Field>
              <Field label="描述" full>
                <textarea
                  className="j-input min-h-24 py-2"
                  value={String(values.description)}
                  onChange={(event) => set("description", event.target.value)}
                />
              </Field>
              <Field label="执行模式" full={values.mode !== "group"}>
                <select
                  className="j-input"
                  value={String(values.mode ?? "single")}
                  onChange={(e) => set("mode", e.target.value)}
                >
                  <option value="single">单 Agent</option>
                  <option value="group">群组 · 编码与测试并行</option>
                </select>
                {values.mode === "group" && <span>需要同一台工作机的两个空闲名额。</span>}
              </Field>
              {values.mode === "group" && (
                <Field label="测试 Agent 的 Harness">
                  <select
                    className="j-input"
                    value={String(values.tester_harness ?? "")}
                    onChange={(e) => set("tester_harness", e.target.value)}
                  >
                    <option value="">跟随工作模型</option>
                    {[
                      "jewel-native@1",
                      "minimal@1",
                      "text-tools@1",
                      "edit-str-replace@1",
                      "edit-apply-patch@1",
                      "edit-unified-diff@1",
                    ].map((h) => (
                      <option key={h}>{h}</option>
                    ))}
                  </select>
                </Field>
              )}
              {data.identity?.is_superadmin && (
                <Field label="合并策略" full>
                  <select
                    className="j-input"
                    value={String(values.merge_policy ?? "human_required")}
                    onChange={(e) => set("merge_policy", e.target.value)}
                  >
                    <option value="human_required">人工批准（默认）</option>
                    <option value="auto">自动合并（需在 Run 中再次确认）</option>
                  </select>
                  {values.merge_policy === "auto" && <span>需要两个独立的工作和审校模型，以及工作机必需测试。</span>}
                </Field>
              )}
            </>
          )}
          {type === "repo" && (
            <>
              <Field label="所有者">
                <input
                  className="j-input"
                  required
                  value={String(values.owner)}
                  pattern="[A-Za-z0-9_.\-]{1,100}"
                  title="仅支持英文字母、数字、下划线、点和短横线"
                  onChange={(event) => set("owner", event.target.value)}
                />
              </Field>
              <Field label="仓库名">
                <input
                  className="j-input"
                  required
                  value={String(values.name)}
                  onChange={(event) => set("name", event.target.value)}
                />
              </Field>
              <Field label="可见性">
                <select
                  className="j-input"
                  value={String(values.visibility || "private")}
                  onChange={(event) => set("visibility", event.target.value)}
                >
                  <option>private</option>
                  <option>internal</option>
                  <option>public</option>
                </select>
              </Field>
            </>
          )}
          {type === "server" && (
            <>
              <Field label="名称">
                <input
                  className="j-input"
                  required
                  value={String(values.name)}
                  onChange={(event) => set("name", event.target.value)}
                  placeholder="worker-a"
                  pattern="[A-Za-z0-9_.\-]{1,100}"
                  title="仅支持英文字母、数字、下划线、点和短横线"
                />
              </Field>
              <Field label="主机">
                <input
                  className="j-input"
                  required
                  value={String(values.host)}
                  disabled={checking || saving}
                  onChange={(event) => set("host", event.target.value)}
                  placeholder="10.0.0.11"
                />
              </Field>
              <Field label="SSH 端口">
                <input
                  className="j-input"
                  type="number"
                  min="1"
                  max="65535"
                  value={String(values.port)}
                  disabled={checking || saving}
                  required
                  onChange={(event) => set("port", Number(event.target.value))}
                />
              </Field>
              <Field label="用户">
                <input
                  className="j-input"
                  required
                  value={String(values.user)}
                  disabled={checking || saving}
                  onChange={(event) => set("user", event.target.value)}
                  placeholder="jewel"
                />
              </Field>
              <Field label="角色">
                <select
                  className="j-input"
                  value={String(values.role)}
                  onChange={(event) => set("role", event.target.value)}
                >
                  <option value="worker">Agent 工作机</option>
                  <option value="deploy">部署目标</option>
                </select>
              </Field>
              <Field label="区域">
                <input
                  className="j-input"
                  value={String(values.region)}
                  onChange={(event) => set("region", event.target.value)}
                  placeholder="production"
                />
              </Field>
              {values.role === "worker" && (
                <Field label="并发容量" full>
                  <input
                    className="j-input"
                    type="number"
                    min="1"
                    max="1024"
                    required
                    value={String(values.capacity ?? 1)}
                    onChange={(e) => set("capacity", Number(e.target.value))}
                  />
                </Field>
              )}
              {values.role === "deploy" && (
                <p className="col-span-full text-xs text-[var(--warn)]">
                  加入 Docker 组等同于拥有主机 root 权限，建议使用 Rootless Docker 或 Podman。
                </p>
              )}
              <Field label="SSH 登录方式" full>
                <select
                  className="j-input"
                  value={method}
                  onChange={(e) => setMethod(e.target.value)}
                  disabled={saving}
                >
                  <option value="password">密码登录</option>
                  <option value="private_key">私钥登录</option>
                </select>
              </Field>
              {identify ? (
                <p className="col-span-full text-xs text-[var(--muted)]">先连接并核对服务器身份，再填写登录凭据。</p>
              ) : (
                <>
                  <div id="server-identity" className="col-span-full space-y-2 rounded-lg bg-[var(--bg2)] p-3 text-xs">
                    <b>服务器身份 · SSH 主机指纹</b>
                    <p>这是服务器的身份标识。请与服务器控制台或管理员提供的指纹核对，防止连错主机。</p>
                    <code className="block break-all">{values.host_key_fingerprint}</code>
                    <button
                      type="button"
                      disabled={saving}
                      className="underline"
                      onClick={() => setValues((v) => ({ ...v, host_key_confirmed: false, host_key_fingerprint: "" }))}
                    >
                      重新读取
                    </button>
                  </div>
                  <label className="col-span-full flex items-center gap-2 text-sm">
                    <input
                      type="checkbox"
                      checked={Boolean(values.host_key_confirmed)}
                      required
                      onChange={(event) => set("host_key_confirmed", event.target.checked)}
                    />{" "}
                    我已核对并确认主机指纹
                  </label>
                  {method === "password" ? (
                    <Field full label="SSH 密码">
                      <input className="j-input" required type="password" autoComplete="off" name="password" />
                    </Field>
                  ) : (
                    <>
                      <Field full label="SSH 私钥">
                        <textarea
                          className="j-input min-h-28 font-mono text-xs"
                          autoComplete="off"
                          spellCheck={false}
                          required
                          name="private_key"
                          placeholder="粘贴完整的 OpenSSH 或 PEM 私钥"
                        />
                      </Field>
                      <Field full label="私钥口令（可选）">
                        <input className="j-input" type="password" autoComplete="off" name="passphrase" />
                      </Field>
                    </>
                  )}
                  <p className="col-span-full text-xs text-[var(--muted)]">
                    登录凭据仅用于首次连接。Jewel 将专用公钥写入该账号的
                    ~/.ssh/authorized_keys，之后使用专用密钥连接。能力探测需要安装 jewel-node。
                  </p>
                  {!window.isSecureContext && (
                    <p role="alert" className="col-span-full text-xs text-[var(--bad)]">
                      当前连接未加密。请通过 HTTPS 或本机 SSH 隧道打开 Jewel 后再提交凭据。
                    </p>
                  )}
                </>
              )}
            </>
          )}
          {type === "model" && (
            <>
              <Field label="名称">
                <input
                  className="j-input"
                  required
                  value={String(values.name)}
                  onChange={(event) => set("name", event.target.value)}
                  placeholder="primary"
                  pattern="[A-Za-z0-9_.\-]{1,100}"
                  title="仅支持英文字母、数字、下划线、点和短横线"
                />
              </Field>
              <Field label="模型">
                <input
                  className="j-input"
                  required
                  value={String(values.model)}
                  onChange={(event) => set("model", event.target.value)}
                  placeholder="gpt-4.1"
                />
              </Field>
              <Field label="Base URL" full>
                <input
                  className="j-input"
                  required
                  value={String(values.base_url)}
                  type="url"
                  onChange={(event) => set("base_url", event.target.value)}
                  placeholder="https://api.example.com/v1"
                />
              </Field>
              <Field label="协议">
                <select
                  className="j-input"
                  value={String(values.protocol)}
                  onChange={(event) => set("protocol", event.target.value)}
                >
                  <option value="openai_compatible">OpenAI Compatible</option>
                  <option value="anthropic">Anthropic</option>
                </select>
              </Field>
              <Field label="API Key">
                <input
                  className="j-input"
                  type="password"
                  value={String(values.api_key)}
                  onChange={(event) => set("api_key", event.target.value)}
                  placeholder="服务端加密保存"
                />
              </Field>
              <Field label="作用域" full>
                <select className="j-input" value={String(values.scope)} onChange={(e) => set("scope", e.target.value)}>
                  <option value="instance">整个实例</option>
                  {data.organizations.map((o) => (
                    <option key={o.id} value={`organization:${o.slug}`}>
                      组织 · {o.name}
                    </option>
                  ))}
                  {data.repositories.map((r) => (
                    <option key={r.id} value={`repository:${r.owner}/${r.name}`}>
                      仓库 · {r.owner}/{r.name}
                    </option>
                  ))}
                </select>
              </Field>
            </>
          )}
        </div>
        {(identityError || error) && (
          <p role="alert" className="max-h-24 overflow-auto px-6 pb-3 text-sm text-[var(--bad)]">
            {identityError || error}
          </p>
        )}
        <div className="flex justify-end gap-2 border-t px-6 py-3.5" style={{ borderColor: "var(--line2)" }}>
          <button type="button" disabled={saving} className="j-btn" onClick={onClose}>
            取消
          </button>
          <button
            disabled={
              saving ||
              checking ||
              (type === "task" && !values.repository) ||
              (type === "server" && !identify && !window.isSecureContext)
            }
            className="j-btn j-btn-primary"
            type="submit"
          >
            {checking
              ? "连接中…"
              : identify
                ? "读取服务器身份"
                : saving
                  ? "创建中…"
                  : type === "server"
                    ? "登录并添加"
                    : type === "model" && data.identity?.is_superadmin
                      ? "保存并选择适配方案"
                      : "创建"}
          </button>
        </div>
      </form>
    </div>
  );
}
function Field({ label, children, full = false }: { label: string; children: ReactNode; full?: boolean }) {
  return (
    <label
      className={`${full ? "col-span-full max-[620px]:col-span-1" : ""} flex flex-col gap-1.5 text-xs font-semibold text-[var(--muted)]`}
    >
      {label}
      {children}
    </label>
  );
}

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
  const [loaded, setLoaded] = useState(false);
  const [detailError, setDetailError] = useState("");
  const [formError, setFormError] = useState("");
  const [saving, setSaving] = useState(false);
  const loadVersion = useRef(0);
  const runVersion = useRef(0);
  const prVersion = useRef(0);
  const [filter, setFilter] = useState("");
  const [mustChangePassword, setMustChangePassword] = useState(false);

  const readRoute = useCallback(() => {
    const raw = window.location.hash.slice(1).split("?")[0] || "/";
    try {
      decodeURIComponent(raw);
      setPath(raw);
    } catch {
      setPath("/404");
    }
    setModal(null);
    setFormError("");
    setDetailError("");
    window.scrollTo(0, 0);
    setFilter("");
  }, []);

  const api = useCallback(async <T,>(endpoint: string, options: RequestInit = {}): Promise<T> => {
    const headers = new Headers(options.headers);
    headers.set("accept", "application/json");
    if (options.body) headers.set("content-type", "application/json");
    const currentToken = localStorage.getItem("jewel_token");
    if (currentToken) headers.set("authorization", `Bearer ${currentToken}`);
    let early: Promise<Response | null> | null | undefined;
    if (endpoint === "/api/v1/bootstrap") {
      early = window.jewelBootstrap?.(currentToken);
      delete window.jewelBootstrap;
    }
    const response = (await early) ?? (await fetch(endpoint, { ...options, headers }));
    const body = await response.json().catch(() => ({}));
    if (!response.ok) {
      if (
        response.status === 401 &&
        body.error === "authentication required" &&
        currentToken === localStorage.getItem("jewel_token")
      ) {
        setData(EMPTY_DATA);
        setModal(null);
        setDetail(null);
        setPrDetail(null);
        setToken("");
        if (currentToken) localStorage.removeItem("jewel_token");
        window.location.hash = "/login";
      }
      throw new Error(typeof body.error === "string" ? body.error : `HTTP ${response.status}`);
    }
    return body as T;
  }, []);

  const load = useCallback(async () => {
    const version = ++loadVersion.current;
    const session = localStorage.getItem("jewel_token");
    try {
      const snapshot = await api<DataState>("/api/v1/bootstrap", { signal: AbortSignal.timeout(12000) });
      if (version !== loadVersion.current || session !== localStorage.getItem("jewel_token")) return;
      if (!snapshot.status) throw new Error("加载失败，请重试。");
      setData(snapshot);
      setMustChangePassword(false);
      setApiError(null);
      if (window.location.hash === "#/login") window.location.hash = "/";
    } catch (error) {
      if (version !== loadVersion.current) return;
      const message = error instanceof Error ? error.message : "API 请求失败";
      const authenticationError = message.includes("authentication") || message.includes("401");
      const passwordChangeRequired = message.includes("password change required");
      setMustChangePassword(passwordChangeRequired);
      setApiError(
        authenticationError
          ? "请使用管理员账号登录，或使用部署令牌连接。"
          : passwordChangeRequired
            ? "请先修改首次登录凭据。"
            : message,
      );
      if (passwordChangeRequired && window.location.hash !== "#/settings") window.location.hash = "#/settings";
      else if (authenticationError && window.location.hash !== "#/login") window.location.hash = "#/login";
    } finally {
      if (version === loadVersion.current) setLoaded(true);
    }
  }, [api]);

  const loadRun = useCallback(
    async (id: string, signal?: AbortSignal) => {
      const version = ++runVersion.current;
      const url = `/api/v1/runs/${encodeURIComponent(id)}`;
      try {
        const [run, jobs, takeover] = await Promise.all([
          api<Run>(url, { signal }),
          api<{ items: Job[] }>(`${url}/jobs`, { signal }),
          api<{ takeover: RunTakeover | null }>(`${url}/takeover`, { signal }),
        ]);
        if (!signal?.aborted && runVersion.current === version) {
          setData((current) => ({ ...current, runs: current.runs.map((item) => (item.id === id ? run : item)) }));
          setDetail((current) =>
            current?.run.id === id
              ? { ...current, run, jobs: jobs.items, takeover: takeover.takeover, refreshError: undefined }
              : current,
          );
        }
      } catch (e) {
        if (!signal?.aborted && runVersion.current === version)
          setDetail((current) => (current?.run.id === id ? { ...current, refreshError: String(e) } : current));
      }
    },
    [api],
  );
  const loadPr = useCallback(
    async (id: string) => {
      const version = ++prVersion.current;
      const active = () =>
        prVersion.current === version && window.location.hash.split("?")[0] === `#/pr/${encodeURIComponent(id)}`;
      try {
        const [pullRequest, reviews, pool] = await Promise.all([
          api<PullRequest>(`/api/v1/pull-requests/${encodeURIComponent(id)}`),
          api<{ items: Review[] }>(`/api/v1/pull-requests/${encodeURIComponent(id)}/reviews`),
          api<MergePool>(`/api/v1/pull-requests/${encodeURIComponent(id)}/merge-pool`),
        ]);
        if (!active()) return;
        setDetailError("");
        setPrDetail({ pullRequest, reviews: reviews.items, pool });
        setData((d) => ({ ...d, pullRequests: d.pullRequests.map((p) => (p.id === id ? pullRequest : p)) }));
      } catch (error) {
        if (!active()) return;
        setDetailError(String(error));
        setPrDetail((current) => (current?.pullRequest.id === id ? { ...current, refreshError: String(error) } : null));
      }
    },
    [api],
  );

  useEffect(() => {
    const storedToken = localStorage.getItem("jewel_token") || "";
    const storedTheme = localStorage.getItem("jewel_theme");
    setToken(storedToken);
    if (storedTheme === "dark") setTheme("dark");
    const finish = finishOAuth(api);
    readRoute();
    const changed = (event: StorageEvent) => {
      if (event.key === "jewel_token" || event.key === null) location.reload();
    };
    window.addEventListener("storage", changed);
    window.addEventListener("hashchange", readRoute);
    if (finish)
      void finish.catch(async (e) => {
        if (storedToken) await load();
        setApiError(e instanceof Error ? e.message : "授权失败");
        setLoaded(true);
      });
    else if (storedToken) void load();
    else setLoaded(true);
    return () => {
      window.removeEventListener("storage", changed);
      window.removeEventListener("hashchange", readRoute);
    };
  }, [api, load, readRoute]);
  useEffect(() => {
    if (!loaded && !token) return;
    document.documentElement.dataset.theme = theme;
    localStorage.setItem("jewel_theme", theme);
  }, [theme, loaded, token]);
  useEffect(() => {
    if (token && data.status && path.startsWith("/run/")) {
      const id = decodeURIComponent(path.slice(5));
      setDetail(null);
      const controller = new AbortController();
      const { signal } = controller;
      const url = `/api/v1/runs/${encodeURIComponent(id)}`;
      let stop: (() => void) | undefined;
      let refresh: number | undefined;
      void (async () => {
        try {
          const [{ items }, run, jobs, takeover] = await Promise.all([
            api<{ items: RunEvent[] }>(`${url}/events`, { signal }),
            api<Run>(url, { signal }),
            api<{ items: Job[] }>(`${url}/jobs`, { signal }),
            api<{ takeover: RunTakeover | null }>(`${url}/takeover`, { signal }),
          ]);
          if (signal.aborted) return;
          setDetail({ run, events: items, jobs: jobs.items, takeover: takeover.takeover });
          stop = subscribe<RunEvent>(`${url}/events/stream`, items.at(-1)?.sequence ?? -1, (rows) => {
            setDetail((current) =>
              current?.run.id === id ? { ...current, events: current.events.concat(rows) } : current,
            );
            if (refresh === undefined)
              refresh = window.setTimeout(() => {
                refresh = undefined;
                void loadRun(id, signal);
              }, 250);
          });
        } catch (error) {
          if (!signal.aborted) setDetailError(String(error));
        }
      })();
      const timer = window.setInterval(() => {
        if (!document.hidden) void loadRun(id, signal);
      }, 10000);
      return () => {
        window.clearInterval(timer);
        controller.abort();
        stop?.();
        window.clearTimeout(refresh);
      };
    }
    setDetail(null);
    return undefined;
  }, [api, loadRun, path, token, !!data.status]);
  useEffect(() => {
    if (token && data.status && path.startsWith("/pr/")) void loadPr(decodeURIComponent(path.slice(4)));
    else setPrDetail(null);
  }, [loadPr, path, token, !!data.status]);
  useEffect(() => {
    if (!modal) {
      setFormError("");
      setTokenInput("");
      return;
    }
    const dismiss = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !saving) setModal(null);
    };
    document.body.style.overflow = "hidden";
    window.addEventListener("keydown", dismiss);
    return () => {
      document.body.style.overflow = "";
      window.removeEventListener("keydown", dismiss);
    };
  }, [modal, saving]);

  const saveToken = () => {
    const next = tokenInput.trim();
    setData(EMPTY_DATA);
    setLoaded(false);
    localStorage.setItem("jewel_token", next);
    setToken(next);
    setModal(null);
    void load();
  };
  const login = async (username: string, password: string) => {
    try {
      const result = await api<AuthResult>("/api/v1/auth/login", {
        method: "POST",
        body: JSON.stringify({ username, password }),
      });
      localStorage.setItem("jewel_token", result.token);
      setToken(result.token);
      setLoaded(false);
      setMustChangePassword(result.must_change_password);
      setApiError(null);
      if (result.must_change_password) window.location.hash = "#/settings";
      else if (window.location.hash === "#/login") window.location.hash = "#/";
      await load();
    } catch (error) {
      setApiError(error instanceof Error ? error.message : "登录失败");
    }
  };
  const changePassword = async (username: string, password: string) => {
    try {
      await api("/api/v1/auth/change-password", { method: "POST", body: JSON.stringify({ username, password }) });
      setMustChangePassword(false);
      setApiError(null);
      window.location.hash = "#/";
      await load();
    } catch (error) {
      setApiError(error instanceof Error ? error.message : "修改凭据失败");
    }
  };
  const submit = async (type: "task" | "repo" | "server" | "model", payload: FormPayload) => {
    if (saving) return;
    setSaving(true);
    setFormError("");
    let destination =
      type === "repo" ? `#/r/${payload.owner}~${payload.name}` : type === "server" ? "#/servers" : "#/models";
    try {
      if (type === "task") {
        const [owner, repository] = String(payload.repository || "").split("/");
        if (payload.merge_policy === "auto" || payload.mode === "group") {
          const bindings = await api<{ items: ModelSelection[] }>(
            `/api/v1/repositories/${encodeURIComponent(owner)}/${encodeURIComponent(repository)}/models`,
          );
          const coder = bindings.items.find((m) => m.role === "coder");
          if (!coder && payload.mode === "group") throw new Error("请先在仓库设置中绑定工作模型，再创建群组任务。");
          if (
            payload.merge_policy === "auto" &&
            (!coder || !bindings.items.some((m) => m.role === "reviewer" && m.model_id !== coder.model_id))
          )
            throw new Error("请先在仓库设置中绑定不同的工作和审校模型，再选择自动合并。");
        }
        const task = await api<Task>("/api/v1/tasks", {
          method: "POST",
          body: JSON.stringify({
            owner,
            repository,
            title: payload.title,
            description: payload.description,
            mode: payload.mode ?? "single",
            merge_policy: payload.merge_policy ?? "human_required",
            max_rework: 2,
          }),
        });
        const created = await api<Run>(`/api/v1/tasks/${task.id}/runs`, {
          method: "POST",
          body: JSON.stringify(
            task.mode === "group" && payload.tester_harness ? { tester_harness: payload.tester_harness } : {},
          ),
        });
        destination = `#/run/${created.id}`;
      }
      if (type === "repo")
        await api("/api/v1/repositories", {
          method: "POST",
          body: JSON.stringify({
            owner: payload.owner,
            name: payload.name,
            visibility: payload.visibility || "private",
            default_branch: "main",
          }),
        });
      if (type === "server") {
        const { name, host, port, user, region, role, capacity, host_key_fingerprint, host_key_confirmed, login } =
          payload;
        const row = await api<Server>("/api/v1/servers", {
          method: "POST",
          body: JSON.stringify({
            name,
            host,
            port,
            user,
            region,
            role,
            capacity,
            host_key_fingerprint,
            host_key_confirmed,
            login,
          }),
        });
        setModal(null);
        window.location.hash = destination;
        await load();
        try {
          await probeServer(row.id);
        } catch {
          setApiError("已添加服务器，但能力探测失败。请确认已安装 ~/.jewel/bin/jewel-node 后重试。");
        }
        return;
      }
      if (type === "model") {
        const created = await api<Model>("/api/v1/models", { method: "POST", body: JSON.stringify(payload) });
        if (data.identity?.is_superadmin) destination = `#/models/${created.id}/adapt`;
      }
      setModal(null);
      await load();
      window.location.hash = destination;
    } catch (error) {
      setFormError(error instanceof Error ? error.message : "操作失败");
    } finally {
      setSaving(false);
    }
  };
  const transition = async (id: string, state: string) => {
    try {
      if (state === "Cancelled" && !window.confirm("确认取消此 Run？此操作无法撤销。")) return;
      if (state === "dispatch") await api(`/api/v1/runs/${encodeURIComponent(id)}/dispatch`, { method: "POST" });
      else
        await api(`/api/v1/runs/${encodeURIComponent(id)}/transition`, {
          method: "POST",
          body: JSON.stringify({ state, message: `界面操作：${state}` }),
        });
      await load();
      await loadRun(id);
    } catch (error) {
      setApiError(error instanceof Error ? error.message : "状态更新失败");
    }
  };
  const takeover = async (id: string) => {
    try {
      await api(`/api/v1/runs/${encodeURIComponent(id)}/takeover`, {
        method: "POST",
        body: JSON.stringify({ holder: data.identity?.user.username, lease_seconds: 1800 }),
      });
      await load();
      await loadRun(id);
    } catch (error) {
      setApiError(error instanceof Error ? error.message : "takeover failed");
    }
  };
  const returnTakeover = async (id: string) => {
    const note = window.prompt("归还工作区，填写交接备注（可选）", "");
    if (note === null) return;
    try {
      await api(`/api/v1/runs/${encodeURIComponent(id)}/takeover/return`, {
        method: "POST",
        body: JSON.stringify({ holder: data.identity?.user.username, note, diff_summary: "" }),
      });
      await load();
      await loadRun(id);
    } catch (error) {
      setApiError(error instanceof Error ? error.message : "return failed");
    }
  };
  const review = async (id: string, decision: string, body: string, { source_oid, target_oid }: DiffSummary) => {
    await api(`/api/v1/pull-requests/${encodeURIComponent(id)}/reviews`, {
      method: "POST",
      body: JSON.stringify({ source_oid, target_oid, decision, body }),
    });
    await loadPr(id);
  };
  const merge = async (id: string) => {
    await api(`/api/v1/pull-requests/${encodeURIComponent(id)}/merge`, { method: "POST", body: "{}" });
    await load();
    await loadPr(id);
  };
  const probeServer = async (id: string) => {
    try {
      return await api<Probe>(`/api/v1/servers/${encodeURIComponent(id)}/probe`, { method: "POST", body: "{}" });
    } finally {
      await load();
    }
  };

  const tokenDialog = modal === "token" && (
    <TokenModal value={tokenInput} setValue={setTokenInput} onClose={() => setModal(null)} onSave={saveToken} />
  );
  if (loaded && !token)
    return (
      <main className="px-4">
        <LoginPage api={api} onLogin={login} onToken={() => setModal("token")} error={apiError} />
        {tokenDialog}
      </main>
    );
  const username = data.identity?.user.username || (data.status ? "API 令牌" : "");
  const settings = (
    <SettingsPage
      api={data.identity ? api : undefined}
      sshEnabled={!!data.status?.git_ssh}
      theme={theme}
      onTheme={() => setTheme(theme === "dark" ? "light" : "dark")}
      onToken={() => setModal("token")}
      username={username}
      mustChangePassword={mustChangePassword}
      onChangePassword={changePassword}
    />
  );
  const notice = apiError && (
    <div
      role="alert"
      className="mb-4 flex items-center gap-2 rounded-xl bg-[var(--bad-soft)] p-3 text-sm text-[var(--bad)]"
    >
      <span className="flex-1 break-words">{apiError}</span>
      <button className="j-btn j-btn-sm" onClick={() => void load()}>
        刷新
      </button>
      <button aria-label="关闭提示" onClick={() => setApiError(null)}>
        ×
      </button>
    </div>
  );
  if (mustChangePassword)
    return (
      <main className="mx-auto max-w-3xl p-5">
        {notice}
        {settings}
        {tokenDialog}
      </main>
    );
  let content: ReactNode;
  if (!data.status) content = apiError ? null : <PageSkeleton />;
  else if (path === "/") content = <Dashboard data={data} onNewTask={() => setModal("task")} username={username} />;
  else if (path === "/runs")
    content = <RunsPage data={data} onNewTask={() => setModal("task")} filter={filter} setFilter={setFilter} />;
  else if (path.startsWith("/run/"))
    content = detailError ? (
      <Empty title="无法读取 Run" detail={detailError} />
    ) : !detail || detail.run.id !== decodeURIComponent(path.slice(5)) ? (
      <PageSkeleton />
    ) : (
      <RunDetailPage
        key={detail.run.id}
        detail={detail}
        data={data}
        api={api}
        onTransition={transition}
        onTakeover={takeover}
        onReturnTakeover={returnTakeover}
      />
    );
  else if (path === "/repos") content = <RepositoriesPage data={data} onNewRepo={() => setModal("repo")} />;
  else if (path === "/imports" || path.startsWith("/imports/"))
    content = <ImportPage key={path} api={api} id={path.split("/")[2]} refresh={load} />;
  else if (path.startsWith("/r/"))
    content = (
      <RepositoryPage
        key={path.split("/")[2]}
        onCreated={(pr) => {
          setData((current) => ({ ...current, pullRequests: [pr, ...current.pullRequests] }));
          window.location.hash = `/pr/${encodeURIComponent(pr.id)}`;
        }}
        slug={path.slice(3)}
        data={data}
        onNewTask={() => setModal("task")}
        onModal={(next) => setModal(next)}
        api={api}
      />
    );
  else if (path.startsWith("/pr/"))
    content =
      detailError && prDetail?.pullRequest.id !== decodeURIComponent(path.slice(4)) ? (
        <Empty title="无法读取拉取请求" detail={detailError} />
      ) : prDetail?.pullRequest.id !== decodeURIComponent(path.slice(4)) ? (
        <PageSkeleton />
      ) : (
        <PullRequestPage
          key={prDetail.pullRequest.id}
          admin={!!data.identity?.is_superadmin}
          reload={loadPr}
          detail={prDetail}
          onReview={review}
          onMerge={merge}
          api={api}
        />
      );
  else if (path === "/servers")
    content = <ServersPage data={data} onAdd={() => setModal("server")} onProbe={probeServer} />;
  else if (path === "/servers/proxy")
    content = data.identity?.is_superadmin ? (
      <ProxyPanel api={api} servers={data.servers} />
    ) : (
      <Empty title="需要超级管理员权限" />
    );
  else if (/^\/servers\/[^/]+\/engine$/.test(path)) {
    const server = data.servers.find((s) => s.id === path.split("/")[2] && s.role === "deploy");
    content =
      server && data.identity?.is_superadmin ? (
        <EnginePanel key={server.id} server={server} api={api} />
      ) : (
        <Empty title="无法访问部署机" detail="请检查服务器状态和管理员权限。" />
      );
  } else if (path === "/models" || /^\/models\/[^/]+\/adapt$/.test(path))
    content = (
      <ModelsPage api={api} data={data} setup={path.split("/")[2]} onAdd={() => setModal("model")} reload={load} />
    );
  else if (path === "/deploys") content = <DeploymentsPage data={data} />;
  else if (path === "/admin") content = <AdminPage api={api} data={data} />;
  else if (path === "/settings" || path === "/login") content = settings;
  else if (path === "/setup") content = <SetupPage onToken={() => setModal("token")} />;
  else if (path === "/states") content = <StatesPage />;
  else
    content = (
      <Empty
        title="页面不存在"
        detail="请从左侧导航返回工作台。"
        action={
          <a className="j-btn j-btn-primary j-btn-sm" href="#/">
            返回工作台
          </a>
        }
      />
    );

  return (
    <Layout
      path={path}
      onNewTask={() => data.status && setModal("task")}
      onToken={() => setModal("token")}
      onNotifications={() => data.status && setModal("notifications")}
      onTheme={() => setTheme(theme === "dark" ? "light" : "dark")}
      theme={theme}
      data={data}
      username={username}
    >
      {notice}
      {content}
      {tokenDialog}
      {modal && ["task", "repo", "server", "model"].includes(modal) && (
        <FormModal
          api={api}
          type={modal as FormModalName}
          initialRepo={path.startsWith("/r/") ? decodeURIComponent(path.split("/")[2]).replace("~", "/") : undefined}
          error={formError}
          saving={saving}
          data={data}
          onClose={() => setModal(null)}
          onSubmit={(payload) => void submit(modal as FormModalName, payload)}
        />
      )}
      {(modal === "clone" || modal === "notifications") && (
        <UtilityModal type={modal} data={data} path={path} onClose={() => setModal(null)} />
      )}
    </Layout>
  );
}
