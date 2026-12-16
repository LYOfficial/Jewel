// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useEffect, useState } from "react";
import { ApiError, asError, useFeedback, useLanguage } from "../i18n";

type Api = <T>(url: string, init?: RequestInit) => Promise<T>;
type User = { id: string; username: string };
export type Grant = { user_id: string; manage: boolean; operate: boolean; can_use: boolean; deploy: boolean };
type Permissions = { items: Grant[]; users: User[] };
const empty = { user_id: "", manage: false, operate: false, can_use: false, deploy: false };

export function MemberForm({ api, refresh }: { api: Api; refresh: () => Promise<void> }) {
  const { tr } = useLanguage();
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useFeedback();
  async function create() {
    if (busy || !window.isSecureContext) return;
    setBusy(true);
    setError("");
    try {
      const result = await api<{ initial_password: string }>("/api/v1/admin/members", {
        method: "POST",
        body: JSON.stringify({ username }),
      });
      setPassword(result.initial_password);
      await refresh();
    } catch (e) {
      setError(asError(e));
    } finally {
      setBusy(false);
    }
  }
  return (
    <section className="j-card mb-4 space-y-3 p-4 text-sm">
      <h2 className="font-bold">{tr("addMember")}</h2>
      {password ? (
        <div className="space-y-2" role="status">
          <p>{tr("memberPasswordOnce", username)}</p>
          <code className="block select-all break-all rounded-lg bg-[var(--bg2)] p-3">{password}</code>
          <button
            className="j-btn j-btn-sm"
            onClick={() => {
              setPassword("");
              setUsername("");
            }}
          >
            {tr("close")}
          </button>
        </div>
      ) : (
        <form
          className="flex flex-wrap items-center gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            void create();
          }}
        >
          <input
            aria-label={tr("username")}
            placeholder={tr("username")}
            autoComplete="off"
            className="j-input min-w-0 flex-1"
            required
            minLength={3}
            maxLength={100}
            pattern="[A-Za-z0-9._\-]+"
            value={username}
            disabled={busy}
            onChange={(e) => setUsername(e.target.value)}
          />
          <button className="j-btn j-btn-sm j-btn-primary" disabled={busy || !window.isSecureContext}>
            {tr("createMember")}
          </button>
        </form>
      )}
      {!window.isSecureContext && <p>{tr("memberHttps")}</p>}
      {error && (
        <p role="alert" className="text-[var(--bad)]">
          {error}
        </p>
      )}
    </section>
  );
}

export function ServerAccess({ api, id, role, admin }: { api: Api; id: string; role: string; admin: boolean }) {
  const { tr } = useLanguage();
  const [data, setData] = useState<Permissions>();
  const [draft, setDraft] = useState(empty);
  const [busy, setBusy] = useState(false);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useFeedback();
  const url = `/api/v1/servers/${encodeURIComponent(id)}/permissions`;
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    api<Permissions>(url, { signal })
      .then((rows) => {
        if (!signal.aborted) setData(rows);
      })
      .catch((e) => {
        if (!signal.aborted) setError(asError(e));
      });
    return () => controller.abort();
  }, [api, url, setError]);
  const existing = data?.items.find((g) => g.user_id === draft.user_id);
  const choices = [
    ["manage", "grantManage"],
    ["operate", "grantOperate"],
    ...(role === "worker" ? [["can_use", "grantUse"] as const] : [["deploy", "grantDeploy"] as const]),
  ] as const;
  async function save(grant: Grant) {
    if (!data || busy || !grant.user_id) return;
    setBusy(true);
    setSaved(false);
    setError("");
    try {
      const result = await api<Grant>(url, { method: "POST", body: JSON.stringify(grant) });
      const items = data.items.filter((row) => row.user_id !== grant.user_id);
      if (choices.some(([key]) => result[key])) items.push(result);
      setDraft(result);
      setData({ ...data, items });
      setSaved(true);
    } catch (e) {
      setError(asError(e));
    } finally {
      setBusy(false);
    }
  }
  return (
    <section className="space-y-3 rounded-lg bg-[var(--bg2)] p-3 text-xs">
      <p className="text-[var(--muted)]">{tr("grantHint")}</p>
      {data ? (
        data.users.length ? (
          <>
            <select
              className="j-input"
              aria-label={tr("grantMember")}
              disabled={busy}
              value={draft.user_id}
              onChange={(e) => {
                const user_id = e.target.value;
                setDraft(data.items.find((g) => g.user_id === user_id) ?? { ...empty, user_id });
                setError("");
                setSaved(false);
              }}
            >
              <option value="">{tr("grantMember")}</option>
              {data.users.map((u) => (
                <option key={u.id} value={u.id}>
                  @{u.username}
                  {data.items.some((g) => g.user_id === u.id) ? ` · ${tr("hasAccess")}` : ""}
                </option>
              ))}
            </select>
            {draft.user_id && (
              <fieldset className="space-y-2" disabled={busy || (!admin && !!existing?.manage)}>
                {choices.map(([key, label]) => (
                  <label key={key} className="flex items-start gap-2">
                    <input
                      type="checkbox"
                      className="mt-0.5"
                      disabled={key === "manage" && !admin}
                      checked={draft[key]}
                      onChange={(e) => {
                        setDraft({ ...draft, [key]: e.target.checked });
                        setSaved(false);
                      }}
                    />
                    {tr(label)}
                  </label>
                ))}
                <div className="flex flex-wrap gap-2">
                  <button className="j-btn j-btn-sm j-btn-primary" onClick={() => void save(draft)}>
                    {tr("saveChanges")}
                  </button>
                  {existing && (
                    <button
                      className="j-btn j-btn-sm j-btn-danger"
                      onClick={() => void save({ ...empty, user_id: draft.user_id })}
                    >
                      {tr("revokeServer")}
                    </button>
                  )}
                </div>
              </fieldset>
            )}
          </>
        ) : (
          <p>
            {tr("noGrantMembers")}{" "}
            {admin && (
              <a className="underline" href="#/admin">
                {tr("addMember")}
              </a>
            )}
          </p>
        )
      ) : (
        !error && <p>{tr("loadingDetails")}</p>
      )}
      {saved && (
        <p role="status" className="text-[var(--ok)]">
          {tr("grantSaved")}
        </p>
      )}
      {error && (
        <p role="alert" className="text-[var(--bad)]">
          {error}
        </p>
      )}
    </section>
  );
}

