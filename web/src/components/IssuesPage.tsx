// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { ApiError, asError, useFeedback, useLanguage } from "../i18n";
import { Icon } from "./Icon";
import type { Api, DataState, Repository } from "./JewelApp";
import { Chip, Empty, Field } from "./RunShared";
import { type Origin, attribution } from "./attribution";
import { type IssueSummary, issueBase, useIssuePage } from "./IssuePicker";
import { useResource } from "./useResource";

type Row = Origin & IssueSummary & { created_at: string; comment_count: number };
type Issue = Row & {
  repository_id: string;
  body: string;
  updated_at: string;
  task_ids: string[];
  pull_request_ids: string[];
};
type Note = Origin & { id: string; body: string; created_at: string };
type Props = { api: Api; repo: Repository; data: DataState; id?: string; newTask: () => void };
type Draft = { title: string; body: string };
const bytes = (text: string) => new TextEncoder().encode(text).length;
const invalid = (draft: Draft) => !draft.title.trim() || bytes(draft.title) > 200 || bytes(draft.body) > 100000;

function Fields({ value, set }: { value: Draft; set: (d: Draft) => void }) {
  const { tr } = useLanguage();
  return (
    <>
      <Field label={tr("title")}>
        <input
          autoFocus
          className="j-input min-h-11"
          required
          value={value.title}
          onChange={(e) => set({ ...value, title: e.target.value })}
          aria-invalid={bytes(value.title) > 200}
        />
      </Field>
      <small className={bytes(value.title) > 200 ? "text-[var(--bad)]" : "j-muted"}>
        {tr("handoffBytes", bytes(value.title), 200)}
      </small>
      <Field label={tr("description")}>
        <textarea
          className="j-input min-h-32 py-2"
          value={value.body}
          onChange={(e) => set({ ...value, body: e.target.value })}
          aria-invalid={bytes(value.body) > 100000}
        />
      </Field>
      {bytes(value.body) > 90000 && <small>{tr("handoffBytes", bytes(value.body), 100000)}</small>}
    </>
  );
}

function useGuard(dirty: boolean, busy: boolean) {
  const { tr } = useLanguage();
  const submitted = useRef(false);
  const discard = tr("discardUncommittedChanges");
  useEffect(() => {
    if (!dirty && !busy) return;
    const guard = (e: Event) => {
      if (!submitted.current && !e.defaultPrevented && (busy || !window.confirm(discard))) e.preventDefault();
    };
    const unload = (e: BeforeUnloadEvent) => {
      e.preventDefault();
      e.returnValue = true;
    };
    window.addEventListener("jewel:before-route", guard);
    window.addEventListener("beforeunload", unload);
    return () => {
      window.removeEventListener("jewel:before-route", guard);
      window.removeEventListener("beforeunload", unload);
    };
  }, [dirty, busy, discard]);
  return submitted;
}

