// SPDX-License-Identifier: GPL-3.0-or-later
import { useId, useLayoutEffect, useRef, useState } from "react";
import { ApiError, MessageError, useLanguage } from "../i18n";
import { Icon } from "./Icon";
import type { Api, Deployment } from "./JewelApp";
import { sessionToken } from "./session";
import { oid, unique } from "./workflowTriggers";

type Changes = {
  deployment_id: string;
  run_id: string;
  server_id: string;
  revision: string;
  rollback_revision: string;
  previous_deployment_id: string;
  paths: string[];
};
type Panel = Changes | "loadingDetails" | "inboxExpired" | "offline" | "couldNotLoadDataTryAgain";

function validId(id: unknown) {
  return typeof id === "string" && !!id && id === id.trim() && !/[\p{Cc}\p{Cs}\p{Bidi_Control}]/u.test(id);
}

export function canCompareRollback(item: Deployment) {
  return (
    item.state === "rolled_back" &&
    item.health === "failed" &&
    [item.id, item.run_id, item.server_id].every(validId) &&
    oid(item.revision) &&
    !/^0+$/.test(item.revision) &&
    typeof item.rollback_revision === "string" &&
    oid(item.rollback_revision) &&
    !/^0+$/.test(item.rollback_revision) &&
    item.rollback_revision.length === item.revision.length &&
    item.rollback_revision !== item.revision
  );
}

const encoder = new TextEncoder();
function validPath(path: string) {
  return (
    typeof path === "string" &&
    path.length <= 1024 &&
    !/[\\\p{Cc}\p{Cs}\p{Zl}\p{Zp}\p{Bidi_Control}]/u.test(path) &&
    encoder.encode(path).length <= 1024 &&
    path.split("/").every((part) => part && part !== "." && part !== "..")
  );
}

function matches(data: Changes, item: Deployment) {
  return (
    data?.deployment_id === item.id &&
    data.run_id === item.run_id &&
    data.server_id === item.server_id &&
    data.revision === item.revision &&
    data.rollback_revision === item.rollback_revision &&
    validId(data.previous_deployment_id) &&
    data.previous_deployment_id !== item.id &&
    Object.keys(data).length === 7 &&
    Array.isArray(data.paths) &&
    data.paths.length <= 200 &&
    data.paths.every(validPath) &&
    unique(data.paths)
  );
}

