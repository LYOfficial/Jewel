// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useState } from "react";

type Api = <T>(path: string, options?: RequestInit) => Promise<T>;
type Target = { id: string; revision: string; server_id: string };
type Entry = { host: string; port: number; tls: boolean };
type Route = {
  hostname: string;
  port: number;
  server_id: string;
  deployment_id: string;
  generation: string;
  enabled: boolean;
  active: boolean;
  current: boolean;
  source: string;
  expires: number | null;
  last_error: string | null;
  retry_at: number;
};
type Config =
  | { enabled: false }
  | {
      enabled: true;
      items: Route[];
      targets: Target[];
      suffixes: string[];
      acme: boolean;
      directory: string;
    };
const endpoint = "/api/v1/proxy";
const date = (t: number) => new Date(t * 1000).toLocaleString("zh-CN", { hour12: false });
function status(r: Route) {
  if (!r.enabled) return ["已停用", ""];
  if (!r.current) return ["部署已变更", "warn"];
  if (r.active) return [r.last_error ? "续期失败 · 仍在服务" : "服务中", r.last_error ? "warn" : "ok"];
  if (r.last_error) return ["签发失败", "bad"];
  if (r.expires && r.expires * 1000 <= Date.now()) return ["已过期", "bad"];
  return r.source === "acme-http01" && !r.expires ? ["等待签发", "run"] : ["未生效", "warn"];
}

