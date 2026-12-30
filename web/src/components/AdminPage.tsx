// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { Fragment, lazy, useEffect, useRef, useState } from "react";
import { ApiError, parseDate, useLanguage } from "../i18n";
import type { Api, DataState } from "./JewelApp";
import { PageBoundary } from "./PageBoundary";
import { CardHead, Empty } from "./RunShared";
import { type Bucket, type Report, type UsageCost, costTotal, tokens, usd, validMonth, validReport } from "./usageReport";
import { useResource } from "./useResource";

const OrganizationMembers = lazy(() => import("./OrganizationMembers"));
const GitTokens = lazy(() => import("./GitTokens"));
const OAuthAdmin = lazy(() => import("./OAuthPanel").then((m) => ({ default: m.OAuthAdmin })));
const MemberForm = lazy(() => import("./ServerAccess").then((m) => ({ default: m.MemberForm })));
const DataDisk = lazy(() => import("./ServerAccess").then((m) => ({ default: m.DataDisk })));
const WorkflowValues = lazy(() => import("./WorkflowValues"));

type Props = { data: DataState; api: Api; refresh: () => Promise<void> };
type Entry = {
  id: string;
  created_at: string;
  event: string;
  actor: string | null;
  username: string | null;
  resource_id: string | null;
};
type AuditPage = { items: Entry[]; next: string | null };
type Search = { q: string; cursors: string[] };

function Failure({ retry, forbidden }: { retry: () => void; forbidden: boolean }) {
  const { tr } = useLanguage();
  return (
    <div role="alert" className="flex flex-wrap items-center gap-3 p-5 text-sm text-[var(--bad)]">
      {tr(forbidden ? "superAdministratorAccessRequired" : "couldNotLoadDataTryAgain")}
      {!forbidden && (
        <button className="j-btn j-btn-sm" onClick={retry}>
          {tr("retry")}
        </button>
      )}
    </div>
  );
}

