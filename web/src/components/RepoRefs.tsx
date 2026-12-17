// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useEffect, useRef, useState } from "react";
import { useLanguage } from "../i18n";
import { Icon } from "./Icon";
import type { Api, CommitSummary, DataState, Repository } from "./JewelApp";
import { Empty } from "./RunShared";
import TagDialog from "./TagDialog";
import { useResource } from "./useResource";

type Branch = { name: string; object_id: string; subject: string; author: string; committed_at: string };
type Tag = { name: string; object_id: string; annotated: boolean; commit_id: string | null; created_at: string | null };
type Props = { repo: Repository; api: Api; pulls: DataState["pullRequests"]; history: boolean };

function Retry({ message, retry }: { message: string; retry: () => void }) {
  const { tr } = useLanguage();
  return (
    <div className="flex flex-wrap items-center gap-3 p-4 text-sm" role="alert">
      <span className="text-[var(--bad)]">{message}</span>
      <button className="j-btn j-btn-sm" onClick={retry}>
        {tr("retry")}
      </button>
    </div>
  );
}

function ObjectId({ id, name }: { id: string; name: string }) {
  const { tr } = useLanguage();
  const [copy, setCopy] = useState<"copied" | "manual">();
  return (
    <div className="min-w-0 text-xs text-[var(--muted)]">
      <button
        className="min-h-11 font-mono hover:text-[var(--brand)]"
        title={id}
        aria-label={tr("copyObjectId", name)}
        onClick={async () => {
          try {
            await navigator.clipboard.writeText(id);
            setCopy("copied");
          } catch {
            setCopy("manual");
          }
        }}
      >
        {id.slice(0, 12)} <Icon name={copy === "copied" ? "check" : "file"} size={14} />
      </button>
      {copy && (
        <div className="break-all" role="status">
          {copy === "copied" ? (
            tr("copied")
          ) : (
            <>
              {tr("yourBrowserCannotAccessTheClipboardCopy")} <code className="select-all">{id}</code>
            </>
          )}
        </div>
      )}
    </div>
  );
}

const historyLimit = 20;
function History({ api, base, oid }: { api: Api; base: string; oid: string }) {
  const { tr, time } = useLanguage();
  const [revision, refresh] = useState(0);
  const [page, setPage] = useState(0);
  const [path, setPath] = useState("");
  const [draft, setDraft] = useState("");
  const heading = useRef<HTMLHeadingElement>(null);
  const params = new URLSearchParams({
    ref_name: oid,
    offset: String(page * historyLimit),
    limit: String(historyLimit),
  });
  if (path) params.set("path", path);
  const { value, error } = useResource<{ items: CommitSummary[]; more: boolean }>(
    api,
    `${base}/commits?${params}`,
    revision,
  );
  function move(to: number) {
    setPage(to);
    heading.current?.focus({ preventScroll: true });
    heading.current?.scrollIntoView({ block: "start" });
  }
  return (
    <section aria-label={tr("commitsLabel")}>
      <form
        className="flex flex-wrap items-center gap-2 p-3"
        onSubmit={(event) => {
          event.preventDefault();
          setPath(draft);
          move(0);
        }}
      >
        <input
          type="search"
          className="j-input min-h-11 min-w-0 flex-1"
          value={draft}
          onChange={(e) => setDraft(e.target.value)}
          spellCheck={false}
          aria-label={tr("historyPath")}
          placeholder={tr("historyPath")}
        />
        <button className="j-btn min-h-11" disabled={draft === path}>
          {tr("search")}
        </button>
      </form>
      <h3
        ref={heading}
        tabIndex={-1}
        aria-live="polite"
        className="scroll-mt-24 border-b border-[var(--line2)] px-4 pb-3 text-xs text-[var(--muted)] [overflow-wrap:anywhere]"
      >
        {tr("historyPage", page + 1)} · <code>{oid.slice(0, 12)}</code>
        {path && (
          <>
            {" "}
            · <code>{path}</code>{" "}
            <button
              className="j-btn j-btn-sm"
              onClick={() => {
                setDraft("");
                setPath("");
                move(0);
              }}
            >
              {tr("allCommits")}
            </button>
          </>
        )}
      </h3>
      {error ? (
        <Retry message={error} retry={() => refresh(revision + 1)} />
      ) : !value ? (
        <p className="p-4 text-sm" role="status">
          {tr("loadingHistory")}
        </p>
      ) : !value.items.length ? (
        <Empty title={tr("noMatches")} />
      ) : (
        value.items.map((item) => (
          <div
            className="flex flex-wrap items-center gap-x-3 border-b border-[var(--line2)] px-4 py-3 [overflow-wrap:anywhere] last:border-0"
            key={item.id}
          >
            <div className="min-w-0 basis-full min-[720px]:flex-1">
              <b className="block text-sm">{item.subject || tr("emptySubject")}</b>
              <small className="text-xs text-[var(--muted)]">
                {item.author_name} &lt;{item.author_email}&gt; · {time(item.authored_at)}
              </small>
            </div>
            <ObjectId id={item.id} name={item.id.slice(0, 12)} />
          </div>
        ))
      )}
      {(page > 0 || value?.more) && (
        <div className="flex flex-wrap items-center justify-center gap-3 p-3">
          <button className="j-btn min-h-11" disabled={!page} onClick={() => move(page - 1)}>
            {tr("inboxPrevious")}
          </button>
          <button className="j-btn min-h-11" disabled={!value?.more} onClick={() => move(page + 1)}>
            {tr("inboxNext")}
          </button>
        </div>
      )}
    </section>
  );
}

