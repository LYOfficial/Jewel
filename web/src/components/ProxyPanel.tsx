// SPDX-License-Identifier: GPL-3.0-or-later
import { asError, useFeedback, useLanguage, useNotice, type Notice, type Translator, ApiError } from "../i18n";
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
  upstream_rtt_us: number | null;
  probed_at: string | null;
  traffic: { requests: number; errors_5xx: number; samples: number; p95_us: number | null } | null;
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
      global_rps: number;
      domain_rps: number;
      hsts_seconds: number | null;
    };
const endpoint = "/api/v1/proxy";
function status(r: Route, tr: Translator["tr"]) {
  if (!r.enabled) return [tr("disabledCaption"), ""];
  if (!r.current) return [tr("deploymentChanged"), "warn"];
  if (r.active) return [r.last_error ? tr("renewalFailedStillServing") : tr("serving"), r.last_error ? "warn" : "ok"];
  if (r.last_error) return [tr("issuanceFailed"), "bad"];
  if (r.expires && r.expires * 1000 <= Date.now()) return [tr("expired"), "bad"];
  return r.source === "acme-http01" && !r.expires ? [tr("awaitingCertificate"), "run"] : [tr("inactive"), "warn"];
}

export function ProxyPanel({ api, servers }: { api: Api; servers: { id: string; name: string }[] }) {
  const { tr, locale, diagnostic, time } = useLanguage();
  const ms = (us: number) => (us / 1000).toLocaleString(locale, { maximumFractionDigits: 3 });
  const date = (t: number) => new Date(t * 1000).toLocaleString(locale, { hour12: false });
  const [data, setData] = useState<Config>();
  const [refresh, setRefresh] = useState(0);
  const [target, setTarget] = useState("");
  const [entries, setEntries] = useState<Entry[]>();
  const [domain, setDomain] = useState("");
  const [custom, setCustom] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useFeedback();
  const [loadError, setLoadError] = useFeedback();
  const [notice, setNotice] = useNotice();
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
        if (!signal.aborted) setLoadError(asError(e));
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
          setError(asError(e));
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
  async function post(path: string, body: object, message: Notice) {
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
      setError(e instanceof ApiError && e.status === 409 ? "theDomainIsTakenOrDeploymentStatus" : asError(e));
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
          {tr("serverPool")}
        </a>
        <span>/</span>
        <h1 className="text-xl font-bold">{tr("domainsAndCertificates")}</h1>
        <div className="ml-auto flex gap-2">
          <button className="j-btn" disabled={busy} onClick={() => setRefresh((n) => n + 1)}>
            {tr("refresh")}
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
              {tr("addDomain")}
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
      {!data && !loadError && <p>{tr("loadingDomainSettings")}</p>}
      {data && !data.enabled && (
        <section className="j-card grid gap-3 p-5">
          <h2 className="font-bold">{tr("reverseProxyDisabled")}</h2>
          <p>
            {tr("set")} <code>JEWEL_PROXY_ENABLED=1</code> {tr("andTheAllowedDomainSuffixes")}{" "}
            <code>JEWEL_PROXY_SUFFIXES</code>
            {tr("configureTheHttpAndHttpsListenersThen")}
          </p>
          <p className="text-[var(--muted)]">{tr("applicationsOnlyNeedToListenOnOn")}</p>
        </section>
      )}
      {config && (
        <>
          <div className="flex flex-wrap items-center gap-2 text-[var(--muted)]">
            {tr("allowedDomainSuffixes")}{" "}
            {config.suffixes.map((s) => (
              <span key={s} className="j-chip break-all">
                {s}
              </span>
            ))}
            <span className="break-all">
              {config.acme ? `ACME · ${new URL(config.directory).hostname}` : tr("automaticIssuanceDisabled")}
            </span>
            {config.global_rps > 0 && <span>{tr("proxyGlobalRate", config.global_rps.toLocaleString(locale))}</span>}
            {config.domain_rps > 0 && <span>{tr("proxyDomainRate", config.domain_rps.toLocaleString(locale))}</span>}
            {config.hsts_seconds != null && (
              <span>
                {config.hsts_seconds
                  ? tr("proxyHsts", config.hsts_seconds.toLocaleString(locale))
                  : tr("proxyHstsClear")}
              </span>
            )}
          </div>
          {!config.targets.length && <p>{tr("noTargetsAvailableCompleteAManagedRelease")}</p>}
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
                  (tr) => tr("approvedDomain", domain, source === "acme-http01" ? tr("requestingCertificate") : ""),
                );
              }}
            >
              <h2 className="font-bold">{tr("approveADomainFromTheDeploymentManifest")}</h2>
              <div className="grid min-w-0 gap-4 md:grid-cols-2">
                <label className="grid min-w-0 gap-2">
                  {tr("hostAndRelease")}
                  <select
                    className="j-input min-w-0"
                    value={deployment ? target : ""}
                    disabled={busy}
                    onChange={(e) => choose(e.target.value)}
                  >
                    <option value="">{tr("selectASuccessfulDeployment")}</option>
                    {config.targets.map((t) => (
                      <option value={t.id} key={t.id}>
                        {server(t.server_id)} · {t.revision.slice(0, 8)}
                      </option>
                    ))}
                  </select>
                </label>
                <label className="grid min-w-0 gap-2">
                  {tr("domainAndLoopbackPort")}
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
                    <option value="">{deployment && !entries ? tr("readingManifest") : tr("selectDomain")}</option>
                    {entries?.map((e) => (
                      <option key={e.host} value={e.host}>
                        {e.host} → 127.0.0.1:{e.port}
                      </option>
                    ))}
                  </select>
                </label>
              </div>
              {target && !deployment && <p>{tr("theReleaseChangedSelectItAgain")}</p>}
              {deployment && entries?.length === 0 && <p>{tr("noDomainsMatchThePolicyCheckDeploy")}</p>}
              {taken && <p className="text-[var(--warn)]">{tr("thisDomainIsAlreadyListed")}</p>}
              {deployment && selected && !taken && (
                <div key={domain} className="grid min-w-0 gap-3">
                  <p className="break-all">
                    {tr("pointThe")} {domain} {tr("aAaaaRecordsToJewel")}
                    {selected.tls ? tr("httpWillRedirectToHttpsOnceThe") : tr("thisServiceDeclaresPlainHttp")}
                  </p>
                  {selected.tls && (
                    <label>
                      {tr("certificateSource")}
                      <select
                        className="j-input mt-2"
                        disabled={busy}
                        value={custom ? "custom" : "acme"}
                        onChange={(e) => setCustom(e.target.value === "custom")}
                      >
                        <option value="acme" disabled={!config.acme}>
                          {tr("acmeHttpRequiresPublicPort")}
                        </option>
                        <option value="custom">{tr("customCertificate")}</option>
                      </select>
                    </label>
                  )}
                  {selected.tls &&
                    custom &&
                    (allowCustom ? (
                      <>
                        <label>
                          {tr("certificateChainPem")}
                          <textarea
                            className="j-input mt-2 h-24 py-2 font-mono"
                            name="chain"
                            required
                            spellCheck={false}
                          />
                        </label>
                        <label>
                          {tr("privateKeyPem")}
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
                      <p>{tr("useHttpsOrALoopbackAddressToLabel")}</p>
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
                  {tr("cancel")}
                </button>
                <button type="submit" className="j-btn j-btn-primary" disabled={busy || !canAdd}>
                  {tr("approveAndEnable")}
                </button>
              </div>
            </form>
          )}
          {!config.items.length && !adding && (
            <div className="j-card p-8 text-center text-[var(--muted)]">{tr("noApprovedDomains")}</div>
          )}
          {config.items.map((r) => {
            const [label, tone] = status(r, tr);
            const act = (action: "delete" | "disable" | "enable") => {
              if (action !== "delete" || window.confirm(tr("deleteRoutePrompt", r.hostname)))
                void post(`${endpoint}/${encodeURIComponent(r.hostname)}`, { generation: r.generation, action }, (tr) =>
                  tr("actionCompleted", r.hostname, tr(action)),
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
                      onClick={() => act(r.enabled ? "disable" : "enable")}
                    >
                      {r.enabled ? tr("disable") : tr("enable")}
                    </button>
                    <button className="j-btn j-btn-sm text-[var(--bad)]" disabled={busy} onClick={() => act("delete")}>
                      {tr("delete")}
                    </button>
                  </div>
                </div>
                <p className="break-all">
                  {server(r.server_id)} · 127.0.0.1:{r.port}
                </p>
                {r.upstream_rtt_us != null && r.probed_at && (
                  <p className="text-[var(--muted)]">{tr("upstreamProbe", time(r.probed_at), ms(r.upstream_rtt_us))}</p>
                )}
                {r.traffic && (
                  <div className="flex flex-wrap gap-x-5 gap-y-1 tabular-nums">
                    <span>{tr("routeRequests", r.traffic.requests.toLocaleString(locale))}</span>
                    <span className={r.traffic.errors_5xx ? "text-[var(--bad)]" : ""}>
                      {tr("routeFailures", r.traffic.errors_5xx.toLocaleString(locale))}
                    </span>
                    {r.traffic.p95_us != null && (
                      <span>{tr("routeLatency", ms(r.traffic.p95_us), r.traffic.samples)}</span>
                    )}
                  </div>
                )}
                <p className="text-[var(--muted)]">
                  {r.source === "custom"
                    ? tr("customCertificate")
                    : r.source === "none"
                      ? tr("httpTlsDisabled")
                      : "ACME · HTTP-01"}
                  {r.expires ? tr("expiresAt", date(r.expires)) : ""}
                </p>
                {r.last_error && (
                  <p className="text-[var(--warn)]">
                    {diagnostic(r.last_error)}
                    {r.enabled && r.current && config.acme ? tr("retryAfter", date(r.retry_at)) : ""}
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