function Audit({ api }: { api: Api }) {
  const { tr, term, time, locale } = useLanguage();
  const heading = useRef<HTMLFormElement>(null);
  const [expanded, expand] = useState<string>();
  const [draft, edit] = useState("");
  const [query, go] = useState<Search>({ q: "", cursors: [] });
  const [result, set] = useState<{ query: Search; page?: AuditPage; forbidden?: boolean }>();
  useEffect(() => {
    expand(undefined);
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]);
    const body = JSON.stringify({ q: query.q, before: query.cursors.at(-1) });
    void api<AuditPage>("/api/v1/admin/audit/search", { method: "POST", body, signal })
      .then((page) => {
        if (!Array.isArray(page.items) || !(page.next === null || typeof page.next === "string")) throw new Error();
        if (!controller.signal.aborted) set({ query, page });
      })
      .catch((error) => {
        if (!controller.signal.aborted) set({ query, forbidden: error instanceof ApiError && error.status === 403 });
      });
    return () => controller.abort();
  }, [api, query]);
  const current = result?.query === query ? result : undefined;
  const page = current?.page;
  const next = page?.next;
  const { q, cursors } = query;
  const navigate = (cursors: string[]) => {
    go({ q, cursors });
    heading.current?.scrollIntoView({ block: "start" });
    heading.current?.focus({ preventScroll: true });
  };
  return (
    <section aria-label={tr("auditLog")} className="min-w-0 text-sm">
      <form
        ref={heading}
        tabIndex={-1}
        className="grid scroll-mt-32 grid-cols-[1fr_auto_auto] items-center gap-2 p-4 max-[620px]:grid-cols-2"
        onSubmit={(e) => {
          e.preventDefault();
          go({ q: draft.trim(), cursors: [] });
        }}
      >
        <input
          className="j-input min-w-0 max-[620px]:col-span-full"
          type="search"
          autoComplete="off"
          maxLength={128}
          value={draft}
          aria-label={tr("auditFilter")}
          placeholder={tr("auditFilter")}
          onChange={(e) => edit(e.target.value)}
        />
        <button className="j-btn j-btn-primary" type="submit">
          {tr("search")}
        </button>
        <button className="j-btn" type="button" onClick={() => go({ q, cursors: [] })}>
          {tr("refresh")}
        </button>
      </form>
      {!current ? (
        <p role="status" className="p-5 text-[var(--muted)]">
          {tr("loadingHistory")}
        </p>
      ) : !page ? (
        <Failure forbidden={!!current.forbidden} retry={() => go({ ...query })} />
      ) : (
        <>
          <div className="flex flex-wrap justify-between gap-2 px-4 pb-3 text-xs text-[var(--muted)]" role="status">
            <span>{tr("auditPage", cursors.length + 1, page.items.length)}</span>
            {q && (
              <bdi className="break-all">
                {tr("search")} · {q}
              </bdi>
            )}
          </div>
          {!page.items.length ? (
            <Empty title={tr(next ? "auditContinue" : "noData")} />
          ) : (
            <table className="w-full table-fixed text-left text-xs [overflow-wrap:anywhere] [&_td]:px-3 [&_th]:px-3 [&_th]:py-2 max-[620px]:[&_td]:px-2 max-[620px]:[&_th]:px-2">
              <thead className="bg-[var(--bg2)] text-[var(--muted)]">
                <tr>
                  <th className="w-[22%]">{tr("auditTime")}</th>
                  <th className="w-[26%]">{tr("auditActor")}</th>
                  <th>{tr("auditEvent")}</th>
                  <th className="w-[21%] max-[620px]:hidden">{tr("auditResource")}</th>
                </tr>
              </thead>
              <tbody>
                {page.items.map((entry) => (
                  <Fragment key={entry.id}>
                    <tr className="border-t border-[var(--line2)]">
                      <td>
                        <time className="font-mono" title={parseDate(entry.created_at).toLocaleString(locale)}>
                          {time(entry.created_at)}
                        </time>
                      </td>
                      <td>
                        <bdi>
                          {entry.username
                            ? `@${entry.username}`
                            : entry.actor?.length === 36
                              ? `…${entry.actor.slice(-6)}`
                              : term(entry.actor)}
                        </bdi>
                      </td>
                      <td>
                        <button
                          className="flex min-h-12 w-full items-center gap-1 py-2 text-left text-[var(--brand)]"
                          aria-expanded={expanded === entry.id}
                          onClick={() => expand(expanded === entry.id ? undefined : entry.id)}
                        >
                          <code className="min-w-0 rounded bg-[var(--brand-soft)] px-1 py-0.5">
                            {entry.event === "unclassified" ? tr("auditUnknown") : entry.event}
                          </code>
                          <span aria-hidden="true">{expanded === entry.id ? "▴" : "▾"}</span>
                        </button>
                      </td>
                      <td
                        className="font-mono text-[var(--muted)] max-[620px]:hidden"
                        title={entry.resource_id || undefined}
                      >
                        {entry.resource_id ? `…${entry.resource_id.slice(-8)}` : "—"}
                      </td>
                    </tr>
                    {expanded === entry.id && (
                      <tr className="bg-[var(--bg2)]">
                        <td colSpan={4} className="py-3 leading-6">
                          <div>
                            #{entry.id} · {parseDate(entry.created_at).toLocaleString(locale)}
                          </div>
                          {entry.actor && (
                            <div>
                              {tr("auditActor")} · <code className="select-all">{entry.actor}</code>
                            </div>
                          )}
                          {entry.resource_id && (
                            <div>
                              {tr("auditResource")} · <code className="select-all">{entry.resource_id}</code>
                            </div>
                          )}
                        </td>
                      </tr>
                    )}
                  </Fragment>
                ))}
              </tbody>
            </table>
          )}
          <div className="flex justify-between gap-2 border-t border-[var(--line2)] p-4">
            <button
              className="j-btn j-btn-sm"
              disabled={!cursors.length}
              onClick={() => navigate(cursors.slice(0, -1))}
            >
              {tr("inboxPrevious")}
            </button>
            <button className="j-btn j-btn-sm" disabled={!next} onClick={() => next && navigate([...cursors, next])}>
              {tr("inboxNext")}
            </button>
          </div>
        </>
      )}
    </section>
  );
}

