// SPDX-License-Identifier: GPL-3.0-or-later
import { useRef, useState } from "react";
import { asError, useFeedback, useLanguage } from "../i18n";
import { Icon } from "./Icon";

type Target = { attempt: string; roles: string[] };
type Row = {
  sequence: number;
  info: { kind: string; attempt?: string; author?: string; data?: { role?: string; text?: string; sequence?: number } };
};
type Props = {
  api: <T>(path: string, init: RequestInit) => Promise<T>;
  url: string;
  target?: Target;
  group: boolean;
  filter: string;
  events: Row[];
};

function requestId() {
  return Array.from(crypto.getRandomValues(new Uint8Array(16)), (b) => b.toString(16).padStart(2, "0")).join("");
}

export default function RunGuidance({ target, api, url, events, group, filter }: Props) {
  const { tr, term } = useLanguage();
  const [draft, setDraft] = useState<{ attempt: string; role: string; text: string; request_id: string }>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useFeedback();
  const [sent, setSent] = useState<number>();
  const [recipient, setRecipient] = useState<{ attempt: string; role: string; filter: string }>();
  const pending = useRef(false);
  const roles = target?.roles ?? [];
  const selected =
    recipient && recipient.attempt === target?.attempt && recipient.filter === filter && roles.includes(recipient.role)
      ? recipient.role
      : undefined;
  const role =
    draft?.role || selected || (roles.includes(filter) ? filter : roles.includes("planner") ? "planner" : roles[0]);
  const stale = !!draft && (draft.attempt !== target?.attempt || !roles.includes(draft.role));
  const requests = events.filter((e) => e.info.kind === "guidance.queued" && typeof e.info.data?.text === "string");
  const answered = new Set(
    events.filter((e) => e.info.kind === "guidance.responded").map((e) => e.info.data?.sequence),
  );
  const full = target && requests.filter((e) => e.info.attempt === target.attempt).length >= 8;
  const latest = requests.filter((e) => !filter || e.info.data?.role === filter || e.sequence === sent).at(-1);
  function edit(text: string, nextRole: string) {
    setError("");
    setSent(undefined);
    if (!target) return;
    setRecipient({ role: nextRole, attempt: target.attempt, filter });
    setDraft(text ? { text, role: nextRole, request_id: requestId(), attempt: target.attempt } : undefined);
  }
  async function send() {
    if (!draft?.text.trim() || pending.current || stale || full) return;
    pending.current = true;
    setBusy(true);
    setError("");
    try {
      const { sequence } = await api<{ sequence: number }>(url, {
        method: "POST",
        body: JSON.stringify(draft),
        signal: AbortSignal.timeout(12000),
      });
      if (!Number.isSafeInteger(sequence)) throw new Error("Failed to fetch");
      setSent(sequence);
      setDraft(undefined);
    } catch (e) {
      setError(asError(e));
    } finally {
      setBusy(false);
      pending.current = false;
    }
  }
  const awaiting = sent !== undefined && !requests.some((e) => e.sequence === sent);
  if (!latest && !target && !draft && !awaiting) return null;
  return (
    <section
      className="j-run-guidance space-y-2 border-t border-[var(--line2)] px-4 py-3 text-xs"
      aria-label={tr("guidanceLabel")}
    >
      <div role="status">
        {awaiting ? (
          <p>
            {term("guidance.queued")} · #{sent}
          </p>
        ) : (
          latest && (
            <p className="break-all">
              <span className="j-muted">
                #{latest.sequence} · {String(latest.info.author)} → {term(String(latest.info.data?.role))} ·{" "}
              </span>
              <strong>
                {answered.has(latest.sequence)
                  ? term("guidance.responded")
                  : latest.info.attempt === target?.attempt && roles.includes(String(latest.info.data?.role))
                    ? term("guidance.queued")
                    : tr("guideUnconfirmed")}
              </strong>{" "}
              · {latest.info.data?.text}
            </p>
          )
        )}
      </div>
      {stale ? (
        <div className="break-all">
          <p>
            {tr("guideStopped")} · {draft?.text}
          </p>
          <button
            className="j-btn j-btn-sm mt-2 min-h-11"
            disabled={busy}
            onClick={() => {
              setDraft(undefined);
              setError("");
            }}
          >
            {tr("close")}
          </button>
        </div>
      ) : (
        target && (
          <form
            onSubmit={(e) => {
              e.preventDefault();
              void send();
            }}
          >
            <fieldset disabled={busy || !!full} className="flex min-w-0 flex-wrap items-center gap-2">
              {(group || roles.length > 1 || role !== "coder") && (
                <select
                  className="j-input min-h-11 w-auto text-sm"
                  aria-label={tr("role")}
                  value={role}
                  onChange={(e) => edit(draft?.text ?? "", e.target.value)}
                >
                  {roles.map((r) => (
                    <option key={r} value={r}>
                      {term(r)}
                    </option>
                  ))}
                </select>
              )}
              <div className="flex min-w-0 flex-[1_1_210px] gap-2">
                <input
                  className="j-input min-h-11 text-sm max-[820px]:text-base"
                  aria-label={tr("guidanceLabel")}
                  placeholder={tr("guidePlaceholder")}
                  autoComplete="off"
                  value={draft?.text ?? ""}
                  maxLength={500}
                  onChange={(e) => edit(e.target.value, role)}
                />
                <button
                  className="j-btn j-btn-primary min-h-11 min-w-11"
                  aria-label={tr("send")}
                  title={tr("send")}
                  disabled={!draft?.text.trim()}
                >
                  <Icon name="send" size={16} />
                </button>
              </div>
            </fieldset>
            <p className="j-muted mt-2">{tr(full ? "guideFull" : "guideHint")}</p>
          </form>
        )
      )}
      {error && (
        <p role="alert" className="text-[var(--bad)]">
          {error}
        </p>
      )}
    </section>
  );
}
