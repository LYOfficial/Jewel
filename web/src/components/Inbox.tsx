// SPDX-License-Identifier: GPL-3.0-or-later
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { useLanguage } from "../i18n";
import { Icon } from "./Icon";

type Api = <T>(path: string, init?: RequestInit) => Promise<T>;
type Item = {
  id: string;
  kind: "run" | "review" | "signature" | "job" | "deployment" | "server";
  resource: string;
  state: string;
  title: string;
  context: string;
  run_id: string | null;
  created_at: string;
  unread: boolean;
};
export type Inbox = { total: number; unread: number; items: Item[] };
const endpoint = "/api/v1/notifications";
const size = 10;

function destination(item: Item) {
  const id = encodeURIComponent(item.resource);
  switch (item.kind) {
    case "job":
      return `#/run/${encodeURIComponent(item.run_id ?? "")}?job=${id}`;
    case "run":
      return `#/run/${id}`;
    case "deployment":
      return `#/deploys/${id}`;
    case "server":
      return `#/servers/${id}/storage`;
    default:
      return `#/pr/${id}`;
  }
}

export function useRefresh(refresh: () => void, enabled: boolean) {
  useEffect(() => {
    if (!enabled) return;
    const update = () => {
      if (!document.hidden) refresh();
    };
    const timer = window.setInterval(update, 30000);
    document.addEventListener("visibilitychange", update);
    window.addEventListener("online", update);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", update);
      window.removeEventListener("online", update);
    };
  }, [enabled, refresh]);
}

export function useInbox(api: Api, initial: Inbox | null, open: boolean) {
  // A fresh bootstrap replaces the preview. Never carry a response or receipt
  // into another login, even if the server replied after navigation.
  const [preview, setPreview] = useState<{ initial: Inbox; inbox: Inbox | null }>();
  const [failure, setFailure] = useState<Inbox | null>(null);
  const pending = useRef<AbortController | null>(null);
  const refresh = useCallback(async () => {
    if (!initial) return;
    pending.current?.abort();
    const controller = new AbortController();
    pending.current = controller;
    try {
      const inbox = await api<Inbox>(`${endpoint}?limit=5`, {
        signal: AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]),
      });
      if (!controller.signal.aborted) setPreview({ initial, inbox });
    } catch {
      if (!controller.signal.aborted) setPreview({ initial, inbox: null });
    }
  }, [api, initial]);
  useEffect(() => () => pending.current?.abort(), [initial]);
  useRefresh(refresh, !!initial && !open);
  const read = async (ids: string[]) => {
    if (!initial || !ids.length) return true;
    try {
      await api(`${endpoint}/read`, {
        method: "POST",
        body: JSON.stringify({ ids }),
        signal: AbortSignal.timeout(12000),
      });
      setFailure(null);
      void refresh();
      return true;
    } catch {
      setFailure(initial);
      return false;
    }
  };
  return {
    inbox: preview?.initial === initial ? preview.inbox : initial,
    read,
    refresh,
    failed: !!initial && failure === initial,
  };
}

const serverLabels = {
  disk_low: "diskLow",
  disk_critical: "diskCritical",
  cleanup_error: "inboxCleanup",
  artifact_low: "quotaLow",
  artifact_full: "quotaFull",
  cache_high: "cacheHigh",
} as const;

export function InboxLink({ item, onOpen }: { item: Item; onOpen: () => void }) {
  const { tr, term, time } = useLanguage();
  const label =
    item.kind === "server"
      ? tr(Object.hasOwn(serverLabels, item.state) ? serverLabels[item.state as keyof typeof serverLabels] : "nodeDisk")
      : item.kind === "review"
        ? tr("inboxReview")
        : item.kind === "signature"
          ? tr("inboxSignature")
          : item.kind === "job"
            ? tr("inboxJob")
            : item.kind === "deployment"
              ? `${tr("deployments")} · ${term(item.state)}`
              : term(item.state);
  const icon = {
    review: "pr",
    signature: "shield",
    deployment: "cloud",
    job: "terminal",
    run: "hand",
    server: "server",
  } as const;
  const kind =
    item.kind === "review" || item.state === "Reviewing"
      ? "run"
      : item.kind === "signature" ||
          ["NeedsHuman", "release_stalled", "release_interrupted", "awaiting_approval", "disk_low"].includes(item.state)
        ? "warn"
        : "bad";
  return (
    <a
      href={destination(item)}
      onClick={onOpen}
      className="flex min-w-0 flex-1 items-center gap-3 px-4 py-3 hover:bg-[var(--bg2)] focus-visible:-outline-offset-2"
    >
      <span className={`j-chip j-chip-${kind} relative grid h-9 w-9 shrink-0 place-items-center rounded-[10px] p-0`}>
        <Icon name={icon[item.kind]} size={18} />
        {item.unread && (
          <i className="absolute -right-0.5 -top-0.5 size-2 rounded-full bg-[var(--brand)] ring-2 ring-[var(--card)]" />
        )}
      </span>
      <span className="min-w-0 flex-1">
        <span className="flex flex-wrap items-center justify-between gap-x-2 text-xs text-[var(--muted)]">
          <span>{label}</span>
          <time>{time(item.created_at)}</time>
        </span>
        <span className={`block truncate text-sm ${item.unread ? "font-bold" : "font-medium"}`} title={item.title}>
          {item.title}
        </span>
        <span className="block truncate text-xs text-[var(--muted)]">
          {item.kind === "server" ? term(item.context) : item.context}
        </span>
      </span>
    </a>
  );
}