function Usage({ api }: { api: Api }) {
  const { tr, locale } = useLanguage();
  const [version, setVersion] = useState(0);
  const [date, select] = useState<string>();
  const [month, setMonth] = useState("");
  const [draft, edit] = useState("");
  function changeWindow(next: string) {
    select(undefined);
    setMonth(next);
    edit(next);
    if (month === next) refresh();
  }
  const refresh = () => setVersion((v) => v + 1);
  const url = "/api/v1/admin/usage" + (month ? "?month=" + month : "");
  const { value, error, status } = useResource<Report>(api, url, version, 12000);
  const recent = month && (
    <button className="j-btn min-h-11 min-w-11" onClick={() => changeWindow("")}>
      {tr("usageRecent")}
    </button>
  );
  if (value === undefined && !error)
    return (
      <p role="status" className="p-4">
        {tr("loadingMetrics")}
      </p>
    );
  if (!value || !validReport(value, month))
    return (
      <>
        <Failure forbidden={status === 403} retry={refresh} />
        {status !== 403 && month && <div className="px-5 pb-5">{recent}</div>}
      </>
    );
  const last = value.days.length - 1;
  const selected = value.days.find((b) => b.label === date) ?? value.days[last];
  const empty = !value.days.some((b) => b.requests || tokens(b));
  const number = (n: number) => n.toLocaleString(locale);
  const peak = Math.max(1, ...value.days.map(tokens));
  const total = (key: "requests" | "input_tokens" | "output_tokens") =>
    number(value.days.reduce((sum, b) => sum + b[key], 0));
  const cost = costTotal(value.days);
  const summary = (c: UsageCost) => [
    c.settled_requests && tr("usageSettled", usd(c.settled_microcents), number(c.settled_requests)),
    c.reserved_requests && tr("usageReserved", usd(c.reserved_microcents), number(c.reserved_requests)),
    c.unpriced_requests && tr("usageUnpriced", number(c.unpriced_requests)),
  ].filter(Boolean).join(" · ");
  const detail = (b: Bucket) =>
    [b.label, tr("usageCalls", number(b.requests)) + tr("tokenUsage", number(b.input_tokens), number(b.output_tokens)),
      summary(b.cost)].filter(Boolean).join(" · ");
  const latest = value.as_of.slice(0, 7);
  const valid = validMonth(draft) && draft <= latest;
  return (
    <section aria-label={tr("adminUsage")} className="min-w-0 space-y-5 p-4 text-sm [overflow-wrap:anywhere]">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2 className="font-semibold">{month ? tr("usageMonthly", month) : tr("usageWindow")}</h2>
        <button className="j-btn min-h-11 min-w-11" onClick={refresh}>
          {tr("refresh")}
        </button>
      </div>
      <div className="flex flex-wrap items-end gap-2">
        <form className="flex min-w-0 flex-wrap items-end gap-2" onSubmit={(event) => {
          event.preventDefault();
          if (valid) changeWindow(draft);
        }}>
          <label className="grid min-w-0 gap-1 text-xs text-[var(--muted)]">
            {tr("usageMonth")}
            <input
              type="month"
              min="1970-01"
              max={latest}
              placeholder="YYYY-MM"
              className="j-input min-h-11 min-w-0 max-w-full tabular-nums max-[820px]:text-base"
              value={draft}
              onChange={(event) => edit(event.target.value)}
            />
          </label>
          <button type="submit" className="j-btn min-h-11 min-w-11" disabled={!valid}>{tr("usageShowMonth")}</button>
        </form>
        {recent}
      </div>
      <dl className="grid grid-cols-3 gap-3 [overflow-wrap:anywhere]">
        {(
          [
            ["usageRequests", "requests"],
            ["usageInput", "input_tokens"],
            ["usageOutput", "output_tokens"],
          ] as const
        ).map(([name, key]) => (
          <div key={key}>
            <dt className="text-xs text-[var(--muted)]">{tr(name)}</dt>
            <dd className="mt-1 text-lg font-bold tabular-nums">{total(key)}</dd>
          </div>
        ))}
      </dl>
      {empty ? (
        <p className="rounded-lg bg-[var(--bg2)] p-4 text-center text-[var(--muted)]" role="status">
          {tr(month ? "usageEmptyMonth" : "usageEmpty")}
        </p>
      ) : (
        <>
          <div className="space-y-2 rounded-xl bg-[var(--bg2)] p-4">
            <h3 className="font-semibold">{tr("usageCost")}</h3>
            <p data-usage-cost className="leading-6 tabular-nums">{summary(cost)}</p>
            <p className="text-xs leading-5 text-[var(--muted)]">{tr("usageCostHint")}</p>
          </div>
          <div>
            <div className="flex flex-wrap items-center justify-between gap-2">
              <h3 className="font-semibold">{tr("usageDaily")}</h3>
              <select
                aria-label={tr("usageDate")}
                className="j-input min-h-11 w-auto tabular-nums"
                value={selected.label}
                onChange={(e) => select(e.target.value)}
              >
                {value.days.map((b) => (
                  <option key={b.label} value={b.label}>
                    {b.label}
                  </option>
                ))}
              </select>
            </div>
            <div className="mt-2 flex h-24 items-stretch gap-0.5 border-b border-[var(--line)]">
              {value.days.map((b, i) => (
                <button
                  key={b.label}
                  className="flex min-w-0 flex-1 items-end justify-center"
                  aria-pressed={b === selected}
                  tabIndex={b === selected ? 0 : -1}
                  onKeyDown={(e) => {
                    const index = { ArrowLeft: i - 1, ArrowRight: i + 1, Home: 0, End: last }[e.key];
                    if (index === undefined) return;
                    e.preventDefault();
                    const target = e.currentTarget.parentElement?.children[Math.max(0, Math.min(last, index))];
                    if (target instanceof HTMLButtonElement) target.focus();
                  }}
                  aria-label={detail(b)}
                  title={detail(b)}
                  onFocus={() => select(b.label)}
                  onClick={() => select(b.label)}
                >
                  <span
                    className={`w-full rounded-t ${b === selected ? "bg-[var(--brand)]" : tokens(b) ? "bg-[var(--brand)] opacity-50" : "bg-[var(--line)]"}`}
                    style={{ height: tokens(b) ? `max(3px, ${(100 * tokens(b)) / peak}%)` : "2px" }}
                  />
                </button>
              ))}
            </div>
            <div className="mt-1 flex justify-between text-xs text-[var(--muted)]" aria-hidden="true">
              <span>{value.days[0].label}</span>
              <span>{value.days[last].label}</span>
            </div>
            <p className="mt-2 text-xs tabular-nums text-[var(--muted)]" role="status">
              {detail(selected)}
            </p>
          </div>
          <div className="grid grid-cols-2 gap-5 max-[720px]:grid-cols-1">
            {(["repositories", "models"] as const).map((key) => (
              <div key={key} className="min-w-0">
                <h3 className="mb-2 font-semibold">{tr(key)}</h3>
                {!value[key].length && <p className="text-[var(--muted)]">{tr("noData")}</p>}
                {value[key].map((b, i) => (
                  <div key={i} className="mb-3">
                    <div className="flex flex-wrap justify-between gap-1 text-xs">
                      <bdi className="break-all">{b.label}</bdi>
                      <span className="font-mono">{number(tokens(b))}</span>
                    </div>
                    <p className="mt-1 text-xs leading-5 text-[var(--muted)]">{summary(b.cost)}</p>
                    <div className="mt-1 h-1 rounded bg-[var(--line2)]">
                      <div
                        className="h-full rounded bg-[var(--brand)]"
                        style={{ width: `${(100 * tokens(b)) / Math.max(1, tokens(value[key][0]))}%` }}
                      />
                    </div>
                  </div>
                ))}
              </div>
            ))}
          </div>
        </>
      )}
      <p className="text-xs leading-5 text-[var(--muted)]">{tr("usageScope")}</p>
    </section>
  );
}