function Create({ api, repo, close }: { api: Api; repo: Repository; close: (id?: string) => void }) {
  const { tr } = useLanguage();
  const ref = useRef<HTMLDialogElement>(null);
  const [draft, setDraft] = useState({ title: "", body: "" });
  const [error, setError] = useFeedback();
  const [busy, setBusy] = useState(false);
  const dirty = !!(draft.title || draft.body);
  const submitted = useGuard(dirty, busy);
  useLayoutEffect(() => {
    const el = ref.current!;
    el.showModal();
    return () => el.close();
  }, []);
  const cancel = () => {
    if (!busy && (!dirty || window.confirm(tr("discardUncommittedChanges")))) close();
  };
  async function submit() {
    if (busy || invalid(draft)) return;
    setBusy(true);
    setError(null);
    try {
      const result = await api<Issue>(issueBase(repo), { method: "POST", body: JSON.stringify(draft) });
      if (ref.current?.open) {
        submitted.current = true;
        close(result.id);
      }
    } catch (e) {
      setError(asError(e));
      setBusy(false);
    }
  }
  return (
    <dialog
      className="j-card m-auto max-h-[90dvh] w-[min(560px,94vw)] max-w-none overflow-auto text-[var(--text)] shadow-2xl backdrop:bg-slate-950/50 backdrop:backdrop-blur-sm"
      ref={ref}
      aria-labelledby="new-issue"
      onCancel={(e) => {
        e.preventDefault();
        cancel();
      }}
    >
      <h2 className="j-card-head font-bold" id="new-issue">
        {tr("newIssue")}
      </h2>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          void submit();
        }}
      >
        <fieldset disabled={busy} className="min-w-0 space-y-3 p-5">
          <Fields value={draft} set={setDraft} />
          {error && (
            <p role="alert" className="text-sm text-[var(--bad)]">
              {error}
            </p>
          )}
          <div className="flex justify-end gap-2">
            <button type="button" className="j-btn" onClick={cancel}>
              {tr("cancel")}
            </button>
            <button className="j-btn j-btn-primary" disabled={invalid(draft)}>
              {tr("create")}
            </button>
          </div>
        </fieldset>
      </form>
    </dialog>
  );
}

export default function IssuesPage(props: Props) {
  const { api, repo, id } = props;
  const { tr, term, time } = useLanguage();
  const [state, setState] = useState("open");
  const [revision, reload] = useState(0);
  const [creating, setCreating] = useState(false);
  const root = `#/r/${encodeURIComponent(`${repo.owner}~${repo.name}`)}`;
  const { value, error, search, pager, setPage, filter } = useIssuePage<Row>(api, repo, state, revision, !id);
  useEffect(() => {
    if (id) reload((n) => n + 1);
  }, [id]);
  if (id && !/^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/.test(id)) return <Empty title={tr("issueMissing")} />;
  if (id)
    return (
      <>
        <a className="j-btn j-btn-sm mb-3" href={`${root}/issues`}>
          ← {tr("issueList")}
        </a>
        <Detail key={id} {...props} id={id} />
      </>
    );
  return (
    <section id="issue-list">
      <div className="mb-3 flex flex-wrap items-center gap-2">
        <div className="flex gap-1 rounded-xl bg-[var(--bg2)] p-1">
          {(["open", "closed"] as const).map((key) => (
            <button
              key={key}
              aria-pressed={key === state}
              className="min-h-11 rounded-lg px-3 text-[13px] font-semibold aria-pressed:bg-[var(--card)] aria-pressed:text-[var(--brand)] aria-pressed:shadow-sm"
              onClick={() => {
                setState(key);
                setPage(0);
              }}
            >
              {term(key)} {value?.[key] ?? "…"}
            </button>
          ))}
        </div>
        <div className="order-last basis-full min-[720px]:order-none min-[720px]:max-w-72">{search}</div>
        <button className="j-btn j-btn-primary j-btn-sm ml-auto min-h-11" onClick={() => setCreating(true)}>
          <Icon name="plus" size={15} />
          {tr("newIssue")}
        </button>
      </div>
      <div className="j-card overflow-hidden">
        {error ? (
          <Retry error={error} retry={() => reload((n) => n + 1)} />
        ) : !value ? (
          <p className="p-4" role="status">
            {tr("loadingDetails")}
          </p>
        ) : !value.items.length ? (
          <Empty
            title={tr(filter ? "noMatches" : "noIssues")}
            detail={!filter ? tr("trackBugsRequestsOrContextForAgent") : undefined}
          />
        ) : (
          <ul>
            {value.items.map((item) => (
              <li key={item.id} className="border-b border-[var(--line2)] last:border-0">
                <a
                  className="flex items-start gap-3 p-4 hover:bg-[var(--bg2)]"
                  href={`${root}/issue/${encodeURIComponent(item.id)}`}
                >
                  <span className={state === "open" ? "text-[var(--ok)]" : "j-muted"}>
                    <Icon name={state === "open" ? "alert" : "check"} size={18} />
                  </span>
                  <div className="min-w-0 flex-1 [overflow-wrap:anywhere]">
                    <b>{item.title}</b>
                    <p className="j-muted mt-1 text-xs">
                      #{item.original_number || item.id.slice(-8)} · {tr("issueAuthor", attribution(item, tr))} ·{" "}
                      {time(item.created_at)} · {tr("comments")} {item.comment_count}
                    </p>
                  </div>
                </a>
              </li>
            ))}
          </ul>
        )}
        {pager}
      </div>
      {creating && (
        <Create
          api={api}
          repo={repo}
          close={(key) => {
            setCreating(false);
            if (key) location.hash = `${root}/issue/${encodeURIComponent(key)}`;
          }}
        />
      )}
    </section>
  );
}

