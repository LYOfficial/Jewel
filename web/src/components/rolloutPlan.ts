// SPDX-License-Identifier: GPL-3.0-or-later
import type { NodeUpdate, Probe, Server } from "./JewelApp";

export const maxWorkers = 8;
export type Plan = { worker: Server; update: NodeUpdate };
export type Phase = "checking" | "current" | "planned" | "applying" | "verifying" | "verified";
export class RolloutIssue extends Error {
  reason: "target" | "version" | "capabilities";
  constructor(reason: RolloutIssue["reason"]) {
    super(reason);
    this.reason = reason;
  }
}

export function validNodeUpdate(next: NodeUpdate) {
  if (
    !next || typeof next !== "object" || Array.isArray(next) ||
    (next.arch !== "x86_64" && next.arch !== "aarch64") ||
    ![next.installed_sha256, next.bundled_sha256].every(
      (hash) => typeof hash === "string" && /^[0-9a-f]{64}$/.test(hash),
    )
  )
    return false;
  if (!("resume" in next)) return Object.keys(next).length === 3;
  const { resume } = next;
  if (!resume || typeof resume !== "object" || Array.isArray(resume)) return false;
  const { verified_bytes: verified, total_bytes: total } = resume;
  return (
    Object.keys(next).length === 4 &&
    next.installed_sha256 !== next.bundled_sha256 &&
    Object.keys(resume).length === 2 &&
    Number.isSafeInteger(verified) && verified > 0 && verified % 262144 === 0 &&
    Number.isSafeInteger(total) && verified < total && total <= 67108864
  );
}

export function eligibleWorker(row: Server) {
  return (
    (row.role === "worker" || row.role === "trusted") && row.status === "ready" &&
    row.host_key_confirmed === 1 && !!row.host_key_fingerprint.trim() &&
    row.last_probe?.node.os === "linux" && !row.node_upload
  );
}

export function checkWorker(worker: Server, rows: Server[]) {
  const live = rows.find((s) => s.id === worker.id);
  if (
    !live || !eligibleWorker(live) ||
    live.name !== worker.name || live.host !== worker.host || live.user !== worker.user ||
    live.port !== worker.port || live.role !== worker.role ||
    live.host_key_fingerprint !== worker.host_key_fingerprint ||
    rows.some((s) => s.id !== worker.id && s.status !== "revoked" && s.host_key_fingerprint === worker.host_key_fingerprint)
  ) throw new RolloutIssue("target");
  return live;
}

export function needsUpdate({ update }: Plan) {
  return update.installed_sha256 !== update.bundled_sha256;
}

type Rollout = {
  signal: AbortSignal;
  current: () => Promise<Server[]>;
  compare: (worker: Server) => Promise<NodeUpdate>;
  apply: (item: Plan) => Promise<Probe>;
  phase: (worker: Server, phase: Phase) => void;
};

function capabilities(worker: Server, after: Probe) {
  const old = worker.last_probe?.node;
  const keys = worker.role === "trusted"
    ? (["job_sandbox", "job_deadline", "job_env_pipe"] as const)
    : (["job_sandbox", "job_deadline", "agent_sandbox"] as const);
  if (keys.some((key) => old?.[key] === 1 && after.node[key] !== 1))
    throw new RolloutIssue("capabilities");
}

// No retries. A lost final receipt may still mean that the remote file
// changed. Stop before contacting the next host and require a new comparison.
export async function rollWorkers(plan: Plan[], { signal, current, compare, apply, phase }: Rollout) {
  const identities = new Set(plan.map(({ worker }) => worker.id));
  const pins = new Set(plan.map(({ worker }) => worker.host_key_fingerprint));
  if (!plan.length || plan.length > maxWorkers || plan.length !== identities.size || plan.length !== pins.size ||
      plan.some(({ worker, update }) => !eligibleWorker(worker) || !validNodeUpdate(update)))
    throw new RolloutIssue("target");
  for (const entry of plan.filter(needsUpdate)) {
    const { worker, update } = entry;
    signal.throwIfAborted();
    phase(worker, "checking");
    const live = checkWorker(worker, await current());
    signal.throwIfAborted();
    phase(worker, "applying");
    const receipt = await apply(entry);
    signal.throwIfAborted();
    phase(worker, "verifying");
    if (receipt.node.os !== "linux" || receipt.node.arch !== update.arch) throw new RolloutIssue("target");
    capabilities(worker, receipt);
    capabilities(live, receipt);
    const result = await compare(worker);
    signal.throwIfAborted();
    if (!validNodeUpdate(result) || result.arch !== update.arch ||
        result.installed_sha256 !== update.bundled_sha256 || result.bundled_sha256 !== update.bundled_sha256)
      throw new RolloutIssue("version");
    phase(worker, "verified");
  }
}