export function ProxyPanel({ api, servers }: { api: Api; servers: { id: string; name: string }[] }) {
  const [data, setData] = useState<Config>();
  const [refresh, setRefresh] = useState(0);
  const [target, setTarget] = useState("");
  const [entries, setEntries] = useState<Entry[]>();
  const [domain, setDomain] = useState("");
  const [custom, setCustom] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [loadError, setLoadError] = useState("");
  const [notice, setNotice] = useState("");
  const [adding, setAdding] = useState(false);
  const server = (id: string) => servers.find((s) => s.id === id)?.name ?? id;
  const selected = entries?.find((e) => e.host === domain);
  const config = data?.enabled ? data : undefined;
  const deployment = config?.targets.find((t) => t.id === target);
  const pending = config?.items.some(
    (r) => r.enabled && r.current && !r.expires && !r.last_error && r.source === "acme-http01",
  );
  useEffect(() => {
    const controller = new AbortController();
    const signal = controller.signal;
    let timer: number;
    async function load() {
      try {
        const next = await api<Config>(endpoint, { signal });
        if (!signal.aborted) {
          setData(next);
          setLoadError("");
        }
      } catch (e) {
        if (!signal.aborted) setLoadError(String(e));
      }
      if (!signal.aborted) timer = window.setTimeout(load, pending ? 2500 : 30000);
    }
    void load();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [api, refresh, pending]);
  useEffect(() => {
    if (!target) return;
    const controller = new AbortController();
    const signal = controller.signal;
    api<{ items: Entry[] }>(`/api/v1/deployments/${encodeURIComponent(target)}/expose`, { signal })
      .then((v) => {
        if (!signal.aborted) setEntries(v.items);
      })
      .catch((e) => {
        if (!signal.aborted) {
          setError(String(e));
          setEntries([]);
        }
      });
    return () => controller.abort();
  }, [api, target]);
  function choose(id: string) {
    setTarget(id);
    setDomain("");
    setEntries(undefined);
    setError("");
    setNotice("");
    setCustom(false);
  }
  async function post(path: string, body: object, message: string) {
    setBusy(true);
    setError("");
    setNotice("");
    try {
      await api(path, { method: "POST", body: JSON.stringify(body) });
      if (path === endpoint) {
        setAdding(false);
        choose("");
      }
      setNotice(message);
    } catch (e) {
      setError(String(e).includes("HTTP 409") ? "域名已被使用或部署状态已更改，请刷新后重试。" : String(e));
    } finally {
      setBusy(false);
      setRefresh((n) => n + 1);
    }
  }
  const taken = config?.items.some((r) => r.hostname === domain);
  const allowCustom = typeof window !== "undefined" && window.isSecureContext;
  const canAdd = deployment && selected && !taken && (!selected.tls || (custom ? allowCustom : config?.acme));
  return (
    <div className="grid min-w-0 gap-4 text-sm">
      <div className="flex flex-wrap items-center gap-3">
        <a href="#/servers" className="text-[var(--brand)]">
          服务器池
        </a>
        <span>/</span>
        <h1 className="text-xl font-bold">域名与证书</h1>
        <div className="ml-auto flex gap-2">
          <button className="j-btn" disabled={busy} onClick={() => setRefresh((n) => n + 1)}>
            刷新
          </button>
          {config && !adding && (
            <button
              className="j-btn j-btn-primary"
              disabled={!config.targets.length || busy}
              onClick={() => {
                choose("");
                setAdding(true);
              }}
            >
              添加域名
            </button>
          )}
        </div>
      </div>
      {(loadError || error) && (
        <p className="text-[var(--bad)]" role="alert">
          {loadError || error}
        </p>
      )}
      {notice && (
        <p className="text-[var(--ok)]" role="status">
          {notice}
        </p>
      )}
      {!data && !loadError && <p>正在读取域名配置…</p>}
      {data && !data.enabled && (
        <section className="j-card grid gap-3 p-5">
          <h2 className="font-bold">反向代理未启用</h2>
          <p>
            请在实例环境中设置 <code>JEWEL_PROXY_ENABLED=1</code> 和允许的域名后缀 <code>JEWEL_PROXY_SUFFIXES</code>
            ，配置 HTTP 与 HTTPS 监听地址后重启 Jewel。
          </p>
          <p className="text-[var(--muted)]">应用仅需监听部署机的 127.0.0.1，由 Jewel 通过 SSH 转发访问。</p>
        </section>
      )}
      {config && (
        <>
          <div className="flex flex-wrap items-center gap-2 text-[var(--muted)]">
            允许的域名后缀{" "}
            {config.suffixes.map((s) => (
              <span key={s} className="j-chip break-all">
                {s}
              </span>
            ))}
            <span className="break-all">
              {config.acme ? `ACME · ${new URL(config.directory).hostname}` : "自动签发未开启"}
            </span>
          </div>
          {!config.targets.length && <p>暂无可用目标。请先在已纳管的部署机上完成一次受管发布。</p>}
          {adding && (
            <form
              className="j-card grid min-w-0 gap-4 p-5"
              onSubmit={(e) => {
                e.preventDefault();
                if (!canAdd || !selected || busy) return;
                const fields = new FormData(e.currentTarget);
                const source = selected.tls ? (custom ? "custom" : "acme-http01") : "none";
                void post(
                  endpoint,
                  {
                    deployment_id: target,
                    hostname: selected.host,
                    port: selected.port,
                    source,
                    ...(source === "custom" ? { chain: fields.get("chain"), private_key: fields.get("key") } : {}),
                  },
                  `${domain} 已批准${source === "acme-http01" ? "，正在申请证书" : ""}`,
                );
              }}
            >
              <h2 className="font-bold">批准部署声明中的域名</h2>
              <div className="grid min-w-0 gap-4 md:grid-cols-2">
                <label className="grid min-w-0 gap-2">
                  部署机与版本
                  <select
                    className="j-input min-w-0"
                    value={deployment ? target : ""}
                    disabled={busy}
                    onChange={(e) => choose(e.target.value)}
                  >
                    <option value="">选择成功的部署</option>
                    {config.targets.map((t) => (
                      <option value={t.id} key={t.id}>
                        {server(t.server_id)} · {t.revision.slice(0, 8)}
                      </option>
                    ))}
                  </select>
                </label>
                <label className="grid min-w-0 gap-2">
                  域名与回环端口
                  <select
                    className="j-input min-w-0"
                    value={domain}
                    disabled={busy || !entries?.length || !deployment}
                    onChange={(e) => {
                      setDomain(e.target.value);
                      setCustom(!config.acme);
                      setError("");
                    }}
                  >
                    <option value="">{deployment && !entries ? "正在读取声明…" : "选择域名"}</option>
                    {entries?.map((e) => (
                      <option key={e.host} value={e.host}>
                        {e.host} → 127.0.0.1:{e.port}
                      </option>
                    ))}
                  </select>
                </label>
              </div>
              {target && !deployment && <p>部署版本已变更，请重新选择。</p>}
              {deployment && entries?.length === 0 && (
                <p>该版本没有符合策略的域名。请检查 .jewel/jewel.yml 的 deploy.expose 声明及允许的后缀。</p>
              )}
              {taken && <p className="text-[var(--warn)]">该域名已在列表中。</p>}
              {deployment && selected && !taken && (
                <div key={domain} className="grid min-w-0 gap-3">
                  <p className="break-all">
                    请将 {domain} 的 A / AAAA 记录指向 Jewel 入口。
                    {selected.tls ? "签发成功后，HTTP 请求将自动跳转到 HTTPS。" : "该服务声明为明文 HTTP。"}
                  </p>
                  {selected.tls && (
                    <label>
                      证书来源
                      <select
                        className="j-input mt-2"
                        disabled={busy}
                        value={custom ? "custom" : "acme"}
                        onChange={(e) => setCustom(e.target.value === "custom")}
                      >
                        <option value="acme" disabled={!config.acme}>
                          ACME · HTTP-01（需要公网 80 端口）
                        </option>
                        <option value="custom">自定义证书</option>
                      </select>
                    </label>
                  )}
                  {selected.tls &&
                    custom &&
                    (allowCustom ? (
                      <>
                        <label>
                          证书链 PEM
                          <textarea
                            className="j-input mt-2 h-24 py-2 font-mono"
                            name="chain"
                            required
                            spellCheck={false}
                          />
                        </label>
                        <label>
                          私钥 PEM
                          <textarea
                            className="j-input mt-2 h-24 py-2 font-mono"
                            name="key"
                            required
                            autoComplete="off"
                            spellCheck={false}
                          />
                        </label>
                      </>
                    ) : (
                      <p>请使用 HTTPS 或本机回环地址上传私钥。</p>
                    ))}
                </div>
              )}
              <div className="flex flex-wrap justify-end gap-2">
                <button
                  type="button"
                  className="j-btn"
                  disabled={busy}
                  onClick={() => {
                    setAdding(false);
                    choose("");
                  }}
                >
                  取消
                </button>
                <button type="submit" className="j-btn j-btn-primary" disabled={busy || !canAdd}>
                  批准并启用
                </button>
              </div>
            </form>
          )}
          {!config.items.length && !adding && (
            <div className="j-card p-8 text-center text-[var(--muted)]">尚未批准任何域名</div>
          )}
          {config.items.map((r) => {
            const [label, tone] = status(r);
            const act = (action: string, title: string) => {
              if (action !== "delete" || window.confirm(`删除 ${r.hostname} 的路由和证书？`))
                void post(
                  `${endpoint}/${encodeURIComponent(r.hostname)}`,
                  { generation: r.generation, action },
                  `${r.hostname} 已${title}`,
                );
            };
            return (
              <section className="j-card grid min-w-0 gap-3 p-5" key={r.hostname}>
                <div className="flex flex-wrap items-center gap-3">
                  <h2 className="break-all font-bold">{r.hostname}</h2>
                  <span className={`j-chip ${tone ? `j-chip-${tone}` : ""}`}>{label}</span>
                  <div className="ml-auto flex gap-2">
                    <button
                      className="j-btn j-btn-sm"
                      disabled={busy || (!r.enabled && !r.current)}
                      onClick={() => (r.enabled ? act("disable", "停用") : act("enable", "启用"))}
                    >
                      {r.enabled ? "停用" : "启用"}
                    </button>
                    <button
                      className="j-btn j-btn-sm text-[var(--bad)]"
                      disabled={busy}
                      onClick={() => act("delete", "删除")}
                    >
                      删除
                    </button>
                  </div>
                </div>
                <p className="break-all">
                  {server(r.server_id)} · 127.0.0.1:{r.port}
                </p>
                <p className="text-[var(--muted)]">
                  {r.source === "custom" ? "自定义证书" : r.source === "none" ? "HTTP · 未启用 TLS" : "ACME · HTTP-01"}
                  {r.expires ? ` · ${date(r.expires)} 到期` : ""}
                </p>
                {r.last_error && (
                  <p className="text-[var(--warn)]">
                    {r.last_error}
                    {r.enabled && r.current && config.acme ? ` · ${date(r.retry_at)} 后重试` : ""}
                  </p>
                )}
              </section>
            );
          })}
        </>
      )}
    </div>
  );
}
