// SPDX-License-Identifier: GPL-3.0-or-later
import { useCallback, useEffect, useState } from "react";
import { ApiError, asError, parseDate, useFeedback, useLanguage } from "../i18n";
import { useRefresh } from "./Inbox";
import type { Api, Server } from "./JewelApp";
import { Chip } from "./RunShared";
import { NodeDisk, type DiskSample } from "./NodeDisk";
import { sshFingerprint } from "./sshFingerprint";
import { count, validDisk } from "./serverRead";

type Sample = DiskSample & {
  id: number;
  checked_at: string;
  automatic: boolean;
  status: "ready" | "degraded" | "offline" | "pending";
  error: string | null;
  rtt_us: number | null;
  bytes_per_second: number | null;
};
type History = { items: Sample[]; interval_seconds: number; recheck_after_seconds?: number };

function validHistory(data: History) {
  return (
    count(data?.interval_seconds) &&
    (data.interval_seconds === 0 || (data.interval_seconds >= 30 && data.interval_seconds <= 86400)) &&
    Array.isArray(data.items) &&
    data.items.length <= 96 &&
    (data.recheck_after_seconds === undefined ||
      (data.recheck_after_seconds === 30 &&
        data.interval_seconds > data.recheck_after_seconds &&
        data.items[0]?.automatic &&
        data.items[0].status === "offline" &&
        data.items[0].error === "probe_handshake_interrupted_twice" &&
        data.items[1]?.status === "ready")) &&
    data.items.every(
      (s, index, rows) =>
        count(s?.id) &&
        s.id > 0 &&
        (!index || s.id < rows[index - 1].id) &&
        typeof s.checked_at === "string" &&
        Number.isFinite(parseDate(s.checked_at).getTime()) &&
        typeof s.automatic === "boolean" &&
        (s.status === "ready"
          ? s.error === null
          : ["degraded", "pending", "offline"].includes(s.status) && typeof s.error === "string" && !!s.error) &&
        (s.rtt_us === null || count(s.rtt_us)) &&
        (s.bytes_per_second === null || count(s.bytes_per_second)) &&
        s.reserve_bytes === undefined &&
        validDisk(s),
    )
  );
}

type Rotation = { phase: "ready" | "staging" | "retiring" | "completed"; previous: string; next: string | null };

function matchesRotation(result: Rotation, expected?: Rotation) {
  if (!sshFingerprint(result?.previous)) return false;
  if (!expected && result.phase === "ready") return result.next === null;
  if (!sshFingerprint(result.next) || result.previous === result.next) return false;
  return expected
    ? result.phase === "completed" &&
        result.previous === expected.previous &&
        (expected.next === null || result.next === expected.next)
    : result.phase === "staging" || result.phase === "retiring";
}

// A lost response can follow a committed remote edit. Only a fresh check may
// provide the fingerprints for another attempt.
function keyError(reason: unknown, applying: boolean) {
  if (reason instanceof ApiError && typeof reason.code === "string" && reason.code) {
    if (reason.status === 403 && applying) return new Error("key_receipt_denied");
    if (
      (reason.status >= 400 && reason.status < 500 && reason.status !== 408) ||
      reason.code === "rotation_pending" ||
      reason.code === "revoke_connection"
    )
      return reason;
  }
  return new Error(applying ? "key_receipt_unknown" : "key_check_invalid");
}

