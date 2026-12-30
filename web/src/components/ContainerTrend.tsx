// SPDX-License-Identifier: GPL-3.0-or-later
import { useState } from "react";
import { useLanguage } from "../i18n";
import { trendPoints, type Sample } from "./containerMetrics";

const series = {
  cpu: ["cpu"],
  memory: ["memory"],
  network: ["rx", "tx"],
  disk: ["read", "write"],
} as const;
type Metric = keyof typeof series;
const metrics = Object.keys(series) as Metric[];
const colors = ["var(--brand)", "var(--warn)"];
const button = "j-btn j-btn-sm min-h-11 min-w-11";

export function ContainerTrend({ items, bytes }: { items: Sample[]; bytes: (n: number | null) => string }) {
  const { tr } = useLanguage();
  const [metric, setMetric] = useState<Metric>("cpu");
  const [selection, select] = useState<Sample>();
  const index = selection ? Math.max(0, items.indexOf(selection)) : 0;
  const points = trendPoints(items);
  const point = points[index];
  const fields = series[metric];
  const labels = { cpu: "CPU", memory: tr("memory"), network: tr("trendNetwork"), disk: tr("trendDisk") };
  const legend = {
    cpu: "CPU",
    memory: tr("memory"),
    rx: tr("trendReceive"),
    tx: tr("trendSend"),
    read: tr("trendRead"),
    write: tr("trendWrite"),
  };
  const values = fields.flatMap((key) => points.map((row) => row[key])).filter((v) => v !== null);
  const peak = values.length ? Math.max(...values) : null;
  const earliest = points[points.length - 1].sampled_at;
  const latest = points[0].sampled_at;
  const short = (stamp: string) => stamp.slice(0, 10) === latest.slice(0, 10) && earliest.slice(0, 10) === latest.slice(0, 10)
    ? stamp.slice(11) : stamp.slice(0, 10);
  const x = (fraction: number) => 5 + 350 * fraction;
  const y = (value: number) => 75 - (value / (peak || 1)) * 69;

  function display(value: number | null) {
    if (value === null) return "—";
    if (metric === "cpu") return value.toFixed(2) + "%";
    if (metric === "memory") return bytes(value);
    if (value > 0 && value < 0.01) return "<0.01 B/s";
    return value < 1024 ? Number(value.toFixed(2)) + " B/s" : bytes(value) + "/s";
  }

  return (
    <section data-container-trend aria-label={tr("trendTitle")} className="space-y-2 rounded-xl border border-[var(--line)] p-3 tabular-nums">
      <div className="grid grid-cols-4 gap-1">
        {metrics.map((key) => (
          <button
            key={key}
            type="button"
            data-metric={key}
            className={`${button} !px-1 ${metric === key ? "j-btn-primary" : ""}`}
            aria-pressed={key === metric}
            onClick={() => setMetric(key)}
          >
            {labels[key]}
          </button>
        ))}
      </div>
      <div className="flex flex-wrap items-center justify-between gap-x-3 gap-y-1 text-xs">
        {fields.map((key, i) => (
          <div key={key} style={{ color: colors[i] }}>
            <b aria-hidden="true">{i ? "┄ " : "━ "}</b>
            {legend[key]} <strong data-trend-value={key}>{display(point[key])}</strong>
          </div>
        ))}
        <span className="j-muted">{tr("trendPeak", display(peak))}</span>
      </div>
      <svg viewBox="0 0 360 80" className="block w-full" aria-hidden="true">
        {[6, 40.5, 75].map((h) => (
          <line key={h} x1="5" x2="355" y1={h} y2={h} stroke="var(--line)" />
        ))}
        <line x1={x(point.x)} x2={x(point.x)} y1="3" y2="78" stroke="var(--muted)" strokeDasharray="2 3" />
        {fields.map((key, i) => (
          <g key={key} stroke={colors[i]} strokeWidth="1.6">
            {points.map((row, n) => {
              const value = row[key];
              const previous = points[n + 1];
              if (value === null) return null;
              return (
                <g key={n}>
                  {previous && previous[key] !== null && row.seconds !== null && (
                    <line x1={x(previous.x)} y1={y(previous[key])} x2={x(row.x)} y2={y(value)} strokeDasharray={i ? "4 3" : undefined} />
                  )}
                  <circle cx={x(row.x)} cy={y(value)} r={index === n ? 3.4 : 1.5} fill={index === n ? "var(--card)" : colors[i]} />
                </g>
              );
            })}
          </g>
        ))}
      </svg>
      <div className="j-muted flex justify-between font-mono text-xs">
        <span>{short(earliest)}</span>
        <span>{short(latest)}</span>
      </div>
      <div className="flex items-center justify-between gap-1 border-t border-[var(--line2)] pt-2">
        <button type="button" className={button} aria-label={tr("trendEarlier")} disabled={index + 1 === items.length}
          onClick={() => select(items[index + 1])}>←</button>
        <div className="min-w-0 text-center text-xs" aria-live="polite" aria-atomic="true">
          <time dateTime={point.sampled_at.replace(" ", "T") + "Z"}>{point.sampled_at} UTC</time>
          <div className="j-muted">
            {items.length - index} / {items.length}
            {fields.length === 2 && point.seconds !== null && " · " + tr("trendWindow", point.seconds)}
          </div>
          <div className="sr-only">{fields.map((key) => legend[key] + " " + display(point[key])).join(", ")}</div>
        </div>
        <button type="button" className={button} aria-label={tr("trendLater")} disabled={index === 0}
          onClick={() => select(items[index - 1])}>→</button>
      </div>
      {fields.length === 2 && <p className="j-muted text-xs leading-5">{tr("trendRateHint")}</p>}
    </section>
  );
}
