// SPDX-License-Identifier: GPL-3.0-or-later
import { useLayoutEffect, useRef, useState } from "react";
import { ApiError, parseDate, useLanguage } from "../i18n";
import type { Delivery, HistoryProps } from "./Webhooks";

type Page = { hook_id: string; failed: boolean; items: Delivery[]; next_before?: string };
type Query = { failed: boolean; before?: string; seen?: Set<string> };
type Result = Page | "couldNotLoadDataTryAgain" | "inboxExpired";

const button = "j-btn j-btn-sm min-h-11 min-w-11";
const errors = [
  "destination", "dns", "http", "inactive", "interrupted", "key", "payload", "timeout", "transport", "unavailable",
];

function validTime(value: string) {
  if (typeof value !== "string" || !/^\d{4}-\d\d-\d\d(?: \d\d:\d\d:\d\d|T\d\d:\d\d:\d\d(?:\.\d{3})?Z)$/.test(value))
    return false;
  const date = parseDate(value);
  return Number.isFinite(date.getTime()) && date.toISOString().slice(0, 19) === value.replace(" ", "T").slice(0, 19);
}

function validDelivery(row: Delivery) {
  return (
    typeof row?.id === "string" &&
    /^[a-f0-9]{32}$/.test(row.id) &&
    Object.keys(row).length === 7 &&
    ["push", "pr", "review", "run", "deploy", "ping"].includes(row.event) &&
    ["pending", "delivered", "failed"].includes(row.state) &&
    validTime(row.created_at) &&
    Number.isInteger(row.attempts) &&
    row.attempts >= 0 &&
    row.attempts <= 5 &&
    (row.status === null || (Number.isInteger(row.status) && row.status >= 100 && row.status <= 599)) &&
    (row.error === null || errors.includes(row.error))
  );
}

function validPage(page: Page, hookId: string, query: Query) {
  if (
    page?.hook_id !== hookId ||
    page.failed !== query.failed ||
    !Array.isArray(page.items) ||
    page.items.length > 20
  )
    return false;
  const ids = new Set<string>();
  for (const row of page.items) {
    if (!validDelivery(row) || (query.failed && row.state !== "failed") || ids.has(row.id) || query.seen?.has(row.id))
      return false;
    ids.add(row.id);
  }
  return Object.hasOwn(page, "next_before")
    ? Object.keys(page).length === 4 && page.items.length === 20 && page.next_before === page.items[19].id
    : Object.keys(page).length === 3;
}

export default function HookHistory({ api, endpoint, hookId, denied, renderRow }: HistoryProps) {
  const { tr, term } = useLanguage();
  const [query, setQuery] = useState<Query>({ failed: false });
  const [result, setResult] = useState<Result>();
  const latest = useRef<HTMLButtonElement>(null);
  const retry = useRef<HTMLButtonElement>(null);
  const { failed } = query;

  useLayoutEffect(() => {
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]);
    const params = new URLSearchParams();
    if (query.failed) params.set("state", "failed");
    if (query.before) params.set("before", query.before);
    const url = `${endpoint}/${encodeURIComponent(hookId)}/deliveries${params.size ? `?${params}` : ""}`;
    api<Page>(url, { signal, cache: "no-store", redirect: "error" }, 200)
      .then((page) => {
        signal.throwIfAborted();
        setResult(validPage(page, hookId, query) ? page : "couldNotLoadDataTryAgain");
      })
      .catch((reason) => {
        if (controller.signal.aborted || denied(reason)) return;
        setResult(reason instanceof ApiError && reason.status === 404 ? "inboxExpired" : "couldNotLoadDataTryAgain");
      });
    return () => controller.abort();
  }, [api, endpoint, hookId, denied, query]);

  useLayoutEffect(() => {
    if (typeof result === "string" && latest.current?.closest("details")?.contains(document.activeElement))
      (retry.current ?? latest.current).focus();
  }, [result]);

  function load(next: Query) {
    setResult(undefined);
    setQuery(next);
  }

  const page = typeof result === "object" ? result : undefined;
  const pageNumber = (query.seen?.size ?? 0) / 20 + 1;
  function older() {
    if (!page?.next_before) return;
    latest.current?.focus();
    const seen = new Set(query.seen);
    for (const row of page.items) seen.add(row.id);
    load({ failed, before: page.next_before, seen });
  }

  return (
    <div data-hook-page className="min-w-0 space-y-2">
      <div className="flex flex-wrap gap-2">
        <button
          type="button"
          className={`${button} ${failed ? "" : "j-btn-primary"}`}
          data-hook-history="all"
          aria-pressed={!failed}
          onClick={() => load({ failed: false })}
        >
          {tr("all")}
        </button>
        <button
          type="button"
          className={`${button} ${failed ? "j-btn-primary" : ""}`}
          data-hook-history="failed"
          aria-pressed={failed}
          onClick={() => load({ failed: true })}
        >
          {term("failed")}
        </button>
        <button
          type="button"
          className={button}
          data-hook-history="older"
          disabled={!page?.next_before}
          onClick={older}
        >
          {tr("inboxNext")}
        </button>
        <button
          type="button"
          ref={latest}
          className={button}
          data-hook-history="latest"
          onClick={() => load({ failed })}
        >
          {tr("latestJobs")}
        </button>
      </div>
      {typeof result === "string" ? (
        <p role="alert" className="text-[var(--bad)]">
          {tr(result)}
          {result !== "inboxExpired" && (
            <button
              type="button"
              ref={retry}
              className={`${button} ml-2`}
              data-hook-history="retry"
              onClick={() => {
                latest.current?.focus();
                load({ ...query });
              }}
            >
              {tr("retry")}
            </button>
          )}
        </p>
      ) : (
        <p role="status" className="j-muted">
          {!page
            ? tr("loadingHistory")
            : page.items.length
              ? tr("auditPage", pageNumber, page.items.length)
              : tr("noMatches")}
        </p>
      )}
      {page?.items.map((row) => renderRow(row, true))}
    </div>
  );
}
