// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useRef, useState, type ComponentType } from "react";
import { ApiError, MessageError, asError, parseDate, useErrorText, useLanguage } from "../i18n";
import type { Api, Deployment } from "./JewelApp";
import DeploymentFollowUp from "./DeploymentFollowUp";
import DeploymentSites from "./DeploymentSites";
import RollbackChanges, { canCompareRollback } from "./RollbackChanges";
import { validDeployment } from "./dashboardRead";
import { count } from "./serverRead";

type Progress = {
  total: number;
  confirmed: number;
  resumed_at: number;
  manifests: number;
  rtt_us: number | null;
  bytes_per_second: number | null;
  estimate_ms: number | null;
  elapsed_ms: number | null;
  pass_estimate_ms: number | null;
  pass_elapsed_ms: number | null;
  remaining_ms: number | null;
  updated_at: string;
};
type Detail = Deployment & {
  site_reader?: true;
  port_audit: { block: boolean; complete: boolean; exposed: number } | null;
  transport: "relay" | "git-build" | null;
  release_phase: "awaiting_approval" | "queued" | "transferring" | "executing" | "inspection" | "finished" | null;
  transfer: Progress | null;
  retry: { failures: number; since: string; retry_at: string; alerted: boolean } | null;
};

function validDetail(d: Detail, id: string) {
  if (!validDeployment(d) || d.id !== id) return false;
  const { transfer: p, retry, port_audit: audit, release_phase: phase } = d;
  return (
    [null, "relay", "git-build"].includes(d.transport) &&
    [null, "awaiting_approval", "queued", "transferring", "executing", "inspection", "finished"].includes(phase) &&
    (phase !== "awaiting_approval" || d.state === phase) &&
    (phase !== "inspection" || d.state === "deploying") &&
    (audit === null ||
      (count(audit?.exposed) && typeof audit?.block === "boolean" && typeof audit.complete === "boolean")) &&
    (retry === null ||
      (count(retry?.failures) &&
        typeof retry.alerted === "boolean" &&
        typeof retry.since === "string" &&
        typeof retry.retry_at === "string")) &&
    (p === null ||
      (count(p?.total) &&
        p.total > 0 &&
        count(p.confirmed) &&
        p.confirmed <= p.total &&
        count(p.resumed_at) &&
        p.resumed_at <= p.confirmed &&
        count(p.manifests) &&
        typeof p.updated_at === "string" &&
        [
          p.rtt_us,
          p.bytes_per_second,
          p.estimate_ms,
          p.elapsed_ms,
          p.pass_estimate_ms,
          p.pass_elapsed_ms,
          p.remaining_ms,
        ].every((v) => v === null || count(v))))
  );
}

function denied(e: unknown) {
  return (
    (e instanceof MessageError && e.key === "sessionChanged") ||
    (e instanceof ApiError && [401, 403, 404].includes(e.status))
  );
}

type ActionProps = { item: Detail; admin: boolean; locked: boolean; submit: (action: Action) => Promise<void> };
type Action = { decision: "approve" | "reject" } | { reason: string };

async function submitAction(api: Api, item: Detail, action: Action) {
  const path = "reason" in action ? "inspection" : "decision";
  const signal = AbortSignal.timeout(12000);
  try {
    const result = await api<Detail>(
      `/api/v1/deployments/${encodeURIComponent(item.id)}/${path}`,
      {
        method: "POST",
        signal,
        body: JSON.stringify({ server_id: item.server_id, revision: item.revision, ...action, confirm: true }),
      },
      200,
    );
    signal.throwIfAborted();
    if (
      validDetail(result, item.id) &&
      result.server_id === item.server_id &&
      result.revision === item.revision &&
      result.run_id === item.run_id
    ) {
      const { state, health, release_phase: phase } = result;
      if ("reason" in action) {
        if (state === "failed" && health === "failed" && phase === "finished") return result;
      } else if (action.decision === "reject") {
        if (state === "rejected" && health === "not_checked" && phase === "finished") return result;
      } else if (
        (phase === "queued" && state === "queued" && health === "pending") ||
        (["transferring", "executing", "inspection"].includes(phase ?? "") && state === "deploying") ||
        (phase === "finished" && ["succeeded", "failed", "rolled_back"].includes(state))
      )
        return result;
    }
  } catch (error) {
    if (
      error instanceof MessageError ||
      (error instanceof ApiError && error.status >= 400 && error.status < 500 && error.status !== 408)
    )
      throw error;
  }
  throw new MessageError("deploymentUnconfirmed");
}

