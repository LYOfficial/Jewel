// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import { asError, useFeedback, useLanguage } from "../i18n";
import { Icon } from "./Icon";
import { Chip, Empty, Field } from "./RunShared";
import { type Origin, attribution } from "./attribution";

type Issue = Origin & {
  id: string;
  repository_id: string;
  repository_owner: string;
  repository_name: string;
  title: string;
  body: string;
  state: string;
  author: string;
  created_at: string;
  updated_at: string;
};
type IssueComment = Origin & { id: string; issue_id: string; author: string; body: string; created_at: string };

export default function IssuesPage({
  api,
  owner,
  name,
}: {
  api: <T>(path: string, init?: RequestInit) => Promise<T>;
  owner: string;
  name: string;
}) {
  const { tr, time } = useLanguage();
  const [items, setItems] = useState<Issue[]>([]);
  const [selected, setSelected] = useState<Issue | null>(null);
  const [comments, setComments] = useState<IssueComment[]>([]);
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [comment, setComment] = useState("");
  const [open, setOpen] = useState(false);
  const [editing, setEditing] = useState(false);
  const [draftTitle, setDraftTitle] = useState("");
  const [draftBody, setDraftBody] = useState("");
  const commentsVersion = useRef(0);
  const [error, setError] = useFeedback();
  const base = `/api/v1/repositories/${encodeURIComponent(owner)}/${encodeURIComponent(name)}/issues`;
  const load = useCallback(() => {
    setError(null);
    void api<{ items: Issue[] }>(base)
      .then((result) => setItems(result.items))
      .catch((reason) => setError(asError(reason)));
  }, [api, base]);
  const loadComments = useCallback(
    (issue: Issue) => {
      const version = ++commentsVersion.current;
      setComments([]);
      setComment("");
      setEditing(false);
      setSelected(issue);
      setTitle(issue.title);
      setBody(issue.body);
      void api<{ items: IssueComment[] }>(`/api/v1/issues/${encodeURIComponent(issue.id)}/comments`)
        .then((result) => {
          if (version === commentsVersion.current) setComments(result.items);
        })
        .catch((reason) => {
          if (version === commentsVersion.current) setError(asError(reason));
        });
    },
    [api],
  );
  useEffect(() => {
    load();
  }, [load]);
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    try {
      const issued = await api<Issue>(base, {
        method: "POST",
        body: JSON.stringify({ title: draftTitle, body: draftBody }),
      });
      setDraftTitle("");
      setDraftBody("");
      loadComments(issued);
      setOpen(false);
      load();
    } catch (reason) {
      setError(asError(reason));
    }
  };
  const saveIssue = async () => {
    if (!selected) return;
    try {
      const updated = await api<Issue>(`/api/v1/issues/${encodeURIComponent(selected.id)}`, {
        method: "PATCH",
        body: JSON.stringify({ title, body, state: selected.state }),
      });
      setSelected(updated);
      setEditing(false);
      load();
    } catch (reason) {
      setError(asError(reason));
    }
  };
  const toggleState = async () => {
    if (!selected) return;
    try {
      const updated = await api<Issue>(`/api/v1/issues/${encodeURIComponent(selected.id)}`, {
        method: "PATCH",
        body: JSON.stringify({
          title: selected.title,
          body: selected.body,
          state: selected.state === "open" ? "closed" : "open",
        }),
      });
      setSelected(updated);
      load();
    } catch (reason) {
      setError(asError(reason));
    }
  };
  const submitComment = async (event: FormEvent) => {
    event.preventDefault();
    if (!selected || !comment.trim()) return;
    try {
      await api<IssueComment>(`/api/v1/issues/${encodeURIComponent(selected.id)}/comments`, {
        method: "POST",
        body: JSON.stringify({ body: comment }),
      });
      setComment("");
      loadComments(selected);
    } catch (reason) {
      setError(asError(reason));
    }
  };
  return (
    <>
      <div className="mb-3 flex items-center justify-between gap-3">
        <div className="text-sm text-[var(--muted)]">
          {tr("issuesHeading")} {items.length} {tr("totalSuffix")}
        </div>
        <button
          className="j-btn j-btn-primary j-btn-sm"
          onClick={() => {
            setError(null);
            setOpen(true);
          }}
        >
          <Icon name="plus" size={15} />
          {tr("newIssue")}
        </button>
      </div>
      <div className="grid grid-cols-[minmax(0,1fr)_minmax(320px,0.9fr)] gap-4 max-[900px]:grid-cols-1">
        <div className="j-card overflow-hidden">
          {error && <p className="px-[18px] py-3 text-sm text-[var(--bad)]">{error}</p>}
          {items.length ? (
            items.map((issue) => (
              <button
                className={`block w-full border-b px-[18px] py-4 text-left last:border-0 hover:bg-[var(--bg2)] ${selected?.id === issue.id ? "bg-[var(--brand-soft)]" : ""}`}
                style={{ borderColor: "var(--line2)" }}
                key={issue.id}
                onClick={() => loadComments(issue)}
              >
                <div className="flex items-center gap-2">
                  <Chip value={issue.state} />
                  <b className="min-w-0 break-words">
                    {issue.original_number && `#${issue.original_number} · `}
                    {issue.title}
                  </b>
                  <span className="ml-auto text-xs text-[var(--muted)]">{time(issue.created_at)}</span>
                </div>
                <p className="mt-2 line-clamp-2 text-sm text-[var(--muted)]">{issue.body || tr("noDescription")}</p>
                <small className="mt-2 block text-xs text-[var(--faint)]">
                  {tr("issueAuthor", attribution(issue, tr))}
                </small>
              </button>
            ))
          ) : (
            <Empty title={tr("noIssues")} detail={tr("trackBugsRequestsOrContextForAgent")} />
          )}
        </div>
        {selected && (
          <div className="j-card overflow-hidden">
            <div
              className="flex items-center justify-between border-b px-[18px] py-4"
              style={{ borderColor: "var(--line2)" }}
            >
              <div>
                <Chip value={selected.state} />
                <small className="ml-2 text-xs text-[var(--muted)]">{time(selected.updated_at)}</small>
              </div>
              {selected.source_provider ? (
                <a className="j-btn j-btn-sm" href={selected.source_url} target="_blank" rel="noreferrer">
                  {tr("viewOriginal")}
                </a>
              ) : (
                <div className="flex gap-2">
                  <button className="j-btn j-btn-sm" onClick={() => setEditing((value) => !value)}>
                    {editing ? tr("cancelEdit") : tr("edit")}
                  </button>
                  <button className="j-btn j-btn-sm" onClick={toggleState}>
                    {selected.state === "open" ? tr("closeIssue") : tr("reopen")}
                  </button>
                </div>
              )}
            </div>
            <div className="space-y-3 p-[18px]">
              <h2 className="text-lg font-bold">
                {editing ? (
                  <input className="j-input" value={title} onChange={(event) => setTitle(event.target.value)} />
                ) : (
                  selected.title
                )}
              </h2>
              {editing ? (
                <textarea
                  className="j-input min-h-28 py-2"
                  value={body}
                  onChange={(event) => setBody(event.target.value)}
                />
              ) : (
                <p className="whitespace-pre-wrap text-sm text-[var(--muted)]">
                  {selected.body || tr("noDescription")}
                </p>
              )}
              {editing && (
                <button className="j-btn j-btn-primary j-btn-sm" onClick={saveIssue}>
                  {tr("saveChanges")}
                </button>
              )}
              <div className="border-t pt-3" style={{ borderColor: "var(--line2)" }}>
                <h3 className="text-sm font-semibold">
                  {tr("comments")} {comments.length}
                </h3>
                {comments.map((item) => (
                  <div className="mt-2 rounded-lg bg-[var(--bg2)] p-3 text-sm" key={item.id}>
                    <b>{attribution(item, tr)}</b>
                    <small className="ml-2 text-xs text-[var(--muted)]">{time(item.created_at)}</small>
                    <p className="mt-1 whitespace-pre-wrap text-[var(--muted)]">{item.body}</p>
                  </div>
                ))}
                <form className="mt-3 flex gap-2" onSubmit={submitComment}>
                  <input
                    className="j-input"
                    value={comment}
                    onChange={(event) => setComment(event.target.value)}
                    placeholder={tr("writeAComment")}
                  />
                  <button className="j-btn j-btn-sm" type="submit">
                    {tr("send")}
                  </button>
                </form>
              </div>
            </div>
          </div>
        )}
      </div>
      {open && (
        <div className="fixed inset-0 z-[100] flex items-center justify-center bg-slate-950/50 p-5 backdrop-blur-sm">
          <form
            role="dialog"
            aria-label={tr("newIssue")}
            className="j-card max-h-[90dvh] w-full max-w-[560px] overflow-auto"
            onSubmit={submit}
            onKeyDown={(e) => {
              if (e.key === "Escape") setOpen(false);
            }}
          >
            <div
              className="flex items-center justify-between border-b px-6 py-[18px]"
              style={{ borderColor: "var(--line2)" }}
            >
              <h2 className="text-[17px] font-bold">{tr("newIssue")}</h2>
              <button type="button" className="text-xl text-[var(--muted)]" onClick={() => setOpen(false)}>
                ×
              </button>
            </div>
            <div className="space-y-4 p-6">
              {error && (
                <p role="alert" className="text-sm text-[var(--bad)]">
                  {error}
                </p>
              )}
              <Field label={tr("title")}>
                <input
                  className="j-input"
                  required
                  value={draftTitle}
                  onChange={(event) => setDraftTitle(event.target.value)}
                  autoFocus
                />
              </Field>
              <Field label={tr("description")}>
                <textarea
                  className="j-input min-h-32 py-2"
                  value={draftBody}
                  onChange={(event) => setDraftBody(event.target.value)}
                />
              </Field>
            </div>
            <div className="flex justify-end gap-2 border-t px-6 py-3.5" style={{ borderColor: "var(--line2)" }}>
              <button type="button" className="j-btn" onClick={() => setOpen(false)}>
                {tr("cancel")}
              </button>
              <button className="j-btn j-btn-primary" type="submit">
                {tr("create")}
              </button>
            </div>
          </form>
        </div>
      )}
    </>
  );
}
