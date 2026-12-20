// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useEffect, useState, type FormEvent } from "react";
import { ApiError, useFeedback, useLanguage } from "../i18n";
import type { Api } from "./JewelApp";
import OrganizationTeams from "./OrganizationTeams";
import { Empty } from "./RunShared";

type Organization = { id: string; name: string; slug: string };
type Props = { api: Api; organizations: Organization[]; refresh: () => Promise<void>; manage: boolean };
type Roster = { revision: string; items: { user_id: string; username: string; role: string | null }[] };
const roles = ["team_only", "guest", "reporter", "developer", "maintainer", "owner"] as const;
type Role = (typeof roles)[number];

function validRoster(data: Roster) {
  return (
    typeof data?.revision === "string" &&
    !!data.revision &&
    Array.isArray(data.items) &&
    data.items.every(
      (item) =>
        typeof item?.user_id === "string" &&
        !!item.user_id &&
        typeof item.username === "string" &&
        !!item.username &&
        (item.role === null || typeof item.role === "string"),
    ) &&
    new Set(data.items.map((item) => item.user_id)).size === data.items.length
  );
}

export default function OrganizationMembers({ api, organizations, refresh, manage }: Props) {
  const { tr } = useLanguage();
  const [open, setOpen] = useState<{ id: string; panel: "members" | "teams" }>();
  const [creating, setCreating] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useFeedback();

  async function create(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const fields = new FormData(event.currentTarget);
    const name = String(fields.get("name")).trim();
    const slug = String(fields.get("slug")).trim();
    if (!name || !/^[a-zA-Z0-9_.-]+$/.test(slug) || slug === "." || slug === "..") return setError("orgUnavailable");
    setBusy(true);
    setError("");
    try {
      const org = await api<Organization>("/api/v1/organizations", {
        method: "POST",
        body: JSON.stringify({ name, slug }),
        signal: AbortSignal.timeout(15000),
      });
      await refresh();
      setCreating(false);
      setOpen({ id: org.id, panel: "members" });
    } catch (e) {
      setError(e instanceof ApiError && e.status === 400 ? "orgUnavailable" : "operationFailed");
    } finally {
      setBusy(false);
    }
  }

  return (
    <section className="j-card min-w-0 self-start text-sm [overflow-wrap:anywhere]" aria-label={tr("organizations")}>
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-[var(--line2)] p-4">
        <h2 className="font-bold">{tr("organizations")}</h2>
        {manage && (
          <button
            className="j-btn j-btn-sm"
            disabled={busy}
            aria-expanded={creating}
            onClick={() => {
              setOpen(undefined);
              setError("");
              setCreating(!creating);
            }}
          >
            {tr(creating ? "cancel" : "orgCreate")}
          </button>
        )}
      </div>
      {manage && creating && (
        <form className="grid min-w-0 gap-3 p-4" onSubmit={create}>
          <label>
            {tr("name")}
            <input className="j-input mt-1" name="name" maxLength={100} required disabled={busy} />
          </label>
          <label>
            {tr("orgSlug")}
            <input
              className="j-input mt-1"
              name="slug"
              maxLength={100}
              placeholder="design-team"
              required
              disabled={busy}
            />
          </label>
          {error && (
            <p role="alert" className="text-[var(--bad)]">
              {error}
            </p>
          )}
          <button className="j-btn j-btn-primary justify-self-end" disabled={busy}>
            {tr("create")}
          </button>
        </form>
      )}
      {!creating && !organizations.length && <Empty title={tr("noOrganizations")} />}
      {organizations.map((org) => {
        const active = open?.id === org.id ? open.panel : undefined;
        return (
          <div
            className="border-b border-[var(--line2)] p-4 last:border-0"
            key={org.id}
            role="group"
            aria-label={org.slug}
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="min-w-0 flex-[1_1_8rem]">
                <b>{org.name}</b>
                <p className="j-muted text-xs">{org.slug}</p>
              </div>
              {manage &&
                (["members", "teams"] as const).map((panel) => (
                  <button
                    key={panel}
                    className="j-btn j-btn-sm"
                    disabled={busy}
                    aria-expanded={active === panel}
                    onClick={() => {
                      setCreating(false);
                      setOpen(active === panel ? undefined : { id: org.id, panel });
                    }}
                  >
                    {tr(active === panel ? "close" : panel === "members" ? "orgMembers" : "orgTeams")}
                  </button>
                ))}
            </div>
            {manage && active === "members" && <Members api={api} org={org} busy={busy} setBusy={setBusy} />}
            {manage && active === "teams" && (
              <OrganizationTeams api={api} org={org} busy={busy} setBusy={setBusy} />
            )}
          </div>
        );
      })}
    </section>
  );
}

