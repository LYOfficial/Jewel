// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useRef, useState } from "react";
import { useLanguage } from "../i18n";
import { Icon } from "./Icon";
import { validDeployments } from "./dashboardRead";
import type { Api, DataState, Deployment, Server } from "./JewelApp";
import { Chip, Empty, PageHead, shortId } from "./RunShared";

type DeploymentWindow = { before?: string; after?: string };
type DeploymentPage = {
  items: Deployment[];
  counts: DataState["deploymentCounts"];
  older: boolean;
  newer: boolean;
  missing: boolean;
};

export default function DeploymentHistory({ servers, api }: { servers: Server[]; api: Api }) {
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
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]);
    void api<DeploymentPage>(`/api/v1/deployments?${params}`, { signal }, 200)
      .then((page) => {
        signal.throwIfAborted();
        const cursor = query.before ?? query.after;
        if (
          !validDeployments(page.items, page.counts, 25) ||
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
                      className="border-t border-[var(--line2)] hover:bg-[var(--bg2)] max-[821px]:relative max-[821px]:grid max-[821px]:grid-cols-[1fr_auto] max-[821px]:items-center max-[821px]:gap-2 max-[821px]:p-4"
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
                          className="text-[var(--brand)] hover:underline max-[821px]:after:absolute max-[821px]:after:inset-0"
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
