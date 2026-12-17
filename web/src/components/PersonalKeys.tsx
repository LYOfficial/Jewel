// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { ApiError, asError, useFeedback, useLanguage } from "../i18n";

type Key = { id: string; title: string; fingerprint: string; public_key: string };
type Props = {
  api: <T>(path: string, init?: RequestInit) => Promise<T>;
  selection?: { value: string; change: (id: string) => void; disabled: boolean };
};
const endpoint = "/api/v1/ssh-keys";
function validKey(key: Key) {
  return (
    typeof key?.id === "string" &&
    /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/.test(key.id) &&
    typeof key.title === "string" &&
    key.title.length > 0 &&
    typeof key.fingerprint === "string" &&
    /^SHA256:[A-Za-z0-9+/]{43}$/.test(key.fingerprint) &&
    typeof key.public_key === "string" &&
    key.public_key.length > 0
  );
}

export function PersonalKeys({ api, selection }: Props) {
  const { tr, diagnostic } = useLanguage();
  const [keys, setKeys] = useState<Key[]>([]);
  const [ready, setReady] = useState<boolean>();
  const [revision, refresh] = useState(0);
  const [failed, setFailed] = useState(false);
  const [uncertain, setUncertain] = useState(false);
  const mutation = useRef<AbortController | null>(null);
  const [adding, setAdding] = useState(false);
  const [generate, setGenerate] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useFeedback();
  const [copied, setCopied] = useState("");
  const title = useRef<HTMLInputElement>(null);
  const secret = useRef<HTMLTextAreaElement>(null);
  const phrase = useRef<HTMLInputElement>(null);
  const locked = busy || selection?.disabled;
  const secure = window.isSecureContext;
  useLayoutEffect(() => () => mutation.current?.abort(), []);
  useEffect(() => {
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]);
    setFailed(false);
    api<{ items: Key[]; enabled: boolean }>(endpoint, { signal })
      .then((data) => {
        signal.throwIfAborted();
        if (typeof data?.enabled !== "boolean" || !Array.isArray(data.items) || !data.items.every(validKey))
          throw new Error();
        setKeys(data.items);
        setReady(data.enabled);
      })
      .catch(() => {
        if (!controller.signal.aborted) setFailed(true);
      });
    return () => controller.abort();
  }, [api, revision]);

  // A delayed receipt from an unmounted picker must never change the next
  // form's selection. Recover ambiguous writes with a read, not another POST.
  async function change(action: (signal: AbortSignal) => Promise<void>) {
    if (mutation.current) return;
    const controller = new AbortController();
    mutation.current = controller;
    setBusy(true);
    setError("");
    setUncertain(false);
    try {
      await action(AbortSignal.any([controller.signal, AbortSignal.timeout(30000)]));
    } catch (e) {
      if (controller.signal.aborted) return;
      if (e instanceof ApiError && e.status >= 400 && e.status < 500 && e.status !== 408) {
        setError(asError(e));
        if (e.code !== "ssh_key_missing") return;
      } else {
        setUncertain(true);
      }
      setAdding(false);
      setKeys([]);
      setReady(undefined);
      refresh((n) => n + 1);
    } finally {
      mutation.current = null;
      setBusy(false);
    }
  }

  async function save() {
    if (!secure || !ready || locked || !title.current?.reportValidity()) return;
    if (!generate && !secret.current?.reportValidity()) return;
    const name = title.current.value.trim();
    await change(async (signal) => {
      const body = JSON.stringify({
        title: name,
        ...(generate
          ? { method: "generate" }
          : { method: "import", private_key: secret.current?.value, passphrase: phrase.current?.value }),
      });
      if (secret.current) secret.current.value = "";
      if (phrase.current) phrase.current.value = "";
      const key = await api<Key>(endpoint, { method: "POST", body, signal });
      signal.throwIfAborted();
      if (!validKey(key) || key.title !== name || keys.some((row) => row.id === key.id)) throw new Error();
      setKeys((rows) => [key, ...rows]);
      selection?.change(key.id);
      setAdding(false);
    });
  }

  async function remove(key: Key) {
    if (!secure || locked || !confirm(tr("removePersonalKey", key.title))) return;
    await change(async (signal) => {
      const reply = await api<{ removed: boolean }>(`${endpoint}/${key.id}/remove`, { method: "POST", signal });
      signal.throwIfAborted();
      if (reply?.removed !== true) throw new Error();
      setKeys((rows) => rows.filter((row) => row.id !== key.id));
    });
  }

  return (
    <section
      className={selection ? "col-span-full min-w-0 space-y-3 text-sm" : "j-card min-w-0 space-y-3 p-[18px] text-sm"}
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <b>{tr("personalKeyVault")}</b>
        {!adding && (
          <button
            type="button"
            className="j-btn j-btn-sm"
            disabled={locked || !ready || !secure}
            onClick={() => {
              setError("");
              setUncertain(false);
              setGenerate(false);
              setAdding(true);
              selection?.change("");
            }}
          >
            {tr("addPersonalKey")}
          </button>
        )}
      </div>
      {selection && (
        <select
          className="j-input w-full min-w-0"
          aria-label={tr("selectPersonalKey")}
          value={selection.value}
          disabled={locked || adding || !ready}
          onChange={(e) => {
            setUncertain(false);
            selection.change(e.target.value);
          }}
        >
          <option value="">{tr("selectPersonalKey")}</option>
          {keys.map((key) => (
            <option key={key.id} value={key.id}>
              {key.title} · {key.fingerprint.slice(0, 19)}…
            </option>
          ))}
        </select>
      )}
      <p className="text-xs text-[var(--muted)]">{tr("personalKeyHelp")}</p>
      {uncertain && (
        <p role="alert" className="text-xs text-[var(--warn)]">
          {tr("keyReceiptUnknown")}
        </p>
      )}
      {failed ? (
        <div className="flex flex-wrap items-center justify-between gap-2">
          <p role="alert" className="text-xs text-[var(--bad)]">
            {tr("couldNotLoadDataTryAgain")}
          </p>
          <button type="button" className="j-btn j-btn-sm" onClick={() => refresh((n) => n + 1)}>
            {tr("retry")}
          </button>
        </div>
      ) : ready === undefined ? (
        <p role="status" className="text-xs">
          {tr("loadingDetails")}
        </p>
      ) : null}
      {!secure && (
        <p role="alert" className="text-xs text-[var(--bad)]">
          {tr("thisConnectionIsNotEncryptedOpenJewel")}
        </p>
      )}
      {ready === false && (
        <p role="alert" className="text-xs text-[var(--bad)]">
          {diagnostic("ssh_key_master")}
        </p>
      )}
      {adding && (
        <fieldset
          disabled={locked}
          className="min-w-0 space-y-3 rounded-lg bg-[var(--bg2)] p-3"
          onKeyDown={(e) => {
            if (e.key === "Enter" && e.target instanceof HTMLInputElement) {
              e.preventDefault();
              void save();
            }
          }}
        >
          <select
            className="j-input"
            aria-label={tr("addPersonalKey")}
            value={generate ? "generate" : "import"}
            onChange={(e) => setGenerate(e.target.value === "generate")}
          >
            <option value="import">{tr("importPersonalKey")}</option>
            <option value="generate">{tr("generatePersonalKey")}</option>
          </select>
          <label className="block">
            {tr("privateKeyTitle")}
            <input ref={title} className="j-input mt-1" required maxLength={100} autoComplete="off" />
          </label>
          {!generate && (
            <>
              <label className="block">
                {tr("sshPrivateKey")}
                <textarea
                  ref={secret}
                  className="j-input mt-1 min-h-28 font-mono text-xs"
                  autoComplete="off"
                  spellCheck={false}
                  required
                  maxLength={65536}
                  placeholder={tr("pasteTheCompleteOpensshOrPemPrivate")}
                />
              </label>
              <label className="block">
                {tr("privateKeyPassphraseOptional")}
                <input ref={phrase} className="j-input mt-1" type="password" maxLength={4096} autoComplete="off" />
              </label>
            </>
          )}
          <div className="flex flex-wrap justify-end gap-2">
            <button
              type="button"
              className="j-btn j-btn-sm"
              onClick={() => {
                setAdding(false);
                setError("");
              }}
            >
              {tr("cancel")}
            </button>
            <button type="button" className="j-btn j-btn-sm j-btn-primary" onClick={() => void save()}>
              {tr("savePersonalKey")}
            </button>
          </div>
        </fieldset>
      )}
      {!adding &&
        keys
          .filter((key) => !selection || key.id === selection.value)
          .map((key) => (
            <div key={key.id} className="space-y-2 border-t border-[var(--line2)] pt-3">
              <div className="flex flex-wrap items-center gap-2">
                <b className="min-w-0 flex-1 break-all">{key.title}</b>
                <button
                  type="button"
                  className="j-btn j-btn-sm"
                  disabled={!secure}
                  onClick={async () => {
                    try {
                      await navigator.clipboard.writeText(key.public_key);
                      setCopied(key.id);
                    } catch {
                      setError("copyPublicKeyManually");
                    }
                  }}
                >
                  {tr(copied === key.id ? "copied" : "copyPublicKey")}
                </button>
                {!selection && (
                  <button
                    type="button"
                    disabled={locked || !secure}
                    className="j-btn j-btn-sm"
                    onClick={() => void remove(key)}
                  >
                    {tr("remove")}
                  </button>
                )}
              </div>
              <p className="break-all font-mono text-xs text-[var(--muted)]">{key.fingerprint}</p>
              <details>
                <summary className="cursor-pointer text-xs">{tr("publicKeyHelp")}</summary>
                <code className="block select-all break-all pt-1 text-xs">{key.public_key}</code>
              </details>
            </div>
          ))}
      {error && (
        <p role="alert" className="break-words text-xs text-[var(--bad)]">
          {error}
        </p>
      )}
    </section>
  );
}
