// SPDX-License-Identifier: GPL-3.0-or-later
import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useLanguage, type Translator } from "../i18n";
import { Icon } from "./Icon";
import type { Api, DataState, DetailState } from "./JewelApp";
import type { RunModels } from "./modelBindings";
import { PageBoundary } from "./PageBoundary";
import type { DiffSummary } from "./PullRequestPage";
import { RunPanels, type RunTab } from "./RunPanels";
import { CardHead, Chip, Empty, statusKind } from "./RunShared";
import { collectTools } from "./toolHistory";
import { useResource, type Resource } from "./useResource";
import { VirtualLog } from "./VirtualLog";

const RunTools = lazy(() => import("./RunTools").then((m) => ({ default: m.RunTools })));
const RunGuidance = lazy(() => import("./RunGuidance"));
const Checkpoints = lazy(() => import("./Checkpoints"));
const GroupHistory = lazy(() => import("./GroupHistory").then((m) => ({ default: m.GroupHistory })));
const ReviewDiff = lazy(() => import("./ReviewDiff").then((m) => ({ default: m.ReviewDiff })));
const ChangePreview = lazy(() => import("./ChangePreview"));
const RunReviews = lazy(() => import("./RunReviews"));

function activityLabel(kind: string, state: string, { tr, term }: Translator) {
  if (kind === "ui.transition") return tr("uiAction", term(state));
  const merged = /^merged ([a-f0-9]{40}|[a-f0-9]{64})(?:; deployment ([a-f0-9-]+) (queued|awaiting_approval))?$/.exec(
    kind,
  );
  if (merged?.[3] === "awaiting_approval") return tr("mergedAndHeld", merged[1], merged[2]);
  if (merged) return merged[2] ? tr("mergedAndQueued", merged[1], merged[2]) : `${term("merged")} ${merged[1]}`;
  return term(kind);
}
export default function RunActivity({
  task,
  worker,
  seek,
  initialCheckpoint,
  detail,
  data,
  api,
  models,
}: {
  task?: DataState["tasks"][number];
  worker?: string;
  seek?: { index: number };
  detail: NonNullable<DetailState>;
  data: DataState;
  api: Api;
  models: Resource<RunModels>;
  initialCheckpoint: string;
}) {
  const { tr, term, time } = useLanguage();
  const { run, events: activity } = detail;
  const base = `/api/v1/runs/${encodeURIComponent(run.id)}`;
  const [tab, setTab] = useState<RunTab>(initialCheckpoint ? "checkpointsTab" : "live");
  const [follow, setFollow] = useState(true);
  const [selected, setSelected] = useState<number>();
  const [browsing, setBrowsing] = useState("");
  const [roleFilter, setRoleFilter] = useState("");
  const [patchSequence, setPatchSequence] = useState<number>();
  const [diffRetry, setDiffRetry] = useState(0);
  const [checkpoint, setCheckpoint] = useState(initialCheckpoint);
  const [filename, setFilename] = useState("plan.md");
  const [jump, setJump] = useState<{ index: number }>();
  const [side, setSide] = useState<"timeline" | "info">();
  const panel = useRef<HTMLDivElement>(null);
  const log = useRef<HTMLDivElement>(null);
  const focusReview = useRef(false);
  function replayFrom(position: { index: number }) {
    setBrowsing("");
    setRoleFilter("");
    setSelected(
      allTools.findLast((t) => t.sequence <= activity[position.index].sequence)?.sequence ?? allTools[0]?.sequence,
    );
    setFollow(false);
    setSide(undefined);
    setTab("logs");
    setJump(position);
  }
  useEffect(() => {
    if (seek) replayFrom(seek);
  }, [seek]);
  useEffect(() => {
    if (focusReview.current && log.current) {
      focusReview.current = false;
      log.current.focus({ preventScroll: true });
      log.current.scrollIntoView({ block: "nearest" });
    } else if (jump) panel.current?.scrollIntoView({ block: "nearest" });
  }, [jump]);
  const guidance = useMemo(
    () =>
      activity.filter((e) => e.state === "Working" && ["guidance.queued", "guidance.responded"].includes(e.info.kind)),
    [activity],
  );
  const group = task?.mode === "group";
  // Tool calls do not change child states. Avoid unmounting open reports on each log append.
  const groupRevision = group
    ? activity.findLast(
        (e, i) =>
          e.state !== activity[i - 1]?.state ||
          ["child.started", "child.finished", "agent.published"].includes(e.info.kind),
      )?.sequence
    : undefined;
  const attempt = group
    ? activity.slice(
        Math.max(
          0,
          activity.findLastIndex(
            (e) => ["agent.assigned", "agent.queued"].includes(e.info.kind) || e.state === "Rework",
          ),
        ),
      )
    : [];
  const published = activity.findLast((e) => e.info.kind === "agent.published")?.info;
  const repo =
    task && `/api/v1/repositories/${encodeURIComponent(task.repository_owner)}/${encodeURIComponent(task.repository_name)}`;
  const pr =
    published?.pull_request_id ??
    data.pullRequests.find((p) => p.repository_id === task?.repository_id && p.source_branch === `agent/${run.id}`)?.id;
  const checkpointHead = activity.findLast((e) => e.info.kind === "checkpoint.appended")?.info.checkpoint;
  const contributions = attempt.filter((e) => e.info.kind === "child.finished" && e.info.data?.patch_ref);
  const contribution = contributions.find((e) => e.sequence === patchSequence);
  const diffUrl = contribution
    ? `${base}/children/diff/${contribution.sequence}`
    : pr
      ? `/api/v1/pull-requests/${encodeURIComponent(pr)}/diff`
      : undefined;
  const report = contribution?.info.data;
  const patchBase =
    contribution &&
    attempt.findLast(
      (e) =>
        e.sequence < contribution.sequence && e.info.kind === "child.started" && e.info.data?.role === report?.role,
    )?.info.data?.base;
  const validateDiff = useCallback(
    async (
      value: Pick<DiffSummary, "files" | "patch" | "source_oid" | "target_oid"> & {
        pr_id?: string;
        role?: string;
        source_branch?: string;
      },
    ) => {
      const { validChildPatch, validDiffFiles } = await import("./pullRequests");
      return (
        !!value && (report ? validChildPatch(value, report, patchBase) : value.pr_id === pr && validDiffFiles(value))
      );
    },
    [pr, report, patchBase],
  );
  const diff = useResource(
    api,
    tab === "changes" ? diffUrl : undefined,
    contribution ? diffRetry : `${published?.source_oid}:${run.state}:${diffRetry}`,
    15000,
    validateDiff,
  );
  // A child patch or a newer push on the agent branch cannot stand in for
  // the commit recorded by this run's latest publication event.
  const publishedDiff =
    !contribution &&
    task?.id === run.task_id &&
    !!published?.pull_request_id &&
    !!diff.value &&
    published.pull_request_id === diff.value.pr_id &&
    published.source_oid === diff.value.source_oid &&
    diff.value.source_branch === `agent/${run.id}` &&
    diff.value.source_oid !== diff.value.target_oid;
  const review = publishedDiff && activity.findLast((e) => e.info.kind === "review.completed");
  const publishedKey = publishedDiff && JSON.stringify([repo, run.id, pr, diff.value?.source_oid, diff.value?.target_oid]);
  const { tools: allTools, checkout } = useMemo(() => collectTools(activity), [activity]);
  const first = attempt[0]?.sequence ?? 0;
  const tools = roleFilter
    ? allTools.filter(
        (t) => t.sequence >= first && typeof t.call_id === "string" && t.call_id.startsWith(`${roleFilter}:`),
      )
    : allTools;
  // Keep persisted sequence numbers for links. The virtual list uses indices local to the role.
  const logRows = useMemo(
    () =>
      roleFilter
        ? activity.filter(({ sequence, info: { kind, data } }) => {
            if (sequence < first) return false;
            if (kind === "tool.requested" || kind === "tool.result")
              return typeof data?.call_id === "string" && data.call_id.startsWith(`${roleFilter}:`);
            return data?.role === roleFilter || (roleFilter === "planner" && kind === "group.plan");
          })
        : activity,
    [activity, first, roleFilter],
  );
  const logJump = useMemo(() => {
    if (!jump || !roleFilter) return jump;
    const index = logRows.findIndex((row) => row.sequence === jump.index);
    return index < 0 ? undefined : { index };
  }, [jump, roleFilter, logRows]);
  const tool = follow
    ? tools.findLast((t) => !checkout || t.checkout === checkout)
    : tools.find((e) => e.sequence === selected);
  const tree = tool ? tool.checkout : checkout;
  const livePath = browsing || String(tool?.args?.path ?? "");
  function changeFollow(enabled: boolean) {
    if (enabled) setBrowsing("");
    setSelected(tool?.sequence);
    setJump(undefined);
    setFollow(enabled);
  }
  const lastOutcome = activity.findLast(
    (e) =>
      ["error", "agent.assigned", "agent.queued", "run.started", "agent.published"].includes(e.info.kind) ||
      e.state === "Rework",
  )?.info;
  const modelError = lastOutcome?.kind === "error" && lastOutcome.data?.error;
  const timeline = useMemo(() => activity.filter((row, i) => row.state !== activity[i - 1]?.state), [activity]);
  const failure = tab === "changes" && diff.error;
  const timelinePanel = (
    <>
      <section className="j-card">
        <CardHead title={tr("taskTimeline")} icon="clock" />
        <div className={`${group ? "max-h-60" : "max-h-[520px]"} space-y-3 overflow-auto p-4 text-[13px]`}>
          {task?.description && <p className="whitespace-pre-wrap">{task.description}</p>}
          {timeline.map((e) => (
            <button
              key={e.sequence}
              className="j-run-event"
              title={tr("replayStage", term(e.state))}
              onClick={() => replayFrom({ index: activity.indexOf(e) })}
            >
              <Chip value={e.state} />
              <small className="text-[var(--muted)]">{time(e.created_at)}</small>
            </button>
          ))}
        </div>
      </section>
      {group && (
        <section className="j-card mt-4">
          <CardHead title={tr("groupPlan")} icon="users" />
          <Suspense fallback={<div aria-busy="true" className="h-40 bg-[var(--bg2)] motion-safe:animate-pulse" />}>
            <GroupHistory
              key={attempt[0]?.sequence}
              events={attempt}
              tools={allTools}
              api={api}
              run={run.id}
              revision={groupRevision}
              statusKind={statusKind}
              showPatch={(sequence) => {
                setSide(undefined);
                setTab("changes");
                setPatchSequence(sequence);
                requestAnimationFrame(() => {
                  panel.current?.scrollIntoView({ block: "start" });
                  panel.current
                    ?.querySelector<HTMLButtonElement>(".j-group-filter [aria-pressed=true]")
                    ?.focus({ preventScroll: true });
                });
              }}
              select={(sequence, role) => {
                setBrowsing("");
                setRoleFilter(role);
                setSide(undefined);
                setTab("live");
                setSelected(sequence);
                setFollow(false);
                setJump({ index: sequence });
              }}
            />
          </Suspense>
        </section>
      )}
    </>
  );
  const activityPanel = (
    <>
      {(modelError === "ModelOutputTruncated" || modelError === "ModelOutputFiltered") && (
        <p role="alert" className="p-3 text-sm text-[var(--bad)]">
          {term(modelError)}
        </p>
      )}
      {group && ["live", "logs"].includes(tab) && (
        <div className="j-group-filter" role="group" aria-label={tr("role")}>
          {["", "planner", "coder", "tester"].map((role) => (
            <button
              key={role}
              aria-pressed={roleFilter === role}
              onClick={() => {
                if (role === roleFilter) return;
                setRoleFilter(role);
                changeFollow(true);
              }}
            >
              {role ? term(role) : tr("all")}
            </button>
          ))}
        </div>
      )}
      {["live", "logs"].includes(tab) && (
        <div className="flex items-center justify-between gap-2 border-b border-[var(--line2)] px-4">
          <span className="flex min-w-0 items-center gap-2 text-xs font-semibold">
            <Icon name={tab === "live" ? "file" : "terminal"} size={15} />
            <span className="truncate font-mono" title={tab === "live" ? livePath : undefined}>
              {tab === "logs" ? tr("logs") : livePath || (tool?.name ? term(tool.name) : tr("tools"))}
            </span>
          </span>
          <label className="j-run-follow shrink-0">
            {tr("followAgent")}
            <input type="checkbox" role="switch" checked={follow} onChange={(e) => changeFollow(e.target.checked)} />
          </label>
        </div>
      )}
      {tab === "changes" && contributions.length > 0 && (
        <>
          <div className="j-group-filter" role="group" aria-label={tr("changes")}>
            <button aria-pressed={!contribution} onClick={() => setPatchSequence(undefined)}>
              {tr("combinedChanges")}
            </button>
            {["coder", "tester"].map((role) => {
              const entry = contributions.find((e) => e.info.data?.role === role);
              return (
                entry && (
                  <button
                    key={role}
                    aria-pressed={entry === contribution}
                    onClick={() => setPatchSequence(entry.sequence)}
                  >
                    {term(role)}
                  </button>
                )
              );
            })}
          </div>
          {contribution && diff.value && (
            <p className="j-muted px-4 pt-3 text-xs">
              {tr("worktreePatch")} ·{" "}
              <code title={`${diff.value.target_oid} → ${diff.value.source_oid}`}>
                {diff.value.target_oid.slice(0, 8)} → {diff.value.source_oid.slice(0, 8)}
              </code>
            </p>
          )}
        </>
      )}
      {failure && (
        <p role="alert" className="p-4 text-sm text-[var(--bad)]">
          {tab === "changes" && contribution && diff.status === 404 ? tr("childPatchUnavailable") : failure}
          {tab === "changes" && diff.status !== 404 && (
            <button className="j-btn ml-2" onClick={() => setDiffRetry((n) => n + 1)}>
              {tr("retry")}
            </button>
          )}
        </p>
      )}
      {tab === "live" &&
        (tool || tree ? (
          <RunTools
            api={api}
            base={base}
            repo={repo}
            checkout={tree}
            filter={roleFilter}
            browsing={browsing}
            pauseFollow={() => changeFollow(false)}
            browse={(path) => {
              changeFollow(false);
              setBrowsing(path);
            }}
            tools={tools}
            tool={tool}
            group={group}
            select={(seq) => {
              setBrowsing("");
              setSelected(seq);
              setFollow(false);
              setJump({ index: seq });
            }}
          />
        ) : tools.length ? (
          <button className="j-btn m-4" onClick={() => setFollow(true)}>
            {tr("followAgent")}
          </button>
        ) : (
          <Empty
            title={tr("noToolCalls")}
            detail={run.state === "Created" ? tr("thisRunHasNotBeenDispatched") : tr("noToolCallsRecordedYet")}
          />
        ))}
      {["live", "logs"].includes(tab) && (
        <VirtualLog
          ref={log}
          key={`${tab}:${roleFilter}`}
          rows={logRows}
          follow={follow}
          onBrowse={() => changeFollow(false)}
          jump={logJump}
          height={tab === "live" ? "h-44" : "h-[420px]"}
          render={(e) => (
            <>
              <span className="text-slate-400">
                #{e.sequence} {time(e.created_at)}{" "}
              </span>
              {term(e.state)} · {tab === "logs" ? e.message : activityLabel(e.info.kind, e.state, { tr, term })}
              {tab === "live" &&
                e.state === "Working" &&
                e.info.kind === "guidance.queued" &&
                typeof e.info.data?.text === "string" && (
                  <span className="break-all">
                    {" "}
                    · {String(e.info.author)} → {term(String(e.info.data.role))} · {e.info.data.text}
                  </span>
                )}
              {tab === "live" && e.state === "Working" && e.info.kind === "guidance.responded" && (
                <span> · #{String(e.info.data?.sequence)}</span>
              )}
              {tab === "live" &&
                ["takeover.released", "release_inspected"].includes(e.info.kind) &&
                typeof e.info.reason === "string" && <span className="break-all"> · {e.info.reason}</span>}
            </>
          )}
        />
      )}
      {(run.guidance || guidance.length > 0 || worker) && (
        <div hidden={tab !== "live"}>
          <Suspense fallback={null}>
            <RunGuidance
              key={run.id}
              api={api}
              url={`${base}/guidance`}
              target={run.guidance}
              events={guidance}
              group={group}
              filter={roleFilter}
            />
          </Suspense>
        </div>
      )}
      {tab === "changes" &&
        !failure &&
        (!diffUrl ? (
          <Empty title={tr("noLinkedPullRequest")} />
        ) : diff.value ? (
          <Suspense fallback={<p className="j-muted p-4 text-sm">{tr("loadingDiff")}</p>}>
            {review && repo && pr && (
              <PageBoundary inline key={`reviews:${publishedKey}`}>
                <RunReviews
                  api={api}
                  events={activity}
                  run={run.id}
                  pr={pr}
                  source={diff.value.source_oid}
                  target={diff.value.target_oid}
                  revision={review.sequence}
                  replay={(sequence) => {
                    const index = activity.findIndex((row) => row.sequence === sequence);
                    if (index < 0) return;
                    focusReview.current = true;
                    replayFrom({ index });
                  }}
                />
              </PageBoundary>
            )}
            {publishedDiff && repo && diff.value.files.some((file) => !file.binary && /\.html?$/i.test(file.path)) && (
              <PageBoundary inline key={`preview:${publishedKey}`}>
                <ChangePreview api={api} repo={repo} diff={diff.value} />
              </PageBoundary>
            )}
            <ReviewDiff diff={diff.value} key={`${diff.value.source_oid}:${diff.value.target_oid}`} />
          </Suspense>
        ) : (
          <Empty title={tr("loadingDiff")} />
        ))}
      {tab === "checkpointsTab" && (
        <PageBoundary inline>
          <Suspense fallback={<Empty title={tr("loadingHistory")} />}>
            <Checkpoints
              api={api}
              run={run.id}
              revision={checkpointHead}
              checkpoint={checkpoint}
              select={setCheckpoint}
              filename={filename}
              open={setFilename}
            >
              {activity.map((e) =>
                e.info.kind === "message" && typeof e.info.data?.text === "string" ? (
                  <p key={e.sequence} className="whitespace-pre-wrap rounded-lg bg-[var(--bg2)] p-3">
                    {e.info.data.text}
                  </p>
                ) : null,
              )}
            </Checkpoints>
          </Suspense>
        </PageBoundary>
      )}
    </>
  );
  const infoPanel = (
    <section className="j-card">
      <CardHead title={tr("runDetails")} icon="play" />
      <dl className="grid grid-cols-[70px_minmax(0,1fr)] gap-2 p-4 text-[13px]">
        <dt className="j-muted">{tr("updatedLabel")}</dt>
        <dd>{time(run.updated_at)}</dd>
        <dt className="j-muted">{tr("worker")}</dt>
        <dd>{data.servers.find((s) => s.id === worker)?.name ?? String(worker ?? tr("unassigned"))}</dd>
        <dt className="j-muted">{tr("modelSnapshot")}</dt>
        <dd>
          {models.value?.items.length
            ? models.value.items.map((m) => (
                <p key={m.role}>
                  {term(m.role)} · {m.model}
                  <br />
                  <small>{m.harness}</small>
                </p>
              ))
            : models.value
              ? tr("notLinked")
              : "—"}
        </dd>
        <dt className="j-muted">{tr("rework")}</dt>
        <dd>
          {run.rework_count} / {task?.max_rework ?? "—"}
        </dd>
        <dt className="j-muted">{tr("reviewPolicy")}</dt>
        <dd>{term(task?.merge_policy ?? "—")}</dd>
        {published?.source_oid && (
          <>
            <dt className="j-muted">{tr("codeCommit")}</dt>
            <dd className="font-mono">{String(published.source_oid)}</dd>
          </>
        )}
        {pr && (
          <>
            <dt className="j-muted">{tr("branches")}</dt>
            <dd className="font-mono">agent/{run.id}</dd>
          </>
        )}
      </dl>
      {pr && (
        <a className="j-btn j-btn-sm mx-4 mb-4 flex" href={`#/pr/${encodeURIComponent(pr)}`}>
          {tr("viewPullRequest")}
        </a>
      )}
    </section>
  );
  return (
    <RunPanels
      ref={panel}
      side={side}
      onSide={setSide}
      timeline={timelinePanel}
      info={infoPanel}
      tab={tab}
      onTab={(next) => {
        // Re-entering Changes must not briefly offer a previously cached PR
        // while the new diff (possibly for a moved branch) is still loading.
        if (next === "changes" && tab !== next) setDiffRetry((n) => n + 1);
        setTab(next);
      }}
    >
      {activityPanel}
    </RunPanels>
  );
}
