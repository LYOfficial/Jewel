// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useRef, useState } from "react";
import { useLanguage } from "../i18n";
import { Icon } from "./Icon";
import { validDeployments } from "./dashboardRead";
import type { Api, DataState, Deployment, Server } from "./JewelApp";
import { Chip, Empty, Field, PageHead, shortId } from "./RunShared";

const outcomes = ["failed", "rolled_back", "succeeded"];
const emptyFilters = { outcome: "", prefix: "" };
type DeploymentFilters = typeof emptyFilters;
type DeploymentWindow = { before?: string; after?: string };
type DeploymentQuery = DeploymentWindow & { filters: DeploymentFilters };
type DeploymentPage = {
  items: Deployment[];
  counts: DataState["deploymentCounts"];
  older: boolean;
  newer: boolean;
  missing: boolean;
};

function foldAscii(value: string) {
  return value.replace(/[A-Z]/g, (c) => c.toLowerCase());
}

function matchesFilters(page: DeploymentPage, { outcome, prefix }: DeploymentFilters) {
  const { total, finished, succeeded } = page.counts;
  if (outcome && (finished !== total || succeeded !== (outcome === "succeeded" ? total : 0))) return false;
  const successes = page.items.filter((item) => item.state === "succeeded").length;
  const completed = page.items.filter((item) => outcomes.includes(item.state)).length;
  if (
    successes > succeeded ||
    completed - successes > finished - succeeded ||
    page.items.length - completed > total - finished
  )
    return false;
  const start = foldAscii(prefix);
  return page.items.every(
    (item) =>
      (!outcome || item.state === outcome) &&
      (!start ||
        [item.id, item.run_id, item.revision, item.rollback_revision].some(
          (value) => value && foldAscii(value.slice(0, start.length)) === start,
        )),
  );
}

