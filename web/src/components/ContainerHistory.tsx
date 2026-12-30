// SPDX-License-Identifier: GPL-3.0-or-later
import { useLayoutEffect, useRef, useState } from "react";
import { ApiError, MessageError, parseDate, useLanguage } from "../i18n";
import type { Api } from "./JewelApp";
import { sessionToken } from "./session";
import { ContainerTrend } from "./ContainerTrend";
import { sampleInterval, sampleLimit, sampleSeries, validStats, type Sample, type Stats } from "./containerMetrics";

export type { Stats } from "./containerMetrics";
type History = { server_id: string; container_id: string; items: Sample[] };
type Failure = "couldNotLoadDataTryAgain" | "inboxExpired" | "offline";
type Props = {
  api: Api;
  serverId: string;
  containerId: string;
  running: boolean;
  bytes: (value: number | null) => string;
};

function validTime(value: string) {
  if (typeof value !== "string" || !/^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d$/.test(value)) return false;
  const date = parseDate(value);
  return Number.isFinite(date.getTime()) && date.toISOString().slice(0, 19) === value.replace(" ", "T");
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

export function ContainerHistory({ api, serverId, containerId, bytes, running }: Props) {
  const { tr } = useLanguage();
  const [refresh, setRefresh] = useState(0);
  const [result, setResult] = useState<Sample[] | Failure>();
  const [batch, setBatch] = useState<{ active: boolean; completed: number }>();
  const toggle = useRef<(() => void) | undefined>(undefined);

  useLayoutEffect(() => {
    setResult(undefined);
    setBatch(undefined);
    if (!serverId || typeof containerId !== "string" || !/^[a-f0-9]{64}$/.test(containerId)) {
      setResult("couldNotLoadDataTryAgain");
      return;
    }
    const controller = new AbortController();
    const base = `/api/v1/servers/${encodeURIComponent(serverId)}`;
    let series: AbortController | undefined;
    function stop() {
      if (!series) return;
      series.abort();
      series = undefined;
      setBatch((prior) => prior && { ...prior, active: false });
    }
    function invalidate(reason: Failure) {
      stop();
      controller.abort();
      setBatch(undefined);
      setResult(reason);
    }
    function failed(error: unknown) {
      const denied =
        (error instanceof MessageError && error.key === "sessionChanged") ||
        (error instanceof ApiError && [401, 403, 404].includes(error.status));
      invalidate(denied ? "inboxExpired" : "couldNotLoadDataTryAgain");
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
        else if (document.hidden) stop();
      } catch {
        invalidate("inboxExpired");
      }
    }
    async function read(parent: AbortSignal) {
      recheck();
      parent.throwIfAborted();
      const signal = AbortSignal.any([parent, AbortSignal.timeout(12000)]);
      const data = await api<History>(
        `${base}/containers/${containerId}/stats-history`,
        { method: "GET", signal, cache: "no-store", redirect: "error" },
        200,
      );
      recheck();
      signal.throwIfAborted();
      if (!matches(data, serverId, containerId)) throw new Error();
      setResult(data.items);
    }
    async function collect(parent: AbortSignal) {
      try {
        await sampleSeries(parent, async (completed) => {
          recheck();
          parent.throwIfAborted();
          const signal = AbortSignal.any([parent, AbortSignal.timeout(20000)]);
          const receipt = await api<{ docker: Stats }>(`${base}/docker`, {
            method: "POST",
            body: JSON.stringify({ method: "stats", resource: containerId }),
            signal, cache: "no-store", redirect: "error",
          }, 200);
          signal.throwIfAborted();
          if (!validStats(receipt?.docker) || Object.keys(receipt).length !== 1) throw new Error();
          // Only show the validated history, with timestamps assigned by the server.
          await read(parent);
          parent.throwIfAborted();
          setBatch({ active: true, completed });
        });
        if (!parent.aborted) stop();
      } catch (error) {
        if (!parent.aborted) failed(error);
      }
    }
    toggle.current = () => {
      if (series) return stop();
      if (!running || controller.signal.aborted || document.hidden) return;
      series = new AbortController();
      setBatch({ active: true, completed: 0 });
      void collect(series.signal);
    };
    window.addEventListener("storage", changed);
    window.addEventListener("offline", offline);
    window.addEventListener("pagehide", leave);
    window.addEventListener("focus", recheck);
    document.addEventListener("visibilitychange", recheck);
    void read(controller.signal).catch((error) => {
      if (!controller.signal.aborted) failed(error);
    });
    return () => {
      toggle.current = undefined;
      series?.abort();
      controller.abort();
      window.removeEventListener("storage", changed);
      window.removeEventListener("offline", offline);
      window.removeEventListener("pagehide", leave);
      window.removeEventListener("focus", recheck);
      document.removeEventListener("visibilitychange", recheck);
    };
  }, [api, serverId, containerId, running, refresh]);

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
          disabled={batch?.active}
          onClick={() => setRefresh((n) => n + 1)}
        >
          {tr("refresh")}
        </button>
      </div>
      {running && Array.isArray(result) && (
        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            data-container-sampling
            className="j-btn j-btn-sm min-h-11 min-w-11"
            onClick={() => toggle.current?.()}
          >
            {tr(batch?.active ? "stopSampling" : "startSampling")}
          </button>
          <p className="j-muted min-w-0 flex-1 basis-48 text-xs leading-5" aria-live="polite">
            {batch
              ? tr(batch.active ? "samplingProgress" : "samplingEnded", batch.completed, sampleLimit)
              : tr("samplingHint", sampleInterval, sampleLimit)}
          </p>
        </div>
      )}
      {Array.isArray(result) && result.length >= 2 && <ContainerTrend items={result} bytes={bytes} />}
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
