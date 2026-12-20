// SPDX-License-Identifier: GPL-3.0-or-later
import { useId } from "react";
import { useLanguage } from "../i18n";
import "./review-draft.css";

const draftMessages = {
  ready: "reviewDraftReady",
  stale: "reviewDraftStale",
  invalid: "reviewDraftInvalid",
  unavailable: "reviewDraftUnavailable",
  uncertain: "reviewDraftUnconfirmed",
} as const;

export function ReviewDraftControls({
  status,
  location,
  busy,
  restore,
  discard,
}: {
  status: "none" | keyof typeof draftMessages;
  location?: string;
  busy: boolean;
  restore: () => void;
  discard: () => void;
}) {
  const { tr } = useLanguage();
  const description = useId();
  if (status === "none") return null;
  const ready = status === "ready";
  return (
    <div className="j-review-draft j-review-draft-bar" data-ready={ready}>
      <div className="j-review-draft-copy" id={description} aria-live="polite" aria-atomic="true">
        <strong>{tr(draftMessages[status])}</strong>
        {ready && location && <bdi className="block font-mono whitespace-pre-wrap">{location}</bdi>}
      </div>
      {status !== "unavailable" && (
        <div className="flex flex-wrap gap-2">
          {ready && (
            <button
              type="button"
              className="j-btn j-btn-primary"
              data-testid="review-draft-restore"
              aria-describedby={description}
              disabled={busy}
              onClick={restore}
            >
              {tr("resume")}
            </button>
          )}
          <button
            type="button"
            className="j-btn j-btn-danger"
            data-testid="review-draft-discard"
            aria-describedby={description}
            disabled={busy}
            onClick={discard}
          >
            {tr("reviewDraftDiscard")}
          </button>
        </div>
      )}
    </div>
  );
}

export function SaveReviewDraft({
  busy,
  disabled,
  save,
  replace,
}: {
  busy: boolean;
  disabled: boolean;
  save: () => void;
  replace: boolean;
}) {
  const { tr } = useLanguage();
  const hint = useId();
  return (
    <div className="j-review-draft">
      <span className="j-review-draft-copy j-muted" id={hint}>
        {tr("reviewDraftHint")}
      </span>
      <button
        type="button"
        className={replace ? "j-btn j-btn-warn" : "j-btn"}
        data-testid="review-draft-save"
        aria-describedby={hint}
        disabled={busy || disabled}
        onClick={save}
      >
        {tr(replace ? "reviewDraftReplace" : "reviewDraftSave")}
      </button>
    </div>
  );
}