function Approval({ item, admin, submit: send, locked }: ActionProps) {
  const { tr } = useLanguage();
  const errorText = useErrorText();
  const [decision, choose] = useState<"approve" | "reject">();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  async function submit() {
    if (busy || locked || !decision) return;
    setBusy(true);
    setError(undefined);
    try {
      await send({ decision });
    } catch (e) {
      setError(asError(e));
    } finally {
      choose(undefined);
      setBusy(false);
    }
  }
  return (
    <aside className="mx-4 mt-4 space-y-3 rounded-xl border-l-2 border-[var(--warn)] bg-[var(--warn-soft)] p-4 text-sm wrap-anywhere">
      <p role="status">{tr("deploymentApprovalHold")}</p>
      {admin && (
        <>
          <p className="font-mono text-xs">{item.revision}</p>
          {error && (
            <p role="alert">
              {error instanceof ApiError && error.status === 409 ? tr("deploymentApprovalConflict") : errorText(error)}
            </p>
          )}
          {decision && <p>{tr(decision === "approve" ? "approveDeploymentHint" : "rejectDeploymentHint")}</p>}
          <div className="flex flex-wrap gap-2">
            {decision ? (
              <>
                <button className="j-btn min-h-11" disabled={busy} onClick={() => choose(undefined)}>
                  {tr("cancel")}
                </button>
                <button
                  className="j-btn j-btn-primary min-h-11"
                  disabled={busy || locked}
                  onClick={() => void submit()}
                >
                  {tr(busy ? "working" : decision === "approve" ? "confirmDeploy" : "confirmRejectDeployment")}
                </button>
              </>
            ) : (
              <>
                <button className="j-btn j-btn-primary min-h-11" disabled={locked} onClick={() => choose("approve")}>
                  {tr("approveDeployment")}
                </button>
                <button className="j-btn min-h-11" disabled={locked} onClick={() => choose("reject")}>
                  {tr("rejectDeployment")}
                </button>
              </>
            )}
          </div>
        </>
      )}
    </aside>
  );
}

