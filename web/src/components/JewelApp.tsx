// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import {
  useLanguage,
  type Message,
  type Translator,
  asError,
  useErrorText,
  useFeedback,
  LanguagePicker,
  LanguageProvider,
  ApiError,
  MessageError,
  parseDate,
} from "../i18n";
import {
  Component,
  FormEvent,
  ReactNode,
  Suspense,
  lazy,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { Icon, type IconName } from "./Icon";
import type { DiskSample } from "./NodeDisk";
import { subscribe, type ReplayState } from "./replay";
import { finishOAuth, saveSession, sessionToken } from "./session";
import { requestId } from "./requestId";
import type { RunTab } from "./RunPanels";
import "./run-panels.css";
import { collectTools } from "./toolHistory";
import type { GroupEventData } from "./GroupHistory";
import type { TakeoverAction, TakeoverPreview } from "./TakeoverDialog";
import type { Workspace } from "./WorkspaceEditor";
import type { Anchor, DiffFile, Review } from "./ReviewDiff";
import { InstallApp, useInstallApp } from "./InstallApp";
import { InboxDialog, InboxLink, useInbox, type Inbox } from "./Inbox";
import type { Grant } from "./ServerAccess";
import { type Origin, attribution } from "./attribution";

// Preserve the generic row type across React.lazy's component boundary.
const VirtualLog = lazy(() =>
  import("./VirtualLog").then((m) => ({ default: m.VirtualLog })),
) as typeof import("./VirtualLog").VirtualLog;
const loadPanels = () => import("./RunPanels").then((m) => ({ default: m.RunPanels }));
const RunPanels = lazy(loadPanels);
const RunTools = lazy(() => import("./RunTools").then((m) => ({ default: m.RunTools })));
const RunGuidance = lazy(() => import("./RunGuidance"));
const TakeoverDialog = lazy(() => import("./TakeoverDialog"));
const TaskDialog = lazy(() => import("./TaskDialog"));
const loadKeys = () => import("./PersonalKeys").then((m) => ({ default: m.PersonalKeys }));
const PersonalKeys = lazy(loadKeys);
const OAuthAdmin = lazy(() => import("./OAuthPanel").then((m) => ({ default: m.OAuthAdmin })));
const OAuthButtons = lazy(() => import("./OAuthPanel").then((m) => ({ default: m.OAuthButtons })));
const RepositoryChecks = lazy(() => import("./RepositoryChecks"));
const RetryGroup = lazy(() => import("./RetryGroup"));
const DeploymentDetail = lazy(() => import("./DeploymentDetail"));
const NodeDisk = lazy(() => import("./NodeDisk").then((m) => ({ default: m.NodeDisk })));
const ProbeHistory = lazy(() => import("./ProbeHistory").then((m) => ({ default: m.ProbeHistory })));
const ServerStorage = lazy(() => import("./ProbeHistory").then((m) => ({ default: m.ServerStorage })));
const MemberForm = lazy(() => import("./ServerAccess").then((m) => ({ default: m.MemberForm })));
const DataDisk = lazy(() => import("./ServerAccess").then((m) => ({ default: m.DataDisk })));
const WorkflowValues = lazy(() => import("./WorkflowValues"));
const ReleaseTarget = lazy(() => import("./ServerAccess").then((m) => ({ default: m.ReleaseTarget })));
const ServerAccess = lazy(() => import("./ServerAccess").then((m) => ({ default: m.ServerAccess })));
const WorkspaceEditor = lazy(() => import("./WorkspaceEditor"));
const RepoFile = lazy(() => import("./RepoFile"));
const NewFile = lazy(() => import("./NewFile"));
const CodeSearch = lazy(() => import("./CodeSearch"));
const GroupHistory = lazy(() => import("./GroupHistory").then((m) => ({ default: m.GroupHistory })));
const ReviewDiff = lazy(() => import("./ReviewDiff").then((m) => ({ default: m.ReviewDiff })));
const ReviewBody = lazy(() => import("./ReviewDiff").then((m) => ({ default: m.ReviewBody })));
const HarnessPanel = lazy(() => import("./HarnessPanel").then((m) => ({ default: m.HarnessPanel })));
const EnginePanel = lazy(() => import("./EnginePanel").then((m) => ({ default: m.EnginePanel })));
const ProxyPanel = lazy(() => import("./ProxyPanel").then((m) => ({ default: m.ProxyPanel })));
const ImportPage = lazy(() => import("./ImportPage").then((m) => ({ default: m.ImportPage })));
const HistoricalPull = lazy(() => import("./ImportPage").then((m) => ({ default: m.HistoricalPull })));

export type Repository = {
  id: string;
  owner: string;
  name: string;
  default_branch: string;
  visibility: string;
  created_at: string;
};
type TreeEntry = { name: string; kind: string; mode: string; object_id: string };
export type Api = <T>(path: string, init?: RequestInit) => Promise<T>;
declare global {
  interface Window {
    jewelBootstrap?: (token: string | null) => Promise<Response | null> | null;
  }
}
export type ModelSelection = { role: string; model_id: string; model: string; protocol: string; harness: string };
type NodeUpdate = { installed_sha256: string; bundled_sha256: string };
type ProbeAction = "probe" | "install" | NodeUpdate;
type Probe = {
  node: DiskSample & {
    os: string;
    arch: string;
    version?: string;
    parallelism?: number | null;
    memory_total_bytes?: number | null;
    user_namespace?: boolean | null;
    systemd_user?: boolean | null;
    agent_runtime?: boolean | null;
    agent_sandbox?: number;
    git: boolean;
    git_build?: number;
    docker: boolean;
    podman: boolean;
    bubblewrap: boolean;
    job_sandbox?: number;
    job_deadline?: number;
    job_env_pipe?: number;
  };
  link: { rtt_us: number; bytes_per_second: number } | null;
};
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
type Run = {
  id: string;
  task_id: string;
  state: string;
  rework_count: number;
  created_at: string;
  updated_at: string;
  can_control?: boolean;
  can_resume?: boolean;
  takeover_preview?: TakeoverPreview;
  guidance?: { attempt: string; roles: string[] };
};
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
  workspace_attempt?: string;
};
type Job = {
  grouped?: boolean;
  trusted?: boolean;
  id: string;
  merge_oid?: string;
  dispatch_oid?: string;
  run_oid?: string;
  schedule_oid?: string;
  push_oid?: string;
  push_branch?: string;
  check_pr_id?: string;
  check_source_oid?: string;
  check_target_oid?: string;
  scheduled_at?: number;
  state_version: number;
  max_attempts: number;
  attempts: number;
  timeout_minutes: number;
  attempt_deadline: number | null;
  workflow_deadline: number | null;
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
type JobList = { items: Job[] };
type JobPage = JobList & {
  workflow_grant?: WorkflowTarget & { path: string; revoked: boolean; attached: boolean };
  post_merge_discovery?: string;
  counts: Record<string, number>;
  workers: string[];
  queued: boolean;
  newer: boolean;
  older: boolean;
  missing: boolean;
};
type JobWindow = { level?: string; before?: string; after?: string; focus?: string };

function useJobHistory(api: Api, run: Run, initial: string) {
  const [query, go] = useState<JobWindow>(initial ? { focus: initial } : {});
  const reading = useRef<{ query: JobWindow; first: string } | undefined>(undefined);
  const [result, setResult] = useState<{ query: JobWindow; page: JobPage }>();
  const [failure, setFailure] = useState<JobWindow>();
  const [version, retry] = useState(0);
  useEffect(() => {
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]);
    // Keep an open log in view even when a full matrix arrives between refreshes.
    const pin = reading.current;
    const params = new URLSearchParams({ limit: "25", ...query });
    if (pin?.query === query) {
      params.delete("before");
      params.delete("after");
      params.set("focus", pin.first);
    }
    void api<JobPage>(`/api/v1/runs/${encodeURIComponent(run.id)}/jobs?${params}`, { signal })
      .then((page) => {
        if (controller.signal.aborted) return;
        if (!Array.isArray(page.items) || !page.counts || !Array.isArray(page.workers)) throw new Error();
        setResult({ query, page });
        setFailure(undefined);
      })
      .catch((error) => {
        if (controller.signal.aborted) return;
        if (error instanceof ApiError && [401, 403, 404].includes(error.status)) setResult(undefined);
        setFailure(query);
      });
    return () => controller.abort();
  }, [api, run, query, version]);
  return {
    page: result?.query === query ? result.page : undefined,
    failed: failure === query,
    query,
    go,
    reading,
    retry: () => {
      setFailure(undefined);
      retry((n) => n + 1);
    },
  };
}
type JobLog = { job_id: string; sequence: number; stream: string; content: string; created_at: string };
type JobArtifact = { digest: string; size: number; media_type: string; retention_until: string; created_at: string };
export type Server = {
  permissions?: Grant;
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
  last_probe?: Probe | null;
  probed_at?: string | null;
};
const agentWorker = (s: Server) =>
  s.role === "worker" && s.status === "ready" && !!s.host_key_confirmed && s.last_probe?.node.agent_sandbox === 1;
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
export type Deployment = {
  id: string;
  run_id: string | null;
  server_id: string;
  revision: string;
  state: string;
  health: string;
  rollback_revision?: string | null;
  created_at: string;
  updated_at: string;
};
type PullRequest = Origin & {
  publication?: { run_id: string; source_oid: string; checkpoint: string };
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
  path_approvals?: {
    invalid?: boolean;
    error?: string;
    conflict?: boolean;
    items?: { pattern: string; username: string; platform: boolean; approved: boolean }[];
  };
  merge_oid?: string;
  source_branch: string;
  target_branch: string;
  source_oid: string;
  target_oid: string;
  patch: string;
  files: DiffFile[];
};
type Status = { name: string; status: string; version: string; git_ssh?: { port: number; fingerprint: string } | null };
type User = { id: string; username: string; display_name: string; kind: string; created_at: string };
type AuthResult = { token: string; user: User; is_superadmin: boolean; must_change_password: boolean };
type FormModalName = "repo" | "server" | "model";
type ModalName = FormModalName | "task" | "token" | "clone" | "notifications";

type DataState = {
  inbox: Inbox | null;
  identity: Omit<AuthResult, "token"> | null;
  status: Status | null;
  repositories: Repository[];
  tasks: Task[];
  runs: Run[];
  servers: Server[];
  models: Model[];
  deployments: Deployment[];
  deploymentCounts: { total: number; finished: number; succeeded: number };
  pullRequests: PullRequest[];
  users: User[];
  organizations: { id: string; slug: string; name: string }[];
};
type LeaseState = { takeover: RunTakeover | null; workspace?: Workspace };
type DetailState =
  | (LeaseState & {
      run: Run;
      events: RunEvent[];
      stream?: ReplayState;
      refreshError?: Error;
    })
  | null;
type MergePool = {
  run_id: string | null;
  state?: string;
  held?: boolean;
  candidate: null | {
    position: number | null;
    awaiting_signatures?: boolean;
    source_oid: string;
    target_oid: string;
    job_id: string | null;
    job_state: string | null;
    tree_oid: string | null;
  };
};
type PrDetailState = { pullRequest: PullRequest; reviews: Review[]; pool: MergePool; refreshError?: Error } | null;

const EMPTY_DATA: DataState = {
  inbox: null,
  identity: null,
  status: null,
  repositories: [],
  tasks: [],
  runs: [],
  servers: [],
  models: [],
  deployments: [],
  deploymentCounts: { total: 0, finished: 0, succeeded: 0 },
  pullRequests: [],
  users: [],
  organizations: [],
};
const phaseNames = ["Created", "Queued", "Planning", "Working", "PR", "Review", "Merge", "Deploy"];
const navItems = [
  ["/", "home", "dashboard"],
  ["/repos", "book", "repositories"],
  ["/runs", "play", "runs"],
  ["/servers", "server", "servers"],
  ["/models", "cpu", "models"],
  ["/deploys", "cloud", "deployments"],
  ["/admin", "shield", "admin"],
] as const;

function navigation(data: DataState) {
  return data.identity?.is_superadmin === false ? navItems.filter(([href]) => href !== "/admin") : navItems;
}

function shortId(value: string) {
  return value ? value.slice(0, 8) : "—";
}
function statusKind(value: string) {
  if (
    [
      "Succeeded",
      "succeeded",
      "Completed",
      "healthy",
      "online",
      "ready",
      "Merged",
      "Approved",
      "merged",
      "approved",
      "approve",
    ].includes(value)
  )
    return "ok";
  if (["NeedsHuman", "Paused", "Review", "pending", "degraded", "awaiting_approval"].includes(value)) return "warn";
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
// Repository check batches have a server-generated namespace. Display the
// workflow path and matrix instance, while keeping the exact job ID for logs.
export function jobInstance(key: string) {
  return key.replace(/^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}:/, "");
}
function jobMeta(job: Job, { tr, term }: Translator) {
  try {
    const needs = JSON.parse(job.needs) as string[];
    const matrix = JSON.parse(job.matrix) as Record<string, string>;
    const parts = [
      needs.length ? tr("dependsOn") + needs.map(jobInstance).join(tr("listSeparator")) : tr("noDependencies"),
    ];
    if (jobInstance(job.job_key) !== job.job_key) parts.unshift(job.workflow_name);
    if (job.merge_oid) parts.unshift(`${tr("mergeCommit")} ${job.merge_oid.slice(0, 8)}`);
    if (job.dispatch_oid) parts.unshift(`${tr("manualWorkflow")} · ${job.dispatch_oid.slice(0, 8)}`);
    if (job.run_oid) parts.unshift(`${tr("runBaseline")} · ${job.run_oid.slice(0, 8)}`);
    if (job.schedule_oid) parts.unshift(`${tr("scheduledVersion")} · ${job.schedule_oid.slice(0, 8)}`);
    if (job.push_oid) parts.unshift(`${tr("pushVersion")} · ${job.push_branch} · ${job.push_oid.slice(0, 8)}`);
    if (job.check_pr_id) parts.unshift(`${tr("repoChecks")} · ${shortId(job.check_source_oid ?? "")}`);
    const values = Object.entries(matrix).map(([key, value]) => key + "=" + value);
    if (values.length) parts.push(values.join(" · "));
    parts.push(term(job.trust_level));
    return parts.join(" · ");
  } catch {
    return term(job.trust_level);
  }
}

export function Chip({ value, pulse = false }: { value: string; pulse?: boolean }) {
  const { term } = useLanguage();
  const kind = statusKind(value);
  return (
    <span className={`j-chip j-chip-${kind}`}>
      {pulse && <i className="j-pulse h-1.5 w-1.5 rounded-full bg-current" />} {term(value)}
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
  const { tr, term } = useLanguage();
  const input = useRef<HTMLInputElement>(null);
  const [query, setQuery] = useState("");
  const [open, setOpen] = useState(false);
  const [index, setIndex] = useState(0);
  useEffect(() => {
    const shortcut = (e: KeyboardEvent) => {
      if (
        (e.ctrlKey || e.metaKey) &&
        e.key.toLowerCase() === "k" &&
        !document.querySelector('[role="dialog"],dialog[open]')
      ) {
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
      ...navigation(data).map(([href, , label]) => ({ href, label: tr(label), group: tr("navigation") })),
      { href: "/settings", label: tr("personalSettings"), group: tr("navigation") },
      ...data.repositories.map((r) => ({
        href: `/r/${r.owner}~${r.name}`,
        label: `${r.owner}/${r.name}`,
        group: tr("repositories"),
      })),
      ...data.runs.map((r) => ({
        href: `/run/${r.id}`,
        label: `${tasks.get(r.task_id)?.title ?? shortId(r.id)} · ${term(r.state)}`,
        group: tr("runs"),
      })),
      ...data.pullRequests.map((p) => ({
        href: `/pr/${p.id}`,
        label: `${p.repository_owner}/${p.repository_name} · ${p.title}`,
        group: tr("pullRequests"),
      })),
    ]
      .filter((r) => `${r.label} ${r.href} ${r.group}`.toLowerCase().includes(query.toLowerCase().trim()))
      .slice(0, 10);
  }, [query, data, tr, term]);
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
          aria-label={tr("globalSearch")}
          title={tr("searchRepositoriesRunsAndPullRequests")}
          placeholder={tr("search")}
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
              <small className="min-w-12 shrink-0 text-[var(--muted)]">{r.group}</small>
              <span className="truncate">{r.label}</span>
            </a>
          ))}
          {!results.length && <p className="p-3 text-sm text-[var(--muted)]">{tr("noMatches")}</p>}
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
  const { tr } = useLanguage();
  const [menu, setMenu] = useState(false);
  const menuButton = useRef<HTMLButtonElement>(null);
  useEffect(() => setMenu(false), [path]);
  const avatar = Array.from(username)[0]?.toUpperCase() || "J";
  const unread = data.inbox?.unread ?? 0;
  const active =
    path.startsWith("/r/") || path.startsWith("/imports")
      ? "/repos"
      : path.startsWith("/run")
        ? "/runs"
        : path.startsWith("/pr")
          ? "/repos"
          : path.startsWith("/deploys/")
            ? "/deploys"
            : path.startsWith("/servers/")
              ? "/servers"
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
          {navigation(data).map(([href, icon, label]) => (
            <a
              key={href}
              href={`#${href}`}
              className={`flex w-[68px] flex-col items-center gap-0.5 rounded-xl py-2 text-[11px] transition ${active === href ? "bg-[var(--brand-soft)] font-bold text-[var(--brand)]" : "text-[var(--muted)] hover:bg-[var(--bg2)] hover:text-[var(--text)]"}`}
            >
              <Icon name={icon} size={21} />
              <span>{tr(label)}</span>
            </a>
          ))}
        </nav>
        <div className="mt-auto flex flex-col items-center gap-2">
          <button
            className="grid h-9 w-9 place-items-center rounded-[10px] border bg-[var(--card)] text-[var(--muted)]"
            style={{ borderColor: "var(--line)" }}
            onClick={onTheme}
            aria-label={tr("switchTheme")}
          >
            <Icon name={theme === "dark" ? "sun" : "moon"} size={18} />
          </button>
          <a
            href="#/settings"
            title={username}
            aria-label={tr("personalSettings")}
            className="grid h-9 w-9 place-items-center rounded-full bg-linear-to-br from-orange-300 to-pink-400 font-bold text-white"
          >
            {avatar}
          </a>
        </div>
      </aside>
      <main className="min-w-0">
        <header
          className="sticky top-0 z-10 flex items-center gap-3 border-b px-7 py-3 backdrop-blur-xl max-[820px]:px-4 max-[420px]:gap-2 max-[420px]:px-3"
          style={{ borderColor: "var(--line2)", background: "color-mix(in srgb,var(--bg) 90%,transparent)" }}
        >
          <a href="#/" className="hidden shrink-0 items-center gap-1.5 font-bold max-[820px]:flex">
            <img src="/logo.svg" alt="" className="h-6 w-6 object-contain" /> Jewel
          </a>
          <QuickSearch data={data} />
          <div className="ml-auto">
            <LanguagePicker />
          </div>
          <div
            className="hidden max-[820px]:block"
            onBlur={(e) => {
              if (!e.currentTarget.contains(e.relatedTarget)) setMenu(false);
            }}
            onKeyDown={(e) => {
              if (e.key === "Escape" && menu) {
                menuButton.current?.focus();
                setMenu(false);
              }
            }}
          >
            <button
              ref={menuButton}
              className="relative grid size-11 place-items-center rounded-full bg-linear-to-br from-orange-300 to-pink-400 font-bold text-white"
              onClick={() => setMenu(!menu)}
              aria-label={tr("moreNavigation")}
              aria-expanded={menu}
            >
              {avatar}
              {unread > 0 && (
                <i className="absolute right-0 top-0 size-2 rounded-full bg-[var(--bad)] ring-2 ring-[var(--card)]" />
              )}
            </button>
            {menu && (
              <div
                className="j-card absolute right-3 top-14 flex max-h-[calc(100dvh-8rem)] w-48 flex-col gap-1 overflow-y-auto p-2 text-sm shadow-xl [&_a]:min-h-11 [&_button]:min-h-11"
                onClick={() => setMenu(false)}
              >
                <b className="truncate border-b border-[var(--line)] p-2">{username}</b>
                <button
                  className="flex items-center gap-2 p-2 text-left font-semibold"
                  onClick={() => {
                    menuButton.current?.focus();
                    onNewTask();
                  }}
                >
                  <Icon name="plus" size={16} />
                  {tr("newTask")}
                </button>
                <a className="p-2" href="#/settings">
                  {tr("personalSettings")}
                </a>
                <a className="p-2" href="#/deploys">
                  {tr("deploymentsLabel")}
                </a>
                {data.identity?.is_superadmin !== false && (
                  <a className="p-2" href="#/admin">
                    {tr("admin")}
                  </a>
                )}
                <button
                  className="flex min-h-11 items-center justify-between p-2 text-left"
                  onClick={() => {
                    menuButton.current?.focus();
                    onNotifications();
                  }}
                >
                  {tr("notifications")}
                  {unread > 0 && <span className="j-chip j-chip-run">{tr("inboxUnread", unread)}</span>}
                </button>
                <button className="p-2 text-left" onClick={onTheme}>
                  {tr("switchTheme")}
                </button>
              </div>
            )}
          </div>
          <div className="flex items-center gap-2 max-[820px]:hidden">
            <button className="j-btn j-btn-primary" onClick={onNewTask}>
              <Icon name="plus" size={16} />
              {tr("newTask")}
            </button>
            <button
              className="relative grid h-9 w-9 place-items-center rounded-[10px] border bg-[var(--card)] text-[var(--muted)]"
              style={{ borderColor: "var(--line)" }}
              aria-label={tr("notifications")}
              title={tr("inboxUnread", unread)}
              onClick={onNotifications}
            >
              <Icon name="bell" size={18} />
              {unread > 0 && <i className="absolute right-1.5 top-1 h-1.5 w-1.5 rounded-full bg-[var(--bad)]" />}
            </button>
            <button
              className="grid h-9 w-9 place-items-center rounded-[10px] border bg-[var(--card)] text-[var(--muted)]"
              style={{ borderColor: "var(--line)" }}
              onClick={onToken}
              aria-label={tr("accessToken")}
            >
              <Icon name="key" size={18} />
            </button>
          </div>
        </header>
        <div id="view" className="mx-auto w-full max-w-[1520px] px-7 pb-16 pt-6 max-[820px]:px-4 max-[820px]:pb-36">
          {children}
        </div>
        <button
          className="j-new-task fixed bottom-[76px] right-4 z-20 hidden h-12 w-12 place-items-center rounded-full bg-gradient-to-br from-[var(--brand)] to-[var(--brand2)] text-white shadow-xl max-[820px]:grid"
          onClick={onNewTask}
          aria-label={tr("newTask")}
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
              {tr(label)}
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

// An already-open tab may request a retired chunk after a server upgrade.
// Keep navigation usable and let the user decide when to reload the page.
class PageBoundary extends Component<{ children: ReactNode; inline?: boolean }, { failed: boolean }> {
  state = { failed: false };
  static getDerivedStateFromError() {
    return { failed: true };
  }
  render() {
    if (this.state.failed) return <PageFailure />;
    return <Suspense fallback={this.props.inline ? null : <PageSkeleton />}>{this.props.children}</Suspense>;
  }
}

