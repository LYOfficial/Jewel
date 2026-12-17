// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useState } from "react";
import { useLanguage } from "../i18n";
import type { Api, Repository } from "./JewelApp";
import { useResource } from "./useResource";

export type IssueSummary = { id: string; title: string; edit_revision: number; state: string };
export type IssuePage<T> = { items: T[]; open: number; closed: number; more: boolean };
export function issueBase(repo: Repository) {
  return `/api/v1/repositories/${encodeURIComponent(repo.owner)}/${encodeURIComponent(repo.name)}/issues`;
}

export function useIssuePage<T>(api: Api, repo: Repository, state: string, revision: number, enabled = true) {
  const [page, setPage] = useState(0);
  const [filter, setFilter] = useState("");
  const [query, setQuery] = useState("");
  const [composing, setComposing] = useState(false);
  const waiting = composing || query !== filter.trim();
  useEffect(() => {
    if (!waiting || composing) return;
    const timer = window.setTimeout(() => setQuery(filter.trim()), 250);
    return () => window.clearTimeout(timer);
  }, [waiting, composing, filter]);
  const params = new URLSearchParams({ summary: "true", offset: String(page * 25), state, q: query });
  const result = useResource<IssuePage<T>>(
    api,
    enabled && !waiting ? `${issueBase(repo)}?${params}` : undefined,
    revision,
  );
  const { tr } = useLanguage();
  const search = (
    <input
      className="j-input min-h-11 min-w-0"
      type="search"
      aria-label={tr("findIssues")}
      placeholder={tr("findIssues")}
      value={filter}
      maxLength={128}
      onChange={(e) => {
        setPage(0);
        setFilter(e.target.value);
      }}
      onCompositionStart={() => setComposing(true)}
      onCompositionEnd={() => setComposing(false)}
    />
  );
  const pager = (page > 0 || result.value?.more) && (
    <div className="flex flex-wrap items-center justify-center gap-2 py-3">
      <button type="button" className="j-btn j-btn-sm" disabled={!page} onClick={() => setPage(page - 1)}>
        {tr("inboxPrevious")}
      </button>
      <span aria-live="polite">{page + 1}</span>
      <button type="button" className="j-btn j-btn-sm" disabled={!result.value?.more} onClick={() => setPage(page + 1)}>
        {tr("inboxNext")}
      </button>
    </div>
  );
  return { ...result, search, pager, setPage, filter };
}

export function IssuePicker({ api, repo, select }: { api: Api; repo: Repository; select: (id: string) => void }) {
  const { tr, term } = useLanguage();
  const [revision, reload] = useState(0);
  const { value, error, search, pager } = useIssuePage<IssueSummary>(api, repo, "", revision);
  return (
    <div className="space-y-2 rounded-xl bg-[var(--bg)] p-3 text-sm">
      {search}
      {error ? (
        <button type="button" className="j-btn" onClick={() => reload((n) => n + 1)}>
          {tr("retry")} · {error}
        </button>
      ) : !value ? (
        <p role="status">{tr("loadingDetails")}</p>
      ) : !value.items.length ? (
        <p>{tr("noMatches")}</p>
      ) : (
        <ul className="max-h-48 overflow-y-auto">
          {value.items.map((item) => (
            <li key={item.id}>
              <button
                className="min-h-11 w-full rounded-lg p-2 text-left break-all hover:bg-[var(--brand-soft)]"
                type="button"
                onClick={() => select(item.id)}
              >
                {item.title}{" "}
                <small className="j-muted">
                  {term(item.state)} · {item.id.slice(-8)}
                </small>
              </button>
            </li>
          ))}
        </ul>
      )}
      {pager}
    </div>
  );
}
