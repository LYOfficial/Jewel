// SPDX-License-Identifier: GPL-3.0-or-later
import {
  asError,
  useFeedback,
  useLanguage,
  useNotice,
  type Notice,
  type Translator,
  ApiError,
  MessageError,
  parseDate,
} from "../i18n";
import { useEffect, useRef, useState } from "react";
import type { Api, Deployment } from "./JewelApp";
import { validDeployment } from "./dashboardRead";
import { count, oid, slot, text, unique, uuid } from "./workflowTriggers";
import { useResource } from "./useResource";

type Entry = { host: string; port: number; tls: boolean; dns01?: true };
type Route = {
  hostname: string;
  access: { allow: number; deny: number };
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
  failures: number;
  upstream_rtt_us: number | null;
  probed_at: string | null;
  traffic: { requests: number; errors_5xx: number; samples: number; p95_us: number | null } | null;
};
type Config =
  | { enabled: false }
  | {
      enabled: true;
      items: Route[];
      targets: Deployment[];
      suffixes: string[];
      acme: boolean;
      directory: string;
      global_rps: number;
      domain_rps: number;
      hsts_seconds: number | null;
    };
const endpoint = "/api/v1/proxy";
const dnsLabel = "ACME · DNS-01";
const isAcme = (source: string) => source === "acme-http01" || source === "acme-dns01";
const port = (value: number) => count(value) && value >= 1024 && value < 32768;
const ruleCount = (value: number) => count(value) && value <= 64;
const hasRules = (route: Route) => route.access.allow > 0 || route.access.deny > 0;
function hostname(value: string) {
  return (
    text(value) &&
    value.length <= 253 &&
    /\.[a-z]+$/.test(value) &&
    !value.endsWith(".localhost") &&
    value.split(".").every((s) => !s.startsWith("xn--") && /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(s))
  );
}
function validEntries(value: { items: Entry[] }) {
  return (
    Array.isArray(value?.items) &&
    value.items.length <= 32 &&
    value.items.every(
      (e) =>
        hostname(e?.host) &&
        port(e.port) &&
        typeof e.tls === "boolean" &&
        (e.dns01 === undefined || (e.tls && e.dns01 === true)),
    ) &&
    unique(value.items.map((e) => e.host))
  );
}
function validConfig(value: Config) {
  if (value?.enabled === false) return Object.keys(value).length === 1;
  if (
    value?.enabled !== true ||
    typeof value.acme !== "boolean" ||
    !text(value.directory) ||
    !URL.canParse(value.directory) ||
    !["https:", "http:"].includes(new URL(value.directory).protocol) ||
    !Array.isArray(value.suffixes) ||
    !value.suffixes.every(text) ||
    !Array.isArray(value.items) ||
    !count(value.global_rps) ||
    !count(value.domain_rps) ||
    !(value.hsts_seconds === null || (count(value.hsts_seconds) && value.hsts_seconds <= 63072000)) ||
    !Array.isArray(value.targets) ||
    !value.targets.every(
      (d) =>
        validDeployment(d) && text(d.run_id!) && d.state === "succeeded" && d.health === "healthy" && oid(d.revision),
    )
  )
    return false;
  const targets = new Map(value.targets.map((d) => [d.id, d.server_id]));
  return (
    targets.size === value.targets.length &&
    unique([...targets.values()]) &&
    value.items.every((r) => {
      if (
        !hostname(r?.hostname) ||
        !ruleCount(r.access?.allow) ||
        !ruleCount(r.access.deny) ||
        Object.keys(r.access).length !== 2 ||
        !port(r.port) ||
        !uuid(r.generation) ||
        !text(r.deployment_id) ||
        !text(r.server_id) ||
        typeof r.enabled !== "boolean" ||
        typeof r.current !== "boolean" ||
        typeof r.active !== "boolean" ||
        r.current !== targets.has(r.deployment_id) ||
        (r.current && targets.get(r.deployment_id) !== r.server_id) ||
        r.active !== (r.enabled && r.current && r.traffic !== null) ||
        (r.source !== "none" && r.source !== "custom" && !isAcme(r.source)) ||
        !slot(r.expires) ||
        !count(r.retry_at) ||
        !slot(r.retry_at) ||
        !count(r.failures) ||
        !(r.last_error === null || text(r.last_error)) ||
        !(r.upstream_rtt_us === null || count(r.upstream_rtt_us)) ||
        !(r.probed_at === null || (text(r.probed_at) && Number.isFinite(+parseDate(r.probed_at))))
      )
        return false;
      const t = r.traffic;
      return (
        t === null ||
        (count(t?.requests) &&
          count(t.errors_5xx) &&
          t.errors_5xx <= t.requests &&
          count(t.samples) &&
          t.samples === Math.min(256, t.requests) &&
          (t.samples ? count(t.p95_us!) : t.p95_us === null))
      );
    }) &&
    unique(value.items.map((r) => r.hostname)) &&
    unique(value.items.map((r) => r.generation))
  );
}
function status(r: Route, tr: Translator["tr"]) {
  if (!r.enabled) return [tr("disabledCaption"), ""];
  if (!r.current) return [tr("deploymentChanged"), "warn"];
  if (r.active) return [r.last_error ? tr("renewalFailedStillServing") : tr("serving"), r.last_error ? "warn" : "ok"];
  if (r.last_error) return [tr("issuanceFailed"), "bad"];
  if (r.expires && r.expires * 1000 <= Date.now()) return [tr("expired"), "bad"];
  return isAcme(r.source) && !r.expires ? [tr("awaitingCertificate"), "run"] : [tr("inactive"), "warn"];
}

