// SPDX-License-Identifier: GPL-3.0-or-later
import { useId } from "react";
import { useLanguage } from "../i18n";
import "./review-draft.css";

const messages = {
  none: "summaryDraftHint",
  ready: "reviewDraftReady",
  stale: "reviewDraftStale",
  invalid: "reviewDraftInvalid",
  uncertain: "reviewDraftUnconfirmed",
  unavailable: "reviewDraftUnavailable",
  restored: "summaryDraftRestored",
} as const;

export function SummaryDraftControls({
  status,
  busy,
  canSave,
  canRestore,
  save,
  restore,
  discard,
  failure,
}: {
  status: keyof typeof messages;
  busy: boolean;
  canSave: boolean;
  canRestore: boolean;
  save: () => void;
  restore: () => void;
  discard: () => void;
  failure?: string | null;
}) {
  const { tr } = useLanguage();
  const description = useId();
  const message = tr(messages[status]);
  const replace = status === "ready" || status === "restored";
  return (
    <div className="j-review-draft" data-summary-draft={status}>
      <div className="j-review-draft-copy" id={description}>
        <p role="status" className={status === "none" || status === "unavailable" ? "j-muted" : "font-semibold"}>
          {message}
        </p>
        {failure && failure !== message && (
          <p role="alert" className="text-[var(--bad)]">
            {failure}
          </p>
        )}
      </div>
      {status !== "unavailable" && (
        <div className={`flex min-w-0 flex-wrap gap-2 ${replace ? "w-full" : ""}`}>
          {(status === "none" || replace) && (
            <button
              type="button"
              className={replace ? "j-btn j-btn-warn flex-1" : "j-btn"}
              data-testid="summary-draft-save"
              aria-describedby={description}
              disabled={busy || !canSave}
              onClick={save}
            >
              {tr(replace ? "reviewDraftReplace" : "reviewDraftSave")}
            </button>
          )}
          {status === "ready" && (
            <button
              type="button"
              className="j-btn j-btn-primary flex-1"
              data-testid="summary-draft-restore"
              aria-describedby={description}
              disabled={busy || !canRestore}
              onClick={restore}
            >
              {tr("codeDraftRestore")}
            </button>
          )}
          {status !== "none" && (
            <button
              type="button"
              className="j-btn j-btn-danger flex-1"
              data-testid="summary-draft-discard"
              aria-describedby={description}
              disabled={busy}
              onClick={discard}
            >
              {tr("reviewDraftDiscard")}
            </button>
          )}
        </div>
      )}
    </div>
  );
}