function RefRow({
  item,
  repo,
  pulls,
  api,
  base,
  remove,
}: Omit<Props, "history"> & { item: Branch | Tag; base: string; remove: (item: Tag) => void }) {
  const { tr, time } = useLanguage();
  const [open, setOpen] = useState(false);
  const tag = "annotated" in item;
  const oid = tag ? item.commit_id : item.object_id;
  const date = tag ? item.created_at : item.committed_at;
  const primary = !tag && item.name === repo.default_branch;
  const pull =
    !tag &&
    repo.project_access &&
    pulls.find((p) => p.repository_id === repo.id && p.source_branch === item.name && p.state === "open");
  return (
    <li className="border-b border-[var(--line2)] last:border-0">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 px-4 py-3">
        <div className="min-w-0 basis-full min-[720px]:flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <Icon name={tag ? "git" : "branch"} size={16} />
            <b className="font-mono text-sm break-all">{item.name}</b>
            {primary && <span className="j-chip j-chip-ok">{tr("defaultBranchLabel")}</span>}
            {!tag && item.name.startsWith("agent/") && <span className="j-chip">{tr("agent")}</span>}
            {!tag && (primary || item.name === "main") && (
              <span className="j-chip j-chip-warn">{tr("editProtected")}</span>
            )}
            {tag && <span className="j-chip">{tr(item.annotated ? "annotatedTag" : "lightweightTag")}</span>}
            {pull && (
              <a className="j-chip j-chip-run" title={pull.title} href={`#/pr/${encodeURIComponent(pull.id)}`}>
                {tr("pullRequestsTab")}
              </a>
            )}
          </div>
          <p className="mt-1 truncate text-xs text-[var(--muted)]">
            {!tag && <>{item.author} · </>}
            {date && time(date)}
            {!tag && ` · ${item.subject}`}
            {tag && !oid && <span className="ml-1">{tr("nonCommitTag")}</span>}
          </p>
        </div>
        <ObjectId id={item.object_id} name={item.name} />
        {oid && (
          <button className="j-btn j-btn-sm ml-auto" aria-expanded={open} onClick={() => setOpen(!open)}>
            {tr("commitsLabel")}
          </button>
        )}
        {tag && repo.can_push && (
          <button className="j-btn j-btn-sm min-h-11 text-[var(--bad)]" onClick={() => remove(item)}>
            {tr("deleteTag")}
          </button>
        )}
      </div>
      {open && oid && (
        <div className="border-t border-[var(--line2)] bg-[var(--bg2)]">
          <History api={api} base={base} oid={oid} />
        </div>
      )}
    </li>
  );
}

