// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useState, type FormEvent } from "react";
import { asError, useFeedback, useLanguage } from "../i18n";
import { samePull, writePull, type ReloadPull } from "./pullRequests";
import type { Api, PullRequest } from "./JewelApp";
import { Field } from "./RunShared";

type Action = "edit" | "close" | "reopen";

export default function PullRequestActions({
  api,
  pr,
  reload,
  locked,
  setBusy,
  setChanging,
}: {
  api: Api;
  pr: PullRequest;
  reload: ReloadPull;
  locked: boolean;
  setBusy: (busy: boolean) => void;
  setChanging: (changing: boolean) => void;
}) {
  const { tr } = useLanguage();
  const [draft, setDraft] = useState<{ action: Action; revision: number; title: string; body: string }>();
  const [saving, setSaving] = useState(false);
  const [error, setError] = useFeedback();
  const stale = draft && (draft.revision !== pr.edit_revision || pr.state === "merged");
  function cancel() {
    setDraft(undefined);
    setChanging(false);
  }
  function begin(action: Action) {
    setError(null);
    setChanging(true);
    setDraft({ action, revision: pr.edit_revision, title: pr.title, body: pr.body });
  }
  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!draft || locked || saving || stale) return;
    setSaving(true);
    setBusy(true);
    setError(null);
    try {
      const { action, title, body, revision } = draft;
      await writePull<PullRequest>(
        api,
        reload,
        pr,
        "",
        { action, expected_revision: revision, ...(action === "edit" ? { title, body } : {}) },
        (result) =>
          samePull(result, pr) &&
          result.edit_revision === revision + 1 &&
          result.state === (action === "close" ? "closed" : "open") &&
          result.title === title &&
          result.body === body,
      );
      cancel();
    } catch (reason) {
      setError(asError(reason));
    } finally {
      setSaving(false);
      setBusy(false);
    }
  }
  const open = pr.state === "open";
  if (!draft)
    return (
      <div className="mb-4 flex flex-wrap gap-2">
        {open && (
          <button className="j-btn j-btn-sm max-[821px]:min-h-11" disabled={locked} onClick={() => begin("edit")}>
            {tr("editPull")}
          </button>
        )}
        <button
          className="j-btn j-btn-sm max-[821px]:min-h-11"
          disabled={locked}
          onClick={() => begin(open ? "close" : "reopen")}
        >
          {tr(open ? "closePull" : "reopenPull")}
        </button>
      </div>
    );
  const edit = draft.action === "edit";
  const close = draft.action === "close";
  const submitLabel = tr(edit ? "saveChanges" : close ? "closePull" : "reopenPull");
  return (
    <form
      className="j-card mb-4 space-y-3 p-4 text-sm"
      aria-label={edit ? tr("editPull") : submitLabel}
      onSubmit={submit}
    >
      {edit && (
        <>
          <Field label={tr("title")}>
            <input
              className="j-input"
              autoFocus
              required
              disabled={saving}
              value={draft.title}
              onChange={(e) => setDraft({ ...draft, title: e.target.value })}
            />
          </Field>
          <Field label={tr("description")}>
            <textarea
              aria-label={tr("description")}
              className="j-input min-h-28 py-2"
              disabled={saving}
              value={draft.body}
              onChange={(e) => setDraft({ ...draft, body: e.target.value })}
            />
          </Field>
        </>
      )}
      <p className="text-[var(--muted)]">{tr(edit ? "editPullHint" : close ? "closePullHint" : "reopenPullHint")}</p>
      {(error || stale) && (
        <p role="alert" className="text-[var(--bad)]">
          {stale && edit ? tr("pullDraftStale") : error || tr("refreshFailedShowingPreviousStatus")}
        </p>
      )}
      <div className="flex flex-wrap justify-end gap-2">
        <button className="j-btn max-[821px]:min-h-11" type="button" disabled={saving} onClick={cancel}>
          {tr("cancel")}
        </button>
        <button
          className={`j-btn max-[821px]:min-h-11 ${close ? "j-btn-danger" : "j-btn-primary"}`}
          disabled={
            locked ||
            saving ||
            stale ||
            (edit && (!draft.title.trim() || (pr.title === draft.title && pr.body === draft.body)))
          }
        >
          {submitLabel}
        </button>
      </div>
    </form>
  );
}
