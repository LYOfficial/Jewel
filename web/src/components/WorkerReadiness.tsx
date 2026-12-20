// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useState } from "react";
import { useLanguage } from "../i18n";
import type { Api } from "./JewelApp";
import { count } from "./serverRead";

const reasons = {
  not_ready: "workerPending",
  unconfirmed: "awaitingVerification",
  duplicate_pin: "workerPin",
  missing_key: "workerKey",
  sandbox: "nodeSandbox",
  deadline: "nodeDeadline",
  env_pipe: "nodeEnvPipe",
  trust: "workerTrust",
  busy: "workerBusy",
  ready: null,
} as const;

type Snapshot = {
  workers: number;
  trusted: number;
  items: {
    id: string;
    name: string;
    role: "worker" | "trusted";
    free_slots: number;
    reason: keyof typeof reasons;
  }[];
};

function validSnapshot(data: Snapshot) {
  if (!Array.isArray(data?.items)) return false;
  const ids = new Set<string>();
  const ready = { worker: 0, trusted: 0 };
  for (const item of data.items) {
    if (
      typeof item?.id !== "string" ||
      !item.id ||
      ids.has(item.id) ||
      typeof item.name !== "string" ||
      !item.name ||
      (item.role !== "worker" && item.role !== "trusted") ||
      typeof item.reason !== "string" ||
      !Object.hasOwn(reasons, item.reason) ||
      !count(item.free_slots) ||
      (item.reason === "ready" ? item.free_slots === 0 : item.free_slots !== 0)
    )
      return false;
    ids.add(item.id);
    if (item.reason === "ready") ready[item.role]++;
  }
  return ready.worker === data.workers && ready.trusted === data.trusted;
}

export default function WorkerReadiness({ api }: { api: Api }) {
  const { tr, term } = useLanguage();
  const [attempt, setAttempt] = useState(0);
  const [result, setResult] = useState<Snapshot | "loading" | "failed">("loading");
  useEffect(() => {
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]);
    async function read() {
      try {
        const data = await api<Snapshot>("/api/v1/servers/worker-readiness", { signal, cache: "no-store" }, 200);
        signal.throwIfAborted();
        setResult(validSnapshot(data) ? data : "failed");
      } catch {
        if (!controller.signal.aborted) setResult("failed");
      }
    }
    void read();
    return () => controller.abort();
  }, [api, attempt]);

  function goal(label: string, available: number, target: number) {
    return (
      <div className="flex flex-wrap items-center gap-2">
        <strong>{label}</strong>
        {tr("workerGoal", available, target)}
        {available < target && <span className="j-chip j-chip-warn">{tr("workerGap", target - available)}</span>}
      </div>
    );
  }

  return (
    <div className="space-y-3 tabular-nums">
      <div className="flex flex-wrap items-center justify-between gap-2">
        {result === "loading" ? (
          <p role="status">{tr("loadingDetails")}</p>
        ) : result === "failed" ? (
          <p role="alert" className="text-[var(--bad)]">
            {tr("couldNotLoadDataTryAgain")}
          </p>
        ) : (
          <div
            role="status"
            data-worker-summary
            data-workers={result.workers}
            data-trusted={result.trusted}
            className="flex flex-wrap gap-x-6 gap-y-2"
          >
            {goal(tr("workerStandard"), result.workers, 2)}
            {goal(tr("trustedWorker"), result.trusted, 1)}
          </div>
        )}
        <button
          type="button"
          className="j-btn min-h-11 min-w-11 aria-disabled:opacity-50"
          data-worker-readiness-refresh
          aria-disabled={result === "loading"}
          onClick={() => {
            if (result === "loading") return;
            setResult("loading");
            setAttempt((n) => n + 1);
          }}
        >
          {tr(result === "failed" ? "retry" : "refresh")}
        </button>
      </div>
      {typeof result === "object" && (
        <>
          <p className="text-xs leading-relaxed text-[var(--muted)]">{tr("workerHint")}</p>
          <ul className="text-xs">
            {result.items.map(({ id, name, role, reason, free_slots }) => (
              <li
                key={id}
                data-worker-id={id}
                data-reason={reason}
                data-free-slots={free_slots}
                className="j-divider grid grid-cols-2 items-center gap-x-3 gap-y-1 border-t py-2 sm:grid-cols-4"
              >
                <strong>{name}</strong>
                <span>{tr(role === "worker" ? "workerStandard" : "trustedWorker")}</span>
                <span className={reason === "ready" ? "text-[var(--ok)]" : "text-[var(--warn)]"}>
                  {reason === "ready" ? term(reason) : tr(reasons[reason])}
                  {reason === "sandbox" || reason === "deadline" || reason === "env_pipe"
                    ? ` · ${tr("nodeNotDetected")}`
                    : null}
                </span>
                <span className="sm:text-right">{tr("freeSlots", free_slots)}</span>
              </li>
            ))}
          </ul>
        </>
      )}
    </div>
  );
}
