// SPDX-License-Identifier: GPL-3.0-or-later
import { useLayoutEffect, useRef, useState } from "react";
import { ApiError, asError, useFeedback, useLanguage } from "../i18n";
import { Icon } from "./Icon";

type Props = {
  api: <T>(url: string, options: RequestInit) => Promise<T>;
  url: string;
  branch: string;
  head: string;
  directory: string;
  rename?: string;
  existing?: boolean;
  paths?: string[];
  close: () => void;
  open: (path: string) => void;
};

export default function NewFile({ api, url, branch, head, directory, rename, existing, paths, close, open }: Props) {
  const { tr } = useLanguage();
  const dialog = useRef<HTMLDialogElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const pending = useRef<AbortController | null>(null);
  const [path, setPath] = useState(rename ?? (directory ? directory + "/" : ""));
  const [checkHead, setCheckHead] = useState(head);
  const action = tr(existing ? "renameFile" : rename ? "renameDraft" : "newFile");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useFeedback();
  useLayoutEffect(() => {
    const el = dialog.current!;
    el.showModal();
    input.current?.focus();
    input.current?.setSelectionRange(rename ? path.lastIndexOf("/") + 1 : path.length, path.length);
    return () => {
      pending.current?.abort();
      el.close();
    };
  }, []);

  async function prepare() {
    if (busy || !path || path === rename) return;
    if (paths?.some((p) => p === path || p.startsWith(path + "/") || path.startsWith(p + "/"))) {
      setError(new ApiError("file path is occupied", 409));
      return;
    }
    const controller = new AbortController();
    pending.current = controller;
    setBusy(true);
    setError("");
    try {
      await api(url + "/new-file", {
        method: "POST",
        body: JSON.stringify({ branch, expected_head: checkHead, initialize: !checkHead || undefined, path }),
        signal: controller.signal,
      });
      if (!controller.signal.aborted) open(path);
    } catch (reason) {
      if (!controller.signal.aborted) {
        const moved =
          reason instanceof ApiError && reason.code === "branch changed while editing"
            ? (reason.details as { current_head?: string })?.current_head
            : undefined;
        if (rename && moved) {
          setCheckHead(moved);
          setError("recheckDraftPath");
        } else setError(asError(reason));
        setBusy(false);
        input.current?.focus();
      }
    }
  }

  return (
    <dialog
      ref={dialog}
      aria-labelledby="new-file-title"
      onCancel={close}
      className="j-card m-auto max-h-[88dvh] w-[min(480px,94vw)] max-w-none overflow-auto text-[var(--text)] shadow-2xl backdrop:bg-slate-950/50 backdrop:backdrop-blur-sm"
    >
      <header className="j-card-head">
        <Icon name="file" size={18} />
        <h2 id="new-file-title" className="shrink-0 font-bold">
          {action}
        </h2>
        <code className="j-muted ml-auto truncate text-xs" title={branch}>
          {branch}
        </code>
        {checkHead && <code className="j-chip">{checkHead.slice(0, 8)}</code>}
      </header>
      <form
        className="space-y-3 p-4 text-sm"
        onSubmit={(e) => {
          e.preventDefault();
          void prepare();
        }}
      >
        <label className="block font-semibold">
          {tr("workspacePath")}
          <input
            className="j-input mt-2 min-h-11 font-mono text-sm font-normal"
            ref={input}
            spellCheck={false}
            autoComplete="off"
            autoCapitalize="none"
            placeholder="docs/README.md"
            maxLength={1024}
            aria-describedby="new-file-hint"
            aria-invalid={!!error}
            value={path}
            readOnly={busy}
            onChange={(e) => {
              setError("");
              setPath(e.target.value);
            }}
          />
        </label>
        <p id="new-file-hint" className="j-muted text-xs">
          {tr("newFileHint")}
        </p>
        {error && (
          <p role="alert" className="text-[var(--bad)]">
            {error}
          </p>
        )}
        <footer className="flex justify-end gap-2 pt-2">
          <button className="j-btn min-h-11" type="button" onClick={close}>
            {tr("cancel")}
          </button>
          <button
            className="j-btn j-btn-primary min-h-11"
            disabled={busy || path === rename || !path.trim() || path.endsWith("/")}
          >
            {!rename && <Icon name="plus" size={16} />}
            {action}
          </button>
        </footer>
      </form>
    </dialog>
  );
}