export default function DeploymentHistory({ servers, api }: { servers: Server[]; api: Api }) {
  const { tr, term, time } = useLanguage();
  const heading = useRef<HTMLHeadingElement>(null);
  const [draft, setDraft] = useState(emptyFilters);
  const prefix = draft.prefix.trim();
  const invalid =
    prefix.length > 128 || /[\p{Cc}\p{Cs}]/u.test(prefix) || new TextEncoder().encode(prefix).length > 128;
  const [query, go] = useState<DeploymentQuery>({ filters: emptyFilters });
  const { filters } = query;
  const [result, setResult] = useState<{ query: DeploymentQuery; page?: DeploymentPage }>();
  const waiting = query !== result?.query;
  const page = waiting ? undefined : result?.page;
  function turn(window: DeploymentWindow) {
    heading.current?.focus({ preventScroll: true });
    heading.current?.scrollIntoView({ block: "start" });
    go({ filters, ...window });
  }
  useEffect(() => {
    const controller = new AbortController();
    const { outcome, prefix } = query.filters;
    const params = new URLSearchParams({ limit: "25" });
    if (outcome) params.set("outcome", outcome);
    if (prefix) params.set("prefix", prefix);
    if (query.before) params.set("before", query.before);
    if (query.after) params.set("after", query.after);
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]);
    void api<DeploymentPage>(`/api/v1/deployments?${params}`, { signal }, 200)
      .then((page) => {
        signal.throwIfAborted();
        const cursor = query.before ?? query.after;
        if (
          !validDeployments(page.items, page.counts, 25) ||
          !matchesFilters(page, query.filters) ||
          ![page.older, page.newer, page.missing].every((flag) => typeof flag === "boolean") ||
          (!cursor && page.missing) ||
          (!cursor || page.missing
            ? page.newer ||
              page.older !== page.counts.total > 25 ||
              page.items.length !== Math.min(25, page.counts.total)
            : !(query.before ? page.newer : page.older) ||
              page.items.length >= page.counts.total ||
              (page.older && page.newer && page.items.length !== 25)) ||
          page.items.some((item) => item.id === cursor)
        )
          throw new Error();
        if (!controller.signal.aborted) setResult({ query, page });
      })
      .catch(() => {
        if (!controller.signal.aborted) setResult({ query });
      });
    return () => controller.abort();
  }, [api, query]);
  const names = new Map(servers.map((server) => [server.id, server.name]));
  return (
    <>
      <PageHead
        title={tr("deploymentsLabel")}
        description={tr("viewDeploymentTargetsHealthChecksAndRollbacks")}
        action={
          <button className="j-btn min-h-11" disabled={waiting} onClick={() => go({ filters })}>
            <Icon name="rotate" size={15} />
            {tr(page?.newer ? "latestJobs" : "refresh")}
          </button>
        }
      />
      <form
        role="search"
        aria-label={tr("deploymentHistory")}
        className="mb-4 grid items-end gap-3 min-[760px]:grid-cols-[auto_minmax(0,1fr)_auto]"
        onSubmit={(event) => {
          event.preventDefault();
          if (invalid) return;
          const filters = { ...draft, prefix };
          setDraft(filters);
          go({ filters });
        }}
      >
        <Field label={tr("statusLabel")}>
          <select
            data-deploy-outcome
            className="j-input min-h-11 text-sm max-[820px]:text-base"
            value={draft.outcome}
            onChange={(e) => setDraft({ ...draft, outcome: e.target.value })}
          >
            <option value="">{tr("all")}</option>
            {outcomes.map((value) => (
              <option key={value} value={value}>
                {term(value)}
              </option>
            ))}
          </select>
        </Field>
        <Field label={tr("deployPrefix")}>
          <input
            data-deploy-prefix
            type="search"
            className="j-input min-h-11 min-w-0 text-sm max-[820px]:text-base"
            autoComplete="off"
            autoCapitalize="none"
            autoCorrect="off"
            spellCheck={false}
            aria-invalid={invalid}
            aria-describedby={invalid ? "deploy-prefix-error" : undefined}
            value={draft.prefix}
            onChange={(e) => setDraft({ ...draft, prefix: e.target.value })}
          />
        </Field>
        <div className="flex gap-2">
          <button
            data-deploy-search
            type="submit"
            className="j-btn j-btn-primary min-h-11 min-w-11 flex-1"
            disabled={invalid}
          >
            {tr("search")}
          </button>
          <button
            data-deploy-clear
            type="button"
            className="j-btn min-h-11 min-w-11 flex-1"
            onClick={() => {
              setDraft(emptyFilters);
              go({ filters: emptyFilters });
            }}
          >
            {tr("clear")}
          </button>
        </div>
        {invalid && (
          <p id="deploy-prefix-error" role="alert" className="col-span-full text-sm text-[var(--bad)]">
            {tr("deployPrefixInvalid")}
          </p>
        )}
      </form>
      <div className="j-card overflow-hidden" aria-busy={waiting}>
        <div className="j-card-head" aria-live="polite">
          <div className="min-w-0">
            <h2 ref={heading} tabIndex={-1} className="scroll-mt-24 text-sm font-semibold">
              {tr("deploymentHistory")}
            </h2>
            <p className="text-xs text-[var(--muted)]">
              {filters.outcome ? term(filters.outcome) : tr("all")}
              {filters.prefix && (
                <>
                  {" · "}
                  <bdi className="break-all font-mono whitespace-pre-wrap">{filters.prefix}</bdi>
                </>
              )}
            </p>
          </div>
          {page && (
            <span className="shrink-0 text-xs text-[var(--muted)]">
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
              <button className="j-btn min-h-11 min-w-11" onClick={() => go({ ...query })}>
                {tr("retry")}
              </button>
            }
          />
        ) : page.items.length ? (
          <div className="overflow-auto">
            <table className="w-full border-collapse text-sm max-[821px]:block">
              <thead className="max-[821px]:sr-only">
                <tr className="text-left text-xs text-[var(--faint)]">
                  <th className="px-4 py-2.5">{tr("deploymentTarget")}</th>
                  <th className="px-4 py-2.5">{tr("statusLabel")}</th>
                  <th className="px-4 py-2.5">{tr("revision")}</th>
                  <th className="px-4 py-2.5">{tr("health")}</th>
                  <th className="px-4 py-2.5">{tr("updatedLabel")}</th>
                </tr>
              </thead>
              <tbody className="max-[821px]:block">
                {page.items.map((item) => {
                  const target = names.get(item.server_id) ?? shortId(item.server_id);
                  return (
                    <tr
                      key={item.id}
                      className="border-t border-[var(--line2)] hover:bg-[var(--bg2)] max-[821px]:relative max-[821px]:grid max-[821px]:grid-cols-[minmax(0,1fr)_auto] max-[821px]:items-center max-[821px]:gap-2 max-[821px]:p-4"
                    >
                      <td className="min-w-0 min-[821px]:px-4 min-[821px]:py-3">
                        <bdi className="block truncate font-semibold min-[821px]:max-w-48" title={target}>
                          {target}
                        </bdi>
                        {item.run_id && (
                          <div className="font-mono text-xs text-[var(--muted)]">
                            {tr("runIdPrefix")}
                            {shortId(item.run_id)}
                          </div>
                        )}
                      </td>
                      <td className="max-[821px]:text-right min-[821px]:px-4">
                        <Chip value={item.state} />
                      </td>
                      <td className="font-mono text-xs min-[821px]:px-4">
                        <a
                          className="text-[var(--brand)] hover:underline max-[821px]:flex max-[821px]:min-h-11 max-[821px]:items-center max-[821px]:break-all max-[821px]:after:absolute max-[821px]:after:inset-0"
                          href={`#/deploys/${encodeURIComponent(item.id)}`}
                        >
                          <span className="sr-only">{target} · </span>
                          {item.revision.slice(0, 12)}
                        </a>
                      </td>
                      <td className="max-[821px]:text-right min-[821px]:px-4">
                        <Chip value={item.health} />
                      </td>
                      <td className="text-xs text-[var(--muted)] max-[821px]:col-span-2 min-[821px]:px-4">
                        <time>{time(item.updated_at)}</time>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        ) : filters.outcome || filters.prefix ? (
          <Empty title={tr("noMatches")} />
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
              onClick={() => turn(page.items.length ? { after: page.items[0].id } : {})}
            >
              {tr("inboxPrevious")}
            </button>
            <button
              className="j-btn min-h-11"
              disabled={!page.older}
              onClick={() => turn(page.items.length ? { before: page.items.at(-1)!.id } : {})}
            >
              {tr("inboxNext")}
            </button>
          </nav>
        )}
      </div>
    </>
  );
}
