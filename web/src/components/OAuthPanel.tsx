// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useState } from "react";

type Api = <T>(path: string, init?: RequestInit) => Promise<T>;
type Provider = "github" | "gitee";
type Link = { provider: Provider; login: string; aliases: number };
type Client = { provider: Provider; callback: string | null; client_id: string | null };
const labels = { github: "GitHub", gitee: "Gitee" };
const path = "/api/v1/oauth";
const browserKey = "jewel_oauth_browser";

async function begin(api: Api, provider: Provider, intent: "link" | "login") {
  const { url, browser } = await api<{ url: string; browser: string }>(`${path}/start`, {
    method: "POST",
    body: JSON.stringify({ provider, intent }),
  });
  const callback = new URL(url).searchParams.get("redirect_uri");
  if (!callback || new URL(callback).origin !== location.origin)
    throw new Error("请从管理员配置的 Jewel 地址发起授权。");
  sessionStorage.setItem(browserKey, browser);
  location.assign(url);
}

// Authorization codes are removed before rendering any user interface. The tab
// secret and the original session are both required to complete a link.
export function finishOAuth(api: Api) {
  const provider = location.pathname.match(/^\/oauth\/(github|gitee)\/callback$/)?.[1];
  if (!provider) return null;
  const params = new URLSearchParams(location.search);
  const code = params.get("code"),
    state = params.get("state"),
    browser = sessionStorage.getItem(browserKey);
  const destination = localStorage.getItem("jewel_token") ? "/#/settings" : "/#/login";
  history.replaceState(null, "", destination);
  sessionStorage.removeItem(browserKey);
  if (!browser || !code || !state) return Promise.reject(new Error("授权已取消或已过期，请重新发起。"));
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
    if (linked && !confirm(`解除 ${labels[provider]} 关联？历史贡献将不再按此关联归属。`)) return;
    setError("");
    setBusy(true);
    try {
      if (!linked) return await begin(api, provider, link ? "link" : "login");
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
          <h2 className="font-bold">关联账号</h2>
          <p className="text-[var(--muted)]">
            {providers.length ? "关联后可用对应账号登录。此操作不会申请仓库权限。" : "管理员尚未启用第三方登录。"}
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
                {labels[provider]} {existing ? `· @${existing.login} · ${existing.aliases} 个署名别名` : ""}
                {!providers.includes(provider) && " · 已停用"}
              </span>
            )}
            <button
              className={link ? "j-btn j-btn-sm" : "j-btn w-full"}
              type="button"
              disabled={busy}
              onClick={() => void act(provider, !!existing)}
            >
              {link ? `${existing ? "解除关联" : "关联"} ${labels[provider]}` : `使用 ${labels[provider]} 登录`}
            </button>
          </div>
        );
      })}
    </div>
  );
}

export function OAuthAdmin({ api }: { api: Api }) {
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
    if (!form && !confirm(`停用 ${labels[provider]} 登录并删除应用凭据？已关联的账号会保留。`)) return;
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
      <h2 className="font-bold">第三方登录</h2>
      <p className="text-[var(--muted)]">仅允许已关联的本地账号登录。请在提供方登记回调地址，再填写应用凭据。</p>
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
              <span className={`j-chip ${c.client_id ? "j-chip-ok" : ""}`}>{c.client_id ? "已启用" : "未启用"}</span>
              {c.client_id && (
                <button
                  type="button"
                  className="j-btn j-btn-sm ml-auto"
                  disabled={busy}
                  onClick={() => void update(c.provider)}
                >
                  停用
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
                      setError("请手动复制回调地址");
                    }
                  }}
                >
                  复制回调地址
                </button>
              </div>
            ) : (
              <p className="break-all text-[var(--muted)]">请将 JEWEL_PUBLIC_BASE_URL 配置为 HTTPS 或本机回环地址。</p>
            )}
            {c.callback &&
              (window.isSecureContext ? (
                <>
                  <label>
                    Client ID
                    <input
                      required
                      maxLength={256}
                      name="client_id"
                      className="j-input mt-1"
                      defaultValue={c.client_id ?? ""}
                    />
                  </label>
                  <label>
                    Client Secret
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
                    {c.client_id ? "更新凭据" : "启用"} {labels[c.provider]}
                  </button>
                </>
              ) : (
                <p>请使用 HTTPS 或本机回环地址配置应用凭据。</p>
              ))}
          </form>
        ))}
      </div>
    </section>
  );
}
