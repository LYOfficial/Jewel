// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { lazy, useState } from "react";
import { useLanguage } from "../i18n";
import { attribution } from "./attribution";
import { Icon } from "./Icon";
import { RunsPage, type Api, type DataState, type PullDraft, type PullRequest, type Repository } from "./JewelApp";
import { PageBoundary } from "./PageBoundary";
import { Chip, Empty, IconBox, statusKind } from "./RunShared";

const RepositoryMembers = lazy(() => import("./RepositoryMembers"));
const RepoSettings = lazy(() => import("./RepoSettings"));
const NewPullRequest = lazy(() => import("./NewPullRequest"));
const RepoRefs = lazy(() => import("./RepoRefs"));
const IssuesPage = lazy(() => import("./IssuesPage"));
const RepoCode = lazy(() => import("./RepoCode"));

export default function RepositoryPage({
  slug,
  repo,
  data,
  refresh,
  onRenamed,
  onTrashed,
  onVisibility,
  onCreated,
  onNewTask,
  onModal,
  api,
}: {
  slug: string;
  repo?: Repository;
  data: DataState;
  refresh: () => Promise<void>;
  onRenamed: (next: Repository) => void;
  onTrashed: () => void;
  onVisibility: (id: string, visibility: string) => void;
  onCreated: (pr: PullRequest) => void;
  onNewTask: () => void;
  onModal: (modal: "clone" | "issue-task") => void;
  api: Api;
}) {
  const { tr, term } = useLanguage();
  const [, section = "", issueId] = slug.split("/");
  const tab = section === "issue" ? "issues" : section;
  const [filter, setFilter] = useState("");
  const [proposed, setProposed] = useState<PullDraft>();
  if (!repo)
    return <Empty title={tr("repositoryNotFound")} action={<a href="#/repos">{tr("backToRepositoriesLabel")}</a>} />;
  const { owner, name } = repo;
  const tasks = data.tasks.filter((t) => t.repository_id === repo.id);
  const runs = data.runs.filter((r) => tasks.some((t) => t.id === r.task_id));
  const prCount = data.pullRequests.filter((p) => p.repository_id === repo.id).length;
  const tabs: [string, string][] = [
    ["", tr("code")],
    ["issues", tr("issues")],
    ["pulls", tr("pullRequestsTab")],
    ["runs", tr("runs")],
    ["commits", tr("commitsLabel")],
    ["branches", tr("branches")],
    ["settings", tr("settings")],
  ];
  const visibleTabs = repo.project_access
    ? tabs
    : tabs.filter(
        ([key]) => ["", "branches", "commits"].includes(key) || (key === "settings" && repo.can_manage_members),
      );
  return (
    <>
      <div className="mb-2">
        <div className="mb-1 text-xs text-[var(--brand)]">
          {tr("repositoryBreadcrumb")} {owner}
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <h1 className="flex min-w-0 items-center gap-2 text-[23px] font-bold break-all">
            <Icon name="book" size={21} />
            {owner}/{name}
          </h1>
          <span className="j-chip">{term(repo?.visibility ?? "private")}</span>
          {!repo.project_access && <span className="j-chip">{tr(repo.can_push ? "gitTokenWrite" : "readOnly")}</span>}
          <span className="ml-auto flex gap-2">
            <button className="j-btn j-btn-sm" onClick={() => onModal("clone")}>
              <Icon name="branch" size={15} />
              {tr("clone")}
            </button>
            {repo.project_access && (
              <button className="j-btn j-btn-sm j-btn-primary" onClick={onNewTask}>
                <Icon name="sparkle" size={15} />
                {tr("newTask")}
              </button>
            )}
          </span>
        </div>
      </div>
      <nav
        aria-label={tr("repository")}
        className="mb-[18px] flex gap-1 overflow-auto border-b"
        style={{ borderColor: "var(--line)" }}
      >
        {visibleTabs.map(([href, label]) => (
          <a
            href={`#/r/${encodeURIComponent(`${owner}~${name}`)}${href ? `/${href}` : ""}`}
            key={href}
            aria-current={tab === href ? (section === href ? "page" : "location") : undefined}
            className={`whitespace-nowrap px-3.5 py-2.5 text-[13px] font-semibold ${tab === href ? "border-b-2 text-[var(--brand)]" : "text-[var(--muted)]"}`}
            style={tab === href ? { borderColor: "var(--brand)" } : undefined}
          >
            {label}
            {href === "pulls" && prCount ? ` ${prCount}` : ""}
          </a>
        ))}
      </nav>
      {!visibleTabs.some(([key]) => key === tab) ? (
        <Empty title={tr("accessDenied")} />
      ) : tab === "pulls" ? (
        <>
          <div className="mb-3 flex justify-end">
            <button className="j-btn j-btn-primary j-btn-sm" onClick={() => setProposed({ source: "" })}>
              {tr("newPullRequest")}
            </button>
          </div>
          <PullRequestList data={data} owner={owner} name={name} />
        </>
      ) : tab === "runs" ? (
        <RunsPage data={{ ...data, tasks, runs }} onNewTask={onNewTask} filter={filter} setFilter={setFilter} />
      ) : tab === "settings" ? (
        <div className="grid min-w-0 gap-4 min-[960px]:grid-cols-[200px_minmax(0,1fr)]">
          {repo.project_access && (
            <PageBoundary inline>
              <RepoSettings
                key={repo.id}
                repo={repo}
                data={data}
                api={api}
                refresh={refresh}
                onRenamed={onRenamed}
                onTrashed={onTrashed}
              />
            </PageBoundary>
          )}
          {repo.can_manage_members && (
            <div className={repo.project_access ? "min-w-0 min-[960px]:col-start-2" : "col-span-full min-w-0"}>
              <PageBoundary inline>
                <RepositoryMembers key={repo.id} repo={repo} api={api} onVisibility={onVisibility} />
              </PageBoundary>
            </div>
          )}
        </div>
      ) : tab === "issues" ? (
        <PageBoundary key={repo.id} inline>
          <IssuesPage
            api={api}
            repo={repo}
            data={data}
            id={section === "issue" ? issueId : undefined}
            newTask={() => onModal("issue-task")}
          />
        </PageBoundary>
      ) : tab === "commits" || tab === "branches" ? (
        <PageBoundary key={`${repo.id}:${tab}`} inline>
          <RepoRefs api={api} repo={repo} pulls={data.pullRequests} history={tab === "commits"} />
        </PageBoundary>
      ) : (
        <PageBoundary key={repo.id} inline>
          <RepoCode
            repo={repo}
            data={{ ...data, tasks, runs }}
            api={api}
            owner={owner}
            name={name}
            propose={repo.project_access ? setProposed : undefined}
          />
        </PageBoundary>
      )}
      {repo.project_access && proposed !== undefined && (
        <PageBoundary inline>
          <NewPullRequest
            api={api}
            repo={repo}
            initial={proposed}
            onCreated={onCreated}
            onClose={() => setProposed(undefined)}
          />
        </PageBoundary>
      )}
    </>
  );
}

