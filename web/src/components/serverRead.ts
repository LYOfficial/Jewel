// SPDX-License-Identifier: GPL-3.0-or-later
import { MessageError, parseDate } from "../i18n";
import type { Api, Probe, Server } from "./JewelApp";
import type { DiskSample } from "./NodeDisk";

export function count(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

// Older probes may omit optional measurements. A present but malformed
// measurement must not become a zero reading or a successful cleanup.
export function validDisk(sample: DiskSample) {
  if (!sample || typeof sample !== "object" || Array.isArray(sample)) return false;
  const { disk_available_bytes: free, disk_total_bytes: total, workspace_cleanup: cleanup } = sample;
  const { artifact_quota: quota, build_cache: cache } = sample;
  return (
    (free == null || count(free)) &&
    (total == null || (count(total) && (free == null || free <= total))) &&
    (quota == null ||
      ((quota.limit_bytes === null || count(quota.limit_bytes)) &&
        (quota.used_bytes === null || count(quota.used_bytes)))) &&
    (cache == null ||
      (typeof cache === "object" &&
        ("unknown" in cache
          ? cache.unknown === true && !("bytes" in cache || "idle_bytes" in cache)
          : count(cache.bytes) && count(cache.idle_bytes) && cache.idle_bytes <= cache.bytes))) &&
    (cleanup == null ||
      (typeof cleanup === "object" &&
        ("failed" in cleanup
          ? cleanup.failed === true && !("removed" in cleanup || "errors" in cleanup || "pressure" in cleanup)
          : count(cleanup.removed) && count(cleanup.errors) && typeof cleanup.pressure === "boolean")))
  );
}

const workerReleases = {
  ubuntu_22_04: "Ubuntu 22.04",
  ubuntu_24_04: "Ubuntu 24.04",
  debian_12: "Debian 12",
};
export type WorkerRelease = keyof typeof workerReleases;

export function workerReleaseName(release?: WorkerRelease) {
  return typeof release === "string" && Object.hasOwn(workerReleases, release) ? workerReleases[release] : undefined;
}

export function validProbe({ node, link }: Probe) {
  if (!validDisk(node)) return false;
  const checks = node.worker_checks;
  return (
    typeof node.os === "string" &&
    !!node.os &&
    typeof node.arch === "string" &&
    !!node.arch &&
    (node.version == null || typeof node.version === "string") &&
    (node.parallelism == null || count(node.parallelism)) &&
    (node.memory_total_bytes == null || count(node.memory_total_bytes)) &&
    [
      node.git,
      node.docker,
      node.podman,
      node.bubblewrap,
      node.agent_runtime,
      node.user_namespace,
      node.systemd_user,
    ].every((flag) => flag == null || typeof flag === "boolean") &&
    (checks == null ||
      ([checks.root, checks.bwrap, checks.prlimit, checks.git].every((flag) => typeof flag === "boolean") &&
        (!("release" in checks) || workerReleaseName(checks.release) !== undefined) &&
        (!("bwrap_size" in checks) || (checks.bwrap === true && typeof checks.bwrap_size === "boolean")) &&
        ["unavailable", "outdated", "failed", "ready"].includes(checks.python))) &&
    node.reserve_bytes === undefined &&
    (link == null || (count(link.rtt_us) && count(link.bytes_per_second)))
  );
}

function validRow(row: Server) {
  if (!row || typeof row.id !== "string" || !row.id || typeof row.labels !== "string") return false;
  let labels: unknown;
  try {
    labels = JSON.parse(row.labels);
  } catch {
    return false;
  }
  const { node_upload: upload, permissions, last_probe: probe } = row;
  return (
    [row.name, row.host, row.user, row.region, row.status, row.host_key_fingerprint].every(
      (v) => typeof v === "string",
    ) &&
    ["worker", "deploy", "trusted"].includes(row.role) &&
    count(row.port) &&
    row.port > 0 &&
    row.port <= 65535 &&
    count(row.capacity) &&
    row.capacity > 0 &&
    [0, 1].includes(row.host_key_confirmed) &&
    Array.isArray(labels) &&
    labels.every((v) => typeof v === "string") &&
    (row.probed_at == null || (typeof row.probed_at === "string" && Number.isFinite(+parseDate(row.probed_at)))) &&
    (permissions == null ||
      (typeof permissions.user_id === "string" &&
        !!permissions.user_id &&
        [permissions.manage, permissions.operate, permissions.can_use, permissions.deploy].every(
          (v) => typeof v === "boolean",
        ))) &&
    (probe == null || validProbe(probe)) &&
    (upload == null ||
      (typeof upload.updating === "boolean" &&
        count(upload.elapsed_seconds) &&
        count(upload.total) &&
        upload.total > 0 &&
        count(upload.received) &&
        (upload.reused === undefined ||
          (count(upload.reused) &&
            upload.reused % 262144 === 0 &&
            upload.reused < upload.total &&
            upload.reused <= upload.received)) &&
        upload.received <= upload.total))
  );
}

export function validServers(items: Server[]) {
  return Array.isArray(items) && items.every(validRow) && new Set(items.map((s) => s.id)).size === items.length;
}

// Server pool refreshes and storage links both replace the shared list. Only
// publish a complete response, including during a node transfer.
export async function readServers(api: Api, signal: AbortSignal) {
  const result = await api<{ items: Server[] }>("/api/v1/servers", { signal }, 200);
  signal.throwIfAborted();
  const items = result?.items;
  if (!validServers(items)) throw new MessageError("couldNotLoadDataTryAgain");
  return items;
}
