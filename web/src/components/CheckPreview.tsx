// SPDX-License-Identifier: GPL-3.0-or-later
import { useId, useLayoutEffect, useRef, useState } from "react";
import { ApiError, MessageError, useLanguage } from "../i18n";
import { Icon } from "./Icon";
import type { Api, Job } from "./JewelApp";
import { sessionToken } from "./session";
import { StaticPreview } from "./StaticPreview";
import { count, oid, text } from "./workflowTriggers";
import "./check-preview.css";

type Snapshot = {
  job_id: string;
  run_id: string;
  state_version: number;
  attempt: number;
  pr_id: string;
  source_oid: string;
  target_oid: string;
  html: string;
};
type Panel =
  | { html: string }
  | "loadingPreview"
  | "checkPreviewMissing"
  | "checkPreviewOffline"
  | "htmlPreviewFailed"
  | "accessDenied"
  | "sessionChanged"
  | "couldNotLoadDataTryAgain";

function matches(data: Snapshot, job: Job) {
  const limit = 128 * 1024;
  return (
    text(data?.job_id) &&
    data.job_id === job.id &&
    text(data.run_id) &&
    data.run_id === job.run_id &&
    count(data.state_version) &&
    data.state_version === job.state_version &&
    count(data.attempt) &&
    data.attempt > 0 &&
    data.attempt === job.attempts &&
    text(data.pr_id) &&
    data.pr_id === job.check_pr_id &&
    oid(data.source_oid) &&
    data.source_oid === job.check_source_oid &&
    oid(data.target_oid) &&
    data.target_oid.length === data.source_oid.length &&
    data.target_oid === job.check_target_oid &&
    Object.keys(data).length === 8 &&
    typeof data.html === "string" &&
    data.html.length <= limit &&
    !!data.html.trim() &&
    !/[\0\r\n\uD800-\uDFFF]/u.test(data.html) &&
    new TextEncoder().encode(data.html).length <= limit
  );
}

