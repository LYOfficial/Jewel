// SPDX-License-Identifier: GPL-3.0-or-later
import { useLanguage } from "../i18n";
import { Icon } from "./Icon";
import type { DataState } from "./JewelApp";
import { RunRow } from "./RunRow";
import { Empty, PageHead } from "./RunShared";

export default function RunsPage({
  data,
  onNewTask,
  filter,
  setFilter,
}: {
  data: DataState;
  onNewTask: () => void;
  filter: string;
  setFilter: (value: string) => void;
}) {
  const { tr, term } = useLanguage();
  const items = data.runs.filter((run) =>
    `${run.id} ${run.state} ${term(run.state)} ${data.tasks.find((task) => task.id === run.task_id)?.title ?? ""}`
      .toLowerCase()
      .includes(filter.toLowerCase()),
  );
  return (
    <>
      <PageHead
        title={tr("runsHeading")}
        description={tr("trackEditsReviewsMergesAndDeploymentsBy")}
        action={
          <button className="j-btn j-btn-primary" onClick={onNewTask}>
            <Icon name="plus" size={16} />
            {tr("newTask")}
          </button>
        }
      />
      <div className="mb-3 flex flex-wrap items-center gap-2">
        <button
          className={`rounded-full border px-3.5 py-1.5 text-xs font-semibold max-[820px]:min-h-[44px] ${!filter ? "border-[var(--brand-fill)] bg-[var(--brand-fill)] text-white" : "bg-[var(--card)] text-[var(--muted)]"}`}
          style={{ borderColor: filter ? "var(--line)" : undefined }}
          onClick={() => setFilter("")}
        >
          {tr("all")} {data.runs.length}
        </button>
        <input
          className="j-input max-w-[310px] flex-1 text-sm max-[820px]:min-h-[44px] max-[820px]:text-base"
          aria-label={tr("filterRuns")}
          placeholder={tr("taskStatusOrRunId")}
          value={filter}
          onChange={(e) => setFilter(e.target.value)}
        />
      </div>
      <div className="j-card">
        {items.length ? (
          items.map((run) => <RunRow key={run.id} run={run} data={data} />)
        ) : (
          <Empty
            title={tr("noMatchingRuns")}
            detail={tr("createATaskOrClearTheFilter")}
            action={
              <button className="j-btn j-btn-primary j-btn-sm" onClick={onNewTask}>
                <Icon name="plus" size={15} />
                {tr("createTask")}
              </button>
            }
          />
        )}
      </div>
    </>
  );
}
