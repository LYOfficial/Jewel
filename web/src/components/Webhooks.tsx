// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useEffect, useState, type FormEvent } from "react";
import { ApiError, useFeedback, useLanguage } from "../i18n";
import type { Api } from "./JewelApp";
import { Field } from "./RunShared";

const events = ["push", "pr", "review", "run", "deploy"] as const;
type Event = (typeof events)[number];
type Delivery = {
  id: string;
  event: Event | "ping";
  created_at: string;
  state: "pending" | "failed" | "delivered";
  attempts: number;
  status: number | null;
  error: string | null;
};
type Hook = {
  id: string;
  host: string;
  events: Event[];
  paused: boolean;
  pending: number;
  dropped: number;
  recent: Delivery[];
};

export default function Webhooks({ api, repository }: { api: Api; repository: string }) {
  const { tr, term, time } = useLanguage();
  const labels = {
    push: tr("hooksPush"),
    pr: tr("pullRequests"),
    review: tr("reviews"),
    run: tr("runs"),
    deploy: tr("deployments"),
    ping: tr("hooksTest"),
  };
  const endpoint = `/api/v1/repositories/${encodeURIComponent(repository)}/webhooks`;
  const [items, setItems] = useState<Hook[]>();
  const [version, reload] = useState(0);
  const [busy, setBusy] = useState(false);
  const [url, setUrl] = useState("");
  const [selected, select] = useState<Event[]>(["push"]);
  const [issued, setIssued] = useState<{ id: string; secret: string }>();
  const [error, setError] = useFeedback();
  useEffect(() => {
    const controller = new AbortController();
    api<{ items: Hook[] }>(endpoint, { signal: AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]) })
      .then((value) => {
        if (!controller.signal.aborted) setItems(value.items);
      })
      .catch(() => {
        if (!controller.signal.aborted) setError("operationFailed");
      });
    return () => controller.abort();
  }, [api, endpoint, version, setError]);
  function refresh() {
    setError("");
    setItems(undefined);
    reload((n) => n + 1);
  }
  async function submit(e: FormEvent<HTMLFormElement>) {
    e.preventDefault();
    if (!items || busy || !selected.length || issued || !window.isSecureContext) return;
    setBusy(true);
    setError("");
    try {
      const receipt = await api<{ id: string; secret: string }>(endpoint, {
        method: "POST",
        body: JSON.stringify({ url: url.trim(), events: selected }),
        signal: AbortSignal.timeout(15000),
      });
      setIssued(receipt);
      setUrl("");
      refresh();
    } catch (e) {
      if (e instanceof ApiError && e.status === 400) setError("hooksHelp");
      else if (e instanceof ApiError && e.status === 503) setError("hooksKey");
      else {
        setItems(undefined);
        setError("hooksConflict");
      }
    } finally {
      setBusy(false);
    }
  }
  async function change(hook: Hook, action: "remove" | "test" | "resume") {
    if (busy || !items) return;
    if (action === "remove" && !confirm(tr("hooksConfirm", `${hook.host} · ${hook.id.slice(-8)}`))) return;
    setBusy(true);
    setError("");
    try {
      await api(`${endpoint}/${hook.id}`, {
        method: "POST",
        body: JSON.stringify({ action }),
        signal: AbortSignal.timeout(15000),
      });
      if (action === "remove" && issued?.id === hook.id) setIssued(undefined);
      refresh();
    } catch {
      setItems(undefined);
      setError("hooksConflict");
    } finally {
      setBusy(false);
    }
  }
  function state(row: Delivery) {
    const success = row.state === "delivered";
    return (
      <span
        className={success ? "text-[var(--ok)]" : row.state === "failed" ? "text-[var(--bad)]" : "text-[var(--muted)]"}
      >
        {term(success ? "success" : row.state)}
        {row.status
          ? ` · HTTP ${row.status}`
          : row.error
            ? ` · ${row.error === "destination" ? tr("hooksHelp") : row.error === "key" ? tr("hooksKey") : tr("operationFailed")}`
            : ""}
      </span>
    );
  }
  return (
    <section
      id="repo-hooks"
      aria-label={tr("hooksTitle")}
      tabIndex={-1}
      className="j-card min-w-0 scroll-mt-20 space-y-3 p-[18px] text-sm [overflow-wrap:anywhere]"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <b>{tr("hooksTitle")}</b>
        <button className="j-btn j-btn-sm" disabled={busy || (!items && !error)} onClick={refresh}>
          {tr("refresh")}
        </button>
      </div>
      <p className="text-xs text-[var(--muted)]">{tr("hooksHelp")}</p>
      {!window.isSecureContext && <p role="alert">{tr("thisConnectionIsNotEncryptedOpenJewel")}</p>}
      {error && (
        <p role="alert" className="text-[var(--bad)]">
          {error}
        </p>
      )}
      {issued ? (
        <div className="space-y-2 rounded-lg bg-[var(--bg2)] p-3" role="status">
          <p>
            {tr("hooksOnce")} · {issued.id.slice(-8)}
          </p>
          <code className="block select-all break-all">{issued.secret}</code>
          <button className="j-btn j-btn-sm" onClick={() => setIssued(undefined)}>
            {tr("close")}
          </button>
        </div>
      ) : (
        <form onSubmit={submit}>
          <fieldset className="grid min-w-0 gap-3" disabled={busy || !items || !window.isSecureContext}>
            <Field label="HTTPS">
              <input
                type="url"
                autoComplete="off"
                spellCheck={false}
                required
                maxLength={1024}
                className="j-input"
                placeholder="https://hooks.example.org/jewel"
                value={url}
                onChange={(e) => setUrl(e.target.value)}
              />
            </Field>
            <div className="flex flex-wrap gap-x-4">
              {events.map((event) => (
                <label key={event} className="flex min-h-10 items-center gap-2">
                  <input
                    type="checkbox"
                    checked={selected.includes(event)}
                    onChange={(e) =>
                      select(e.target.checked ? [...selected, event] : selected.filter((v) => v !== event))
                    }
                  />
                  {labels[event]}
                </label>
              ))}
            </div>
            <button
              disabled={!selected.length || !url.trim() || (items?.length ?? 0) >= 8}
              className="j-btn j-btn-primary justify-self-start"
            >
              {tr("hooksAdd")}
            </button>
          </fieldset>
        </form>
      )}
      {items?.map((hook) => (
        <article key={hook.id} className="space-y-2 border-t border-[var(--line)] pt-4">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <b className="font-mono">{hook.host}</b>
            <span className="font-mono text-xs text-[var(--muted)]">{hook.id.slice(-8)}</span>
          </div>
          <p>{hook.events.map((e) => labels[e]).join(" · ")} · HMAC-SHA256</p>
          <div className="flex flex-wrap items-center gap-2 text-xs">
            <span className={hook.dropped ? "text-[var(--bad)]" : "text-[var(--muted)]"}>
              {tr("hooksCount", hook.pending, hook.dropped)}
            </span>
            {hook.paused ? term("paused") : hook.recent[0] && state(hook.recent[0])}
          </div>
          <div className="flex flex-wrap gap-2">
            <button
              className="j-btn j-btn-sm"
              disabled={busy || hook.recent.some((d) => d.event === "ping" && d.state === "pending")}
              onClick={() => change(hook, hook.paused ? "resume" : "test")}
            >
              {tr(hook.paused ? "resume" : "hooksTest")}
            </button>
            <button className="j-btn j-btn-sm" disabled={busy} onClick={() => change(hook, "remove")}>
              {tr("remove")}
            </button>
          </div>
          {!!hook.recent.length && (
            <details className="text-xs">
              <summary className="cursor-pointer py-2">{tr("hooksHistory")}</summary>
              {hook.recent.map((row) => (
                <div
                  key={row.id}
                  className="flex flex-wrap items-center gap-x-3 gap-y-1 border-t border-[var(--line)] py-2"
                >
                  <time>{time(row.created_at)}</time>
                  <b>{labels[row.event]}</b>
                  {state(row)}
                  <span>{tr("hooksAttempt", row.attempts)}</span>
                  <code className="select-all">{row.id}</code>
                </div>
              ))}
            </details>
          )}
        </article>
      ))}
    </section>
  );
}
