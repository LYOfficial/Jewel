// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { useCallback, useEffect, useRef, useState } from "react";
import { ApiError, asError, MessageError, parseDate, useFeedback, useLanguage } from "../i18n";
import type { Api } from "./JewelApp";
import { useRefresh } from "./Inbox";
import { NodeDisk, type DiskSample } from "./NodeDisk";
import { validRepository } from "./registryCatalog";
import { validDigest } from "./registryPulls";
import { count, validDisk } from "./serverRead";

type User = { id: string; username: string };
export type Grant = { user_id: string; manage: boolean; operate: boolean; can_use: boolean; deploy: boolean };
type Permissions = { items: Grant[]; users: User[] };
const empty = { user_id: "", manage: false, operate: false, can_use: false, deploy: false };
const rights = ["manage", "operate", "can_use", "deploy"] as const;
function validGrant(row: Grant) {
  return typeof row?.user_id === "string" && !!row.user_id && rights.every((key) => typeof row[key] === "boolean");
}
function sameGrant(a: Grant, b: Grant) {
  return a.user_id === b.user_id && rights.every((key) => a[key] === b[key]);
}

const MiB = 2 ** 20;
const volumeFields = ["disk_available_bytes", "disk_total_bytes", "reserve_bytes", "import_quota"];
type ImportQuota = { limit_bytes: number; used_bytes: number | null; reserved_bytes: number | null };
type DataVolume = DiskSample & { reserve_bytes: number; import_quota?: ImportQuota };

function validImportQuota(quota: ImportQuota | undefined) {
  if (!quota || typeof quota !== "object" || Array.isArray(quota) || Object.keys(quota).length !== 3) return false;
  const { limit_bytes: limit, used_bytes: used, reserved_bytes: reserved } = quota;
  return (
    count(limit) &&
    limit >= MiB &&
    limit <= 1_048_576 * MiB &&
    limit % MiB === 0 &&
    ((used === null && reserved === null) || (count(used) && count(reserved)))
  );
}

function ImportUsage({ quota }: { quota: ImportQuota }) {
  const { tr, locale } = useLanguage();
  const { limit_bytes: limit, used_bytes: used, reserved_bytes: reserved } = quota;
  const unknown = used === null || reserved === null;
  const full = !unknown && reserved >= limit - used;
  const format = (bytes: number) =>
    bytes > 0 && bytes % MiB === 0
      ? `${(bytes / MiB).toLocaleString(locale)} MiB`
      : `${bytes.toLocaleString(locale)} B`;
  return (
    <div
      data-import-quota={unknown ? "unknown" : full ? "full" : "available"}
      className="space-y-1 text-xs tabular-nums"
    >
      <b>{tr("importQuotaLimit", format(limit))}</b>
      {unknown ? (
        <p className="text-[var(--warn)]">{tr("importQuotaUnknown")}</p>
      ) : (
        <p className="text-[var(--muted)]">{tr("importQuotaUsage", format(used), format(reserved))}</p>
      )}
      {full && <p className="text-[var(--bad)]">{tr("importQuotaFull")}</p>}
    </div>
  );
}

