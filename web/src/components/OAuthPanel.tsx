// SPDX-License-Identifier: GPL-3.0-or-later
import { useLanguage, type Translator } from "../i18n";
import { useEffect, useState } from "react";

type Api = <T>(path: string, init?: RequestInit) => Promise<T>;
type Provider = "github" | "gitee";
type Link = { provider: Provider; login: string; aliases: number };
type Client = { provider: Provider; callback: string | null; client_id: string | null };
const labels = { github: "GitHub", gitee: "Gitee" };
const path = "/api/v1/oauth";
const browserKey = "jewel_oauth_browser";

async function begin(api: Api, provider: Provider, intent: "link" | "login", tr: Translator["tr"]) {
  const { url, browser } = await api<{ url: string; browser: string }>(`${path}/start`, {
    method: "POST",
    body: JSON.stringify({ provider, intent }),
  });
  const callback = new URL(url).searchParams.get("redirect_uri");
  if (!callback || new URL(callback).origin !== location.origin)
    throw new Error(tr("startAuthorizationFromTheJewelAddressConfigured"));
  sessionStorage.setItem(browserKey, browser);
  location.assign(url);
}

// Authorization codes are removed before rendering any user interface. The tab
// secret and the original session are both required to complete a link.
export function finishOAuth(api: Api, tr: Translator["tr"]) {
  const provider = location.pathname.match(/^\/oauth\/(github|gitee)\/callback$/)?.[1];
  if (!provider) return null;
  const params = new URLSearchParams(location.search);
  const code = params.get("code"),
    state = params.get("state"),
    browser = sessionStorage.getItem(browserKey);
  const destination = localStorage.getItem("jewel_token") ? "/#/settings" : "/#/login";
  history.replaceState(null, "", destination);
  sessionStorage.removeItem(browserKey);
  if (!browser || !code || !state) return Promise.reject(new Error(tr("authorizationWasCancelledOrExpiredTryAgain")));
  return api<{ token: string | null }>(`${path}/finish`, {
    method: "POST",
    body: JSON.stringify({ provider, code, state, browser }),
  }).then(({ token }) => {
    if (token) localStorage.setItem("jewel_token", token);
    history.replaceState(null, "", token ? "/#/" : "/#/settings");
    location.reload();
  });
}

export function OAuthButtons({ api, link = false }: { api: Api; link?: boolean }) {
  const { tr } = useLanguage();
  const [providers, setProviders] = useState<Provider[]>([]);
  const [links, setLinks] = useState<Link[]>([]);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    const controller = new AbortController();
    const signal = controller.signal;
    Promise.all([
      api<{ items: Provider[] }>(`${path}/providers`, { signal }),
      link ? api<{ items: Link[] }>("/api/v1/external-identities", { signal }) : Promise.resolve({ items: [] }),
    ])
      .then(([p, l]) => {
        if (!signal.aborted) {
          setProviders(p.items);
          setLinks(l.items);
        }
      })
      .catch((e) => {
        if (!signal.aborted) setError(String(e));
      });
    return () => controller.abort();
  }, [api, link]);
  async function act(provider: Provider, linked: boolean) {
    if (linked && !confirm(tr("unlinkPrompt", labels[provider]))) return;
    setError("");
    setBusy(true);
    try {
      if (!linked) return await begin(api, provider, link ? "link" : "login", tr);
      await api(`/api/v1/external-identities/${provider}/unlink`, { method: "POST", body: "{}" });
      setLinks((current) => current.filter((item) => item.provider !== provider));
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }
  const choices = [...new Set([...providers, ...links.map((item) => item.provider)])];
  if (!link && !choices.length && !error) return null;
  return (
    <div className={link ? "j-card grid gap-3 p-[18px] text-sm" : "mt-3 grid gap-2"}>
      {link && (
        <>
          <h2 className="font-bold">{tr("linkedAccounts")}</h2>
          <p className="text-[var(--muted)]">
            {providers.length ? tr("linkAnAccountToSignInWith") : tr("thirdPartySignInIsNotEnabled")}
          </p>
        </>
      )}
      {error && (
        <p className="text-sm text-[var(--bad)]" role="alert">
          {error}
        </p>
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
              disabled={busy}
              onClick={() => void act(provider, !!existing)}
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
  const [clients, setClients] = useState<Client[]>([]);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [revision, setRevision] = useState(0);
  useEffect(() => {
    const controller = new AbortController();
    const signal = controller.signal;
    api<{ items: Client[] }>("/api/v1/admin/oauth", { signal })
      .then((r) => {
        if (!signal.aborted) setClients(r.items);
      })
      .catch((e) => {
        if (!signal.aborted) setError(String(e));
      });
    return () => controller.abort();
  }, [api, revision]);
  async function update(provider: Provider, form?: HTMLFormElement) {
    if (!form && !confirm(tr("disableLoginPrompt", labels[provider]))) return;
    setBusy(true);
    setError("");
    try {
      const data = form && new FormData(form);
      await api(`/api/v1/admin/oauth/${provider}`, {
        method: "POST",
        body: JSON.stringify(
          data
            ? { enabled: true, client_id: data.get("client_id"), client_secret: data.get("client_secret") }
            : { enabled: false },
        ),
      });
      form?.reset();
      setRevision((n) => n + 1);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }
  return (
    <section className="j-card mt-4 grid gap-4 p-5 text-sm">
      <h2 className="font-bold">{tr("thirdPartySignIn")}</h2>
      <p className="text-[var(--muted)]">{tr("onlyLinkedLocalAccountsCanSignIn")}</p>
      {error && (
        <p className="text-[var(--bad)]" role="alert">
          {error}
        </p>
      )}
      <div className="grid min-w-0 gap-5 md:grid-cols-2">
        {clients.map((c) => (
          <form
            key={`${c.provider}-${revision}`}
            className="grid min-w-0 content-start gap-3"
            onSubmit={(e) => {
              e.preventDefault();
              void update(c.provider, e.currentTarget);
            }}
          >
            <div className="flex items-center gap-3">
              <b>{labels[c.provider]}</b>
              <span className={`j-chip ${c.client_id ? "j-chip-ok" : ""}`}>
                {c.client_id ? tr("enabled") : tr("disabledLabel")}
              </span>
              {c.client_id && (
                <button
                  type="button"
                  className="j-btn j-btn-sm ml-auto"
                  disabled={busy}
                  onClick={() => void update(c.provider)}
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
                  className="j-btn j-btn-sm"
                  onClick={async () => {
                    try {
                      await navigator.clipboard.writeText(c.callback!);
                      setError("");
                    } catch {
                      setError(tr("copyTheCallbackUrlManually"));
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
                      className="j-input mt-1"
                      type="password"
                      autoComplete="new-password"
                    />
                  </label>
                  <button className="j-btn j-btn-primary" disabled={busy}>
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