function Accounts({ data, api, refresh }: Props) {
  const { tr, term } = useLanguage();
  const manage = !!data.identity?.is_superadmin;
  return (
    <div className="space-y-4 p-4">
      {manage && (
        <PageBoundary inline>
          <MemberForm api={api} refresh={refresh} />
        </PageBoundary>
      )}
      <div className="j-card">
        <CardHead title={`${tr("users")} · ${data.users.length}`} />
        <div className="px-4 text-sm">
          {data.users.map((user) => (
            <div className="flex items-center gap-3 border-b border-[var(--line2)] py-3 last:border-0" key={user.id}>
              <span className="grid h-8 w-8 shrink-0 place-items-center rounded-full bg-[var(--brand-soft)] text-[var(--brand)]">
                {Array.from(user.username)[0]?.toUpperCase()}
              </span>
              <div className="min-w-0 break-all">
                <b>{user.display_name || user.username}</b>
                <div className="text-xs text-[var(--muted)]">
                  @{user.username} · {term(user.kind)}
                </div>
              </div>
            </div>
          ))}
          {!data.users.length && <Empty title={tr("noUsers")} />}
        </div>
      </div>
      <PageBoundary inline>
        <OrganizationMembers api={api} organizations={data.organizations} refresh={refresh} manage={manage} />
      </PageBoundary>
      {manage && (
        <PageBoundary inline>
          <GitTokens api={api} repositories={data.repositories} identity={{ refresh }} />
        </PageBoundary>
      )}
      {manage && (
        <PageBoundary inline>
          <OAuthAdmin api={api} />
        </PageBoundary>
      )}
    </div>
  );
}