function Retry({ error, retry }: { error: string; retry: () => void }) {
  const { tr } = useLanguage();
  return (
    <p role="alert" className="flex flex-wrap items-center gap-2 p-4 text-sm text-[var(--bad)]">
      {error}
      <button className="j-btn j-btn-sm" onClick={retry}>
        {tr("retry")}
      </button>
    </p>
  );
}

function Detail({ api, repo, id, data, newTask }: Props & { id: string }) {
  const { tr, time } = useLanguage();
  const base = `/api/v1/issues/${encodeURIComponent(id)}`;
  const [revision, reload] = useState(0);
  const result = useResource<Issue>(api, base, revision);
  const [saved, setSaved] = useState<Issue>();
  const issue = saved ?? result.value;
  const [draft, setDraft] = useState<Draft>();
  const [stale, setStale] = useState(false);
  const [error, setError] = useFeedback();
  const [busy, setBusy] = useState(false);
  const [comment, setComment] = useState("");
  const [notesRevision, reloadNotes] = useState(0);
  const notes = useResource<{ items: Note[] }>(api, `${base}/comments`, notesRevision);
  const [noteError, setNoteError] = useFeedback();
  const changed = !!draft && (draft.title !== issue?.title || draft.body !== issue?.body);
  useGuard(changed || !!comment, busy);
  const refresh = () => {
    setSaved(undefined);
    reload((n) => n + 1);
    reloadNotes((n) => n + 1);
  };
  async function mutate(issue: Issue, fields: object, link = false) {
    if (busy || stale) return;
    setBusy(true);
    setError(null);
    try {
      const next = await api<Issue>(base + (link ? "/links" : ""), {
        method: link ? "POST" : "PATCH",
        body: JSON.stringify({ ...fields, expected_revision: issue.edit_revision }),
      });
      setSaved(next);
      setDraft(undefined);
    } catch (e) {
      if (e instanceof ApiError && e.status === 409) {
        setStale(!!draft);
        setError(draft ? "issueDraftStale" : "issueStale");
        refresh();
      } else setError(asError(e));
    } finally {
      setBusy(false);
    }
  }
  async function send() {
    if (busy || !comment.trim() || bytes(comment) > 100000) return;
    setBusy(true);
    setNoteError(null);
    try {
      await api<Note>(`${base}/comments`, { method: "POST", body: JSON.stringify({ body: comment }) });
      setComment("");
      reloadNotes((n) => n + 1);
    } catch (e) {
      setNoteError(asError(e));
    } finally {
      setBusy(false);
    }
  }
  if (!issue && !draft)
    return result.error ? <Retry error={result.error} retry={refresh} /> : <p role="status">{tr("loadingDetails")}</p>;
  if (issue && issue.repository_id !== repo.id) return <Empty title={tr("issueMissing")} />;
  return (
    <div
      id="issue-detail"
      className="grid min-w-0 items-start gap-4 [overflow-wrap:anywhere] min-[960px]:grid-cols-[minmax(0,1fr)_minmax(260px,30%)]"
    >
      <article className="j-card min-w-0 space-y-4 p-4">
        {issue && (
          <>
            <div className="flex flex-wrap items-center gap-2">
              <Chip value={issue.state} />
              <small className="j-muted">
                {tr("revision")} {issue.edit_revision} · {time(issue.updated_at)}
              </small>
              {issue.source_provider ? (
                <a className="j-btn j-btn-sm ml-auto" href={issue.source_url} target="_blank" rel="noreferrer">
                  {tr("viewOriginal")}
                </a>
              ) : (
                !draft && (
                  <div className="ml-auto flex flex-wrap gap-2">
                    <button
                      className="j-btn j-btn-sm"
                      disabled={busy}
                      onClick={() => {
                        setDraft({ title: issue.title, body: issue.body });
                        setError(null);
                      }}
                    >
                      {tr("edit")}
                    </button>
                    <button
                      className="j-btn j-btn-sm"
                      disabled={busy}
                      onClick={() =>
                        mutate(issue, {
                          title: issue.title,
                          body: issue.body,
                          state: issue.state === "open" ? "closed" : "open",
                        })
                      }
                    >
                      {tr(issue.state === "open" ? "closeIssue" : "reopen")}
                    </button>
                  </div>
                )
              )}
            </div>
            {(!draft || stale) && (
              <div>
                <h2 className="text-xl font-bold">{issue.title}</h2>
                <p className="j-muted mt-1 text-xs">
                  {tr("issueAuthor", attribution(issue, tr))} · {time(issue.created_at)}
                </p>
                <p className="mt-4 text-sm whitespace-pre-wrap">{issue.body || tr("noDescription")}</p>
              </div>
            )}
          </>
        )}
        {error && (
          <p className="rounded-lg bg-[var(--warn-soft)] p-3 text-sm" role="alert">
            {error}
          </p>
        )}
        {!issue && result.error && <Retry error={result.error} retry={refresh} />}
        {draft && (
          <fieldset className="min-w-0 space-y-3" disabled={busy}>
            <Fields value={draft} set={setDraft} />
            <div className="flex flex-wrap gap-2">
              <button
                className="j-btn j-btn-sm"
                onClick={() => {
                  setDraft(undefined);
                  setStale(false);
                  setError(null);
                }}
              >
                {tr("cancelEdit")}
              </button>
              <button
                className="j-btn j-btn-primary j-btn-sm"
                disabled={!issue || stale || !changed || invalid(draft)}
                onClick={() => issue && mutate(issue, { ...draft, state: issue.state })}
              >
                {tr("saveChanges")}
              </button>
            </div>
          </fieldset>
        )}
        <div className="space-y-3 border-t border-[var(--line2)] pt-4">
          <h3 className="text-sm font-semibold">
            {tr("comments")} {notes.value?.items.length ?? "…"}
          </h3>
          {notes.error ? (
            <Retry error={notes.error} retry={() => reloadNotes((n) => n + 1)} />
          ) : (
            notes.value?.items.map((item) => (
              <div className="rounded-xl bg-[var(--bg2)] p-3 text-sm" key={item.id}>
                <b>{attribution(item, tr)}</b> <small className="j-muted">{time(item.created_at)}</small>
                <p className="mt-2 whitespace-pre-wrap">{item.body}</p>
              </div>
            ))
          )}
          <form
            className="space-y-2"
            onSubmit={(e) => {
              e.preventDefault();
              void send();
            }}
          >
            <textarea
              className="j-input min-h-24 py-2"
              aria-label={tr("writeAComment")}
              placeholder={tr("writeAComment")}
              value={comment}
              disabled={busy}
              onChange={(e) => setComment(e.target.value)}
            />
            {bytes(comment) > 90000 && <small>{tr("handoffBytes", bytes(comment), 100000)}</small>}
            {noteError && (
              <p role="alert" className="text-sm text-[var(--bad)]">
                {noteError}
              </p>
            )}
            <button
              className="j-btn j-btn-sm j-btn-primary"
              disabled={busy || !issue || !comment.trim() || bytes(comment) > 100000}
            >
              {tr("send")}
            </button>
          </form>
        </div>
      </article>
      {issue && (
        <Links
          issue={issue}
          data={data}
          disabled={busy || !!draft || !!comment}
          newTask={newTask}
          change={(target, linked) => mutate(issue, { target, linked }, true)}
        />
      )}
    </div>
  );
}