type Target = { id: string; name: string; status: string; region: string };
type Binding = { server_id: string; deployment_id?: string | null; require_approval: boolean };
// Match SQLite trim() and NOCASE for the scheduler's free-form region labels.
const region = (host: Target) => host.region.replace(/^ +| +$/g, "");
const regionKey = (host: Target) => region(host).replace(/[A-Z]/g, (c) => c.toLowerCase());
const hostLabel = (host: Target) => (region(host) ? `${host.name} · ${region(host)}` : host.name);
export function ReleaseTarget({
  api,
  run,
  targets,
  bindable,
  workers,
}: {
  api: Api;
  run: string;
  targets: Target[];
  bindable: boolean;
  workers: Target[];
}) {
  const { tr } = useLanguage();
  const url = `/api/v1/runs/${encodeURIComponent(run)}/release`;
  const [bound, setBound] = useState<Binding | null>();
  const [target, setTarget] = useState("");
  const [approval, setApproval] = useState(false);
  const selected = targets.find((t) => t.id === (bound?.server_id ?? target));
  const cross =
    selected && region(selected) ? workers.filter((w) => region(w) && regionKey(w) !== regionKey(selected)) : [];
  const [busy, setBusy] = useState(false);
  const [error, setError] = useFeedback();
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    api<Binding>(url, { signal })
      .then((row) => {
        if (!signal.aborted) setBound(row);
      })
      .catch((e) => {
        if (signal.aborted) return;
        if (e instanceof ApiError && e.status === 404) setBound(null);
        else if (!bindable && e instanceof ApiError && e.status === 403) return;
        else setError(asError(e));
      });
    return () => controller.abort();
  }, [api, url, setError, bindable]);
  async function bind() {
    if (!bindable || selected?.status !== "ready" || busy) return;
    setBusy(true);
    setError("");
    try {
      const result = await api<Binding>(url, {
        method: "POST",
        body: JSON.stringify({ server_id: target, require_approval: approval }),
      });
      setBound(result);
    } catch (e) {
      setError(e instanceof ApiError && e.status === 400 ? "releaseConfigRequired" : asError(e));
    } finally {
      setBusy(false);
    }
  }
  if (!error && (bound ? !selected : !bindable || bound === undefined)) return null;
  return (
    <section className="mt-4 space-y-2 text-sm [overflow-wrap:anywhere]">
      {bound
        ? selected &&
          (bound.deployment_id ? (
            <a
              className="font-semibold text-[var(--brand)]"
              href={`#/deploys/${encodeURIComponent(bound.deployment_id)}`}
            >
              {tr("deploymentHistoryLabel")} · {hostLabel(selected)} →
            </a>
          ) : (
            <p role="status">
              {tr(bound.require_approval ? "deployAfterApproval" : "deployAfterMerge", hostLabel(selected))}
            </p>
          ))
        : bound === null &&
          bindable && (
            <div className="flex flex-wrap items-center gap-2">
              <select
                className="j-input min-w-0 max-w-xs"
                aria-label={tr("selectDeployTarget")}
                value={target}
                disabled={busy}
                onChange={(e) => setTarget(e.target.value)}
              >
                <option value="">{tr("selectDeployTarget")}</option>
                {targets.map((t) => (
                  <option key={t.id} value={t.id} disabled={t.status !== "ready"}>
                    {hostLabel(t)}
                  </option>
                ))}
              </select>
              <label className="flex min-h-11 items-center gap-2">
                <input
                  type="checkbox"
                  className="size-4 shrink-0"
                  checked={approval}
                  disabled={busy}
                  onChange={(e) => setApproval(e.target.checked)}
                />
                {tr("requireDeploymentApproval")}
              </label>
              <button
                className="j-btn j-btn-sm"
                disabled={selected?.status !== "ready" || busy}
                onClick={() => void bind()}
              >
                {tr("bindDeployTarget")}
              </button>
            </div>
          )}
      {selected &&
        region(selected) &&
        (cross.length ? (
          <p role="status" className="rounded-lg border-l-2 border-[var(--warn)] bg-[var(--warn-soft)] px-3 py-2">
            {tr("crossRegionWorkers", cross.map(hostLabel).join(", "), hostLabel(selected))}
          </p>
        ) : (
          !workers.length &&
          bindable && (
            <p role="status" className="text-[var(--muted)]">
              {tr("preferWorkerRegion", region(selected))}
            </p>
          )
        ))}
      {error && (
        <p role="alert" className="text-[var(--bad)]">
          {error}
        </p>
      )}
    </section>
  );
}
