// SPDX-License-Identifier: GPL-3.0-or-later
import { useCallback, useState } from "react";
import { useLanguage } from "../i18n";
import { Icon } from "./Icon";
import type { Api } from "./JewelApp";
import { useResource } from "./useResource";
import type { Tool } from "./toolHistory";

type Role = "coder" | "tester";
type Usage = { input_tokens: number; output_tokens: number };
export type GroupEventData = {
  coder?: { brief: string };
  tester?: { brief: string };
  role?: string;
  previous_steps?: number;
  report_retry?: "missing" | "invalid";
  base?: string;
  harness?: string;
  summary?: string;
  tests?: string[];
  risks?: string[];
  changed_files?: string[];
  patch_ref?: string;
  paths?: string[];
  usage?: Usage;
};

type Props = {
  events: { sequence: number; info: { kind: string; data?: GroupEventData } }[];
  tools: Tool[];
  api: Api;
  run: string;
  revision?: number;
  statusKind: (state: string) => string;
  select: (sequence: number, role: string) => void;
  showPatch: (sequence: number) => void;
};

function counts(usage?: Usage) {
  if (usage && [usage.input_tokens, usage.output_tokens].every((n) => Number.isSafeInteger(n) && n >= 0)) return usage;
}

type Children = { items: { id: string; run_id: string; role: Role; state: string }[] };

export function GroupHistory({ events, tools, api, run, revision, statusKind, select, showPatch }: Props) {
  const { tr, term } = useLanguage();
  const [retry, refresh] = useState(0);
  const validate = useCallback(
    (data: Children) =>
      Array.isArray(data?.items) &&
      data.items.length === 2 &&
      data.items.every(
        (m, i) =>
          m?.run_id === run &&
          m.role === (i ? "tester" : "coder") &&
          typeof m.id === "string" &&
          !!m.id &&
          typeof m.state === "string" &&
          !!m.state,
      ) &&
      data.items[0].id !== data.items[1].id,
    [run],
  );
  const children = useResource<Children>(
    api,
    `/api/v1/runs/${encodeURIComponent(run)}/children`,
    `${revision}:${retry}`,
    12000,
    validate,
  );
  const first = events[0]?.sequence;
  const data = (kind: string, role?: string) =>
    events.find((e) => e.info.kind === kind && (!role || e.info.data?.role === role))?.info.data;
  const plan = data("group.plan");
  const conflict = data("group.conflict")?.paths;
  const total = counts(data("run.finished")?.usage);
  const roles = ["planner", "coder", "tester"] as const;
  return (
    <div className="j-group-history p-2.5 text-[13px] [overflow-wrap:anywhere]">
      {children.error && (
        <div role="alert" className="flex flex-wrap items-center gap-2 p-3 text-sm text-[var(--bad)]">
          {children.error}
          <button className="j-btn min-h-11" onClick={() => refresh((n) => n + 1)}>
            {tr("retry")}
          </button>
        </div>
      )}
      {roles.map((role) => {
        const planner = role === "planner";
        const state = children.value?.items.find((m) => m.role === role)?.state;
        const start = data("child.started", role);
        const finished = events.find((e) => e.info.kind === "child.finished" && e.info.data?.role === role);
        const report = finished?.info.data;
        const earlierSteps = data("child.retry", role)?.previous_steps;
        const retryReason = !planner && start && data("harness.metrics", role)?.report_retry;
        const brief = planner ? undefined : plan?.[role]?.brief;
        const calls = tools.filter(
          (t) => t.sequence >= first && typeof t.call_id === "string" && t.call_id.startsWith(`${role}:`),
        );
        const usage = counts(report?.usage);
        return (
          <details key={role} data-role={role}>
            <summary>
              <span className={`j-chip j-chip-${state ? statusKind(state) : "run"}`}>
                <Icon name={planner ? "sparkle" : "bot"} size={16} />
              </span>
              <span className="min-w-0 flex-1">
                <strong>{term(role)}</strong>
                {state && <span className="j-muted ml-2 text-xs">{term(state)}</span>}
                <span className="j-muted block truncate text-xs" data-brief={!!brief}>
                  {planner ? tr("planAndCombine") : (brief ?? tr("waitingForSubtasks"))}
                </span>
              </span>
              <Icon name="chevron" size={14} />
            </summary>
            <div className="space-y-2 px-2 pb-3">
              {brief && <p className="whitespace-pre-wrap">{brief}</p>}
              {start?.harness && <p className="j-muted text-xs">Harness · {start.harness}</p>}
              {!planner && start && typeof earlierSteps === "number" && Number.isInteger(earlierSteps) &&
                earlierSteps >= 1 && earlierSteps <= 14 && (
                  <p className="rounded-md bg-[var(--bg2)] p-2 text-xs leading-5">
                    {tr("childRetryReadOnly", earlierSteps, 16 - earlierSteps)}
                  </p>
                )}
              {(retryReason === "missing" || retryReason === "invalid") && (
                <p className="rounded-md bg-[var(--bg2)] p-2 text-xs leading-5">
                  {tr(retryReason === "missing" ? "reportRetryMissing" : "reportRetryInvalid")}
                </p>
              )}
              {report?.summary && report.summary !== brief && <p className="whitespace-pre-wrap">{report.summary}</p>}
              {usage && (
                <p className="text-xs font-semibold text-[var(--brand)]">
                  {tr("roleUsage", usage.input_tokens, usage.output_tokens)}
                </p>
              )}
              {finished && start?.base && report?.patch_ref && (
                <div className="j-muted text-xs">
                  {tr("worktreePatch")}
                  <code className="mt-0.5 block" title={`${start.base} → ${report.patch_ref}`}>
                    {start.base.slice(0, 8)} → {report.patch_ref.slice(0, 8)}
                  </code>
                  <button className="font-semibold" onClick={() => showPatch(finished.sequence)}>
                    {tr("viewChildPatch")}
                  </button>
                </div>
              )}
              {!!report?.changed_files?.length && (
                <div>
                  <b>{tr("changedFiles")}</b>
                  {report.changed_files.map((path) => (
                    <code key={path} className="block text-xs">
                      {path}
                    </code>
                  ))}
                </div>
              )}
              {!!report?.tests?.length && (
                <div>
                  <b>{tr("reportedTests")}</b>
                  {report.tests.map((item, i) => (
                    <p key={i}>{item}</p>
                  ))}
                </div>
              )}
              {!!report?.risks?.length && (
                <div className="text-[var(--warn)]">
                  <b>{tr("reportedRisks")}</b>
                  {report.risks.map((item, i) => (
                    <p key={i}>{item}</p>
                  ))}
                </div>
              )}
              <div className="grid gap-0.5">
                <b>
                  {tr("toolHistory")} · {calls.length}
                </b>
                {calls.map((t) => (
                  <button key={t.sequence} onClick={() => select(t.sequence, role)}>
                    <span>
                      #{t.sequence} · {term(t.name)}
                    </span>
                    {typeof t.args?.path === "string" && <code className="block">{t.args.path}</code>}
                  </button>
                ))}
              </div>
            </div>
          </details>
        );
      })}
      {total && (
        <p className="j-muted border-t border-[var(--line2)] px-2 pt-2 text-xs">
          {tr("groupUsage", total.input_tokens, total.output_tokens)}
        </p>
      )}
      {!!conflict?.length && (
        <p className="p-2 text-[var(--bad)]">
          {tr("patchConflictsNeedAttention")}
          {conflict.join(tr("listSeparator"))}
        </p>
      )}
    </div>
  );
}
