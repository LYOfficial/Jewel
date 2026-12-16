// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useEffect, useState, type FormEvent } from "react";
import { ApiError, asError, parseDate, useFeedback, useLanguage } from "../i18n";
import type { Api, Repository } from "./JewelApp";

type Item = { id: string; title: string; owner: string; name: string; writable: boolean; expires_at: string };
const endpoint = "/api/v1/git-tokens";

export default function GitTokens({
  api,
  repositories,
  username,
}: {
  api: Api;
  repositories: Repository[];
  username: string;
}) {
  const { tr, locale } = useLanguage();
  const [items, setItems] = useState<Item[]>();
  const [adding, setAdding] = useState(false);
  const [busy, setBusy] = useState(false);
  const [version, setVersion] = useState(0);
  const [issued, setIssued] = useState<{ id: string; secret: string }>();
  const [copied, setCopied] = useState(false);
  const [error, setError] = useFeedback();
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    api<{ items: Item[] }>(endpoint, { signal })
      .then(({ items }) => {
        if (!signal.aborted) setItems(items);
      })
      .catch((e) => {
        if (!signal.aborted) setError(asError(e));
      });
    return () => controller.abort();
  }, [api, version]);

  function refresh() {
    setError("");
    setItems(undefined);
    setVersion((n) => n + 1);
  }

  async function change(event?: FormEvent<HTMLFormElement>, item?: Item) {
    event?.preventDefault();
    if (busy || !items) return;
    if (item && !confirm(tr("gitTokenConfirm", item.title, `${item.owner}/${item.name}`))) return;
    setBusy(true);
    setError("");
    try {
      if (item) {
        await api(`${endpoint}/${item.id}/revoke`, { method: "POST" });
        setItems(items.filter((t) => t.id !== item.id));
        if (issued?.id === item.id) setIssued(undefined);
      } else if (event) {
        const form = new FormData(event.currentTarget);
        const body = JSON.stringify({
          title: String(form.get("title")).trim(),
          repository_id: form.get("repository"),
          writable: form.get("access") === "write",
          days: Number(form.get("days")),
        });
        const result = await api<{ item: Item; token: string }>(endpoint, { method: "POST", body });
        setIssued({ id: result.item.id, secret: result.token });
        setCopied(false);
        setItems([result.item, ...items]);
        setAdding(false);
      }
    } catch (e) {
      if (e instanceof ApiError && e.status > 0 && e.status < 500 && e.status !== 404) setError(asError(e));
      else {
        setIssued(undefined);
        setAdding(false);
        setItems(undefined);
        setError("gitTokenUnknown");
      }
    } finally {
      setBusy(false);
    }
  }

  return (
    <section aria-label={tr("gitTokens")} className="j-card min-w-0 space-y-3 p-[18px] text-sm">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <b>{tr("gitTokens")}</b>
        {!adding && !issued && (
          <button
            className="j-btn j-btn-sm"
            disabled={busy || !items || !repositories.length || !window.isSecureContext}
            onClick={() => {
              setError("");
              setAdding(true);
            }}
          >
            {tr("gitTokenAdd")}
          </button>
        )}
      </div>
      <p className="text-xs text-[var(--muted)]">{tr("gitTokenHelp")}</p>
      {!window.isSecureContext && <p role="alert">{tr("thisConnectionIsNotEncryptedOpenJewel")}</p>}
      {adding && (
        <form onSubmit={change}>
          <fieldset disabled={busy} className="grid min-w-0 gap-3 rounded-lg bg-[var(--bg2)] p-3 sm:grid-cols-2">
            <label>
              {tr("name")}
              <input
                className="j-input mt-1"
                name="title"
                required
                maxLength={80}
                pattern=".*\S.*"
                autoComplete="off"
              />
            </label>
            <label className="min-w-0">
              {tr("repository")}
              <select name="repository" className="j-input mt-1" required defaultValue="">
                <option disabled value="">
                  {tr("gitTokenChoose")}
                </option>
                {repositories.map((r) => (
                  <option key={r.id} value={r.id}>
                    {r.owner}/{r.name}
                  </option>
                ))}
              </select>
            </label>
            <label>
              {tr("gitTokenScope")}
              <select className="j-input mt-1" name="access">
                <option value="read">{tr("readOnly")}</option>
                <option value="write">{tr("gitTokenWrite")}</option>
              </select>
            </label>
            <label>
              {tr("gitTokenDays")}
              <input type="number" className="j-input mt-1" min={1} max={365} defaultValue={30} required name="days" />
            </label>
            <div className="col-span-full flex flex-wrap justify-end gap-2">
              <button
                type="button"
                className="j-btn j-btn-sm"
                onClick={() => {
                  setAdding(false);
                  setError("");
                }}
              >
                {tr("cancel")}
              </button>
              <button type="submit" className="j-btn j-btn-sm j-btn-primary">
                {tr("gitTokenCreate")}
              </button>
            </div>
          </fieldset>
        </form>
      )}
      {issued && (
        <div role="status" className="space-y-2 rounded-lg bg-[var(--bg2)] p-3">
          <p className="break-words">{tr("gitTokenOnce", username)}</p>
          <code className="block select-all break-all text-xs">{issued.secret}</code>
          <div className="flex flex-wrap justify-end gap-2">
            <button
              className="j-btn j-btn-sm"
              onClick={async () => {
                try {
                  await navigator.clipboard.writeText(issued.secret);
                  setCopied(true);
                  setError("");
                } catch {
                  setError("yourBrowserCannotAccessTheClipboardCopy");
                }
              }}
            >
              {tr(copied ? "copied" : "gitTokenCopy")}
            </button>
            <button
              className="j-btn j-btn-sm"
              onClick={() => {
                setIssued(undefined);
                setError("");
              }}
            >
              {tr("done")}
            </button>
          </div>
        </div>
      )}
      {items?.map((t) => (
        <div className="flex flex-wrap items-center gap-2 border-t border-[var(--line2)] pt-3" key={t.id}>
          <div className="min-w-0 flex-1 break-all">
            <b>{t.title}</b> · {t.owner}/{t.name}
            <p className="mt-1 break-normal text-xs text-[var(--muted)]">
              {tr(t.writable ? "gitTokenWrite" : "readOnly")}
              {tr("expiresAt", parseDate(t.expires_at).toLocaleString(locale))}
            </p>
          </div>
          <button className="j-btn j-btn-sm" disabled={busy || adding} onClick={() => void change(undefined, t)}>
            {tr("gitTokenRevoke")}
          </button>
        </div>
      ))}
      {error && (
        <div role="alert" className="text-[var(--bad)]">
          {error}{" "}
          {!items && (
            <button type="button" className="j-btn j-btn-sm" onClick={refresh}>
              {tr("refresh")}
            </button>
          )}
        </div>
      )}
    </section>
  );
}
