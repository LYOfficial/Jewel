// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useEffect, useState, type FormEvent } from "react";
import { ApiError, asError, parseDate, useFeedback, useLanguage } from "../i18n";
import type { Api, Repository } from "./JewelApp";

type Item = { id: string; owner: string; name: string; expires_at: string } & (
  { title: string; writable: boolean } | { username: string; prefix: string }
);

export default function GitTokens({
  api,
  repositories,
  identity,
}: {
  api: Api;
  repositories: Repository[];
  identity: { username: string } | { refresh: () => Promise<void> };
}) {
  const { tr, locale } = useLanguage();
  const agent = "refresh" in identity;
  const endpoint = agent ? "/api/v1/admin/agent-git-tokens" : "/api/v1/git-tokens";
  const heading = tr(agent ? "agentGitTokens" : "gitTokens");
  const [bot, setBot] = useState("");
  const [scope, setScope] = useState("");
  const [repositoryId, setRepositoryId] = useState("");
  const canPush = repositories.find((r) => r.id === repositoryId)?.can_push;
  const [items, setItems] = useState<Item[]>();
  const [adding, setAdding] = useState(false);
  const [busy, setBusy] = useState(false);
  const [version, setVersion] = useState(0);
  const [issued, setIssued] = useState<{ id: string; secret: string; username: string }>();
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
  }, [api, endpoint, version]);

  function refresh() {
    setError("");
    setItems(undefined);
    setVersion((n) => n + 1);
  }

  async function change(event?: FormEvent<HTMLFormElement>, item?: Item) {
    event?.preventDefault();
    if (busy || !items) return;
    if (
      item &&
      !confirm(tr("gitTokenConfirm", "prefix" in item ? item.prefix : item.title, `${item.owner}/${item.name}`))
    )
      return;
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
          ...(agent
            ? { username: bot, scope }
            : { title: String(form.get("title")).trim(), writable: form.get("access") === "write" }),
          repository_id: form.get("repository"),
          days: Number(form.get("days")),
        });
        const result = await api<{ item: Item; token: string }>(endpoint, { method: "POST", body });
        setIssued({ id: result.item.id, secret: result.token, username: agent ? bot : identity.username });
        setCopied(false);
        setItems([result.item, ...items]);
        setAdding(false);
        if (agent) void identity.refresh();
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
    <section aria-label={heading} className="j-card min-w-0 space-y-3 p-[18px] text-sm">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <b>{heading}</b>
        {!adding && !issued && (
          <button
            className="j-btn j-btn-sm"
            disabled={busy || !items || !repositories.length || !window.isSecureContext}
            onClick={() => {
              setError("");
              setBot("");
              setScope("");
              setRepositoryId("");
              setAdding(true);
            }}
          >
            {tr("gitTokenAdd")}
          </button>
        )}
      </div>
      <p className="text-xs text-[var(--muted)]">{tr(agent ? "agentGitHelp" : "gitTokenHelp")}</p>
      {!window.isSecureContext && <p role="alert">{tr("thisConnectionIsNotEncryptedOpenJewel")}</p>}
      {adding && (
        <form onSubmit={change}>
          <fieldset disabled={busy} className="grid min-w-0 gap-3 rounded-lg bg-[var(--bg2)] p-3 sm:grid-cols-2">
            {agent ? (
              <label>
                {tr("agentGitUser")}
                <input
                  className="j-input mt-1"
                  name="username"
                  required
                  pattern="[a-z][a-z0-9\-]{2,39}"
                  maxLength={40}
                  autoComplete="off"
                  autoCapitalize="none"
                  value={bot}
                  onChange={(e) => setBot(e.target.value)}
                  placeholder="build-bot"
                />
              </label>
            ) : (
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
            )}
            <label className="min-w-0">
              {tr("repository")}
              <select
                name="repository"
                className="j-input mt-1"
                required
                value={repositoryId}
                onChange={(e) => setRepositoryId(e.target.value)}
              >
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
            {agent ? (
              <label>
                {tr("agentGitScope")}
                <input
                  className="j-input mt-1"
                  name="scope"
                  required
                  pattern="[a-z][a-z0-9\-]{0,39}"
                  maxLength={40}
                  autoComplete="off"
                  autoCapitalize="none"
                  value={scope}
                  onChange={(e) => setScope(e.target.value)}
                  placeholder="docs"
                />
              </label>
            ) : (
              <label>
                {tr("gitTokenScope")}
                <select key={repositoryId} className="j-input mt-1" name="access">
                  <option value="read">{tr("readOnly")}</option>
                  {canPush && <option value="write">{tr("gitTokenWrite")}</option>}
                </select>
              </label>
            )}
            <label>
              {tr(agent ? "agentGitDays" : "gitTokenDays")}
              <input
                type="number"
                className="j-input mt-1"
                min={1}
                max={agent ? 30 : 365}
                defaultValue={agent ? 7 : 30}
                required
                name="days"
              />
            </label>
            {agent && (
              <div className="col-span-full min-w-0 text-xs text-[var(--muted)]">
                {tr("agentGitPattern")}
                <output className="mt-1 block break-all font-mono">
                  agent/external/{bot || "…"}/{scope || "…"}/
                </output>
              </div>
            )}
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
          <p className="break-words">{tr("gitTokenOnce", issued.username)}</p>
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
            <b>{"prefix" in t ? t.username : t.title}</b> · {t.owner}/{t.name}
            {"prefix" in t && <div className="mt-1 font-mono text-xs">{t.prefix}</div>}
            <p className="mt-1 break-normal text-xs text-[var(--muted)]">
              {tr("prefix" in t ? "agentGitScope" : t.writable ? "gitTokenWrite" : "readOnly")}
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
