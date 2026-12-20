// SPDX-License-Identifier: GPL-3.0-or-later
import { lazy, useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { useLanguage } from "../i18n";
import { Icon } from "./Icon";
import type { Api } from "./JewelApp";
import { validInbox } from "./dashboardRead";
import { count } from "./serverRead";
import { PageBoundary } from "./PageBoundary";

type Item = {
  id: string;
  kind: "run" | "review" | "signature" | "team_signature" | "job" | "deployment" | "server";
  resource: string;
  state: string;
  title: string;
  context: string;
  run_id: string | null;
  created_at: string;
  unread: boolean;
};
export type Inbox = { total: number; unread: number; items: Item[] };
export const endpoint = "/api/v1/notifications";
const InboxPage = lazy(() => import("./InboxPage"));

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
    case "team_signature":
      return `#/team-approval/${id}`;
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
  const current = useRef(initial);
  useLayoutEffect(() => {
    current.current = initial;
    return () => {
      current.current = null;
      pending.current?.abort();
    };
  }, [initial]);
  const refresh = useCallback(async () => {
    if (!initial || current.current !== initial) return;
    pending.current?.abort();
    const controller = new AbortController();
    pending.current = controller;
    try {
      const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]);
      const inbox = await api<Inbox>(`${endpoint}?limit=5`, { signal }, 200);
      signal.throwIfAborted();
      if (!validInbox(inbox, 5)) throw new Error();
      setPreview({ initial, inbox });
      setFailure(null);
    } catch {
      if (!controller.signal.aborted) setPreview({ initial, inbox: null });
    }
  }, [api, initial]);
  useRefresh(refresh, !!initial && !open);
  const read = async (ids: string[]) => {
    if (!initial || current.current !== initial || !ids.length) return false;
    try {
      const signal = AbortSignal.timeout(12000);
      const receipt = await api<{ changed: number }>(
        `${endpoint}/read`,
        {
          method: "POST",
          body: JSON.stringify({ ids }),
          signal,
        },
        200,
      );
      signal.throwIfAborted();
      if (!count(receipt?.changed) || receipt.changed > new Set(ids).size) throw new Error();
      if (current.current !== initial) return false;
      setFailure(null);
      void refresh();
      return true;
    } catch {
      if (current.current === initial) {
        pending.current?.abort();
        setPreview({ initial, inbox: null });
        setFailure(initial);
      }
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
        : item.kind === "signature" || item.kind === "team_signature"
          ? tr(item.kind === "signature" ? "inboxSignature" : "teamApproval")
          : item.kind === "job"
            ? tr("inboxJob")
            : item.kind === "deployment"
              ? `${tr("deployments")} · ${term(item.state)}`
              : term(item.state);
  const icon = {
    review: "pr",
    signature: "shield",
    team_signature: "shield",
    deployment: "cloud",
    job: "terminal",
    run: "hand",
    server: "server",
  } as const;
  const kind =
    item.kind === "review" || item.state === "Reviewing"
      ? "run"
      : item.kind === "signature" ||
          item.kind === "team_signature" ||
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
  const [revision, setRevision] = useState(0);
  useLayoutEffect(() => {
    const el = dialog.current!;
    const trigger = document.activeElement;
    el.showModal();
    return () => {
      el.close();
      if (trigger instanceof HTMLElement && trigger.isConnected) trigger.focus({ preventScroll: true });
    };
  }, []);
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
          <button
            className="grid size-11 place-items-center"
            onClick={() => setRevision((n) => n + 1)}
            aria-label={tr("refresh")}
          >
            <Icon name="rotate" size={17} />
          </button>
        )}
        <button className="grid size-11 place-items-center" onClick={close} aria-label={tr("close")}>
          <Icon name="x" size={20} />
        </button>
      </header>
      {enabled ? (
        <PageBoundary>
          <InboxPage api={api} read={read} close={close} revision={revision} />
        </PageBoundary>
      ) : (
        <p role="status" className="p-8 text-center text-sm text-[var(--muted)]">
          {tr("inboxUnavailable")}
        </p>
      )}
    </dialog>
  );
}
