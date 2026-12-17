// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useEffect, useLayoutEffect, useRef, useState, type FormEvent } from "react";
import { ApiError, asError, MessageError, parseDate, useFeedback, useLanguage } from "../i18n";
import type { Api, Repository } from "./JewelApp";
import { text, unique, uuid } from "./workflowTriggers";

type Item = { id: string; owner: string; name: string; expires_at: string } & (
  { title: string; writable: boolean } | { username: string; prefix: string }
);

function validItem(item: Item, agent: boolean) {
  if (
    !uuid(item?.id) ||
    !text(item.owner) ||
    !text(item.name) ||
    !text(item.expires_at) ||
    !Number.isFinite(parseDate(item.expires_at).getTime()) ||
    "token" in item
  )
    return false;
  if (agent) {
    if (!("prefix" in item) || "title" in item || "writable" in item || !text(item.username) || !text(item.prefix))
      return false;
    const match = /^agent\/external\/([a-z][a-z0-9-]{2,39})\/[a-z][a-z0-9-]{0,39}\/$/.exec(item.prefix);
    return match?.[1] === item.username;
  }
  return (
    "title" in item &&
    !("prefix" in item) &&
    !("username" in item) &&
    text(item.title) &&
    typeof item.writable === "boolean"
  );
}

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
  const repository = repositories.find((r) => r.id === repositoryId);
  const canPush = repository?.can_push;
  const [items, setItems] = useState<Item[]>();
  const [adding, setAdding] = useState(false);
  const [busy, setBusy] = useState(false);
  const [version, setVersion] = useState(0);
  const [issued, setIssued] = useState<{ id: string; secret: string; username: string }>();
  const [copied, setCopied] = useState(false);
  const [copyFailed, setCopyFailed] = useState(false);
  const [error, setError] = useFeedback();
  const pending = useRef<AbortController | null>(null);
  useLayoutEffect(() => () => pending.current?.abort(), []);
  useEffect(() => {
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]);
    api<{ items: Item[] }>(endpoint, { signal }, 200)
      .then((result) => {
        signal.throwIfAborted();
        const rows = result?.items;
        if (
          !Array.isArray(rows) ||
          rows.length > (agent ? 256 : 32) ||
          !rows.every((row) => validItem(row, agent)) ||
          !unique(rows.map((row) => row.id))
        )
          throw new MessageError("couldNotLoadDataTryAgain");
        setItems(rows);
      })
      .catch((e) => {
        if (!controller.signal.aborted) setError(asError(e));
      });
    return () => controller.abort();
  }, [api, agent, endpoint, version]);

  function refresh() {
    setError("");
    setItems(undefined);
    setVersion((n) => n + 1);
  }

  async function change(event?: FormEvent<HTMLFormElement>, item?: Item) {
    event?.preventDefault();
    if (pending.current || !items || (!item && !repository)) return;
    if (
      item &&
      !confirm(tr("gitTokenConfirm", "prefix" in item ? item.prefix : item.title, `${item.owner}/${item.name}`))
    )
      return;
    const controller = new AbortController();
    pending.current = controller;
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]);
    setBusy(true);
    setError("");
    try {
      if (item) {
        await api(`${endpoint}/${item.id}/revoke`, { method: "POST", signal }, 204);
        signal.throwIfAborted();
        setItems(items.filter((t) => t.id !== item.id));
        if (issued?.id === item.id) setIssued(undefined);
      } else if (event && repository) {
        const form = new FormData(event.currentTarget);
        const title = String(form.get("title")).trim();
        const writable = form.get("access") === "write";
        const body = JSON.stringify({
          ...(agent ? { username: bot, scope } : { title, writable }),
          repository_id: repository.id,
          days: Number(form.get("days")),
        });
        const result = await api<{ item: Item; token: string }>(endpoint, { method: "POST", body, signal }, 201);
        signal.throwIfAborted();
        const row = result?.item;
        if (
          !validItem(row, agent) ||
          row.owner !== repository.owner ||
          row.name !== repository.name ||
          items.some((old) => old.id === row.id) ||
          !text(result.token) ||
          !(agent ? /^jewel_bot_[A-Za-z0-9_-]{43}$/ : /^jewel_git_[A-Za-z0-9_-]{43}$/).test(result.token) ||
          ("prefix" in row
            ? row.prefix !== `agent/external/${bot}/${scope}/`
            : row.title !== title || row.writable !== writable)
        )
          throw new Error();
        setIssued({ id: result.item.id, secret: result.token, username: agent ? bot : identity.username });
        setCopied(false);
        setCopyFailed(false);
        setItems([result.item, ...items]);
        setAdding(false);
        if (agent) void identity.refresh();
      }
    } catch (e) {
      if (controller.signal.aborted) return;
      if (e instanceof ApiError && [400, 413, 422, 429].includes(e.status)) setError(asError(e));
      else {
        setIssued(undefined);
        setAdding(false);
        setItems(undefined);
        if (e instanceof MessageError || (e instanceof ApiError && [401, 403, 404, 409].includes(e.status)))
          setError(asError(e));
        else setError("gitTokenUnknown");
      }
    } finally {
      pending.current = null;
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
              <button type="submit" disabled={!repository} className="j-btn j-btn-sm j-btn-primary">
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
          {copyFailed && <p role="alert">{tr("yourBrowserCannotAccessTheClipboardCopy")}</p>}
          <div className="flex flex-wrap justify-end gap-2">
            <button
              className="j-btn j-btn-sm"
              disabled={busy}
              onClick={async () => {
                try {
                  await navigator.clipboard.writeText(issued.secret);
                  setCopied(true);
                  setCopyFailed(false);
                } catch {
                  setCopied(false);
                  setCopyFailed(true);
                }
              }}
            >
              {tr(copied ? "copied" : "gitTokenCopy")}
            </button>
            <button
              className="j-btn j-btn-sm"
              disabled={busy}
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
