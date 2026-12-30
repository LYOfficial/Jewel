// SPDX-License-Identifier: GPL-3.0-or-later
import { parseDate, useLanguage } from "../i18n";
import { FirstRun } from "./FirstRun";
import { Icon, type IconName } from "./Icon";
import { InboxLink, type useInbox } from "./Inbox";
import type { Api, DataState, Deployment, Server } from "./JewelApp";
import { RunRow } from "./RunRow";
import { CardHead, Empty, IconBox, PageHead, shortId, statusKind } from "./RunShared";

export default function Dashboard({
  data,
  api,
  onNewRepo,
  onFirstRun,
  onNewTask,
  username,
  notifications,
  open,
}: {
  data: DataState;
  api: Api;
  onNewRepo: () => void;
  onFirstRun: (id: string) => void;
  onNewTask: () => void;
  username: string;
  notifications: ReturnType<typeof useInbox>;
  open: () => void;
}) {
  const { tr } = useLanguage();
  const needs = notifications.inbox?.items;
  const today = new Date().toDateString();
  const todayRuns = data.runs.filter((run) => parseDate(run.created_at).toDateString() === today).length;
  const mergedPrs = data.pullRequests.filter((pullRequest) => ["merged", "Merged"].includes(pullRequest.state)).length;
  const { finished, succeeded } = data.deploymentCounts;
  const guide = !data.runs.length && !data.omittedRuns ? data.identity : null;
  const projects = guide ? data.repositories.filter((repo) => repo.project_access) : [];
  const deploymentRate = finished ? `${Math.round((succeeded / finished) * 100)}%` : "—";
  return (
    <>
      <PageHead title={tr("dashboard")} description={tr("greeting", username)} />
      {guide && (
        <FirstRun
          key={guide.user.id}
          api={api}
          identity={guide}
          projects={projects}
          create={onNewRepo}
          start={onFirstRun}
        />
      )}
      <div className="mb-4 grid grid-cols-4 gap-3.5 max-[820px]:grid-cols-2">
        <Metric icon="play" value={String(todayRuns)} label={tr("runsToday")} delta="" />
        <Metric icon="pr" value={String(mergedPrs)} label={tr("mergedPullRequests")} delta={tr("allTime")} kind="ok" />
        <Metric
          icon="cloud"
          value={deploymentRate}
          label={tr("deploymentSuccessRate")}
          delta={finished ? tr("deploymentCount", finished) : tr("noData")}
          kind="ok"
        />
        <Metric
          icon="server"
          value={String(data.servers.filter((s) => s.status === "ready").length)}
          label={tr("readyServers")}
          delta={tr("serverCount", data.servers.length)}
        />
      </div>
      <div className="mb-4 grid grid-cols-[minmax(0,5fr)_minmax(0,6fr)] gap-4 max-[820px]:block">
        <div className="j-card max-[820px]:mb-4">
          <div className="j-card-head">
            <h2 className="flex items-center gap-2 text-sm font-semibold">
              <Icon name="alert" size={17} />
              {tr("needsAttention")}
            </h2>
            <button className="-my-3 min-h-11 text-xs font-semibold text-[var(--brand)]" onClick={open}>
              {tr("viewAll")}
            </button>
          </div>
          {needs?.length ? (
            <div className="divide-y divide-[var(--line2)]">
              {needs.map((item) => (
                <InboxLink
                  key={item.id}
                  item={item}
                  onOpen={() => {
                    if (item.unread) void notifications.read([item.id]);
                  }}
                />
              ))}
            </div>
          ) : !data.identity ? (
            <Empty title={tr("inboxUnavailable")} />
          ) : !needs ? (
            <Empty
              title={tr("inboxRefreshFailed")}
              action={
                <button className="j-btn" onClick={notifications.refresh}>
                  {tr("retry")}
                </button>
              }
            />
          ) : (
            <Empty title={tr("noNotificationsNeedAttention")} detail={tr("tasksThatNeedReviewOrInterventionWill")} />
          )}
        </div>
        <div className="j-card">
          <CardHead icon="play" title={tr("recentRuns")} link={tr("allRuns")} href="#/runs" />
          {data.runs.length ? (
            data.runs.slice(0, 5).map((run) => <RunRow key={run.id} run={run} data={data} />)
          ) : guide && !projects.length ? (
            <Empty title={tr("noRunsYet")} detail={tr("createARepositoryFirst")} />
          ) : (
            <Empty
              title={tr("noRunsYet")}
              detail={tr("createATaskToStartARun")}
              action={
                <button className="j-btn j-btn-primary j-btn-sm" onClick={onNewTask}>
                  <Icon name="plus" size={15} />
                  {tr("createTask")}
                </button>
              }
            />
          )}
        </div>
      </div>
      <div className="j-card">
        <CardHead icon="cloud" title={tr("recentDeployments")} link={tr("deploymentsLabel")} href="#/deploys" />
        {data.deployments.length ? (
          <DeploymentLine deployments={data.deployments.slice(0, 4)} servers={data.servers} />
        ) : (
          <Empty title={tr("noDeploymentsYet")} detail={tr("successfulDeploymentsWillShowTargetsHealthAnd")} />
        )}
      </div>
    </>
  );
}

function Metric({
  icon,
  value,
  label,
  delta,
  kind = "run",
}: {
  icon: IconName;
  value: string;
  label: string;
  delta: string;
  kind?: string;
}) {
  return (
    <div className="j-card flex flex-wrap items-center gap-x-3 gap-y-1 p-4 max-[620px]:gap-x-2 max-[620px]:p-3">
      <IconBox kind={kind}>
        <Icon name={icon} size={19} />
      </IconBox>
      <div>
        <div className="text-2xl font-bold leading-none">{value}</div>
        <div className="text-xs text-[var(--muted)]">{label}</div>
      </div>
      {delta && (
        <span className="ml-auto self-start whitespace-nowrap text-[11px] text-[var(--muted)] max-[620px]:hidden">
          {delta}
        </span>
      )}
    </div>
  );
}

function DeploymentLine({ deployments, servers }: { deployments: Deployment[]; servers: Server[] }) {
  const { tr, term, time } = useLanguage();
  return (
    <div className="grid grid-cols-4 gap-2 px-[18px] py-5 max-[820px]:grid-cols-2">
      {deployments.map((deployment) => {
        const server = servers.find((item) => item.id === deployment.server_id);
        const kind = statusKind(deployment.state);
        const color = kind === "ok" ? "text-[var(--ok)]" : kind === "bad" ? "text-[var(--bad)]" : "text-[var(--brand)]";
        return (
          <a
            href={`#/deploys/${encodeURIComponent(deployment.id)}`}
            className="relative flex min-w-0 flex-col items-center gap-1.5 text-center"
            key={deployment.id}
          >
            <span
              className={`z-[1] grid h-11 w-11 place-items-center rounded-full border-2 border-current bg-[var(--card)] ${color}`}
            >
              <Icon
                name={
                  deployment.state === "rolled_back"
                    ? "rotate"
                    : kind === "bad"
                      ? "alert"
                      : kind === "ok"
                        ? "check"
                        : "clock"
                }
                size={19}
              />
            </span>
            <b className="text-[13px]">{server?.name ?? tr("serverId", shortId(deployment.server_id))}</b>
            <small className={color}>
              {term(deployment.state)} · {time(deployment.updated_at)}
            </small>
          </a>
        );
      })}
    </div>
  );
}
