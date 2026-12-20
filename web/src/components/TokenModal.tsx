// SPDX-License-Identifier: GPL-3.0-or-later
import { useLayoutEffect, useRef, useState } from "react";
import { useLanguage } from "../i18n";
import { useOffline } from "./useOffline";

type Props = { onClose: () => void; onSave: (token: string) => void };

export default function TokenModal({ onClose, onSave }: Props) {
  const { tr } = useLanguage();
  const offline = useOffline();
  const dialog = useRef<HTMLDialogElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const [value, setValue] = useState("");
  const token = value.trim();

  useLayoutEffect(() => {
    const el = dialog.current!;
    const field = input.current!;
    const opener = document.activeElement;
    const overflow = document.body.style.overflow;
    el.showModal();
    document.body.style.overflow = "hidden";
    field.focus();
    return () => {
      field.value = "";
      el.close();
      document.body.style.overflow = overflow;
      if (opener instanceof HTMLElement && opener.isConnected) {
        const target = opener.matches(":disabled")
          ? document.querySelector<HTMLInputElement>("[autocomplete=current-password]")
          : opener;
        target?.focus({ preventScroll: true });
      }
    };
  }, []);

  useLayoutEffect(() => {
    // Disabling the focused submit button can move focus to the document body.
    if (offline && !dialog.current?.querySelector(":enabled:focus")) input.current?.focus();
  }, [offline]);

  function cancel() {
    setValue("");
    onClose();
  }

  return (
    <dialog
      ref={dialog}
      aria-label={tr("connectToJewelApi")}
      className="j-card m-auto max-h-[90dvh] w-[min(460px,calc(100vw-40px))] max-w-none overflow-auto p-0 text-[var(--text)] backdrop:bg-slate-950/50 backdrop:backdrop-blur-sm"
      onCancel={(event) => {
        event.preventDefault();
        cancel();
      }}
      onKeyDown={(event) => {
        if (event.key === "Escape") {
          event.preventDefault();
          cancel();
          return;
        }
        if (event.key !== "Tab") return;
        const controls = event.currentTarget.querySelectorAll<HTMLElement>("button:enabled, input:enabled");
        const first = controls[0];
        const last = controls[controls.length - 1];
        if (event.target === (event.shiftKey ? first : last)) {
          event.preventDefault();
          (event.shiftKey ? last : first).focus();
        }
      }}
    >
      <header className="j-divider flex items-center justify-between gap-2 border-b py-2.5 pl-6 pr-3">
        <h2 className="text-[17px] font-bold">{tr("connectToJewelApi")}</h2>
        <button type="button" aria-label={tr("close")} className="j-muted size-11 shrink-0 text-xl" onClick={cancel}>
          ×
        </button>
      </header>
      <form
        onSubmit={(event) => {
          event.preventDefault();
          if (offline || navigator.onLine === false) return;
          if (token) onSave(token);
        }}
      >
        <div className="space-y-3 p-6">
          <p className="j-muted text-sm">{tr("enterTheBearerTokenGeneratedDuringDeployment")}</p>
          <input
            ref={input}
            className="j-input min-h-11 font-mono text-base sm:text-xs"
            type="password"
            autoComplete="off"
            aria-label={tr("deploymentToken")}
            placeholder={tr("deploymentToken")}
            value={value}
            onChange={(event) => setValue(event.target.value)}
          />
          {offline && (
            <p role="status" data-login-offline className="text-sm text-[var(--warn)]">
              {tr("loginOffline")}
            </p>
          )}
        </div>
        <footer className="j-divider flex flex-wrap justify-end gap-2 border-t px-6 py-3.5">
          <button type="button" className="j-btn min-h-11 min-w-11" onClick={cancel}>
            {tr("cancel")}
          </button>
          <button type="submit" className="j-btn j-btn-primary min-h-11 min-w-11" disabled={offline || !token}>
            {tr("saveAndConnect")}
          </button>
        </footer>
      </form>
    </dialog>
  );
}
