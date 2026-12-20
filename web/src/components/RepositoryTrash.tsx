// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useEffect, useRef, useState } from "react";
import { ApiError, MessageError, parseDate, useLanguage } from "../i18n";
import { Icon } from "./Icon";
import type { Api, Repository } from "./JewelApp";
import { CardHead, Field } from "./RunShared";
import { sessionToken } from "./session";

type Entry = {
  repository_id: string;
  owner: string;
  name: string;
  revision: string;
  deleted_at: string | null;
};
type Settings = { repo: Repository; api: Api; onTrashed: () => void };
type List = { api: Api; refresh: () => Promise<void> };
type Failure = "sessionChanged" | "accessDenied" | "couldNotLoadDataTryAgain" | "trashUnconfirmed" | "conflict";
const root = "/api/v1/admin/repository-trash";
const endpoint = (id: string) => `${root}/${encodeURIComponent(id)}`;
const pathOf = ({ owner, name }: Pick<Entry, "owner" | "name">) => `${owner}/${name}`;
const segment = (s: unknown) => typeof s === "string" && /^[\w.-]{1,100}$/.test(s) && s !== "." && s !== "..";

function valid(entry: Entry, trashed: boolean) {
  return (
    segment(entry?.repository_id) &&
    segment(entry.owner) &&
    segment(entry.name) &&
    typeof entry.revision === "string" &&
    /^[a-f0-9]{64}$/.test(entry.revision) &&
    Object.keys(entry).length === 5 &&
    (trashed
      ? typeof entry.deleted_at === "string" &&
        /^\d{4}-\d\d-\d\d[ T]\d\d:\d\d:\d\d/.test(entry.deleted_at) &&
        Number.isFinite(parseDate(entry.deleted_at).getTime())
      : entry.deleted_at === null)
  );
}

function validList(list: { items: Entry[] }) {
  return (
    Array.isArray(list?.items) &&
    list.items.every((entry) => valid(entry, true)) &&
    new Set(list.items.map((entry) => entry.repository_id)).size === list.items.length &&
    new Set(list.items.map((entry) => pathOf(entry).toLowerCase())).size === list.items.length
  );
}

function checkSession(expected: string) {
  if (!expected || sessionToken() !== expected) throw new MessageError("sessionChanged");
}

function failure(error: unknown, fallback: Failure): Failure {
  if (error instanceof MessageError && error.key === "sessionChanged") return "sessionChanged";
  if (error instanceof ApiError && error.status === 403) return "accessDenied";
  return fallback;
}