const tabs = [
  ["/admin", "auditLog"],
  ["/admin/users", "adminUsers"],
  ["/admin/usage", "adminUsage"],
] as const;
export default function AdminPage({ path, ...props }: Props & { path: string }) {
  const { tr } = useLanguage();
  const { api, data } = props;
  if (!data.identity?.is_superadmin) return <Accounts {...props} />;
  return (
    <div className="grid grid-cols-[minmax(0,7fr)_minmax(0,5fr)] items-start gap-4 max-[1100px]:grid-cols-1">
      <div className="j-card min-w-0">
        <nav
          aria-label={tr("admin")}
          className="flex flex-wrap gap-x-4 border-b border-[var(--line2)] px-4 text-sm font-semibold max-[620px]:gap-x-3 max-[620px]:text-xs"
        >
          {tabs.map(([href, name]) => (
            <a
              key={href}
              href={`#${href}`}
              aria-current={path === href ? "page" : undefined}
              className={`border-b-2 py-3 hover:text-[var(--brand)] ${path === href ? "border-[var(--brand)] text-[var(--brand)]" : "border-transparent text-[var(--muted)]"}`}
            >
              {tr(name)}
            </a>
          ))}
        </nav>
        <PageBoundary inline>
          {path === "/admin" ? (
            <Audit api={api} />
          ) : path === "/admin/usage" ? (
            <Usage api={api} />
          ) : (
            <Accounts {...props} />
          )}
        </PageBoundary>
      </div>
      <div className="min-w-0">
        <PageBoundary inline>
          <DataDisk api={api} />
        </PageBoundary>
        <PageBoundary inline>
          <WorkflowValues api={api} repositories={data.repositories} organizations={data.organizations} />
        </PageBoundary>
      </div>
    </div>
  );
}
