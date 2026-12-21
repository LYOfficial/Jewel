// SPDX-License-Identifier: GPL-3.0-or-later
import { useId, useLayoutEffect, useRef, useState, type SyntheticEvent } from "react";
import { ApiError, useLanguage } from "../i18n";
import { Icon } from "./Icon";
import type { Api, Deployment } from "./JewelApp";

type Sites = {
  deployment_id: string;
  run_id: string;
  server_id: string;
  revision: string;
  items: { hostname: string; expires: number }[];
};
type Checked = { hosts: string[]; until: number };
type Panel = Checked | "loadingDetails" | "expired" | "offline" | "inboxExpired" | "couldNotLoadDataTryAgain";

// Keep the proxy's ASCII label rules and exclude the console even on a different port.
function validHost(host: string) {
  return (
    typeof host === "string" &&
    host.length <= 253 &&
    /\.[a-z]+$/.test(host) &&
    !host.endsWith(".localhost") &&
    host !== window.location.hostname.toLowerCase().replace(/\.$/, "") &&
    host.split(".").every((s) => !s.startsWith("xn--") && /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(s))
  );
}

function check(next: Sites, item: Deployment): Checked | undefined {
  if (
    next?.deployment_id !== item.id ||
    next.run_id !== item.run_id ||
    next.server_id !== item.server_id ||
    next.revision !== item.revision ||
    !Array.isArray(next.items) ||
    Object.keys(next).length !== 5
  )
    return;

  const hosts = new Set<string>();
  let until = Date.now() + 60000;
  for (const site of next.items) {
    if (
      !validHost(site?.hostname) ||
      hosts.has(site.hostname) ||
      !Number.isSafeInteger(site.expires) ||
      site.expires > 8640000000000 ||
      Object.keys(site).length !== 2
    )
      return;
    hosts.add(site.hostname);
    until = Math.min(until, site.expires * 1000);
  }
  if (until > Date.now()) return { hosts: [...hosts], until };
}

export default function DeploymentSites({ api, item, reader }: { api: Api; item: Deployment; reader: boolean }) {
  const { tr } = useLanguage();
  const section = useId();
  const [panel, setPanel] = useState<Panel>();
  const active = useRef<AbortController | null>(null);
  const refresh = useRef<HTMLButtonElement>(null);
  const links = useRef<HTMLDivElement>(null);

  function invalidate(reason: "offline" | "expired" | "inboxExpired") {
    active.current?.abort();
    if (links.current?.contains(document.activeElement)) refresh.current?.focus();
    setPanel(reason);
  }

  useLayoutEffect(() => {
    setPanel(undefined);
    return () => active.current?.abort();
  }, [api, item]);

  useLayoutEffect(() => {
    if (!panel) return;
    const offline = () => invalidate("offline");
    const changed = (event: StorageEvent) => {
      if (event.key === "jewel_token" || event.key === null) invalidate("inboxExpired");
    };
    const recheck = () => {
      if (navigator.onLine === false) offline();
      else if (typeof panel === "object" && Date.now() >= panel.until) invalidate("expired");
    };
    // Background tabs can suspend timers. Check again on return and before navigation.
    const timer =
      typeof panel === "object" ? window.setTimeout(() => invalidate("expired"), panel.until - Date.now()) : undefined;
    window.addEventListener("offline", offline);
    window.addEventListener("storage", changed);
    document.addEventListener("visibilitychange", recheck);
    window.addEventListener("pageshow", recheck);
    window.addEventListener("focus", recheck);
    recheck();
    return () => {
      window.clearTimeout(timer);
      window.removeEventListener("offline", offline);
      window.removeEventListener("storage", changed);
      document.removeEventListener("visibilitychange", recheck);
      window.removeEventListener("pageshow", recheck);
      window.removeEventListener("focus", recheck);
    };
  }, [panel]);

  function guard(event: SyntheticEvent) {
    if (navigator.onLine !== false && typeof panel === "object" && Date.now() < panel.until) return;
    event.preventDefault();
    invalidate(navigator.onLine === false ? "offline" : "expired");
  }

  async function load() {
    active.current?.abort();
    if (navigator.onLine === false) return invalidate("offline");
    const controller = new AbortController();
    active.current = controller;
    setPanel("loadingDetails");
    try {
      const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]);
      const next = await api<Sites>(
        `/api/v1/deployments/${encodeURIComponent(item.id)}/sites`,
        { signal, cache: "no-store", redirect: "error" },
        200,
      );
      signal.throwIfAborted();
      setPanel(check(next, item) ?? "couldNotLoadDataTryAgain");
    } catch (error) {
      if (controller.signal.aborted) return;
      const denied = error instanceof ApiError && [403, 404].includes(error.status);
      setPanel(denied ? "inboxExpired" : "couldNotLoadDataTryAgain");
    } finally {
      if (active.current === controller) active.current = null;
    }
  }

  const error = panel === "offline" || panel === "inboxExpired" || panel === "couldNotLoadDataTryAgain";
  return (
    <section data-sites className="border-b border-[var(--line2)] text-sm wrap-anywhere">
      <button
        type="button"
        data-sites-toggle
        aria-expanded={!!panel}
        aria-controls={section}
        className="flex min-h-11 w-full items-center gap-2 px-4 py-2 text-left font-semibold hover:bg-[var(--bg2)]"
        onClick={() => {
          if (!panel) return void load();
          active.current?.abort();
          setPanel(undefined);
        }}
      >
        <Icon name="chevron" size={16} className={panel ? "rotate-90" : ""} />
        {tr("sites")}
      </button>
      <div id={section} hidden={!panel} className="space-y-3 px-5 pb-4">
        {panel && (
          <>
            {reader && <p>{tr("sitesReaderHint")}</p>}
            {typeof panel === "string" ? (
              <p role={error ? "alert" : "status"} data-sites-error={error || undefined}>
                {tr(panel)}
              </p>
            ) : !panel.hosts.length ? (
              <p role="status" data-sites-empty>
                {tr("sitesEmpty")}
              </p>
            ) : (
              <div ref={links} className="grid min-w-0 gap-2">
                {panel.hosts.map((host) => (
                  <a
                    key={host}
                    data-site-link
                    href={`https://${host}/`}
                    target="_blank"
                    rel="noopener noreferrer"
                    referrerPolicy="no-referrer"
                    onClick={guard}
                    onAuxClick={guard}
                    onContextMenu={guard}
                    className="j-btn h-auto min-h-11 min-w-0 flex-wrap justify-between py-2 whitespace-normal"
                  >
                    <span className="min-w-0 text-[var(--brand)]">{host}</span>
                    <span>{tr("newTab")} ↗</span>
                  </a>
                ))}
              </div>
            )}
            <button
              type="button"
              ref={refresh}
              data-sites-refresh
              className="j-btn min-h-11 min-w-11"
              onClick={() => void load()}
            >
              {tr(error ? "retry" : "refresh")}
            </button>
          </>
        )}
      </div>
    </section>
  );
}
