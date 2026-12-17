// SPDX-License-Identifier: GPL-3.0-or-later
import { asError, useFeedback, useLanguage } from "../i18n";
import { type Origin, attribution } from "./attribution";
import { useCallback, useEffect, useState } from "react";
import { subscribe, type ReplayState } from "./replay";
import type { Api, PullRequest } from "./JewelApp";
import { useResource } from "./useResource";
import { unique, uuid } from "./workflowTriggers";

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
const size = (k: number) => (k >= 1024 ? `${(k / 1024).toFixed(1)} MiB` : `${k} KiB`);
const active = (j: Job) => ["queued", "running"].includes(j.state);

export function ImportPage({ api, id, refresh }: { api: Api; id?: string; refresh: () => Promise<void> }) {
  const { tr, term, time, diagnostic } = useLanguage();
  function progress(cursor: string) {
    const prefix = cursor.match(/^[^:]+: /)?.[0] ?? "";
    const stage = cursor.slice(prefix.length);
    const delay = stage.match(/^等待限流恢复，预计 (\d+) 秒$/);
    if (delay) return prefix + tr("rateLimitDelay", delay[1]);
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
  const [provider, setProvider] = useState("github");
  const [pat, setPat] = useState("");
  const [catalog, setCatalog] = useState<Catalog>();
  const [selected, select] = useState<Selection[]>([]);
  const [history, setHistory] = useState(true);
  const [collision, setCollision] = useState("skip");
  const [preview, setPreview] = useState<Preview>();
  const [report, setReport] = useState<Report>();
  const [stream, setStream] = useState<ReplayState>();
  const [jobs, setJobs] = useState<Job[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useFeedback();
  const access = { provider, pat };
  const plan = { access, repositories: selected, history, collision };
  useEffect(() => {
    let ignore = false;
    let stop: (() => void) | undefined;
    if (!id) {
      void api<{ items: Job[] }>(root)
        .then((r) => setJobs(r.items))
        .catch((e) => setError(asError(e)));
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
        // Import progress is a snapshot stream numbered from one.
        stop = subscribe<Job & { sequence: number }>(
          path + "/events",
          0,
          (rows) => {
            const job = rows.at(-1)!;
            setReport((old) => (old ? { ...old, job } : old));
            if (!active(job)) {
              stop?.();
              void load();
            }
          },
          setStream,
        );
      } catch (e) {
        if (!ignore) setError(asError(e));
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
        if (confirm(tr("cancelUnpublishedImportsImportedRepositoriesWillBe"))) await post(`/${id}/cancel`, {});
        return;
      }
      setStep(step + 1);
    } catch (e) {
      setError(asError(e));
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
                {tr("personalAccessTokenPat")}
                <input
                  className="j-input"
                  type="password"
                  autoComplete="off"
                  placeholder={tr("grantReadAccessOnlyToTheSelected")}
                  value={pat}
                  onChange={(e) => setPat(e.target.value)}
                />
              </label>
              <p className="max-w-2xl leading-6 text-[var(--muted)]">{tr("useATokenThatCanReadCode")}</p>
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
                <div key={s.source} className="grid grid-cols-[1.4fr_1fr_1fr] items-center gap-3">
                  <span>{s.source}</span>
                  <select
                    aria-label={tr("destinationOwner")}
                    className="j-input"
                    value={s.owner}
                    onChange={(e) => change(s, { owner: e.target.value })}
                  >
                    {catalog.owners.map((o) => (
                      <option key={o}>{o}</option>
                    ))}
                  </select>
                  <input
                    aria-label={tr("destinationRepository")}
                    className="j-input"
                    value={s.name}
                    onChange={(e) => change(s, { name: e.target.value })}
                  />
                </div>
              ))}
              <label className="grid max-w-sm gap-2">
                {tr("nameConflicts")}
                <select className="j-input" value={collision} onChange={(e) => setCollision(e.target.value)}>
                  <option value="skip">{tr("skipped")}</option>
                  <option value="rename">{tr("addNumericSuffix")}</option>
                  <option value="fail">{tr("stopAndNotify")}</option>
                </select>
              </label>
              <label>
                <input type="checkbox" checked={history} onChange={(e) => setHistory(e.target.checked)} />{" "}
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
                  · {s.skip ? tr("skipped") : s.branch}
                </div>
              ))}
              <p className="text-[var(--muted)]">{tr("oneTimeImportWorkflowsReviewsAndDeployments")}</p>
            </>
          )}
          {report && (
            <>
              <p>
                {term(report.job.provider)} · {states[report.job.state]} ·{" "}
                {report.job.cursor
                  ? progress(report.job.cursor)
                  : tr("importCounts", report.job.imported, report.job.skipped, report.job.failed)}
              </p>
              {report.items.map(({ item, summary: s }) => (
                <section key={item.id} className="grid min-w-0 gap-2 rounded-lg bg-[var(--bg2)] p-4">
                  <b>
                    {item.target_owner}/{item.target_name} · {states[item.state]}
                  </b>
                  <small>{item.source_url}</small>
                  {item.error && <p className="text-[var(--bad)]">{diagnostic(item.error)}</p>}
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
                {term(job.provider)} · {time(job.created_at)}
              </span>
              {states[job.state]} →
            </a>
          ))}
        </div>
      )}
    </div>
  );
}
