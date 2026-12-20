// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useLayoutEffect, useRef, useState } from "react";
import { MessageError, useLanguage, type Message } from "../i18n";
import type { Api } from "./JewelApp";
import type { Catalog } from "./registryCatalog";
import {
  denied,
  loadHistory,
  resolvePull,
  samePair,
  validDigest,
  type Destination,
  type History,
  type Pull,
  type Receipt,
  type PullRequest,
} from "./registryPulls";
import { Field } from "./RunShared";

type Entry = Catalog["items"][number];

export function useRegistryPulls(
  api: Api,
  catalog: Catalog | undefined,
  checkSession: () => void,
  invalidate: (reason: "sessionChanged" | "accessDenied") => void,
) {
  const { tr } = useLanguage();
  const [history, setHistory] = useState<History>();
  const [entry, setEntry] = useState<Entry>();
  const [failure, setFailure] = useState<Message>();
  const [working, setWorking] = useState<Pull>();
  const [unknown, setUnknown] = useState<Pull | Receipt>();
  const [result, setResult] = useState<string>();
  const lifetime = useRef<AbortController | null>(null);
  const active = useRef(false);
  const feedback = useRef<HTMLHeadingElement>(null);

  useLayoutEffect(() => {
    // Refresh the pairs with each new G1 snapshot. An unresolved operation
    // stays pinned across catalog refreshes; only GET by its ID can clear it.
    setHistory(undefined);
    setEntry(undefined);
    setFailure(undefined);
    setResult(undefined);
    setWorking(undefined);
    active.current = false;
    if (!catalog) return;
    const controller = new AbortController();
    lifetime.current = controller;
    async function load() {
      try {
        checkSession();
        const next = await loadHistory(api, controller.signal);
        if (controller.signal.aborted) return;
        checkSession();
        setHistory(next);
      } catch (error) {
        if (controller.signal.aborted) return;
        const reason = denied(error);
        if (reason) invalidate(reason);
        else setFailure("couldNotLoadDataTryAgain");
      }
    }
    void load();
    return () => {
      controller.abort();
      lifetime.current = null;
    };
  }, [api, catalog, checkSession, invalidate]);

  useLayoutEffect(() => {
    if (working || result) feedback.current?.focus();
  }, [working, result]);

  const items = history?.items ?? [];
  // Retiring the credential must not hide a pending receipt's status-only check.
  const targets = history?.targets ?? [];
  const available = targets.filter(
    (target) =>
      catalog?.items.some((item) => item.repository === target.repository) &&
      !items.some((item) => item.state === "pending" && item.server_id === target.server_id),
  );

  async function run(request: PullRequest) {
    const signal = lifetime.current?.signal;
    const { action, pull } = request;
    if (
      !signal ||
      signal.aborted ||
      active.current ||
      !catalog ||
      !window.isSecureContext ||
      location.hash.split("?")[0] !== "#/servers/registries"
    )
      return;
    if (action === "read") {
      if (unknown ? unknown !== pull : !items.some((item) => item === pull && item.state === "pending")) return;
    } else {
      if (unknown || failure || !history) return;
      if (action === "check") {
        if (
          request.pull.state !== "pending" ||
          !items.includes(request.pull) ||
          !targets.some((t) => samePair(t, pull))
        )
          return;
      } else if (
        !entry ||
        !catalog.items.includes(entry) ||
        request.revision !== catalog.revision ||
        entry.repository !== pull.repository ||
        entry.version !== pull.version ||
        !available.some((t) => samePair(t, pull)) ||
        items.some((item) => item.operation_id === pull.operation_id) ||
        catalog.last_operation === pull.operation_id
      )
        return;
    }
    active.current = true;
    setEntry(undefined);
    setResult(undefined);
    setWorking(pull);
    try {
      checkSession();
      const receipt = await resolvePull(api, request, signal, checkSession);
      if (signal.aborted) return;
      checkSession();
      setUnknown(undefined);
      setHistory((current) => {
        const others = current?.items.filter((item) => item.operation_id !== receipt.operation_id) ?? [];
        let completed = 0;
        return {
          targets: current?.targets ?? [],
          items: [receipt, ...others].filter((item) => item.state === "pending" || ++completed <= 20),
        };
      });
    } catch (error) {
      if (signal.aborted) return;
      const reason = denied(error);
      if (reason) invalidate(reason);
      else if (error instanceof MessageError && error.key !== "registryPullUnknown") setFailure(error.key);
      else setUnknown(pull);
    } finally {
      if (!signal.aborted) {
        active.current = false;
        setWorking(undefined);
        setResult(pull.operation_id);
      }
    }
  }

  function button(item: Entry) {
    if (!targets.some((target) => target.repository === item.repository)) return null;
    return (
      <button
        className="j-btn"
        data-registry-pull={item.repository}
        disabled={
          !!working || !!unknown || !!failure || !available.some((target) => target.repository === item.repository)
        }
        onClick={() => setEntry(item)}
      >
        {tr("registryPull")}
      </button>
    );
  }

  const pinned = working ?? unknown;
  const shown = items.filter((item) => item.operation_id !== pinned?.operation_id);
  const panel = catalog && (
    <section id="registry-pulls" className="j-card min-w-0" aria-labelledby="registry-pull-history">
      <header className="j-card-head">
        <h2 ref={feedback} tabIndex={-1} className="font-bold" id="registry-pull-history">
          {tr("registryPullHistory")}
        </h2>
      </header>
      {failure ? (
        <p role="alert" className="p-4 text-[var(--bad)]">
          {tr(failure)}
        </p>
      ) : !history ? (
        <p role="status" className="j-muted p-4">
          {tr("loadingDetails")}
        </p>
      ) : !targets.length || (!items.length && !pinned) ? (
        <p className="j-muted p-4">{tr(targets.length ? "noData" : "registryPullDisabled")}</p>
      ) : null}
      <div className="divide-y divide-[var(--line2)]">
        {pinned && (
          <article
            className="grid min-w-0 gap-2 p-4"
            data-operation-id={pinned.operation_id}
            data-state={working ? "working" : "unknown"}
          >
            {working ? (
              <p role="status">{tr("working")}</p>
            ) : (
              <p role="alert" className="text-[var(--warn)]">
                {tr("registryPullUnknown")}
              </p>
            )}
            <PullDetails pull={pinned} target={targets.find((target) => samePair(target, pinned))} />
            {!working && unknown && (
              <button
                className="j-btn justify-self-start"
                data-pull-read
                disabled={!history && !failure}
                onClick={() => void run({ action: "read", pull: unknown })}
              >
                {tr("registryPullRead")}
              </button>
            )}
          </article>
        )}
        {shown.map((item) => {
          const target = targets.find((target) => samePair(target, item));
          return (
            <article
              key={item.operation_id}
              data-operation-id={item.operation_id}
              data-state={item.state}
              className="grid min-w-0 gap-2 p-4"
            >
              <div className="flex flex-wrap items-center justify-between gap-2">
                <p
                  role={result === item.operation_id ? "status" : undefined}
                  className={
                    item.state === "verified"
                      ? "text-[var(--ok)]"
                      : item.state === "pending"
                        ? "text-[var(--warn)]"
                        : "text-[var(--bad)]"
                  }
                >
                  {tr(
                    item.state === "verified"
                      ? "registryPullVerified"
                      : item.state === "pending"
                        ? "registryPullPending"
                        : "registryPullFailed",
                  )}
                </p>
                {item.state === "pending" && (
                  <div className="flex min-w-0 flex-wrap gap-2">
                    <button
                      className="j-btn"
                      disabled={!!working || !!unknown}
                      data-pull-read
                      onClick={() => void run({ action: "read", pull: item })}
                    >
                      {tr("registryPullRead")}
                    </button>
                    {target && !failure && (
                      <button
                        className="j-btn"
                        disabled={!!working || !!unknown}
                        data-pull-check
                        onClick={() => void run({ action: "check", pull: item })}
                      >
                        {tr("registryPullCheck")}
                      </button>
                    )}
                  </div>
                )}
              </div>
              <PullDetails pull={item} target={target} />
            </article>
          );
        })}
      </div>
      {entry && history && !failure && (
        <PullDialog
          entry={entry}
          targets={available.filter((target) => target.repository === entry.repository)}
          close={() => setEntry(undefined)}
          submit={(pull) => void run({ action: "start", pull, revision: catalog.revision })}
        />
      )}
    </section>
  );
  return { button, panel, busy: !!working };
}

