// SPDX-License-Identifier: GPL-3.0-or-later
import { useLanguage } from "../i18n";

export type DiskSample = {
  disk_available_bytes?: number | null;
  disk_total_bytes?: number | null;
  workspace_cleanup?: { failed: true } | { removed: number; errors: number; pressure: boolean } | null;
};

const GiB = 2 ** 30;

export function NodeDisk({ sample, history = false }: { sample: DiskSample; history?: boolean }) {
  const { tr, locale } = useLanguage();
  const { disk_available_bytes: free, disk_total_bytes: total, workspace_cleanup: cleanup } = sample;
  const measured = typeof free === "number" && free >= 0;
  const capacity = measured && typeof total === "number" && total > 0 && total >= free;
  const critical = measured && free < GiB;
  const low = measured && (free < 2 * GiB || (capacity && free < total / 10));
  const failed = cleanup && "failed" in cleanup;
  const pressure = cleanup && !failed && cleanup.pressure;
  const format = (n: number) => (n / GiB).toLocaleString(locale, { maximumFractionDigits: 2 });
  if (!measured && !cleanup) return null;
  return (
    <div className="space-y-1 text-xs tabular-nums">
      {measured && (
        <div className="flex flex-wrap items-baseline justify-between gap-x-2">
          {!history && <b>{tr("nodeDisk")}</b>}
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
          aria-label={tr("nodeDisk")}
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
          {tr(critical ? "diskCritical" : low ? "diskLow" : "workspacePressure")}
        </p>
      )}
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
