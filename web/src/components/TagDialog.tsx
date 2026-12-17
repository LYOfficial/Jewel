// SPDX-License-Identifier: GPL-3.0-or-later
import { useLayoutEffect, useRef, useState } from "react";
import { ApiError, asError, useFeedback, useLanguage } from "../i18n";
import type { Api, Repository } from "./JewelApp";
import { Field } from "./RunShared";
import { useResource } from "./useResource";

type Target = { name: string; object_id: string };
type Props = {
  api: Api;
  base: string;
  repo: Repository;
  target?: Target;
  close: (receipt?: Target) => void;
};

export default function TagDialog({ api, base, repo, target, close }: Props) {
  const { tr } = useLanguage();
  const dialog = useRef<HTMLDialogElement>(null);
  const [revision, refresh] = useState(0);
  const branches = useResource<{ items: (Target & { subject: string })[] }>(
    api,
    target ? undefined : `${base}/branches`,
    revision,
  );
  const [branch, setBranch] = useState(repo.default_branch);
  const selected = branches.value?.items.find((b) => b.name === branch);
  const [name, setName] = useState("");
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);
  const [stale, setStale] = useState(false);
  const [error, setError] = useFeedback();
  const title = tr(target ? "deleteTag" : "createTag");
  const bytes = (text: string) => new TextEncoder().encode(text).length;
  const invalid = target
    ? name !== target.name
    : !selected || !name.trim() || name !== name.trim() || bytes(name) > 128 || bytes(message) > 4096;
  useLayoutEffect(() => {
    const el = dialog.current!;
    el.showModal();
    return () => el.close();
  }, []);
  async function submit() {
    if (busy || stale || invalid) return;
    setBusy(true);
    setError(null);
    const body = target
      ? { action: "delete", name: target.name, expected_object: target.object_id }
      : {
          action: "create",
          name,
          branch,
          expected_head: selected?.object_id,
          message: message.trim() ? message : undefined,
        };
    try {
      const receipt = await api<Target>(`${base}/tags`, { method: "POST", body: JSON.stringify(body) });
      close(receipt);
    } catch (reason) {
      setBusy(false);
      if (reason instanceof ApiError && reason.status === 409) {
        setStale(true);
        setError(target ? "tagDeleteConflict" : "tagCreateConflict");
      } else if (reason instanceof ApiError && reason.status === 400) setError("tagInvalid");
      else if (reason instanceof ApiError && reason.status === 403) setError("accessDenied");
      else if (reason instanceof ApiError && reason.status === 422) setError("operationFailed");
      else setError(asError(reason));
    }
  }
  return (
    <dialog
      ref={dialog}
      aria-labelledby="tag-title"
      onCancel={(e) => {
        e.preventDefault();
        if (!busy) close();
      }}
      className="j-card m-auto max-h-[88dvh] w-[min(480px,94vw)] max-w-none overflow-auto text-[var(--text)] shadow-2xl backdrop:bg-slate-950/50 backdrop:backdrop-blur-sm"
    >
      <header className="j-card-head">
        <h2 id="tag-title" className="shrink-0 font-bold">
          {title}
        </h2>
        <span className="j-muted ml-auto truncate text-xs">
          {repo.owner}/{repo.name}
        </span>
      </header>
      <form
        className="space-y-3 p-4 text-sm"
        onSubmit={(e) => {
          e.preventDefault();
          void submit();
        }}
      >
        {target && (
          <div className="space-y-2 rounded-xl bg-[var(--warn-soft)] p-3">
            <b className="block break-all">{target.name}</b>
            <code className="block break-all text-xs">{target.object_id}</code>
            <p>{tr("tagDeleteHint")}</p>
          </div>
        )}
        <Field label={tr(target ? "tagConfirm" : "tagName")}>
          <input
            className="j-input min-h-11 font-mono"
            autoFocus
            autoComplete="off"
            autoCapitalize="none"
            spellCheck={false}
            maxLength={target?.name.length ?? 128}
            placeholder={target ? undefined : "v1.0.0"}
            value={name}
            disabled={busy}
            onChange={(e) => setName(e.target.value)}
          />
        </Field>
        {!target && (
          <>
            <Field label={tr("sourceBranch")}>
              <select
                className="j-input min-h-11"
                value={selected?.name ?? ""}
                disabled={busy || !branches.value?.items.length}
                onChange={(e) => setBranch(e.target.value)}
              >
                <option disabled value="">
                  {tr(
                    branches.value ? (branches.value.items.length ? "selectBranch" : "noBranches") : "loadingBranches",
                  )}
                </option>
                {branches.value?.items.map((b) => (
                  <option key={b.name} value={b.name}>
                    {b.name}
                  </option>
                ))}
              </select>
            </Field>
            {selected && (
              <div className="rounded-xl bg-[var(--bg2)] p-3 text-xs">
                <code className="block break-all">{selected.object_id}</code>
                <p className="j-muted mt-1 truncate">{selected.subject}</p>
              </div>
            )}
            <Field label={tr("tagMessage")}>
              <textarea
                className="j-input min-h-20 py-2"
                maxLength={4096}
                disabled={busy}
                value={message}
                onChange={(e) => setMessage(e.target.value)}
              />
            </Field>
            <p className="j-muted text-xs">
              <span className="j-chip">{tr(message.trim() ? "annotatedTag" : "lightweightTag")}</span>{" "}
              {tr("tagLimits", bytes(name), bytes(message))}
            </p>
          </>
        )}
        {(error || branches.error) && (
          <p role="alert" className="text-[var(--bad)]">
            {error || branches.error}
          </p>
        )}
        <footer className="flex flex-wrap justify-end gap-2 pt-2">
          {!target && (
            <button
              className="j-btn mr-auto min-h-11"
              type="button"
              disabled={busy}
              onClick={() => {
                setStale(false);
                setError(null);
                refresh(revision + 1);
              }}
            >
              {tr("refresh")}
            </button>
          )}
          <button className="j-btn min-h-11" type="button" disabled={busy} onClick={() => close()}>
            {tr("cancel")}
          </button>
          <button
            className={`j-btn min-h-11 ${target ? "j-btn-danger" : "j-btn-primary"}`}
            disabled={busy || stale || invalid}
          >
            {busy ? tr("working") : title}
          </button>
        </footer>
      </form>
    </dialog>
  );
}