function Links({
  issue,
  data,
  disabled,
  newTask,
  change,
}: {
  issue: Issue;
  data: DataState;
  disabled: boolean;
  newTask: () => void;
  change: (target: object, linked: boolean) => void;
}) {
  const { tr, term } = useLanguage();
  const [choice, setChoice] = useState("");
  const tasks = data.tasks.filter((t) => t.repository_id === issue.repository_id);
  const pulls = data.pullRequests.filter((p) => p.repository_id === issue.repository_id);
  const full = issue.task_ids.length + issue.pull_request_ids.length >= 64;
  const groups = [
    { label: tr("issueTasks"), kind: "task", items: tasks, ids: issue.task_ids },
    { label: tr("pullRequests"), kind: "pull_request", items: pulls, ids: issue.pull_request_ids },
  ];
  return (
    <fieldset disabled={disabled} className="j-card min-w-0 space-y-3 p-4 text-sm">
      <h3 className="font-bold">{tr("issueLinks")}</h3>
      {groups.map(({ label, kind, items, ids }) =>
        ids.map((id) => {
          const item = items.find((row) => row.id === id);
          const title = item?.title ?? id;
          const run = kind === "task" ? data.runs.find((r) => r.task_id === id) : undefined;
          const href =
            kind === "pull_request"
              ? `#/pr/${encodeURIComponent(id)}`
              : run
                ? `#/run/${encodeURIComponent(run.id)}`
                : undefined;
          return (
            <div className="border-b border-[var(--line2)] pb-2" key={kind + id}>
              <small className="j-muted">
                {label} · {id.slice(-8)} {run && term(run.state)}
              </small>
              <div>
                {href ? (
                  <a className="text-[var(--brand)] hover:underline" href={href}>
                    {title}
                  </a>
                ) : (
                  title
                )}
              </div>
              <button
                className="j-muted min-h-10 text-xs hover:underline"
                aria-label={`${tr("unlink")} · ${title}`}
                onClick={() => change({ [kind]: id }, false)}
              >
                {tr("unlink")}
              </button>
            </div>
          );
        }),
      )}
      {full ? (
        <p>{tr("issueLimit")}</p>
      ) : (
        <>
          <select
            className="j-input min-h-11 min-w-0 max-w-full"
            aria-label={tr("issueLinks")}
            value={choice}
            onChange={(e) => setChoice(e.target.value)}
          >
            <option value="">{tr("issueLinks")}</option>
            {groups.map(({ label, kind, items, ids }) => (
              <optgroup key={kind} label={label}>
                {items
                  .filter((row) => !ids.includes(row.id))
                  .map((row) => (
                    <option key={row.id} value={JSON.stringify({ [kind]: row.id })}>
                      {row.title} · {row.id.slice(-8)}
                    </option>
                  ))}
              </optgroup>
            ))}
          </select>
          <div className="flex flex-wrap gap-2">
            <button
              className="j-btn j-btn-sm min-h-11"
              disabled={!choice}
              onClick={() => {
                change(JSON.parse(choice), true);
                setChoice("");
              }}
            >
              {tr("link")}
            </button>
            <button className="j-btn j-btn-primary j-btn-sm min-h-11" onClick={newTask}>
              <Icon name="sparkle" size={15} />
              {tr("issueTask")}
            </button>
          </div>
        </>
      )}
    </fieldset>
  );
}
