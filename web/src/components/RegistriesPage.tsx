// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useCallback, useLayoutEffect, useRef, useState, type FormEvent } from "react";
import { ApiError, MessageError, useLanguage, type Message } from "../i18n";
import type { Api } from "./JewelApp";
import { confirmed, limit, validCatalog, validRepository, type Catalog, type Operation } from "./registryCatalog";
import { useRegistryPulls } from "./RegistryPullPanel";
import { denied as accessFailure } from "./registryPulls";
import { Empty, Field } from "./RunShared";
import { sessionToken } from "./session";

const endpoint = "/api/v1/admin/registries";
const options = { cache: "no-store", redirect: "error" } as const;
type Target = { action: "registryAdd" } | { action: "registryRotate" | "registryRemove"; repository: string };
type Credentials = { username: string; secret: string };

function rejection(error: unknown): Message | undefined {
  const reason = accessFailure(error);
  if (reason) return reason;
  if (!(error instanceof ApiError)) return;
  if (error.status === 400) return "registryInvalid";
  if (error.status === 404) return "registryMissing";
  if (error.status === 409 && (error.code === "registry_changed" || error.identifier === "registry_changed"))
    return "registryChanged";
}

export default function RegistriesPage({ api }: { api: Api }) {
  const { tr, time } = useLanguage();
  const [catalog, setCatalog] = useState<Catalog>();
  const [target, setTarget] = useState<Target>();
  const [pending, setPending] = useState<Operation>();
  const [success, setSuccess] = useState<Operation>();
  const [failure, setFailure] = useState<Message>();
  const [busy, setBusy] = useState(true);
  const session = useRef<string | null>(null);
  const active = useRef<AbortController | null>(null);
  const feedback = useRef<HTMLDivElement>(null);
  const secure = typeof window !== "undefined" && window.isSecureContext && typeof crypto.randomUUID === "function";

  const checkSession = useCallback(() => {
    if (!session.current || sessionToken() !== session.current) throw new MessageError("sessionChanged");
  }, []);

  const invalidate = useCallback((reason: "sessionChanged" | "accessDenied" = "sessionChanged") => {
    active.current?.abort();
    session.current = null;
    setTarget(undefined);
    setCatalog(undefined);
    setPending(undefined);
    setSuccess(undefined);
    setFailure(reason);
    setBusy(false);
  }, []);

  const pullReady = secure && !busy && !pending && !!catalog;
  const pulls = useRegistryPulls(api, pullReady ? catalog : undefined, checkSession, invalidate);

  // Only metadata survives dispatch. An uncertain write is followed by a fresh
  // GET, and subsequent checks keep the original operation and catalog pinned.
  const run = useCallback(
    async (
      operation?: Operation,
      write?: { result: Promise<Catalog>; signal: AbortSignal; controller: AbortController },
    ) => {
      if (active.current && !active.current.signal.aborted) return;
      const controller = write?.controller ?? new AbortController();
      active.current = controller;
      setBusy(true);
      setSuccess(undefined);
      setFailure(undefined);
      try {
        let next: Catalog | undefined;
        if (write && operation) {
          try {
            const receipt = await write.result;
            write.signal.throwIfAborted();
            if (validCatalog(receipt) && confirmed(receipt, operation)) next = receipt;
          } catch (error) {
            if (rejection(error)) throw error;
          }
        }
        if (controller.signal.aborted) return;
        checkSession();
        if (!next) {
          setPending(operation);
          const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]);
          next = await api<Catalog>(endpoint, { ...options, signal }, 200);
          signal.throwIfAborted();
          checkSession();
          if (!validCatalog(next)) throw new MessageError("couldNotLoadDataTryAgain");
        }
        setCatalog(next);
        if (operation && !confirmed(next, operation)) return;
        setPending(undefined);
        setSuccess(operation);
      } catch (error) {
        if (controller.signal.aborted) return;
        setCatalog(undefined);
        setFailure(rejection(error) ?? "couldNotLoadDataTryAgain");
      } finally {
        if (!controller.signal.aborted) {
          active.current = null;
          setBusy(false);
        }
      }
    },
    [api, checkSession],
  );

  useLayoutEffect(() => {
    function changed(event: StorageEvent) {
      if (event.key === "jewel_token" || event.key === null) invalidate();
    }
    try {
      session.current = sessionToken();
      void run();
    } catch {
      invalidate();
    }
    window.addEventListener("storage", changed);
    return () => {
      window.removeEventListener("storage", changed);
      active.current?.abort();
      session.current = null;
    };
  }, [run, invalidate]);

  useLayoutEffect(() => {
    if (!busy && (success || pending || failure)) feedback.current?.focus();
  }, [busy, success, pending, failure]);

  const locked = !pullReady || pulls.busy;
  function submit(repository: string, credentials?: Credentials) {
    if (locked || !target || !catalog || active.current || location.hash.split("?")[0] !== "#/servers/registries")
      return;
    setTarget(undefined);
    try {
      checkSession();
      const action = target.action === "registryRemove" ? "remove" : "save";
      const operation_id = crypto.randomUUID();
      const controller = new AbortController();
      const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]);
      const result = api<Catalog>(
        endpoint,
        {
          ...options,
          method: "POST",
          signal,
          body: JSON.stringify({
            action,
            repository,
            expected_revision: catalog.revision,
            operation_id,
            ...credentials,
          }),
        },
        200,
      );
      void run({ before: catalog, repository, action, operation_id }, { result, signal, controller });
    } catch {
      setCatalog(undefined);
      setSuccess(undefined);
      setFailure("sessionChanged");
    }
  }

  const denied = failure === "sessionChanged" || failure === "accessDenied";
  const full = catalog?.items.length === limit;
  return (
    <div className="grid min-w-0 gap-4 text-sm [overflow-wrap:anywhere]">
      <div className="flex flex-wrap items-center gap-3">
        <a href="#/servers" className="inline-flex min-h-11 items-center text-[var(--brand)]">
          {tr("serverPool")}
        </a>
        <span>/</span>
        <h1 className="text-xl font-bold">{tr("registryCredentials")}</h1>
        {!denied && (
          <div className="ml-auto flex flex-wrap gap-2">
            <button className="j-btn" disabled={busy || pulls.busy} onClick={() => void run(pending)}>
              {tr(pending ? "registryCheck" : "refresh")}
            </button>
            <button
              className="j-btn j-btn-primary"
              disabled={locked || full}
              onClick={() => setTarget({ action: "registryAdd" })}
            >
              {tr("registryAdd")}
            </button>
          </div>
        )}
      </div>
      <p className="j-muted">{tr("registryScope")}</p>
      <div ref={feedback} tabIndex={-1} className="space-y-2 empty:hidden">
        {!secure && (
          <p role="alert" className="text-[var(--bad)]">
            {tr("registrySecure")}
          </p>
        )}
        {busy ? (
          <p role="status">{tr(catalog ? "working" : "loadingDetails")}</p>
        ) : (
          <>
            {failure && (
              <p role="alert" className="text-[var(--bad)]">
                {tr(failure)}
              </p>
            )}
            {pending && !denied && (
              <p role="alert" className="text-[var(--warn)]">
                {tr("registryUnknown", pending.repository)}
              </p>
            )}
            {success && (
              <p role="status" className="text-[var(--ok)]">
                {tr(success.action === "remove" ? "registryRemoved" : "registrySaved", success.repository)}
              </p>
            )}
          </>
        )}
      </div>
      {full && <p className="text-[var(--warn)]">{tr("registryFull", limit)}</p>}
      {catalog?.items.length === 0 && (
        <div className="j-card">
          <Empty title={tr("registryEmpty")} />
        </div>
      )}
      {catalog?.items.map((item) => (
        <section
          key={item.repository}
          className="j-card flex flex-wrap items-center justify-between gap-3 p-4"
          aria-label={item.repository}
        >
          <div className="min-w-0 flex-[1_1_16rem]">
            <h2 className="break-all font-mono font-semibold">{item.repository}</h2>
            <p className="j-muted mt-1 text-xs">{tr("registryUpdated", time(item.updated_at))}</p>
          </div>
          <div className="flex min-w-0 flex-wrap gap-2">
            {pullReady && pulls.button(item)}
            <button
              className="j-btn"
              disabled={locked}
              onClick={() => setTarget({ action: "registryRotate", repository: item.repository })}
            >
              {tr("registryRotate")}
            </button>
            <button
              className="j-btn j-btn-danger"
              disabled={locked}
              onClick={() => setTarget({ action: "registryRemove", repository: item.repository })}
            >
              {tr("registryRemove")}
            </button>
          </div>
        </section>
      ))}
      {pulls.panel}
      {target && catalog && !locked && (
        <RegistryDialog target={target} catalog={catalog} submit={submit} close={() => setTarget(undefined)} />
      )}
    </div>
  );
}

