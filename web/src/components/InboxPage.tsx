// SPDX-License-Identifier: GPL-3.0-or-later
import { useCallback, useEffect, useRef, useState } from "react";
import { useLanguage } from "../i18n";
import { Icon } from "./Icon";
import { endpoint, InboxLink, useRefresh, type Inbox } from "./Inbox";
import { validInbox } from "./dashboardRead";
import type { Api } from "./JewelApp";

const size = 10;
type Props = { api: Api; read: (ids: string[]) => Promise<boolean>; close: () => void; revision: number };

export default function InboxPage({ api, read, close, revision }: Props) {
  const { tr } = useLanguage();
  const list = useRef<HTMLDivElement>(null);
  const [page, setPage] = useState(1);
  const [unread, setUnread] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(false);
  const [generation, refresh] = useState(0);
  const [result, setResult] = useState<{ url: string; inbox: Inbox }>();
  const url = `${endpoint}?limit=${size}&page=${page}&unread=${unread}`;
  const inbox = result?.url === url ? result.inbox : undefined;
  useRefresh(
    useCallback(() => refresh((n) => n + 1), []),
    !busy,
  );
  useEffect(() => {
    list.current?.scrollTo(0, 0);
  }, [url]);
  useEffect(() => {
    if (busy) return;
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]);
    void api<Inbox>(url, { signal }, 200)
      .then((inbox) => {
        signal.throwIfAborted();
        if (!validInbox(inbox, size, page, unread)) throw new Error();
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
  }, [api, busy, generation, page, revision, unread, url]);
  const pages = inbox ? Math.ceil((unread ? inbox.unread : inbox.total) / size) : 0;
  const ids = inbox?.items.filter((i) => i.unread).map((i) => i.id) ?? [];
  async function mark(selected: string[]) {
    if (busy) return;
    setBusy(true);
    setResult(undefined);
    if (!(await read(selected))) setError(true);
    // Read back even if the write receipt was lost. Never replay the write.
    refresh((n) => n + 1);
    setBusy(false);
  }
  return (
    <>
      <div className="flex shrink-0 flex-wrap items-center gap-x-3 border-b border-[var(--line)] px-4 text-[13px] font-semibold">
        {[false, true].map((filter) => (
          <button
            key={String(filter)}
            disabled={busy}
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
            {tr(!inbox ? "loadingDetails" : unread ? "inboxEmpty" : "noNotificationsNeedAttention")}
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
    </>
  );
}
