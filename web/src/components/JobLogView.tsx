// SPDX-License-Identifier: GPL-3.0-or-later
import { useMemo, useState } from "react";
import { useLanguage } from "../i18n";
import { VirtualLog } from "./VirtualLog";

export type JobLog = {
  job_id: string;
  sequence: number;
  stream: string;
  content: string;
  created_at: string;
  attempt?: number | null;
};

export default function JobLogView({ logs }: { logs: JobLog[] }) {
  const { tr, term, time } = useLanguage();
  const [filter, setFilter] = useState("all");
  // The reader discards everything before the last retention marker. Keep the
  // notice outside the scrollable output so it remains visible on every filter.
  const boundary = logs[0].stream === "expired" ? logs[0] : undefined;
  const output = useMemo(() => (boundary ? logs.slice(1) : logs), [logs, boundary]);
  const { attempts, unknown } = useMemo(() => {
    const seen = new Set<number>();
    let unknown = false;
    for (const row of output) {
      if (row.attempt == null) unknown = true;
      else seen.add(row.attempt);
    }
    return { attempts: [...seen].sort((a, b) => a - b), unknown };
  }, [output]);
  const rows = useMemo(
    () => (filter === "all" ? output : output.filter((row) => String(row.attempt ?? "unknown") === filter)),
    [output, filter],
  );
  return (
    <>
      {attempts.length > 0 && (
        <label className="mt-3 flex flex-wrap items-center gap-2 text-sm">
          {tr("logs")} · {tr("jobAttempt")}
          <select
            data-job-log-filter
            className="j-input min-h-11 min-w-11 max-w-full flex-1 max-[820px]:text-base"
            value={filter}
            onChange={(event) => setFilter(event.target.value)}
          >
            <option value="all">{tr("all")}</option>
            {attempts.map((attempt) => (
              <option key={attempt} value={attempt}>
                {`#${attempt}`}
              </option>
            ))}
            {unknown && <option value="unknown">{term("unknown")}</option>}
          </select>
        </label>
      )}
      {boundary && (
        <p role="status" data-sequence={boundary.sequence} className="j-muted mt-3 text-xs [overflow-wrap:anywhere]">
          {tr("jobLogsExpired", time(boundary.created_at))}
        </p>
      )}
      {rows.length > 0 && (
        <VirtualLog
          key={filter}
          rows={rows}
          height="mt-3 max-h-48 rounded-lg"
          render={(log) => (
            <span data-job-log-attempt={log.attempt ?? "unknown"}>
              <span className="text-slate-300">
                {tr("jobAttempt")} {log.attempt == null ? term("unknown") : `#${log.attempt}`} ·{" "}
              </span>
              <span className="text-slate-400">{log.stream} </span>
              {log.content}
            </span>
          )}
        />
      )}
    </>
  );
}
