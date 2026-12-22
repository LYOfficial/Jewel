// SPDX-License-Identifier: GPL-3.0-or-later
import { useLayoutEffect, useState } from "react";
import { ApiError, MessageError, parseDate, useLanguage } from "../i18n";
import type { Api } from "./JewelApp";
import { sessionToken } from "./session";

export type Stats = {
  cpu: number | null;
  memory: number | null;
  limit: number | null;
  rx: number;
  tx: number;
  read: number;
  write: number;
};
type Sample = { sampled_at: string; stats: Stats };
type History = { server_id: string; container_id: string; items: Sample[] };
type Failure = "couldNotLoadDataTryAgain" | "inboxExpired" | "offline";
type Props = {
  api: Api;
  serverId: string;
  containerId: string;
  bytes: (value: number | null) => string;
};

function validTime(value: string) {
  if (typeof value !== "string" || !/^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d$/.test(value)) return false;
  const date = parseDate(value);
  return Number.isFinite(date.getTime()) && date.toISOString().slice(0, 19) === value.replace(" ", "T");
}

function count(value: number) {
  return Number.isSafeInteger(value) && value >= 0;
}

function validStats(stats: Stats) {
  return (
    stats != null &&
    Object.keys(stats).length === 7 &&
    (stats.cpu === null || (Number.isFinite(stats.cpu) && stats.cpu >= 0)) &&
    (stats.memory === null || count(stats.memory)) &&
    (stats.limit === null || count(stats.limit)) &&
    [stats.rx, stats.tx, stats.read, stats.write].every(count)
  );
}

function matches(data: History, serverId: string, containerId: string) {
  return (
    data?.server_id === serverId &&
    data.container_id === containerId &&
    Object.keys(data).length === 3 &&
    Array.isArray(data.items) &&
    data.items.length <= 24 &&
    data.items.every(
      (item, i, items) =>
        validTime(item?.sampled_at) &&
        Object.keys(item).length === 2 &&
        (i === 0 || items[i - 1].sampled_at >= item.sampled_at) &&
        validStats(item.stats),
    )
  );
}

export function ContainerHistory({ api, serverId, containerId, bytes }: Props) {
  const { tr } = useLanguage();
  const [refresh, setRefresh] = useState(0);
  const [result, setResult] = useState<Sample[] | Failure>();

  useLayoutEffect(() => {
    setResult(undefined);
    if (!serverId || typeof containerId !== "string" || !/^[a-f0-9]{64}$/.test(containerId)) {
      setResult("couldNotLoadDataTryAgain");
      return;
    }
    const controller = new AbortController();
    function invalidate(reason: Failure) {
      controller.abort();
      setResult(reason);
    }
    const offline = () => invalidate("offline");
    const leave = () => invalidate("couldNotLoadDataTryAgain");
    const changed = (event: StorageEvent) => {
      if (event.key === "jewel_token" || event.key === null) invalidate("inboxExpired");
    };
    function recheck() {
      try {
        if (!sessionToken()) invalidate("inboxExpired");
        else if (!navigator.onLine) offline();
      } catch {
        invalidate("inboxExpired");
      }
    }
    async function read() {
      recheck();
      if (controller.signal.aborted) return;
      try {
        const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]);
        const data = await api<History>(
          `/api/v1/servers/${encodeURIComponent(serverId)}/containers/${containerId}/stats-history`,
          { method: "GET", signal, cache: "no-store", redirect: "error" },
          200,
        );
        signal.throwIfAborted();
        recheck();
        if (controller.signal.aborted) return;
        setResult(matches(data, serverId, containerId) ? data.items : "couldNotLoadDataTryAgain");
      } catch (error) {
        if (controller.signal.aborted) return;
        const denied =
          (error instanceof MessageError && error.key === "sessionChanged") ||
          (error instanceof ApiError && [401, 403, 404].includes(error.status));
        setResult(denied ? "inboxExpired" : "couldNotLoadDataTryAgain");
      }
    }
    window.addEventListener("storage", changed);
    window.addEventListener("offline", offline);
    window.addEventListener("pagehide", leave);
    window.addEventListener("focus", recheck);
    document.addEventListener("visibilitychange", recheck);
    void read();
    return () => {
      controller.abort();
      window.removeEventListener("storage", changed);
      window.removeEventListener("offline", offline);
      window.removeEventListener("pagehide", leave);
      window.removeEventListener("focus", recheck);
      document.removeEventListener("visibilitychange", recheck);
    };
  }, [api, serverId, containerId, refresh]);

  function pair(first: number | null, second: number | null) {
    return (
      <dd className="font-semibold">
        {bytes(first)} / {bytes(second)}
        {((first ?? 0) >= 1024 || (second ?? 0) >= 1024) && (
          <span className="j-muted block text-xs font-normal">
            {first == null ? "—" : `${first} B`} / {second == null ? "—" : `${second} B`}
          </span>
        )}
      </dd>
    );
  }

  return (
    <section data-container-history aria-label={tr("containerHistory")} className="min-w-0 space-y-3 wrap-anywhere">
      <div className="flex items-start gap-3">
        <p className="j-muted min-w-0 flex-1 text-xs leading-5">{tr("containerHistoryScope")}</p>
        <button
          type="button"
          className="j-btn j-btn-sm min-h-11 min-w-11 shrink-0"
          data-container-history-refresh
          onClick={() => setRefresh((n) => n + 1)}
        >
          {tr("refresh")}
        </button>
      </div>
      {typeof result === "string" ? (
        <p role="alert" className="text-[var(--bad)]">
          {tr(result)}
        </p>
      ) : !result?.length ? (
        <p role="status">{tr(result ? "containerHistoryEmpty" : "loadingHistory")}</p>
      ) : (
        <ol className="space-y-2 tabular-nums">
          {result.map(({ sampled_at, stats }, index) => (
            <li data-container-sample key={index} className="space-y-2 rounded-lg bg-[var(--bg2)] p-3">
              <time className="font-mono text-xs font-semibold" dateTime={sampled_at.replace(" ", "T") + "Z"}>
                {sampled_at} UTC
              </time>
              <dl className="grid grid-cols-1 gap-2 sm:grid-cols-2 [&_dt]:text-xs [&_dt]:text-[var(--muted)]">
                <div>
                  <dt>CPU</dt>
                  <dd className="font-semibold">{stats.cpu === null ? "—" : `${stats.cpu.toFixed(2)}%`}</dd>
                </div>
                <div>
                  <dt>{tr("memoryAndLimit")}</dt>
                  {pair(stats.memory, stats.limit)}
                </div>
                <div>
                  <dt>{tr("networkIO")}</dt>
                  {pair(stats.rx, stats.tx)}
                </div>
                <div>
                  <dt>{tr("diskIO")}</dt>
                  {pair(stats.read, stats.write)}
                </div>
              </dl>
            </li>
          ))}
        </ol>
      )}
    </section>
  );
}