function PullRequestList({ data, owner, name }: { data: DataState; owner: string; name: string }) {
  const { tr, time } = useLanguage();
  const items = data.pullRequests.filter((pr) => pr.repository_owner === owner && pr.repository_name === name);
  return (
    <div className="j-card">
      {items.length ? (
        items.map((pr) => (
          <a
            href={`#/pr/${encodeURIComponent(pr.id)}`}
            className="flex items-center gap-3 border-b px-[18px] py-3 last:border-0 hover:bg-[var(--bg2)]"
            style={{ borderColor: "var(--line2)" }}
            key={pr.id}
          >
            <IconBox kind={statusKind(pr.state)}>
              <Icon name="pr" size={18} />
            </IconBox>
            <span className="min-w-0 flex-1">
              <b className="block truncate">
                {pr.original_number && `#${pr.original_number} · `}
                {pr.title}
              </b>
              {pr.source_provider && <small className="block text-[var(--muted)]">{attribution(pr, tr)}</small>}
              <small className="text-xs text-[var(--muted)]">
                {pr.source_branch} → {pr.target_branch} · {time(pr.updated_at)}
              </small>
            </span>
            <Chip value={pr.state} />
          </a>
        ))
      ) : (
        <Empty title={tr("noPullRequests")} detail={tr("changesAndReviewsAppearHereAfterAn")} />
      )}
    </div>
  );
}
