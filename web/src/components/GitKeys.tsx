// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useState } from "react";
import { asError, useFeedback, useLanguage } from "../i18n";
import type { Api } from "./JewelApp";
import { CardHead, Field } from "./RunShared";
import { useResource } from "./useResource";

type GitKey = { id: string; title: string; fingerprint: string };
const endpoint = "/api/v1/git-keys";

export default function GitKeys({ api, enabled }: { api: Api; enabled: boolean }) {
  const { tr } = useLanguage();
  const [revision, refresh] = useState(0);
  const keys = useResource<{ items: GitKey[] }>(api, endpoint, revision);
  const [adding, setAdding] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useFeedback();

  async function change(key?: GitKey, form?: FormData) {
    if (busy || !keys.value || (key && !confirm(tr("removeKeyPrompt", key.title)))) return;
    const public_key = String(form?.get("public_key") ?? "").trim();
    if (form && !/^ssh-ed25519 [A-Za-z0-9+/=]+(?: [^\r\n]*)?$/.test(public_key)) {
      setError("pasteOnePublicKeyLineBeginningWith");
      return;
    }
    setBusy(true);
    setError("");
    try {
      await api(key ? `${endpoint}/${key.id}/remove` : endpoint, {
        method: "POST",
        body: form ? JSON.stringify({ title: form.get("title"), public_key }) : undefined,
      });
      setAdding(false);
      refresh((n) => n + 1);
    } catch (e) {
      setError(asError(e));
    } finally {
      setBusy(false);
    }
  }
  return (
    <section className="j-card min-w-0" aria-label={tr("sshPublicKeys")}>
      <CardHead title={tr("sshPublicKeys")} />
      <div className="space-y-3 p-[18px] text-sm">
        <div className="flex flex-wrap items-center gap-3">
          <span className="flex-1 text-[var(--muted)]">
            {enabled ? tr("cloneAndPushRepositoriesWithEdPublic") : tr("gitSshIsDisabledOnThisInstance")}
          </span>
          {!adding && keys.value && (
            <button
              className="j-btn j-btn-sm"
              disabled={busy}
              onClick={() => {
                setError("");
                setAdding(true);
              }}
            >
              {tr("addPublicKey")}
            </button>
          )}
        </div>
        {keys.error ? (
          <div className="flex flex-wrap items-center justify-between gap-2">
            <p role="alert" className="text-[var(--bad)]">
              {keys.error}
            </p>
            <button className="j-btn j-btn-sm" onClick={() => refresh((n) => n + 1)}>
              {tr("retry")}
            </button>
          </div>
        ) : !keys.value ? (
          <p role="status">{tr("loadingDetails")}</p>
        ) : null}
        {keys.value?.items.map((key) => (
          <div className="flex items-center gap-3 border-t border-[var(--line2)] pt-3" key={key.id}>
            <div className="min-w-0 flex-1 break-all">
              <b>{key.title}</b>
              <div className="mt-1 font-mono text-xs text-[var(--muted)]">{key.fingerprint}</div>
            </div>
            <button className="j-btn j-btn-sm" disabled={busy || adding} onClick={() => void change(key)}>
              {tr("remove")}
            </button>
          </div>
        ))}
        {adding && (
          <form
            className="space-y-3"
            onSubmit={(event) => {
              event.preventDefault();
              void change(undefined, new FormData(event.currentTarget));
            }}
          >
            <Field label={tr("keyName")}>
              <input name="title" className="j-input" required maxLength={80} placeholder={tr("exampleWorkComputer")} />
            </Field>
            <Field label={tr("edPublicKey")}>
              <textarea
                name="public_key"
                className="j-input font-mono text-xs"
                rows={3}
                required
                maxLength={4096}
                placeholder="ssh-ed25519 AAAA…"
              />
            </Field>
            <div className="flex justify-end gap-2">
              <button
                type="button"
                className="j-btn j-btn-sm"
                disabled={busy}
                onClick={() => {
                  setAdding(false);
                  setError("");
                }}
              >
                {tr("cancel")}
              </button>
              <button className="j-btn j-btn-sm j-btn-primary" disabled={busy}>
                {tr("savePublicKey")}
              </button>
            </div>
          </form>
        )}
        {error && (
          <p role="alert" className="text-[var(--bad)]">
            {error}
          </p>
        )}
      </div>
    </section>
  );
}