function RegistryDialog({
  target,
  catalog,
  submit,
  close,
}: {
  target: Target;
  catalog: Catalog;
  submit: (repository: string, credentials?: Credentials) => void;
  close: () => void;
}) {
  const { tr } = useLanguage();
  const dialog = useRef<HTMLDialogElement>(null);
  const [repository, edit] = useState(target.action === "registryAdd" ? "" : target.repository);
  const [choosing, choose] = useState(target.action === "registryAdd");
  const [invalid, setInvalid] = useState(false);
  const remove = target.action === "registryRemove";
  const duplicate = choosing && catalog.items.some((item) => item.repository === repository);
  const valid = validRepository(repository) && !duplicate;
  const title = tr(target.action);

  useLayoutEffect(() => {
    const el = dialog.current!;
    const clear = () => {
      for (const input of el.querySelectorAll<HTMLInputElement>('input[type="password"]')) input.value = "";
    };
    el.showModal();
    window.addEventListener("pagehide", clear);
    window.addEventListener("hashchange", clear);
    return () => {
      clear();
      el.close();
      window.removeEventListener("pagehide", clear);
      window.removeEventListener("hashchange", clear);
    };
  }, []);

  function confirm(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!valid) return;
    if (choosing) return choose(false);
    if (remove) return submit(repository);
    const [user, token] = event.currentTarget.querySelectorAll<HTMLInputElement>('input[type="password"]');
    const username = user.value;
    const secret = token.value;
    user.value = token.value = "";
    if (!/^[!-~]{1,128}$/.test(username) || username.includes(":") || !/^[!-~]{1,4096}$/.test(secret)) {
      setInvalid(true);
      user.focus();
      return;
    }
    submit(repository, { username, secret });
  }

  return (
    <dialog
      ref={dialog}
      aria-labelledby="registry-title"
      aria-describedby="registry-description"
      onCancel={(event) => {
        event.preventDefault();
        close();
      }}
      className="j-card m-auto max-h-[92dvh] w-[min(480px,94vw)] max-w-none overflow-auto text-[var(--text)] shadow-2xl backdrop:bg-slate-950/50 backdrop:backdrop-blur-sm"
    >
      <header className="j-card-head">
        <h2 id="registry-title" className="font-bold">
          {title}
        </h2>
      </header>
      <form autoComplete="off" onSubmit={confirm} className="grid min-w-0 gap-4 p-4 text-sm">
        {choosing ? (
          <>
            <Field label={tr("registryPath")}>
              <input
                className="j-input min-h-11 font-mono text-base"
                autoFocus
                required
                autoComplete="off"
                autoCorrect="off"
                autoCapitalize="none"
                spellCheck={false}
                placeholder="ghcr.io/acme/site"
                value={repository}
                onChange={(event) => edit(event.target.value)}
                aria-invalid={!!repository && !valid}
                aria-describedby="registry-description"
              />
            </Field>
            <p
              id="registry-description"
              aria-live="polite"
              className={repository && !valid ? "text-[var(--bad)]" : "j-muted"}
            >
              {tr(duplicate ? "registryDuplicate" : "registryPathHint")}
            </p>
          </>
        ) : (
          <>
            <div id="registry-description" className="space-y-2 rounded-lg bg-[var(--bg2)] p-3">
              <code className="block break-all font-semibold">{repository}</code>
              <p>{tr(remove ? "registryRemoveHint" : "registryScope")}</p>
            </div>
            {!remove && (
              <>
                {(["username", "registrySecret"] as const).map((field) => (
                  <Field key={field} label={tr(field)}>
                    <input
                      className="j-input min-h-11 text-base"
                      type="password"
                      required
                      autoFocus={field === "username"}
                      autoComplete="new-password"
                      autoCorrect="off"
                      autoCapitalize="none"
                      spellCheck={false}
                      data-1p-ignore="true"
                      data-lpignore="true"
                      aria-describedby="registry-rules"
                    />
                  </Field>
                ))}
                <p
                  id="registry-rules"
                  className={invalid ? "text-[var(--bad)]" : "j-muted"}
                  role={invalid ? "alert" : undefined}
                >
                  {tr("registryRules")}
                </p>
              </>
            )}
          </>
        )}
        <footer className="flex flex-wrap justify-end gap-2">
          <button className="j-btn" type="button" onClick={close}>
            {tr("cancel")}
          </button>
          <button className={`j-btn ${remove ? "j-btn-danger" : "j-btn-primary"}`} type="submit" disabled={!valid}>
            {choosing ? tr("next") : tr("confirmAction", title)}
          </button>
        </footer>
      </form>
    </dialog>
  );
}