export default function RollbackChanges({ api, item }: { api: Api; item: Deployment }) {
  const { tr } = useLanguage();
  const section = useId();
  const [panel, setPanel] = useState<Panel>();
  const active = useRef<AbortController | null>(null);
  const toggle = useRef<HTMLButtonElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const open = panel !== undefined;

  function close() {
    active.current?.abort();
    active.current = null;
    setPanel(undefined);
    toggle.current?.focus();
  }

  useLayoutEffect(() => {
    setPanel(undefined);
    return () => {
      active.current?.abort();
      active.current = null;
    };
  }, [api, item]);

  useLayoutEffect(() => {
    if (!open) return;
    function invalidate(reason: "inboxExpired" | "offline") {
      active.current?.abort();
      active.current = null;
      if (content.current?.contains(document.activeElement)) toggle.current?.focus();
      setPanel(reason);
    }
    const offline = () => invalidate("offline");
    const changed = (event: StorageEvent) => {
      if (event.key === "jewel_token" || event.key === null) invalidate("inboxExpired");
    };
    const recheck = () => {
      try {
        if (!sessionToken()) invalidate("inboxExpired");
        else if (!navigator.onLine) offline();
      } catch {
        invalidate("inboxExpired");
      }
    };
    window.addEventListener("offline", offline);
    window.addEventListener("storage", changed);
    window.addEventListener("pageshow", recheck);
    window.addEventListener("focus", recheck);
    document.addEventListener("visibilitychange", recheck);
    recheck();
    return () => {
      window.removeEventListener("offline", offline);
      window.removeEventListener("storage", changed);
      window.removeEventListener("pageshow", recheck);
      window.removeEventListener("focus", recheck);
      document.removeEventListener("visibilitychange", recheck);
    };
  }, [open]);

  async function load() {
    if (active.current) return;
    toggle.current?.focus({ preventScroll: true });
    if (!navigator.onLine) return setPanel("offline");
    const controller = new AbortController();
    active.current = controller;
    setPanel("loadingDetails");
    try {
      if (!sessionToken()) return setPanel("inboxExpired");
      const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]);
      const next = await api<Changes>(
        `/api/v1/deployments/${encodeURIComponent(item.id)}/rollback-changes`,
        { method: "GET", signal, cache: "no-store", redirect: "error" },
        200,
      );
      signal.throwIfAborted();
      if (!navigator.onLine) return setPanel("offline");
      setPanel(matches(next, item) ? next : "couldNotLoadDataTryAgain");
    } catch (error) {
      if (controller.signal.aborted) return;
      const denied =
        (error instanceof MessageError && error.key === "sessionChanged") ||
        (error instanceof ApiError && [401, 403, 404].includes(error.status));
      setPanel(denied ? "inboxExpired" : "couldNotLoadDataTryAgain");
    } finally {
      if (active.current === controller) active.current = null;
    }
  }

  return (
    <section
      data-rollback-changes
      className="border-b border-[var(--line2)] text-sm wrap-anywhere"
      onKeyDown={(event) => {
        if (open && event.key === "Escape") {
          event.stopPropagation();
          close();
        }
      }}
    >
      <button
        ref={toggle}
        type="button"
        data-rollback-toggle
        aria-expanded={open}
        aria-controls={section}
        className="flex min-h-11 w-full items-center gap-2 px-4 py-2 text-left font-semibold hover:bg-[var(--bg2)]"
        onClick={() => (open ? close() : void load())}
      >
        <Icon name="chevron" size={16} className={open ? "rotate-90" : ""} />
        {tr("changedFiles")}
      </button>
      <div id={section} ref={content} hidden={!open} className="space-y-3 px-5 pb-4">
        {panel === "loadingDetails" ? (
          <p role="status">{tr(panel)}</p>
        ) : typeof panel === "string" ? (
          <>
            <p role="alert">{tr(panel)}</p>
            <button type="button" data-rollback-retry className="j-btn min-h-11 min-w-11" onClick={() => void load()}>
              {tr("retry")}
            </button>
          </>
        ) : panel ? (
          <>
            <dl className="space-y-1 [&_dd]:font-mono [&_dd]:text-xs [&_dt]:text-[var(--muted)]">
              <dt>{tr("rollbackRevision")}</dt>
              <dd>{panel.rollback_revision}</dd>
              <dt>→ {tr("failedRevision")}</dt>
              <dd>{panel.revision}</dd>
            </dl>
            <a
              data-rollback-previous
              className="j-btn h-auto min-h-11 max-w-full flex-wrap justify-start py-2 whitespace-normal text-[var(--brand)]"
              href={`#/deploys/${encodeURIComponent(panel.previous_deployment_id)}`}
            >
              {tr("previousDeployment")}
              <span className="min-w-0 font-mono text-xs">{panel.previous_deployment_id}</span>
            </a>
            <p role="status" data-rollback-count className="font-semibold">
              {tr("changedFiles")} ({panel.paths.length})
            </p>
            {panel.paths.length ? (
              <ul className="space-y-1 rounded-lg bg-[var(--bg2)] p-3 font-mono text-xs leading-5">
                {panel.paths.map((path) => (
                  <li key={path} data-rollback-path className="whitespace-break-spaces">
                    {path}
                  </li>
                ))}
              </ul>
            ) : (
              <p data-rollback-empty>{tr("noneLabel")}</p>
            )}
          </>
        ) : null}
      </div>
    </section>
  );
}