export function InboxDialog({
  api,
  enabled,
  read,
  close,
}: {
  api: Api;
  enabled: boolean;
  read: ReturnType<typeof useInbox>["read"];
  close: () => void;
}) {
  const { tr } = useLanguage();
  const dialog = useRef<HTMLDialogElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const [page, setPage] = useState(1);
  const [unread, setUnread] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(false);
  const [revision, setRevision] = useState(0);
  const [result, setResult] = useState<{ url: string; inbox: Inbox }>();
  const url = `${endpoint}?limit=${size}&page=${page}&unread=${unread}`;
  const inbox = result?.url === url ? result.inbox : undefined;
  const refresh = useCallback(() => setRevision((n) => n + 1), []);
  useRefresh(refresh, enabled && !busy);
  useLayoutEffect(() => {
    const el = dialog.current!;
    const trigger = document.activeElement;
    el.showModal();
    return () => {
      el.close();
      if (trigger instanceof HTMLElement && trigger.isConnected) trigger.focus({ preventScroll: true });
    };
  }, []);
  useEffect(() => {
    list.current?.scrollTo(0, 0);
  }, [url]);
  useEffect(() => {
    if (!enabled) return;
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]);
    void api<Inbox>(url, { signal })
      .then((inbox) => {
        if (controller.signal.aborted) return;
        setError(false);
        setResult({ url, inbox });
        const last = Math.max(1, Math.ceil((unread ? inbox.unread : inbox.total) / size));
        if (page > last) setPage(last);
      })
      .catch(() => {
        if (!controller.signal.aborted) {
          setResult(undefined);
          setError(true);
        }
      });
    return () => controller.abort();
  }, [api, enabled, page, revision, unread, url]);
  const pages = inbox ? Math.ceil((unread ? inbox.unread : inbox.total) / size) : 0;
  const ids = inbox?.items.filter((i) => i.unread).map((i) => i.id) ?? [];
  async function mark(selected: string[]) {
    setBusy(true);
    if (await read(selected)) refresh();
    else setError(true);
    setBusy(false);
  }
  return (
    <dialog
      ref={dialog}
      role="dialog"
      aria-label={tr("notificationsLabel")}
      onCancel={close}
      className="j-card m-auto max-h-[90dvh] w-[min(560px,94vw)] max-w-none overflow-hidden text-[var(--text)] shadow-2xl backdrop:bg-slate-950/50 backdrop:backdrop-blur-sm open:flex open:flex-col"
    >
      <header className="flex shrink-0 items-center gap-2 px-4 py-2">
        <Icon name="bell" size={19} />
        <h2 className="flex-1 text-base font-bold">{tr("notificationsLabel")}</h2>
        {enabled && (
          <button className="grid size-11 place-items-center" onClick={refresh} aria-label={tr("refresh")}>
            <Icon name="rotate" size={17} />
          </button>
        )}
        <button className="grid size-11 place-items-center" onClick={close} aria-label={tr("close")}>
          <Icon name="x" size={20} />
        </button>
      </header>
      {enabled && (
        <div className="flex shrink-0 flex-wrap items-center gap-x-3 border-b border-[var(--line)] px-4 text-[13px] font-semibold">
          {[false, true].map((filter) => (
            <button
              key={String(filter)}
              aria-pressed={filter === unread}
              className="min-h-11 border-b-2 border-transparent text-[var(--muted)] aria-pressed:border-[var(--brand)] aria-pressed:text-[var(--brand)]"
              onClick={() => {
                setPage(1);
                setUnread(filter);
              }}
            >
              {filter ? tr("inboxUnread", result?.inbox.unread ?? "…") : tr("inboxAll", result?.inbox.total ?? "…")}
            </button>
          ))}
          <button
            className="ml-auto min-h-11 text-xs text-[var(--brand)]"
            disabled={busy || !ids.length}
            onClick={() => void mark(ids)}
          >
            {tr("inboxPageRead")}
          </button>
        </div>
      )}
      {error && (
        <p role="alert" className="p-4 text-sm text-[var(--bad)]">
          {tr("inboxRefreshFailed")}
        </p>
      )}
      <div ref={list} className="min-h-0 divide-y divide-[var(--line2)] overflow-y-auto overscroll-contain">
        {inbox?.items.map((item) => (
          <div key={item.id} className="flex items-center">
            <InboxLink
              item={item}
              onOpen={() => {
                if (item.unread) void read([item.id]);
                close();
              }}
            />
            {item.unread && (
              <button
                className="mr-1 grid size-11 shrink-0 place-items-center rounded-xl text-[var(--brand)] hover:bg-[var(--brand-soft)]"
                title={tr("inboxRead")}
                aria-label={`${tr("inboxRead")} · ${item.title}`}
                disabled={busy}
                onClick={() => void mark([item.id])}
              >
                <Icon name="check" size={18} />
              </button>
            )}
          </div>
        ))}
        {!error && !inbox?.items.length && (
          <p role="status" className="p-8 text-center text-sm text-[var(--muted)]">
            {tr(
              !enabled
                ? "inboxUnavailable"
                : !inbox
                  ? "loadingDetails"
                  : unread
                    ? "inboxEmpty"
                    : "noNotificationsNeedAttention",
            )}
          </p>
        )}
      </div>
      {pages > 1 && (
        <footer className="flex shrink-0 items-center justify-between gap-1 border-t border-[var(--line)] px-4 py-2 text-xs">
          <button className="j-btn min-h-11" disabled={page <= 1} onClick={() => setPage(page - 1)}>
            {tr("inboxPrevious")}
          </button>
          <span aria-live="polite">{tr("inboxPosition", page, pages)}</span>
          <button className="j-btn min-h-11" disabled={page >= pages} onClick={() => setPage(page + 1)}>
            {tr("inboxNext")}
          </button>
        </footer>
      )}
    </dialog>
  );
}
