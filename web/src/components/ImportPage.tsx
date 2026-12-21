// SPDX-License-Identifier: GPL-3.0-or-later
import { ApiError, asError, MessageError, useFeedback, useLanguage } from "../i18n";
import { type Origin, attribution } from "./attribution";
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { subscribe, type ReplayState } from "./replay";
import type { Api, PullRequest } from "./JewelApp";
import { useResource } from "./useResource";
import { count, slot, text, unique, uuid } from "./workflowTriggers";
import { ImportAccess } from "./OAuthPanel";
import type { ImportGrant } from "./session";

type Note = Origin & {
  id: string;
  pull_request_id: string;
  kind: string;
  body: string;
  created_at: string;
  detail: string;
};
type History = { pr_id: string; items: Note[] };

function noteDetail(note: Note) {
  try {
    const d = JSON.parse(note.detail);
    if (
      d &&
      typeof d === "object" &&
      !Array.isArray(d) &&
      (d.state == null || typeof d.state === "string") &&
      (d.path == null || typeof d.path === "string") &&
      (d.line == null || Number.isSafeInteger(d.line))
    )
      return d as { state?: string; path?: string; line?: number };
  } catch {
    // Corrupt provider metadata must not break the route.
  }
}

export function HistoricalPull({ api, pr }: { api: Api; pr: PullRequest }) {
  const { tr, term, time } = useLanguage();
  const [attempt, retry] = useState(0);
  const validate = useCallback(
    (history: History) =>
      history?.pr_id === pr.id &&
      Array.isArray(history.items) &&
      history.items.every(
        (note) =>
          uuid(note?.id) &&
          note.pull_request_id === pr.id &&
          note.source_provider === pr.source_provider &&
          note.original_number === pr.original_number &&
          ["comment", "inline", "review"].includes(note.kind) &&
          typeof note.body === "string" &&
          typeof note.created_at === "string" &&
          typeof note.original_login === "string" &&
          (note.local_author == null || typeof note.local_author === "string") &&
          typeof note.detail === "string" &&
          !!noteDetail(note),
      ) &&
      unique(history.items.map((n) => n.id)),
    [pr.id, pr.source_provider, pr.original_number],
  );
  const { value, error } = useResource<History>(
    api,
    `/api/v1/pull-requests/${encodeURIComponent(pr.id)}/history`,
    attempt,
    15000,
    validate,
  );
  const notes = value?.items;
  return (
    <div className="grid min-w-0 gap-4 break-words text-sm">
      <h1 className="text-2xl font-bold">
        #{pr.original_number} · {pr.title}
      </h1>
      <section className="j-card grid gap-3 p-[18px]">
        <div className="flex flex-wrap items-center gap-2">
          <span className="j-chip">
            {tr("archive")} {term(pr.state)}
          </span>
          {pr.source_branch} → {pr.target_branch}
          <a className="j-btn j-btn-sm ml-auto" href={pr.source_url} target="_blank" rel="noreferrer">
            {tr("viewOriginal")}
          </a>
        </div>
        <p className="text-[var(--muted)]">
          {attribution(pr, tr)} · {time(pr.created_at)}
        </p>
        <p className="whitespace-pre-wrap">{pr.body}</p>
      </section>
      <section className="j-card grid gap-3 p-[18px]">
        <h2 className="font-bold">{tr("importedCommentsAndReviews")}</h2>
        <p className="text-[var(--muted)]">{tr("forReferenceOnlyTheseReviewsDoNot")}</p>
        {error ? (
          <div role="alert" className="flex flex-wrap items-center gap-3 text-[var(--bad)]">
            {error}
            <button type="button" className="j-btn max-[821px]:min-h-11" onClick={() => retry((n) => n + 1)}>
              {tr("retry")}
            </button>
          </div>
        ) : (
          !notes && <p role="status">{tr("loadingHistory")}</p>
        )}
        {notes?.length === 0 && <p>{tr("noImportedComments")}</p>}
        {notes?.map((n) => {
          const d = noteDetail(n)!;
          return (
            <div key={n.id} className="min-w-0 rounded-lg bg-[var(--bg2)] p-3 [overflow-wrap:anywhere]">
              <b>{attribution(n, tr)}</b> · {time(n.created_at)}
              <p className="text-xs text-[var(--muted)]">
                {[term(n.kind), d.state && term(d.state), d.path, d.line].filter(Boolean).join(" · ")}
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
  id: string;
  branch: string;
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
type Preview = {
  items: (Selection & { skip: boolean; branch: string; remote_id: string; size_kib: number; history: boolean })[];
  confirmation: string;
  size_kib: number;
  visibility: string;
};
type Job = {
  id: string;
  user_id: string;
  provider: string;
  created_at: string;
  updated_at: string;
  state: string;
  cursor: string | null;
  rate_limits?: { item_id: string; retry_at: number }[];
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
type Retry = { history: boolean; remote_id: string; job_id: string | null };
type Report = {
  job: Job;
  items: {
    item: {
      id: string;
      job_id: string;
      target_owner: string;
      target_name: string;
      state: string;
      error: string | null;
      source_url: string;
    };
    summary: Summary | null;
    retry?: Retry;
  }[];
  excluded: string[];
};
type Item = Report["items"][number]["item"];
type Recheck = { item: Item; retry: Retry; provider: string; conflict: boolean };
const root = "/api/v1/import-jobs";
const validPat = (pat: string) => /^[!-~]{8,4096}$/.test(pat);
const size = (k: number) => (k >= 1024 ? `${(k / 1024).toFixed(1)} MiB` : `${k} KiB`);
const active = (j: Job) => ["queued", "running"].includes(j.state);

const strings = (v: string[]) => Array.isArray(v) && v.every((s) => typeof s === "string");
const namePart = (s: string) =>
  text(s) && /^[A-Za-z0-9_][A-Za-z0-9_.-]{0,99}$/.test(s) && !s.includes("..") && !/(?:\.git|\.)$/i.test(s);
const host = (provider: string) => (provider === "github" ? "https://github.com/" : "https://gitee.com/");

function validCatalog(c: Catalog, provider: string) {
  return (
    strings(c?.owners) &&
    unique(c.owners) &&
    text(c.default_owner) &&
    strings(c.diagnostics) &&
    count(c.max_mib) &&
    c.max_mib > 0 &&
    Array.isArray(c.items) &&
    c.items.every(
      (r) =>
        text(r?.id) &&
        namePart(r.owner) &&
        namePart(r.name) &&
        r.source === `${host(provider)}${r.owner}/${r.name}` &&
        text(r.branch) &&
        ["owner", "admin", "write", "read"].includes(r.permission) &&
        count(r.size_kib) &&
        typeof r.updated === "string" &&
        [r.private, r.archived, r.fork, r.imported].every((v) => typeof v === "boolean"),
    ) &&
    unique(c.items.map((r) => r.id)) &&
    unique(c.items.map((r) => r.source))
  );
}

function validPreview(
  p: Preview,
  sources: { source: string; id: string; branch?: string }[],
  selected: Selection[],
  history: boolean,
  collision: string,
) {
  if (
    p?.visibility !== "private" ||
    !text(p.confirmation) ||
    !/^[0-9a-f]{64}$/.test(p.confirmation) ||
    !count(p.size_kib) ||
    !Array.isArray(p.items) ||
    p.items.length !== selected.length
  )
    return false;
  let total = 0;
  for (const [i, row] of p.items.entries()) {
    const target = selected[i];
    const source = sources.find((repo) => repo.source === target.source);
    if (
      !source ||
      row?.source !== target.source ||
      row.remote_id !== source.id ||
      row.owner !== target.owner ||
      !namePart(row.name) ||
      !text(row.branch) ||
      !row.branch.trim() ||
      (source.branch !== undefined && row.branch !== source.branch) ||
      row.history !== history ||
      typeof row.skip !== "boolean" ||
      (row.skip && collision !== "skip") ||
      !count(row.size_kib) ||
      typeof row.allow_readonly !== "boolean" ||
      (row.allow_readonly && !target.allow_readonly)
    )
      return false;
    if (row.name !== target.name) {
      const suffix = Number(row.name.slice(target.name.length + 1));
      if (
        collision !== "rename" ||
        !count(suffix) ||
        suffix < 2 ||
        suffix > 1000 ||
        row.name !== `${target.name}-${suffix}`
      )
        return false;
    }
    if (!row.skip) total += row.size_kib;
  }
  return (
    total === p.size_kib &&
    unique(p.items.filter((item) => !item.skip).map((r) => `${r.owner}/${r.name}`.toLowerCase()))
  );
}

function validJob(j: Job, user?: string) {
  const limits = j?.rate_limits;
  return (
    !!user &&
    uuid(j?.id) &&
    j.user_id === user &&
    ["github", "gitee"].includes(j.provider) &&
    text(j.created_at) &&
    text(j.updated_at) &&
    (j.cursor === null || typeof j.cursor === "string") &&
    (limits === undefined ||
      (j.state === "running" &&
        Array.isArray(limits) &&
        limits.length > 0 &&
        limits.length <= 4 &&
        limits.every(
          (l) =>
            uuid(l?.item_id) &&
            l.item_id !== j.id &&
            slot(l.retry_at) &&
            l.retry_at > 0 &&
            Object.keys(l).length === 2,
        ) &&
        unique(limits.map((l) => l.item_id)))) &&
    [j.imported, j.skipped, j.failed].every(count) &&
    j.imported + j.skipped + j.failed + (limits?.length ?? 0) <= 20 &&
    (active(j) || ["cancelled", "succeeded", "failed"].includes(j.state))
  );
}

// SSE snapshots carry no item states. An initially queued item may already be running.
function knownLimits(job: Job, items: Report["items"], source: "report" | "sse") {
  return (job.rate_limits ?? []).every((l) =>
    items.some(({ item }) => item.id === l.item_id && (source === "sse" || item.state === "running")),
  );
}

function validSummary(s: Summary) {
  return (
    text(s?.branch) &&
    [s.commits, s.refs, s.issues, s.pulls, s.comments].every(count) &&
    typeof s.history === "boolean" &&
    typeof s.lfs === "boolean" &&
    strings(s.missing) &&
    strings(s.unclaimed) &&
    Array.isArray(s.contributors) &&
    s.contributors.every(
      (c) => typeof c?.email === "string" && count(c.commits) && (c.user === null || text(c.user)),
    ) &&
    unique(s.contributors.map((c) => c.email))
  );
}

function validReport(r: Report, id: string, user?: string) {
  if (
    !validJob(r?.job, user) ||
    r.job.id !== id ||
    !strings(r.excluded) ||
    !Array.isArray(r.items) ||
    !r.items.length ||
    r.items.length > 20
  )
    return false;
  const job = r.job;
  const linked = new Set([id]);
  for (const row of r.items) {
    const item = row?.item;
    if (
      !uuid(item?.id) ||
      item.job_id !== id ||
      !namePart(item.target_name) ||
      !namePart(item.target_owner) ||
      !text(item.source_url) ||
      !item.source_url.startsWith(host(job.provider)) ||
      !(item.error === null || typeof item.error === "string") ||
      !["queued", "running", "cancelled", "skipped", "failed", "succeeded"].includes(item.state)
    )
      return false;
    const parts = item.source_url.slice(host(job.provider).length).split("/");
    if (parts.length !== 2 || !parts.every(namePart)) return false;
    if (item.state === "succeeded" ? !row.summary || !validSummary(row.summary) : row.summary !== null) return false;
    const retry = row.retry;
    if (retry !== undefined) {
      if (
        job.state !== "failed" ||
        item.state !== "failed" ||
        typeof retry?.history !== "boolean" ||
        !text(retry.remote_id) ||
        !retry.remote_id.trim()
      )
        return false;
      if (retry.job_id !== null) {
        if (!uuid(retry.job_id) || linked.has(retry.job_id)) return false;
        linked.add(retry.job_id);
      }
    }
  }
  if (
    !knownLimits(job, r.items, "report") ||
    r.items.some(({ item }) => linked.has(item.id)) ||
    !unique(r.items.map(({ item }) => item.id)) ||
    !unique(r.items.map(({ item }) => item.source_url))
  )
    return false;
  if (active(job)) return true;
  const inState = (state: string) => r.items.filter(({ item }) => item.state === state).length;
  return (
    !inState("queued") &&
    !inState("running") &&
    job.imported === inState("succeeded") &&
    job.failed === inState("failed") &&
    job.skipped === inState("skipped") &&
    (job.state === "cancelled" || (!inState("cancelled") && (job.state === "failed") === job.failed > 0))
  );
}

function sameFailure(report: Report, original: Recheck) {
  const row = report.items.find(({ item }) => item.id === original.item.id);
  return (
    report.job.provider === original.provider &&
    report.job.state === "failed" &&
    row?.item.state === "failed" &&
    row.item.source_url === original.item.source_url &&
    row.item.target_owner === original.item.target_owner &&
    row.item.target_name === original.item.target_name &&
    (!row.retry || (row.retry.history === original.retry.history && row.retry.remote_id === original.retry.remote_id))
  );
}

function ImportRetry({
  api,
  report,
  item,
  retry,
  busy,
  lock,
  recheck,
}: {
  api: Api;
  report: Report;
  item: Item;
  retry: Retry;
  busy: boolean;
  lock: (value: boolean) => void;
  recheck: (check: Recheck) => void;
}) {
  const { tr, term } = useLanguage();
  const [pat, setPat] = useState("");
  const [consent, setConsent] = useState(false);
  const [preview, setPreview] = useState<Preview>();
  const [error, setError] = useFeedback();
  const pending = useRef<AbortController | null>(null);
  const review = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => () => pending.current?.abort(), []);
  useEffect(() => {
    if (preview) review.current?.focus();
  }, [preview]);
  const { provider } = report.job;
  const { history, remote_id } = retry;
  const disabled = busy || !validPat(pat);
  function invalidate() {
    setPreview(undefined);
    setError("");
  }
  async function send(submit: boolean) {
    if (disabled || pending.current || submit !== !!preview) return;
    const controller = new AbortController();
    pending.current = controller;
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(75000)]);
    lock(true);
    setError("");
    const repositories = [
      { source: item.source_url, owner: item.target_owner, name: item.target_name, allow_readonly: consent },
    ];
    const body = JSON.stringify({
      access: { provider, pat },
      repositories,
      history,
      collision: "fail",
      retry_item: item.id,
      confirmation: preview?.confirmation,
    });
    const request: RequestInit = { method: "POST", body, signal, redirect: "error" };
    try {
      if (!preview) {
        const result = await api<Preview>(`${root}/preview`, request, 200);
        signal.throwIfAborted();
        const sources = [{ source: item.source_url, id: remote_id }];
        if (!validPreview(result, sources, repositories, history, "fail")) throw new MessageError("importPlanChanged");
        setPreview(result);
        return;
      }
      const ticket = await api<{ id: string; confirmation: string }>(root, request, 202);
      signal.throwIfAborted();
      if (
        !uuid(ticket?.id) ||
        ticket.confirmation !== preview.confirmation ||
        ticket.id === report.job.id ||
        report.items.some((row) => row.retry?.job_id === ticket.id || row.item.id === ticket.id)
      )
        throw new MessageError("importUnconfirmed");
      setPat("");
      setPreview(undefined);
      location.hash = `/imports/${ticket.id}`;
    } catch (e) {
      if (controller.signal.aborted) return;
      setPreview(undefined);
      const conflict = e instanceof ApiError && e.status === 409;
      if (conflict || (submit && !(e instanceof ApiError && [400, 413, 422, 507].includes(e.status)))) {
        // The original report is the only safe way to recover a lost ticket.
        setPat("");
        recheck({ item, retry, provider, conflict });
      } else setError(asError(e));
    } finally {
      pending.current = null;
      if (!controller.signal.aborted) lock(false);
    }
  }
  const planned = preview?.items[0];
  return (
    <div id={`retry-${item.id}`} data-import-retry={item.id} className="grid min-w-0 gap-3 [overflow-wrap:anywhere]">
      <label className="grid min-w-0 max-w-xl gap-2">
        {tr("retryImportPat", term(provider))}
        <input
          className="j-input min-h-11 min-w-0"
          type="password"
          autoComplete="off"
          maxLength={4096}
          disabled={busy}
          value={pat}
          onChange={(e) => {
            setPat(e.target.value);
            invalidate();
          }}
        />
      </label>
      <label className="flex min-h-11 items-center gap-3">
        <input
          type="checkbox"
          checked={consent}
          disabled={busy}
          onChange={(e) => {
            setConsent(e.target.checked);
            invalidate();
          }}
        />
        {tr("retryImportReadonly")}
      </label>
      {error && (
        <p role="alert" className="text-[var(--bad)]">
          {error}
        </p>
      )}
      {planned ? (
        <>
          <div ref={review} tabIndex={-1} role="status" className="grid min-w-0 gap-1 rounded-lg bg-[var(--card)] p-3">
            <b>{tr("confirmPreview")}</b>
            <p>
              {planned.source} → {planned.owner}/{planned.name}
            </p>
            <p>
              {planned.branch} · {size(planned.size_kib)} {tr("privateLabel")}{" "}
              {tr(history ? "discussionHistoryIncluded" : "gitOnly")}
              {planned.allow_readonly && ` · ${tr("readOnly")}`}
            </p>
            <p className="text-[var(--muted)]">{tr("oneTimeImportWorkflowsReviewsAndDeployments")}</p>
          </div>
          <button
            type="button"
            data-retry-submit={item.id}
            className="j-btn j-btn-primary w-fit"
            disabled={disabled}
            onClick={() => void send(true)}
          >
            {tr(busy ? "workingLabel" : "confirmImport")}
          </button>
        </>
      ) : (
        <button
          type="button"
          data-retry-preview={item.id}
          className="j-btn j-btn-primary w-fit"
          disabled={disabled}
          onClick={() => void send(false)}
        >
          {tr(busy ? "workingLabel" : "generatePreview")}
        </button>
      )}
    </div>
  );
}

type ImportProps = {
  api: Api;
  id?: string;
  user?: string;
  refresh: () => Promise<void>;
};

export function ImportPage(props: ImportProps) {
  return <Imports key={`${props.user}:${props.id}`} {...props} />;
}

// Only expire the displayed waits locally. The stream supplies replacement snapshots.
function useRateLimits(job?: Job) {
  const [tick, setTick] = useState(0);
  const now = Date.now();
  const limits = job?.rate_limits?.filter((l) => l.retry_at * 1000 > now) ?? [];
  const next = Math.min(...limits.map((l) => l.retry_at)) * 1000;
  useEffect(() => {
    if (!Number.isFinite(next)) return;
    const timer = window.setTimeout(() => setTick((n) => n + 1), Math.min(next - Date.now(), 2_147_483_647));
    return () => window.clearTimeout(timer);
  }, [next, tick]);
  return limits;
}

function WaitingCount({ job }: { job: Job }) {
  const { tr } = useLanguage();
  const n = useRateLimits(job).length;
  return n ? <span data-import-waiting={job.id}>{tr("importWaiting", n)}</span> : null;
}

function Imports({ api, id, user, refresh }: ImportProps) {
  const { tr, term, time, diagnostic, locale } = useLanguage();
  function progress(cursor: string) {
    const prefix = cursor.match(/^[^:]+: /)?.[0] ?? "";
    const stage = cursor.slice(prefix.length);
    const delay = stage.match(/^等待限流恢复，预计 (\d+) 秒$/);
    if (delay) {
      // A legacy cursor can outlive the structured wait it described.
      if (hideWaits || job?.state !== "running" || report?.job.rate_limits || sawLimits) return "";
      return prefix + tr("rateLimitDelay", delay[1]);
    }
    const history = stage.match(/^读取历史 (.+)$/);
    if (history) return prefix + tr("readingHistory", history[1]);
    return prefix + diagnostic(stage);
  }
  const steps = [
    tr("authorizeSource"),
    tr("selectRepositories"),
    tr("mapDestinations"),
    tr("confirmPreview"),
    tr("importProgress"),
    tr("importReport"),
  ];
  const states: Record<string, string> = {
    queued: tr("queued"),
    running: tr("importing"),
    cancelled: tr("cancelled"),
    succeeded: tr("succeeded"),
    failed: tr("importFailed"),
    skipped: tr("skipped"),
  };
  const permissions = { owner: tr("owner"), admin: tr("admin"), write: tr("write"), read: tr("readOnly") };
  const [step, setStep] = useState(id ? 4 : 0);
  const [provider, setProvider] = useState<ImportGrant["provider"]>(() =>
    new URLSearchParams(location.hash.split("?")[1]).get("provider") === "gitee" ? "gitee" : "github",
  );
  const [grant, setGrant] = useState<ImportGrant>();
  const [pat, setPat] = useState("");
  const [catalog, setCatalog] = useState<Catalog>();
  const [selected, select] = useState<Selection[]>([]);
  const [history, setHistory] = useState(true);
  const [collision, setCollision] = useState("skip");
  const [preview, setPreview] = useState<Preview>();
  const [stream, setStream] = useState<ReplayState>();
  const [live, setLive] = useState<Job>();
  const [sawLimits, setSawLimits] = useState(false);
  const [attempt, retry] = useState(0);
  const [uncertain, setUncertain] = useState(false);
  const [expanded, setExpanded] = useState<string>();
  const [check, setCheck] = useState<Recheck>();
  const pending = useRef<AbortController | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useFeedback();
  const access = grant ? { provider, grant: grant.id } : { provider, pat };
  function chooseGrant(next?: ImportGrant) {
    setGrant(next);
    setHistory(next?.history ?? true);
    setPat("");
    setError("");
  }
  const plan = { access, repositories: selected, history, collision };
  const validJobs = useCallback(
    (v: { items: Job[] }) =>
      Array.isArray(v?.items) &&
      v.items.every((j) => validJob(j, user)) &&
      unique(v.items.flatMap((j) => [j.id, ...(j.rate_limits ?? []).map((l) => l.item_id)])),
    [user],
  );
  const validate = useCallback(
    (v: Report) => !!id && validReport(v, id, user) && (!check || sameFailure(v, check)),
    [id, user, check],
  );
  const path = id && uuid(id) ? `${root}/${id}` : undefined;
  const list = useResource(api, id ? undefined : root, attempt, 15000, validJobs);
  const detail = useResource(api, path, attempt, 15000, validate);
  const report = detail.value;
  const unresolved = check && !report?.items.find(({ item }) => item.id === check.item.id)?.retry?.job_id;
  const jobs = list.value?.items ?? [];
  const problem = id && !path ? tr("couldNotLoadDataTryAgain") : list.error || detail.error;
  const reread = useCallback(() => {
    setLive(undefined);
    setStream(undefined);
    retry((n) => n + 1);
  }, []);
  useEffect(() => () => pending.current?.abort(), []);
  useEffect(() => {
    if (!grant || busy) return;
    const timer = window.setTimeout(
      () => {
        setGrant(undefined);
        setStep(0);
        setPreview(undefined);
        setError("authorizationWasCancelledOrExpiredTryAgain");
        reread();
      },
      Math.min(900000, Math.max(0, grant.expires * 1000 - Date.now())),
    );
    return () => window.clearTimeout(timer);
  }, [grant, busy, reread]);
  useEffect(() => {
    if (!report || !path) return;
    if (!active(report.job)) {
      setStep(5);
      if (!check) void refresh();
      return;
    }
    if (report.job.rate_limits) setSawLimits(true);
    // A terminal snapshot is a signal to fetch the committed item summaries.
    const stop = subscribe<Job & { sequence: number }>(
      path + "/events",
      0,
      (rows) => {
        const job = rows.at(-1)!;
        if (rows.some((j) => j.rate_limits)) setSawLimits(true);
        if (active(job)) setLive(job);
        else {
          stop();
          reread();
        }
      },
      setStream,
      undefined,
      (j) =>
        validJob(j, user) &&
        j.id === id &&
        knownLimits(j, report.items, "sse") &&
        j.provider === report.job.provider &&
        j.created_at === report.job.created_at,
    );
    return stop;
  }, [id, path, refresh, report, reread, user, check]);
  const job = live ?? report?.job;
  const hideWaits = stream === "stopped" || uncertain;
  const limits = useRateLimits(hideWaits ? undefined : job);
  function itemHeading(item: Item) {
    const wait = limits.find((l) => l.item_id === item.id);
    const date = wait && new Date(wait.retry_at * 1000);
    return (
      <>
        <b>
          {item.target_owner}/{item.target_name} · {states[wait ? "running" : item.state]}
        </b>
        <small>{item.source_url}</small>
        {wait && date && (
          <p role="status" data-import-rate-limit={item.id} className="text-[var(--warn)]">
            {tr("importRateLimit")}{" "}
            <time dateTime={date.toISOString()} data-retry-at={wait.retry_at}>
              {date.toLocaleString(locale)}
            </time>
          </p>
        )}
      </>
    );
  }
  async function advance() {
    if (disabled || pending.current) return;
    if (step === 4 && !confirm(tr("cancelUnpublishedImportsImportedRepositoriesWillBe"))) return;
    const controller = new AbortController();
    pending.current = controller;
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(step === 4 ? 15000 : 75000)]);
    setBusy(true);
    setError("");
    const post = async <T,>(suffix: string, body?: unknown, status = 200) => {
      const result = await api<T>(root + suffix, { method: "POST", body: JSON.stringify(body), signal }, status);
      signal.throwIfAborted();
      return result;
    };
    try {
      if (step === 0) {
        const c = await post<Catalog>("/discover", access);
        if (!validCatalog(c, provider)) throw new MessageError("couldNotLoadDataTryAgain");
        if (!c.owners.some(namePart)) throw new MessageError("importNoDestination");
        setCatalog(c);
        select([]);
      }
      if (step === 2) {
        const result = await post<Preview>("/preview", plan);
        if (!catalog || !validPreview(result, catalog.items, selected, history, collision))
          throw new MessageError("importPlanChanged");
        setPreview(result);
      }
      if (step === 3) {
        const ticket = await post<{ id: string; confirmation: string }>(
          "",
          { ...plan, confirmation: preview!.confirmation },
          202,
        );
        if (!uuid(ticket?.id) || ticket.confirmation !== preview!.confirmation || jobs.some((j) => j.id === ticket.id))
          throw new MessageError("importUnconfirmed");
        setPat("");
        location.hash = `/imports/${ticket.id}`;
        return;
      }
      if (step === 4) {
        await post(`/${id}/cancel`, undefined, 204);
        reread();
        return;
      }
      setStep(step + 1);
    } catch (e) {
      if (controller.signal.aborted) return;
      if (grant && e instanceof ApiError && e.status === 403) {
        setStep(0);
        setGrant(undefined);
        setPreview(undefined);
        setError("authorizationWasCancelledOrExpiredTryAgain");
        reread();
      } else if (step === 3 && e instanceof ApiError && e.status === 409) {
        setStep(2);
        setPreview(undefined);
        setError("importPlanChanged");
      } else if (step >= 3 && !(e instanceof ApiError && [400, 413, 422, 507].includes(e.status))) {
        setUncertain(true);
        setGrant(undefined);
        setError("importUnconfirmed");
        setPat("");
        if (!id) {
          setStep(0);
          setCatalog(undefined);
          setPreview(undefined);
          select([]);
        }
      } else setError(asError(e));
    } finally {
      pending.current = null;
      setBusy(false);
    }
  }
  const change = (s: Selection, patch: Partial<Selection>) =>
    select(selected.map((v) => (v === s ? { ...v, ...patch } : v)));
  const disabled =
    busy ||
    uncertain ||
    (!id && !list.value) ||
    (!step && !grant && !validPat(pat)) ||
    (step === 1 && !selected.length) ||
    (step === 2 && selected.some((s) => !s.name.trim() || !namePart(s.owner))) ||
    (step === 3 && !preview) ||
    (step === 4 && (!report || !active(report.job) || stream === "stopped"));
  return (
    <div className="grid min-w-0 gap-4 break-words text-sm">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h1 className="text-[25px] font-bold">{tr("importRepositories")}</h1>
        <a className="j-btn" href="#/repos">
          {tr("backToRepositories")}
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
        {step < 4 && <p className="hidden p-4 max-[700px]:block">{tr("continueSetupOnDesktopYouCanView")}</p>}
        {stream && stream !== "live" && (
          <p role="status" className="px-4 pt-3 text-[var(--warn)]">
            {tr(stream === "retrying" ? "streamRetrying" : "streamStopped")}
          </p>
        )}
        {error && (
          <p role="alert" className="p-4 text-[var(--bad)]">
            {error}
          </p>
        )}
        {check && unresolved && !expanded && (
          <p role="alert" className="p-4 text-[var(--bad)]">
            {check.item.target_owner}/{check.item.target_name} ·{" "}
            {tr(check.conflict ? "importPlanChanged" : "importUnconfirmed")}
          </p>
        )}
        {problem && (
          <p role="alert" className="p-4 text-[var(--bad)]">
            {problem}
          </p>
        )}
        {(problem || uncertain || stream === "stopped" || (unresolved && report && !expanded)) && (
          <button
            className="j-btn m-4"
            disabled={busy}
            onClick={() => {
              setUncertain(false);
              setError("");
              reread();
            }}
          >
            {tr("refresh")}
          </button>
        )}
        {!problem && !report && !list.value && (
          <p role="status" className="px-4 pt-3">
            {tr("loadingDetails")}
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
                    disabled={busy || uncertain}
                    onClick={() => {
                      setProvider(name === "Gitee" ? "gitee" : "github");
                      chooseGrant();
                    }}
                  >
                    {name}
                  </button>
                ))}
              </div>
              <ImportAccess
                key={`${provider}:${attempt}`}
                api={api}
                provider={provider}
                disabled={busy || uncertain}
                selected={grant}
                choose={chooseGrant}
                lock={setBusy}
              />
              {!grant && (
                <>
                  <label className="grid max-w-xl gap-2">
                    {tr("personalAccessTokenPat")}
                    <input
                      className="j-input"
                      type="password"
                      disabled={busy || uncertain}
                      maxLength={4096}
                      autoComplete="off"
                      placeholder={tr("grantReadAccessOnlyToTheSelected")}
                      value={pat}
                      onChange={(e) => setPat(e.target.value)}
                    />
                  </label>
                  <p className="max-w-2xl leading-6 text-[var(--muted)]">{tr("useATokenThatCanReadCode")}</p>
                </>
              )}
            </>
          )}
          {step === 1 && catalog && (
            <>
              {catalog.diagnostics.map((d) => (
                <p className="text-[var(--muted)]" key={d}>
                  {d.split("：").map(diagnostic).join(" · ")}
                </p>
              ))}
              {!catalog.items.length && <p>{tr("noRepositoriesAvailableCheckTheTokenPermissions")}</p>}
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
                              if (r.permission === "read" && !confirm(tr("confirmReadOnlyImport", r.owner, r.name)))
                                return;
                              select([
                                ...selected,
                                {
                                  source: r.source,
                                  owner: catalog.owners.includes(r.owner)
                                    ? r.owner
                                    : catalog.owners.includes(catalog.default_owner) && namePart(catalog.default_owner)
                                      ? catalog.default_owner
                                      : "",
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
                                r.private ? tr("private") : tr("public"),
                                r.fork && tr("fork"),
                                r.archived && tr("archived"),
                                r.imported && tr("imported"),
                                r.updated && time(r.updated),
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
                {tr("selectedLabel")} {selected.length} {tr("perRepositoryLimit")} {catalog.max_mib}{" "}
                {tr("mibLfsObjectsAreExcluded")}
              </p>
            </>
          )}
          {step === 2 && catalog && (
            <>
              {selected.map((s) => (
                <div
                  key={s.source}
                  className="grid min-w-0 grid-cols-[minmax(0,1.4fr)_minmax(0,1fr)_minmax(0,1fr)] items-center gap-3 max-[960px]:grid-cols-1"
                >
                  <span>{s.source}</span>
                  <select
                    aria-label={tr("destinationOwner")}
                    className="j-input min-w-0"
                    disabled={busy}
                    value={s.owner}
                    onChange={(e) => change(s, { owner: e.target.value })}
                  >
                    {!s.owner && (
                      <option value="" disabled>
                        {tr("destinationOwner")}
                      </option>
                    )}
                    {catalog.owners.filter(namePart).map((o) => (
                      <option key={o}>{o}</option>
                    ))}
                  </select>
                  <input
                    aria-label={tr("destinationRepository")}
                    className="j-input min-w-0"
                    disabled={busy}
                    maxLength={100}
                    value={s.name}
                    onChange={(e) => change(s, { name: e.target.value })}
                  />
                </div>
              ))}
              <label className="grid max-w-sm gap-2">
                {tr("nameConflicts")}
                <select
                  className="j-input"
                  disabled={busy}
                  value={collision}
                  onChange={(e) => setCollision(e.target.value)}
                >
                  <option value="skip">{tr("skipped")}</option>
                  <option value="rename">{tr("addNumericSuffix")}</option>
                  <option value="fail">{tr("stopAndNotify")}</option>
                </select>
              </label>
              <label>
                <input
                  type="checkbox"
                  disabled={busy || grant?.history === false}
                  checked={history}
                  onChange={(e) => setHistory(e.target.checked)}
                />{" "}
                {tr("includePullRequestsIssuesAndComments")}
              </label>
            </>
          )}
          {step === 3 && preview && (
            <>
              <p>
                {preview.items.length} {tr("repositoriesEstimatedSize")} {size(preview.size_kib)} {tr("privateLabel")}{" "}
                {history ? tr("discussionHistoryIncluded") : tr("gitOnly")}
              </p>
              {preview.items.map((s) => (
                <div className="rounded-lg bg-[var(--bg2)] p-3" key={s.source}>
                  {s.source} →{" "}
                  <b>
                    {s.owner}/{s.name}
                  </b>{" "}
                  · {s.skip ? tr("skipped") : `${s.branch} · ${size(s.size_kib)}`}
                </div>
              ))}
              <p className="text-[var(--muted)]">{tr("oneTimeImportWorkflowsReviewsAndDeployments")}</p>
            </>
          )}
          {report && job && (
            <>
              <p role="status">
                {term(job.provider)} · {states[job.state]} ·{" "}
                {(job.cursor && progress(job.cursor)) || tr("importCounts", job.imported, job.skipped, job.failed)}
              </p>
              {report.items.map(({ item, summary: s, retry }) => (
                <section
                  key={item.id}
                  className="grid min-w-0 gap-2 rounded-lg bg-[var(--bg2)] p-4 [overflow-wrap:anywhere]"
                >
                  {itemHeading(item)}
                  {item.error && <p className="text-[var(--bad)]">{diagnostic(item.error)}</p>}
                  {retry &&
                    (retry.job_id ? (
                      <a className="j-btn w-fit" data-retry-job={item.id} href={`#/imports/${retry.job_id}`}>
                        {tr("viewRetryImport")} →
                      </a>
                    ) : (
                      <>
                        <button
                          type="button"
                          data-retry-item={item.id}
                          aria-expanded={expanded === item.id}
                          aria-controls={expanded === item.id ? `retry-${item.id}` : undefined}
                          className="j-btn w-fit"
                          disabled={busy}
                          onClick={() => setExpanded(expanded === item.id ? undefined : item.id)}
                        >
                          {tr(expanded === item.id ? "close" : "retryImport")}
                        </button>
                        {expanded === item.id && (
                          <ImportRetry
                            api={api}
                            report={report}
                            item={item}
                            retry={retry}
                            busy={busy}
                            lock={setBusy}
                            recheck={(next) => {
                              setExpanded(undefined);
                              setCheck(next);
                              reread();
                            }}
                          />
                        )}
                      </>
                    ))}
                  {s && (
                    <>
                      <a className="text-[var(--brand)]" href={`#/r/${item.target_owner}~${item.target_name}`}>
                        {tr("viewRepository")}
                      </a>
                      <p>
                        {s.branch} · {s.refs} {tr("branchesAndTags")} {s.commits} {tr("commits")}{" "}
                        {s.history
                          ? tr("discussionCounts", s.pulls, s.issues, s.comments)
                          : tr("discussionHistoryExcluded")}
                      </p>
                      {s.lfs && <p className="text-[var(--warn)]">{tr("gitLfsDetectedOnlyPointersAreRetained")}</p>}
                      <b>{tr("contributorMappingDefaultBranch")}</b>
                      {s.contributors.map((c) => (
                        <div className="flex flex-wrap justify-between gap-1" key={c.email}>
                          <span className="min-w-0">
                            {c.email} · {c.commits} {tr("commitCountUnit")}
                          </span>
                          <span>{c.user ? `@${c.user}` : tr("unclaimed")}</span>
                        </div>
                      ))}
                      {!!s.unclaimed.length && (
                        <p>
                          {tr("unclaimedAuthors")}
                          {s.unclaimed.join(tr("listSeparator"))}
                        </p>
                      )}
                      {!!s.missing.length && (
                        <p>
                          {tr("notImported")}
                          {s.missing.map(diagnostic).join(tr("listSeparator"))}
                        </p>
                      )}
                    </>
                  )}
                </section>
              ))}
              {step === 5 && (
                <>
                  <p className="leading-6 text-[var(--muted)]">
                    {tr("excluded")}
                    {report.excluded.map(diagnostic).join(tr("listSeparator"))}
                  </p>
                  <a href="#/imports" className="j-btn w-fit">
                    {tr("backToImports")}
                  </a>
                </>
              )}
            </>
          )}
          {step < 5 && (step !== 4 || (report && active(report.job))) && (
            <div className="flex justify-end gap-2">
              {step > 0 && step < 4 && (
                <button
                  disabled={busy}
                  className="j-btn"
                  onClick={() => {
                    if (step === 1 && grant) chooseGrant();
                    setStep(step - 1);
                    setPreview(undefined);
                    setError("");
                  }}
                >
                  {tr("back")}
                </button>
              )}
              <button disabled={disabled} className="j-btn j-btn-primary" onClick={() => void advance()}>
                {busy
                  ? tr("workingLabel")
                  : [
                      tr("findRepositories"),
                      tr("next"),
                      tr("generatePreview"),
                      tr("confirmImport"),
                      tr("cancelImport"),
                    ][step]}
              </button>
            </div>
          )}
        </div>
      </div>
      {step === 0 && !!jobs.length && (
        <div className="j-card grid gap-3 p-[18px]">
          <h2 className="font-bold">{tr("myImports")}</h2>
          {jobs.map((job) => (
            <a
              key={job.id}
              className="flex flex-wrap justify-between gap-2 text-[var(--brand)]"
              href={`#/imports/${job.id}`}
            >
              <span>
                {term(job.provider)} · {time(job.created_at)} · {job.id.slice(-8)}
              </span>
              {job.rate_limits && <WaitingCount job={job} />}
              {states[job.state]} →
            </a>
          ))}
        </div>
      )}
    </div>
  );
}