export function KeyRotation({
  api,
  server,
  disabled,
  onBusy,
}: {
  api: Api;
  server: Server;
  disabled: boolean;
  onBusy: (active: boolean) => void;
}) {
  const { tr } = useLanguage();
  const [state, setState] = useState<Rotation>();
  const [action, setAction] = useState<"check" | "apply">();
  const [error, setError] = useFeedback();
  async function request(expected?: Rotation) {
    if (disabled || action) return;
    const host = `${server.user}@${server.host}:${server.port}`;
    if (expected && !window.confirm(tr("confirmRotation", host, expected.previous))) return;
    const data = expected
      ? { action: "apply", confirm: true, previous: expected.previous, next: expected.next }
      : { action: "check" };
    onBusy(true);
    setAction(expected ? "apply" : "check");
    setError("");
    setState(undefined);
    try {
      const result = await api<Rotation>(`/api/v1/servers/${encodeURIComponent(server.id)}/key-rotation`, {
        method: "POST",
        body: JSON.stringify(data),
        signal: AbortSignal.timeout(expected ? 150000 : 15000),
      });
      if (!matchesRotation(result, expected)) throw new Error();
      setState(result);
    } catch (e) {
      setError(keyError(e, !!expected));
    } finally {
      setAction(undefined);
      onBusy(false);
    }
  }
  return (
    <div className="space-y-2 border-t border-[var(--line)] pt-3" aria-busy={!!action}>
      <button className="j-btn j-btn-sm" disabled={disabled} onClick={() => request()}>
        {tr(action === "check" ? "checking" : action === "apply" ? "rotatingKey" : "checkServerKey")}
      </button>
      {error && (
        <p role="alert" className="text-[var(--bad)]">
          {error}
        </p>
      )}
      {state && (
        <div role="status" className="space-y-2">
          <p className={state.phase === "completed" ? "text-[var(--ok)]" : "text-[var(--muted)]"}>
            {tr(
              (
                {
                  ready: "rotationReady",
                  staging: "rotationStaging",
                  retiring: "rotationRetiring",
                  completed: "rotationDone",
                } as const
              )[state.phase],
            )}
          </p>
          <p>
            {tr("rotationPrevious")} <code>{state.previous}</code>
          </p>
          {state.next && (
            <p>
              {tr("rotationNext")} <code>{state.next}</code>
            </p>
          )}
          {state.phase !== "completed" && (
            <button className="j-btn j-btn-sm j-btn-primary" disabled={disabled} onClick={() => request(state)}>
              {tr(state.phase === "ready" ? "rotateKey" : "resumeRotation")}
            </button>
          )}
        </div>
      )}
    </div>
  );
}

type OffboardPreview = { host_key: string; key: string; pending: boolean; archives: number };
type OffboardAction = "check" | "disable" | "apply";