function PageFailure() {
  const { tr } = useLanguage();
  return (
    <div role="alert" className="j-card">
      <Empty
        title={tr("pageLoadFailed")}
        action={
          <button type="button" className="j-btn" onClick={() => window.location.reload()}>
            {tr("refresh")}
          </button>
        }
      />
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

function Dashboard({
  data,
  onNewTask,
  username,
  notifications,
  open,
}: {
  data: DataState;
  onNewTask: () => void;
  username: string;
  notifications: ReturnType<typeof useInbox>;
  open: () => void;
}) {
  const { tr } = useLanguage();
  const needs = notifications.inbox?.items;
  const today = new Date().toDateString();
  const todayRuns = data.runs.filter((run) => parseDate(run.created_at).toDateString() === today).length;
  const mergedPrs = data.pullRequests.filter((pullRequest) => ["merged", "Merged"].includes(pullRequest.state)).length;
  const { finished, succeeded } = data.deploymentCounts;
  const deploymentRate = finished ? `${Math.round((succeeded / finished) * 100)}%` : "—";
  return (
    <>
      <PageHead title={tr("dashboard")} description={tr("greeting", username)} />
      <div className="mb-4 grid grid-cols-4 gap-3.5 max-[820px]:grid-cols-2">
        <Metric icon="play" value={String(todayRuns)} label={tr("runsToday")} delta="" />
        <Metric icon="pr" value={String(mergedPrs)} label={tr("mergedPullRequests")} delta={tr("allTime")} kind="ok" />
        <Metric
          icon="cloud"
          value={deploymentRate}
          label={tr("deploymentSuccessRate")}
          delta={finished ? tr("deploymentCount", finished) : tr("noData")}
          kind="ok"
        />
        <Metric
          icon="server"
          value={String(data.servers.filter((s) => s.status === "ready").length)}
          label={tr("readyServers")}
          delta={tr("serverCount", data.servers.length)}
        />
      </div>
      <div className="mb-4 grid grid-cols-[minmax(0,5fr)_minmax(0,6fr)] gap-4 max-[820px]:block">
        <div className="j-card max-[820px]:mb-4">
          <div className="j-card-head">
            <h2 className="flex items-center gap-2 text-sm font-semibold">
              <Icon name="alert" size={17} />
              {tr("needsAttention")}
            </h2>
            <button className="-my-3 min-h-11 text-xs font-semibold text-[var(--brand)]" onClick={open}>
              {tr("viewAll")}
            </button>
          </div>
          {needs?.length ? (
            <div className="divide-y divide-[var(--line2)]">
              {needs.map((item) => (
                <InboxLink
                  key={item.id}
                  item={item}
                  onOpen={() => {
                    if (item.unread) void notifications.read([item.id]);
                  }}
                />
              ))}
            </div>
          ) : !data.identity ? (
            <Empty title={tr("inboxUnavailable")} />
          ) : !needs ? (
            <Empty
              title={tr("inboxRefreshFailed")}
              action={
                <button className="j-btn" onClick={notifications.refresh}>
                  {tr("retry")}
                </button>
              }
            />
          ) : (
            <Empty title={tr("noNotificationsNeedAttention")} detail={tr("tasksThatNeedReviewOrInterventionWill")} />
          )}
        </div>
        <div className="j-card">
          <CardHead icon="play" title={tr("recentRuns")} link={tr("allRuns")} href="#/runs" />
          {data.runs.length ? (
            data.runs.slice(0, 5).map((run) => <RunRow key={run.id} run={run} data={data} />)
          ) : (
            <Empty
              title={tr("noRunsYet")}
              detail={tr("createATaskToStartARun")}
              action={
                <button className="j-btn j-btn-primary j-btn-sm" onClick={onNewTask}>
                  <Icon name="plus" size={15} />
                  {tr("createTask")}
                </button>
              }
            />
          )}
        </div>
      </div>
      <div className="j-card">
        <CardHead icon="cloud" title={tr("recentDeployments")} link={tr("deploymentsLabel")} href="#/deploys" />
        {data.deployments.length ? (
          <DeploymentLine deployments={data.deployments.slice(0, 4)} servers={data.servers} />
        ) : (
          <Empty title={tr("noDeploymentsYet")} detail={tr("successfulDeploymentsWillShowTargetsHealthAnd")} />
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
function RunRow({ run, data }: { run: Run; data: DataState }) {
  const { tr, time } = useLanguage();
  const task = data.tasks.find((item) => item.id === run.task_id);
  const progress = (phaseIndex(run.state) / 8) * 100;
  return (
    <a
      href={`#/run/${encodeURIComponent(run.id)}`}
      className="grid grid-cols-[minmax(0,1fr)_auto] gap-x-3 gap-y-1 border-b px-[18px] py-3 last:border-0 hover:bg-[var(--bg2)]"
      style={{ borderColor: "var(--line2)" }}
    >
      <b className="truncate text-[13px]">{task?.title ?? `${tr("runLabel")} ${shortId(run.id)}`}</b>
      <Chip value={run.state} pulse={!["Succeeded", "Cancelled", "RolledBack"].includes(run.state)} />
      <span className="flex flex-wrap gap-3 text-xs text-[var(--muted)]">
        <span className="font-mono">
          {tr("runIdPrefix")}
          {shortId(run.id)}
        </span>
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
  const { tr, term, time } = useLanguage();
  return (
    <div className="grid grid-cols-4 gap-2 px-[18px] py-5 max-[820px]:grid-cols-2">
      {deployments.map((deployment) => {
        const server = servers.find((item) => item.id === deployment.server_id);
        const kind = statusKind(deployment.state);
        const color = kind === "ok" ? "text-[var(--ok)]" : kind === "bad" ? "text-[var(--bad)]" : "text-[var(--brand)]";
        return (
          <a
            href={`#/deploys/${encodeURIComponent(deployment.id)}`}
            className="relative flex min-w-0 flex-col items-center gap-1.5 text-center"
            key={deployment.id}
          >
            <span
              className={`z-[1] grid h-11 w-11 place-items-center rounded-full border-2 border-current bg-[var(--card)] ${color}`}
            >
              <Icon
                name={
                  deployment.state === "rolled_back"
                    ? "rotate"
                    : kind === "bad"
                      ? "alert"
                      : kind === "ok"
                        ? "check"
                        : "clock"
                }
                size={19}
              />
            </span>
            <b className="text-[13px]">{server?.name ?? tr("serverId", shortId(deployment.server_id))}</b>
            <small className={color}>
              {term(deployment.state)} · {time(deployment.updated_at)}
            </small>
          </a>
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
  const { tr, term } = useLanguage();
  const items = data.runs.filter((run) =>
    `${run.id} ${run.state} ${term(run.state)} ${data.tasks.find((task) => task.id === run.task_id)?.title ?? ""}`
      .toLowerCase()
      .includes(filter.toLowerCase()),
  );
  return (
    <>
      <PageHead
        title={tr("runsHeading")}
        description={tr("trackEditsReviewsMergesAndDeploymentsBy")}
        action={
          <button className="j-btn j-btn-primary" onClick={onNewTask}>
            <Icon name="plus" size={16} />
            {tr("newTask")}
          </button>
        }
      />
      <div className="mb-3 flex flex-wrap items-center gap-2">
        <button
          className={`rounded-full border px-3.5 py-1.5 text-xs font-semibold ${!filter ? "border-[var(--brand)] bg-[var(--brand)] text-white" : "bg-[var(--card)] text-[var(--muted)]"}`}
          style={{ borderColor: filter ? "var(--line)" : undefined }}
          onClick={() => setFilter("")}
        >
          {tr("all")} {data.runs.length}
        </button>
        <input
          className="j-input max-w-[310px] flex-1 text-sm"
          aria-label={tr("filterRuns")}
          placeholder={tr("taskStatusOrRunId")}
          value={filter}
          onChange={(e) => setFilter(e.target.value)}
        />
      </div>
      <div className="j-card">
        {items.length ? (
          items.map((run) => <RunRow key={run.id} run={run} data={data} />)
        ) : (
          <Empty
            title={tr("noMatchingRuns")}
            detail={tr("createATaskOrClearTheFilter")}
            action={
              <button className="j-btn j-btn-primary j-btn-sm" onClick={onNewTask}>
                <Icon name="plus" size={15} />
                {tr("createTask")}
              </button>
            }
          />
        )}
      </div>
    </>
  );
}

function StreamNotice({ state }: { state?: ReplayState }) {
  const { tr } = useLanguage();
  if (!state || state === "live") return null;
  return (
    <p role="status" className="mt-3 text-sm text-[var(--warn)]">
      {tr(state === "retrying" ? "streamRetrying" : "streamStopped")}
    </p>
  );
}

type WorkflowTarget = {
  branch: string;
  revision: string;
};
type WorkflowPreview = WorkflowTarget & {
  items: { path: string; jobs?: number; reason?: string }[];
};
type WorkflowGrant = WorkflowTarget & {
  path: string;
  bindings: { job: string; env: string; kind: string; name: string; scope: string; revision: string }[];
};
type GrantPreview = WorkflowTarget & {
  items: { path: string; bindings?: WorkflowGrant["bindings"]; reason?: string }[];
};

type SchedulePreview = WorkflowTarget & {
  unavailable?: boolean;
  items: { path: string; jobs?: number; reason?: string; cron?: string }[];
  schedules: {
    id: string;
    path: string;
    cron: string;
    due: number | null;
    last_at: number | null;
    outcome: string | null;
  }[];
};

function WorkflowSchedules({ api, run }: { api: Api; run: string }) {
  const { tr, time, diagnostic } = useLanguage();
  const [open, setOpen] = useState(false);
  const [version, reload] = useState(0);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useFeedback();
  const url = `/api/v1/runs/${encodeURIComponent(run)}/schedules`;
  const { value, error: readError } = useResource<SchedulePreview>(api, open ? url : undefined, version);
  const date = (n: number) => time(new Date(n * 1000).toISOString());
  const button = "j-btn j-btn-sm max-[820px]:min-h-11";
  const next = value?.schedules.reduce((n, s) => Math.min(n, s.due ?? Infinity), Infinity);
  useEffect(() => {
    if (!next || !Number.isFinite(next) || busy) return;
    const id = window.setTimeout(
      () => reload((v) => v + 1),
      Math.min(86400000, Math.max(10000, next * 1000 - Date.now() + 3000)),
    );
    return () => window.clearTimeout(id);
  }, [next, busy, version]);
  async function change(path: string, id?: string) {
    if (!value || busy || !window.confirm(tr(id ? "confirmStopSchedule" : "confirmSchedule", path))) return;
    setBusy(true);
    setError(null);
    try {
      await api(id ? `${url}/${encodeURIComponent(id)}/stop` : url, {
        method: "POST",
        body: id ? undefined : JSON.stringify({ branch: value.branch, revision: value.revision, path }),
        signal: AbortSignal.timeout(30000),
      });
    } catch (e) {
      setError(
        e instanceof ApiError && e.status === 409
          ? "scheduleConflict"
          : e instanceof ApiError && e.status === 403
            ? "checksForbidden"
            : "scheduleUnconfirmed",
      );
    } finally {
      setBusy(false);
      reload((v) => v + 1);
    }
  }
  return (
    <section className="j-schedules j-divider border-b px-[18px] py-2 text-[13px] [overflow-wrap:anywhere]">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <button
          className={button}
          aria-expanded={open}
          disabled={busy}
          onClick={() => {
            setOpen(!open);
            reload((v) => v + 1);
            setError(null);
          }}
        >
          <Icon name="clock" size={15} />
          {tr("scheduleWorkflows")}
        </button>
        {open && (
          <button
            className={`${button} max-[820px]:min-w-11`}
            aria-label={tr("refresh")}
            disabled={busy || (!value && !readError)}
            onClick={() => {
              reload((v) => v + 1);
              setError(null);
            }}
          >
            <Icon name="rotate" size={15} />
          </button>
        )}
      </div>
      {open && (
        <div className="space-y-2 py-2" aria-busy={busy}>
          {(error || readError) && (
            <p role="alert" className="text-[var(--warn)]">
              {error || readError}
            </p>
          )}
          {!value && !readError && <p role="status">{tr("loadingDetails")}</p>}
          {value && (
            <>
              <p className="j-muted text-xs leading-5">
                {tr("scheduleHint")}{" "}
                {value.unavailable ? (
                  tr("workflowNoBranch")
                ) : (
                  <code>
                    {value.branch} · {value.revision}
                  </code>
                )}
              </p>
              {value.schedules.map((s) => (
                <div key={s.id} className="j-divider flex flex-wrap items-center justify-between gap-2 border-t pt-2">
                  <div className="min-w-0">
                    <code>
                      {s.path} · {s.cron} UTC
                    </code>
                    <p role="status">{s.due ? tr("scheduleNext", date(s.due)) : tr("schedulePaused")}</p>
                    {s.last_at && s.due && (
                      <p className="j-muted text-xs">
                        {date(s.last_at)} · {s.outcome === "busy" ? tr("scheduleBusy") : tr("scheduleQueued")}
                      </p>
                    )}
                  </div>
                  <button className={button} disabled={busy} onClick={() => change(s.path, s.id)}>
                    {tr("remove")}
                  </button>
                </div>
              ))}
              {!value.unavailable && !value.items.length && !value.schedules.length && <p>{tr("noSchedules")}</p>}
              {value.items
                .filter((f) => !value.schedules.some((s) => s.path === f.path))
                .map((f) => (
                  <div
                    key={f.path}
                    className="j-divider flex flex-wrap items-center justify-between gap-2 border-t pt-2"
                  >
                    <code className="min-w-0">
                      {f.path}
                      {f.cron && ` · ${f.cron} UTC`}
                    </code>
                    {f.reason ? (
                      <span className="text-[var(--warn)]">{diagnostic(f.reason)}</span>
                    ) : (
                      <button className={button} disabled={busy} onClick={() => change(f.path)}>
                        {tr("enableSchedule", f.jobs!)}
                      </button>
                    )}
                  </div>
                ))}
            </>
          )}
        </div>
      )}
    </section>
  );
}

type PushPreview = WorkflowPreview & {
  unavailable?: boolean;
  grants: {
    id: string;
    path: string;
    watch: string;
    paused: boolean;
    pending: number;
    unconfirmed: number;
    retrying: number;
    last_oid: string | null;
    outcome: string | null;
  }[];
};

const pushOutcomes = new Map<string, Message>([
  ["queued", "scheduleQueued"],
  ["filtered", "pushFiltered"],
  ["unavailable", "pushUnavailable"],
  ["unconfirmed", "pushNotVerified"],
  ["limit_exceeded", "pushLimit"],
]);

function PushWorkflows({ api, run }: { api: Api; run: string }) {
  const { tr, diagnostic } = useLanguage();
  const [open, setOpen] = useState(false);
  const [version, reload] = useState(0);
  const [busy, setBusy] = useState(false);
  const [watch, setWatch] = useState("");
  const [error, setError] = useFeedback();
  const url = `/api/v1/runs/${encodeURIComponent(run)}/pushes`;
  const { value, error: readError } = useResource<PushPreview>(api, open ? url : undefined, version);
  const button = "j-btn j-btn-sm max-[820px]:min-h-11";
  function refresh() {
    setError(null);
    reload((v) => v + 1);
  }
  async function change(path: string, branch: string, id?: string) {
    if (!value || busy || !window.confirm(tr(id ? "confirmStopPush" : "confirmPush", branch, path))) return;
    setBusy(true);
    setError(null);
    try {
      await api(id ? `${url}/${encodeURIComponent(id)}/stop` : url, {
        method: "POST",
        body: id ? undefined : JSON.stringify({ branch: value.branch, revision: value.revision, path, watch: branch }),
        signal: AbortSignal.timeout(30000),
      });
    } catch (e) {
      const status = e instanceof ApiError ? e.status : 0;
      setError(
        status === 409
          ? "pushConflict"
          : status === 403
            ? "checksForbidden"
            : status === 400
              ? "pushInvalid"
              : "pushUnconfirmed",
      );
    } finally {
      setBusy(false);
      reload((v) => v + 1);
    }
  }
  return (
    <section className="j-pushes j-divider border-b px-[18px] py-2 text-[13px] [overflow-wrap:anywhere]">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <button
          className={button}
          aria-expanded={open}
          disabled={busy}
          onClick={() => {
            setOpen(!open);
            refresh();
          }}
        >
          <Icon name="branch" size={15} />
          {tr("pushWorkflows")}
        </button>
        {open && (
          <button
            className={`${button} max-[820px]:min-w-11`}
            aria-label={tr("refresh")}
            disabled={busy || (!value && !readError)}
            onClick={refresh}
          >
            <Icon name="rotate" size={15} />
          </button>
        )}
      </div>
      {open && (
        <div className="space-y-2 py-2" aria-busy={busy}>
          {(error || readError) && (
            <p role="alert" className="text-[var(--warn)]">
              {error || readError}
            </p>
          )}
          {!value && !readError && <p role="status">{tr("loadingDetails")}</p>}
          {value && (
            <>
              <p className="j-muted text-xs leading-5">
                {tr("pushHint")}{" "}
                {value.unavailable ? (
                  tr("workflowNoBranch")
                ) : (
                  <code>
                    {value.branch} · {value.revision}
                  </code>
                )}
              </p>
              {value.grants.map((s) => (
                <div key={s.id} className="j-divider flex flex-wrap items-center justify-between gap-2 border-t pt-2">
                  <div className="min-w-0">
                    <code>
                      {s.watch} · {s.path}
                    </code>
                    <div role="status" className="j-muted text-xs leading-5">
                      {s.pending > 0 && (
                        <p>
                          {tr("pushPending", s.pending)}
                          {s.unconfirmed > 0 && ` · ${tr("pushConfirming", s.unconfirmed)}`}
                          {s.retrying > 0 && ` · ${tr("pushRetrying", s.retrying)}`}
                        </p>
                      )}
                      {(s.outcome || !s.pending) && (
                        <p
                          className={
                            s.outcome === "unconfirmed" || s.outcome === "limit_exceeded"
                              ? "text-[var(--warn)]"
                              : undefined
                          }
                        >
                          {s.last_oid && `${s.last_oid.slice(0, 8)} · `}
                          {tr(s.paused ? "pushPaused" : (pushOutcomes.get(s.outcome ?? "") ?? "pushWaiting"))}
                        </p>
                      )}
                    </div>
                  </div>
                  <button className={button} disabled={busy} onClick={() => change(s.path, s.watch, s.id)}>
                    {tr("remove")}
                  </button>
                </div>
              ))}
              {!value.unavailable && !value.items.length && <p>{tr("noPushWorkflows")}</p>}
              {value.items.some((f) => f.jobs) && (
                <label className="block">
                  {tr("watchBranch")}
                  <input
                    className="j-input mt-1 w-full min-w-0 font-mono"
                    value={watch}
                    maxLength={255}
                    autoCapitalize="none"
                    spellCheck={false}
                    placeholder="feature/login"
                    disabled={busy}
                    onChange={(e) => {
                      setWatch(e.target.value);
                      setError(null);
                    }}
                  />
                </label>
              )}
              {value.items.map((f) => (
                <div key={f.path} className="j-divider flex flex-wrap items-center justify-between gap-2 border-t pt-2">
                  <code className="min-w-0">{f.path}</code>
                  {f.reason ? (
                    <span className="text-[var(--warn)]">{diagnostic(f.reason)}</span>
                  ) : (
                    <button
                      className={button}
                      disabled={
                        busy ||
                        !watch.trim() ||
                        watch === value.branch ||
                        watch === "main" ||
                        value.grants.some((s) => s.watch === watch && s.path === f.path)
                      }
                      onClick={() => change(f.path, watch)}
                    >
                      {tr("enablePush", f.jobs!)}
                    </button>
                  )}
                </div>
              ))}
            </>
          )}
        </div>
      )}
    </section>
  );
}

function ManualWorkflows({ api, run, refresh }: { api: Api; run: string; refresh: () => Promise<void> }) {
  const { tr, diagnostic } = useLanguage();
  const [open, setOpen] = useState(false);
  const [version, reload] = useState(0);
  const [busy, setBusy] = useState(false);
  const [retry, setRetry] = useState<{ path: string; body: string }>();
  const [error, setError] = useFeedback();
  const [receipt, setReceipt] = useState<{ path: string; count: number }>();
  const url = `/api/v1/runs/${encodeURIComponent(run)}/workflows`;
  const { value, error: readError, status } = useResource<WorkflowPreview>(api, open ? url : undefined, version);
  async function launch(path: string) {
    if (!value || busy || (retry && retry.path !== path)) return;
    const body =
      retry?.body ?? JSON.stringify({ branch: value.branch, revision: value.revision, path, request_id: requestId() });
    setBusy(true);
    setError(null);
    setReceipt(undefined);
    try {
      const result = await api<JobList>(url, { method: "POST", body, signal: AbortSignal.timeout(30000) });
      if (
        !result.items?.length ||
        !result.items.every((j) => j.dispatch_oid === value.revision && j.workflow_name === path)
      )
        throw new Error();
      setReceipt({ path, count: result.items.length });
      setRetry(undefined);
      void refresh();
    } catch (e) {
      if (!retry && e instanceof ApiError && [400, 403, 404, 409, 422].includes(e.status)) {
        if (e.status === 409 || e.status === 404) {
          setError("workflowChanged");
          reload((v) => v + 1);
        } else setError(e.status === 403 ? "checksForbidden" : e);
      } else {
        setRetry({ path, body });
        setError("workflowUncertain");
      }
    } finally {
      setBusy(false);
    }
  }
  return (
    <section className="j-manual-workflow j-divider border-b px-[18px] py-2 text-[13px] [overflow-wrap:anywhere]">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <button
          className="j-btn j-btn-sm max-[820px]:min-h-11"
          aria-expanded={open}
          disabled={busy || !!retry}
          onClick={() => {
            setOpen(!open);
            reload((v) => v + 1);
            setReceipt(undefined);
            setError(null);
          }}
        >
          <Icon name="play" size={15} />
          {tr("manualWorkflow")}
        </button>
        {open && (
          <button
            aria-label={tr("refresh")}
            className="j-btn j-btn-sm max-[820px]:min-h-11 max-[820px]:min-w-11"
            disabled={busy || !!retry || (!value && !readError)}
            onClick={() => {
              reload((v) => v + 1);
              setError(null);
              setReceipt(undefined);
            }}
          >
            <Icon name="rotate" size={15} />
          </button>
        )}
      </div>
      {open && (
        <div className="space-y-2 py-2" aria-busy={busy}>
          {error && (
            <p role="alert" className="text-[var(--warn)]">
              {error}
            </p>
          )}
          {receipt && (
            <p role="status" className="text-[var(--good)]">
              {tr("workflowAccepted", receipt.path, receipt.count)}
            </p>
          )}
          {readError ? (
            <p role="alert">
              {status === 403 ? tr("checksForbidden") : status === 404 ? tr("workflowNoBranch") : readError}
            </p>
          ) : !value ? (
            <p role="status">{tr("loadingDetails")}</p>
          ) : (
            <>
              <p className="j-muted text-xs leading-5">
                {tr("manualWorkflowHint")}{" "}
                <code>
                  {value.branch} · {value.revision}
                </code>
              </p>
              {!value.items.length && <p>{tr("noManualWorkflows")}</p>}
              {value.items.map((f) => (
                <div key={f.path} className="j-divider flex flex-wrap items-center justify-between gap-2 border-t pt-2">
                  <code className="min-w-0 text-xs">{f.path}</code>
                  {f.reason ? (
                    <details className="min-w-0">
                      <summary className="cursor-pointer text-[var(--warn)]">{tr("checksInvalid")}</summary>
                      {diagnostic(f.reason)}
                    </details>
                  ) : (
                    <button
                      className="j-btn j-btn-sm max-[820px]:min-h-11"
                      disabled={busy || (!!retry && retry.path !== f.path)}
                      onClick={() => void launch(f.path)}
                    >
                      {retry?.path === f.path ? tr("retry") : tr("runWorkflowJobs", f.jobs ?? 0)}
                    </button>
                  )}
                </div>
              ))}
            </>
          )}
        </div>
      )}
    </section>
  );
}

function GrantReceipt({
  api,
  run,
  receipt,
  discovery,
  refresh,
}: {
  api: Api;
  run: string;
  receipt: NonNullable<JobPage["workflow_grant"]>;
  discovery?: string;
  refresh: () => void;
}) {
  const { tr } = useLanguage();
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  const { branch, path, revision, revoked, attached } = receipt;
  const unused = !!discovery && discovery !== "pending" && !attached;
  async function revoke() {
    if (busy || !window.confirm(tr("grantRevokeConfirm", path))) return;
    setBusy(true);
    setFailed(false);
    try {
      await api(`/api/v1/runs/${encodeURIComponent(run)}/workflow-grant/revoke`, {
        method: "POST",
        body: JSON.stringify({ branch, revision, path }),
        signal: AbortSignal.timeout(15000),
      });
    } catch {
      setFailed(true);
    } finally {
      setBusy(false);
      refresh();
    }
  }
  return (
    <section
      aria-label={tr("grantTitle")}
      className="j-divider flex flex-wrap items-center justify-between gap-2 border-t px-[18px] py-3 text-[13px] [overflow-wrap:anywhere]"
    >
      <div className="min-w-0">
        <strong>
          {tr("grantTitle")} · {revoked ? tr("grantRevoked") : unused ? tr("grantUnused") : tr("hasAccess")}
        </strong>
        <code className="j-muted block text-xs">
          {path} · {branch} @ {revision.slice(0, 10)}
        </code>
      </div>
      {!revoked && !unused && (
        <button
          className="j-btn j-btn-sm j-btn-danger max-[820px]:min-h-11"
          disabled={busy}
          onClick={() => void revoke()}
        >
          {tr("grantRevoke")}
        </button>
      )}
      {failed && !revoked && <p role="alert">{tr("jobUnconfirmed")}</p>}
    </section>
  );
}

function JobControls({ job, api, refresh }: { job: Job; api: Api; refresh: () => Promise<void> }) {
  const { tr } = useLanguage();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useFeedback();
  const [receipt, setReceipt] = useState<Pick<Job, "state_version" | "state"> & { count?: number }>();
  const [preview, setPreview] = useState<number>();
  const cancel = job.state === "queued" || job.state === "running";
  const retry = job.state === "failed" || job.state === "cancelled";
  const required = job.workflow_name === "Jewel required" && job.job_key === `required-${job.id}`;
  const expired = job.workflow_deadline !== null && job.workflow_deadline * 1000 <= Date.now();
  const pending = receipt && receipt.state_version > job.state_version;
  const grouped = retry && job.grouped && !required && !expired && job.attempts < job.max_attempts;
  const reviewing = grouped && preview === job.state_version;
  async function act() {
    if (busy || pending || !Number.isSafeInteger(job.state_version)) return;
    if (cancel && !window.confirm(tr("confirmCancelJob", jobInstance(job.job_key)))) return;
    setBusy(true);
    setError(null);
    setReceipt(undefined);
    try {
      const result = await api<Job>(`/api/v1/jobs/${encodeURIComponent(job.id)}/${cancel ? "cancel" : "retry"}`, {
        method: "POST",
        body: JSON.stringify({ expected_version: job.state_version }),
        signal: AbortSignal.timeout(30000),
      });
      if (result.id !== job.id || !(result.state_version > job.state_version)) throw new Error();
      setReceipt(result);
    } catch (e) {
      setError(
        e instanceof ApiError && e.status === 409
          ? "jobChanged"
          : e instanceof ApiError && e.status === 403
            ? "checksForbidden"
            : "jobUnconfirmed",
      );
    } finally {
      setBusy(false);
      void refresh();
    }
  }
  if (!cancel && !retry && !error) return null;
  return (
    <div className="mt-2 flex flex-wrap items-center gap-2 text-xs" aria-busy={busy}>
      {retry && required ? (
        <span className="j-muted">{tr("requiredJobRetry")}</span>
      ) : retry && job.attempts >= job.max_attempts ? (
        <span className="j-muted">{tr("attemptsExhausted")}</span>
      ) : (cancel || retry) &&
        !expired &&
        job.error !== "job has no commands" &&
        Number.isSafeInteger(job.state_version) ? (
        <button
          className={`j-btn j-btn-sm max-[820px]:min-h-11 ${cancel ? "j-btn-danger" : ""}`}
          disabled={busy || pending || reviewing}
          onClick={() => void act()}
        >
          <Icon name={cancel ? "x" : "rotate"} size={14} />
          {tr(cancel ? "cancelJob" : "retryJob")}
        </button>
      ) : null}
      {reviewing ? (
        <Suspense fallback={<span>{tr("working")}</span>}>
          <RetryGroup
            api={api}
            id={job.id}
            version={job.state_version}
            busy={busy}
            setBusy={setBusy}
            close={() => setPreview(undefined)}
            finish={(result) => {
              setPreview(undefined);
              if (typeof result === "string") setError(result);
              else setReceipt({ ...result, state: "queued" });
              void refresh();
            }}
          />
        </Suspense>
      ) : grouped ? (
        <button
          className="j-btn j-btn-sm max-[820px]:min-h-11"
          disabled={busy || pending}
          onClick={() => {
            setError(null);
            setReceipt(undefined);
            setPreview(job.state_version);
          }}
        >
          {tr("retryGroup")}
        </button>
      ) : null}
      {error && (
        <span role="alert" className="text-[var(--warn)]">
          {error}
        </span>
      )}
      {receipt && receipt.state_version >= job.state_version && (
        <span role="status" className="j-muted">
          {receipt.count
            ? tr("groupRequeued", receipt.count)
            : tr(receipt.state === "queued" ? "jobRequeued" : "jobCancelled")}
        </span>
      )}
    </div>
  );
}

function WorkflowJobs({
  history,
  api,
  refresh,
  initial,
  children,
}: {
  history: ReturnType<typeof useJobHistory>;
  api: Api;
  refresh: () => Promise<void>;
  initial: string;
  children?: ReactNode;
}) {
  const { tr, term, time, diagnostic } = useLanguage();
  const { page, query, go, failed, retry, reading } = history;
  const discovery = page?.post_merge_discovery;
  const jobs = page?.items ?? [];
  const total = Object.values(page?.counts ?? {}).reduce((sum, n) => sum + n, 0);
  const active = query.level ?? "";
  const categories = ["presubmit", "postsubmit", "periodic"]
    .map((level) => ({
      level,
      count: page?.counts[level] ?? 0,
    }))
    .filter(({ count, level }) => count || active === level);
  const [selected, setSelected] = useState<string | null>(null);
  const pendingAnchor = useRef(initial);
  const anchor = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (!page || !pendingAnchor.current) return;
    if (page.items.some((job) => job.id === pendingAnchor.current)) setSelected(pendingAnchor.current);
    pendingAnchor.current = "";
    anchor.current?.scrollIntoView({ block: "center" });
  }, [page]);
  const [logs, setLogs] = useState<JobLog[]>([]);
  const [stream, setStream] = useState<ReplayState>();
  const [artifacts, setArtifacts] = useState<JobArtifact[]>([]);
  function selectJob(id: string | null) {
    setLogs([]);
    setArtifacts([]);
    setStream(undefined);
    setSelected(id);
  }
  const viewed = jobs.find((job) => job.id === selected);
  useEffect(() => {
    reading.current = viewed && page ? { query, first: page.items[0].id } : undefined;
    if (selected && !viewed) selectJob(null);
  }, [selected, viewed, query, page, reading]);
  useEffect(() => {
    if (!selected) return;
    const url = `/api/v1/jobs/${encodeURIComponent(selected)}`;
    const controller = new AbortController();
    void api<{ items: JobArtifact[] }>(`${url}/artifacts`, { signal: controller.signal })
      .then(({ items }) => {
        if (!controller.signal.aborted) setArtifacts(items);
      })
      .catch(() => {});
    const expired = (row: JobLog) => row.job_id === selected && row.stream === "expired" && row.content === "";
    const stop = subscribe<JobLog>(
      `${url}/logs/stream`,
      -1,
      (rows) => {
        const boundary = rows.findLastIndex(expired);
        setLogs((current) => (boundary < 0 ? current.concat(rows) : rows.slice(boundary)));
      },
      setStream,
      expired,
    );
    return () => {
      controller.abort();
      stop();
    };
  }, [selected, api]);
  return (
    <div className="j-card mb-4">
      <CardHead icon="play" title={tr("workflowJobs")} link={total ? String(total) : undefined} />
      {children}
      {failed ? (
        <p role="alert" className="flex items-center justify-between gap-2 p-4 text-sm">
          {tr("couldNotLoadDataTryAgain")}
          <button className="j-btn j-btn-sm max-[820px]:min-h-11" onClick={retry}>
            {tr("retry")}
          </button>
        </p>
      ) : (
        !page && (
          <p role="status" className="j-muted p-4 text-sm">
            {tr("loadingDetails")}
          </p>
        )
      )}
      {page && (categories.length > 1 || active) && (
        <div className="j-group-filter flex-wrap" role="group" aria-label={tr("workflowJobs")}>
          {[{ level: "", count: total }, ...categories].map(({ level, count }) => (
            <button
              key={level}
              className="min-w-fit px-2"
              aria-pressed={active === level}
              onClick={() => {
                if (active !== level) go(level ? { level } : {});
              }}
            >
              {level ? term(level) : tr("all")} <span className="ml-1 tabular-nums">{count}</span>
            </button>
          ))}
        </div>
      )}
      {discovery && discovery !== "matched" && (
        <p role="status" className="px-[18px] py-3 text-[13px] text-[var(--muted)]">
          {discovery === "pending"
            ? tr("discoveringChecks")
            : discovery === "no_match"
              ? tr("noPostMergeChecks")
              : discovery === "invalid_definition"
                ? tr("invalidPostMergeChecks")
                : tr("postMergeChecksFailed")}
        </p>
      )}
      {page?.missing && (
        <p role="status" className="p-4 text-sm">
          {tr("inboxExpired")}
        </p>
      )}
      {page && (page.newer || page.older || page.missing) && (
        <nav
          aria-label={tr("jobHistory")}
          className="flex flex-wrap items-center justify-between gap-2 px-[18px] py-2 text-xs"
        >
          <button
            className="j-btn j-btn-sm max-[820px]:min-h-11"
            disabled={!page.newer || !jobs.length}
            onClick={() => go({ ...(active ? { level: active } : {}), after: jobs[0].id })}
          >
            {tr("newerJobs")}
          </button>
          <button
            className="j-btn j-btn-sm max-[820px]:min-h-11"
            disabled={!page.newer && !page.missing && !query.after && !query.focus && !query.before}
            onClick={() => go(active ? { level: active } : {})}
          >
            {tr("latestJobs")}
          </button>
          <button
            className="j-btn j-btn-sm max-[820px]:min-h-11"
            disabled={!page.older || !jobs.length}
            onClick={() => go({ ...(active ? { level: active } : {}), before: jobs.at(-1)!.id })}
          >
            {tr("olderJobs")}
          </button>
        </nav>
      )}
      {page && (
        <div className="divide-y" style={{ borderColor: "var(--line2)" }}>
          {jobs.length ? (
            jobs.map((job) => (
              <div className="px-[18px] py-3" style={{ borderColor: "var(--line2)" }} key={job.id}>
                <button
                  ref={job.id === initial ? anchor : undefined}
                  aria-expanded={selected === job.id}
                  className="flex w-full items-center gap-3 text-left max-[820px]:min-h-11"
                  onClick={() => selectJob(selected === job.id ? null : job.id)}
                >
                  <IconBox kind={statusKind(job.state)}>
                    <Icon
                      name={job.state === "succeeded" ? "check" : job.state === "failed" ? "alert" : "play"}
                      size={16}
                    />
                  </IconBox>
                  <span className="min-w-0 flex-1">
                    <b className="block truncate text-[13px]" title={job.job_key}>
                      {jobInstance(job.job_key)}
                    </b>
                    <small className="block truncate text-xs text-[var(--muted)]">
                      {job.scheduled_at ? `${time(new Date(job.scheduled_at * 1000).toISOString())} · ` : ""}
                      {jobMeta(job, { tr, term })}
                    </small>
                  </span>
                  <Chip value={job.state} pulse={["queued", "running"].includes(job.state)} />
                </button>
                {job.error && diagnostic(job.error) !== job.error && (
                  <p className="mt-2 text-xs text-[var(--muted)]">{diagnostic(job.error)}</p>
                )}
                {selected === job.id && (
                  <>
                    {job.check_pr_id && (
                      <div className="mt-2 grid gap-1 text-xs text-[var(--muted)]">
                        <a
                          className="w-fit text-[var(--brand)] hover:underline"
                          href={`#/pr/${encodeURIComponent(job.check_pr_id)}`}
                        >
                          {tr("pullRequestsTab")} #{shortId(job.check_pr_id)}
                        </a>
                        <p>
                          {tr("sourceBranch")} <code className="break-all">{job.check_source_oid}</code>
                        </p>
                        <p>
                          {tr("targetBranch")} <code className="break-all">{job.check_target_oid}</code>
                        </p>
                      </div>
                    )}
                    {(job.merge_oid || job.dispatch_oid || job.run_oid || job.schedule_oid || job.push_oid) && (
                      <p className="mt-2 text-xs text-[var(--muted)]">
                        {tr(
                          job.merge_oid
                            ? "mergeCommit"
                            : job.run_oid
                              ? "runBaseline"
                              : job.schedule_oid
                                ? "scheduledVersion"
                                : job.push_oid
                                  ? "pushVersion"
                                  : "manualWorkflow",
                        )}{" "}
                        <code className="break-all">
                          {job.merge_oid ?? job.dispatch_oid ?? job.run_oid ?? job.schedule_oid ?? job.push_oid}
                        </code>
                        {job.scheduled_at && ` · ${time(new Date(job.scheduled_at * 1000).toISOString())}`}
                      </p>
                    )}
                    {job.workflow_deadline && job.state !== "skipped" && (
                      <p className="j-muted mt-2 flex flex-wrap gap-x-3 gap-y-1 text-xs">
                        <span>{tr("jobBudget", job.attempts, job.timeout_minutes)}</span>
                        {job.attempt_deadline && (
                          <span>{tr("attemptEnd", time(new Date(job.attempt_deadline * 1000).toISOString()))}</span>
                        )}
                        <span>{tr("workflowEnd", time(new Date(job.workflow_deadline * 1000).toISOString()))}</span>
                      </p>
                    )}
                    {job.trusted && (
                      <p className="j-muted mt-2 text-xs">
                        {tr("trustedWorker")} · {tr("grantTitle")}
                      </p>
                    )}
                    {!(job.trusted && page?.workflow_grant?.revoked) && (
                      <JobControls job={job} api={api} refresh={refresh} />
                    )}
                    <StreamNotice state={stream} />
                    {logs.length ? (
                      <VirtualLog
                        rows={logs}
                        height="mt-3 max-h-48 rounded-lg"
                        render={(log) =>
                          log.stream === "expired" ? (
                            <span className="text-slate-300">{tr("jobLogsExpired", time(log.created_at))}</span>
                          ) : (
                            <>
                              <span className="text-slate-400">{log.stream} </span>
                              {log.content}
                            </>
                          )
                        }
                      />
                    ) : stream === "live" ? (
                      <p className="j-muted py-3 text-xs">{tr("noLogSegmentsYet")}</p>
                    ) : null}
                    <div className="mt-2 rounded-lg border px-3 py-2 text-xs" style={{ borderColor: "var(--line2)" }}>
                      <b className="text-[var(--muted)]">{tr("artifacts")}</b>
                      {artifacts.length ? (
                        <div className="mt-1 space-y-1">
                          {artifacts.map((artifact) => (
                            <div className="flex flex-wrap gap-2" key={artifact.digest}>
                              <span className="font-mono">{artifact.digest.slice(0, 12)}…</span>
                              <span>{artifact.media_type}</span>
                              <span className="text-[var(--muted)]">
                                {Math.ceil(artifact.size / 1024)} {tr("retentionUntil")}{" "}
                                {time(artifact.retention_until)}
                              </span>
                            </div>
                          ))}
                        </div>
                      ) : (
                        <div className="mt-1 text-[var(--muted)]">{tr("noLinkedArtifacts")}</div>
                      )}
                    </div>
                  </>
                )}
              </div>
            ))
          ) : !discovery && !page.missing ? (
            <Empty title={tr("noWorkflowJobsYet")} detail={tr("matrixJobsAndDependencyStatusAppearOnce")} />
          ) : null}
        </div>
      )}
    </div>
  );
}

type Resource<T> = { value?: T; error?: string; status?: number };
function useResource<T>(api: Api, url: string | undefined, revision?: string | number): Resource<T> {
  const errorText = useErrorText();
  const [snapshot, setSnapshot] = useState<{ key: string; value?: T; error?: Error }>({ key: "" });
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
        if (!signal.aborted) setSnapshot({ key, error: asError(reason) });
      });
    return () => controller.abort();
  }, [api, key, url]);
  if (snapshot.key !== key) return {};
  return snapshot.error
    ? {
        error: errorText(snapshot.error),
        status: snapshot.error instanceof ApiError ? snapshot.error.status : undefined,
      }
    : { value: snapshot.value };
}

type Activity = {
  kind: string;
  author?: string;
  attempt?: string;
  reason?: string;
  worker?: string;
  pull_request_id?: string;
  source_oid?: string;
  checkpoint?: string;
  data?: GroupEventData & {
    error?: string;
    name?: string;
    sequence?: number;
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
function activityLabel(kind: string, state: string, { tr, term }: Translator) {
  if (kind === "ui.transition") return tr("uiAction", term(state));
  const merged = /^merged ([a-f0-9]{40}|[a-f0-9]{64})(?:; deployment ([a-f0-9-]+) (queued|awaiting_approval))?$/.exec(
    kind,
  );
  if (merged?.[3] === "awaiting_approval") return tr("mergedAndHeld", merged[1], merged[2]);
  if (merged) return merged[2] ? tr("mergedAndQueued", merged[1], merged[2]) : `${term("merged")} ${merged[1]}`;
  return term(kind);
}
function RunActivity({
  activity,
  task,
  worker,
  seek,
  initialCheckpoint,
  detail,
  data,
  api,
  models,
}: {
  activity: (RunEvent & { info: Activity })[];
  task?: Task;
  worker?: string;
  seek?: { index: number };
  detail: NonNullable<DetailState>;
  data: DataState;
  api: Api;
  models: Resource<{ items: ModelSelection[] }>;
  initialCheckpoint: string;
}) {
  const { tr, term, time } = useLanguage();
  const { run } = detail;
  const base = `/api/v1/runs/${encodeURIComponent(run.id)}`;
  const [tab, setTab] = useState<RunTab>(initialCheckpoint ? "checkpointsTab" : "live");
  const [follow, setFollow] = useState(true);
  const [selected, setSelected] = useState<number>();
  const [browsing, setBrowsing] = useState("");
  const [roleFilter, setRoleFilter] = useState("");
  const [patchSequence, setPatchSequence] = useState<number>();
  const [diffRetry, setDiffRetry] = useState(0);
  const [checkpoint, setCheckpoint] = useState(initialCheckpoint);
  const [filename, setFilename] = useState("plan.md");
  const [jump, setJump] = useState<{ index: number }>();
  const [side, setSide] = useState<"timeline" | "info">();
  const panel = useRef<HTMLDivElement>(null);
  function replayFrom(position: { index: number }) {
    setBrowsing("");
    setRoleFilter("");
    setSelected(
      activity.slice(0, position.index + 1).findLast((e) => e.info.kind === "tool.requested")?.sequence ??
        allTools[0]?.sequence,
    );
    setFollow(false);
    setSide(undefined);
    setTab("logs");
    setJump(position);
  }
  useEffect(() => {
    if (seek) replayFrom(seek);
  }, [seek]);
  useEffect(() => {
    if (jump) panel.current?.scrollIntoView({ block: "nearest" });
  }, [jump]);
  const guidance = useMemo(
    () =>
      activity.filter((e) => e.state === "Working" && ["guidance.queued", "guidance.responded"].includes(e.info.kind)),
    [activity],
  );
  const group = task?.mode === "group";
  // Tool calls do not change child states. Avoid unmounting open reports on each log append.
  const groupRevision = group
    ? activity.findLast(
        (e, i) =>
          e.state !== activity[i - 1]?.state ||
          ["child.started", "child.finished", "agent.published"].includes(e.info.kind),
      )?.sequence
    : undefined;
  const children = useResource<{ items: { role: "coder" | "tester"; state: string }[] }>(
    api,
    group ? `${base}/children` : undefined,
    groupRevision,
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
  const published = activity.findLast((e) => e.info.kind === "agent.published")?.info;
  const pr =
    published?.pull_request_id ??
    data.pullRequests.find((p) => p.repository_id === task?.repository_id && p.source_branch === `agent/${run.id}`)?.id;
  const checkpointHead = activity.findLast((e) => e.info.kind === "checkpoint.appended")?.info.checkpoint;
  const history = useResource<{ items: CommitSummary[] }>(
    api,
    tab === "checkpointsTab" ? `${base}/checkpoints/history` : undefined,
    checkpointHead,
  );
  const commit = checkpoint || history.value?.items[0]?.id;
  const replay = useResource<{ files: Record<string, string> }>(
    api,
    commit && tab === "checkpointsTab" ? `${base}/checkpoints/${encodeURIComponent(commit)}` : undefined,
  );
  const contributions = attempt.filter((e) => e.info.kind === "child.finished" && e.info.data?.patch_ref);
  const contribution = contributions.find((e) => e.sequence === patchSequence);
  const diffUrl = contribution
    ? `${base}/children/diff/${contribution.sequence}`
    : pr
      ? `/api/v1/pull-requests/${encodeURIComponent(pr)}/diff`
      : undefined;
  const diff = useResource<Pick<DiffSummary, "files" | "patch" | "source_oid" | "target_oid">>(
    api,
    tab === "changes" ? diffUrl : undefined,
    contribution ? diffRetry : `${published?.source_oid}:${run.state}:${diffRetry}`,
  );
  const { tools: allTools, checkout } = useMemo(() => collectTools(activity), [activity]);
  const first = attempt[0]?.sequence ?? 0;
  const tools = roleFilter
    ? allTools.filter(
        (t) => t.sequence >= first && typeof t.call_id === "string" && t.call_id.startsWith(`${roleFilter}:`),
      )
    : allTools;
  // Keep persisted sequence numbers for links. The virtual list uses indices local to the role.
  const logRows = useMemo(
    () =>
      roleFilter
        ? activity.filter(({ sequence, info: { kind, data } }) => {
            if (sequence < first) return false;
            if (kind === "tool.requested" || kind === "tool.result")
              return typeof data?.call_id === "string" && data.call_id.startsWith(`${roleFilter}:`);
            return data?.role === roleFilter || (roleFilter === "planner" && kind === "group.plan");
          })
        : activity,
    [activity, first, roleFilter],
  );
  const logJump = useMemo(() => {
    if (!jump || !roleFilter) return jump;
    const index = logRows.findIndex((row) => row.sequence === jump.index);
    return index < 0 ? undefined : { index };
  }, [jump, roleFilter, logRows]);
  const tool = follow
    ? tools.findLast((t) => !checkout || t.checkout === checkout)
    : tools.find((e) => e.sequence === selected);
  const tree = tool ? tool.checkout : checkout;
  const livePath = browsing || String(tool?.args?.path ?? "");
  function changeFollow(enabled: boolean) {
    if (enabled) setBrowsing("");
    setSelected(tool?.sequence);
    setJump(undefined);
    setFollow(enabled);
  }
  const messages = activity.filter((e) => e.info.kind === "message" && typeof e.info.data?.text === "string");
  const lastOutcome = activity.findLast(
    (e) =>
      ["error", "agent.assigned", "agent.queued", "run.started", "agent.published"].includes(e.info.kind) ||
      e.state === "Rework",
  )?.info;
  const modelError = lastOutcome?.kind === "error" && lastOutcome.data?.error;
  const timeline = activity.filter((row, i) => row.state !== activity[i - 1]?.state);
  const failure =
    tab === "changes" ? diff.error : tab === "checkpointsTab" ? (history.error ?? replay.error) : undefined;
  const timelinePanel = (
    <>
      <section className="j-card">
        <CardHead title={tr("taskTimeline")} icon="clock" />
        <div className={`${group ? "max-h-60" : "max-h-[520px]"} space-y-3 overflow-auto p-4 text-[13px]`}>
          {task?.description && <p className="whitespace-pre-wrap">{task.description}</p>}
          {timeline.map((e) => (
            <button
              key={e.sequence}
              className="j-run-event"
              title={tr("replayStage", term(e.state))}
              onClick={() => replayFrom({ index: activity.indexOf(e) })}
            >
              <Chip value={e.state} />
              <small className="text-[var(--muted)]">{time(e.created_at)}</small>
            </button>
          ))}
        </div>
      </section>
      {group && (
        <section className="j-card mt-4">
          <CardHead title={tr("groupPlan")} icon="users" />
          {children.error && (
            <p role="alert" className="p-3 text-sm text-[var(--bad)]">
              {children.error}
            </p>
          )}
          <Suspense fallback={<div aria-busy="true" className="h-40 bg-[var(--bg2)] motion-safe:animate-pulse" />}>
            <GroupHistory
              key={attempt[0]?.sequence}
              events={attempt}
              tools={allTools}
              members={children.value?.items}
              statusKind={statusKind}
              showPatch={(sequence) => {
                setSide(undefined);
                setTab("changes");
                setPatchSequence(sequence);
                requestAnimationFrame(() => {
                  panel.current?.scrollIntoView({ block: "start" });
                  panel.current
                    ?.querySelector<HTMLButtonElement>(".j-group-filter [aria-pressed=true]")
                    ?.focus({ preventScroll: true });
                });
              }}
              select={(sequence, role) => {
                setBrowsing("");
                setRoleFilter(role);
                setSide(undefined);
                setTab("live");
                setSelected(sequence);
                setFollow(false);
                setJump({ index: sequence });
              }}
            />
          </Suspense>
        </section>
      )}
    </>
  );
  const activityPanel = (
    <>
      {(modelError === "ModelOutputTruncated" || modelError === "ModelOutputFiltered") && (
        <p role="alert" className="p-3 text-sm text-[var(--bad)]">
          {term(modelError)}
        </p>
      )}
      {group && ["live", "logs"].includes(tab) && (
        <div className="j-group-filter" role="group" aria-label={tr("role")}>
          {["", "planner", "coder", "tester"].map((role) => (
            <button
              key={role}
              aria-pressed={roleFilter === role}
              onClick={() => {
                if (role === roleFilter) return;
                setRoleFilter(role);
                changeFollow(true);
              }}
            >
              {role ? term(role) : tr("all")}
            </button>
          ))}
        </div>
      )}
      {["live", "logs"].includes(tab) && (
        <div className="flex items-center justify-between gap-2 border-b border-[var(--line2)] px-4">
          <span className="flex min-w-0 items-center gap-2 text-xs font-semibold">
            <Icon name={tab === "live" ? "file" : "terminal"} size={15} />
            <span className="truncate font-mono" title={tab === "live" ? livePath : undefined}>
              {tab === "logs" ? tr("logs") : livePath || (tool?.name ? term(tool.name) : tr("tools"))}
            </span>
          </span>
          <label className="j-run-follow shrink-0">
            {tr("followAgent")}
            <input type="checkbox" role="switch" checked={follow} onChange={(e) => changeFollow(e.target.checked)} />
          </label>
        </div>
      )}
      {tab === "changes" && contributions.length > 0 && (
        <>
          <div className="j-group-filter" role="group" aria-label={tr("changes")}>
            <button aria-pressed={!contribution} onClick={() => setPatchSequence(undefined)}>
              {tr("combinedChanges")}
            </button>
            {["coder", "tester"].map((role) => {
              const entry = contributions.find((e) => e.info.data?.role === role);
              return (
                entry && (
                  <button
                    key={role}
                    aria-pressed={entry === contribution}
                    onClick={() => setPatchSequence(entry.sequence)}
                  >
                    {term(role)}
                  </button>
                )
              );
            })}
          </div>
          {contribution && diff.value && (
            <p className="j-muted px-4 pt-3 text-xs">
              {tr("worktreePatch")} ·{" "}
              <code title={`${diff.value.target_oid} → ${diff.value.source_oid}`}>
                {diff.value.target_oid.slice(0, 8)} → {diff.value.source_oid.slice(0, 8)}
              </code>
            </p>
          )}
        </>
      )}
      {failure && (
        <p role="alert" className="p-4 text-sm text-[var(--bad)]">
          {tab === "changes" && contribution && diff.status === 404 ? tr("childPatchUnavailable") : failure}
          {tab === "changes" && diff.status !== 404 && (
            <button className="j-btn ml-2" onClick={() => setDiffRetry((n) => n + 1)}>
              {tr("retry")}
            </button>
          )}
        </p>
      )}
      {tab === "live" &&
        (tool || tree ? (
          <RunTools
            api={api}
            base={base}
            repo={
              task &&
              `/api/v1/repositories/${encodeURIComponent(task.repository_owner)}/${encodeURIComponent(task.repository_name)}`
            }
            checkout={tree}
            filter={roleFilter}
            browsing={browsing}
            browse={(path) => {
              changeFollow(false);
              setBrowsing(path);
            }}
            tools={tools}
            tool={tool}
            group={group}
            select={(seq) => {
              setBrowsing("");
              setSelected(seq);
              setFollow(false);
              setJump({ index: seq });
            }}
          />
        ) : tools.length ? (
          <button className="j-btn m-4" onClick={() => setFollow(true)}>
            {tr("followAgent")}
          </button>
        ) : (
          <Empty
            title={tr("noToolCalls")}
            detail={run.state === "Created" ? tr("thisRunHasNotBeenDispatched") : tr("noToolCallsRecordedYet")}
          />
        ))}
      {["live", "logs"].includes(tab) && (
        <VirtualLog
          key={`${tab}:${roleFilter}`}
          rows={logRows}
          follow={follow}
          onBrowse={() => changeFollow(false)}
          jump={logJump}
          height={tab === "live" ? "h-44" : "h-[420px]"}
          render={(e) => (
            <>
              <span className="text-slate-400">
                #{e.sequence} {time(e.created_at)}{" "}
              </span>
              {term(e.state)} · {tab === "logs" ? e.message : activityLabel(e.info.kind, e.state, { tr, term })}
              {tab === "live" &&
                e.state === "Working" &&
                e.info.kind === "guidance.queued" &&
                typeof e.info.data?.text === "string" && (
                  <span className="break-all">
                    {" "}
                    · {String(e.info.author)} → {term(String(e.info.data.role))} · {e.info.data.text}
                  </span>
                )}
              {tab === "live" && e.state === "Working" && e.info.kind === "guidance.responded" && (
                <span> · #{String(e.info.data?.sequence)}</span>
              )}
              {tab === "live" &&
                ["takeover.released", "release_inspected"].includes(e.info.kind) &&
                typeof e.info.reason === "string" && <span className="break-all"> · {e.info.reason}</span>}
            </>
          )}
        />
      )}
      {(run.guidance || guidance.length > 0 || worker) && (
        <div hidden={tab !== "live"}>
          <Suspense fallback={null}>
            <RunGuidance
              key={run.id}
              api={api}
              url={`${base}/guidance`}
              target={run.guidance}
              events={guidance}
              group={group}
              filter={roleFilter}
            />
          </Suspense>
        </div>
      )}
      {tab === "changes" &&
        !failure &&
        (!diffUrl ? (
          <Empty title={tr("noLinkedPullRequest")} />
        ) : diff.value ? (
          <Suspense fallback={<p className="j-muted p-4 text-sm">{tr("loadingDiff")}</p>}>
            <ReviewDiff diff={diff.value} key={`${diff.value.source_oid}:${diff.value.target_oid}`} />
          </Suspense>
        ) : (
          <Empty title={tr("loadingDiff")} />
        ))}
      {tab === "checkpointsTab" && (
        <div className="space-y-3 p-4 text-sm">
          {messages.map((e) => (
            <p key={e.sequence} className="whitespace-pre-wrap rounded-lg bg-[var(--bg2)] p-3">
              {e.info.data?.text}
            </p>
          ))}
          {history.value?.items.length || (checkpoint && replay.value) ? (
            <>
              <select
                aria-label={tr("selectCheckpoint")}
                className="j-input"
                value={commit}
                onChange={(e) => setCheckpoint(e.target.value)}
              >
                {checkpoint && !history.value?.items.some((c) => c.id === checkpoint) && (
                  <option value={checkpoint}>
                    {tr("checkpointLabel")} · {checkpoint}
                  </option>
                )}
                {history.value?.items.map((c) => (
                  <option key={c.id} value={c.id}>
                    {time(c.authored_at)} · {shortId(c.id)} ·{" "}
                    {c.subject.replace(/^Checkpoint for (?=[a-f0-9]{40,64}$)/, `${tr("codeCommit")} `)}
                  </option>
                ))}
              </select>
              {replay.value ? (
                <>
                  <select
                    className="j-input"
                    aria-label={tr("snapshotFile")}
                    value={filename}
                    onChange={(e) => setFilename(e.target.value)}
                  >
                    {Object.keys(replay.value.files).map((name) => (
                      <option key={name}>{name}</option>
                    ))}
                  </select>
                  <pre className="max-h-96 overflow-auto whitespace-pre-wrap bg-[var(--code)] p-3 text-xs leading-6">
                    {replay.value.files[filename] || tr("emptyFile")}
                  </pre>
                </>
              ) : (
                !failure && <p>{tr("loadingSnapshot")}</p>
              )}
            </>
          ) : (
            !failure && <Empty title={history.value ? tr("noCheckpoints") : tr("loadingHistory")} />
          )}
        </div>
      )}
    </>
  );
  const infoPanel = (
    <section className="j-card">
      <CardHead title={tr("runDetails")} icon="play" />
      <dl className="grid grid-cols-[70px_minmax(0,1fr)] gap-2 p-4 text-[13px]">
        <dt className="j-muted">{tr("updatedLabel")}</dt>
        <dd>{time(run.updated_at)}</dd>
        <dt className="j-muted">{tr("worker")}</dt>
        <dd>{data.servers.find((s) => s.id === worker)?.name ?? String(worker ?? tr("unassigned"))}</dd>
        <dt className="j-muted">{tr("modelSnapshot")}</dt>
        <dd>
          {models.value?.items.length
            ? models.value.items.map((m) => (
                <p key={m.role}>
                  {term(m.role)} · {m.model}
                  <br />
                  <small>{m.harness}</small>
                </p>
              ))
            : models.value
              ? tr("notLinked")
              : "—"}
        </dd>
        <dt className="j-muted">{tr("rework")}</dt>
        <dd>
          {run.rework_count} / {task?.max_rework ?? "—"}
        </dd>
        <dt className="j-muted">{tr("reviewPolicy")}</dt>
        <dd>{term(task?.merge_policy ?? "—")}</dd>
        {published?.source_oid && (
          <>
            <dt className="j-muted">{tr("codeCommit")}</dt>
            <dd className="font-mono">{String(published.source_oid)}</dd>
          </>
        )}
        {pr && (
          <>
            <dt className="j-muted">{tr("branches")}</dt>
            <dd className="font-mono">agent/{run.id}</dd>
            <a className="j-btn j-btn-sm col-span-full mt-2" href={`#/pr/${encodeURIComponent(pr)}`}>
              {tr("viewPullRequest")}
            </a>
          </>
        )}
      </dl>
    </section>
  );
  return (
    <RunPanels
      ref={panel}
      side={side}
      onSide={setSide}
      timeline={timelinePanel}
      info={infoPanel}
      tab={tab}
      onTab={setTab}
    >
      {activityPanel}
    </RunPanels>
  );
}

type AutoConfig = { command: string[]; held: boolean };
function AutoMergeSetup({ url, api, onConfirmed }: { url: string; api: Api; onConfirmed: () => void }) {
  const { tr } = useLanguage();
  const [command, setCommand] = useState("");
  const [held, setHeld] = useState(true);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useFeedback();
  async function confirm(e: FormEvent) {
    e.preventDefault();
    if (saving) return;
    const args = command.trim().split(/\r?\n/);
    if (!args[0] || args.length > 64 || args.some((a) => !a.trim())) {
      setError("enterAProgramAndArgumentsOnePer");
      return;
    }
    if (
      !window.confirm(
        tr(
          "confirmAutoMerge",
          JSON.stringify(args),
          held ? tr("putOnHoldUntilReleasedInThe") : tr("mergeAutomaticallyWhenChecksPass"),
        ),
      )
    )
      return;
    setSaving(true);
    setError("");
    try {
      await api(url, { method: "POST", body: JSON.stringify({ command: args, held, confirm: true }) });
      onConfirmed();
    } catch (e) {
      setError(asError(e));
    } finally {
      setSaving(false);
    }
  }
  return (
    <form className="mt-4 space-y-3 border-t border-[var(--line)] pt-4 text-sm" onSubmit={confirm}>
      <b>{tr("confirmAutomaticMerging")}</b>
      <p className="text-xs text-[var(--muted)]">{tr("setTheRequiredTestOnTheWorker")}</p>
      <textarea
        required
        aria-label={tr("requiredTestCommand")}
        className="j-input min-h-20 py-2 font-mono"
        placeholder={"python3\ntest_health.py"}
        value={command}
        onChange={(e) => setCommand(e.target.value)}
      />
      <label className="flex items-center gap-2">
        <input type="checkbox" checked={held} onChange={(e) => setHeld(e.target.checked)} />
        {tr("holdTestingAndMergingUntilAnAdministrator")}
      </label>
      {error && (
        <p role="alert" className="text-[var(--bad)]">
          {error}
        </p>
      )}
      <button className="j-btn j-btn-sm" disabled={saving || !command.trim()}>
        {tr("lockCommandAndConfirm")}
      </button>
    </form>
  );
}

function RunDetailPage({
  initialJob,
  initialCheckpoint,
  detail,
  data,
  api,
  onTransition,
  refreshTakeover,
}: {
  detail: NonNullable<DetailState>;
  data: DataState;
  api: <T>(endpoint: string, options?: RequestInit) => Promise<T>;
  onTransition: (
    id: string,
    state: string,
    autoChecks?: boolean,
    postMergeChecks?: boolean,
    target?: WorkflowTarget,
    grant?: WorkflowGrant,
  ) => Promise<void>;
  refreshTakeover: () => Promise<void>;
  initialJob: string;
  initialCheckpoint: string;
}) {
  const { tr, term, time, diagnostic } = useLanguage();
  const errorText = useErrorText();
  const { run, events, takeover } = detail;
  const history = useJobHistory(api, run, initialJob);
  const activity = useMemo(() => events.map((event) => ({ ...event, info: parseActivity(event) })), [events]);
  const assignment = activity.findLast((e) => e.info.kind === "agent.assigned")?.info;
  const worker = assignment?.worker;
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
  // A deep link can arrive after another tab created the task. Only fetch the missing row.
  const knownTask = data.tasks.find((item) => item.id === run.task_id);
  const [taskVersion, retryTask] = useState(0);
  const linked = useResource<Task>(
    api,
    knownTask || !run.task_id ? undefined : `/api/v1/tasks/${encodeURIComponent(run.task_id)}`,
    taskVersion,
  );
  const task = knownTask ?? (linked.value?.id === run.task_id ? linked.value : undefined);
  const current = phaseIndex(
    events.findLast((e) => !["Cancelled", "Paused", "NeedsHuman"].includes(e.state))?.state ?? run.state,
  );
  const terminal = ["Succeeded", "RolledBack", "Cancelled"].includes(run.state);
  const takeoverActive = takeover?.status === "active";
  const preview = run.takeover_preview;
  const [handoff, setHandoff] = useState<TakeoverAction>();
  const [editing, setEditing] = useState<Workspace>();
  const verifiedCommit = takeover?.status === "returned" && takeover.workspace_attempt && takeover.commit_id;
  const workspace =
    takeoverActive && takeover.holder === data.identity?.user.username && detail.workspace?.takeover_id === takeover.id
      ? detail.workspace
      : undefined;
  const isAuto = task?.merge_policy === "auto";
  const admin = !!data.identity?.is_superadmin;
  const workers = data.servers.filter((s) => s.role === "worker" && (admin || s.permissions?.can_use));
  const targets = data.servers.filter((s) => s.role === "deploy" && (admin || s.permissions?.deploy));
  const bindable = ["Created", "Queued", "Planning", "Working", "Reviewing"].includes(run.state);
  const assigned = new Set([worker, ...(history.page?.workers ?? [])]);
  const eligible = run.state === "Created" && task && coder && (admin || (!isAuto && workers.length > 0));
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
  const [autoChecks, setAutoChecks] = useState(false);
  const [runChecks, setRunChecks] = useState(false);
  const [checkVersion, reloadChecks] = useState(0);
  const baseline = useResource<WorkflowPreview>(
    api,
    canDispatch && runChecks ? `/api/v1/runs/${encodeURIComponent(run.id)}/workflows?event=jewel.run` : undefined,
    checkVersion,
  );
  const target =
    runChecks && baseline.value?.items.length && baseline.value.items.every((item) => item.jobs && !item.reason)
      ? { branch: baseline.value.branch, revision: baseline.value.revision }
      : undefined;
  const [postMergeChecks, setPostMergeChecks] = useState(false);
  const [grantVersion, reloadGrants] = useState(0);
  const [grantPath, setGrantPath] = useState("");
  const [confirmedGrant, confirmGrant] = useState<WorkflowGrant>();
  function resetGrant(path = "") {
    setGrantPath(path);
    confirmGrant(undefined);
  }
  const showGrants = canDispatch && admin && postMergeChecks;
  const trustedReady = data.servers.some(
    (s) =>
      s.role === "trusted" &&
      s.status === "ready" &&
      !!s.host_key_confirmed &&
      s.last_probe?.node.job_env_pipe === 1 &&
      s.last_probe.node.job_deadline === 1 &&
      s.last_probe.node.job_sandbox === 1,
  );
  const grants = useResource<GrantPreview>(
    api,
    showGrants ? `/api/v1/runs/${encodeURIComponent(run.id)}/workflow-grant` : undefined,
    grantVersion,
  );
  const bindings = grants.value?.items.find((item) => item.path === grantPath)?.bindings;
  const grant = showGrants && confirmedGrant?.bindings === bindings ? confirmedGrant : undefined;
  const canControl = run.can_control && !terminal && run.state !== "Merged";
  const canCancel = canControl && !takeoverActive;
  const canPause =
    canCancel && (run.state === "Paused" ? run.can_resume : !["Created", "NeedsHuman"].includes(run.state));
  const canTakeover = canCancel && data.identity && preview && preview.previous_lease === (takeover?.id ?? null);
  // SSE can show edits before the debounced detail request brings in the
  // corresponding attempt. Never open a confirmation for the preceding one.
  const previewPending =
    preview?.state !== events.at(-1)?.state ||
    (preview?.state === "Working" && !!assignment?.attempt && preview.attempt !== assignment.attempt);
  const [seek, setSeek] = useState<{ index: number }>();
  const phases = useMemo(() => {
    const positions = new Map<number, number>();
    events.forEach((e, i) => {
      if (e.state !== events[i - 1]?.state && !["Paused", "Cancelled", "NeedsHuman"].includes(e.state)) {
        const phase = Math.min(7, phaseIndex(e.state));
        if (!positions.has(phase)) positions.set(phase, i);
      }
    });
    return positions;
  }, [events]);
  const stepper = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const rail = stepper.current;
    const step = rail?.querySelector<HTMLElement>("[aria-current=step]");
    if (!rail || !step) return;
    const observer = new ResizeObserver(() => {
      rail.scrollLeft = step.offsetLeft + (step.offsetWidth - rail.clientWidth) / 2;
    });
    observer.observe(rail);
    return () => observer.disconnect();
  }, [current]);
  return (
    <>
      <div className="j-card mb-4 p-4">
        <div className="flex items-start justify-between gap-4 max-[820px]:block">
          <div className="min-w-0">
            <div className="mb-2 flex flex-wrap items-center gap-2 text-xs text-[var(--muted)]">
              <span>{tr("runLabel")}</span>
              <span>/</span>
              <span className="font-mono">
                {tr("runIdPrefix")}
                {shortId(run.id)}
              </span>
              <Chip value={run.state} pulse={!terminal && statusKind(run.state) === "run" && run.state !== "Created"} />
              {task && (
                <a
                  className="j-chip max-w-full truncate hover:text-[var(--brand)]"
                  href={`#/r/${task.repository_owner}~${task.repository_name}`}
                >
                  {task.repository_owner}/{task.repository_name}
                </a>
              )}
              {task && <span className="j-chip">{task.mode === "group" ? tr("group") : tr("singleAgent")}</span>}
            </div>
            <h1 className="text-xl font-bold">{task?.title ?? `${tr("runLabel")} ${shortId(run.id)}`}</h1>
            {!task &&
              (linked.error || linked.value ? (
                <p role="alert" className="mt-1 text-sm text-[var(--warn)]">
                  {linked.error || tr("noLinkedTask")}{" "}
                  <button className="j-btn j-btn-sm max-[820px]:min-h-11" onClick={() => retryTask((v) => v + 1)}>
                    {tr("retry")}
                  </button>
                </p>
              ) : (
                <p role="status" className="mt-1 text-sm text-[var(--muted)]">
                  {tr(run.task_id ? "loadingDetails" : "noLinkedTask")}
                </p>
              ))}
          </div>
          <div className="j-run-actions flex flex-wrap gap-2 self-center">
            {workspace && (
              <button className="j-btn j-btn-sm j-btn-primary" disabled={busy} onClick={() => setEditing(workspace)}>
                <Icon name="file" size={15} />
                {tr("workspaceEdit")}
              </button>
            )}
            {canDispatch && (
              <>
                <div className="grid min-w-0 gap-1 self-center text-[13px] max-[820px]:w-full">
                  <label className="flex cursor-pointer items-center gap-2 max-[820px]:min-h-11">
                    <input
                      type="checkbox"
                      className="size-4 shrink-0 accent-[var(--brand)]"
                      checked={runChecks}
                      disabled={busy}
                      onChange={(e) => {
                        setRunChecks(e.target.checked);
                        reloadChecks((v) => v + 1);
                      }}
                    />
                    {tr("runChecks")}
                  </label>
                  <label className="flex cursor-pointer items-center gap-2 max-[820px]:min-h-11">
                    <input
                      type="checkbox"
                      className="size-4 shrink-0 accent-[var(--brand)]"
                      checked={autoChecks}
                      disabled={busy}
                      onChange={(e) => setAutoChecks(e.target.checked)}
                    />
                    {tr("autoChecks")}
                  </label>
                  {admin && (
                    <label className="flex cursor-pointer items-center gap-2 max-[820px]:min-h-11">
                      <input
                        type="checkbox"
                        className="size-4 shrink-0 accent-[var(--brand)]"
                        checked={postMergeChecks}
                        disabled={busy}
                        onChange={(e) => {
                          setPostMergeChecks(e.target.checked);
                          resetGrant();
                          reloadGrants((v) => v + 1);
                        }}
                      />
                      {tr("postMergeChecks")}
                    </label>
                  )}
                </div>
                <button
                  className="j-btn j-btn-sm j-btn-primary"
                  disabled={busy || (runChecks && !target) || (!!grantPath && !grant)}
                  onClick={() =>
                    act(() => onTransition(run.id, "dispatch", autoChecks, admin && postMergeChecks, target, grant))
                  }
                >
                  {tr("dispatchAgent")}
                </button>
              </>
            )}
            {canPause && (
              <button
                className="j-btn j-btn-sm"
                disabled={busy}
                onClick={() => act(() => onTransition(run.id, run.state === "Paused" ? "Queued" : "Paused"))}
              >
                <Icon name={run.state === "Paused" ? "resume" : "pause"} size={15} />
                {run.state === "Paused" ? tr("resume") : tr("pause")}
              </button>
            )}
            {canControl &&
              preview &&
              takeoverActive &&
              preview.previous_lease === takeover.id &&
              takeover.holder === data.identity?.user.username && (
                <button
                  className="j-btn j-btn-sm j-btn-warn"
                  disabled={busy}
                  onClick={() => setHandoff({ kind: "return", lease: takeover, preview, discard: !!workspace })}
                >
                  {tr("returnWorkspace")}
                </button>
              )}
            {admin && preview && takeoverActive && preview.previous_lease === takeover.id && (
              <button
                className="j-btn j-btn-sm j-btn-danger"
                disabled={busy}
                onClick={() => setHandoff({ kind: "release", lease: takeover, preview })}
              >
                {tr("releaseTakeover")}
              </button>
            )}
            {canCancel && (
              <button
                className="j-btn j-btn-sm j-btn-danger"
                disabled={busy}
                onClick={() => act(() => onTransition(run.id, "Cancelled"))}
              >
                <Icon name="x" size={15} />
                {tr("cancel")}
              </button>
            )}
            {canTakeover && (
              <button
                className="j-btn j-btn-sm j-btn-warn"
                disabled={busy || previewPending}
                onClick={() => setHandoff({ kind: "acquire", preview })}
              >
                <Icon name="hand" size={15} />
                {tr("takeOver")}
              </button>
            )}
          </div>
        </div>
        {showGrants && (
          <section
            className="j-divider mt-3 min-w-0 space-y-2 border-t pt-3 text-sm [overflow-wrap:anywhere]"
            aria-label={tr("grantTitle")}
          >
            <div className="flex items-center justify-between gap-2">
              <strong>{tr("grantTitle")}</strong>
              <button
                className="j-btn j-btn-sm shrink-0 max-[820px]:min-h-11"
                disabled={busy || (!grants.value && !grants.error)}
                onClick={() => {
                  resetGrant();
                  reloadGrants((v) => v + 1);
                }}
              >
                <Icon name="rotate" size={15} />
                {tr("refresh")}
              </button>
            </div>
            {grants.error ? (
              <p role="alert">{grants.status === 404 ? tr("workflowNoBranch") : grants.error}</p>
            ) : !grants.value ? (
              <p role="status">{tr("loadingDetails")}</p>
            ) : !grants.value.items.length ? (
              <p className="j-muted">{tr("grantEmpty")}</p>
            ) : (
              <>
                <select
                  aria-label={tr("grantTitle")}
                  className="j-input w-full min-w-0 max-w-full max-[820px]:min-h-11"
                  value={grantPath}
                  disabled={busy || !window.isSecureContext}
                  onChange={(e) => resetGrant(e.target.value)}
                >
                  <option value="">{tr("grantNone")}</option>
                  {grants.value.items.map((item) => (
                    <option key={item.path} value={item.path} disabled={!item.bindings}>
                      {item.path}
                      {!item.bindings && ` · ${tr("grantUnavailable")}`}
                    </option>
                  ))}
                </select>
                {!window.isSecureContext && <p className="j-muted">{tr("workflowHttps")}</p>}
                {bindings && (
                  <>
                    <code className="block text-xs">
                      {grants.value.branch} · {grants.value.revision}
                    </code>
                    <ul className="max-h-56 space-y-2 overflow-y-auto" tabIndex={0} aria-label={tr("workflowValues")}>
                      {bindings.map((b) => (
                        <li key={`${b.job}:${b.env}`}>
                          <code>
                            {b.job} · {b.env} ← {b.name}
                          </code>
                          <span className="j-muted block text-xs">
                            {tr(b.kind === "secret" ? "workflowSecret" : "workflowVariable")} ·{" "}
                            {term(b.scope.split(":")[0])} · <code title={b.revision}>{b.revision.slice(-12)}</code>
                          </span>
                        </li>
                      ))}
                    </ul>
                    <p className="j-muted">{tr("grantPolicy")}</p>
                    {!trustedReady && (
                      <p role="status" className="j-muted">
                        {tr("grantWaiting")}
                      </p>
                    )}
                    <label className="flex min-h-11 cursor-pointer items-center gap-2">
                      <input
                        type="checkbox"
                        className="size-4 shrink-0 accent-[var(--brand)]"
                        disabled={busy}
                        checked={!!grant}
                        onChange={(e) =>
                          confirmGrant(
                            e.target.checked && grants.value
                              ? {
                                  branch: grants.value.branch,
                                  revision: grants.value.revision,
                                  path: grantPath,
                                  bindings,
                                }
                              : undefined,
                          )
                        }
                      />
                      {tr("grantConfirm")}
                    </label>
                  </>
                )}
              </>
            )}
          </section>
        )}
        {canDispatch && runChecks && (
          <section
            className="j-run-baseline j-divider mt-3 space-y-2 border-t pt-3 text-sm [overflow-wrap:anywhere]"
            aria-label={tr("runBaseline")}
            aria-live="polite"
          >
            <div className="flex items-center justify-between gap-2">
              <p className="j-muted">{tr("runChecksHint")}</p>
              <button
                className="j-btn j-btn-sm shrink-0 max-[820px]:min-h-11"
                disabled={busy || (!baseline.value && !baseline.error)}
                onClick={() => reloadChecks((v) => v + 1)}
              >
                <Icon name="rotate" size={15} />
                {tr("refresh")}
              </button>
            </div>
            {baseline.error ? (
              <p role="alert">{baseline.status === 404 ? tr("workflowNoBranch") : baseline.error}</p>
            ) : !baseline.value ? (
              <p>{tr("loadingDetails")}</p>
            ) : (
              <>
                <code className="text-xs">
                  {baseline.value.branch} · {baseline.value.revision}
                </code>
                {!baseline.value.items.length && <p role="alert">{diagnostic("no_run_workflow")}</p>}
                {baseline.value.items.map((item) => (
                  <div key={item.path} className="flex flex-wrap justify-between gap-2 text-xs">
                    <code>{item.path}</code>
                    {item.reason ? (
                      <span role="alert" className="text-[var(--warn)]">
                        {diagnostic(item.reason)}
                      </span>
                    ) : (
                      <span>{tr("runWorkflowJobs", item.jobs!)}</span>
                    )}
                  </div>
                ))}
              </>
            )}
          </section>
        )}
        <StreamNotice state={detail.stream} />
        {detail.refreshError && (
          <p role="alert" className="mt-3 text-sm text-[var(--warn)]">
            {tr("refreshFailedShowingThePreviousResultAnd")}
            {errorText(detail.refreshError)}
          </p>
        )}
        {targets.length > 0 &&
          (bindable || phaseIndex(run.state) >= 7 || ["Merged", "NeedsHuman"].includes(run.state)) && (
            <Suspense fallback={<p role="status">{tr("loadingDetails")}</p>}>
              <ReleaseTarget
                key={`${run.id}:${bindable}`}
                admin={admin}
                api={api}
                run={run.id}
                targets={targets}
                bindable={bindable}
                workers={workers.filter((s) => assigned.has(s.id))}
              />
            </Suspense>
          )}
        {eligible &&
          isAuto &&
          (!dual ? (
            <p className="mt-3 text-sm text-[var(--warn)]">{tr("automaticMergingRequiresSeparateCodingAndReview")}</p>
          ) : config.error ? (
            <p role="alert">
              {config.error}{" "}
              <button className="j-btn j-btn-sm" onClick={() => reloadConfig((v) => v + 1)}>
                {tr("retry")}
              </button>
            </p>
          ) : config.value?.configuration ? (
            <p className="mt-3 break-all text-xs">
              {tr("automaticMergingConfirmed")}{" "}
              {config.value.configuration.held ? tr("onHold") : tr("queueAutomatically")} {tr("requiredTest")}{" "}
              {JSON.stringify(config.value.configuration.command)}
            </p>
          ) : config.value ? (
            <AutoMergeSetup api={api} url={autoUrl} onConfirmed={() => reloadConfig((v) => v + 1)} />
          ) : (
            <p>{tr("loadingMergeSettings")}</p>
          ))}
        {models.error && (
          <p className="mt-3 text-sm text-[var(--bad)]" role="alert">
            {models.error}
          </p>
        )}
        {run.state === "Created" && task && !models.error && models.value && !coder && (
          <p className="mt-3 text-sm text-[var(--muted)]">
            {tr("noCodingModelWasLinkedWhenThis")}
            <a
              className="text-[var(--brand)]"
              href={"#/r/" + task.repository_owner + "~" + task.repository_name + "/settings"}
            >
              {tr("repositorySettings")}
            </a>
            {tr("linkAModelAndCreateANew")}
          </p>
        )}
        {(canDispatch || run.state === "Queued" || run.state === "Rework") &&
          !workers.some((s) => agentWorker(s) && s.capacity >= (task?.mode === "group" ? 2 : 1)) && (
            <p className="mt-3 text-sm text-[var(--warn)]">
              {tr(task?.mode === "group" ? "groupsNeedAReadyWorkerWithAt" : "waitingForWorker")}{" "}
              <a href="#/servers" className="underline">
                {tr("openServers")}
              </a>
            </p>
          )}
        {takeoverActive && (
          <p
            role="status"
            className="mt-3 flex items-center gap-2 rounded-[10px] bg-[var(--warn-soft)] px-3 py-2 text-sm"
          >
            <Icon name="hand" size={16} />
            <span>
              <strong>{takeover.holder}</strong> {tr("takeoverExpiry")} {time(takeover.expires_at)}
            </span>
          </p>
        )}
        {takeover?.status === "returned" && (takeover.note || verifiedCommit) && (
          <details className="mt-3 rounded-[10px] bg-[var(--bg2)] px-3 py-2 text-sm">
            <summary className="cursor-pointer">
              {tr("handoffHistory", takeover.holder, time(takeover.returned_at ?? undefined))}
            </summary>
            <p className="mt-2 max-h-40 overflow-auto whitespace-pre-wrap">{takeover.note}</p>
            {verifiedCommit && (
              <pre className="mt-2 max-h-40 overflow-auto text-xs">
                {verifiedCommit}
                {"\n"}
                {takeover.diff_summary}
              </pre>
            )}
          </details>
        )}
        {run.state === "Paused" && (takeover?.status === "released" || takeover?.status === "expired") && (
          <p role="status" className="mt-3 text-sm text-[var(--warn)]">
            {term(`takeover.${takeover.status}`)} · {tr(run.can_resume ? "stillPaused" : "dispatchStopped")}
          </p>
        )}
        <div className="j-run-steps" ref={stepper}>
          {phaseNames.map((phase, index) => {
            const position = phases.get(index);
            const active = index === Math.min(7, current);
            const done = index < current || (active && run.state === "Merged");
            const kind = done ? "ok" : active ? (run.state === "Approved" ? "run" : statusKind(run.state)) : "next";
            return (
              <button
                key={phase}
                disabled={position === undefined}
                data-kind={kind}
                aria-current={active ? "step" : undefined}
                title={position === undefined ? undefined : tr("replayStage", term(phase))}
                onClick={() => position !== undefined && setSeek({ index: position })}
              >
                <span>
                  {done ? (
                    <Icon name="check" size={14} />
                  ) : active ? (
                    kind === "run" ? (
                      <i className="j-pulse" />
                    ) : (
                      <Icon name={run.state === "Paused" ? "pause" : "alert"} size={14} />
                    )
                  ) : (
                    index + 1
                  )}
                </span>
                {term(phase)}
              </button>
            );
          })}
        </div>
      </div>
      <RunActivity
        activity={activity}
        task={task}
        worker={worker}
        seek={seek}
        initialCheckpoint={initialCheckpoint}
        detail={detail}
        data={data}
        api={api}
        models={models}
      />
      {history.page?.queued &&
        !workers.some(
          (s) => s.status === "ready" && s.last_probe?.node.job_sandbox === 1 && s.last_probe.node.job_deadline === 1,
        ) && (
          <p role="status" className="flex items-start gap-2 text-sm text-[var(--muted)]">
            <Icon name="alert" size={16} />
            {tr("waitingForSandbox")}
          </p>
        )}
      <WorkflowJobs key={initialJob} history={history} api={api} initial={initialJob} refresh={refreshTakeover}>
        {admin && history.page?.workflow_grant && (
          <GrantReceipt
            api={api}
            run={run.id}
            receipt={history.page.workflow_grant}
            discovery={history.page.post_merge_discovery}
            refresh={history.retry}
          />
        )}
        {admin && !trustedReady && history.page?.items.some((j) => j.trusted && j.state === "queued") && (
          <p role="status" className="j-muted px-[18px] py-3 text-sm">
            {tr("grantWaiting")}
          </p>
        )}
        {(admin || workers.length > 0) && <ManualWorkflows api={api} run={run.id} refresh={refreshTakeover} />}
        {admin && <WorkflowSchedules api={api} run={run.id} />}
        {admin && <PushWorkflows api={api} run={run.id} />}
      </WorkflowJobs>
      {editing && (
        <Suspense fallback={<p role="status">{tr("loadingDetails")}</p>}>
          <WorkspaceEditor
            session={editing}
            current={workspace}
            receipt={
              takeover?.id === editing.takeover_id && takeover.workspace_attempt === editing.attempt
                ? verifiedCommit || undefined
                : undefined
            }
            run={run.id}
            api={api}
            refresh={refreshTakeover}
            close={() => setEditing(undefined)}
            events={events}
          />
        </Suspense>
      )}
      {handoff && (
        <Suspense fallback={<p role="status">{tr("loadingDetails")}</p>}>
          <TakeoverDialog
            action={handoff}
            active={takeoverActive ? takeover.id : undefined}
            current={handoff.kind === "acquire" && previewPending ? undefined : preview}
            run={run.id}
            api={api}
            refresh={refreshTakeover}
            close={() => setHandoff(undefined)}
          />
        </Suspense>
      )}
    </>
  );
}

function RepositoriesPage({ data, onNewRepo }: { data: DataState; onNewRepo: () => void }) {
  const { tr, term, time } = useLanguage();
  return (
    <>
      <PageHead
        title={tr("repositories")}
        description={tr("organizeCodeIssuesPullRequestsAndAgent")}
        action={
          <div className="flex flex-wrap gap-2">
            {data.identity && (
              <a className="j-btn" href="#/imports">
                {tr("importRepositories")}
              </a>
            )}
            <button className="j-btn j-btn-primary" onClick={onNewRepo}>
              <Icon name="plus" size={16} />
              {tr("newRepository")}
            </button>
          </div>
        }
      />
      <div className="j-card">
        <CardHead title={tr("repositoriesHeading")} />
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
                  {term(repo.visibility)} {tr("defaultBranch")} {repo.default_branch} {tr("created")}{" "}
                  {time(repo.created_at)}
                </small>
              </span>
              <span className="flex items-center gap-1 text-xs text-[var(--brand)]">
                {tr("viewRepositoryLabel")} <Icon name="chevron" size={14} />
              </span>
            </a>
          ))
        ) : (
          <Empty
            title={tr("noRepositoriesYet")}
            detail={tr("createAPrivateRepositoryThenPushOver")}
            action={
              <button className="j-btn j-btn-primary j-btn-sm" onClick={onNewRepo}>
                <Icon name="plus" size={15} />
                {tr("newRepository")}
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
  const { tr, term } = useLanguage();
  const [repoSlug, tab = ""] = slug.split("/");
  const [owner, name] = decodeURIComponent(repoSlug).split("~");
  const [filter, setFilter] = useState("");
  const [proposed, setProposed] = useState<PullDraft>();
  const repo = data.repositories.find((item) => item.owner === owner && item.name === name);
  if (!repo)
    return <Empty title={tr("repositoryNotFound")} action={<a href="#/repos">{tr("backToRepositoriesLabel")}</a>} />;
  const tasks = data.tasks.filter((t) => t.repository_id === repo.id);
  const runs = data.runs.filter((r) => tasks.some((t) => t.id === r.task_id));
  const prCount = data.pullRequests.filter((p) => p.repository_id === repo.id).length;
  const tabs: [string, string][] = [
    ["", tr("code")],
    ["issues", tr("issues")],
    ["pulls", tr("pullRequestsTab")],
    ["runs", tr("runs")],
    ["commits", tr("commitsLabel")],
    ["branches", tr("branches")],
    ["settings", tr("settings")],
  ];
  return (
    <>
      <div className="mb-2">
        <div className="mb-1 text-xs text-[var(--brand)]">
          {tr("repositoryBreadcrumb")} {owner}
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <h1 className="flex items-center gap-2 text-[23px] font-bold">
            <Icon name="book" size={21} />
            {owner}/{name}
          </h1>
          <span className="j-chip">{term(repo?.visibility ?? "private")}</span>
          <span className="ml-auto flex gap-2">
            <button className="j-btn j-btn-sm" onClick={() => onModal("clone")}>
              <Icon name="branch" size={15} />
              {tr("clone")}
            </button>
            <button className="j-btn j-btn-sm j-btn-primary" onClick={onNewTask}>
              <Icon name="sparkle" size={15} />
              {tr("newTask")}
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
            <button className="j-btn j-btn-primary j-btn-sm" onClick={() => setProposed({ source: "" })}>
              {tr("newPullRequest")}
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

type PullDraft = { source: string; target?: string; title?: string; body?: string };

function NewPullRequest({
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
  const branches = useResource<{ items: BranchSummary[] }>(
    api,
    `/api/v1/repositories/${repo.owner}/${repo.name}/branches`,
  );
  const choices = branches.value?.items.filter((b) => !b.name.startsWith("agent/")) ?? [];
  const [source, setSource] = useState(initial.source);
  const [target, setTarget] = useState(initial.target ?? repo.default_branch);
  const [error, setError] = useFeedback();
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
      setError(asError(e));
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
          <>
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
          </>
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

function RepoCode({
  propose,
  repo,
  data,
  api,
  owner,
  name,
}: {
  repo?: Repository;
  propose: (draft: PullDraft) => void;
  data: DataState;
  api: <T>(path: string, init?: RequestInit) => Promise<T>;
  owner: string;
  name: string;
}) {
  const { tr, term, time } = useLanguage();
  const defaultRef = repo?.default_branch ?? "main";
  const [refName, setRefName] = useState(defaultRef);
  const [currentPath, setCurrentPath] = useState("");
  const [entries, setEntries] = useState<TreeEntry[]>([]);
  const [branchItems, setBranchItems] = useState<BranchSummary[]>([]);
  const [file, setFile] = useState<import("./RepoFile").SourceFile | null>(null);
  const [adding, setAdding] = useState(false);
  const [searching, setSearching] = useState(false);
  const [editing, setEditing] = useState(false);
  const [head, setHead] = useState("");
  const [loading, setLoading] = useState(true);
  const [error, setError] = useFeedback();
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
        if (!signal.aborted) setError(asError(e));
      })
      .finally(() => {
        if (!signal.aborted) setLoading(false);
      });
    return () => {
      controller.abort();
      pendingFile.current?.abort();
    };
  }, [api, repositoryUrl, refName, currentPath, reload]);
  function goToPath(path: string) {
    if (editing) return false;
    pendingFile.current?.abort();
    setCurrentPath(path);
    setFile(null);
    setEditing(false);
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
        setFile({ path, content, oid: head, mode: entry.mode });
      }
    } catch (e) {
      if (!controller.signal.aborted) setError(asError(e));
    }
  }
  const parts = currentPath ? currentPath.split("/") : [];
  return (
    <div className={editing ? "" : "grid grid-cols-[minmax(0,1fr)_320px] gap-4 max-[820px]:block"}>
      <div>
        {!editing && (
          <>
            <div className="mb-3 flex flex-wrap items-center gap-3">
              <select
                className="j-input max-w-[220px]"
                value={refName}
                aria-label={tr("currentBranch")}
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
              {head && (
                <button
                  className="j-btn j-btn-sm max-[820px]:min-h-11"
                  aria-haspopup="dialog"
                  onClick={() => {
                    pendingFile.current?.abort();
                    setSearching(true);
                  }}
                >
                  <Icon name="search" size={15} />
                  {tr("codeSearch")}
                </button>
              )}
              {head && (
                <button
                  className="j-btn j-btn-sm max-[820px]:min-h-11"
                  aria-haspopup="dialog"
                  onClick={() => {
                    pendingFile.current?.abort();
                    setAdding(true);
                  }}
                >
                  <Icon name="plus" size={15} />
                  {tr("newFile")}
                </button>
              )}
              {adding && head && (
                <Suspense fallback={<span role="status">{tr("loadingDetails")}</span>}>
                  <NewFile
                    key={head}
                    api={api}
                    url={repositoryUrl}
                    branch={refName}
                    head={head}
                    directory={currentPath}
                    close={() => setAdding(false)}
                    open={(path) => {
                      setAdding(false);
                      setCommitted("");
                      setError("");
                      setFile({ path, oid: head, content: "", mode: "100644", added: true });
                      setEditing(true);
                    }}
                  />
                </Suspense>
              )}
              {searching && head && (
                <Suspense fallback={<span role="status">{tr("loadingDetails")}</span>}>
                  <CodeSearch
                    key={head}
                    api={api}
                    url={repositoryUrl}
                    branch={refName}
                    head={head}
                    directory={currentPath}
                    close={() => setSearching(false)}
                    open={(hit) => {
                      setSearching(false);
                      setCommitted("");
                      setError("");
                      setFile(hit);
                    }}
                    refresh={() => {
                      setSearching(false);
                      goToPath("");
                      refresh((n) => n + 1);
                    }}
                  />
                </Suspense>
              )}
              {head && !protectedRef && (
                <button className="j-btn j-btn-primary j-btn-sm" onClick={() => propose({ source: refName })}>
                  {tr("newPullRequest")}
                </button>
              )}
              <button
                className="j-btn j-btn-sm"
                disabled={loading}
                onClick={() => {
                  if (goToPath(currentPath)) refresh((n) => n + 1);
                }}
              >
                {tr("refresh")}
              </button>
            </div>
            <div className="mb-3 flex flex-wrap items-center gap-1 text-xs text-[var(--muted)]">
              <button className="font-semibold text-[var(--brand)]" onClick={() => goToPath("")}>
                {owner}/{name}
              </button>
              {parts.map((part, index) => {
                const path = parts.slice(0, index + 1).join("/");
                return (
                  <span key={path} className="min-w-0 break-all">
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
                <Empty title={tr("loadingFileTree")} />
              ) : entries.length ? (
                entries.map((entry) => (
                  <button
                    className="flex w-full items-center gap-3 border-b px-[18px] py-3 text-left last:border-0 hover:bg-[var(--bg2)]"
                    style={{ borderColor: "var(--line2)" }}
                    key={entry.name}
                    onClick={() => open(entry)}
                  >
                    <Icon name={entry.kind === "tree" ? "folder" : "file"} size={16} />
                    <span className="min-w-0 font-semibold break-all text-[var(--brand)]">{entry.name}</span>
                    <span className="ml-auto text-xs text-[var(--muted)]">
                      {entry.kind === "tree" ? tr("directory") : tr("view")}
                    </span>
                  </button>
                ))
              ) : (
                <Empty
                  title={error ? tr("cannotReadFileTree") : head ? tr("emptyDirectory") : tr("noCommitsYet")}
                  detail={!head && !error ? tr("useTheCloneUrlAboveToPush") : undefined}
                />
              )}
            </div>
          </>
        )}
        {file && (
          <Suspense fallback={<p role="status">{tr("loadingDetails")}</p>}>
            <RepoFile
              key={file.path}
              file={file}
              api={api}
              url={repositoryUrl}
              branch={refName}
              author={author}
              protectedRef={protectedRef}
              editing={editing}
              loading={loading}
              committed={committed}
              propose={propose}
              toggle={() => {
                if (file.added) setFile(null);
                setEditing(!editing);
              }}
              saved={(branch, updated, created) => {
                setRefName(branch);
                setFile(updated);
                setCurrentPath(updated.path.split("/").slice(0, -1).join("/"));
                setEditing(false);
                setCommitted(created ? updated.oid : "");
                refresh((n) => n + 1);
              }}
            />
          </Suspense>
        )}
      </div>
      {!editing && (
        <div className="flex flex-col gap-4">
          <div className="j-card">
            <CardHead title={tr("about")} />
            <div className="space-y-3 p-[18px] text-sm">
              <p>
                {term(repo?.visibility ?? "private")} {tr("defaultBranch")} <b>{repo?.default_branch ?? "main"}</b>
              </p>
              <p className="text-xs text-[var(--muted)]">
                {branchItems.length} {tr("branchesCreated")} {time(repo?.created_at)}
              </p>
            </div>
          </div>
          <div className="j-card">
            <CardHead title={tr("agent")} />
            <dl className="grid grid-cols-[1fr_auto] gap-2 px-[18px] py-4 text-[13px]">
              <dt className="text-[var(--muted)]">{tr("totalRuns")}</dt>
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
      )}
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
  const { tr, time } = useLanguage();
  const [refName, setRefName] = useState(defaultBranch);
  const [branches, setBranches] = useState<BranchSummary[]>([]);
  const [items, setItems] = useState<CommitSummary[]>([]);
  const [error, setError] = useFeedback();
  const base = `/api/v1/repositories/${encodeURIComponent(owner)}/${encodeURIComponent(name)}`;
  useEffect(() => {
    void api<{ items: BranchSummary[] }>(`${base}/branches`)
      .then((result) => {
        setBranches(result.items);
        if (result.items[0] && !result.items.some((b) => b.name === defaultBranch)) setRefName(result.items[0].name);
      })
      .catch((reason) => setError(asError(reason)));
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
        setError(asError(reason));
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
        <span className="text-xs text-[var(--muted)]">{tr("viewCommitHistoryByBranch")}</span>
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
          <Empty title={tr("noCommits")} detail={tr("historyWillAppearAfterYouPushCommits")} />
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
  const { tr } = useLanguage();
  const [items, setItems] = useState<BranchSummary[]>([]);
  const [error, setError] = useFeedback();
  useEffect(() => {
    void api<{ items: BranchSummary[] }>(
      `/api/v1/repositories/${encodeURIComponent(owner)}/${encodeURIComponent(name)}/branches`,
    )
      .then((result) => setItems(result.items))
      .catch((reason) => setError(asError(reason)));
  }, [api, owner, name]);
  if (error) return <Empty title={tr("cannotLoadBranches")} detail={error} />;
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
        <Empty title={tr("noBranches")} detail={tr("branchesWillAppearAfterYouPushCommits")} />
      )}
    </div>
  );
}

function PullRequestList({ data, owner, name }: { data: DataState; owner: string; name: string }) {
  const { tr, time } = useLanguage();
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
              {pr.source_provider && <small className="block text-[var(--muted)]">{attribution(pr, tr)}</small>}
              <small className="text-xs text-[var(--muted)]">
                {pr.source_branch} → {pr.target_branch} · {time(pr.updated_at)}
              </small>
            </span>
            <Chip value={pr.state} />
          </a>
        ))
      ) : (
        <Empty title={tr("noPullRequests")} detail={tr("changesAndReviewsAppearHereAfterAn")} />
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
  const { tr, time } = useLanguage();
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
  const [error, setError] = useFeedback();
  const base = `/api/v1/repositories/${encodeURIComponent(owner)}/${encodeURIComponent(name)}/issues`;
  const load = useCallback(() => {
    setError(null);
    void api<{ items: Issue[] }>(base)
      .then((result) => setItems(result.items))
      .catch((reason) => setError(asError(reason)));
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
          if (version === commentsVersion.current) setError(asError(reason));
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
      setError(asError(reason));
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
      setError(asError(reason));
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
      setError(asError(reason));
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
      setError(asError(reason));
    }
  };
  return (
    <>
      <div className="mb-3 flex items-center justify-between gap-3">
        <div className="text-sm text-[var(--muted)]">
          {tr("issuesHeading")} {items.length} {tr("totalSuffix")}
        </div>
        <button
          className="j-btn j-btn-primary j-btn-sm"
          onClick={() => {
            setError(null);
            setOpen(true);
          }}
        >
          <Icon name="plus" size={15} />
          {tr("newIssue")}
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
                <p className="mt-2 line-clamp-2 text-sm text-[var(--muted)]">{issue.body || tr("noDescription")}</p>
                <small className="mt-2 block text-xs text-[var(--faint)]">
                  {tr("issueAuthor", attribution(issue, tr))}
                </small>
              </button>
            ))
          ) : (
            <Empty title={tr("noIssues")} detail={tr("trackBugsRequestsOrContextForAgent")} />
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
                  {tr("viewOriginal")}
                </a>
              ) : (
                <div className="flex gap-2">
                  <button className="j-btn j-btn-sm" onClick={() => setEditing((value) => !value)}>
                    {editing ? tr("cancelEdit") : tr("edit")}
                  </button>
                  <button className="j-btn j-btn-sm" onClick={toggleState}>
                    {selected.state === "open" ? tr("closeIssue") : tr("reopen")}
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
                <p className="whitespace-pre-wrap text-sm text-[var(--muted)]">
                  {selected.body || tr("noDescription")}
                </p>
              )}
              {editing && (
                <button className="j-btn j-btn-primary j-btn-sm" onClick={saveIssue}>
                  {tr("saveChanges")}
                </button>
              )}
              <div className="border-t pt-3" style={{ borderColor: "var(--line2)" }}>
                <h3 className="text-sm font-semibold">
                  {tr("comments")} {comments.length}
                </h3>
                {comments.map((item) => (
                  <div className="mt-2 rounded-lg bg-[var(--bg2)] p-3 text-sm" key={item.id}>
                    <b>{attribution(item, tr)}</b>
                    <small className="ml-2 text-xs text-[var(--muted)]">{time(item.created_at)}</small>
                    <p className="mt-1 whitespace-pre-wrap text-[var(--muted)]">{item.body}</p>
                  </div>
                ))}
                <form className="mt-3 flex gap-2" onSubmit={submitComment}>
                  <input
                    className="j-input"
                    value={comment}
                    onChange={(event) => setComment(event.target.value)}
                    placeholder={tr("writeAComment")}
                  />
                  <button className="j-btn j-btn-sm" type="submit">
                    {tr("send")}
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
            aria-label={tr("newIssue")}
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
              <h2 className="text-[17px] font-bold">{tr("newIssue")}</h2>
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
              <Field label={tr("title")}>
                <input
                  className="j-input"
                  required
                  value={draftTitle}
                  onChange={(event) => setDraftTitle(event.target.value)}
                  autoFocus
                />
              </Field>
              <Field label={tr("description")}>
                <textarea
                  className="j-input min-h-32 py-2"
                  value={draftBody}
                  onChange={(event) => setDraftBody(event.target.value)}
                />
              </Field>
            </div>
            <div className="flex justify-end gap-2 border-t px-6 py-3.5" style={{ borderColor: "var(--line2)" }}>
              <button type="button" className="j-btn" onClick={() => setOpen(false)}>
                {tr("cancel")}
              </button>
              <button className="j-btn j-btn-primary" type="submit">
                {tr("create")}
              </button>
            </div>
          </form>
        </div>
      )}
    </>
  );
}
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
    <form className="j-card min-w-0 min-[821px]:col-start-2" onSubmit={save}>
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
function RepoSettings({ repo, data, api }: { repo: Repository; data: DataState; api: Api }) {
  const { tr } = useLanguage();
  const endpoint = `/api/v1/repositories/${repo.owner}/${repo.name}/models`;
  const [coder, setCoder] = useState("");
  const [reviewer, setReviewer] = useState("");
  const [busy, setBusy] = useState(true);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useFeedback();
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
        if (!controller.signal.aborted) setError(asError(e));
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
  return (
    <div className="grid grid-cols-[minmax(240px,1fr)_2fr] gap-4 items-start max-[820px]:grid-cols-1">
      <div className="j-card">
        <CardHead title={tr("repositorySettings")} />
        <div className="space-y-5 p-[18px]">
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
      <form className="j-card" onSubmit={save} onChange={() => setSaved(false)}>
        <CardHead title={tr("agentModels")} icon="cpu" link={tr("manageModels")} href="#/models" />
        <div className="space-y-4 p-5 text-sm">
          <p className="text-[var(--muted)]">{tr("changesApplyOnlyToNewRunsExisting")}</p>
          {error && (
            <p role="alert" className="text-[var(--bad)]">
              {error}
            </p>
          )}
          {!eligible.length ? (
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
                  disabled={busy}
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
                  disabled={busy}
                  className="j-input"
                  value={reviewer}
                  onChange={(e) => setReviewer(e.target.value)}
                >
                  <option value="">{tr("manualReviewOnly")}</option>
                  {options}
                </select>
              </Field>
              {data.identity?.is_superadmin ? (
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
      {data.identity?.is_superadmin && (
        <PathPolicyEditor
          key={repo.id}
          api={api}
          endpoint={`/api/v1/repositories/${repo.owner}/${repo.name}/path-approvals`}
        />
      )}
    </div>
  );
}

function PullRequestPage({
  detail,
  admin,
  username,
  reload,
  onReview,
  onMerge,
  api,
}: {
  detail: PrDetailState;
  admin: boolean;
  username?: string;
  reload: (id: string) => Promise<void>;
  onReview: (id: string, decision: string, body: string, revision: DiffSummary, anchor?: Anchor) => Promise<void>;
  onMerge: (id: string) => Promise<void>;
  api: <T>(path: string, init?: RequestInit) => Promise<T>;
}) {
  const { tr, term, diagnostic } = useLanguage();
  const [diff, setDiff] = useState<DiffSummary | null>(null);
  const errorText = useErrorText();
  const [diffError, setDiffError] = useFeedback();
  const [jump, setJump] = useState<Anchor>();
  const [editing, setEditing] = useState(false);
  const pullRequestId = detail?.pullRequest.source_provider ? undefined : detail?.pullRequest.id;
  const [busy, setBusy] = useState(false);
  const [revision, refresh] = useState(0);
  const [comment, setComment] = useState("");
  const pool = detail?.pool;
  const auto = !!pool?.run_id;
  const candidate = pool?.candidate;
  const open = detail?.pullRequest.state === "open";
  useEffect(() => {
    if (!auto || !open || !pullRequestId || busy || editing) return;
    const timer = window.setInterval(() => {
      if (!document.hidden) void reload(pullRequestId);
    }, 5000);
    return () => window.clearInterval(timer);
  }, [auto, open, pullRequestId, busy, editing, reload]);
  useEffect(() => {
    const controller = new AbortController();
    setDiff(null);
    setJump(undefined);
    setEditing(false);
    setDiffError(null);
    if (pullRequestId)
      void api<DiffSummary>(`/api/v1/pull-requests/${encodeURIComponent(pullRequestId)}/diff`, {
        signal: controller.signal,
      })
        .then((value) => {
          if (!controller.signal.aborted) setDiff(value);
        })
        .catch((reason) => {
          if (!controller.signal.aborted) setDiffError(asError(reason));
        });
    return () => controller.abort();
  }, [
    api,
    pullRequestId,
    revision,
    open,
    candidate?.source_oid,
    candidate?.target_oid,
    candidate?.awaiting_signatures,
    detail?.reviews.filter((r) => !r.anchor).length,
  ]);
  if (!detail) return <Empty title={tr("pullRequestNotFound")} detail={tr("selectAValidPullRequestFromThe")} />;
  const { pullRequest: pr, reviews } = detail;
  if (pr.source_provider) return <HistoricalPull api={api} pr={pr} key={pr.id} />;
  const publication = pr.publication;
  const runLink = publication && `#/run/${encodeURIComponent(publication.run_id)}`;
  const current = (r: Review) => !!diff && r.source_oid === diff.source_oid && r.target_oid === diff.target_oid;
  const gate = diff?.path_approvals;
  const requirements = gate?.items ?? [];
  const pending = requirements.filter((r) => !r.approved);
  const signatureOnly = auto || pending.some((r) => r.username !== username);
  const canSign = pending.some((r) => r.username === username);
  const decide = async (decision: string, command?: string) => {
    if (!diff || busy || editing) return;
    setBusy(true);
    try {
      setDiffError(null);
      await onReview(pr.id, decision, command ?? comment, diff);
      if (!command) setComment("");
      if (decision === "approve") {
        if (!signatureOnly) await onMerge(pr.id);
        else refresh((n) => n + 1);
      }
    } catch (error) {
      setDiffError(asError(error));
    } finally {
      setBusy(false);
    }
  };
  return (
    <>
      <div className="mb-4">
        <div className="mb-1 text-xs text-[var(--muted)]">
          <a
            className="hover:underline"
            href={`#/r/${encodeURIComponent(`${pr.repository_owner}~${pr.repository_name}`)}/pulls`}
          >
            {pr.repository_owner}/{pr.repository_name}
          </a>{" "}
          {tr("pullRequest")}
        </div>
        <h1 className="text-[25px] font-bold [overflow-wrap:anywhere]">
          {pr.title} <span className="text-[var(--faint)]">#{shortId(pr.id)}</span>
        </h1>
        <div className="mt-2 flex flex-wrap gap-2">
          <Chip value={pr.state} />
          <span className="j-chip h-auto max-w-full whitespace-normal py-1 [overflow-wrap:anywhere]">
            {pr.source_branch} → {pr.target_branch}
          </span>
          {publication && (
            <>
              <a className="j-chip j-chip-run hover:underline" href={runLink} title={publication.run_id}>
                {tr("runLabel")} {shortId(publication.run_id)}
              </a>
              <span className="j-chip" title={publication.source_oid}>
                {tr("codeCommit")} {shortId(publication.source_oid)}
              </span>
              <a
                className="j-chip j-chip-run hover:underline"
                href={`${runLink}?checkpoint=${encodeURIComponent(publication.checkpoint)}`}
                title={publication.checkpoint}
              >
                {tr("checkpointLabel")} {shortId(publication.checkpoint)}
              </a>
            </>
          )}
        </div>
      </div>
      {!publication && pr.body && (
        <p className="mb-4 whitespace-pre-wrap text-sm [overflow-wrap:anywhere]">{pr.body}</p>
      )}
      {detail.refreshError && (
        <p role="alert" className="mb-3 text-sm text-[var(--warn)]">
          {tr("refreshFailedShowingPreviousStatus")}
          {errorText(detail.refreshError)}
        </p>
      )}
      <div className="grid grid-cols-[minmax(0,1fr)_340px] gap-4 max-[820px]:block">
        <div className="j-card self-start overflow-hidden">
          <div className="j-card-head">
            <h2 className="flex items-center gap-2 text-sm font-semibold">
              <Icon name="file" size={16} />
              {tr(diff?.merge_oid ? "reviewedChanges" : "changedFiles")}
              {diff && <span className="j-chip">{diff.files.length}</span>}
            </h2>
            <div className="flex items-center gap-3">
              {diff && (
                <span className="font-mono text-xs text-[var(--muted)] max-[820px]:hidden">
                  +{diff.files.reduce((n, f) => n + f.additions, 0)} −{diff.files.reduce((n, f) => n + f.deletions, 0)}
                </span>
              )}
              <button
                disabled={busy || editing}
                className="j-btn j-btn-sm j-diff-refresh"
                onClick={() => {
                  void reload(pr.id);
                  refresh((n) => n + 1);
                }}
              >
                {tr("refreshDiff")}
              </button>
            </div>
          </div>
          {diffError && (
            <p role="alert" className="px-[18px] py-3 text-sm text-[var(--bad)]">
              {diffError}
            </p>
          )}
          {diff ? (
            <ReviewDiff
              key={`${diff.source_oid}:${diff.target_oid}`}
              diff={diff}
              reviews={reviews.filter(current)}
              jump={jump}
              busy={busy}
              onEditing={setEditing}
              send={
                open
                  ? async (anchor, body) => {
                      setBusy(true);
                      try {
                        await onReview(pr.id, "comment", body, diff, anchor);
                      } finally {
                        setBusy(false);
                      }
                    }
                  : undefined
              }
            />
          ) : (
            !diffError && (
              <p className="px-[18px] py-8 text-center text-sm text-[var(--muted)]">{tr("loadingBranchDiff")}</p>
            )
          )}
        </div>
        <div className="flex flex-col gap-4 max-[820px]:mt-4">
          <div className="j-card">
            <CardHead icon="shield" title={tr("mergeChecks")} />
            <div className="p-4 text-[13px]">
              {diff && (
                <p className="font-mono" title={`${diff.source_oid} → ${diff.target_oid}`}>
                  {shortId(diff.source_oid)} → {shortId(diff.target_oid)}
                </p>
              )}
              {diff?.merge_oid && (
                <p title={diff.merge_oid}>
                  {tr("mergeCommit")} <code>{shortId(diff.merge_oid)}</code>
                </p>
              )}
              {gate?.invalid && (
                <p role="alert" className="my-2 text-[var(--bad)]">
                  {gate.error ? diagnostic(gate.error) : tr("pathPolicyUnavailable")}
                </p>
              )}
              {gate?.conflict && <p className="my-2 text-[var(--warn)]">{term("MergeConflict")}</p>}
              {requirements.length > 0 && (
                <section className="my-3 space-y-2 border-y border-[var(--line)] py-3 [overflow-wrap:anywhere]">
                  <h3 className="font-semibold">{tr("pathApprovals")}</h3>
                  {requirements.map((r) => (
                    <div key={`${r.platform}:${r.pattern}:${r.username}`}>
                      <span className={r.approved ? "text-[var(--ok)]" : "text-[var(--warn)]"}>
                        {r.approved ? term("approved") : tr("awaitingSignature")}
                      </span>{" "}
                      @{r.username} · <code>{r.pattern}</code>
                      <div className="text-xs text-[var(--muted)]">
                        {r.platform ? tr("platformRule") : ".jewel/owners"}
                      </div>
                    </div>
                  ))}
                </section>
              )}
              {!auto ? (
                <p>{open ? tr("mergingRequiresManualApprovalChangesOnEither") : tr("thisPullRequestHasEnded")}</p>
              ) : (
                <div className="mt-2 space-y-2">
                  <a className="text-[var(--brand)]" href={`#/run/${pool?.run_id}`}>
                    {tr("automaticMergeQueueViewRunAndLogs")}
                  </a>
                  <p role="status">
                    {!open
                      ? tr("mergeQueueClosed")
                      : pool?.held
                        ? tr("onHoldTheQueueWillSkipThis")
                        : pool?.state !== "Reviewing"
                          ? tr("runStatus", term(pool?.state))
                          : !candidate
                            ? tr("waitingForIndependentApproval")
                            : candidate.job_state === "failed" || candidate.job_state === "cancelled"
                              ? tr("requiredTestsFailedWaitingForRetest")
                              : candidate.awaiting_signatures
                                ? tr("awaitingSignature")
                                : candidate.position === 1
                                  ? tr("firstInQueueVerifying")
                                  : tr("queuePosition", candidate.position)}
                  </p>
                  {candidate && (
                    <>
                      <p>
                        {tr("requiredTests")}
                        {candidate.job_state ? <Chip value={candidate.job_state} /> : tr("notScheduled")}
                      </p>
                      {candidate.job_id && (
                        <p className="font-mono text-xs">
                          {tr("job")} {shortId(candidate.job_id)} {tr("tree")}{" "}
                          {candidate.tree_oid && shortId(candidate.tree_oid)}
                        </p>
                      )}
                      {diff &&
                        (candidate.source_oid !== diff.source_oid || candidate.target_oid !== diff.target_oid) && (
                          <p className="text-[var(--warn)]">{tr("branchesChangedReviewTheDiffAndApprovals")}</p>
                        )}
                    </>
                  )}
                  {admin && open && (
                    <div className="flex flex-wrap gap-2">
                      <button
                        className="j-btn j-btn-sm"
                        disabled={!diff || busy || editing}
                        onClick={() => void decide("comment", pool?.held ? "/unhold" : "/hold")}
                      >
                        {pool?.held ? tr("releaseHold") : tr("hold")}
                      </button>
                      <button
                        className="j-btn j-btn-sm"
                        disabled={!diff || busy || editing || !candidate?.job_id}
                        onClick={() => void decide("comment", "/retest")}
                      >
                        {tr("retest")}
                      </button>
                    </div>
                  )}
                </div>
              )}
            </div>
          </div>
          {(diff || (diffError && open && !pr.source_branch.startsWith("agent/") && pullRequestId)) && (
            <Suspense fallback={<p className="j-muted p-4 text-sm">{tr("loadingDetails")}</p>}>
              <RepositoryChecks
                key={`${pr.id}:${diff?.source_oid}:${diff?.target_oid}:${pr.state}`}
                api={api}
                id={pr.id}
                source={diff?.source_oid ?? ""}
                target={diff?.target_oid ?? ""}
                locked={busy || editing}
                refreshDiff={() => {
                  void reload(pr.id);
                  refresh((n) => n + 1);
                }}
              />
            </Suspense>
          )}
          <div className="j-card">
            <CardHead icon="eye" title={tr("reviews")} />
            <div className="p-4 text-[13px]">
              {reviews.length ? (
                reviews.map((r) => (
                  <div
                    className={`mb-2 rounded-lg p-3 last:mb-0 ${!current(r) || r.decision === "comment" ? "bg-[var(--bg2)]" : r.decision === "approve" ? "bg-[var(--ok-soft)]" : "bg-[var(--warn-soft)]"}`}
                    key={r.id}
                  >
                    <b>
                      {r.reviewer === "jewel[reviewer]" ? tr("independentReviewer") : r.reviewer} · {term(r.decision)}
                      {diff && !current(r) && tr("olderVersion")}
                    </b>
                    <ReviewBody review={r} jump={current(r) && !editing ? (a) => setJump({ ...a }) : undefined} />
                  </div>
                ))
              ) : (
                <Empty title={tr("noReviewsYet")} detail={tr("submittedReviewsWillAppearHere")} />
              )}
            </div>
          </div>
          {pr.state === "open" && (
            <>
              <textarea
                className="j-input min-h-24 py-2 text-sm"
                aria-label={tr("reviews")}
                placeholder={tr("writeAReview")}
                value={comment}
                onChange={(event) => setComment(event.target.value)}
              />
              <fieldset disabled={editing} className="j-review-actions flex min-w-0 gap-2">
                <button
                  className="j-btn j-btn-danger flex-1"
                  disabled={!diff || busy}
                  onClick={() => void decide("request_changes")}
                >
                  <Icon name="alert" size={15} />
                  {tr("requestChanges")}
                </button>
                {auto && !canSign ? (
                  <button
                    className="j-btn flex-1"
                    disabled={!comment.trim() || !diff || busy}
                    onClick={() => void decide("comment")}
                  >
                    {tr("comment")}
                  </button>
                ) : (
                  <button
                    className="j-btn flex-1 bg-[var(--ok)] text-white hover:bg-[var(--ok)] hover:brightness-105"
                    disabled={!diff?.patch || busy || !!gate?.invalid || (signatureOnly && !canSign)}
                    onClick={() => void decide("approve")}
                  >
                    <Icon name="check" size={15} />
                    {signatureOnly ? term("approve") : tr("approveAndMerge")}
                  </button>
                )}
              </fieldset>
            </>
          )}
        </div>
      </div>
    </>
  );
}
function ServersPage({
  api,
  data,
  onAdd,
  onProbe,
}: {
  api: Api;
  data: DataState;
  onAdd: () => void;
  onProbe: (id: string, action: ProbeAction) => Promise<Probe>;
}) {
  const { tr } = useLanguage();
  return (
    <>
      <PageHead
        title={tr("serverPool")}
        description={tr("connectOverSshToUseAServer")}
        action={
          data.identity?.is_superadmin && (
            <div className="flex flex-wrap gap-2">
              <a className="j-btn" href="#/servers/proxy">
                {tr("domainsAndCertificates")}
              </a>
              <button className="j-btn j-btn-primary" onClick={onAdd}>
                <Icon name="plus" size={16} />
                {tr("addServer")}
              </button>
            </div>
          )
        }
      />
      <div className="grid grid-cols-3 gap-4 max-[1180px]:grid-cols-2 max-[820px]:grid-cols-1">
        {data.servers.length ? (
          data.servers.map((server) => (
            <ServerCard
              api={api}
              server={server}
              admin={!!data.identity?.is_superadmin}
              onProbe={(action) => onProbe(server.id, action)}
              key={server.id}
            />
          ))
        ) : (
          <div className="j-card col-span-full">
            <Empty
              title={tr("noManagedServers")}
              detail={
                data.identity?.is_superadmin ? tr("signInOnceWithAPasswordOr") : tr("askASuperAdministratorToAddA")
              }
              action={
                data.identity?.is_superadmin && (
                  <button className="j-btn j-btn-primary j-btn-sm" onClick={onAdd}>
                    <Icon name="plus" size={15} />
                    {tr("addYourFirstServer")}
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
function ServerCard({
  api,
  server,
  onProbe,
  admin,
}: {
  api: Api;
  server: Server;
  onProbe: (action: ProbeAction) => Promise<Probe>;
  admin: boolean;
}) {
  const { tr, term, time, locale } = useLanguage();
  const manage = admin || server.permissions?.manage;
  const operate = admin || server.permissions?.operate;
  const [permissionsOpen, setPermissionsOpen] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const [latest, setLatest] = useState<Probe | null>(null);
  const result = server.last_probe ?? latest;
  const gib = (value?: number | null) =>
    value == null ? "—" : `${(value / 2 ** 30).toLocaleString(locale, { maximumFractionDigits: 2 })} GiB`;
  const [busy, setBusy] = useState<"probe" | "install" | "check" | "apply" | null>(null);
  const [update, setUpdate] = useState<NodeUpdate>();
  const [error, setError] = useFeedback();
  async function probe(action: ProbeAction | "check" = "probe") {
    const host = `${server.user}@${server.host}:${server.port}`;
    if (action === "install" && !window.confirm(tr("confirmNodeInstall", host))) return;
    if (typeof action === "object" && !window.confirm(tr("confirmNodeUpdate", host))) return;
    setBusy(typeof action === "object" ? "apply" : action);
    setUpdate(undefined);
    setError("");
    setExpanded(true);
    try {
      if (action === "check") {
        setUpdate(
          await api<NodeUpdate>(`/api/v1/servers/${encodeURIComponent(server.id)}/node-update`, {
            method: "POST",
            body: JSON.stringify({ action: "check" }),
          }),
        );
      } else {
        setLatest(await onProbe(action));
        if (typeof action === "object") setUpdate({ ...action, installed_sha256: action.bundled_sha256 });
      }
    } catch (e) {
      setError(asError(e));
    } finally {
      setBusy(null);
    }
  }
  const online = statusKind(server.status) === "ok" || server.status === "online";
  return (
    <div className="j-card flex min-w-0 flex-col gap-3 p-4 [overflow-wrap:anywhere]">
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
        {server.region || tr("noRegion")} · {term(server.role)}
      </p>
      {result && (
        <div className="space-y-1">
          <NodeDisk sample={result.node} />
          {server.probed_at && (
            <p className="text-xs text-[var(--muted)]">{tr("lastSuccessfulProbe", time(server.probed_at))}</p>
          )}
        </div>
      )}
      <div className="flex flex-wrap gap-1.5">
        <span className="j-chip">
          {server.host_key_confirmed ? tr("identityVerified") : tr("awaitingVerification")}
        </span>
        <span className="j-chip">SSH</span>
        {server.permissions &&
          (["manage", "operate", "can_use", "deploy"] as const).map(
            (k) =>
              server.permissions?.[k] && (
                <span key={k} className="j-chip">
                  {tr(
                    (
                      {
                        manage: "rightManage",
                        operate: "rightOperate",
                        can_use: "rightUse",
                        deploy: "rightDeploy",
                      } as const
                    )[k],
                  )}
                </span>
              ),
          )}
      </div>
      {server.host_key_fingerprint && (
        <p className="truncate font-mono text-[10px] text-[var(--faint)]" title={server.host_key_fingerprint}>
          {server.host_key_fingerprint}
        </p>
      )}
      {expanded && (
        <div className="space-y-2 rounded-lg bg-[var(--bg2)] p-3 text-xs [overflow-wrap:anywhere]">
          <p>
            {tr("concurrency")}
            {server.capacity} {tr("labels")}
            {server.labels === "[]" ? tr("noneLabel") : JSON.parse(server.labels).join(" · ")}
          </p>
          <p>
            {tr("hostFingerprint")}
            {server.host_key_fingerprint || tr("notSet")}
          </p>
          {result && (
            <div className="space-y-2" role="status">
              <p>
                jewel-node {result.node.version || "—"} · {result.node.os} / {result.node.arch}
              </p>
              <p>{tr("nodeResources", result.node.parallelism, gib(result.node.memory_total_bytes))}</p>
              <div className="flex flex-wrap gap-1.5">
                {(
                  [
                    ["Git", result.node.git],
                    [tr("nodeAgentRuntime"), result.node.agent_runtime],
                    [tr("nodeAgentSandbox"), result.node.agent_sandbox === 1],
                    ["Docker", result.node.docker],
                    ["Podman", result.node.podman],
                    ["Bubblewrap", result.node.bubblewrap],
                    [tr("nodeSandbox"), result.node.job_sandbox === 1],
                    [tr("nodeDeadline"), result.node.job_deadline === 1],
                    [tr("nodeEnvPipe"), result.node.job_env_pipe === 1],
                    [tr("nodeUserNamespace"), result.node.user_namespace],
                    [tr("nodeSystemdUser"), result.node.systemd_user],
                  ] as const
                ).map(([label, present]) => (
                  <span key={label} className="j-chip">
                    {label} · {present == null ? "—" : present ? tr("nodeDetected") : tr("nodeNotDetected")}
                  </span>
                ))}
              </div>
              {result.link && (
                <p>
                  {tr(
                    "nodeLink",
                    (result.link.rtt_us / 1000).toFixed(1),
                    (result.link.bytes_per_second / 1024).toFixed(1),
                  )}
                </p>
              )}
            </div>
          )}
          {manage && !!server.host_key_confirmed && (
            <div className="space-y-2">
              <button className="j-btn j-btn-sm" disabled={!!busy} onClick={() => probe("check")}>
                {busy === "check" ? tr("checking") : busy === "apply" ? tr("nodeUpdating") : tr("checkNodeUpdate")}
              </button>
              {update && (
                <div role="status" className="space-y-2">
                  <p>
                    {tr("installedNodeHash")} <code>{update.installed_sha256}</code>
                  </p>
                  {update.installed_sha256 === update.bundled_sha256 ? (
                    <p>{tr("nodeMatches")}</p>
                  ) : (
                    <>
                      <p>
                        {tr("bundledNodeHash")} <code>{update.bundled_sha256}</code>
                      </p>
                      <button className="j-btn j-btn-sm j-btn-primary" disabled={!!busy} onClick={() => probe(update)}>
                        {tr("applyNodeUpdate")}
                      </button>
                    </>
                  )}
                </div>
              )}
            </div>
          )}
          {(manage || operate) && !busy && <ProbeHistory api={api} server={server} />}
          {error && (
            <p role="alert" className="text-[var(--bad)]">
              {error}
            </p>
          )}
        </div>
      )}
      <div className="grid grid-cols-2 gap-2">
        <button className="j-btn j-btn-sm" aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>
          {expanded ? tr("collapse") : tr("details")}
        </button>
        {(manage || operate) && (
          <button className="j-btn j-btn-sm" disabled={!!busy || !server.host_key_confirmed} onClick={() => probe()}>
            {busy === "probe" ? tr("checking") : tr("checkCapabilities")}
          </button>
        )}
        {manage && !!server.host_key_confirmed && !online && (
          <button className="j-btn j-btn-sm col-span-full" disabled={!!busy} onClick={() => probe("install")}>
            {busy === "install" ? tr("nodeInstalling") : tr("installNode")}
          </button>
        )}
        {operate && server.role === "deploy" && server.status === "ready" && (
          <a className="j-btn j-btn-sm col-span-full" href={`#/servers/${server.id}/engine`}>
            {tr("containersAndImages")}
          </a>
        )}
        {manage && server.role !== "trusted" && (
          <button
            className="j-btn j-btn-sm col-span-full"
            aria-expanded={permissionsOpen}
            onClick={() => setPermissionsOpen(!permissionsOpen)}
          >
            <Icon name="shield" size={14} />
            {tr("serverPermissions")}
          </button>
        )}
      </div>
      {manage && server.role !== "trusted" && permissionsOpen && (
        <ServerAccess api={api} id={server.id} role={server.role} admin={admin} />
      )}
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
  const { tr } = useLanguage();
  const [result, setResult] = useState<ModelProbeResult>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useFeedback();
  async function probe() {
    if (busy) return;
    setBusy(true);
    setResult(undefined);
    setError("");
    try {
      setResult(await api<ModelProbeResult>(`/api/v1/models/${encodeURIComponent(id)}/probe`, { method: "POST" }));
    } catch (e) {
      setError(e instanceof ApiError && e.status === 429 ? "tooManyTestsTryAgainInSeconds" : asError(e));
    } finally {
      setBusy(false);
    }
  }
  const messages: Record<string, string> = {
    tool_call: tr("connectedValidToolCallReceived"),
    text_only: tr("connectedTextOnly"),
    truncated: tr("outputLimitReachedToolCallUnconfirmed"),
    rejected: tr("providerRejected", result?.status),
    invalid_response: tr("noValidToolCallOrTextReceived"),
    unavailable: tr("cannotReachTheModelServiceCheckThe"),
    timeout: tr("noResponseWithinSeconds"),
    oversized: tr("responseExceedsKib"),
  };
  return (
    <div className="space-y-2 text-xs text-[var(--muted)]">
      <button className="j-btn j-btn-sm w-full" disabled={busy} onClick={probe}>
        {busy ? tr("testing") : tr("testConnectionAndToolCalls")}
      </button>
      <p>{tr("sendsOneFixedRequestWithUpTo")}</p>
      <div role="status" aria-live="polite">
        {error && <p className="text-[var(--bad)]">{error}</p>}
        {result && (
          <>
            <p className={result.result === "tool_call" ? "text-[var(--ok)]" : "text-[var(--warn)]"}>
              {messages[result.result] ?? tr("unknownResponse")}
            </p>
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
  const { tr, term, time } = useLanguage();
  const manage = !data.identity || data.identity.is_superadmin;
  return (
    <>
      <PageHead
        title={tr("modelsAndHarness")}
        description={tr("testConnectionsAndEvaluateToolAndEditing")}
        action={
          manage && (
            <button className="j-btn j-btn-primary" onClick={onAdd}>
              <Icon name="plus" size={16} />
              {tr("addModel")}
            </button>
          )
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
                        ? tr("evaluated")
                        : model.adaptation_status === "needs_retest"
                          ? tr("retestNeeded")
                          : tr("notEvaluated")}
                    </span>
                  </div>
                  <div className="model-line flex justify-between text-xs">
                    <span className="text-[var(--muted)]">{tr("model")}</span>
                    <b>{model.model}</b>
                  </div>
                  <div className="model-line flex justify-between text-xs">
                    <span className="text-[var(--muted)]">{tr("scope")}</span>
                    <b>{term(model.scope)}</b>
                  </div>
                  <div className="model-line flex justify-between text-xs">
                    <span className="text-[var(--muted)]">{tr("protocol")}</span>
                    <b>{term(model.protocol)}</b>
                  </div>
                  <div className="model-line flex justify-between text-xs">
                    <span className="text-[var(--muted)]">Harness</span>
                    <b>{model.harness}</b>
                  </div>
                  {manage && (
                    <div className="model-line flex justify-between text-xs">
                      <span className="text-[var(--muted)]">{tr("key")}</span>
                      <b>•••• {model.api_key_last4 || tr("notSet")}</b>
                    </div>
                  )}
                  {data.identity?.is_superadmin && <ModelProbe api={api} id={model.id} />}
                  {manage && (
                    <HarnessPanel
                      setup={setup === model.id}
                      model={model}
                      admin={!!data.identity?.is_superadmin}
                      available={data.servers.some(agentWorker)}
                      api={api}
                      reload={reload}
                      time={time}
                    />
                  )}
                </div>
              );
            })
        ) : (
          <div className="j-card col-span-full">
            <Empty
              title={tr("noModelsConfigured")}
              detail={manage ? tr("addAnOpenaiCompatibleEndpointOrAnother") : tr("memberModelHint")}
              action={
                manage && (
                  <button className="j-btn j-btn-primary j-btn-sm" onClick={onAdd}>
                    <Icon name="plus" size={15} />
                    {tr("addModel")}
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

function DeploymentsPage({ data, api, id }: { data: DataState; api: Api; id?: string }) {
  if (id)
    return (
      <DeploymentDetail
        key={id}
        api={api}
        id={id}
        admin={!!data.identity?.is_superadmin}
        servers={data.servers}
        Chip={Chip}
      />
    );
  return <DeploymentHistory key={data.identity?.user.id} api={api} servers={data.servers} />;
}

type DeploymentWindow = { before?: string; after?: string };
type DeploymentPage = {
  items: Deployment[];
  counts: DataState["deploymentCounts"];
  older: boolean;
  newer: boolean;
  missing: boolean;
};

function DeploymentHistory({ servers, api }: { servers: Server[]; api: Api }) {
  const { tr, time } = useLanguage();
  const heading = useRef<HTMLHeadingElement>(null);
  const [query, go] = useState<DeploymentWindow>({});
  const [result, setResult] = useState<{ query: DeploymentWindow; page?: DeploymentPage }>();
  const waiting = query !== result?.query;
  const page = waiting ? undefined : result?.page;
  function turn(window: DeploymentWindow) {
    heading.current?.focus({ preventScroll: true });
    heading.current?.scrollIntoView({ block: "start" });
    go(window);
  }
  useEffect(() => {
    const controller = new AbortController();
    const params = new URLSearchParams({ limit: "25", ...query });
    void api<DeploymentPage>(`/api/v1/deployments?${params}`, {
      signal: AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]),
    })
      .then((page) => {
        if (!page.counts || !Array.isArray(page.items)) throw new Error();
        if (!controller.signal.aborted) setResult({ query, page });
      })
      .catch(() => {
        if (!controller.signal.aborted) setResult({ query });
      });
    return () => controller.abort();
  }, [api, query]);
  return (
    <>
      <PageHead
        title={tr("deploymentsLabel")}
        description={tr("viewDeploymentTargetsHealthChecksAndRollbacks")}
        action={
          <button className="j-btn min-h-11" disabled={waiting} onClick={() => go({})}>
            <Icon name="rotate" size={15} />
            {tr(page?.newer ? "latestJobs" : "refresh")}
          </button>
        }
      />
      <div className="j-card overflow-hidden" aria-busy={waiting}>
        <div className="j-card-head">
          <h2 ref={heading} tabIndex={-1} className="scroll-mt-24 text-sm font-semibold">
            {tr("deploymentHistory")}
          </h2>
          {page && (
            <span className="text-xs text-[var(--muted)]">
              {page.counts.total} {tr("records")}
            </span>
          )}
        </div>
        {page?.missing && (
          <p role="status" className="p-4 text-sm text-[var(--warn)]">
            {tr("inboxExpired")}
          </p>
        )}
        {waiting ? (
          <p role="status" className="j-muted p-4 text-sm">
            {tr("loadingHistory")}
          </p>
        ) : !page ? (
          <Empty
            title={tr("couldNotLoadDataTryAgain")}
            action={
              <button className="j-btn min-h-11" onClick={() => go({ ...query })}>
                {tr("retry")}
              </button>
            }
          />
        ) : page.items.length ? (
          <>
            <div className="hidden divide-y divide-[var(--line2)] max-[821px]:block">
              {page.items.map((item) => (
                <a
                  key={item.id}
                  href={`#/deploys/${encodeURIComponent(item.id)}`}
                  className="block p-4 text-sm hover:bg-[var(--bg2)]"
                >
                  <div className="flex items-center justify-between gap-2">
                    <b className="truncate">
                      {servers.find((s) => s.id === item.server_id)?.name ?? shortId(item.server_id)}
                    </b>
                    <Chip value={item.state} />
                  </div>
                  <div className="mt-2 flex flex-wrap items-center justify-between gap-2 text-xs text-[var(--muted)]">
                    <code>{item.revision.slice(0, 12)}</code>
                    <time>{time(item.updated_at)}</time>
                  </div>
                </a>
              ))}
            </div>
            <div className="overflow-auto max-[821px]:hidden">
              <table className="w-full border-collapse text-sm">
                <thead>
                  <tr className="text-left text-xs text-[var(--faint)]">
                    <th className="px-[18px] py-2.5">{tr("statusLabel")}</th>
                    <th className="px-[18px] py-2.5">{tr("runLabel")}</th>
                    <th className="px-[18px] py-2.5">{tr("revision")}</th>
                    <th className="px-[18px] py-2.5">{tr("health")}</th>
                    <th className="px-[18px] py-2.5">{tr("updatedLabel")}</th>
                  </tr>
                </thead>
                <tbody>
                  {page.items.map((item) => (
                    <tr
                      className="border-t hover:bg-[var(--bg2)]"
                      style={{ borderColor: "var(--line2)" }}
                      key={item.id}
                    >
                      <td className="px-[18px] py-3">
                        <Chip value={item.state} />
                      </td>
                      <td className="px-[18px] py-3 font-mono text-xs">
                        {item.run_id ? tr("runIdPrefix") + shortId(item.run_id) : "—"}
                      </td>
                      <td className="px-[18px] py-3 font-mono text-xs">
                        <a className="text-[var(--brand)]" href={`#/deploys/${encodeURIComponent(item.id)}`}>
                          {item.revision.slice(0, 12)}
                        </a>
                      </td>
                      <td className="px-[18px] py-3">
                        <Chip value={item.health} />
                      </td>
                      <td className="px-[18px] py-3 text-xs text-[var(--muted)]">{time(item.updated_at)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </>
        ) : (
          <Empty title={tr("noDeployments")} detail={tr("targetsAndHealthAppearOnceARun")} />
        )}
        {page && (page.newer || page.older) && (
          <nav
            aria-label={tr("deploymentHistory")}
            className="j-divider flex flex-wrap justify-between gap-2 border-t p-3"
          >
            <button
              className="j-btn min-h-11"
              disabled={!page.newer}
              onClick={() => turn({ after: page.items[0]?.id })}
            >
              {tr("inboxPrevious")}
            </button>
            <button
              className="j-btn min-h-11"
              disabled={!page.older}
              onClick={() => turn({ before: page.items.at(-1)?.id })}
            >
              {tr("inboxNext")}
            </button>
          </nav>
        )}
      </div>
    </>
  );
}

function AdminPage({ data, api, refresh }: { data: DataState; api: Api; refresh: () => Promise<void> }) {
  const { tr, term } = useLanguage();
  return (
    <>
      <PageHead title={tr("admin")} description={tr("instanceSummary", data.status?.version)} />
      <div className="mb-4 grid grid-cols-4 gap-3.5 max-[820px]:grid-cols-2">
        <Metric icon="users" value={String(data.users.length)} label={tr("users")} delta={tr("stored")} />
        <Metric
          icon="book"
          value={String(data.repositories.length)}
          label={tr("repositories")}
          delta={tr("instance")}
          kind="ok"
        />
        <Metric
          icon="users"
          value={String(data.organizations.length)}
          label={tr("organizations")}
          delta=""
          kind="warn"
        />
        <Metric icon="shield" value="GPL" label={tr("license")} delta="v3-or-later" />
      </div>
      {data.identity?.is_superadmin && <DataDisk api={api} />}
      {data.identity?.is_superadmin && <MemberForm api={api} refresh={refresh} />}
      {data.identity?.is_superadmin && (
        <WorkflowValues api={api} repositories={data.repositories} organizations={data.organizations} />
      )}
      <div className="grid grid-cols-2 gap-4 max-[820px]:grid-cols-1">
        <div className="j-card">
          <CardHead title={tr("users")} />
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
                      @{user.username} · {term(user.kind)}
                    </small>
                  </span>
                </div>
              ))
            ) : (
              <Empty title={tr("noUsers")} />
            )}
          </div>
        </div>
        <div className="j-card">
          <CardHead title={tr("organizations")} />
          <div className="space-y-4 p-[18px] text-sm">
            {data.organizations.length ? (
              data.organizations.map((org) => (
                <p key={org.id}>
                  <b>{org.name}</b> · {org.slug}
                </p>
              ))
            ) : (
              <Empty title={tr("noOrganizations")} />
            )}
          </div>
        </div>
      </div>
      {data.identity?.is_superadmin && (
        <PageBoundary inline>
          <OAuthAdmin api={api} />
        </PageBoundary>
      )}
    </>
  );
}

type GitKey = { id: string; title: string; fingerprint: string; created_at: string };

function GitKeys({ api, enabled }: { api: Api; enabled: boolean }) {
  const { tr } = useLanguage();
  const [keys, setKeys] = useState<GitKey[]>([]);
  const [adding, setAdding] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useFeedback();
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
      if (!controller.signal.aborted) setError(asError(e));
    });
    return () => controller.abort();
  }, [load]);
  async function change(key?: GitKey, form?: FormData) {
    if (key && !confirm(tr("removeKeyPrompt", key.title))) return;
    const public_key = String(form?.get("public_key") ?? "").trim();
    if (form && !/^ssh-ed25519 [A-Za-z0-9+/=]+(?: [^\r\n]*)?$/.test(public_key)) {
      setError("pasteOnePublicKeyLineBeginningWith");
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
      setError(asError(e));
    } finally {
      setBusy(false);
    }
  }
  return (
    <section className="j-card min-w-0">
      <CardHead title={tr("sshPublicKeys")} />
      <div className="space-y-3 p-[18px] text-sm">
        <div className="flex flex-wrap items-center gap-3">
          <span className="flex-1 text-[var(--muted)]">
            {enabled ? tr("cloneAndPushRepositoriesWithEdPublic") : tr("gitSshIsDisabledOnThisInstance")}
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
              {tr("addPublicKey")}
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
              {tr("remove")}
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
            <Field label={tr("keyName")}>
              <input name="title" className="j-input" required maxLength={80} placeholder={tr("exampleWorkComputer")} />
            </Field>
            <Field label={tr("edPublicKey")}>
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
                {tr("cancel")}
              </button>
              <button className="j-btn j-btn-sm j-btn-primary" disabled={busy}>
                {tr("savePublicKey")}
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
  installation,
  member,
  api,
  sshEnabled,
  theme,
  onTheme,
  onToken,
  username: account,
  mustChangePassword,
  onChangePassword,
}: {
  installation: ReturnType<typeof useInstallApp>;
  member: boolean;
  api?: Api;
  sshEnabled: boolean;
  theme: "light" | "dark";
  onTheme: () => void;
  onToken: () => void;
  username: string;
  mustChangePassword: boolean;
  onChangePassword: (username: string, password: string) => void;
}) {
  const { tr } = useLanguage();
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [signingOut, setSigningOut] = useState(false);
  const signOut = async () => {
    let current: string | null | undefined;
    setSigningOut(true);
    try {
      current = sessionToken();
      if (api && current) await api("/api/v1/auth/logout", { method: "POST", signal: AbortSignal.timeout(5000) });
    } catch (error) {
      if (current && !(error instanceof ApiError && error.status === 401))
        sessionStorage.setItem("jewel_logout_pending", "1");
    } finally {
      if (current && localStorage.getItem("jewel_token") === current) saveSession(null);
      location.hash = "/login";
      location.reload();
    }
  };
  const submit = (event: FormEvent) => {
    event.preventDefault();
    onChangePassword(member ? account : username, password);
  };
  return (
    <>
      <PageHead title={tr("personalSettings")} description={tr("manageThisBrowserSConnectionAndAppearance")} />
      {mustChangePassword && (
        <form className="j-card mb-4 border-2 p-5" style={{ borderColor: "var(--warn)" }} onSubmit={submit}>
          <h2 className="text-lg font-bold">
            {tr(member ? "firstSignIn" : "changeYourUsernameAndPasswordToContinue")}
          </h2>
          <p className="mt-1 text-sm text-[var(--muted)]">
            {tr(member ? "memberChangePassword" : "chooseANewAdministratorUsernameAndA")}
          </p>
          <div className="mt-4 grid grid-cols-2 gap-3 max-[620px]:grid-cols-1">
            <Field label={tr(member ? "username" : "newUsername")}>
              <input
                className="j-input"
                required
                minLength={3}
                readOnly={member}
                value={member ? account : username}
                onChange={(event) => setUsername(event.target.value)}
                placeholder={tr("exampleLy")}
              />
            </Field>
            <Field label={tr("newPassword")}>
              <input
                className="j-input"
                required
                minLength={12}
                type="password"
                value={password}
                onChange={(event) => setPassword(event.target.value)}
                placeholder={tr("atLeastCharacters")}
              />
            </Field>
          </div>
          <button className="j-btn j-btn-primary mt-4" type="submit">
            {tr("saveNewCredentials")}
          </button>
        </form>
      )}
      <div className="grid grid-cols-[190px_minmax(0,1fr)] gap-4 max-[820px]:grid-cols-1">
        <div className="j-card space-y-3 p-4 text-sm">
          <b>{mustChangePassword ? tr("firstSignIn") : account}</b>
          <button className="j-btn j-btn-sm w-full" disabled={signingOut} onClick={signOut}>
            {tr("signOutOfThisBrowser")}
          </button>
        </div>
        <div className="space-y-4">
          <div className="j-card">
            <CardHead title={tr("accessToken")} />
            <div className="flex items-center gap-3 p-[18px] text-sm">
              <span className="flex-1">{tr("useADeploymentTokenInstead")}</span>
              <button className="j-btn j-btn-sm" onClick={onToken}>
                {tr("updateToken")}
              </button>
            </div>
          </div>
          {api && !mustChangePassword && (
            <PageBoundary inline>
              <OAuthButtons api={api} link />
            </PageBoundary>
          )}
          {api && !mustChangePassword && <PersonalKeys api={api} />}
          {api && !mustChangePassword && <GitKeys api={api} enabled={sshEnabled} />}
          <InstallApp {...installation} />
          <div className="j-card">
            <CardHead title={tr("appearance")} />
            <div className="flex items-center gap-3 p-[18px] text-sm">
              <span className="flex-1">{tr("theme")}</span>
              <button className="j-btn j-btn-sm" onClick={onTheme}>
                {theme === "dark" ? tr("dark") : tr("light")} {tr("switch")}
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
  const { tr } = useLanguage();
  const [username, setUsername] = useState("admin");
  const [password, setPassword] = useState("");
  const submit = (event: FormEvent) => {
    event.preventDefault();
    onLogin(username, password);
  };
  return (
    <form className="j-card mx-auto mt-[12vh] max-w-[480px] p-8" onSubmit={submit}>
      <img src="/logo.svg" alt="Jewel" className="mx-auto mb-3 h-12 w-12 object-contain" />
      <h1 className="text-center text-2xl font-bold">{tr("signInToJewel")}</h1>
      <p className="mt-1 text-center text-sm text-[var(--muted)]">{tr("useYourLocalAdministratorAccountChangeYour")}</p>
      {error && <div className="mt-4 rounded-lg bg-[var(--bad-soft)] px-3 py-2 text-sm text-[var(--bad)]">{error}</div>}
      <div className="mt-5 space-y-3">
        <Field label={tr("username")}>
          <input
            className="j-input"
            required
            value={username}
            onChange={(event) => setUsername(event.target.value)}
            autoComplete="username"
          />
        </Field>
        <Field label={tr("password")}>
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
        {tr("signIn")}
      </button>
      <PageBoundary inline>
        <OAuthButtons api={api} />
      </PageBoundary>
      <button className="j-btn mt-2 w-full" type="button" onClick={onToken}>
        {tr("useADeploymentToken")}
      </button>
      <p className="mt-4 text-center text-xs text-[var(--muted)]">{tr("tokenAccessIsIntendedForAutomationAnd")}</p>
    </form>
  );
}
function SetupPage({ onToken }: { onToken: () => void }) {
  const { tr } = useLanguage();
  return (
    <div className="j-card mx-auto mt-12 max-w-[720px] p-6">
      <h1 className="text-2xl font-bold">{tr("initialSetup")}</h1>
      <p className="mt-1 text-sm text-[var(--muted)]">{tr("createAnAdministratorAndConfirmTheMaster")}</p>
      <div className="mt-6 grid grid-cols-3 gap-3 max-[820px]:grid-cols-1">
        {[
          ["1", tr("createAdministrator"), tr("setUpALocalAccount")],
          ["2", tr("protectTheMasterKey"), tr("theMasterKeyStaysOnTheServer")],
          ["3", tr("connectToApi"), tr("openTheDashboardWithAToken")],
        ].map(([n, title, detail]) => (
          <div className="rounded-xl border p-4" style={{ borderColor: "var(--line)" }} key={n}>
            <b className="text-[var(--brand)]">{n}</b>
            <h2 className="mt-2 font-semibold">{title}</h2>
            <p className="mt-1 text-xs text-[var(--muted)]">{detail}</p>
          </div>
        ))}
      </div>
      <button className="j-btn j-btn-primary mt-6" onClick={onToken}>
        {tr("startSetup")}
      </button>
    </div>
  );
}
function StatesPage() {
  const { tr } = useLanguage();
  return (
    <>
      <PageHead title={tr("statusComponents")} description={tr("previewEmptyLoadingForbiddenErrorOfflineAnd")} />
      <div className="grid grid-cols-3 gap-4 max-[820px]:grid-cols-1">
        {[
          [tr("empty"), tr("noData"), tr("yourFirstResourceWillAppearHere")],
          ["403", tr("accessDenied"), tr("askAnAdministratorForRepositoryOrServer")],
          [tr("offline"), tr("apiUnavailable"), tr("checkServiceStatusAndConnectivityThenRetry")],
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
  const { tr } = useLanguage();
  return (
    <div className="fixed inset-0 z-[100] flex items-center justify-center bg-slate-950/50 p-5 backdrop-blur-sm">
      <div
        role="dialog"
        aria-label={tr("connectToJewelApi")}
        className="j-card max-h-[90dvh] w-full max-w-[460px] overflow-auto"
      >
        <div
          className="flex items-center justify-between border-b px-6 py-[18px]"
          style={{ borderColor: "var(--line2)" }}
        >
          <h2 className="text-[17px] font-bold">{tr("connectToJewelApi")}</h2>
          <button className="text-xl text-[var(--muted)]" onClick={onClose}>
            ×
          </button>
        </div>
        <div className="space-y-3 p-6">
          <p className="text-sm text-[var(--muted)]">{tr("enterTheBearerTokenGeneratedDuringDeployment")}</p>
          <input
            className="j-input font-mono text-xs"
            type="password"
            value={value}
            onChange={(event) => setValue(event.target.value)}
            placeholder={tr("deploymentToken")}
            autoFocus
          />
        </div>
        <div className="flex justify-end gap-2 border-t px-6 py-3.5" style={{ borderColor: "var(--line2)" }}>
          <button className="j-btn" onClick={onClose}>
            {tr("cancel")}
          </button>
          <button className="j-btn j-btn-primary" onClick={onSave} disabled={!value.trim()}>
            {tr("saveAndConnect")}
          </button>
        </div>
      </div>
    </div>
  );
}

function CloneModal({ data, path, onClose }: { data: DataState; path: string; onClose: () => void }) {
  const { tr } = useLanguage();
  const [owner, repository] = decodeURIComponent(path.split("/")[2]).split("~");
  const clonePath =
    owner && repository
      ? `/git/${encodeURIComponent(owner)}/${encodeURIComponent(repository)}.git`
      : "/git/<owner>/<repository>.git";
  const cloneUrl = typeof window === "undefined" ? clonePath : `${window.location.origin}${clonePath}`;
  const ssh = data.status?.git_ssh;
  const title = tr("cloneRepository");
  return (
    <div className="fixed inset-0 z-[100] flex items-center justify-center bg-slate-950/50 p-5 backdrop-blur-sm">
      <div role="dialog" aria-label={title} className="j-card max-h-[90dvh] w-full max-w-[520px] overflow-auto">
        <div
          className="flex items-center justify-between border-b px-6 py-[18px]"
          style={{ borderColor: "var(--line2)" }}
        >
          <h2 className="text-[17px] font-bold">{title}</h2>
          <button className="text-xl text-[var(--muted)]" onClick={onClose} aria-label={tr("close")}>
            ×
          </button>
        </div>
        <div className="space-y-4 p-6">
          <p className="text-sm text-[var(--muted)]">{tr("afterTheFirstPushUpdateTheDefault")}</p>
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
          <p className="text-xs text-[var(--faint)]">{tr("httpRequestsRequireAJewelBearerToken")}</p>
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
              <p className="break-all text-xs text-[var(--muted)]">
                {tr("hostFingerprint")}
                {ssh.fingerprint}
              </p>
              <a href="#/settings" className="text-xs text-[var(--brand)]">
                {tr("manageSshPublicKeys")}
              </a>
            </div>
          )}
        </div>
        <div className="flex justify-end border-t px-6 py-3.5" style={{ borderColor: "var(--line2)" }}>
          <button className="j-btn j-btn-primary" onClick={onClose}>
            {tr("done")}
          </button>
        </div>
      </div>
    </div>
  );
}

type FormPayload = Record<string, string | number | boolean | { method: string; password?: string; key_id?: string }>;
function FormModal({
  type,
  api,
  data,
  error,
  saving,
  onClose,
  onSubmit,
}: {
  type: FormModalName;
  api: Api;
  error: string;
  saving: boolean;
  data: DataState;
  onClose: () => void;
  onSubmit: (payload: FormPayload) => void;
}) {
  const { tr } = useLanguage();
  const [values, setValues] = useState<Record<string, string | number | boolean>>({
    owner: data.identity?.user.username ?? "",
    name: "",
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
  const [identityError, setIdentityError] = useFeedback();
  const [method, setMethod] = useState("password");
  const [keyId, setKeyId] = useState("");
  useEffect(() => {
    if (type === "server") void loadKeys().catch(() => {});
  }, [type]);
  const set = (key: string, value: string | number | boolean) =>
    setValues((current) => ({
      ...current,
      [key]: value,
      ...(["host", "port", "user", "role"].includes(key)
        ? { host_key_confirmed: false, host_key_fingerprint: "" }
        : {}),
    }));
  const identify = type === "server" && !values.host_key_fingerprint;
  const submit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (checking || saving || (type === "server" && method === "private_key" && !keyId)) return;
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
        setIdentityError(asError(e, "cannotReadServerIdentity"));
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
          : { method: "saved_key", key_id: keyId };
      for (const input of event.currentTarget.querySelectorAll<HTMLInputElement | HTMLTextAreaElement>("[name]")) {
        input.value = "";
      }
      onSubmit({ ...values, login });
      return;
    }
    onSubmit(values);
  };
  const title = type === "repo" ? tr("newRepository") : type === "server" ? tr("addServer") : tr("addModel");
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
            aria-label={tr("close")}
            disabled={saving}
            className="text-xl text-[var(--muted)]"
            onClick={onClose}
          >
            ×
          </button>
        </div>
        <div className="grid max-h-[calc(100vh-190px)] grid-cols-2 gap-4 overflow-auto p-6 max-[620px]:grid-cols-1">
          {type === "repo" && (
            <>
              <Field label={tr("owner")}>
                <input
                  className="j-input"
                  required
                  value={String(values.owner)}
                  readOnly={data.identity?.is_superadmin === false}
                  pattern="[A-Za-z0-9_.\-]{1,100}"
                  title={tr("useOnlyLettersNumbersUnderscoresDotsAnd")}
                  onChange={(event) => set("owner", event.target.value)}
                />
              </Field>
              <Field label={tr("repositoryName")}>
                <input
                  className="j-input"
                  required
                  value={String(values.name)}
                  onChange={(event) => set("name", event.target.value)}
                />
              </Field>
              <Field label={tr("visibility")}>
                <select
                  className="j-input"
                  value={String(values.visibility || "private")}
                  onChange={(event) => set("visibility", event.target.value)}
                >
                  <option value="private">{tr("privateVisibility")}</option>
                  <option value="internal">{tr("internalVisibility")}</option>
                  <option value="public">{tr("publicVisibility")}</option>
                </select>
              </Field>
            </>
          )}
          {type === "server" && (
            <>
              <Field label={tr("name")}>
                <input
                  className="j-input"
                  required
                  value={String(values.name)}
                  onChange={(event) => set("name", event.target.value)}
                  placeholder="worker-a"
                  pattern="[A-Za-z0-9_.\-]{1,100}"
                  title={tr("useOnlyLettersNumbersUnderscoresDotsAnd")}
                />
              </Field>
              <Field label={tr("host")}>
                <input
                  className="j-input"
                  required
                  value={String(values.host)}
                  disabled={checking || saving}
                  onChange={(event) => set("host", event.target.value)}
                  placeholder="10.0.0.11"
                />
              </Field>
              <Field label={tr("sshPort")}>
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
              <Field label={tr("users")}>
                <input
                  className="j-input"
                  required
                  value={String(values.user)}
                  disabled={checking || saving}
                  onChange={(event) => set("user", event.target.value)}
                  placeholder="jewel"
                />
              </Field>
              <Field label={tr("role")}>
                <select
                  className="j-input"
                  value={String(values.role)}
                  disabled={checking || saving}
                  onChange={(event) => set("role", event.target.value)}
                >
                  <option value="worker">{tr("agentWorker")}</option>
                  <option value="trusted">{tr("trustedWorker")}</option>
                  <option value="deploy">{tr("deploymentTarget")}</option>
                </select>
              </Field>
              <Field label={tr("region")}>
                <input
                  className="j-input"
                  value={String(values.region)}
                  onChange={(event) => set("region", event.target.value)}
                  placeholder="production"
                />
              </Field>
              {values.role === "trusted" && (
                <p className="col-span-full text-xs text-[var(--warn)]">{tr("trustedWorkerHint")}</p>
              )}
              {values.role !== "deploy" && (
                <Field label={tr("concurrencyLabel")} full>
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
                <p className="col-span-full text-xs text-[var(--warn)]">{tr("membershipInTheDockerGroupGrantsRoot")}</p>
              )}
              <Field label={tr("sshSignInMethod")} full>
                <select
                  className="j-input"
                  value={method}
                  onChange={(e) => {
                    setMethod(e.target.value);
                    setKeyId("");
                  }}
                  disabled={saving || checking}
                >
                  <option value="password">{tr("passwordLabel")}</option>
                  <option value="private_key">{tr("privateKey")}</option>
                </select>
              </Field>
              {method === "private_key" && (
                <Suspense fallback={<span role="status">{tr("loadingDetails")}</span>}>
                  <PersonalKeys
                    api={api}
                    selection={{ value: keyId, change: setKeyId, disabled: saving || checking }}
                  />
                </Suspense>
              )}
              {identify ? (
                <p className="col-span-full text-xs text-[var(--muted)]">
                  {tr("checkTheServerIdentityBeforeEnteringCredentials")}
                </p>
              ) : (
                <>
                  <div id="server-identity" className="col-span-full space-y-2 rounded-lg bg-[var(--bg2)] p-3 text-xs">
                    <b>{tr("serverIdentitySshHostFingerprint")}</b>
                    <p>{tr("compareThisFingerprintWithTheServerConsole")}</p>
                    <code className="block break-all">{values.host_key_fingerprint}</code>
                    <button
                      type="button"
                      disabled={saving}
                      className="underline"
                      onClick={() => setValues((v) => ({ ...v, host_key_confirmed: false, host_key_fingerprint: "" }))}
                    >
                      {tr("readAgain")}
                    </button>
                  </div>
                  <label className="col-span-full flex items-center gap-2 text-sm">
                    <input
                      type="checkbox"
                      checked={Boolean(values.host_key_confirmed)}
                      required
                      onChange={(event) => set("host_key_confirmed", event.target.checked)}
                    />{" "}
                    {tr("iVerifiedTheHostFingerprint")}
                  </label>
                  {method === "password" && window.isSecureContext && (
                    <Field full label={tr("sshPassword")}>
                      <input className="j-input" required type="password" autoComplete="off" name="password" />
                    </Field>
                  )}
                  <p className="col-span-full text-xs text-[var(--muted)]">{tr("credentialsAreUsedOnlyForTheFirst")}</p>
                  {method === "password" && !window.isSecureContext && (
                    <p role="alert" className="col-span-full text-xs text-[var(--bad)]">
                      {tr("thisConnectionIsNotEncryptedOpenJewel")}
                    </p>
                  )}
                </>
              )}
            </>
          )}
          {type === "model" && (
            <>
              <Field label={tr("name")}>
                <input
                  className="j-input"
                  required
                  value={String(values.name)}
                  onChange={(event) => set("name", event.target.value)}
                  placeholder="primary"
                  pattern="[A-Za-z0-9_.\-]{1,100}"
                  title={tr("useOnlyLettersNumbersUnderscoresDotsAnd")}
                />
              </Field>
              <Field label={tr("model")}>
                <input
                  className="j-input"
                  required
                  value={String(values.model)}
                  onChange={(event) => set("model", event.target.value)}
                  placeholder="gpt-4.1"
                />
              </Field>
              <Field label={tr("baseUrl")} full>
                <input
                  className="j-input"
                  required
                  value={String(values.base_url)}
                  type="url"
                  onChange={(event) => set("base_url", event.target.value)}
                  placeholder="https://api.example.com/v1"
                />
              </Field>
              <Field label={tr("protocol")}>
                <select
                  className="j-input"
                  value={String(values.protocol)}
                  onChange={(event) => set("protocol", event.target.value)}
                >
                  <option value="openai_compatible">{tr("openaiCompatible")}</option>
                  <option value="anthropic">Anthropic</option>
                </select>
              </Field>
              <Field label={tr("apiKey")}>
                <input
                  className="j-input"
                  type="password"
                  value={String(values.api_key)}
                  onChange={(event) => set("api_key", event.target.value)}
                  placeholder={tr("encryptedOnTheServer")}
                />
              </Field>
              <Field label={tr("scope")} full>
                <select className="j-input" value={String(values.scope)} onChange={(e) => set("scope", e.target.value)}>
                  <option value="instance">{tr("entireInstance")}</option>
                  {data.organizations.map((o) => (
                    <option key={o.id} value={`organization:${o.slug}`}>
                      {tr("organization")} {o.name}
                    </option>
                  ))}
                  {data.repositories.map((r) => (
                    <option key={r.id} value={`repository:${r.owner}/${r.name}`}>
                      {tr("repository")} · {r.owner}/{r.name}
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
        <div className="flex flex-wrap justify-end gap-2 border-t px-6 py-3.5" style={{ borderColor: "var(--line2)" }}>
          <button type="button" disabled={saving} className="j-btn" onClick={onClose}>
            {tr("cancel")}
          </button>
          <button
            disabled={
              saving ||
              checking ||
              (type === "server" && ((!identify && !window.isSecureContext) || (method === "private_key" && !keyId)))
            }
            className="j-btn j-btn-primary max-[420px]:h-auto max-[420px]:min-h-9 max-[420px]:whitespace-normal"
            type="submit"
          >
            {checking
              ? tr("connecting")
              : identify
                ? tr("readServerIdentity")
                : saving
                  ? tr("creating")
                  : type === "server"
                    ? tr("signInAndAdd")
                    : type === "model" && data.identity?.is_superadmin
                      ? tr("saveAndChooseAnEvaluationPlan")
                      : tr("create")}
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
  return (
    <LanguageProvider>
      <Application />
    </LanguageProvider>
  );
}
function Application() {
  const { tr } = useLanguage();
  const installation = useInstallApp();
  const [path, setPath] = useState("/");
  const [initialCheckpoint, setInitialCheckpoint] = useState("");
  const [initialJob, setInitialJob] = useState("");
  const [data, setData] = useState<DataState>(EMPTY_DATA);
  const [detail, setDetail] = useState<DetailState>(null);
  const [prDetail, setPrDetail] = useState<PrDetailState>(null);
  const [apiError, setApiError] = useFeedback();
  const [token, setToken] = useState("");
  const [tokenInput, setTokenInput] = useState("");
  const [modal, setModal] = useState<ModalName | null>(null);
  const [theme, setTheme] = useState<"light" | "dark">("light");
  const [loaded, setLoaded] = useState(false);
  const [detailError, setDetailError] = useFeedback();
  const [runRetry, retryRun] = useState(0);
  const [formError, setFormError] = useFeedback();
  const [saving, setSaving] = useState(false);
  const loadVersion = useRef(0);
  const runVersion = useRef(0);
  const prVersion = useRef(0);
  const [filter, setFilter] = useState("");
  const [mustChangePassword, setMustChangePassword] = useState(false);

  const readRoute = useCallback((event?: HashChangeEvent) => {
    if (
      event &&
      window.location.hash !== "#/login" &&
      !window.dispatchEvent(new Event("jewel:before-route", { cancelable: true }))
    ) {
      history.replaceState(history.state, "", event.oldURL);
      return;
    }
    const [rawPath, query] = window.location.hash.slice(1).split("?");
    const raw = rawPath || "/";
    const checkpoint = new URLSearchParams(query).get("checkpoint") ?? "";
    setInitialJob(new URLSearchParams(query).get("job") ?? "");
    setInitialCheckpoint(/^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(checkpoint) ? checkpoint : "");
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
    const currentToken = sessionToken();
    if (currentToken) headers.set("authorization", `Bearer ${currentToken}`);
    let early: Promise<Response | null> | null | undefined;
    if (endpoint === "/api/v1/bootstrap") {
      early = window.jewelBootstrap?.(currentToken);
      delete window.jewelBootstrap;
    }
    const response =
      (await early) ??
      (await fetch(endpoint, { ...options, headers }).catch((error) => {
        if (error instanceof TypeError) throw new ApiError("Failed to fetch", 0);
        if (error?.name === "TimeoutError") throw new ApiError("signal timed out", 0);
        throw error;
      }));
    const body = await response.json().catch(() => ({}));
    if (currentToken !== sessionToken()) throw new MessageError("sessionChanged");
    if (!response.ok) {
      if (response.status === 401 && body.error === "authentication required") {
        setData(EMPTY_DATA);
        setModal(null);
        setDetail(null);
        setPrDetail(null);
        setToken("");
        if (currentToken) saveSession(null);
        window.location.hash = "/login";
      }
      throw new ApiError(body.error, response.status, response.status === 409 ? body : undefined);
    }
    return body as T;
  }, []);

  const notifications = useInbox(api, data.inbox, modal === "notifications");
  const load = useCallback(async () => {
    const version = ++loadVersion.current;
    const session = localStorage.getItem("jewel_token");
    try {
      const snapshot = await api<DataState>("/api/v1/bootstrap", { signal: AbortSignal.timeout(12000) });
      if (version !== loadVersion.current || session !== localStorage.getItem("jewel_token")) return;
      if (!snapshot.status) {
        setApiError("couldNotLoadDataTryAgain");
        return;
      }
      setData(snapshot);
      setMustChangePassword(false);
      setApiError(null);
      if (window.location.hash === "#/login") window.location.hash = "/";
    } catch (error) {
      if (version !== loadVersion.current) return;
      const authenticationError = error instanceof ApiError && error.status === 401;
      const passwordChangeRequired = error instanceof ApiError && error.code === "password change required";
      if (passwordChangeRequired) {
        const me = await api<Pick<DataState, "identity">>("/api/v1/auth/me").catch(() => null);
        if (version !== loadVersion.current || session !== localStorage.getItem("jewel_token")) return;
        if (!me?.identity) {
          setApiError("couldNotLoadDataTryAgain");
          return;
        }
        setData({ ...EMPTY_DATA, identity: me.identity });
      }
      setMustChangePassword(passwordChangeRequired);
      setApiError(
        authenticationError
          ? "signInWithAnAdministratorAccountOr"
          : passwordChangeRequired
            ? null
            : error instanceof Error
              ? error
              : "apiRequestFailed",
      );
      if (passwordChangeRequired && window.location.hash !== "#/settings") window.location.hash = "#/settings";
      else if (authenticationError && window.location.hash !== "#/login") window.location.hash = "#/login";
    } finally {
      if (version === loadVersion.current) setLoaded(true);
    }
  }, [api]);

  const updateServers = useCallback((servers: Server[]) => {
    setData((current) => ({ ...current, servers }));
  }, []);
  const loadRun = useCallback(
    async (id: string, signal?: AbortSignal) => {
      const version = ++runVersion.current;
      const url = `/api/v1/runs/${encodeURIComponent(id)}`;
      try {
        const [run, takeover] = await Promise.all([
          api<Run>(url, { signal }),
          api<LeaseState>(`${url}/takeover`, { signal }),
        ]);
        if (!signal?.aborted && runVersion.current === version) {
          setData((current) => ({ ...current, runs: current.runs.map((item) => (item.id === id ? run : item)) }));
          setDetail((current) =>
            current?.run.id === id
              ? {
                  ...current,
                  run,
                  takeover: takeover.takeover,
                  workspace: takeover.workspace,
                  refreshError: undefined,
                }
              : current,
          );
        }
      } catch (e) {
        if (!signal?.aborted && runVersion.current === version)
          setDetail((current) => (current?.run.id === id ? { ...current, refreshError: asError(e) } : current));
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
        const failure = asError(error);
        setDetailError(failure);
        setPrDetail((current) => (current?.pullRequest.id === id ? { ...current, refreshError: failure } : null));
      }
    },
    [api],
  );

  useEffect(() => {
    const storedToken = sessionToken() || "";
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
        setApiError(e instanceof Error ? e : "authorizationFailed");
        setLoaded(true);
      });
    else if (storedToken) void load();
    else {
      if (sessionStorage.getItem("jewel_logout_pending")) {
        sessionStorage.removeItem("jewel_logout_pending");
        setApiError("logoutUnconfirmed");
      }
      setLoaded(true);
    }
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
    if (!token || !data.status || path !== "/servers") return;
    const controller = new AbortController();
    const timer = window.setInterval(async () => {
      if (document.hidden) return;
      const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]);
      try {
        const { items } = await api<{ items: Server[] }>("/api/v1/servers", { signal });
        if (!signal.aborted)
          setData((current) => (current.servers === data.servers ? { ...current, servers: items } : current));
      } catch (error) {
        if (!controller.signal.aborted) setApiError(asError(error));
      }
    }, 30000);
    return () => {
      controller.abort();
      window.clearInterval(timer);
    };
  }, [api, path, token, !!data.status, data.servers]);
  useEffect(() => {
    if (token && data.status && path.startsWith("/run/")) {
      void loadPanels().catch(() => {});
      const id = decodeURIComponent(path.slice(5));
      setDetail(null);
      setDetailError("");
      const controller = new AbortController();
      const { signal } = controller;
      const url = `/api/v1/runs/${encodeURIComponent(id)}`;
      let stop: (() => void) | undefined;
      let refresh: number | undefined;
      void (async () => {
        try {
          const initial = AbortSignal.any([signal, AbortSignal.timeout(30000)]);
          const [{ items }, run, takeover] = await Promise.all([
            api<{ items: RunEvent[] }>(`${url}/events`, { signal: initial }),
            api<Run>(url, { signal: initial }),
            api<LeaseState>(`${url}/takeover`, { signal: initial }),
          ]);
          if (signal.aborted) return;
          if (
            !Array.isArray(items) ||
            !items.length ||
            items.some((item, i) => item?.sequence !== i) ||
            run.id !== id ||
            !("takeover" in takeover)
          )
            throw new ApiError("Failed to fetch", 0);
          setDetail({
            run,
            events: items,
            takeover: takeover.takeover,
            workspace: takeover.workspace,
          });
          stop = subscribe<RunEvent>(
            `${url}/events/stream`,
            items.at(-1)?.sequence ?? -1,
            (rows) => {
              setDetail((current) =>
                current?.run.id === id ? { ...current, events: current.events.concat(rows) } : current,
              );
              if (refresh === undefined)
                refresh = window.setTimeout(() => {
                  refresh = undefined;
                  void loadRun(id, signal);
                }, 250);
            },
            (stream) => {
              setDetail((current) =>
                current?.run.id === id && current.stream !== stream ? { ...current, stream } : current,
              );
            },
          );
        } catch (error) {
          if (!signal.aborted) setDetailError(asError(error));
        }
      })();
      const timer = window.setInterval(() => {
        if (stop && !document.hidden) void loadRun(id, signal);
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
  }, [api, loadRun, path, token, !!data.status, runRetry, initialJob]);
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
      if (e.key === "Escape" && !saving && modal !== "notifications" && modal !== "task") setModal(null);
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
    try {
      saveSession(next);
    } catch (e) {
      setModal(null);
      setApiError(asError(e));
      return;
    }
    setData(EMPTY_DATA);
    setLoaded(false);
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
      saveSession(result.token);
      setToken(result.token);
      setLoaded(false);
      setMustChangePassword(result.must_change_password);
      setApiError(null);
      if (result.must_change_password) window.location.hash = "#/settings";
      else if (window.location.hash === "#/login") window.location.hash = "#/";
      await load();
    } catch (error) {
      setApiError(error instanceof Error ? error : "signInFailed");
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
      setApiError(error instanceof Error ? error : "couldNotUpdateCredentials");
    }
  };
  const submit = async (type: FormModalName, payload: FormPayload) => {
    if (saving) return;
    setSaving(true);
    setFormError("");
    let destination =
      type === "repo" ? `#/r/${payload.owner}~${payload.name}` : type === "server" ? "#/servers" : "#/models";
    try {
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
          setApiError("serverAddedButTheCapabilityCheckFailed");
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
      setFormError(asError(error));
    } finally {
      setSaving(false);
    }
  };
  const transition = async (
    id: string,
    state: string,
    autoChecks = false,
    postMergeChecks = false,
    target?: WorkflowTarget,
    grant?: WorkflowGrant,
  ) => {
    try {
      if (state === "Cancelled" && !window.confirm(tr("cancelThisRunThisCannotBeUndone"))) return;
      if (state === "dispatch")
        await api(`/api/v1/runs/${encodeURIComponent(id)}/dispatch`, {
          method: "POST",
          body: JSON.stringify({
            auto_checks: autoChecks,
            post_merge_checks: postMergeChecks || undefined,
            run_checks: target,
            workflow_grant: grant,
          }),
        });
      else
        await api(`/api/v1/runs/${encodeURIComponent(id)}/transition`, {
          method: "POST",
          body: JSON.stringify({ state, message: JSON.stringify({ kind: "ui.transition", state }) }),
        });
      await load();
      await loadRun(id);
    } catch (error) {
      setApiError(error instanceof Error ? error : "couldNotUpdateStatus");
    }
  };
  const review = async (
    id: string,
    decision: string,
    body: string,
    { source_oid, target_oid }: DiffSummary,
    anchor?: Anchor,
  ) => {
    await api(`/api/v1/pull-requests/${encodeURIComponent(id)}/reviews`, {
      method: "POST",
      body: JSON.stringify({ source_oid, target_oid, decision, body, anchor }),
    });
    await loadPr(id);
  };
  const merge = async (id: string) => {
    await api(`/api/v1/pull-requests/${encodeURIComponent(id)}/merge`, { method: "POST", body: "{}" });
    await load();
    await loadPr(id);
  };
  const probeServer = async (id: string, action: ProbeAction = "probe") => {
    const endpoint = typeof action === "object" ? "node-update" : action === "install" ? "install-node" : "probe";
    const body =
      typeof action === "object"
        ? {
            action: "apply",
            confirm: true,
            installed_sha256: action.installed_sha256,
            bundled_sha256: action.bundled_sha256,
          }
        : action === "install"
          ? { confirm: true }
          : {};
    try {
      return await api<Probe>(`/api/v1/servers/${encodeURIComponent(id)}/${endpoint}`, {
        method: "POST",
        body: JSON.stringify(body),
      });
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
        <div className="flex justify-end pt-4">
          <LanguagePicker />
        </div>
        <LoginPage api={api} onLogin={login} onToken={() => setModal("token")} error={apiError} />
        {tokenDialog}
      </main>
    );
  const username = data.identity?.user.username || (data.status ? tr("apiToken") : "");
  const settings = (
    <SettingsPage
      installation={installation}
      member={data.identity?.is_superadmin === false}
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
        {tr("refresh")}
      </button>
      <button aria-label={tr("dismiss")} onClick={() => setApiError(null)}>
        ×
      </button>
    </div>
  );
  if (mustChangePassword)
    return (
      <main className="mx-auto max-w-3xl p-5">
        <div className="flex justify-end">
          <LanguagePicker />
        </div>
        {notice}
        {settings}
        {tokenDialog}
      </main>
    );
  let content: ReactNode;
  if (!data.status) content = apiError ? null : <PageSkeleton />;
  else if (path === "/")
    content = (
      <Dashboard
        data={data}
        notifications={notifications}
        open={() => setModal("notifications")}
        onNewTask={() => setModal("task")}
        username={username}
      />
    );
  else if (path === "/runs")
    content = <RunsPage data={data} onNewTask={() => setModal("task")} filter={filter} setFilter={setFilter} />;
  else if (path.startsWith("/run/"))
    content = detailError ? (
      <Empty
        title={tr("cannotLoadRun")}
        detail={detailError}
        action={
          <button className="j-btn" onClick={() => retryRun((n) => n + 1)}>
            {tr("retry")}
          </button>
        }
      />
    ) : !detail || detail.run.id !== decodeURIComponent(path.slice(5)) ? (
      <PageSkeleton />
    ) : (
      <RunDetailPage
        key={`${detail.run.id}:${initialCheckpoint}`}
        initialJob={initialJob}
        initialCheckpoint={initialCheckpoint}
        detail={detail}
        data={data}
        api={api}
        onTransition={transition}
        refreshTakeover={async () => {
          await Promise.all([loadRun(detail.run.id), load()]);
        }}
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
        <Empty title={tr("cannotLoadPullRequest")} detail={detailError} />
      ) : prDetail?.pullRequest.id !== decodeURIComponent(path.slice(4)) ? (
        <PageSkeleton />
      ) : (
        <PullRequestPage
          key={prDetail.pullRequest.id}
          admin={!!data.identity?.is_superadmin}
          username={data.identity?.user.username}
          reload={loadPr}
          detail={prDetail}
          onReview={review}
          onMerge={merge}
          api={api}
        />
      );
  else if (path === "/servers")
    content = <ServersPage api={api} data={data} onAdd={() => setModal("server")} onProbe={probeServer} />;
  else if (/^\/servers\/[^/]+\/storage$/.test(path))
    content = (
      <ServerStorage
        api={api}
        id={path.split("/")[2]}
        admin={!!data.identity?.is_superadmin}
        probe={probeServer}
        updateServers={updateServers}
      />
    );
  else if (path === "/servers/proxy")
    content = data.identity?.is_superadmin ? (
      <ProxyPanel api={api} servers={data.servers} />
    ) : (
      <Empty title={tr("superAdministratorAccessRequired")} />
    );
  else if (/^\/servers\/[^/]+\/engine$/.test(path)) {
    const server = data.servers.find((s) => s.id === path.split("/")[2] && s.role === "deploy");
    content =
      server && (data.identity?.is_superadmin || server.permissions?.operate) ? (
        <EnginePanel key={server.id} server={server} api={api} />
      ) : (
        <Empty title={tr("cannotAccessDeploymentHost")} detail={tr("checkServerStatusAndAdministratorPermissions")} />
      );
  } else if (path === "/models" || /^\/models\/[^/]+\/adapt$/.test(path))
    content = (
      <ModelsPage api={api} data={data} setup={path.split("/")[2]} onAdd={() => setModal("model")} reload={load} />
    );
  else if (path === "/deploys" || path.startsWith("/deploys/"))
    content = <DeploymentsPage data={data} api={api} id={path.split("/")[2]} />;
  else if (path === "/admin")
    content =
      data.identity?.is_superadmin === false ? (
        <Empty title={tr("superAdministratorAccessRequired")} />
      ) : (
        <AdminPage api={api} data={data} refresh={load} />
      );
  else if (path === "/settings" || path === "/login") content = settings;
  else if (path === "/setup") content = <SetupPage onToken={() => setModal("token")} />;
  else if (path === "/states") content = <StatesPage />;
  else
    content = (
      <Empty
        title={tr("pageNotFound")}
        detail={tr("returnToTheDashboardUsingTheNavigation")}
        action={
          <a className="j-btn j-btn-primary j-btn-sm" href="#/">
            {tr("backToDashboard")}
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
      data={{ ...data, inbox: notifications.inbox }}
      username={username}
    >
      {notice}
      {notifications.failed && modal !== "notifications" && (
        <p role="alert" className="mb-4 text-sm text-[var(--bad)]">
          {tr("inboxRefreshFailed")}
        </p>
      )}
      <PageBoundary key={path.startsWith("/r/") ? "/r" : path}>{content}</PageBoundary>
      {tokenDialog}
      {modal === "task" && (
        <PageBoundary>
          <TaskDialog
            api={api}
            repositories={data.repositories}
            admin={!!data.identity?.is_superadmin}
            initialRepo={path.startsWith("/r/") ? decodeURIComponent(path.split("/")[2]).replace("~", "/") : undefined}
            close={() => setModal(null)}
            refresh={load}
          />
        </PageBoundary>
      )}
      {modal && ["repo", "server", "model"].includes(modal) && (
        <FormModal
          api={api}
          type={modal as FormModalName}
          error={formError}
          saving={saving}
          data={data}
          onClose={() => setModal(null)}
          onSubmit={(payload) => void submit(modal as FormModalName, payload)}
        />
      )}
      {modal === "clone" && <CloneModal data={data} path={path} onClose={() => setModal(null)} />}
      {modal === "notifications" && (
        <InboxDialog
          key={data.identity?.user.id}
          api={api}
          enabled={!!data.identity}
          read={notifications.read}
          close={() => {
            setModal(null);
            void notifications.refresh();
          }}
        />
      )}
    </Layout>
  );
}
