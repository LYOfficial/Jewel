// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useState } from "react";
import { asError, useFeedback, useLanguage } from "../i18n";
import { Chip, type Api, type Server } from "./JewelApp";
import { NodeDisk, type DiskSample } from "./NodeDisk";

type Sample = DiskSample & {
  id: number;
  checked_at: string;
  automatic: boolean;
  status: "ready" | "degraded" | "offline";
  error: string | null;
  rtt_us: number | null;
  bytes_per_second: number | null;
};
type History = { items: Sample[]; interval_seconds: number };

export function ServerStorage({
  api,
  id,
  admin,
  probe,
  updateServers,
}: {
  api: Api;
  id: string;
  admin: boolean;
  probe: (id: string) => Promise<unknown>;
  updateServers: (servers: Server[]) => void;
}) {
  const { tr, term, time } = useLanguage();
  const [server, setServer] = useState<Server | null>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useFeedback();
  const [checkError, setCheckError] = useFeedback();
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    if (busy) return;
    // Inbox updates can arrive long after bootstrap, even for a newly granted host.
    const controller = new AbortController();
    const refresh = () => {
      if (!document.hidden) setRevision((n) => n + 1);
    };
    const timer = window.setInterval(refresh, 30000);
    document.addEventListener("visibilitychange", refresh);
    window.addEventListener("online", refresh);
    api<{ items: Server[] }>("/api/v1/servers", {
      signal: AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]),
    })
      .then(({ items }) => {
        if (controller.signal.aborted) return;
        updateServers(items);
        const host = items.find((s) => s.id === id);
        setServer(host && (admin || host.permissions?.operate || host.permissions?.manage) ? host : null);
        setError("");
      })
      .catch((reason) => {
        if (!controller.signal.aborted) {
          setServer(undefined);
          setError(asError(reason));
        }
      });
    return () => {
      controller.abort();
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", refresh);
      window.removeEventListener("online", refresh);
    };
  }, [api, id, admin, busy, revision, setError, updateServers]);

  async function check() {
    setBusy(true);
    setCheckError("");
    try {
      await probe(id);
    } catch (reason) {
      setCheckError(asError(reason));
    } finally {
      setBusy(false);
    }
  }
  return (
    <div className="grid max-w-3xl grid-cols-1 gap-4 text-sm [overflow-wrap:anywhere]">
      <div className="flex flex-wrap items-center gap-3">
        <a className="text-[var(--brand)]" href="#/servers">
          {tr("serverPool")}
        </a>
        <span>/</span>
        <h1 className="text-xl font-bold">{tr("nodeDisk")}</h1>
        <button className="j-btn j-btn-sm ml-auto" disabled={busy} onClick={() => setRevision((n) => n + 1)}>
          {tr("refresh")}
        </button>
      </div>
      {error ? (
        <p role="alert">{error}</p>
      ) : server === null ? (
        <p role="alert">{tr("inboxExpired")}</p>
      ) : !server ? (
        <p role="status">{tr("loadingDetails")}</p>
      ) : (
        <div className="j-card min-w-0 space-y-4 p-4">
          <div className="flex flex-wrap items-center gap-2">
            <h2 className="text-base font-bold">{server.name}</h2>
            <Chip value={server.status} />
            <span className="text-xs text-[var(--muted)]">
              {term(server.role)} · {server.region || tr("noRegion")}
            </span>
          </div>
          {server.last_probe && <NodeDisk sample={server.last_probe.node} />}
          {server.probed_at && (
            <p className="text-xs text-[var(--muted)]">{tr("lastSuccessfulProbe", time(server.probed_at))}</p>
          )}
          <div className="flex flex-wrap gap-2">
            <button className="j-btn j-btn-sm" disabled={busy || !server.host_key_confirmed} onClick={check}>
              {busy ? tr("checking") : tr("checkCapabilities")}
            </button>
            {server.role === "deploy" && server.status === "ready" && (admin || server.permissions?.operate) && (
              <a className="j-btn j-btn-sm" href={`#/servers/${id}/engine`}>
                {tr("containersAndImages")}
              </a>
            )}
          </div>
          {checkError && (
            <p role="alert" className="text-[var(--bad)]">
              {checkError}
            </p>
          )}
          <ProbeHistory api={api} server={server} />
        </div>
      )}
    </div>
  );
}

