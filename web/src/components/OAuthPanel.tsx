// SPDX-License-Identifier: GPL-3.0-or-later
import { ApiError, asError, MessageError, useFeedback, useLanguage } from "../i18n";
import { useEffect, useRef, useState } from "react";
import type { Api } from "./JewelApp";
import { oauthBrowserKey, oauthSecret } from "./session";
import { useResource } from "./useResource";

type Provider = "github" | "gitee";
type Link = { provider: Provider; login: string; aliases: number; revision: string; external_id: string };
type Client = { provider: Provider; callback: string | null; client_id: string | null; revision: string };
type Items<T> = { items: T[] };
const labels = { github: "GitHub", gitee: "Gitee" };
const path = "/api/v1/oauth";
const endpoints = { github: "https://github.com/login/oauth/authorize", gitee: "https://gitee.com/oauth/authorize" };
const scopes = { github: "read:user user:email", gitee: "user_info" };
const validRevision = (v: string) => typeof v === "string" && /^[a-f0-9]{64}$/.test(v);
function validProviders(value: Items<Provider>) {
  return (
    Array.isArray(value?.items) &&
    value.items.length <= 2 &&
    new Set(value.items).size === value.items.length &&
    value.items.every((p) => p === "github" || p === "gitee")
  );
}
function validRows(value: Items<Client | Link>) {
  return (
    Array.isArray(value?.items) &&
    value.items.length <= 2 &&
    value.items.every((r) => validRevision(r?.revision)) &&
    validProviders({ items: value.items.map((r) => r.provider) })
  );
}
function validLinks(value: Items<Link>) {
  return (
    validRows(value) &&
    value.items.every(
      (l) =>
        typeof l.login === "string" &&
        /^[a-zA-Z0-9_.-]{1,100}$/.test(l.login) &&
        typeof l.external_id === "string" &&
        /^[1-9]\d*$/.test(l.external_id) &&
        Number.isSafeInteger(l.aliases) &&
        l.aliases >= 0,
    )
  );
}
function validClients(value: Items<Client>) {
  return (
    validRows(value) &&
    value.items.length === 2 &&
    value.items.every((c) => {
      if (c.client_id !== null && (typeof c.client_id !== "string" || !c.client_id.trim() || c.client_id.length > 256))
        return false;
      if (c.callback === null) return true;
      if (typeof c.callback !== "string" || !URL.canParse(c.callback)) return false;
      const url = new URL(c.callback);
      return (
        (url.protocol === "https:" || (url.protocol === "http:" && ["127.0.0.1", "[::1]"].includes(url.hostname))) &&
        c.callback === `${url.origin}/oauth/${c.provider}/callback`
      );
    })
  );
}

function useOAuthChange() {
  const [attempt, setAttempt] = useState(0);
  const [uncertain, setUncertain] = useState(false);
  const [error, setError] = useFeedback();
  function refresh() {
    setUncertain(false);
    setError(null);
    setAttempt((n) => n + 1);
  }
  function failed(e: unknown) {
    if (e instanceof ApiError && [400, 413, 422].includes(e.status)) return setError(e);
    setUncertain(true);
    setError(e instanceof ApiError && e.status === 409 ? "oauthChanged" : "oauthUnconfirmed");
  }
  return { attempt, uncertain, error, setError, refresh, failed };
}

async function begin(api: Api, provider: Provider, intent: "link" | "login", signal: AbortSignal) {
  const result = await api<{ url: string; browser: string }>(
    `${path}/start`,
    {
      method: "POST",
      body: JSON.stringify({ provider, intent }),
      signal,
    },
    200,
  );
  signal.throwIfAborted();
  if (
    !oauthSecret(result?.browser) ||
    typeof result.url !== "string" ||
    !result.url.startsWith(endpoints[provider] + "?")
  )
    throw new MessageError("authorizationFailed");
  const { url, browser } = result;
  const target = new URL(url);
  const params = target.searchParams;
  if (
    target.hash ||
    params.size !== 7 ||
    !params.get("client_id")?.trim() ||
    params.get("response_type") !== "code" ||
    !oauthSecret(params.get("state")) ||
    !oauthSecret(params.get("code_challenge")) ||
    params.get("code_challenge_method") !== "S256" ||
    params.get("scope") !== scopes[provider]
  )
    throw new MessageError("authorizationFailed");
  if (params.get("redirect_uri") !== `${location.origin}/oauth/${provider}/callback`)
    throw new MessageError("startAuthorizationFromTheJewelAddressConfigured");
  sessionStorage.setItem(oauthBrowserKey, browser);
  location.assign(url);
}