// Capture the session together with the revision. A new login by the same user
// cannot authorize an action prepared under the previous login.
function useTrash(props: List | Settings) {
  const { api } = props;
  const repo = "repo" in props ? props.repo : undefined;
  const id = repo?.id;
  const owner = repo?.owner;
  const name = repo?.name;
  const [version, reload] = useState(0);
  const [snapshot, setSnapshot] = useState<{ items: Entry[]; session: string }>();
  const [pending, setPending] = useState<Entry>();
  const [error, setError] = useState<Failure>();
  const [saved, setSaved] = useState("");
  const [busy, setBusy] = useState(false);
  const running = useRef(false);
  const acted = useRef(false);
  const card = useRef<HTMLElement>(null);
  const { tr, diagnostic } = useLanguage();

  useEffect(() => {
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]);
    const options = { signal, cache: "no-store", redirect: "error" } as const;
    async function read() {
      const session = sessionToken();
      if (!session) throw new MessageError("sessionChanged");
      let items: Entry[];
      if (id !== undefined) {
        if (!segment(id)) throw new Error();
        const entry = await api<Entry>(endpoint(id), options, 200);
        if (!valid(entry, false) || entry.repository_id !== id || entry.owner !== owner || entry.name !== name)
          throw new Error();
        items = [entry];
      } else {
        const list = await api<{ items: Entry[] }>(root, options, 200);
        if (!validList(list)) throw new Error();
        items = list.items;
      }
      signal.throwIfAborted();
      checkSession(session);
      setSnapshot({ items, session });
    }
    void read().catch((reason) => {
      if (!controller.signal.aborted) setError(failure(reason, "couldNotLoadDataTryAgain"));
    });
    return () => controller.abort();
  }, [api, id, owner, name, version]);

  function reset() {
    setSnapshot(undefined);
    setPending(undefined);
    setError(undefined);
    setSaved("");
    reload((n) => n + 1);
  }

  async function run(pin: Entry, write: boolean) {
    if (
      running.current ||
      !snapshot ||
      !snapshot.items.includes(pin) ||
      (write ? !!error || !!pending : pending !== pin)
    )
      return;
    const session = snapshot.session;
    const hash = location.hash;
    const address = pathOf(pin);
    const moving = !!repo;
    const url = endpoint(pin.repository_id);
    const route = moving ? `#/r/${pin.owner}~${pin.name}/settings` : "#/repos";
    const current = () => {
      checkSession(session);
      return card.current?.isConnected && location.hash === hash && decodeURIComponent(hash.split("?")[0]) === route;
    };
    const matches = (next: Entry) =>
      next.repository_id === pin.repository_id && next.owner === pin.owner && next.name === pin.name;
    const changed = (next: Entry) => valid(next, moving) && matches(next) && next.revision !== pin.revision;
    const guard = (event: Event) => event.preventDefault();
    let conflict = error === "conflict";
    running.current = true;
    try {
      if (!current()) return;
      if (write) {
        const question = tr(moving ? "trashConfirm" : "restoreConfirm", address);
        if (!window.confirm(`${question}\n${tr(moving ? "trashAccess" : "restoreImpact")}`)) return;
        if (moving && !window.dispatchEvent(new Event("jewel:before-route", { cancelable: true }))) return;
        if (!current()) return;
      }
      window.addEventListener("jewel:before-route", guard);
      acted.current = true;
      setBusy(true);
      setSaved("");
      let confirmed = false;
      if (write) {
        const { owner, name, revision } = pin;
        setPending(pin);
        setError("trashUnconfirmed");
        try {
          const signal = AbortSignal.timeout(15000);
          const receipt = await api<Entry>(
            `${url}/${moving ? "trash" : "restore"}`,
            { method: "POST", body: JSON.stringify({ owner, name, revision }), redirect: "error", signal },
            200,
          );
          signal.throwIfAborted();
          confirmed = changed(receipt);
        } catch (reason) {
          if (failure(reason, "trashUnconfirmed") !== "trashUnconfirmed") throw reason;
          conflict =
            reason instanceof ApiError &&
            reason.status === 409 &&
            (reason.identifier === "repository_trash_conflict" || reason.code === "repository_trash_conflict");
        }
      }
      if (!current()) return;
      // A lost or malformed receipt is not a rejection. Keep the exact pin and
      // allow only GETs, even if the first read still shows the old state.
      if (!confirmed) {
        const signal = AbortSignal.timeout(15000);
        const next = await api<Entry>(url, { cache: "no-store", redirect: "error", signal }, 200);
        signal.throwIfAborted();
        if (!current()) return;
        if (!changed(next)) {
          if (conflict && valid(next, !moving) && matches(next)) setPending(undefined);
          setError(conflict ? "conflict" : "trashUnconfirmed");
          return;
        }
      }
      if ("repo" in props) props.onTrashed();
      else {
        reset();
        setSaved(address);
        card.current?.focus();
        void props.refresh();
      }
    } catch (reason) {
      setError(failure(reason, conflict ? "conflict" : "trashUnconfirmed"));
    } finally {
      window.removeEventListener("jewel:before-route", guard);
      running.current = false;
      setBusy(false);
    }
  }

  const locked = busy || !!error || !snapshot;
  useEffect(() => {
    if (acted.current && error && !busy && document.activeElement === document.body) card.current?.focus();
  }, [error, busy]);
  const feedback = (
    <>
      {saved && (
        <p role="status" className="text-[var(--ok)]">
          {tr("repositoryRestored", saved)}
        </p>
      )}
      {error && !busy ? (
        <p role="alert" className="text-[var(--bad)]">
          {error === "conflict" ? diagnostic("repository_trash_conflict") : tr(error)}
        </p>
      ) : busy || !snapshot ? (
        <p role="status">{tr(busy ? "working" : "loadingDetails")}</p>
      ) : null}
    </>
  );
  const check = error !== "sessionChanged" && error !== "accessDenied" && (
    <button
      id="repo-trash-check"
      type="button"
      className="j-btn max-[821px]:min-h-11"
      disabled={busy || (!snapshot && !error)}
      onClick={() => (pending ? void run(pending, false) : reset())}
    >
      {tr(error ? "trashCheck" : "refresh")}
    </button>
  );
  return { card, entries: snapshot?.items, locked, error, feedback, check, submit: (pin: Entry) => run(pin, true) };
}