export function ProbeHistory({ api, server }: { api: Api; server: { id: string } }) {
  const { tr, term, time, diagnostic, locale } = useLanguage();
  const [history, setHistory] = useState<History>();
  const [error, setError] = useFeedback();
  const [all, setAll] = useState(false);
  useEffect(() => {
    const controller = new AbortController();
    api<History>(`/api/v1/servers/${encodeURIComponent(server.id)}/probe-history`, {
      signal: AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]),
    })
      .then((data) => {
        if (!controller.signal.aborted) {
          setHistory(data);
          setError("");
        }
      })
      .catch((reason) => {
        if (!controller.signal.aborted) {
          setHistory(undefined);
          setError(asError(reason));
        }
      });
    return () => controller.abort();
  }, [api, server, setError]);
  if (error) return <p role="alert">{error}</p>;
  if (!history) return <p>{tr("loadingHistory")}</p>;
  const { items, interval_seconds } = history;
  const count = items.filter((sample) => sample.status === "ready").length;
  const peak = Math.max(1, ...items.map((sample) => sample.rtt_us ?? 0));
  const units = (amount: number, scale: number) =>
    (amount / scale).toLocaleString(locale, { maximumFractionDigits: 2 });
  const label = (sample: Sample) =>
    `${time(sample.checked_at)} · ${tr(sample.automatic ? "automaticProbe" : "manualProbe")} · ${term(sample.status)}`;
  return (
    <section className="space-y-2 border-t border-[var(--line)] pt-3" aria-label={tr("probeHistory")}>
      <h3 className="font-semibold">{tr("probeHistory")}</h3>
      <p className="text-[var(--muted)]">
        {interval_seconds ? tr("probeInterval", interval_seconds) : tr("manualOnly")}
      </p>
      {items.length ? (
        <>
          <p>{tr("probeSummary", items.length, count)}</p>
          <div aria-hidden="true" className="flex h-8 items-end gap-px">
            {items.toReversed().map((sample) => (
              <span
                key={sample.id}
                title={label(sample)}
                className="max-w-3 flex-1 rounded-t-sm"
                style={{
                  background: `var(--${sample.status === "ready" ? (sample.rtt_us ? "ok" : "faint") : sample.status === "offline" ? "bad" : "warn"})`,
                  height: `${Math.max(12, ((sample.rtt_us ?? 0) / peak) * 100)}%`,
                }}
              />
            ))}
          </div>
          <p className="text-[var(--muted)]">{tr("probeChart")}</p>
          <ol className="max-h-64 space-y-2 overflow-y-auto" tabIndex={all ? 0 : undefined}>
            {items.slice(0, all ? items.length : 3).map((sample) => (
              <li key={sample.id}>
                <p>{label(sample)}</p>
                {sample.error ? (
                  <p className="text-[var(--bad)]">{diagnostic(sample.error)}</p>
                ) : (
                  <>
                    <p className="text-[var(--muted)]">
                      {sample.rtt_us != null && sample.bytes_per_second != null
                        ? tr("nodeLink", units(sample.rtt_us, 1000), units(sample.bytes_per_second, 1024))
                        : tr("probeNoLink")}
                    </p>
                    <NodeDisk sample={sample} history />
                  </>
                )}
              </li>
            ))}
          </ol>
          {items.length > 3 && (
            <button className="j-btn j-btn-sm" aria-expanded={all} onClick={() => setAll(!all)}>
              {all ? tr("collapse") : tr("allProbes", items.length)}
            </button>
          )}
        </>
      ) : (
        <p>{tr("noProbes")}</p>
      )}
    </section>
  );
}