export function OAuthButtons({ api, link = false }: { api: Api; link?: boolean }) {
  const { tr } = useLanguage();
  const { attempt, uncertain, error, setError, refresh, failed } = useOAuthChange();
  const enabled = useResource<Items<Provider>>(api, `${path}/providers`, attempt, 12000, validProviders);
  const accounts = useResource<Items<Link>>(
    api,
    link ? "/api/v1/external-identities" : undefined,
    attempt,
    12000,
    validLinks,
  );
  const ready = !!enabled.value && (!link || !!accounts.value);
  const providers = enabled.value?.items ?? [];
  const links = accounts.value?.items ?? [];
  const problem = enabled.error || accounts.error;
  const [busy, setBusy] = useState(false);
  const pending = useRef<AbortController | null>(null);
  useEffect(() => () => pending.current?.abort(), []);
  async function act(provider: Provider, linked?: Link) {
    if (!ready || uncertain || pending.current) return;
    if (linked && !confirm(tr("unlinkPrompt", labels[provider]))) return;
    const controller = new AbortController();
    pending.current = controller;
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]);
    setError("");
    setBusy(true);
    try {
      if (!linked) return await begin(api, provider, link ? "link" : "login", signal);
      const receipt = await api<{ ok: boolean; provider: string; removed_revision: string }>(
        `/api/v1/external-identities/${provider}/unlink`,
        { method: "POST", body: JSON.stringify({ expected_revision: linked.revision }), signal },
        200,
      );
      if (receipt?.ok !== true || receipt.provider !== provider || receipt.removed_revision !== linked.revision)
        throw new MessageError("oauthUnconfirmed");
      refresh();
    } catch (e) {
      if (linked) failed(e);
      else setError(asError(e));
    } finally {
      pending.current = null;
      setBusy(false);
    }
  }
  const choices = ready ? [...new Set([...providers, ...links.map((item) => item.provider)])] : [];
  if (!link && !choices.length && !error && !problem) return null;
  return (
    <div className={link ? "j-card grid gap-3 p-[18px] text-sm" : "mt-3 grid gap-2"}>
      {link && (
        <>
          <h2 className="font-bold">{tr("linkedAccounts")}</h2>
          <p className="text-[var(--muted)]">
            {ready
              ? providers.length
                ? tr("linkAnAccountToSignInWith")
                : tr("thirdPartySignInIsNotEnabled")
              : !problem && tr("loadingDetails")}
          </p>
        </>
      )}
      {(error || problem) && (
        <p className="text-sm text-[var(--bad)]" role="alert">
          {error || problem}
        </p>
      )}
      {(problem || uncertain) && (
        <button type="button" className="j-btn j-btn-sm justify-self-start" onClick={refresh}>
          {tr("refresh")}
        </button>
      )}
      {choices.map((provider) => {
        const existing = links.find((item) => item.provider === provider);
        return (
          <div key={provider} className="flex flex-wrap items-center gap-3">
            {link && (
              <span className="min-w-0 flex-1 break-all">
                {labels[provider]} {existing ? tr("linkedAliases", existing.login, existing.aliases) : ""}
                {!providers.includes(provider) && tr("disabled")}
              </span>
            )}
            <button
              className={link ? "j-btn j-btn-sm" : "j-btn w-full"}
              type="button"
              disabled={busy || uncertain}
              onClick={() => void act(provider, existing)}
            >
              {link
                ? `${existing ? tr("unlink") : tr("link")} ${labels[provider]}`
                : tr("providerLogin", labels[provider])}
            </button>
          </div>
        );
      })}
    </div>
  );
}