export function TrashSettings(props: Settings) {
  const { tr } = useLanguage();
  const { card, entries, locked, error, feedback, check, submit } = useTrash(props);
  const [draft, edit] = useState("");
  const path = pathOf(props.repo);
  const pin = entries?.[0];
  const matches = draft === path;
  // A new preview after a conflict requires a new path confirmation.
  useEffect(() => {
    if (!pin) edit("");
  }, [pin]);
  return (
    <section
      ref={card}
      id="repo-trash"
      tabIndex={-1}
      aria-label={tr("trashRepository")}
      className="j-card scroll-mt-20"
    >
      <CardHead title={tr("trashRepository")} icon="alert" />
      <form
        className="space-y-3 p-[18px] text-sm"
        onSubmit={(event) => {
          event.preventDefault();
          if (pin && matches && !locked) void submit(pin);
        }}
      >
        <div id="repo-trash-impact" className="space-y-1">
          <p className="j-muted">{tr("trashScope")}</p>
          <p>{tr("trashImpact")}</p>
          <p className="text-[var(--bad)]">{tr("trashAccess")}</p>
        </div>
        <div className="flex flex-wrap items-end gap-2">
          <div className="min-w-0 flex-[1_1_16rem]">
            <Field label={tr("trashPath", path)}>
              <input
                id="repo-trash-path"
                className="j-input font-mono max-[821px]:min-h-11 max-[821px]:text-base"
                autoComplete="off"
                autoCapitalize="none"
                autoCorrect="off"
                spellCheck={false}
                aria-invalid={!!draft && !matches}
                aria-describedby="repo-trash-impact repo-trash-feedback"
                required
                readOnly={locked}
                value={draft}
                onChange={(event) => edit(event.target.value)}
              />
            </Field>
          </div>
          {error ? (
            check
          ) : (
            <button
              id="repo-trash-submit"
              type="submit"
              className="j-btn j-btn-danger max-[821px]:min-h-11"
              disabled={locked || !matches}
            >
              {tr("trashRepository")}
            </button>
          )}
        </div>
        <div id="repo-trash-feedback">{feedback}</div>
      </form>
    </section>
  );
}

export function RepositoryTrash(props: List) {
  const { tr, time } = useLanguage();
  const { card, entries, locked, error, feedback, check, submit } = useTrash(props);
  return (
    <section
      ref={card}
      id="repository-trash"
      tabIndex={-1}
      className="j-card mt-4 scroll-mt-20 text-sm"
      aria-label={tr("repositoryTrash")}
    >
      <div className="j-card-head flex-wrap">
        <h2 className="flex items-center gap-2 font-semibold">
          <Icon name="rotate" size={17} />
          {tr("repositoryTrash")}
        </h2>
        {check}
      </div>
      <div className="space-y-2 px-[18px] py-3">
        {feedback}
        {entries && !error && <p className="j-muted">{tr(entries.length ? "restoreImpact" : "trashEmpty")}</p>}
      </div>
      {error !== "sessionChanged" &&
        error !== "accessDenied" &&
        entries?.map((entry) => (
          <div
            key={entry.repository_id}
            className="j-divider flex flex-wrap items-center gap-3 border-t px-[18px] py-3"
          >
            <div className="min-w-0 flex-[1_1_14rem]">
              <b className="block break-all">{pathOf(entry)}</b>
              <small className="j-muted text-xs">{tr("trashedAt", time(entry.deleted_at ?? undefined))}</small>
            </div>
            {!error && (
              <button
                type="button"
                id={`repo-restore-${entry.repository_id}`}
                className="j-btn max-[821px]:min-h-11"
                disabled={locked}
                onClick={() => void submit(entry)}
              >
                <Icon name="rotate" size={15} />
                {tr("restoreRepository")}
                <span className="sr-only"> {pathOf(entry)}</span>
              </button>
            )}
          </div>
        ))}
    </section>
  );
}