function PullDetails({ pull, target }: { pull: Pull | Receipt; target?: Destination }) {
  const { tr, time } = useLanguage();
  return (
    <div className="grid min-w-0 gap-1 text-xs">
      <code className="break-all text-sm font-semibold">{pull.repository}</code>
      <p>
        {tr("deploymentTarget")} ·{" "}
        {target && (
          <>
            <strong>{target.name}</strong> ·{" "}
          </>
        )}
        <code>{pull.server_id}</code>
      </p>
      <p>
        {tr("registryPullDigest")} · <code className="break-all">{pull.digest}</code>
      </p>
      {"image_id" in pull && pull.image_id && (
        <p>
          {tr("registryPullImage")} · <code className="break-all">{pull.image_id}</code>
        </p>
      )}
      <p className="j-muted">
        {tr("registryPullId")} · <code>{pull.operation_id}</code>
        {"created_at" in pull && <> · {time(pull.created_at)}</>}
      </p>
    </div>
  );
}

function PullDialog({
  entry,
  targets,
  close,
  submit,
}: {
  entry: Entry;
  targets: Destination[];
  close: () => void;
  submit: (pull: Pull) => void;
}) {
  const { tr } = useLanguage();
  const dialog = useRef<HTMLDialogElement>(null);
  const review = useRef<HTMLDivElement>(null);
  const digestInput = useRef<HTMLInputElement>(null);
  const [expires] = useState(() => Date.now() + 5 * 60_000);
  const [expired, setExpired] = useState(false);
  const [host, select] = useState(targets.length === 1 ? targets[0].server_id : "");
  const [digest, edit] = useState("");
  const [pull, setPull] = useState<Pull>();
  const target = targets.find((item) => item.server_id === host);
  const valid = !!target && validDigest(digest);

  useLayoutEffect(() => {
    const el = dialog.current!;
    el.showModal();
    if (targets.length === 1) digestInput.current?.focus();
    const expire = () => setExpired(true);
    const timeout = window.setTimeout(expire, Math.max(0, expires - Date.now()));
    window.addEventListener("pagehide", expire);
    window.addEventListener("hashchange", expire);
    return () => {
      window.clearTimeout(timeout);
      window.removeEventListener("pagehide", expire);
      window.removeEventListener("hashchange", expire);
      el.close();
    };
  }, [expires, targets.length]);
  useLayoutEffect(() => {
    if (pull) review.current?.focus();
  }, [pull]);

  return (
    <dialog
      id="registry-pull-dialog"
      ref={dialog}
      aria-labelledby="registry-pull-title"
      onCancel={(event) => {
        event.preventDefault();
        close();
      }}
      className="j-card m-auto max-h-[92dvh] w-[min(540px,94vw)] max-w-none overflow-auto text-[var(--text)] shadow-2xl backdrop:bg-slate-950/50 backdrop:backdrop-blur-sm"
    >
      <header className="j-card-head">
        <h2 id="registry-pull-title" className="font-bold">
          {tr("registryPull")}
        </h2>
      </header>
      <form
        key={pull ? "confirm" : "next"}
        className="grid min-w-0 gap-4 p-4 text-sm"
        autoComplete="off"
        onSubmit={(event) => {
          event.preventDefault();
          if (expired || Date.now() >= expires) return setExpired(true);
          if (!target || !valid) return;
          if (pull) return submit(pull);
          setPull({
            operation_id: crypto.randomUUID(),
            server_id: host,
            repository: entry.repository,
            digest,
            version: entry.version,
          });
        }}
      >
        {pull ? (
          <div ref={review} tabIndex={-1} className="grid min-w-0 gap-3 rounded-lg bg-[var(--bg2)] p-3">
            <PullDetails pull={pull} target={target} />
            <p id="registry-pull-send" className="font-semibold">
              {tr("registryPullSend")}
            </p>
          </div>
        ) : (
          <>
            <code className="break-all font-semibold">{entry.repository}</code>
            <Field label={tr("deploymentTarget")}>
              <select
                className="j-input min-h-11 text-base"
                id="registry-pull-server"
                autoFocus={targets.length !== 1}
                value={host}
                required
                onChange={(event) => select(event.target.value)}
              >
                <option value="" disabled>
                  —
                </option>
                {targets.map((item) => (
                  <option key={item.server_id} value={item.server_id}>
                    {item.name}
                  </option>
                ))}
              </select>
            </Field>
            <Field label={tr("registryPullDigest")}>
              <input
                ref={digestInput}
                className="j-input min-h-11 font-mono text-base"
                id="registry-pull-digest"
                placeholder="sha256:…"
                autoFocus={targets.length === 1}
                required
                autoComplete="off"
                autoCorrect="off"
                autoCapitalize="none"
                spellCheck={false}
                value={digest}
                onChange={(event) => edit(event.target.value)}
                aria-invalid={!!digest && !validDigest(digest)}
                aria-describedby="registry-pull-format"
              />
            </Field>
            <p
              id="registry-pull-format"
              className={digest && !validDigest(digest) ? "text-[var(--bad)]" : "j-muted"}
            >
              {tr("registryPullFormat")}
            </p>
          </>
        )}
        {expired && (
          <p role="alert" className="text-[var(--bad)]">
            {tr("expired")} · {tr("refresh")}
          </p>
        )}
        <footer className="flex flex-wrap justify-end gap-2">
          <button type="button" className="j-btn" onClick={close}>
            {tr("cancel")}
          </button>
          <button
            className="j-btn j-btn-primary"
            type="submit"
            disabled={expired || !valid}
            aria-describedby={pull ? "registry-pull-send" : undefined}
            id={pull ? "registry-pull-confirm" : "registry-pull-next"}
          >
            {pull ? tr("confirmAction", tr("registryPull")) : tr("next")}
          </button>
        </footer>
      </form>
    </dialog>
  );
}
