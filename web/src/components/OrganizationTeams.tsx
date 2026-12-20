// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useEffect, useId, useRef, useState, type FormEvent } from "react";
import { ApiError, useFeedback, useLanguage } from "../i18n";
import type { Api } from "./JewelApp";

type Grant = { repository_id: string; role: "read" | "write" };
type Team = { id: string; name: string; user_ids: string[]; grants: Grant[] };
type Teams = {
  revision: string;
  members: { user_id: string; username: string }[];
  repositories: { id: string; name: string }[];
  items: Team[];
};
type Props = {
  api: Api;
  org: { id: string; slug: string };
  busy: boolean;
  setBusy: (value: boolean) => void;
};

const empty: Team = { id: "", name: "", user_ids: [], grants: [] };
const present = (value: unknown) => typeof value === "string" && !!value.trim();
const validName = (name: string) =>
  present(name) && /^[a-zA-Z0-9_.-]{1,100}$/.test(name) && name !== "." && name !== "..";

// PUT replaces both lists. Never edit a partial snapshot or silently drop an unknown grant.
function validTeams(data: Teams) {
  if (
    !present(data?.revision) ||
    !Array.isArray(data.members) ||
    !data.members.every((m) => present(m?.user_id) && present(m.username)) ||
    !Array.isArray(data.repositories) ||
    !data.repositories.every((r) => present(r?.id) && present(r.name)) ||
    !Array.isArray(data.items)
  )
    return false;
  const users = new Set(data.members.map((m) => m.user_id));
  const repos = new Set(data.repositories.map((r) => r.id));
  return (
    users.size === data.members.length &&
    repos.size === data.repositories.length &&
    data.items.every(
      (team) =>
        present(team?.id) &&
        validName(team.name) &&
        Array.isArray(team.user_ids) &&
        team.user_ids.every((id) => users.has(id)) &&
        new Set(team.user_ids).size === team.user_ids.length &&
        Array.isArray(team.grants) &&
        team.grants.every((g) => repos.has(g?.repository_id) && (g.role === "read" || g.role === "write")) &&
        new Set(team.grants.map((g) => g.repository_id)).size === team.grants.length,
    ) &&
    new Set(data.items.map((team) => team.id)).size === data.items.length &&
    new Set(data.items.map((team) => team.name.toLowerCase())).size === data.items.length
  );
}