export function OffboardServer({
  api,
  server,
  disabled,
  onBusy,
  onResult,
}: {
  api: Api;
  server: Server;
  disabled: boolean;
  onBusy: (active: boolean) => void;
  onResult: (done: boolean) => Promise<void>;
}) {
  const { tr } = useLanguage();
  const [preview, setPreview] = useState<OffboardPreview>();
  const [name, setName] = useState("");
  const [action, setAction] = useState<OffboardAction>();
  const [error, setError] = useFeedback();
  const pending = server.status === "revoking";
  const checked = !!preview && preview.pending === pending && preview.host_key === server.host_key_fingerprint;
  const canConfirm = !disabled && !!name && name === server.name;
  function clear() {
    setPreview(undefined);
    setName("");
    setError("");
  }
  async function request(mode: OffboardAction) {
    if (disabled || action || (mode === "disable" && pending)) return;
    if (mode !== "check" && (!checked || !canConfirm)) return;
    onBusy(true);
    clear();
    setAction(mode);
    const path = `/api/v1/servers/${encodeURIComponent(server.id)}/revoke`;
    let removed = false;
    try {
      if (mode === "check") {
        const next = await api<OffboardPreview>(
          path,
          {
            method: "POST",
            body: JSON.stringify({ action: "check" }),
            signal: AbortSignal.timeout(15000),
          },
          200,
        );
        if (
          !sshFingerprint(next?.host_key) ||
          !sshFingerprint(next.key) ||
          next.host_key === next.key ||
          typeof next.pending !== "boolean" ||
          !Number.isSafeInteger(next.archives) ||
          next.archives < 0
        )
          throw new Error();
        if (next.host_key !== server.host_key_fingerprint || next.pending !== pending) {
          await onResult(false);
          throw new ApiError("revoke_changed", 409);
        }
        const { host_key, key, pending: resuming, archives } = next;
        setPreview({ host_key, key, pending: resuming, archives });
      } else if (preview) {
        const local = mode === "disable";
        const result = await api<{ phase: string; key: string }>(
          path,
          {
            method: "POST",
            redirect: "error",
            body: JSON.stringify({
              action: mode,
              confirm: true,
              name: local ? server.name : undefined,
              expected: preview,
            }),
            signal: AbortSignal.timeout(local ? 15000 : 60000),
          },
          200,
        );
        if (
          result?.phase !== (local ? "disabled_local" : "revoked") ||
          result.key !== preview.key ||
          Object.keys(result).length !== 2
        )
          throw new Error();
        removed = !local;
      }
    } catch (e) {
      setError(keyError(e, mode !== "check"));
    } finally {
      // Reconcile every write before allowing a new check, even after a lost receipt.
      if (mode !== "check") await onResult(removed);
      setAction(undefined);
      onBusy(false);
    }
  }
  return (
    <div className="space-y-2 border-t border-[var(--line)] pt-3" aria-busy={!!action}>
      {pending && (
        <p role="status" className="text-[var(--warn)]">
          {tr("offboardPending")}
        </p>
      )}
      {!checked ? (
        <button
          className="j-btn j-btn-sm text-[var(--bad)] max-sm:min-h-11"
          disabled={disabled}
          onClick={() => request("check")}
        >
          {tr(
            action
              ? ({ check: "checking", disable: "working", apply: "offboardWorking" } as const)[action]
              : pending
                ? "offboardResume"
                : "offboardCheck",
          )}
        </button>
      ) : (
        <div className="space-y-2">
          <p>{tr("offboardImpact", preview.archives)}</p>
          {!pending && <p className="text-[var(--warn)]">{tr("offboardDisableHint")}</p>}
          <p>
            {tr("hostFingerprint")} <code>{preview.host_key}</code>
          </p>
          <p>
            {tr("rotationPrevious")} <code>{preview.key}</code>
          </p>
          <label className="block space-y-1">
            <span>{tr("offboardType", server.name)}</span>
            <input
              className="j-input w-full"
              autoComplete="off"
              autoCapitalize="none"
              spellCheck={false}
              value={name}
              onChange={(e) => setName(e.target.value)}
            />
          </label>
          <div className="flex flex-wrap gap-2">
            <button className="j-btn j-btn-sm max-sm:min-h-11" onClick={clear}>
              {tr("cancel")}
            </button>
            {!pending && (
              <button
                type="button"
                data-disable-local={server.id}
                className="j-btn j-btn-sm max-sm:min-h-11"
                disabled={!canConfirm}
                onClick={() => request("disable")}
              >
                {tr("offboardDisable")}
              </button>
            )}
            <button
              className="j-btn j-btn-sm j-btn-danger max-sm:min-h-11"
              disabled={!canConfirm}
              onClick={() => request("apply")}
            >
              {tr("offboardConfirm")}
            </button>
          </div>
        </div>
      )}
      {error && (
        <p role="alert" className="text-[var(--bad)]">
          {error}
        </p>
      )}
    </div>
  );
}

