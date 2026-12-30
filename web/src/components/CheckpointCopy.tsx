// SPDX-License-Identifier: GPL-3.0-or-later
import { useLayoutEffect, useRef, useState, type FormEvent } from "react";
import { useLanguage, type Message } from "../i18n";
import { matchesCopy, sealReplay, validPassphrase, type Replay } from "./checkpointArchive";
import type { Api } from "./JewelApp";
import { sessionToken } from "./session";

type Props = { api: Api; url: string; replay: Replay };
const button = "j-btn min-h-11 !h-auto !whitespace-normal";

export function CheckpointCopy({ api, url, replay }: Props) {
  const { tr } = useLanguage();
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<Message>();
  const opener = useRef<HTMLButtonElement>(null);
  const first = useRef<HTMLInputElement>(null);
  const second = useRef<HTMLInputElement>(null);
  const request = useRef<AbortController | null>(null);

  function clear() {
    if (first.current) first.current.value = "";
    if (second.current) second.current.value = "";
  }

  function stop() {
    request.current?.abort();
    request.current = null;
    clear();
    setBusy(false);
    setOpen(false);
    setNotice(undefined);
  }

  useLayoutEffect(() => {
    if (!open) return;
    first.current?.focus();
    const hidden = () => { if (document.hidden) stop(); };
    const changed = (event: StorageEvent) => {
      if (event.key === null || event.key === "jewel_token") stop();
    };
    document.addEventListener("visibilitychange", hidden);
    window.addEventListener("pagehide", stop);
    window.addEventListener("offline", stop);
    window.addEventListener("storage", changed);
    return () => {
      request.current?.abort();
      request.current = null;
      clear();
      document.removeEventListener("visibilitychange", hidden);
      window.removeEventListener("pagehide", stop);
      window.removeEventListener("offline", stop);
      window.removeEventListener("storage", changed);
    };
  }, [open]);

  async function save(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (request.current || document.hidden) return;
    const passphrase = first.current?.value ?? "";
    const matches = passphrase === second.current?.value;
    clear();
    if (!validPassphrase(passphrase) || !matches) {
      setNotice("checkpointPassphraseInvalid");
      first.current?.focus();
      return;
    }
    const operation = new AbortController();
    const { signal } = operation;
    request.current = operation;
    setBusy(true);
    setNotice(undefined);
    try {
      const token = sessionToken();
      const check = () => {
        signal.throwIfAborted();
        if (!token || sessionToken() !== token || document.hidden || !navigator.onLine) throw new Error();
      };
      check();
      const blob = await sealReplay(replay, passphrase, signal);
      check();
      // Reauthorize after the slower local operation. Do not fall back to
      // saving the open panel's stale contents if access or any file changed.
      const fresh = await api<Replay>(url, {
        signal: AbortSignal.any([signal, AbortSignal.timeout(20000)]), cache: "no-store", redirect: "error",
      }, 200);
      check();
      if (!matchesCopy(fresh, replay)) throw new Error();
      const link = document.createElement("a");
      link.href = URL.createObjectURL(blob);
      link.download = "jewel-checkpoint.jcp";
      try {
        link.click();
      } finally {
        window.setTimeout(() => URL.revokeObjectURL(link.href), 30000);
      }
      setOpen(false);
      setNotice("checkpointCopyRequested");
      opener.current?.focus();
    } catch {
      if (!signal.aborted) setNotice("checkpointCopyFailed");
    } finally {
      if (request.current === operation) {
        request.current = null;
        setBusy(false);
      }
    }
  }

  return (
    <div className="min-w-0 space-y-2" data-checkpoint-copy>
      <button
        ref={opener}
        type="button"
        aria-expanded={open}
        className={button}
        onClick={() => {
          if (open) stop();
          else if (!window.isSecureContext || !crypto.subtle) setNotice("checkpointCopySecure");
          else { setNotice(undefined); setOpen(true); }
        }}
      >
        {tr("checkpointCopy")}
      </button>
      {open && (
        <form onSubmit={save} className="space-y-3 rounded-lg border border-[var(--line)] bg-[var(--bg2)] p-3">
          <p className="text-xs leading-5">{tr("checkpointCopyHint")}</p>
          <code className="block break-all text-xs">{replay.commit}</code>
          <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
            {([["checkpointPassphrase", first], ["checkpointRepeat", second]] as const).map(([name, field]) => (
              <label key={name} className="min-w-0 space-y-1 text-xs">
                <span>{tr(name)}</span>
                <input type="password" ref={field} autoComplete="new-password" disabled={busy}
                  className="j-input min-h-11 w-full min-w-0 max-[820px]:text-base" maxLength={512} required />
              </label>
            ))}
          </div>
          <div className="flex flex-wrap gap-2">
            <button type="submit" disabled={busy} className={button + " j-btn-primary"}>
              {tr(busy ? "checkpointEncrypting" : "checkpointDownload")}
            </button>
            <button type="button" className={button} onClick={() => { stop(); opener.current?.focus(); }}>
              {tr("cancel")}
            </button>
          </div>
        </form>
      )}
      {notice && (
        <p role={notice === "checkpointCopyRequested" ? "status" : "alert"} className="text-xs leading-5">
          {tr(notice)}
        </p>
      )}
    </div>
  );
}
