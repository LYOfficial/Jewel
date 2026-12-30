// SPDX-License-Identifier: GPL-3.0-or-later
import { useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { ApiError, asError, MessageError, useFeedback, useLanguage, type Message } from "../i18n";
import type { Api, NodeUpdate, Probe, ProbeAction, Server } from "./JewelApp";
import { readServers } from "./serverRead";
import { sessionToken } from "./session";
import {
  checkWorker, eligibleWorker, maxWorkers, needsUpdate, rollWorkers, RolloutIssue,
  validNodeUpdate, type Phase, type Plan,
} from "./rolloutPlan";

const button = "j-btn min-h-11 !h-auto !whitespace-normal";
const phases: Record<Phase, Message> = {
  checking: "checking",
  current: "nodeMatches",
  planned: "rolloutPlanned",
  applying: "nodeUpdating",
  verifying: "rolloutVerifying",
  verified: "rolloutVerified",
};
type Props = {
  api: Api;
  servers: Server[];
  blocked: string[];
  onProbe: (id: string, action: ProbeAction) => Promise<Probe>;
  close: () => void;
  progress: (upload: NonNullable<Server["node_upload"]>) => ReactNode;
};
type Row = { worker: Server; phase?: Phase; update?: NodeUpdate };

export default function WorkerRollout({ api, servers, blocked, onProbe, close, progress }: Props) {
  const { tr, term } = useLanguage();
  const dialog = useRef<HTMLDialogElement>(null);
  const request = useRef<AbortController | null>(null);
  const [rows, setRows] = useState<Row[]>([]);
  const [plan, setPlan] = useState<Plan[]>();
  const [failure, setFailure] = useFeedback();
  const [state, setState] = useState<"idle" | "preview" | "applying" | "stopped" | "done" | "failed">("idle");
  const [stopping, setStopping] = useState(false);
  const busy = state === "preview" || state === "applying";
  const changes = plan?.filter(needsUpdate) ?? [];

  useLayoutEffect(() => {
    const el = dialog.current!;
    el.showModal();
    function stop() {
      if (request.current) {
        setStopping(true);
        request.current.abort();
      }
    }
    const visibility = () => { if (document.hidden) stop(); };
    const changed = (event: StorageEvent) => {
      if (event.key === null || event.key === "jewel_token") stop();
    };
    document.addEventListener("visibilitychange", visibility);
    window.addEventListener("pagehide", stop);
    window.addEventListener("offline", stop);
    window.addEventListener("storage", changed);
    return () => {
      request.current?.abort();
      request.current = null;
      el.close();
      document.removeEventListener("visibilitychange", visibility);
      window.removeEventListener("pagehide", stop);
      window.removeEventListener("offline", stop);
      window.removeEventListener("storage", changed);
    };
  }, []);

  function reset() {
    setRows([]);
    setPlan(undefined);
    setState("idle");
    setFailure("");
  }
  async function run(approved?: Plan[]) {
    if (request.current || !rows.length || rows.length > maxWorkers || document.hidden) return;
    if (approved && (!changes.length || !window.confirm(tr("rolloutConfirm", changes.map((item) => item.worker.name).join(", "))))) return;
    const controller = new AbortController();
    request.current = controller;
    const { signal } = controller;
    setPlan(undefined);
    setStopping(false);
    setFailure("");
    setState(approved ? "applying" : "preview");
    function phase(worker: Server, phase: Phase, update?: NodeUpdate) {
      setRows((old) => old.map((r) => r.worker.id === worker.id ? { worker, phase, update: update ?? r.update } : r));
    }
    try {
      const token = sessionToken();
      function check() {
        if (!token || token !== sessionToken()) throw new MessageError("sessionChanged");
        if (!navigator.onLine || document.hidden) controller.abort();
        signal.throwIfAborted();
      }
      async function current() {
        check();
        const live = await readServers(api, AbortSignal.any([signal, AbortSignal.timeout(12000)]));
        check();
        return live;
      }
      async function compare(worker: Server) {
        check();
        const next = await api<NodeUpdate>(`/api/v1/servers/${encodeURIComponent(worker.id)}/node-update`, {
          method: "POST",
          body: JSON.stringify({ action: "check" }),
          signal: AbortSignal.any([signal, AbortSignal.timeout(45000)]),
          cache: "no-store", redirect: "error",
        }, 200);
        check();
        if (!validNodeUpdate(next)) throw new ApiError("node_check_invalid", 502);
        return next;
      }
      if (!approved) {
        const live = await current();
        const next: Plan[] = [];
        for (const row of rows) {
          const worker = checkWorker(row.worker, live);
          phase(worker, "checking");
          const update = await compare(worker);
          const item = { worker, update };
          next.push(item);
          phase(worker, needsUpdate(item) ? "planned" : "current", update);
        }
        check();
        setPlan(next);
        setState("idle");
      } else {
        await rollWorkers(approved, {
          current, compare, phase, signal,
          apply: ({ worker, update }) => {
            check();
            return onProbe(worker.id, { kind: "rollout", worker, update });
          },
        });
        check();
        setState("done");
      }
    } catch (cause) {
      if (request.current !== controller) return;
      setState(signal.aborted ? "stopped" : "failed");
      if (!signal.aborted) setFailure(
        cause instanceof RolloutIssue
          ? cause.reason === "capabilities" ? "rolloutCapabilities" : cause.reason === "version" ? "rolloutVersion" : "rolloutTarget"
          : asError(cause),
      );
    } finally {
      if (request.current === controller) request.current = null;
    }
  }
  const choosing = !plan && state === "idle";
  const choices = servers.filter((s) => eligibleWorker(s) && !blocked.includes(s.id));
  const stale = rows.some(({ worker }) => !choices.some((s) => s.id === worker.id && s.host_key_fingerprint === worker.host_key_fingerprint));
  const active = rows.find((r) => r.phase === "checking" || r.phase === "applying" || r.phase === "verifying");

  return (
    <dialog ref={dialog} aria-label={tr("workerRollout")} onCancel={(e) => { e.preventDefault(); if (!busy) close(); }}
      className="m-auto flex max-h-[90dvh] w-[700px] max-w-[96vw] flex-col rounded-2xl border border-[var(--line)] bg-[var(--card)] text-sm text-[var(--text)] shadow-xl backdrop:bg-black/40">
      <header className="flex items-center justify-between gap-3 border-b border-[var(--line)] px-4 py-3">
        <h2 className="text-base font-bold">{tr("workerRollout")}</h2>
        <button className={button} onClick={close}>{tr("close")}</button>
      </header>
      <div className="min-h-0 space-y-3 overflow-y-auto p-4 wrap-anywhere">
        <p className="j-muted text-xs leading-5">{tr("rolloutHint", maxWorkers)}</p>
        {choosing ? choices.map((worker) => {
          const selected = rows.some((r) => r.worker.id === worker.id);
          return (
            <label key={worker.id} className="flex min-h-11 cursor-pointer items-center gap-3 rounded-lg border border-[var(--line)] p-3">
              <input type="checkbox" checked={selected} disabled={!selected && rows.length >= maxWorkers}
                onChange={() => setRows(selected ? rows.filter((r) => r.worker.id !== worker.id) : [...rows, { worker }])} />
              <span className="min-w-0">
                <b>{worker.name}</b> · {term(worker.role)} · {worker.last_probe?.node.arch}
                <code className="j-muted block text-xs">{worker.user}@{worker.host}:{worker.port}</code>
              </span>
            </label>
          );
        }) : rows.map(({ worker, phase, update }, index) => {
          const upload = servers.find((s) => s.id === worker.id)?.node_upload;
          const unfinished = phase === "applying" || phase === "verifying" || phase === "checking";
          return (
            <section key={worker.id} data-rollout-worker={worker.id} className="space-y-2 rounded-lg border border-[var(--line)] p-3 text-xs">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <b className="text-sm">{index + 1}. {worker.name} · {term(worker.role)}</b>
                <strong className={phase === "verified" ? "text-[var(--ok)]" : "text-[var(--brand)]"}>
                  {tr(!busy && unfinished ? "rolloutUnverified" : phase ? phases[phase] : "rolloutWaiting")}
                </strong>
              </div>
              <code className="block">{worker.user}@{worker.host}:{worker.port} · {update?.arch ?? worker.last_probe?.node.arch}</code>
              <code className="j-muted block break-all">{worker.host_key_fingerprint}</code>
              {update && (
                <>
                  <p>{tr("rolloutBefore")} <code className="block select-all break-all">{update.installed_sha256}</code></p>
                  {update.installed_sha256 !== update.bundled_sha256 && (
                    <p>{tr("bundledNodeHash")} <code className="block select-all break-all">{update.bundled_sha256}</code></p>
                  )}
                  {phase === "planned" && update.resume && (
                    <p>{tr("nodeResumeVerified", update.resume.verified_bytes, update.resume.total_bytes)}</p>
                  )}
                </>
              )}
              {phase === "applying" && upload && progress(upload)}
            </section>
          );
        })}
      </div>
      <footer className="space-y-2 border-t border-[var(--line)] p-4 wrap-anywhere">
        {(failure || state === "stopped" || (state === "idle" && stale)) && (
          <p role="alert" className="text-[var(--bad)]">
            {active && <strong>{active.worker.name} · </strong>}
            {state === "idle" ? tr("rolloutTarget") : [failure, tr("rolloutStopped")].join(" ")}
          </p>
        )}
        <div className="flex flex-wrap items-center justify-end gap-2">
          <span role="status" className="mr-auto text-xs">
            {busy && active && <strong>{active.worker.name} · </strong>}
            {busy ? tr(stopping ? "rolloutStopping" : active?.phase ? phases[active.phase] : "checking")
              : state === "done" ? tr("rolloutDone", rows.filter((r) => r.phase === "verified").length)
              : plan ? tr("rolloutCount", changes.length, plan.length) : choosing ? tr("rolloutSelected", rows.length, maxWorkers) : ""}
          </span>
          {busy ? (
            <button className={button} disabled={stopping} onClick={() => { setStopping(true); request.current?.abort(); }}>
              {tr("rolloutStop")}
            </button>
          ) : (
            <>
              {(!choosing || stale) && <button className={button} onClick={reset}>{tr("rolloutReset")}</button>}
              {(choosing || !!changes.length) && (
                <button className={`${button} j-btn-primary`} disabled={!rows.length || stale} onClick={() => void run(plan)}>
                  {tr(plan ? "rolloutApply" : "rolloutPreview")}
                </button>
              )}
            </>
          )}
        </div>
      </footer>
    </dialog>
  );
}
