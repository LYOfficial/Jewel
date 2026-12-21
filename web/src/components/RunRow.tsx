// SPDX-License-Identifier: GPL-3.0-or-later
import { useLanguage } from "../i18n";
import { phaseIndex } from "./dashboardRead";
import type { DataState, Run } from "./JewelApp";
import { Chip, shortId } from "./RunShared";

export function RunRow({ run, data }: { run: Run; data: DataState }) {
  const { tr, time } = useLanguage();
  const task = data.tasks.find((item) => item.id === run.task_id);
  const progress = (phaseIndex(run.state) / 8) * 100;
  return (
    <a
      href={`#/run/${encodeURIComponent(run.id)}`}
      className="grid grid-cols-[minmax(0,1fr)_auto] gap-x-3 gap-y-1 border-b px-[18px] py-3 last:border-0 hover:bg-[var(--bg2)]"
      style={{ borderColor: "var(--line2)" }}
    >
      <b className="truncate text-[13px]">{task?.title ?? `${tr("runLabel")} ${shortId(run.id)}`}</b>
      <Chip value={run.state} pulse={!["Succeeded", "Cancelled", "RolledBack"].includes(run.state)} />
      <span className="col-span-full flex flex-wrap gap-x-3 gap-y-1 text-xs text-[var(--muted)] [overflow-wrap:anywhere]">
        <span className="font-mono">
          {tr("runIdPrefix")}
          {shortId(run.id)}
        </span>
        <span>{task ? `${task.repository_owner}/${task.repository_name}` : "—"}</span>
        <span>{time(run.updated_at)}</span>
      </span>
      <div className="col-span-full h-1.5 overflow-hidden rounded-full bg-[var(--bg2)]">
        <i
          className="block h-full rounded-full"
          style={{ width: `${progress}%`, background: "linear-gradient(90deg,var(--brand-accent),var(--brand2))" }}
        />
      </div>
    </a>
  );
}
