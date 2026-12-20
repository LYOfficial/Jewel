// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useLanguage } from "../i18n";
import { Icon } from "./Icon";
import type { Api, DataState } from "./JewelApp";
import { RepositoryTrash } from "./RepositoryTrash";
import { CardHead, Empty, PageHead } from "./RunShared";

type Props = { data: DataState; api: Api; refresh: () => Promise<void>; onNewRepo: () => void };

export default function RepositoriesPage({ data, api, refresh, onNewRepo }: Props) {
  const { tr, term, time } = useLanguage();
  const admin = data.identity?.is_superadmin === true && data.identity.user.kind === "human";
  return (
    <>
      <PageHead
        title={tr("repositories")}
        description={tr("organizeCodeIssuesPullRequestsAndAgent")}
        action={
          <div className="flex flex-wrap gap-2">
            {admin && (
              <button
                id="repository-trash-open"
                className="j-btn"
                aria-controls="repository-trash"
                onClick={() => {
                  const trash = document.getElementById("repository-trash");
                  trash?.focus({ preventScroll: true });
                  trash?.scrollIntoView({ block: "start" });
                }}
              >
                <Icon name="rotate" size={16} />
                {tr("repositoryTrash")}
              </button>
            )}
            {data.identity && (
              <a className="j-btn" href="#/imports">
                {tr("importRepositories")}
              </a>
            )}
            <button className="j-btn j-btn-primary" onClick={onNewRepo}>
              <Icon name="plus" size={16} />
              {tr("newRepository")}
            </button>
          </div>
        }
      />
      <div className="j-card">
        <CardHead title={tr("repositoriesHeading")} />
        {data.repositories.length ? (
          data.repositories.map((repo) => (
            <a
              href={`#/r/${encodeURIComponent(`${repo.owner}~${repo.name}`)}`}
              className="flex items-center gap-3 border-b px-[18px] py-3 last:border-0 hover:bg-[var(--bg2)]"
              style={{ borderColor: "var(--line2)" }}
              key={repo.id}
            >
              <span className="grid h-9 w-9 place-items-center rounded-[10px] bg-[var(--brand-soft)] text-[var(--brand)]">
                <Icon name="book" size={18} />
              </span>
              <span className="min-w-0 flex-1">
                <b className="block break-all text-sm">
                  {repo.owner} / {repo.name}
                </b>
                <small className="text-xs text-[var(--muted)] [overflow-wrap:anywhere]">
                  {!repo.project_access && <>{tr(repo.can_push ? "gitTokenWrite" : "readOnly")} · </>}
                  {term(repo.visibility)} {tr("defaultBranch")} {repo.default_branch} {tr("created")}{" "}
                  {time(repo.created_at)}
                </small>
              </span>
              <span className="flex items-center gap-1 text-xs text-[var(--brand)]">
                <span className="max-[480px]:sr-only">{tr("viewRepositoryLabel")}</span>{" "}
                <Icon name="chevron" size={14} />
              </span>
            </a>
          ))
        ) : (
          <Empty
            title={tr("noRepositoriesYet")}
            detail={tr("createAPrivateRepositoryThenPushOver")}
            action={
              <button className="j-btn j-btn-primary j-btn-sm" onClick={onNewRepo}>
                <Icon name="plus" size={15} />
                {tr("newRepository")}
              </button>
            }
          />
        )}
      </div>
      {admin && <RepositoryTrash key={data.identity?.user.id} api={api} refresh={refresh} />}
    </>
  );
}
