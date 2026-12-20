// SPDX-License-Identifier: GPL-3.0-or-later
import { useId } from "react";
import { useLanguage } from "../i18n";
import "./code-draft.css";

const warnings = {
  stale: "codeDraftStale",
  invalid: "codeDraftInvalid",
  unavailable: "codeDraftUnavailable",
  uncertain: "codeDraftUnconfirmed",
} as const;

export function CodeDraftControls({
  path,
  status,
  busy,
  dirty,
  save,
  restore,
  discard,
}: {
  path?: string;
  status: "none" | "ready" | keyof typeof warnings;
  busy: boolean;
  dirty: boolean;
  save: () => void;
  restore: () => void;
  discard: () => void;
}) {
  const { tr } = useLanguage();
  const description = useId();
  if (status === "none" && !dirty) return null;
  const canSave = status === "none" || status === "ready";
  const warning = canSave ? null : tr(warnings[status]);
  const replace = status === "ready" && dirty;
  return (
    <div className="j-code-draft" data-warning={!!warning}>
      <p id={description} role="status">
        {path && <code dir="ltr">{path}</code>}
        {warning ? <strong>{warning}</strong> : tr(path ? "codeDraftMultiHint" : "codeDraftHint")}
      </p>
      {status !== "unavailable" && (
        <div className="flex flex-wrap gap-2">
          {dirty && canSave && (
            <button
              type="button"
              className={replace ? "j-btn j-btn-warn" : "j-btn"}
              data-testid="code-draft-save"
              aria-describedby={description}
              disabled={busy}
              onClick={() => {
                if (!replace || window.confirm(tr("confirmAction", tr("codeDraftReplace")))) save();
              }}
            >
              {tr(replace ? "codeDraftReplace" : "codeDraftSave")}
            </button>
          )}
          {!dirty && status === "ready" && (
            <button
              type="button"
              className="j-btn j-btn-primary"
              data-testid="code-draft-restore"
              aria-describedby={description}
              disabled={busy}
              onClick={restore}
            >
              {tr("codeDraftRestore")}
            </button>
          )}
          {status !== "none" && (
            <button
              type="button"
              className="j-btn j-btn-danger"
              data-testid="code-draft-discard"
              aria-describedby={description}
              disabled={busy}
              onClick={() => {
                const prompt = tr("confirmAction", tr("codeDraftDiscard"));
                if (window.confirm(status === "uncertain" ? `${warning}\n${prompt}` : prompt)) discard();
              }}
            >
              {tr("codeDraftDiscard")}
            </button>
          )}
        </div>
      )}
    </div>
  );
}