function Members({
  api,
  org,
  busy,
  setBusy,
}: {
  api: Api;
  org: Organization;
  busy: boolean;
  setBusy: (flag: boolean) => void;
}) {
  const { tr, term } = useLanguage();
  const url = `/api/v1/admin/organizations/${encodeURIComponent(org.id)}/members`;
  const [roster, setRoster] = useState<Roster>();
  const [version, reload] = useState(0);
  const [user, select] = useState("");
  const [role, setRole] = useState("");
  const [saved, setSaved] = useState("");
  const [error, setError] = useFeedback();
  const labels = {
    team_only: tr("orgTeamOnly"),
    guest: tr("orgGuest"),
    reporter: tr("orgReporter"),
    developer: tr("orgDeveloper"),
    maintainer: tr("orgMaintainer"),
    owner: tr("owner"),
  };
  const label = (value: string | null) => {
    if (!value) return tr("orgUnassigned");
    const key = value === "admin" ? "owner" : value === "read" ? "reporter" : value === "write" ? "developer" : value;
    return Object.hasOwn(labels, key) ? labels[key as Role] : term("unknown");
  };
  const member = roster?.items.find((item) => item.user_id === user);
  useEffect(() => {
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]);
    api<Roster>(url, { signal, cache: "no-store" }, 200)
      .then((data) => {
        signal.throwIfAborted();
        if (!validRoster(data)) throw new Error();
        setRoster(data);
      })
      .catch(() => {
        if (!controller.signal.aborted) setError("operationFailed");
      });
    return () => controller.abort();
  }, [api, url, version, setError]);

  function choose(id: string) {
    select(id);
    const existing = roster?.items.find((item) => item.user_id === id)?.role;
    setRole(existing && roles.includes(existing as Role) ? existing : "");
    setSaved("");
  }
  async function apply(event: FormEvent) {
    event.preventDefault();
    if (!member || !roster || !role || busy || role === member.role) return;
    const prompt = tr("orgConfirm", member.username, org.slug, label(member.role), label(role === "none" ? null : role));
    if (!confirm(role === "none" ? `${prompt}\n${tr("orgTeamRemoval")}` : prompt)) return;
    setBusy(true);
    setSaved("");
    try {
      const signal = AbortSignal.timeout(15000);
      const body = JSON.stringify({ user_id: user, expected_revision: roster.revision, role });
      const result = await api<Roster>(url, { method: "POST", signal, body }, 200);
      signal.throwIfAborted();
      if (
        !validRoster(result) ||
        result.revision === roster.revision ||
        result.items.find((item) => item.user_id === user)?.role !== (role === "none" ? null : role)
      )
        throw new Error();
      setRoster(result);
      choose("");
      setSaved(member.username);
    } catch {
      setRoster(undefined);
      choose("");
      setError("orgRefresh");
    } finally {
      setBusy(false);
    }
  }
  return (
    <form
      onSubmit={apply}
      className="mt-3 grid min-w-0 grid-cols-1 gap-3 max-[820px]:[&_.j-input]:h-11 max-[820px]:[&_.j-input]:text-base"
      aria-label={tr("orgMembers")}
    >
      <p className="j-muted text-xs leading-5">{tr("orgPolicy")}</p>
      {roster ? (
        <>
          {roster.items
            .filter((item) => item.role !== null)
            .map((item) => (
              <button
                key={item.user_id}
                className="flex min-h-11 min-w-0 items-center justify-between gap-2 border-b border-[var(--line2)] text-left"
                type="button"
                onClick={() => choose(item.user_id)}
                disabled={busy}
              >
                <b>@{item.username}</b>
                <span className="j-chip">{label(item.role)}</span>
              </button>
            ))}
          {roster.items.length ? (
            <>
              <select
                className="j-input min-w-0 max-w-full"
                name="user"
                aria-label={tr("grantMember")}
                value={user}
                onChange={(e) => choose(e.target.value)}
                disabled={busy}
                required
              >
                <option value="">{tr("grantMember")}</option>
                {roster.items.map((item) => (
                  <option key={item.user_id} value={item.user_id}>
                    @{item.username}
                  </option>
                ))}
              </select>
              {member && (
                <select
                  className="j-input min-w-0 max-w-full"
                  name="role"
                  aria-label={tr("role")}
                  value={role}
                  onChange={(e) => setRole(e.target.value)}
                  disabled={busy}
                  required
                >
                  <option value="">{tr("role")}</option>
                  {roles.map((value) => (
                    <option value={value} key={value}>
                      {labels[value]}
                      {value !== "team_only" &&
                        ` · ${tr(value === "guest" || value === "reporter" ? "readOnly" : "gitTokenWrite")}`}
                    </option>
                  ))}
                  {member.role !== null && <option value="none">{tr("remove")}</option>}
                </select>
              )}
            </>
          ) : (
            <p>{tr("noGrantMembers")}</p>
          )}
        </>
      ) : (
        !error && <p role="status">{tr("loadingDetails")}</p>
      )}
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
          className="j-btn j-btn-sm"
          disabled={busy}
          onClick={() => {
            choose("");
            setError("");
            setRoster(undefined);
            reload((n) => n + 1);
          }}
        >
          {tr("refresh")}
        </button>
        {member && (
          <button
            type="submit"
            className="j-btn j-btn-sm j-btn-primary"
            disabled={busy || !role || role === member.role}
          >
            {tr(role === "none" ? "remove" : "saveChanges")}
          </button>
        )}
      </div>
    </form>
  );
}