export function DataDisk({ api }: { api: Api }) {
  const { tr, locale } = useLanguage();
  const [sample, setSample] = useState<DataVolume>();
  const [error, setError] = useFeedback();
  const [revision, setRevision] = useState(0);
  const refresh = useCallback(() => setRevision((n) => n + 1), []);
  useRefresh(refresh, true);
  useEffect(() => {
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]);
    void api<DataVolume>("/api/v1/admin/storage", { signal }, 200)
      .then((next) => {
        signal.throwIfAborted();
        if (
          !validDisk(next) ||
          Object.keys(next).some((key) => !volumeFields.includes(key)) ||
          ("import_quota" in next && !validImportQuota(next.import_quota)) ||
          !count(next.reserve_bytes) ||
          next.reserve_bytes < MiB ||
          next.reserve_bytes % MiB !== 0 ||
          next.disk_available_bytes === undefined ||
          next.disk_total_bytes === undefined ||
          (next.disk_available_bytes === null) !== (next.disk_total_bytes === null)
        )
          throw new Error();
        setError("");
        setSample(next);
      })
      .catch(() => {
        if (controller.signal.aborted) return;
        setSample(undefined);
        setError("couldNotLoadDataTryAgain");
      });
    return () => controller.abort();
  }, [api, revision, setError]);
  return (
    <section className="j-card mb-4 space-y-2 p-4 text-sm" aria-label={tr("dataDisk")}>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2 className="font-bold">{tr("dataDisk")}</h2>
        <button className="j-btn j-btn-sm" onClick={refresh}>
          {tr("refresh")}
        </button>
      </div>
      {sample ? (
        <>
          {sample.disk_available_bytes == null ? (
            <p className="text-[var(--warn)]">{tr("dataDiskUnknown")}</p>
          ) : (
            <NodeDisk sample={sample} />
          )}
          <p className="text-xs text-[var(--muted)]">
            {tr("dataReserve", (sample.reserve_bytes / MiB).toLocaleString(locale))}
          </p>
          {sample.import_quota && <ImportUsage quota={sample.import_quota} />}
        </>
      ) : error ? (
        <p role="alert" className="text-[var(--bad)]">
          {error}
        </p>
      ) : (
        <p>{tr("loadingMetrics")}</p>
      )}
    </section>
  );
}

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
  const [revision, refresh] = useState(0);
  const [failed, setFailed] = useState(false);
  const mutation = useRef<AbortController | null>(null);
  const [busy, setBusy] = useState(false);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useFeedback();
  const url = `/api/v1/servers/${encodeURIComponent(id)}/permissions`;
  useEffect(() => {
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]);
    setFailed(false);
    api<Permissions>(url, { signal })
      .then((rows) => {
        signal.throwIfAborted();
        if (
          !Array.isArray(rows?.users) ||
          !rows.users.every((u) => typeof u?.id === "string" && u.id && typeof u.username === "string" && u.username) ||
          !Array.isArray(rows.items) ||
          !rows.items.every(validGrant) ||
          new Set(rows.items.map((g) => g.user_id)).size !== rows.items.length ||
          new Set(rows.users.map((u) => u.id)).size !== rows.users.length
        )
          throw new Error();
        setData(rows);
      })
      .catch(() => {
        if (!controller.signal.aborted) setFailed(true);
      });
    return () => {
      controller.abort();
      mutation.current?.abort();
    };
  }, [api, url, revision]);
  const existing = data?.items.find((g) => g.user_id === draft.user_id);
  const expected = existing ?? { ...empty, user_id: draft.user_id };
  const choices = [
    ["manage", "grantManage"],
    ["operate", "grantOperate"],
    ...(role === "worker" ? [["can_use", "grantUse"] as const] : [["deploy", "grantDeploy"] as const]),
  ] as const;
  async function save(grant: Grant) {
    if (!data || mutation.current || !grant.user_id || sameGrant(expected, grant)) return;
    const controller = new AbortController();
    mutation.current = controller;
    setBusy(true);
    setSaved(false);
    setError("");
    try {
      const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]);
      const result = await api<Grant>(url, { method: "PUT", body: JSON.stringify({ expected, grant }), signal });
      signal.throwIfAborted();
      if (!validGrant(result) || !sameGrant(result, grant)) throw new Error();
      const items = data.items.filter((row) => row.user_id !== grant.user_id);
      if (rights.some((key) => result[key])) items.push(result);
      setDraft(result);
      setData({ ...data, items });
      setSaved(true);
    } catch (e) {
      if (controller.signal.aborted) return;
      if (e instanceof ApiError && e.status >= 400 && e.status < 500 && e.status !== 408) {
        setError(e.status === 409 ? "grantChanged" : asError(e));
      } else setError("grantReceiptUnknown");
      setDraft(empty);
      setData(undefined);
      refresh((n) => n + 1);
    } finally {
      mutation.current = null;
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
                  <button
                    className="j-btn j-btn-sm j-btn-primary"
                    disabled={sameGrant(expected, draft)}
                    onClick={() => void save(draft)}
                  >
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
      ) : failed ? (
        <div className="flex flex-wrap items-center gap-2">
          <p role="alert">{tr("couldNotLoadDataTryAgain")}</p>
          <button className="j-btn j-btn-sm" onClick={() => refresh((n) => n + 1)}>
            {tr("retry")}
          </button>
        </div>
      ) : (
        <p>{tr("loadingDetails")}</p>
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

type Target = {
  id: string;
  name: string;
  status: string;
  region: string;
  last_probe?: { node?: { git_build?: number } } | null;
};
type Transport = "relay" | "git-build";
type Preference = Transport | "auto";
type Binding = {
  run_id: string;
  server_id: string;
  config_digest: string;
  phase: string;
  deployment_id: string | null;
  follow_up_task_id: string | null;
  require_approval: boolean;
  transport: Transport;
};
type ReleasePreview = {
  expected: { server_id: string; branch: string; revision: string; config_digest: string; transport?: Transport };
  transport: Transport;
  steps: number;
  rollback_steps: number;
  timeout_seconds: number;
  require_approval: boolean;
  archive_bytes: number;
  estimate: null | {
    link: { rtt_us: number; bytes_per_second: number };
    probed_at: string;
    wire_bytes: number;
    estimate_ms: number;
    comparison?: Record<Transport, { wire_bytes: number; estimate_ms: number }>;
  };
} & (
  | { strategy: "script" | "compose" | "systemd"; digest_images?: never }
  | { strategy: "compose_digest"; digest_images: { service: string; image: string; rollback_image: string } }
);

const positive = (value: unknown) => count(value) && value > 0;
const text = (value: unknown): value is string => typeof value === "string" && !!value.trim();
const digest = (value: unknown) => text(value) && /^[a-f0-9]{64}$/.test(value);
function validBinding(row: Binding, run: string) {
  return (
    row?.run_id === run &&
    text(row.server_id) &&
    digest(row.config_digest) &&
    (row.transport === "relay" || row.transport === "git-build") &&
    typeof row.require_approval === "boolean" &&
    ["bound", "awaiting_approval", "queued", "transferring", "executing", "inspection", "finished"].includes(
      row.phase,
    ) &&
    (row.phase === "bound" ? row.deployment_id === null : text(row.deployment_id)) &&
    (row.follow_up_task_id === null || (row.phase === "finished" && text(row.follow_up_task_id)))
  );
}

function validStrategy(plan: ReleasePreview) {
  if (plan.strategy !== "compose_digest")
    return (
      ["script", "systemd", "compose"].includes(plan.strategy) &&
      !("digest_images" in plan) &&
      positive(plan.steps) &&
      positive(plan.rollback_steps)
    );
  const images = plan.digest_images;
  if (
    plan.require_approval !== true ||
    plan.steps !== 1 ||
    plan.rollback_steps !== 1 ||
    !text(images?.service) ||
    !/^[a-z0-9][a-z0-9_-]{0,62}$/.test(images.service) ||
    !text(images.image) ||
    !text(images.rollback_image) ||
    images.image === images.rollback_image ||
    Object.keys(images).length !== 3
  )
    return false;
  const repository = images.image.split("@", 1)[0];
  const prefix = `${repository}@`;
  return (
    validRepository(repository) &&
    !/^(?:index\.|registry-1\.)?docker\.io\//.test(repository) &&
    [images.image, images.rollback_image].every(
      (ref) => ref.startsWith(prefix) && validDigest(ref.slice(prefix.length)),
    )
  );
}

function validPreview(plan: ReleasePreview, target: string, preference: Preference) {
  const pin = plan?.expected;
  if (
    !pin ||
    pin.server_id !== target ||
    !text(pin.branch) ||
    !text(pin.revision) ||
    !/^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(pin.revision) ||
    !digest(pin.config_digest) ||
    !["relay", "git-build"].includes(plan.transport) ||
    (pin.transport === undefined ? "relay" : pin.transport) !== plan.transport ||
    (preference !== "auto" && preference !== plan.transport) ||
    typeof plan.require_approval !== "boolean" ||
    !validStrategy(plan) ||
    !positive(plan.timeout_seconds) ||
    plan.timeout_seconds > 86400 ||
    !positive(plan.archive_bytes) ||
    plan.archive_bytes > 64 * 1024 * 1024
  )
    return false;
  const { estimate } = plan;
  const fallback = preference !== "auto" || plan.transport === "relay";
  if (estimate === null) return fallback;
  const cost = (v: { wire_bytes: number; estimate_ms: number }) => positive(v?.wire_bytes) && positive(v.estimate_ms);
  if (
    !cost(estimate) ||
    !positive(estimate.link?.rtt_us) ||
    estimate.link.rtt_us > 5_000_000 ||
    !positive(estimate.link.bytes_per_second) ||
    !text(estimate.probed_at) ||
    !Number.isFinite(+parseDate(estimate.probed_at))
  )
    return false;
  const { comparison } = estimate;
  if (comparison === undefined) return fallback;
  if (preference !== "auto" || !cost(comparison?.relay) || !cost(comparison?.["git-build"])) return false;
  const winner = comparison["git-build"].estimate_ms < comparison.relay.estimate_ms ? "git-build" : "relay";
  return (
    winner === plan.transport &&
    comparison[winner].estimate_ms === estimate.estimate_ms &&
    comparison[winner].wire_bytes === estimate.wire_bytes
  );
}

function ReleaseSummary({ plan, auto }: { plan: ReleasePreview; auto: boolean }) {
  const { tr, time, locale } = useLanguage();
  const { expected, estimate, digest_images: images } = plan;
  const format = (n: number) => n.toLocaleString(locale, { maximumFractionDigits: 2 });
  const strategy =
    plan.strategy === "script" ? tr("releaseScript") : plan.strategy === "systemd" ? "systemd" : "Docker Compose";
  return (
    <section
      aria-label={tr("releasePreview")}
      className="w-full min-w-0 space-y-1 rounded-lg bg-[var(--bg2)] px-3 py-2 text-xs text-[var(--muted)] tabular-nums"
    >
      <div className="flex flex-wrap items-center justify-between gap-x-3 font-semibold text-[var(--text)]">
        <h4>
          {tr("releasePreview")} · {strategy}
        </h4>
        <code title={expected.revision}>
          {expected.branch} · {expected.revision.slice(0, 12)}
        </code>
      </div>
      {images && (
        <>
          <p className="font-semibold text-[var(--text)]">
            {tr("releaseService")} <code>{images.service}</code> · {tr("releaseCacheOnly")}
          </p>
          <p>
            {tr("releaseNewImage")} <code className="select-all break-all">{images.image}</code>
          </p>
          <p>
            {tr("releaseRollbackImage")} <code className="select-all break-all">{images.rollback_image}</code>
          </p>
        </>
      )}
      <p>{tr("releasePlanCounts", plan.steps, plan.rollback_steps, format(plan.timeout_seconds))}</p>
      {auto && (
        <p role="status" className="font-semibold text-[var(--text)]">
          {estimate?.comparison
            ? tr(
                "transportComparison",
                tr(plan.transport === "git-build" ? "gitTransport" : "relayTransport"),
                format(estimate.comparison.relay.estimate_ms),
                format(estimate.comparison["git-build"].estimate_ms),
              )
            : tr("transportFallback")}
        </p>
      )}
      <p>{tr(plan.transport === "git-build" ? "gitArchive" : "releaseArchive", format(plan.archive_bytes))}</p>
      {estimate ? (
        <>
          <p className="font-semibold text-[var(--text)]">
            {tr("releaseEstimate", format(estimate.wire_bytes), format(estimate.estimate_ms))}
          </p>
          <p>
            {time(estimate.probed_at)} ·{" "}
            {tr("nodeLink", format(estimate.link.rtt_us / 1000), format(estimate.link.bytes_per_second / 1024))}
          </p>
        </>
      ) : (
        <p>{tr("releaseNoProbe")}</p>
      )}
      {plan.require_approval && <p className="font-semibold text-[var(--text)]">{tr("releaseForcedApproval")}</p>}
    </section>
  );
}
// Match SQLite trim() and NOCASE for the scheduler's free-form region labels.
const region = (host: Target) => host.region.replace(/^ +| +$/g, "");
const regionKey = (host: Target) => region(host).replace(/[A-Z]/g, (c) => c.toLowerCase());
const hostLabel = (host: Target) => (region(host) ? `${host.name} · ${region(host)}` : host.name);
export function ReleaseTarget({
  api,
  admin,
  run,
  targets,
  bindable,
  workers,
}: {
  api: Api;
  admin: boolean;
  run: string;
  targets: Target[];
  bindable: boolean;
  workers: Target[];
}) {
  const { tr } = useLanguage();
  const url = `/api/v1/runs/${encodeURIComponent(run)}/release`;
  const [bound, setBound] = useState<Binding | null>();
  const [readVersion, setReadVersion] = useState(0);
  const writing = useRef<AbortController | null>(null);
  const [target, setTarget] = useState("");
  const [transport, setTransport] = useState<Preference>("relay");
  const [approval, setApproval] = useState(false);
  const [preview, setPreview] = useState<ReleasePreview>();
  const [refresh, setRefresh] = useState(0);
  const selected = targets.find((t) => t.id === (bound?.server_id ?? target));
  const canGit = admin && selected?.last_probe?.node?.git_build === 1;
  const cross =
    selected && region(selected) ? workers.filter((w) => region(w) && regionKey(w) !== regionKey(selected)) : [];
  const [busy, setBusy] = useState(false);
  const [error, setError] = useFeedback();
  useEffect(() => {
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]);
    api<Binding>(url, { signal }, 200)
      .then((row) => {
        signal.throwIfAborted();
        if (!validBinding(row, run)) throw new MessageError("releaseUnconfirmed");
        setBound(row);
      })
      .catch((e) => {
        if (controller.signal.aborted) return;
        if (e instanceof ApiError && e.status === 404) setBound(null);
        else if (!bindable && e instanceof ApiError && e.status === 403) return;
        else setError(asError(e));
      });
    return () => {
      controller.abort();
      writing.current?.abort();
    };
  }, [api, url, run, setError, bindable, readVersion]);
  const ready = bindable && bound === null && selected?.status === "ready";
  useEffect(() => {
    setPreview(undefined);
    if (!ready) return;
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(35000)]);
    api<ReleasePreview>(
      `${url}/preview`,
      {
        method: "POST",
        body: JSON.stringify({ server_id: target, transport }),
        signal,
      },
      200,
    )
      .then((data) => {
        signal.throwIfAborted();
        if (!validPreview(data, target, transport)) {
          setError("releaseEstimateFailed");
          return;
        }
        setPreview(data);
      })
      .catch((e) => {
        if (controller.signal.aborted) return;
        if (e instanceof ApiError && e.status === 400) setError("releaseConfigRequired");
        else if (e instanceof ApiError && e.status === 413)
          setError(transport === "git-build" ? "gitSnapshotLimit" : "releaseArchiveLimit");
        else if (e instanceof ApiError && [403, 409].includes(e.status)) setError(asError(e));
        else setError("releaseEstimateFailed");
      });
    return () => controller.abort();
  }, [api, url, ready, target, transport, refresh, setError]);
  function reset(next: string) {
    setError("");
    setPreview(undefined);
    setTarget(next);
    setRefresh((n) => n + 1);
  }
  const canBind =
    ready && preview?.expected.server_id === target && !busy && (preview.transport !== "git-build" || canGit);
  async function bind() {
    if (!preview || !canBind || writing.current) return;
    const controller = new AbortController();
    writing.current = controller;
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(30000)]);
    const required = approval || preview.require_approval;
    setBusy(true);
    setError("");
    try {
      const result = await api<Binding>(
        url,
        {
          method: "POST",
          body: JSON.stringify({
            server_id: target,
            require_approval: required,
            expected: preview.expected,
          }),
          signal,
        },
        200,
      );
      signal.throwIfAborted();
      if (
        !validBinding(result, run) ||
        result.phase !== "bound" ||
        result.server_id !== target ||
        result.config_digest !== preview.expected.config_digest ||
        result.transport !== preview.transport ||
        result.require_approval !== required
      )
        throw new MessageError("releaseUnconfirmed");
      setBound(result);
    } catch (e) {
      if (controller.signal.aborted) return;
      setPreview(undefined);
      if (e instanceof ApiError && e.code === "release_preview_changed") setError("releasePreviewChanged");
      else if (e instanceof ApiError && [400, 413, 415, 422].includes(e.status))
        setError(e.status === 400 ? "releaseConfigRequired" : asError(e));
      else {
        setBound(undefined);
        setError("releaseUnconfirmed");
      }
    } finally {
      writing.current = null;
      setBusy(false);
    }
  }
  if (!error && (bound ? !selected : !bindable || bound === undefined)) return null;
  return (
    <section className="mt-2 space-y-2 text-sm [overflow-wrap:anywhere]">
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
              {bound.transport === "git-build" && (
                <span className="block text-xs text-[var(--muted)]">{tr("gitTransport")}</span>
              )}
            </p>
          ))
        : bound === null &&
          bindable && (
            <div className="flex flex-wrap items-center gap-2">
              <select
                className="j-input min-w-0 max-w-full sm:max-w-md"
                aria-label={tr("selectDeployTarget")}
                value={target}
                disabled={busy}
                onChange={(e) => {
                  setTransport("relay");
                  reset(e.target.value);
                }}
              >
                <option value="">{tr("selectDeployTarget")}</option>
                {targets.map((t) => (
                  <option key={t.id} value={t.id} disabled={t.status !== "ready"}>
                    {hostLabel(t)}
                  </option>
                ))}
              </select>
              {ready && admin && (
                <select
                  aria-label={tr("releaseTransport")}
                  className="j-input min-h-11 min-w-0 max-w-full"
                  value={transport}
                  disabled={busy}
                  onChange={(e) => {
                    setTransport(e.target.value as Preference);
                    reset(target);
                  }}
                >
                  <option value="relay">{tr("relayTransport")}</option>
                  <option value="auto">{tr("autoTransport")}</option>
                  <option value="git-build" disabled={!canGit}>
                    {tr("gitTransport")}
                  </option>
                </select>
              )}
              {ready &&
                (preview ? (
                  <ReleaseSummary plan={preview} auto={transport === "auto"} />
                ) : (
                  !error && <p role="status">{tr("loadingDetails")}</p>
                ))}
              {ready && (
                <>
                  <label className="flex min-h-11 items-center gap-2">
                    <input
                      type="checkbox"
                      className="size-4 shrink-0"
                      checked={approval || !!preview?.require_approval}
                      disabled={busy || preview?.require_approval}
                      onChange={(e) => setApproval(e.target.checked)}
                    />
                    {tr("requireDeploymentApproval")}
                  </label>
                  <button className="j-btn j-btn-sm" disabled={!canBind} onClick={() => void bind()}>
                    {tr("bindDeployTarget")}
                  </button>
                </>
              )}
              {ready && (preview || error) && (
                <button className="j-btn j-btn-sm" disabled={busy} onClick={() => reset(target)}>
                  {tr("refreshReleasePreview")}
                </button>
              )}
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
          {bound === undefined && (
            <button
              className="j-btn j-btn-sm ml-2"
              disabled={busy}
              onClick={() => {
                reset("");
                setTransport("relay");
                setApproval(false);
                setReadVersion((v) => v + 1);
              }}
            >
              {tr("refresh")}
            </button>
          )}
        </p>
      )}
    </section>
  );
}
