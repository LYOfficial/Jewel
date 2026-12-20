// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useEffect, useRef, useState, type FormEvent } from "react";
import { ApiError, MessageError, useLanguage } from "../i18n";
import { validRepositories } from "./dashboardRead";
import type { Api, Repository } from "./JewelApp";
import { CardHead, Field } from "./RunShared";
import { sessionToken } from "./session";

type RecordOnly = Pick<Repository, "id" | "owner" | "name" | "default_branch" | "visibility" | "created_at">;
type Failure = "conflict" | "invalid" | "forbidden" | "unknown" | "sessionChanged";
type Props = { repo: Repository; api: Api; onRenamed: (next: Repository) => void };

function validName(name: string) {
  return (
    /^[a-zA-Z0-9_][a-zA-Z0-9._-]{0,99}$/.test(name) &&
    !name.includes("..") &&
    !/\.(?:git)?$/i.test(name) &&
    !/^(?:aux|con|prn|nul|com\d|lpt\d)(?:\.|$)/i.test(name)
  );
}

function validReceipt(value: RecordOnly, repo: Repository, name: string) {
  return (
    value?.id === repo.id &&
    value.owner === repo.owner &&
    value.name === name &&
    value.created_at === repo.created_at &&
    value.default_branch === repo.default_branch &&
    value.visibility === repo.visibility &&
    Object.keys(value).length === 6
  );
}