export function ProxyPanel({ api, servers }: { api: Api; servers: { id: string; name: string }[] }) {
  const { tr, locale, diagnostic, time } = useLanguage();
  const ms = (us: number) => (us / 1000).toLocaleString(locale, { maximumFractionDigits: 3 });
  const date = (t: number) => new Date(t * 1000).toLocaleString(locale, { hour12: false });
  const [data, setData] = useState<Config>();
  const [refresh, setRefresh] = useState(0);
  const [target, setTarget] = useState("");
  const [domain, setDomain] = useState("");
  const [certificate, setCertificate] = useState("acme");
  const [busy, setBusy] = useState(false);
  const writing = useRef(false);
  const [uncertain, setUncertain] = useState(false);
  const [error, setError] = useFeedback();
  const [loadError, setLoadError] = useFeedback();
  const [notice, setNotice] = useNotice();
  const [adding, setAdding] = useState(false);
  const server = (id: string) => servers.find((s) => s.id === id)?.name ?? id;
  const config = data?.enabled ? data : undefined;
  const deployment = config?.targets.find((t) => t.id === target);
  const locked = busy || uncertain || !!loadError || !data;
  const manifest = useResource<{ items: Entry[] }>(
    api,
    deployment ? `/api/v1/deployments/${encodeURIComponent(target)}/expose` : undefined,
    refresh,
    15000,
    validEntries,
  );
  const entries = manifest.value?.items;
  const selected = entries?.find((e) => e.host === domain);
  useEffect(() => {
    if (busy || uncertain) return;
    const controller = new AbortController();
    let timer: number;
    async function load() {
      const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]);
      let pending = false;
      try {
        const next = await api<Config>(endpoint, { signal }, 200);
        signal.throwIfAborted();
        if (!validConfig(next)) throw new MessageError("couldNotLoadDataTryAgain");
        pending =
          next.enabled &&
          next.items.some((r) => r.enabled && r.current && !r.expires && !r.last_error && isAcme(r.source));
        if (!next.enabled || !next.acme) setCertificate("custom");
        setData(next);
        setLoadError("");
      } catch (e) {
        if (controller.signal.aborted) return;
        setData(undefined);
        setLoadError(asError(e));
      }
      timer = window.setTimeout(load, pending ? 2500 : 30000);
    }
    void load();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [api, refresh, busy, uncertain]);
  function reload() {
    setData(undefined);
    setLoadError("");
    choose(target);
    setUncertain(false);
    setRefresh((n) => n + 1);
  }
  function choose(id: string, host = "") {
    setTarget(id);
    setDomain(host);
    setError("");
    setNotice("");
    setCertificate(config?.acme ? "acme" : "custom");
  }
  async function post(path: string, body: object, message: Notice) {
    if (locked || writing.current) return;
    writing.current = true;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const signal = AbortSignal.timeout(15000);
      const receipt = await api<{ ok: boolean }>(path, { method: "POST", body: JSON.stringify(body), signal }, 200);
      signal.throwIfAborted();
      if (receipt?.ok !== true || Object.keys(receipt).length !== 1) throw new MessageError("proxyUnconfirmed");
      if (path === endpoint) {
        setAdding(false);
        choose("");
      }
      setNotice(message);
      setData(undefined);
    } catch (e) {
      if (e instanceof ApiError && path === endpoint && certificate === "acme-dns01" && [400, 403].includes(e.status)) {
        choose(target);
        setError("dns01Denied");
        setRefresh((n) => n + 1);
      } else if (e instanceof ApiError && [400, 413, 415, 422].includes(e.status)) setError(e);
      else {
        setUncertain(true);
        setAdding(false);
        choose("");
        setError(e instanceof ApiError && e.status === 409 ? "theDomainIsTakenOrDeploymentStatus" : "proxyUnconfirmed");
      }
    } finally {
      writing.current = false;
      setBusy(false);
    }
  }
  const taken = config?.items.some((r) => r.hostname === domain);
  const allowCustom = typeof window !== "undefined" && window.isSecureContext;
  const dns01 = config?.acme && selected?.tls && selected.dns01 === true;
  const canAdd =
    deployment &&
    selected &&
    !taken &&
    (!selected.tls ||
      (certificate === "custom" && allowCustom) ||
      (certificate === "acme" && config?.acme) ||
      (certificate === "acme-dns01" && dns01));
  return (
    <div className="grid min-w-0 gap-4 text-sm">
      <div className="flex flex-wrap items-center gap-3">
        <a href="#/servers" className="text-[var(--brand)]">
          {tr("serverPool")}
        </a>
        <span>/</span>
        <h1 className="text-xl font-bold">{tr("domainsAndCertificates")}</h1>
        <div className="ml-auto flex gap-2">
          <button className="j-btn" disabled={busy} onClick={reload}>
            {tr("refresh")}
          </button>
          {config && !adding && (
            <button
              className="j-btn j-btn-primary"
              disabled={!config.targets.length || locked}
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
          <p className="break-words">{tr("proxySetup", "JEWEL_PROXY_ENABLED=1", "JEWEL_PROXY_SUFFIXES")}</p>
          <p className="text-[var(--muted)]">{tr("proxyForward")}</p>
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
          {config.items.some(hasRules) && (
            <p className="rounded-xl bg-[var(--bg2)] p-3">{tr("proxyAccessHint")}</p>
          )}
          {!config.targets.length && <p>{tr("proxyNoTargets")}</p>}
          {adding && (
            <form
              className="j-card grid min-w-0 gap-4 p-5"
              onSubmit={(e) => {
                e.preventDefault();
                if (!canAdd || !selected || locked || writing.current) return;
                const fields = new FormData(e.currentTarget);
                for (const field of e.currentTarget.querySelectorAll("textarea")) field.value = "";
                const source = !selected.tls ? "none" : certificate === "acme" ? "acme-http01" : certificate;
                void post(
                  endpoint,
                  {
                    deployment_id: target,
                    hostname: selected.host,
                    port: selected.port,
                    source,
                    ...(source === "custom" ? { chain: fields.get("chain"), private_key: fields.get("key") } : {}),
                  },
                  (tr) => tr("approvedDomain", domain, isAcme(source) ? tr("requestingCertificate") : ""),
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
                    onChange={(e) => choose(target, e.target.value)}
                  >
                    <option value="">
                      {deployment && !entries && !manifest.error ? tr("readingManifest") : tr("selectDomain")}
                    </option>
                    {entries?.map((e) => (
                      <option key={e.host} value={e.host}>
                        {e.host} → 127.0.0.1:{e.port}
                      </option>
                    ))}
                  </select>
                </label>
              </div>
              {target && !deployment && <p>{tr("theReleaseChangedSelectItAgain")}</p>}
              {manifest.error && (
                <p role="alert" className="text-[var(--bad)]">
                  {manifest.error}
                </p>
              )}
              {deployment && entries?.length === 0 && <p>{tr("proxyNoDomains")}</p>}
              {taken && <p className="text-[var(--warn)]">{tr("thisDomainIsAlreadyListed")}</p>}
              {deployment && selected && !taken && (
                <div key={domain} className="grid min-w-0 gap-3">
                  <p className="break-all">
                    {tr("proxyDns", domain)} {selected.tls ? tr("proxyRedirect") : tr("thisServiceDeclaresPlainHttp")}
                  </p>
                  {selected.tls && (
                    <label className="min-w-0">
                      {tr("certificateSource")}
                      <select
                        className="j-input mt-2"
                        disabled={busy}
                        value={certificate}
                        onChange={(e) => setCertificate(e.target.value)}
                      >
                        <option value="acme" disabled={!config.acme}>
                          {tr("acmeHttpRequiresPublicPort")}
                        </option>
                        {dns01 && <option value="acme-dns01">{dnsLabel}</option>}
                        <option value="custom">{tr("customCertificate")}</option>
                      </select>
                    </label>
                  )}
                  {selected.tls &&
                    certificate === "custom" &&
                    (allowCustom ? (
                      <>
                        <label>
                          {tr("certificateChainPem")}
                          <textarea
                            className="j-input mt-2 h-24 py-2 font-mono"
                            name="chain"
                            disabled={busy}
                            required
                            spellCheck={false}
                          />
                        </label>
                        <label>
                          {tr("privateKeyPem")}
                          <textarea
                            className="j-input mt-2 h-24 py-2 font-mono"
                            name="key"
                            disabled={busy}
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
                <button type="submit" className="j-btn j-btn-primary" disabled={locked || !canAdd}>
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
                      disabled={locked || (!r.enabled && !r.current)}
                      onClick={() => act(r.enabled ? "disable" : "enable")}
                    >
                      {r.enabled ? tr("disable") : tr("enable")}
                    </button>
                    <button
                      className="j-btn j-btn-sm text-[var(--bad)]"
                      disabled={locked}
                      onClick={() => act("delete")}
                    >
                      {tr("delete")}
                    </button>
                  </div>
                </div>
                <p className="break-all">
                  {server(r.server_id)} · 127.0.0.1:{r.port}
                </p>
                <p className="tabular-nums">
                  {hasRules(r) ? tr("proxyAccessRules", r.access.allow, r.access.deny) : tr("proxyAccessOpen")}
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
                      : r.source === "acme-dns01"
                        ? dnsLabel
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