export default function CheckPreview({ api, job }: { api: Api; job: Job }) {
  const { tr } = useLanguage();
  const section = useId();
  const [panel, setPanel] = useState<Panel>();
  const active = useRef<AbortController | null>(null);
  const session = useRef<string | null>(null);
  const toggle = useRef<HTMLButtonElement>(null);
  const refresh = useRef<HTMLButtonElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const open = panel !== undefined;
  const loading = panel === "loadingPreview";
  const error = typeof panel === "string" && !loading;

  useLayoutEffect(() => {
    setPanel(undefined);
    return () => {
      active.current?.abort();
      session.current = null;
    };
  }, [api, job.id, job.run_id, job.state_version, job.attempts, job.check_pr_id, job.check_source_oid, job.check_target_oid]);

  function invalidate(reason: "checkPreviewOffline" | "sessionChanged" | "htmlPreviewFailed") {
    active.current?.abort();
    if (content.current?.contains(document.activeElement)) refresh.current?.focus();
    setPanel(reason);
  }

  useLayoutEffect(() => {
    if (!open) return;
    const offline = () => invalidate("checkPreviewOffline");
    const changed = (event: StorageEvent) => {
      if (event.key === "jewel_token" || event.key === null) invalidate("sessionChanged");
    };
    const recheck = () => {
      try {
        if (session.current && sessionToken() !== session.current) invalidate("sessionChanged");
        else if (navigator.onLine === false) offline();
      } catch {
        invalidate("sessionChanged");
      }
    };
    window.addEventListener("offline", offline);
    window.addEventListener("storage", changed);
    window.addEventListener("pageshow", recheck);
    window.addEventListener("focus", recheck);
    document.addEventListener("visibilitychange", recheck);
    return () => {
      window.removeEventListener("offline", offline);
      window.removeEventListener("storage", changed);
      window.removeEventListener("pageshow", recheck);
      window.removeEventListener("focus", recheck);
      document.removeEventListener("visibilitychange", recheck);
    };
  }, [open]);

  useLayoutEffect(() => {
    const container = content.current;
    if (!container || typeof panel !== "object") return;
    // StaticPreview reports a rejected document via its own alert. Discard
    // that source so a retry always requires a fresh authorized read.
    const observer = new MutationObserver(() => {
      if (container.querySelector('[role="alert"]')) invalidate("htmlPreviewFailed");
    });
    observer.observe(container, { childList: true });
    return () => observer.disconnect();
  }, [panel]);

  async function load() {
    active.current?.abort();
    if (content.current?.contains(document.activeElement)) refresh.current?.focus();
    if (navigator.onLine === false) return invalidate("checkPreviewOffline");
    const controller = new AbortController();
    active.current = controller;
    setPanel("loadingPreview");
    try {
      const token = sessionToken();
      if (!token || (session.current && session.current !== token)) return invalidate("sessionChanged");
      session.current = token;
      const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]);
      const data = await api<Snapshot>(
        `/api/v1/jobs/${encodeURIComponent(job.id)}/check-preview`,
        { method: "GET", cache: "no-store", redirect: "error", signal },
        200,
      );
      signal.throwIfAborted();
      if (sessionToken() !== token) return invalidate("sessionChanged");
      if (!navigator.onLine) return invalidate("checkPreviewOffline");
      setPanel(matches(data, job) ? { html: data.html } : "htmlPreviewFailed");
    } catch (e) {
      if (controller.signal.aborted) return;
      if (e instanceof MessageError && e.key === "sessionChanged") setPanel("sessionChanged");
      else if (e instanceof ApiError && [401, 403].includes(e.status)) setPanel("accessDenied");
      else if (e instanceof ApiError && e.status === 404) setPanel("checkPreviewMissing");
      else setPanel("couldNotLoadDataTryAgain");
    } finally {
      if (active.current === controller) active.current = null;
    }
  }

  function close() {
    active.current?.abort();
    session.current = null;
    toggle.current?.focus();
    setPanel(undefined);
  }

  return (
    <section
      className="j-check-preview j-divider mt-2 rounded-lg border px-3 text-xs leading-5 wrap-anywhere"
      onKeyDown={(event) => {
        if (open && event.key === "Escape") {
          event.stopPropagation();
          close();
        }
      }}
    >
      <button
        type="button"
        ref={toggle}
        data-check-preview-toggle
        aria-controls={section}
        aria-expanded={open}
        className="flex w-full items-center gap-2 text-left font-semibold hover:bg-[var(--bg2)]"
        onClick={() => (open ? close() : void load())}
      >
        <Icon name="chevron" size={16} className={open ? "rotate-90" : ""} />
        {tr("checkPreview")}
      </button>
      <div
        id={section}
        hidden={!open}
        data-check-preview={open || undefined}
        aria-busy={loading}
        className="space-y-2 pb-3"
      >
        {open && (
          <>
            <div className="flex flex-wrap items-center gap-2">
              <p className="min-w-0 flex-[1_1_200px] text-[var(--warn)]">{tr("checkPreviewHint")}</p>
              <button
                type="button"
                ref={refresh}
                data-check-preview-refresh
                className="j-btn j-btn-sm"
                onClick={() => void load()}
              >
                {tr(error ? "retry" : "refresh")}
              </button>
            </div>
            {typeof panel === "string" ? (
              <p role={error ? "alert" : "status"} data-check-preview-error={error || undefined}>
                {tr(panel)}
              </p>
            ) : (
              <>
                <div className="j-muted">
                  <p>
                    <strong>{tr("checkPreviewAttempt", job.attempts)}</strong> · {tr("htmlPreviewHint")}
                  </p>
                  <p>
                    {tr("sourceBranch")} <code className="break-all">{job.check_source_oid}</code>
                  </p>
                  <p>
                    {tr("targetBranch")} <code className="break-all">{job.check_target_oid}</code>
                  </p>
                </div>
                <div ref={content}>
                  <StaticPreview source={panel.html} />
                </div>
              </>
            )}
          </>
        )}
      </div>
    </section>
  );
}