export default function RepoRefs({ api, repo, pulls, history }: Props) {
  const { tr } = useLanguage();
  const [tags, setTags] = useState(false);
  const [edit, setEdit] = useState<{ target?: Tag }>();
  const [receipt, setReceipt] = useState<{ name: string; object_id: string; deleted: boolean }>();
  const [branch, setBranch] = useState(repo.default_branch);
  const [page, setPage] = useState(0);
  const [filter, setFilter] = useState("");
  const [query, setQuery] = useState("");
  const [composing, setComposing] = useState(false);
  const waiting = tags && (composing || query !== filter.trim());
  useEffect(() => {
    if (!waiting || composing) return;
    const timer = window.setTimeout(() => setQuery(filter.trim()), 250);
    return () => window.clearTimeout(timer);
  }, [waiting, composing, filter]);
  const [revision, refresh] = useState(0);
  const base = `/api/v1/repositories/${encodeURIComponent(repo.owner)}/${encodeURIComponent(repo.name)}`;
  const params = new URLSearchParams({ offset: String(page * 25), limit: "25" });
  if (query) params.set("q", query);
  const url = tags ? `${base}/tags?${params}` : `${base}/branches`;
  const result = useResource<{ items: (Branch | Tag)[]; more?: boolean }>(api, waiting ? undefined : url, revision);
  const items = result.value?.items ?? [];
  const selected = items.find((b) => b.name === branch) ?? items[0];
  const filtered = tags ? items : items.filter((b) => b.name.toLowerCase().includes(filter.trim().toLowerCase()));
  const rows = tags ? items : filtered.slice(page * 25, (page + 1) * 25);
  const more = tags ? result.value?.more : filtered.length > (page + 1) * 25;
  return (
    <section className="min-w-0" id="repo-refs">
      <div className="mb-3 flex flex-wrap items-center gap-2">
        {history ? (
          <select
            className="j-input max-w-[220px]"
            aria-label={tr("viewCommitHistoryByBranch")}
            disabled={!selected}
            value={selected?.name ?? ""}
            onChange={(event) => setBranch(event.target.value)}
          >
            {items.map((b) => (
              <option key={b.name}>{b.name}</option>
            ))}
          </select>
        ) : (
          <>
            <div className="flex gap-1 rounded-xl bg-[var(--bg2)] p-1">
              {[false, true].map((value) => (
                <button
                  key={String(value)}
                  aria-pressed={value === tags}
                  className="min-h-11 rounded-lg px-4 text-[13px] font-semibold aria-pressed:bg-[var(--card)] aria-pressed:text-[var(--brand)] aria-pressed:shadow-sm"
                  onClick={() => {
                    setTags(value);
                    setReceipt(undefined);
                    setPage(0);
                    setFilter("");
                    setComposing(false);
                    setQuery("");
                  }}
                >
                  {tr(value ? "tags" : "branches")}
                </button>
              ))}
            </div>
            <input
              className="j-input order-last min-h-11 min-w-0 basis-full min-[620px]:order-none min-[620px]:max-w-64"
              type="search"
              value={filter}
              maxLength={tags ? 128 : undefined}
              spellCheck={false}
              aria-label={tr(tags ? "tagFilter" : "refFilter")}
              placeholder={tr(tags ? "tagFilter" : "refFilter")}
              onCompositionStart={() => setComposing(true)}
              onCompositionEnd={() => setComposing(false)}
              onChange={(event) => {
                setFilter(event.target.value);
                setPage(0);
              }}
            />
          </>
        )}
        {tags && repo.can_push && (
          <button className="j-btn j-btn-primary min-h-11" onClick={() => setEdit({})}>
            <Icon name="plus" size={15} />
            {tr("createTag")}
          </button>
        )}
        <button
          className="j-btn j-btn-sm ml-auto"
          onClick={() => {
            setPage(0);
            refresh(revision + 1);
          }}
        >
          <Icon name="rotate" size={14} />
          {tr("refresh")}
        </button>
      </div>
      {edit && repo.can_push && (
        <TagDialog
          api={api}
          base={base}
          repo={repo}
          target={edit.target}
          close={(result) => {
            setEdit(undefined);
            if (result) {
              setReceipt({ ...result, deleted: !!edit.target });
              setPage(0);
              if (!edit.target) {
                setFilter(result.name);
                setQuery(result.name);
              }
              refresh(revision + 1);
            }
          }}
        />
      )}
      {receipt && (
        <p className="mb-3 text-sm [overflow-wrap:anywhere]" role="status">
          {tr(receipt.deleted ? "tagDeleted" : "tagCreated", receipt.name)} · <code>{receipt.object_id}</code>
        </p>
      )}
      <div className="j-card">
        {result.error ? (
          <Retry message={result.error} retry={() => refresh(revision + 1)} />
        ) : !result.value ? (
          <p className="p-4 text-sm" role="status">
            {tr(tags ? "loadingTags" : "loadingBranches")}
          </p>
        ) : !selected && tags && query ? (
          <Empty title={tr("noMatches")} />
        ) : !selected ? (
          <Empty
            title={tr(tags ? "noTags" : history ? "noCommits" : "noBranches")}
            detail={
              tags
                ? undefined
                : tr(history ? "historyWillAppearAfterYouPushCommits" : "branchesWillAppearAfterYouPushCommits")
            }
          />
        ) : history ? (
          <History key={`${selected.name}:${selected.object_id}`} api={api} base={base} oid={selected.object_id} />
        ) : !rows.length ? (
          <Empty title={tr("noMatches")} />
        ) : (
          <ul>
            {rows.map((item) => (
              <RefRow
                key={`${item.name}:${item.object_id}`}
                item={item}
                api={api}
                base={base}
                repo={repo}
                pulls={pulls}
                remove={(target) => setEdit({ target })}
              />
            ))}
          </ul>
        )}
        {!history && (page > 0 || more) && (
          <div className="flex items-center justify-center gap-3 border-t border-[var(--line2)] p-3">
            <button className="j-btn j-btn-sm" disabled={!page} onClick={() => setPage(page - 1)}>
              {tr("inboxPrevious")}
            </button>
            <span aria-live="polite">{page + 1}</span>
            <button className="j-btn j-btn-sm" disabled={!more} onClick={() => setPage(page + 1)}>
              {tr("inboxNext")}
            </button>
          </div>
        )}
      </div>
    </section>
  );
}
