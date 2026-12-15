// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useState, type ComponentType } from "react";
import { ApiError, MessageError, asError, parseDate, useErrorText, useLanguage } from "../i18n";
import type { Api, Deployment } from "./JewelApp";

type Progress = {
  total: number;
  confirmed: number;
  resumed_at: number;
  manifests: number;
  rtt_us: number | null;
  bytes_per_second: number | null;
  estimate_ms: number | null;
  elapsed_ms: number | null;
  updated_at: string;
};
type Detail = Deployment & {
  release_phase: "queued" | "transferring" | "executing" | "finished" | null;
  transfer: Progress | null;
  retry: { failures: number; since: string; retry_at: string; alerted: boolean } | null;
};

function RetryNotice({ retry, executing }: { retry: NonNullable<Detail["retry"]>; executing: boolean }) {
  const { tr, term, locale, time } = useLanguage();
  const next = parseDate(retry.retry_at).toLocaleTimeString(locale);
  return (
    <aside className="mx-4 mt-4 space-y-1 rounded-xl bg-[var(--warn-soft)] p-4 text-sm wrap-anywhere" role="status">
      <h3 className="font-semibold">{retry.alerted ? term("release_stalled") : tr("releaseRetrying")}</h3>
      <p>{tr(executing ? "releaseCheckJournal" : "releaseResumeTransfer")}</p>
      <p className="text-xs tabular-nums">{tr("releaseRetrySchedule", time(retry.since), retry.failures, next)}</p>
    </aside>
  );
}

function Transfer({ progress: p }: { progress: Progress }) {
  const { tr, locale, time } = useLanguage();
  const format = (n: number) => n.toLocaleString(locale, { maximumFractionDigits: 2 });
  const percent = Math.floor((100 * p.confirmed) / p.total);
  return (
    <section className="mx-4 mt-4 space-y-2 rounded-xl bg-[var(--bg2)] p-4 text-xs text-[var(--muted)] tabular-nums">
      <div className="flex justify-between gap-2 text-sm font-semibold text-[var(--text)]">
        <h3>{tr("relayConfirmed")}</h3>
        <span className="shrink-0 whitespace-nowrap">{percent}%</span>
      </div>
      <progress
        className="j-relay-progress block h-2 w-full overflow-hidden rounded-full"
        aria-label={tr("relayConfirmed")}
        max={p.total}
        value={p.confirmed}
      />
      <div className="flex flex-wrap justify-between gap-1">
        <span>{tr("handoffBytes", format(p.confirmed), format(p.total))}</span>
        <time>{time(p.updated_at)}</time>
      </div>
      {p.manifests > 1 && <p>{tr("relayResume", p.manifests, format(p.resumed_at))}</p>}
      {p.rtt_us !== null && p.bytes_per_second !== null && (
        <p>{tr("nodeLink", format(p.rtt_us / 1000), format(p.bytes_per_second / 1024))}</p>
      )}
      {p.estimate_ms !== null && (
        <p>
          {p.elapsed_ms === null
            ? tr("relayEstimate", format(p.estimate_ms))
            : tr("relayElapsed", format(p.estimate_ms), format(p.elapsed_ms))}
        </p>
      )}
    </section>
  );
}

export default function DeploymentDetail({
  api,
  id,
  servers,
  Chip,
}: {
  api: Api;
  id: string;
  servers: { id: string; name: string }[];
  Chip: ComponentType<{ value: string }>;
}) {
  const { tr, term, time } = useLanguage();
  const errorText = useErrorText();
  const [item, setItem] = useState<Detail>();
  const [error, setError] = useState<Error>();
  const [revision, refresh] = useState(0);
  useEffect(() => {
    const controller = new AbortController();
    let timer: number | undefined;
    let active = false;
    async function read() {
      try {
        const next = await api<Detail>(`/api/v1/deployments/${encodeURIComponent(id)}`, {
          signal: AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]),
        });
        if (controller.signal.aborted) return;
        if (next.id !== id) throw new MessageError("operationFailed");
        setItem(next);
        setError(undefined);
        active = ["queued", "deploying", "verifying"].includes(next.state);
      } catch (e) {
        if (controller.signal.aborted) return;
        if (e instanceof MessageError || (e instanceof ApiError && [401, 403, 404].includes(e.status))) {
          setItem(undefined);
          active = false;
        }
        setError(asError(e));
      }
      if (active) timer = window.setTimeout(read, document.hidden ? 15000 : 2000);
    }
    void read();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [api, id, revision]);
  return (
    <>
      <a href="#/deploys" className="text-sm font-semibold text-[var(--brand)]">
        ← {tr("deploymentHistory")}
      </a>
      <section className="j-deployment-detail j-card mt-4 max-w-3xl">
        {error && (
          <div role="alert" className="flex flex-wrap items-center gap-3 p-4 text-sm text-[var(--warn)]">
            {item && tr("refreshFailedShowingThePreviousResultAnd")}
            {error instanceof ApiError && error.status === 404 ? tr("inboxExpired") : errorText(error)}
            {!item && (
              <button
                className="j-btn"
                onClick={() => {
                  setError(undefined);
                  refresh((n) => n + 1);
                }}
              >
                {tr("retry")}
              </button>
            )}
          </div>
        )}
        {!item && !error && (
          <p role="status" className="p-5">
            {tr("loadingDetails")}
          </p>
        )}
        {item && (
          <>
            <div className="j-card-head">
              <h2 className="min-w-0 text-base font-semibold wrap-anywhere">
                {servers.find((s) => s.id === item.server_id)?.name ?? item.server_id}
              </h2>
              <span role="status">
                <Chip value={item.state} />
              </span>
            </div>
            {item.retry && <RetryNotice retry={item.retry} executing={item.release_phase === "executing"} />}
            {item.transfer && <Transfer progress={item.transfer} />}
            <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-4 p-5 text-sm [&_dd]:wrap-anywhere [&_dt]:text-[var(--muted)]">
              {item.release_phase && item.release_phase !== "finished" && (
                <>
                  <dt>{tr("relayPhase")}</dt>
                  <dd>
                    {item.release_phase === "transferring"
                      ? tr("relayTransferring")
                      : item.release_phase === "executing"
                        ? tr("relayExecuting")
                        : term(item.release_phase)}
                  </dd>
                </>
              )}
              <dt>{tr("health")}</dt>
              <dd>
                <Chip value={item.health} />
              </dd>
              <dt>{tr("revision")}</dt>
              <dd className="font-mono">{item.revision}</dd>
              <dt>{tr("rollbackRevision")}</dt>
              <dd className="font-mono">{item.rollback_revision || "—"}</dd>
              <dt>{tr("deploymentId")}</dt>
              <dd className="font-mono">{item.id}</dd>
              <dt>{tr("updatedLabel")}</dt>
              <dd>{time(item.updated_at)}</dd>
              {item.run_id && (
                <>
                  <dt>{tr("runLabel")}</dt>
                  <dd>
                    <a className="text-[var(--brand)]" href={`#/run/${encodeURIComponent(item.run_id)}`}>
                      {item.run_id.slice(0, 8)}
                    </a>
                  </dd>
                </>
              )}
            </dl>
          </>
        )}
      </section>
    </>
  );
}
