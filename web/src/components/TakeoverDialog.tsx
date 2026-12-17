// SPDX-License-Identifier: GPL-3.0-or-later
import { useLayoutEffect, useRef, useState } from "react";
import { ApiError, MessageError, asError, useFeedback, useLanguage } from "../i18n";
import { Icon } from "./Icon";
import type { Api, LeaseState } from "./JewelApp";
import { validLease } from "./replay";

export type TakeoverPreview = {
  state: string;
  state_version: number;
  return_state: "Queued" | "Reviewing" | "NeedsHuman" | "Working";
  rework_count: number;
  attempt: string | null;
  previous_lease: string | null;
};

export type TakeoverAction = { preview: TakeoverPreview } & (
  | { kind: "acquire"; holder: string }
  | { kind: "return" | "release"; lease: { id: string; holder: string; expires_at: string }; discard?: boolean }
);

const outcome = {
  Queued: "handoffQueued",
  Reviewing: "handoffReview",
  NeedsHuman: "handoffStopped",
  Working: "handoffManual",
} as const;

export default function TakeoverDialog({
  action,
  current,
  active,
  run,
  api,
  refresh,
  close,
}: {
  action: TakeoverAction;
  current?: TakeoverPreview;
  active?: string;
  run: string;
  api: Api;
  refresh: () => Promise<void>;
  close: () => void;
}) {
  const { tr, time } = useLanguage();
  const dialog = useRef<HTMLDialogElement>(null);
  const [note, setNote] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useFeedback();
  const [blocked, setBlocked] = useState<"handoffChanged" | "runUnconfirmed">();
  const { kind, preview } = action;
  const acquire = kind === "acquire";
  const force = kind === "release";
  const limit = force ? 2000 : 20000;
  const bytes = new TextEncoder().encode(force ? note.trim() : note).length;
  // Keep the original lease and draft when a live refresh brings in a new holder.
  const stale =
    !!blocked ||
    !current ||
    current.state_version !== preview.state_version ||
    (acquire
      ? !!active ||
        current.state !== preview.state ||
        current.attempt !== preview.attempt ||
        current.rework_count !== preview.rework_count ||
        current.previous_lease !== preview.previous_lease ||
        current.return_state !== preview.return_state
      : active !== action.lease.id ||
        current.previous_lease !== action.lease.id ||
        current.return_state !== preview.return_state);
  useLayoutEffect(() => {
    const el = dialog.current!;
    el.showModal();
    return () => el.close();
  }, []);

  async function confirm() {
    if (busy || stale || bytes > limit || (force && !bytes)) return;
    setBusy(true);
    setError(null);
    try {
      const receipt = await api<LeaseState>(
        `/api/v1/runs/${encodeURIComponent(run)}/takeover${acquire ? "" : `/${kind}`}`,
        {
          method: "POST",
          body: JSON.stringify(
            acquire
              ? { lease_seconds: 1800, expected: preview }
              : {
                  takeover_id: action.lease.id,
                  ...(force ? { reason: note.trim() } : { note, expected: preview }),
                },
          ),
          signal: AbortSignal.timeout(15000),
        },
        acquire ? 201 : 200,
      );
      const lease = receipt?.takeover;
      if (
        !validLease(receipt, run) ||
        !lease ||
        receipt.workspace !== undefined ||
        lease.holder !== (acquire ? action.holder : action.lease.holder) ||
        lease.status !== (acquire ? "active" : force ? "released" : "returned") ||
        lease.workspace_attempt != null ||
        lease.commit_id != null ||
        (acquire
          ? lease.id === preview.previous_lease || lease.returned_at !== null
          : lease.id !== action.lease.id ||
            lease.expires_at !== action.lease.expires_at ||
            !lease.returned_at ||
            (!force && lease.note !== note))
      )
        throw new Error("invalid lease receipt");
    } catch (e) {
      if (e instanceof ApiError && e.status === 409) setBlocked("handoffChanged");
      else if (
        !(e instanceof MessageError) &&
        (!(e instanceof ApiError) || e.status < 400 || e.status === 408 || e.status >= 500)
      )
        setBlocked("runUnconfirmed");
      else setError(asError(e));
      setBusy(false);
      void refresh();
      return;
    }
    await refresh();
    close();
  }

  return (
    <dialog
      ref={dialog}
      aria-labelledby="handoff-title"
      aria-describedby="handoff-effect"
      onCancel={(e) => {
        e.preventDefault();
        if (!busy) close();
      }}
      className="j-card m-auto max-h-[90dvh] w-[min(460px,94vw)] max-w-none overflow-y-auto text-[var(--text)] shadow-2xl backdrop:bg-slate-950/50 backdrop:backdrop-blur-sm"
    >
      <form
        onSubmit={(e) => {
          e.preventDefault();
          void confirm();
        }}
      >
        <header className="j-card-head">
          <h2 id="handoff-title" className="flex items-center gap-2 font-bold">
            <Icon name="hand" size={18} />
            {tr(acquire ? "takeOver" : force ? "releaseTakeover" : "returnWorkspace")}
          </h2>
          <code className="j-muted text-xs">{run.slice(0, 8)}</code>
        </header>
        <div className="space-y-3 p-[18px] text-sm leading-relaxed">
          <div id="handoff-effect" className="space-y-2 [overflow-wrap:anywhere]">
            {acquire && <p>{tr("takeoverEffect")}</p>}
            {acquire && preview.attempt && (
              <p className="rounded-lg bg-[var(--warn-soft)] p-3">{tr("takeoverDiscard")}</p>
            )}
            {!acquire && (action.discard || preview.attempt) && (
              <p className="rounded-lg bg-[var(--warn-soft)] p-3">{tr("workspaceDiscard")}</p>
            )}
            <p className="j-muted">
              {force ? tr("releaseTakeoverReason", action.lease.holder) : tr(outcome[preview.return_state])}
            </p>
            {!acquire && (
              <p className="text-xs">
                {action.lease.holder} {tr("takeoverExpiry")} {time(action.lease.expires_at)}
              </p>
            )}
          </div>
          {!acquire && (
            <label className="block">
              <span className="flex flex-wrap justify-between gap-1 text-xs font-semibold">
                {tr(force ? "releaseReason" : "handoffNote")}
                <span className={bytes > limit ? "text-[var(--bad)]" : "j-muted"}>
                  {tr("handoffBytes", bytes, limit)}
                </span>
              </span>
              <textarea
                className="j-input mt-2 min-h-28 resize-y py-2 text-base"
                required={force}
                readOnly={busy || stale}
                aria-invalid={bytes > limit}
                value={note}
                onChange={(e) => {
                  setError(null);
                  setNote(e.target.value);
                }}
              />
            </label>
          )}
          {!busy && (stale || error) && (
            <p role="alert" className="text-[var(--bad)]">
              {stale ? tr(blocked ?? "handoffChanged") : error}
            </p>
          )}
        </div>
        <footer className="j-divider flex flex-wrap justify-end gap-2 border-t px-[18px] py-3">
          <button type="button" className="j-btn min-h-11" disabled={busy} onClick={close}>
            {tr(stale ? "close" : "cancel")}
          </button>
          <button
            className={`j-btn min-h-11 ${force ? "j-btn-danger" : "j-btn-primary"}`}
            disabled={busy || stale || bytes > limit || (force && !bytes)}
          >
            {tr(busy ? "working" : acquire ? "confirmTakeover" : force ? "releaseTakeover" : "confirmHandoff")}
          </button>
        </footer>
      </form>
    </dialog>
  );
}