export function ServerStorage({
  api,
  id,
  admin,
  probe,
  servers,
  refreshServers,
}: {
  api: Api;
  id: string;
  admin: boolean;
  probe: (id: string) => Promise<unknown>;
  servers: Server[];
  refreshServers: (signal: AbortSignal) => Promise<void>;
}) {
  const { tr, term, time } = useLanguage();
  const [loaded, setLoaded] = useState(false);
  const host = servers.find((s) => s.id === id);
  const server = host && (admin || host.permissions?.operate || host.permissions?.manage) ? host : null;
  const [busy, setBusy] = useState(false);
  const [error, setError] = useFeedback();
  const [checkError, setCheckError] = useFeedback();
  const [revision, setRevision] = useState(0);
  const refresh = useCallback(() => setRevision((n) => n + 1), []);
  useRefresh(refresh, !busy);
  useEffect(() => {
    if (busy) return;
    // Inbox updates can arrive long after bootstrap, even for a newly granted host.
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]);
    refreshServers(signal)
      .then(() => {
        if (signal.aborted) return;
        setLoaded(true);
        setError("");
      })
      .catch(() => {
        if (!controller.signal.aborted) {
          setLoaded(false);
          setError("couldNotLoadDataTryAgain");
        }
      });
    return () => controller.abort();
  }, [id, busy, revision, setError, refreshServers]);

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
        <button className="j-btn j-btn-sm ml-auto" disabled={busy} onClick={refresh}>
          {tr("refresh")}
        </button>
      </div>
      {error ? (
        <p role="alert">{error}</p>
      ) : !loaded ? (
        <p role="status">{tr("loadingDetails")}</p>
      ) : !server ? (
        <p role="alert">{tr("inboxExpired")}</p>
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
            <button
              className="j-btn j-btn-sm"
              disabled={busy || !server.host_key_confirmed || server.status === "revoking"}
              onClick={check}
            >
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
  const [failed, setFailed] = useState(false);
  const [revision, retry] = useState(0);
  const [view, setView] = useState<"recent" | "all" | "errors">("recent");
  useEffect(() => {
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]);
    api<History>(`/api/v1/servers/${encodeURIComponent(server.id)}/probe-history`, { signal })
      .then((data) => {
        signal.throwIfAborted();
        if (!validHistory(data)) throw new Error();
        setHistory(data);
        setView((v) => (v === "errors" && !data.items.some((s) => s.error) ? "recent" : v));
        setFailed(false);
      })
      .catch(() => {
        if (!controller.signal.aborted) {
          setHistory(undefined);
          setFailed(true);
          setView("recent");
        }
      });
    return () => controller.abort();
  }, [api, server, revision]);
  if (failed)
    return (
      <section className="space-y-2 border-t border-[var(--line)] pt-3" aria-label={tr("probeHistory")}>
        <h3 className="font-semibold">{tr("probeHistory")}</h3>
        <p role="alert" className="text-[var(--bad)]">
          {tr("couldNotLoadDataTryAgain")}
        </p>
        <button
          className="j-btn j-btn-sm max-sm:min-h-11"
          onClick={() => {
            setFailed(false);
            retry((n) => n + 1);
          }}
        >
          {tr("retry")}
        </button>
      </section>
    );
  if (!history) return <p role="status">{tr("loadingHistory")}</p>;
  const { items, interval_seconds, recheck_after_seconds } = history;
  const errors = items.filter((sample) => sample.error);
  const visible = view === "errors" ? errors : view === "all" ? items : items.slice(0, 3);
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
          {recheck_after_seconds && (
            <p role="status" className="text-[var(--warn)]">
              {tr("probeRecheck", recheck_after_seconds)}
            </p>
          )}
          <div className="flex flex-wrap items-center justify-between gap-2">
            <p>{tr("probeSummary", items.length, items.length - errors.length)}</p>
            {errors.length > 0 && errors.length < items.length && (
              <button
                className={`j-btn j-btn-sm max-sm:min-h-11 ${view === "errors" ? "j-btn-primary" : ""}`}
                aria-pressed={view === "errors"}
                onClick={() => setView(view === "errors" ? "recent" : "errors")}
              >
                {tr("probeErrorsOnly", errors.length)}
              </button>
            )}
          </div>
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
          <ol key={view} className="max-h-64 space-y-2 overflow-y-auto" tabIndex={view !== "recent" ? 0 : undefined}>
            {visible.map((sample) => (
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
            <button
              className="j-btn j-btn-sm max-sm:min-h-11"
              aria-expanded={view === "all"}
              onClick={() => setView(view === "all" ? "recent" : "all")}
            >
              {view === "all" ? tr("collapse") : tr("allProbes", items.length)}
            </button>
          )}
        </>
      ) : (
        <p>{tr("noProbes")}</p>
      )}
    </section>
  );
}