export default function RepositoryRename({ repo, api, onRenamed }: Props) {
  const { tr, diagnostic } = useLanguage();
  const form = useRef<HTMLFormElement>(null);
  const [draft, edit] = useState("");
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<Failure>();
  const [checked, setChecked] = useState(false);
  const [moved, setMoved] = useState<"saved" | "other">();
  const valid = validName(draft) && draft.toLowerCase() !== repo.name.toLowerCase();
  const canSubmit = valid && !busy && !failure && moved !== "other";
  const locked = busy || (!!failure && !(checked && (failure === "conflict" || failure === "invalid")));
  const dirty = !!draft;
  const current = `${repo.owner}/${repo.name}`;
  const target = `${repo.owner}/${draft}`;
  const discard = tr("discardUncommittedChanges");

  useEffect(() => {
    if (!dirty) return;
    const guard = (event: Event) => {
      if (!event.defaultPrevented && (busy || !window.confirm(discard))) event.preventDefault();
    };
    const unload = (event: BeforeUnloadEvent) => {
      event.preventDefault();
      event.returnValue = true;
    };
    window.addEventListener("jewel:before-route", guard);
    window.addEventListener("beforeunload", unload);
    return () => {
      window.removeEventListener("jewel:before-route", guard);
      window.removeEventListener("beforeunload", unload);
    };
  }, [dirty, busy, discard]);

  // A failed or incomplete write is never replayed. Only a fresh, permission-bearing
  // list can distinguish a lost receipt from another repository occupying the name.
  async function run(write: boolean) {
    if (busy || (write && !canSubmit)) return;
    const hash = location.hash;
    setBusy(true);
    setChecked(false);
    try {
      const session = sessionToken();
      function samePage() {
        if (!session || sessionToken() !== session) throw new MessageError("sessionChanged");
        return form.current?.isConnected && location.hash === hash;
      }
      if (!samePage()) return;
      let next: Repository | undefined;
      if (write) {
        try {
          const signal = AbortSignal.timeout(15000);
          const receipt = await api<RecordOnly>(
            `/api/v1/repositories/${encodeURIComponent(repo.owner)}/${encodeURIComponent(repo.name)}/rename`,
            {
              method: "POST",
              body: JSON.stringify({ repository_id: repo.id, new_name: draft }),
              signal,
              redirect: "error",
            },
            200,
          );
          signal.throwIfAborted();
          if (validReceipt(receipt, repo, draft)) next = { ...repo, name: draft };
          else setFailure("unknown");
        } catch (error) {
          if (error instanceof MessageError && error.key === "sessionChanged") throw error;
          const status = error instanceof ApiError ? error.status : 0;
          if (status === 409) setFailure("conflict");
          else if (status === 400) setFailure("invalid");
          else if (status === 403) setFailure("forbidden");
          else setFailure("unknown");
        }
      }
      if (!samePage()) return;
      if (!next) {
        const signal = AbortSignal.timeout(15000);
        const list = await api<{ items: Repository[] }>("/api/v1/repositories", { signal, cache: "no-store" }, 200);
        signal.throwIfAborted();
        if (!samePage() || !validRepositories(list?.items)) return;
        const found = list.items.find((item) => item.id === repo.id);
        if (!found || found.owner !== repo.owner || found.created_at !== repo.created_at || !found.project_access)
          return;
        if (found.name === repo.name) {
          setChecked(true);
          return;
        }
        if (
          !validName(found.name) ||
          found.name.toLowerCase() === repo.name.toLowerCase() ||
          list.items.some(
            (r) =>
              r.id !== repo.id &&
              r.owner.toLowerCase() === repo.owner.toLowerCase() &&
              r.name.toLowerCase() === found.name.toLowerCase(),
          )
        )
          return;
        next = found;
      }
      onRenamed(next);
      setFailure(undefined);
      setMoved(next.name === draft ? "saved" : "other");
      if (next.name === draft) edit("");
    } catch (error) {
      if (error instanceof MessageError && error.key === "sessionChanged") setFailure("sessionChanged");
      else setFailure((previous) => previous ?? "unknown");
    } finally {
      setBusy(false);
    }
  }

  function submit(event: FormEvent) {
    event.preventDefault();
    if (!canSubmit) return;
    if (window.confirm(`${tr("renameConfirm", current, target)}\n${tr("renameImpact")}`)) void run(true);
  }

  return (
    <form
      ref={form}
      id="repo-rename"
      aria-label={tr("renameRepository")}
      tabIndex={-1}
      className="j-card scroll-mt-20"
      onSubmit={submit}
    >
      <CardHead title={tr("renameRepository")} />
      <div className="space-y-3 p-[18px] text-sm">
        {moved && (
          <div role="status" className="space-y-1 rounded-lg bg-[var(--bg2)] p-3">
            <p>{tr(moved === "saved" ? "renameSaved" : "renameOther", current)}</p>
            <code className="select-all">{`git remote set-url origin ${location.origin}/git/${current}.git`}</code>
          </div>
        )}
        <p id="rename-impact" className="text-[var(--muted)]">
          {tr("renameImpact")}
        </p>
        <div className="flex flex-wrap items-end gap-2">
          <div className="min-w-0 flex-[1_1_16rem]">
            <Field label={tr("newRepositoryName")}>
              <input
                className="j-input font-mono max-[821px]:min-h-11 max-[821px]:text-base"
                value={draft}
                placeholder={repo.name}
                autoComplete="off"
                autoCapitalize="none"
                spellCheck={false}
                required
                readOnly={locked}
                aria-invalid={dirty && !valid}
                aria-describedby="rename-impact rename-validation rename-feedback"
                onChange={(event) => {
                  edit(event.target.value);
                  setFailure(undefined);
                  setMoved(undefined);
                }}
              />
            </Field>
          </div>
          {failure ? (
            failure !== "sessionChanged" && (
              <button
                type="button"
                className="j-btn max-[821px]:min-h-11"
                disabled={busy}
                onClick={() => void run(false)}
              >
                {tr("renameCheck")}
              </button>
            )
          ) : (
            <button type="submit" className="j-btn j-btn-danger max-[821px]:min-h-11" disabled={!canSubmit}>
              {tr("renameRepository")}
            </button>
          )}
        </div>
        <p
          id="rename-validation"
          aria-live="polite"
          className={dirty && !valid ? "text-[var(--bad)]" : "text-[var(--muted)]"}
        >
          {valid ? <bdi className="font-mono">{`${current} → ${target}`}</bdi> : tr("renameInvalid")}
        </p>
        <div id="rename-feedback">
          {busy ? (
            <p role="status">{tr("loadingDetails")}</p>
          ) : (
            failure && (
              <div role="alert" className="text-[var(--bad)]">
                {failure === "conflict" && <p>{diagnostic("repository_rename_conflict")}</p>}
                {failure === "invalid" && <p>{diagnostic("invalid value: repository name")}</p>}
                {failure === "forbidden" && <p>{tr("superAdministratorAccessRequired")}</p>}
                {failure === "sessionChanged" ? (
                  <p>{tr("sessionChanged")}</p>
                ) : (
                  <>
                    {checked && <p>{tr("renameCurrent", current)}</p>}
                    {(!checked || failure === "unknown") && <p>{tr("renameUnconfirmed")}</p>}
                  </>
                )}
              </div>
            )
          )}
        </div>
      </div>
    </form>
  );
}
