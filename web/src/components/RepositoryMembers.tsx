// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useEffect, useState, type FormEvent } from "react";
import { ApiError, useFeedback, useLanguage } from "../i18n";
import type { Api, Repository } from "./JewelApp";
import { CardHead, Field } from "./RunShared";

type Role = "read" | "write" | "admin" | "none";
type Member = { username: string; role: Role; inherited: Role };
type Roster = { revision: string; visibility: string; can_assign_admin: boolean; items: Member[] };
type Props = { api: Api; repo: Repository; onVisibility: (id: string, visibility: string) => void };

export default function RepositoryMembers({ api, repo, onVisibility }: Props) {
  const { tr, term } = useLanguage();
  const base = `/api/v1/repositories/${encodeURIComponent(repo.id)}`;
  const url = `${base}/members`;
  const [roster, setRoster] = useState<Roster>();
  const [visibilitySaved, setVisibilitySaved] = useState(false);
  const [version, reload] = useState(0);
  const [username, setUsername] = useState("");
  const [role, setRole] = useState<Role>("read");
  const [busy, setBusy] = useState(false);
  const [saved, setSaved] = useState("");
  const [error, setError] = useFeedback();
  const labels = { read: tr("readOnly"), write: tr("gitTokenWrite"), admin: term("admin"), none: tr("noneLabel") };
  const name = username.trim();
  const selected = roster?.items.find((item) => item.username === name);
  const locked = !roster?.can_assign_admin && selected?.role === "admin";
  const disabled = !roster || busy || !name || locked || role === selected?.role;

  useEffect(() => {
    const controller = new AbortController();
    api<Roster>(url, { signal: AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]) })
      .then((value) => {
        if (controller.signal.aborted) return;
        setRoster(value);
        onVisibility(repo.id, value.visibility);
      })
      .catch(() => {
        if (!controller.signal.aborted) setError("operationFailed");
      });
    return () => controller.abort();
  }, [api, url, version, setError, repo.id, onVisibility]);

  function select(value: string) {
    setUsername(value);
    setRole(roster?.items.find((item) => item.username === value.trim())?.role ?? "read");
    setError("");
    setSaved("");
    setVisibilitySaved(false);
  }

  async function changeVisibility(visibility: string) {
    if (busy || !roster?.can_assign_admin || visibility === roster.visibility) return;
    const prompt = tr("visibilityConfirm", `${repo.owner}/${repo.name}`, term(roster.visibility), term(visibility));
    if (!confirm(`${prompt}\n${tr(visibility === "private" ? "visibilityPrivate" : "visibilityShared")}`)) return;
    setBusy(true);
    setVisibilitySaved(false);
    setSaved("");
    setError("");
    try {
      const result = await api<Roster>(`${base}/visibility`, {
        method: "POST",
        body: JSON.stringify({ visibility, expected_revision: roster.revision }),
        signal: AbortSignal.timeout(15000),
      });
      if (result.visibility !== visibility || !result.revision || !Array.isArray(result.items)) throw new Error();
      setRoster(result);
      onVisibility(repo.id, result.visibility);
      setVisibilitySaved(true);
    } catch {
      setRoster(undefined);
      select("");
      setError("visibilityRefresh");
    } finally {
      setBusy(false);
    }
  }

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (disabled || !roster) return;
    const prompt = tr(
      "repoGrantConfirm",
      name,
      `${repo.owner}/${repo.name}`,
      labels[selected?.role ?? "none"],
      labels[role],
    );
    if (
      !confirm(role === "none" && selected ? `${prompt}\n${tr("repoInherited", labels[selected.inherited])}` : prompt)
    )
      return;
    setBusy(true);
    setError("");
    setSaved("");
    try {
      const result = await api<Roster>(url, {
        method: "POST",
        body: JSON.stringify({ username: name, role, expected_revision: roster.revision }),
        signal: AbortSignal.timeout(15000),
      });
      setRoster(result);
      select("");
      setSaved(name);
    } catch (e) {
      if (e instanceof ApiError && e.status === 404) {
        setError("repoGrantMissing");
      } else {
        setRoster(undefined);
        select("");
        setError("orgRefresh");
      }
    } finally {
      setBusy(false);
    }
  }

  return (
    <>
      {roster?.can_assign_admin && (
        <section
          id="repo-access"
          tabIndex={-1}
          aria-label={tr("visibility")}
          className="j-card mb-4 scroll-mt-20 text-sm"
        >
          <CardHead title={tr("visibility")} />
          <div className="grid gap-3 p-[18px]">
            <div className="grid grid-cols-3 gap-1 rounded-xl bg-[var(--bg2)] p-1 min-[620px]:w-96">
              {["private", "internal", "public"].map((value) => (
                <button
                  type="button"
                  key={value}
                  disabled={busy}
                  aria-pressed={roster.visibility === value}
                  className="min-h-11 rounded-lg text-[13px] font-semibold aria-pressed:bg-[var(--card)] aria-pressed:text-[var(--brand)] aria-pressed:shadow-sm"
                  onClick={() => void changeVisibility(value)}
                >
                  {term(value)}
                </button>
              ))}
            </div>
            <p className="j-muted text-xs leading-5">
              {tr(roster.visibility === "private" ? "visibilityPrivate" : "visibilityShared")}
            </p>
            {visibilitySaved && (
              <p role="status" className="text-[var(--ok)]">
                {tr("visibilitySaved", term(roster.visibility))}
              </p>
            )}
          </div>
        </section>
      )}
      <section
        id="repo-members"
        tabIndex={-1}
        aria-label={tr("repoMembers")}
        className="j-card scroll-mt-20 min-w-0 text-sm [overflow-wrap:anywhere]"
      >
        <CardHead title={tr("repoMembers")} />
        <form className="grid min-w-0 gap-3 p-[18px]" onSubmit={submit}>
          <p className="j-muted text-xs leading-5">{tr("repoGrantInfo")}</p>
          {roster ? (
            <>
              {roster.items.map((item) => (
                <button
                  type="button"
                  key={item.username}
                  className="flex min-h-11 flex-wrap items-center gap-2 border-b border-[var(--line2)] py-2 text-left"
                  disabled={busy || (!roster.can_assign_admin && item.role === "admin")}
                  aria-pressed={selected === item}
                  onClick={() => select(item.username)}
                >
                  <b className="mr-auto">@{item.username}</b>
                  <span className="j-muted text-xs">{tr("repoInherited", labels[item.inherited])}</span>
                  <span className="j-chip">{labels[item.role]}</span>
                </button>
              ))}
              <div className="grid min-w-0 gap-3 min-[821px]:grid-cols-2">
                <Field label={tr("username")}>
                  <input
                    className="j-input"
                    name="username"
                    value={username}
                    disabled={busy}
                    autoComplete="off"
                    autoCapitalize="none"
                    maxLength={100}
                    required
                    onChange={(e) => select(e.target.value)}
                  />
                </Field>
                <Field label={tr("role")}>
                  <select
                    className="j-input"
                    name="role"
                    value={role}
                    disabled={busy || locked}
                    onChange={(e) => setRole(e.target.value as Role)}
                  >
                    <option value="read">{labels.read}</option>
                    <option value="write">{labels.write}</option>
                    {(roster.can_assign_admin || locked) && <option value="admin">{labels.admin}</option>}
                    {selected && !locked && <option value="none">{tr("remove")}</option>}
                  </select>
                </Field>
              </div>
            </>
          ) : !error ? (
            <p role="status">{tr("loadingDetails")}</p>
          ) : null}
          {saved && (
            <p role="status" className="text-[var(--ok)]">
              {tr("orgSaved", saved)}
            </p>
          )}
          {error && (
            <p role="alert" className="text-[var(--bad)]">
              {error}
            </p>
          )}
          <div className="flex flex-wrap justify-end gap-2">
            <button
              type="button"
              className="j-btn"
              disabled={busy}
              onClick={() => {
                select("");
                setRoster(undefined);
                reload((n) => n + 1);
              }}
            >
              {tr("refresh")}
            </button>
            {roster && (
              <button type="submit" className="j-btn j-btn-primary" disabled={disabled}>
                {tr(role === "none" ? "remove" : "saveChanges")}
              </button>
            )}
          </div>
        </form>
      </section>
    </>
  );
}
