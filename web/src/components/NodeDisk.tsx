// SPDX-License-Identifier: GPL-3.0-or-later
import { useLanguage } from "../i18n";

export type DiskSample = {
  disk_available_bytes?: number | null;
  disk_total_bytes?: number | null;
  reserve_bytes?: number;
  artifact_quota?: { used_bytes: number | null; limit_bytes: number | null } | null;
  build_cache?: { unknown: true } | { bytes: number; idle_bytes: number } | null;
  workspace_cleanup?: { failed: true } | { removed: number; errors: number; pressure: boolean } | null;
};

const GiB = 2 ** 30;

function formatBytes(n: number, locale: string) {
  const unit = n >= GiB ? GiB : n >= 2 ** 20 ? 2 ** 20 : 1024;
  const value = (n / unit).toLocaleString(locale, { maximumFractionDigits: 2 });
  return `${value} ${unit === GiB ? "GiB" : unit === 1024 ? "KiB" : "MiB"}`;
}

function BuildCache({ cache }: { cache: NonNullable<DiskSample["build_cache"]> }) {
  const { tr, locale } = useLanguage();
  if ("unknown" in cache) return <p className="text-[var(--muted)]">{tr("cacheUnknown")}</p>;
  return (
    <div className="flex flex-wrap justify-between gap-x-2 text-[var(--muted)]">
      <span>{tr("cacheUsage", formatBytes(cache.bytes, locale), formatBytes(cache.idle_bytes, locale))}</span>
      {cache.idle_bytes >= 8 * GiB && <b className="text-[var(--warn)]">{tr("cacheHigh")}</b>}
    </div>
  );
}

function ArtifactUsage({ quota }: { quota: NonNullable<DiskSample["artifact_quota"]> }) {
  const { tr, locale } = useLanguage();
  const { used_bytes: used, limit_bytes: limit } = quota;
  if (limit == null || limit <= 0) return <p className="text-[var(--bad)]">{tr("quotaInvalid")}</p>;
  if (used == null || used < 0) return <p className="text-[var(--muted)]">{tr("quotaUnknown")}</p>;
  const full = used >= limit;
  const low = used * 10 >= limit * 9;
  return (
    <div className="flex flex-wrap justify-between gap-x-2 text-[var(--muted)]">
      <span>{tr("quotaUsed", formatBytes(used, locale), formatBytes(limit, locale))}</span>
      {low && (
        <b className={full ? "text-[var(--bad)]" : "text-[var(--warn)]"}>{tr(full ? "quotaFull" : "quotaLow")}</b>
      )}
    </div>
  );
}

export function NodeDisk({ sample, history = false }: { sample: DiskSample; history?: boolean }) {
  const { tr, locale } = useLanguage();
  const { disk_available_bytes: free, disk_total_bytes: total, workspace_cleanup: cleanup } = sample;
  const measured = typeof free === "number" && free >= 0;
  const capacity = measured && typeof total === "number" && total > 0 && total >= free;
  const controller = sample.reserve_bytes !== undefined;
  const label = tr(controller ? "dataDisk" : "nodeDisk");
  const critical = measured && free < (sample.reserve_bytes ?? GiB);
  const low = measured && (critical || free < 2 * GiB || (capacity && free < total / 10));
  const failed = cleanup && "failed" in cleanup;
  const pressure = cleanup && !failed && cleanup.pressure;
  const format = (n: number) => (n / GiB).toLocaleString(locale, { maximumFractionDigits: 2 });
  if (!measured && !cleanup && !sample.artifact_quota && !sample.build_cache) return null;
  return (
    <div className="space-y-1 text-xs tabular-nums">
      {measured && (
        <div className="flex flex-wrap items-baseline justify-between gap-x-2">
          {!history && !controller && <b>{label}</b>}
          <span className="text-[var(--muted)]">
            {capacity
              ? tr("diskCapacity", `${format(free)} GiB`, `${format(total)} GiB`)
              : tr("probeFreeDisk", format(free))}
          </span>
        </div>
      )}
      {capacity && !history && (
        <div
          role="meter"
          aria-label={label}
          aria-valuemin={0}
          aria-valuemax={total}
          aria-valuenow={free}
          aria-valuetext={tr("probeFreeDisk", format(free))}
          className="h-1.5 overflow-hidden rounded-full bg-[var(--line)]"
        >
          <div
            className="h-full rounded-full"
            style={{
              width: `${(100 * free) / total}%`,
              background: `var(--${critical ? "bad" : low ? "warn" : "ok"})`,
            }}
          />
        </div>
      )}
      {(low || pressure) && (
        <p className={critical ? "text-[var(--bad)]" : "text-[var(--warn)]"}>
          {tr(critical ? (controller ? "dataReserveLow" : "diskCritical") : low ? "diskLow" : "workspacePressure")}
        </p>
      )}
      {sample.artifact_quota && <ArtifactUsage quota={sample.artifact_quota} />}
      {sample.build_cache && <BuildCache cache={sample.build_cache} />}
      {cleanup &&
        (failed ? (
          <p className="text-[var(--bad)]">{tr("cleanupFailed")}</p>
        ) : (
          <p className={cleanup.errors ? "text-[var(--bad)]" : "text-[var(--muted)]"}>
            {tr("cleanupResult", cleanup.removed, cleanup.errors)}
          </p>
        ))}
    </div>
  );
}