function Inspection({ item, admin, submit, locked }: ActionProps) {
  const { tr, term } = useLanguage();
  const errorText = useErrorText();
  const [reason, setReason] = useState("");
  const [confirmed, setConfirmed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<Error>();
  const bytes = new TextEncoder().encode(reason.trim()).length;
  const disabled = busy || locked || !confirmed || !bytes || bytes > 2000;
  async function close() {
    if (disabled) return;
    setBusy(true);
    setError(undefined);
    try {
      await submit({ reason: reason.trim() });
    } catch (e) {
      setError(asError(e));
    } finally {
      setConfirmed(false);
      setBusy(false);
    }
  }
  return (
    <aside className="mx-4 mt-4 space-y-2 rounded-xl border-l-2 border-[var(--warn)] bg-[var(--warn-soft)] p-4 text-sm wrap-anywhere">
      <h3 className="font-semibold" role="status">
        {term("release_interrupted")}
      </h3>
      <p>{tr("inspectionHold")}</p>
      {admin && (
        <form
          className="space-y-3"
          onSubmit={(e) => {
            e.preventDefault();
            void close();
          }}
        >
          <p className="font-mono text-xs">{item.revision}</p>
          <label className="block">
            <span className="flex flex-wrap justify-between gap-1 text-xs font-semibold">
              {tr("inspectionNotes")}
              <span>{tr("handoffBytes", bytes, 2000)}</span>
            </span>
            <textarea
              className="j-input mt-2 min-h-20 resize-y py-2 text-base"
              required
              readOnly={busy}
              aria-invalid={bytes > 2000}
              value={reason}
              onChange={(e) => setReason(e.target.value)}
            />
          </label>
          <label className="flex min-h-11 items-start gap-2">
            <input
              type="checkbox"
              className="mt-0.5 size-4 shrink-0"
              checked={confirmed}
              disabled={busy || locked}
              onChange={(e) => setConfirmed(e.target.checked)}
            />
            {tr("inspectionConfirm")}
          </label>
          {error && (
            <p role="alert">
              {error instanceof ApiError && error.status === 409 ? tr("inboxExpired") : errorText(error)}
            </p>
          )}
          <button className="j-btn h-auto min-h-11 w-full scroll-mb-24 whitespace-normal" disabled={disabled}>
            {tr(busy ? "working" : "inspectionClose")}
          </button>
        </form>
      )}
    </aside>
  );
}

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

function Transfer({ progress: p, active, git }: { progress: Progress; active: boolean; git: boolean }) {
  const { tr, locale, time } = useLanguage();
  const format = (n: number) => n.toLocaleString(locale, { maximumFractionDigits: 2 });
  const percent = Math.floor((100 * p.confirmed) / p.total);
  const duration = (ms: number) => (ms < 1000 ? `${format(ms)} ${tr("ms")}` : `${format(ms / 1000)} ${tr("s").trim()}`);
  return (
    <section className="mx-4 mt-4 space-y-2 rounded-xl bg-[var(--bg2)] p-4 text-xs text-[var(--muted)] tabular-nums">
      <div className="flex justify-between gap-2 text-sm font-semibold text-[var(--text)]">
        <h3>{tr(git ? "gitConfirmed" : "relayConfirmed")}</h3>
        <span className="shrink-0 whitespace-nowrap">{percent}%</span>
      </div>
      <progress
        className="j-relay-progress block h-2 w-full overflow-hidden rounded-full"
        aria-label={tr(git ? "gitConfirmed" : "relayConfirmed")}
        max={p.total}
        value={p.confirmed}
      />
      <div className="flex flex-wrap justify-between gap-1">
        <span>{tr("handoffBytes", format(p.confirmed), format(p.total))}</span>
        <time>{time(p.updated_at)}</time>
      </div>
      {p.resumed_at === p.total ? (
        <p className="font-semibold text-[var(--text)]">{tr(git ? "gitReused" : "relayReused")}</p>
      ) : p.pass_estimate_ms != null ? (
        <div className="flex flex-wrap justify-between gap-x-4 gap-y-1 text-[var(--text)]">
          <span>{tr("relayPassEstimate", duration(p.pass_estimate_ms))}</span>
          {p.remaining_ms === 0 && p.pass_elapsed_ms != null ? (
            <strong>{tr("relayPassElapsed", duration(p.pass_elapsed_ms))}</strong>
          ) : active && p.remaining_ms != null ? (
            <strong>{tr("relayRemaining", duration(p.remaining_ms))}</strong>
          ) : null}
        </div>
      ) : null}
      {(p.manifests > 1 || p.resumed_at > 0) && <p>{tr("relayResume", p.manifests, format(p.resumed_at))}</p>}
      {p.rtt_us !== null && p.bytes_per_second !== null && (
        <p>{tr("nodeLink", format(p.rtt_us / 1000), format(p.bytes_per_second / 1024))}</p>
      )}
      {p.estimate_ms !== null && (active || p.elapsed_ms !== null) && (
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
  admin,
  Chip,
}: {
  api: Api;
  id: string;
  servers: { id: string; name: string }[];
  admin: boolean;
  Chip: ComponentType<{ value: string }>;
}) {
  const { tr, term, time } = useLanguage();
  const errorText = useErrorText();
  const [item, setItem] = useState<Detail>();
  const [error, setError] = useState<Error>();
  const [revision, refresh] = useState(0);
  const [verified, setVerified] = useState(-1);
  const locked = !!error || verified !== revision;
  const polling = useRef<AbortController | null>(null);
  const accepted = useRef<Detail | null>(null);
  function reload() {
    polling.current?.abort();
    refresh((n) => n + 1);
  }
  async function submit(action: Action) {
    if (!item || !admin || locked || !polling.current || polling.current.signal.aborted) return;
    // Invalidate outstanding GETs before the POST, including a timer about to fire.
    polling.current.abort();
    setVerified(-1);
    try {
      const receipt = await submitAction(api, item, action);
      accepted.current = receipt;
      setItem(receipt);
    } catch (e) {
      if (denied(e)) {
        setItem(undefined);
        setError(asError(e));
        return;
      }
      reload();
      throw e;
    }
    reload();
  }
  useEffect(() => {
    const controller = new AbortController();
    polling.current = controller;
    let timer: number | undefined;
    let active = revision > 0;
    async function read() {
      if (controller.signal.aborted) return;
      try {
        const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]);
        const next = await api<Detail>(`/api/v1/deployments/${encodeURIComponent(id)}`, { signal }, 200);
        signal.throwIfAborted();
        const receipt = accepted.current;
        if (
          !validDetail(next, id) ||
          (receipt &&
            (next.server_id !== receipt.server_id ||
              next.revision !== receipt.revision ||
              next.release_phase === "awaiting_approval" ||
              (receipt.release_phase === "finished" &&
                (next.release_phase !== "finished" || next.state !== receipt.state))))
        )
          throw new MessageError("couldNotLoadDataTryAgain");
        setItem(next);
        setVerified(revision);
        setError(undefined);
        active = ["awaiting_approval", "queued", "deploying", "verifying"].includes(next.state);
      } catch (e) {
        if (controller.signal.aborted) return;
        if (denied(e)) {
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
            <button
              className="j-btn min-h-11"
              onClick={() => {
                setError(undefined);
                reload();
              }}
            >
              {tr("retry")}
            </button>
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
                <Chip value={item.release_phase === "inspection" ? "NeedsHuman" : item.state} />
              </span>
            </div>
            {item.release_phase === "awaiting_approval" && (
              <Approval
                key={JSON.stringify([item.server_id, item.revision])}
                submit={submit}
                admin={admin}
                locked={locked}
                item={item}
              />
            )}
            {item.release_phase === "inspection" && (
              <Inspection
                key={JSON.stringify([item.server_id, item.revision])}
                submit={submit}
                admin={admin}
                locked={locked}
                item={item}
              />
            )}
            {admin &&
              !locked &&
              item.run_id &&
              item.release_phase === "finished" &&
              item.health === "failed" &&
              (item.state === "rolled_back" || item.state === "failed") && (
                <DeploymentFollowUp
                  key={JSON.stringify([
                    item.id,
                    item.run_id,
                    item.server_id,
                    item.revision,
                    item.rollback_revision,
                    item.state,
                  ])}
                  api={api}
                  item={item}
                />
              )}
            {admin &&
              !locked &&
              item.id === id &&
              item.release_phase === "finished" &&
              item.transport !== null &&
              canCompareRollback(item) && <RollbackChanges api={api} item={item} />}
            {(Object.hasOwn(item, "site_reader") ? item.site_reader === true : admin) &&
              !locked &&
              item.id === id &&
              item.run_id?.trim() &&
              item.release_phase === "finished" &&
              item.state === "succeeded" &&
              item.health === "healthy" && (
                <DeploymentSites
                  key={JSON.stringify([item.id, item.run_id, item.server_id, item.revision])}
                  api={api}
                  item={item}
                  reader={!admin}
                />
              )}
            {item.retry && <RetryNotice retry={item.retry} executing={item.release_phase === "executing"} />}
            {item.port_audit && (!item.port_audit.complete || item.port_audit.exposed > 0) && (
              <aside role="status" className="mx-4 mt-4 space-y-1 rounded-xl bg-[var(--warn-soft)] p-4 text-sm">
                <h3 className="font-semibold">{tr(item.port_audit.block ? "portAuditBlocked" : "portAudit")}</h3>
                {item.port_audit.exposed > 0 && <p>{tr("portExposed", item.port_audit.exposed)}</p>}
                {!item.port_audit.complete && <p>{tr("portAuditIncomplete")}</p>}
              </aside>
            )}
            {item.transfer && (
              <Transfer
                progress={item.transfer}
                git={item.transport === "git-build"}
                active={item.release_phase === "transferring" && !item.retry}
              />
            )}
            <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-4 p-5 text-sm [&_dd]:wrap-anywhere [&_dt]:text-[var(--muted)]">
              {item.transport && (
                <>
                  <dt>{tr("releaseTransport")}</dt>
                  <dd>{tr(item.transport === "git-build" ? "gitTransport" : "relayTransport")}</dd>
                </>
              )}
              {item.release_phase &&
                item.release_phase !== "finished" &&
                item.release_phase !== "inspection" &&
                item.release_phase !== "awaiting_approval" && (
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