export default function OrganizationTeams({ api, org, busy, setBusy }: Props) {
  const { tr } = useLanguage();
  const hintId = useId();
  const url = `/api/v1/admin/organizations/${encodeURIComponent(org.id)}/teams`;
  const [request, reload] = useState({ name: "" });
  const [data, setData] = useState<Teams>();
  const [draft, setDraft] = useState(empty);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useFeedback();
  const mutation = useRef<AbortController | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]);
    api<Teams>(url, { signal, cache: "no-store" }, 200)
      .then((rows) => {
        signal.throwIfAborted();
        if (!validTeams(rows)) throw new Error();
        setData(rows);
        setDraft(rows.items.find((team) => team.name === request.name) ?? rows.items[0] ?? empty);
      })
      .catch(() => {
        if (!controller.signal.aborted) setError("teamReadFailed");
      });
    return () => {
      controller.abort();
      mutation.current?.abort();
    };
  }, [api, url, request, setError]);

  const users = new Set(draft.user_ids);
  const grants = new Map(draft.grants.map((grant) => [grant.repository_id, grant.role]));
  const existing = data?.items.find((team) => team.id === draft.id);
  const duplicate = !draft.id && data?.items.some((team) => team.name.toLowerCase() === draft.name.toLowerCase());
  const invalid = !validName(draft.name) || !!duplicate;
  function matches(team: Team) {
    return (
      team.name === draft.name &&
      team.user_ids.length === users.size &&
      team.user_ids.every((id) => users.has(id)) &&
      team.grants.length === grants.size &&
      team.grants.every((g) => grants.get(g.repository_id) === g.role)
    );
  }
  const disabled = busy || !data || invalid || (existing && matches(existing));

  function edit(next: Team) {
    setSaved(false);
    setDraft(next);
  }

  async function save(event: FormEvent) {
    event.preventDefault();
    if (disabled || !data || mutation.current) return;
    const writes = draft.grants.filter((g) => g.role === "write").length;
    if (!confirm(tr("teamConfirm", org.slug, draft.name, users.size, grants.size - writes, writes))) return;
    const controller = new AbortController();
    mutation.current = controller;
    setBusy(true);
    setSaved(false);
    try {
      const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]);
      const body = JSON.stringify({
        expected_revision: data.revision,
        team_id: draft.id || null,
        name: draft.name,
        user_ids: draft.user_ids,
        grants: draft.grants.map(({ repository_id, role }) => ({ repository_id, role })),
      });
      const result = await api<Teams>(url, { method: "PUT", signal, body }, 200);
      signal.throwIfAborted();
      if (!validTeams(result) || result.revision === data.revision) throw new Error();
      const team = result.items.find((item) => item.name === draft.name);
      if (!team || !matches(team) || (draft.id ? team.id !== draft.id : data.items.some((t) => t.id === team.id)))
        throw new Error();
      // The server sorts the roster and replaces exactly one team under the same revision.
      const rest = (rows: Teams) =>
        JSON.stringify([rows.members, rows.repositories, rows.items.filter((item) => item.id !== team.id)]);
      if (rest(result) !== rest(data)) throw new Error();
      setData(result);
      setDraft(team);
      setSaved(true);
    } catch (e) {
      if (controller.signal.aborted) return;
      // A lost response may mean the write committed. Only a fresh GET can unlock editing.
      setData(undefined);
      if (e instanceof ApiError && e.status === 409) setError("teamChanged");
      else if (e instanceof ApiError && e.status >= 400 && e.status < 500 && e.status !== 408) setError("teamRejected");
      else setError("teamUnknown");
    } finally {
      mutation.current = null;
      setBusy(false);
    }
  }

  return (
    <form
      aria-label={tr("orgTeams")}
      className="mt-3 grid min-w-0 grid-cols-1 gap-3 max-[820px]:[&_.j-input]:h-11 max-[820px]:[&_.j-input]:text-base"
      onSubmit={save}
    >
      <p className="j-muted text-xs leading-5">{tr("teamPolicy")}</p>
      {data ? (
        <>
          <div className="grid min-w-0 grid-cols-1 gap-3 min-[820px]:grid-cols-2">
            <label>
              {tr("teamSelect")}
              <select
                className="j-input mt-1 max-w-full"
                name="team_id"
                value={draft.id}
                disabled={busy}
                onChange={(e) => edit(data.items.find((team) => team.id === e.target.value) ?? empty)}
              >
                <option value="">{tr("teamNew")}</option>
                {data.items.map((team) => (
                  <option key={team.id} value={team.id}>
                    {team.name}
                  </option>
                ))}
              </select>
            </label>
            {!draft.id && (
              <div className="min-w-0">
                <label>
                  {tr("teamName")}
                  <input
                    className="j-input mt-1"
                    name="name"
                    value={draft.name}
                    required
                    maxLength={100}
                    autoComplete="off"
                    autoCapitalize="none"
                    spellCheck={false}
                    aria-describedby={hintId}
                    aria-invalid={!!draft.name && invalid}
                    disabled={busy}
                    onChange={(e) => edit({ ...draft, name: e.target.value })}
                  />
                </label>
                <p
                  id={hintId}
                  aria-live="polite"
                  className={`mt-1 text-xs leading-5 ${draft.name && invalid ? "text-[var(--bad)]" : "j-muted"}`}
                >
                  {tr(duplicate ? "teamDuplicate" : "teamNameHint")}
                </p>
              </div>
            )}
          </div>
          <fieldset className="min-w-0" disabled={busy}>
            <legend className="font-semibold">
              {tr("teamMembers")} · {users.size}
            </legend>
            {data.members.length ? (
              <>
                <div className="grid max-h-60 grid-cols-1 gap-x-3 overflow-y-auto min-[820px]:grid-cols-2">
                  {data.members.map(({ user_id, username }) => (
                    <label key={user_id} className="flex min-h-11 cursor-pointer items-center gap-2 px-1">
                      <input
                        type="checkbox"
                        className="size-4 shrink-0 accent-[var(--brand)]"
                        name="user_ids"
                        value={user_id}
                        checked={users.has(user_id)}
                        onChange={(e) => {
                          const user_ids = e.target.checked
                            ? [...draft.user_ids, user_id]
                            : draft.user_ids.filter((id) => id !== user_id);
                          edit({ ...draft, user_ids });
                        }}
                      />
                      @{username}
                    </label>
                  ))}
                </div>
                <button
                  type="button"
                  className="j-btn j-btn-sm"
                  disabled={!users.size}
                  onClick={() => edit({ ...draft, user_ids: [] })}
                >
                  {tr("teamClearMembers")}
                </button>
              </>
            ) : (
              <p className="j-muted mt-1 text-xs">{tr("teamNoMembers")}</p>
            )}
          </fieldset>
          <fieldset className="min-w-0" disabled={busy}>
            <legend className="font-semibold">
              {tr("teamGrants")} · {grants.size}
            </legend>
            {data.repositories.length ? (
              <>
                <div className="max-h-72 overflow-y-auto">
                  {data.repositories.map(({ id, name }) => (
                    <label key={id} className="flex flex-wrap items-center gap-2 border-b border-[var(--line2)] p-1">
                      <span className="min-w-0 flex-[1_1_8rem]">
                        {org.slug}/{name}
                      </span>
                      <select
                        className="j-input max-w-full min-[820px]:w-52"
                        name="role"
                        value={grants.get(id) ?? ""}
                        onChange={(e) => {
                          const role = e.target.value;
                          const next = draft.grants.filter((g) => g.repository_id !== id);
                          if (role === "read" || role === "write") next.push({ repository_id: id, role });
                          edit({ ...draft, grants: next });
                        }}
                      >
                        <option value="">{tr("teamNone")}</option>
                        <option value="read">{tr("teamRead")}</option>
                        <option value="write">{tr("teamWrite")}</option>
                      </select>
                    </label>
                  ))}
                </div>
                <button
                  type="button"
                  className="j-btn j-btn-sm mt-2"
                  disabled={!grants.size}
                  onClick={() => edit({ ...draft, grants: [] })}
                >
                  {tr("teamClearGrants")}
                </button>
              </>
            ) : (
              <p className="j-muted mt-1 text-xs">{tr("teamNoRepos")}</p>
            )}
          </fieldset>
          <p className="j-muted text-xs leading-5">{tr("teamHint")}</p>
        </>
      ) : !error ? (
        <p role="status">{tr("loadingDetails")}</p>
      ) : null}
      {saved && (
        <p role="status" className="text-[var(--ok)]">
          {tr("teamSaved", draft.name)}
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
          className="j-btn j-btn-sm"
          disabled={busy || (!data && !error)}
          onClick={() => {
            setSaved(false);
            setError("");
            setData(undefined);
            reload({ name: draft.name });
          }}
        >
          {tr("teamReload")}
        </button>
        {data && (
          <button type="submit" className="j-btn j-btn-sm j-btn-primary" disabled={disabled}>
            {tr(draft.id ? "teamSave" : "teamCreate")}
          </button>
        )}
      </div>
    </form>
  );
}