export function OAuthAdmin({ api }: { api: Api }) {
  const { tr } = useLanguage();
  const { attempt, uncertain, error, setError, refresh, failed } = useOAuthChange();
  const result = useResource<Items<Client>>(api, "/api/v1/admin/oauth", attempt, 12000, validClients);
  const [busy, setBusy] = useState(false);
  const locked = busy || uncertain;
  async function update({ provider, revision }: Client, form?: HTMLFormElement) {
    if (locked) return;
    if (!form && !confirm(tr("disableLoginPrompt", labels[provider]))) return;
    setBusy(true);
    setError("");
    try {
      const data = form && new FormData(form);
      const receipt = await api<{ ok: boolean; provider: string; enabled: boolean; revision: string }>(
        `/api/v1/admin/oauth/${provider}`,
        {
          method: "POST",
          signal: AbortSignal.timeout(15000),
          body: JSON.stringify(
            data
              ? {
                  expected_revision: revision,
                  enabled: true,
                  client_id: data.get("client_id"),
                  client_secret: data.get("client_secret"),
                }
              : { expected_revision: revision, enabled: false },
          ),
        },
        200,
      );
      if (
        receipt?.ok !== true ||
        receipt.provider !== provider ||
        receipt.enabled !== !!form ||
        !validRevision(receipt.revision) ||
        receipt.revision === revision
      )
        throw new MessageError("oauthUnconfirmed");
      refresh();
    } catch (e) {
      failed(e);
    } finally {
      if (form) form.querySelector<HTMLInputElement>("[name=client_secret]")!.value = "";
      setBusy(false);
    }
  }
  return (
    <section aria-label={tr("thirdPartySignIn")} className="j-card mt-4 grid min-w-0 gap-4 p-5 text-sm">
      <h2 className="font-bold">{tr("thirdPartySignIn")}</h2>
      <p className="text-[var(--muted)]">{tr("onlyLinkedLocalAccountsCanSignIn")}</p>
      {(error || result.error) && (
        <p className="text-[var(--bad)]" role="alert">
          {error || result.error}
        </p>
      )}
      {(result.error || uncertain) && (
        <button type="button" className="j-btn j-btn-sm justify-self-start" onClick={refresh}>
          {tr("refresh")}
        </button>
      )}
      {!result.value && !result.error && <p role="status">{tr("loadingDetails")}</p>}
      <div className="grid min-w-0 gap-5 [grid-template-columns:repeat(auto-fit,minmax(min(100%,240px),1fr))]">
        {result.value?.items.map((c) => (
          <form
            key={`${c.provider}-${c.revision}`}
            className="grid min-w-0 content-start gap-3"
            onSubmit={(e) => {
              e.preventDefault();
              void update(c, e.currentTarget);
            }}
          >
            <div className="flex flex-wrap items-center gap-3">
              <b>{labels[c.provider]}</b>
              <span className={`j-chip ${c.client_id ? "j-chip-ok" : ""}`}>
                {c.client_id ? tr("enabled") : tr("disabledLabel")}
              </span>
              {c.client_id && (
                <button
                  type="button"
                  className="j-btn j-btn-sm ml-auto"
                  disabled={locked}
                  onClick={() => void update(c)}
                >
                  {tr("disable")}
                </button>
              )}
            </div>
            {c.callback ? (
              <div className="flex flex-wrap items-center gap-2">
                <code className="min-w-0 flex-1 break-all text-xs">{c.callback}</code>
                <button
                  type="button"
                  disabled={locked}
                  className="j-btn j-btn-sm"
                  onClick={async () => {
                    try {
                      await navigator.clipboard.writeText(c.callback!);
                      setError("");
                    } catch {
                      setError("copyTheCallbackUrlManually");
                    }
                  }}
                >
                  {tr("copyCallbackUrl")}
                </button>
              </div>
            ) : (
              <p className="break-all text-[var(--muted)]">{tr("setJewelPublicBaseUrlToAn")}</p>
            )}
            {c.callback &&
              (window.isSecureContext ? (
                <>
                  <label>
                    {tr("clientId")}
                    <input
                      required
                      maxLength={256}
                      name="client_id"
                      disabled={locked}
                      className="j-input mt-1"
                      defaultValue={c.client_id ?? ""}
                    />
                  </label>
                  <label>
                    {tr("clientSecret")}
                    <input
                      required
                      maxLength={4096}
                      name="client_secret"
                      disabled={locked}
                      className="j-input mt-1"
                      type="password"
                      autoComplete="new-password"
                    />
                  </label>
                  <button className="j-btn j-btn-primary" disabled={locked}>
                    {c.client_id ? tr("updateCredentials") : tr("enable")} {labels[c.provider]}
                  </button>
                </>
              ) : (
                <p>{tr("useHttpsOrALoopbackAddressTo")}</p>
              ))}
          </form>
        ))}
      </div>
    </section>
  );
}
