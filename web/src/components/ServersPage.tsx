// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { lazy, Suspense, useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { ApiError, asError, useErrorText, useFeedback, useLanguage } from "../i18n";
import { agentWorker, CreateDialog, jobWorker } from "./JewelApp";
import { Icon } from "./Icon";
import type { Api, DataState, NodeUpdate, Probe, ProbeAction, Server } from "./JewelApp";
import { NodeDisk } from "./NodeDisk";
import { PageBoundary } from "./PageBoundary";
import { Chip, Empty, Field, PageHead, statusKind } from "./RunShared";
import { workerReleaseName } from "./serverRead";
import { eligibleWorker, validNodeUpdate } from "./rolloutPlan";

const ProbeHistory = lazy(() => import("./ProbeHistory").then((m) => ({ default: m.ProbeHistory })));
const KeyRotation = lazy(() => import("./ProbeHistory").then((m) => ({ default: m.KeyRotation })));
const OffboardServer = lazy(() => import("./ProbeHistory").then((m) => ({ default: m.OffboardServer })));
const ServerAccess = lazy(() => import("./ServerAccess").then((m) => ({ default: m.ServerAccess })));
const WorkerReadiness = lazy(() => import("./WorkerReadiness"));
const WorkerRollout = lazy(() => import("./WorkerRollout"));

export default function ServersPage({
  api,
  data,
  onAdd,
  onProbe,
  refresh,
  transferring,
  preparing,
  offlineUpdates,
  refreshServers,
}: {
  api: Api;
  data: DataState;
  onAdd: () => void;
  onProbe: (id: string, action: ProbeAction) => Promise<Probe>;
  refresh: () => Promise<void>;
  transferring: boolean;
  preparing: string[];
  offlineUpdates: string[];
  refreshServers: (signal: AbortSignal) => Promise<void>;
}) {
  const { tr } = useLanguage();
  const [removed, setRemoved] = useState("");
  const [rolling, setRolling] = useState(false);
  const [failed, setFailed] = useState(false);
  const retry = useRef<() => void>(() => {});
  const servers = data.servers;
  const humanAdmin = data.identity?.is_superadmin === true && data.identity.user.kind === "human";
  useEffect(() => setFailed(false), [servers]);
  useEffect(() => {
    const controller = new AbortController();
    const uploading = transferring || servers.some((s) => s.node_upload);
    let pending = false;
    async function read() {
      if (pending || document.hidden) return;
      pending = true;
      const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(12000)]);
      try {
        await refreshServers(signal);
      } catch {
        if (!controller.signal.aborted) setFailed(true);
      } finally {
        pending = false;
      }
    }
    const timer = window.setInterval(read, uploading ? 5000 : 30000);
    window.addEventListener("online", read);
    document.addEventListener("visibilitychange", read);
    retry.current = read;
    return () => {
      controller.abort();
      window.clearInterval(timer);
      window.removeEventListener("online", read);
      document.removeEventListener("visibilitychange", read);
    };
  }, [servers, transferring, refreshServers]);
  return (
    <>
      <PageHead
        title={tr("serverPool")}
        description={tr("connectOverSshToUseAServer")}
        action={
          data.identity?.is_superadmin === true && (
            <div className="flex flex-wrap gap-2">
              {humanAdmin && servers.some(eligibleWorker) && (
                <button className="j-btn min-h-11" disabled={transferring || failed} onClick={() => setRolling(true)}>
                  {tr("workerRollout")}
                </button>
              )}
              {data.identity.user.kind === "human" && (
                <a className="j-btn" href="#/servers/registries">
                  {tr("registryCredentials")}
                </a>
              )}
              <a className="j-btn" href="#/servers/proxy">
                {tr("domainsAndCertificates")}
              </a>
              <button className="j-btn j-btn-primary" onClick={onAdd}>
                <Icon name="plus" size={16} />
                {tr("addServer")}
              </button>
            </div>
          )
        }
      />
      {humanAdmin && <WorkerCapacity key={data.identity?.user.id} api={api} preparing={[...preparing, ...offlineUpdates]} />}
      {rolling && humanAdmin && (
        <PageBoundary inline>
          <Suspense fallback={<p role="status">{tr("checking")}</p>}>
            <WorkerRollout
              key={data.identity?.user.id}
              api={api}
              servers={servers}
              blocked={[...preparing, ...offlineUpdates]}
              onProbe={onProbe}
              close={() => setRolling(false)}
              progress={(upload) => <UploadProgress upload={upload} />}
            />
          </Suspense>
        </PageBoundary>
      )}
      {failed && (
        <div role="alert" className="mb-3 flex flex-wrap items-center gap-2 text-sm text-[var(--bad)]">
          {tr("serverRefreshFailed")}
          <button className="j-btn j-btn-sm max-sm:min-h-11" onClick={() => retry.current()}>
            {tr("retry")}
          </button>
        </div>
      )}
      {removed && !data.servers.some((server) => server.name === removed) && (
        <p className="mb-3 text-sm text-[var(--ok)]" role="status">
          {tr("offboardDone", removed)}
        </p>
      )}
      <div className="grid grid-cols-3 items-start gap-4 max-[1180px]:grid-cols-2 max-[820px]:grid-cols-1">
        {data.servers.length ? (
          data.servers.map((server) => (
            <ServerCard
              api={api}
              server={server}
              refresh={refresh}
              admin={!!data.identity?.is_superadmin}
              humanAdmin={humanAdmin}
              preparing={preparing.includes(server.id)}
              updatingOffline={offlineUpdates.includes(server.id)}
              onProbe={(action) => onProbe(server.id, action)}
              onOffboard={(done) => {
                setRemoved(done ? server.name : "");
                return refresh();
              }}
              key={`${server.id}:${!!data.identity?.is_superadmin}:${!!server.permissions?.manage}:${!!server.permissions?.operate}`}
            />
          ))
        ) : (
          <div className="j-card col-span-full">
            <Empty
              title={tr("noManagedServers")}
              detail={
                data.identity?.is_superadmin ? tr("signInOnceWithAPasswordOr") : tr("askASuperAdministratorToAddA")
              }
              action={
                data.identity?.is_superadmin && (
                  <button className="j-btn j-btn-primary j-btn-sm" onClick={onAdd}>
                    <Icon name="plus" size={15} />
                    {tr("addYourFirstServer")}
                  </button>
                )
              }
            />
          </div>
        )}
      </div>
    </>
  );
}

function WorkerCapacity({ api, preparing }: { api: Api; preparing: string[] }) {
  const { tr } = useLanguage();
  const [open, setOpen] = useState(false);
  return (
    <div className="mb-3">
      <button
        type="button"
        className="j-btn min-h-11 min-w-11"
        data-worker-readiness-toggle
        aria-expanded={open}
        aria-controls={open ? "worker-readiness" : undefined}
        onClick={() => setOpen(!open)}
      >
        <Icon name="chevron" size={15} className={open ? "rotate-90" : ""} />
        {tr("workerCapacity")}
      </button>
      {open && (
        <div id="worker-readiness" data-worker-readiness className="j-card mt-2 p-4 text-sm">
          <PageBoundary inline>
            <Suspense fallback={<p role="status">{tr("loadingDetails")}</p>}>
              <WorkerReadiness key={preparing.join(",")} api={api} />
            </Suspense>
          </PageBoundary>
        </div>
      )}
    </div>
  );
}

function WorkerChecks({ server, expanded }: { server: Server; expanded: boolean }) {
  const { tr } = useLanguage();
  const node = server.last_probe?.node;
  if (!node || server.status !== "ready" || !server.host_key_confirmed || !["worker", "trusted"].includes(server.role))
    return null;
  const agent = server.role === "worker" && !agentWorker(server);
  const jobs = !jobWorker(server);
  if (!agent && !jobs) return null;

  const sandbox = (agent && node.agent_sandbox === 0) || (jobs && node.job_sandbox === 0);
  const refresh = (agent && node.agent_sandbox !== 0) || (jobs && node.job_sandbox !== 0 && node.job_sandbox !== 1);
  const checks = node.worker_checks;
  const release = workerReleaseName(checks?.release);
  const missingSize = sandbox && checks?.bwrap === true && checks.bwrap_size === false;
  const jammyPackage = sandbox && checks?.release === "ubuntu_22_04" && (checks.bwrap === false || missingSize);
  const python = agent && checks?.python;
  return (
    <div className="space-y-1 rounded-lg bg-[var(--warn-soft)] px-3 py-2 text-xs leading-relaxed">
      <p className="flex items-center gap-2 font-semibold">
        <Icon name="alert" size={15} />
        {tr(agent ? (jobs ? "nodeBothBlocked" : "nodeAgentBlocked") : "nodeJobsBlocked")}
      </p>
      {expanded && (
        <ul className="list-disc space-y-1 pl-4">
          {release && <li>{tr("nodeWorkerRelease", release)}</li>}
          {refresh && <li>{tr("nodeRefreshHint")}</li>}
          {node.job_deadline !== 1 && <li>{tr("nodeFeatureHint", tr("nodeDeadline"))}</li>}
          {server.role === "trusted" && node.job_env_pipe !== 1 && (
            <li>{node.job_sandbox === 1 ? tr("nodeFeatureHint", tr("nodeEnvPipe")) : tr("nodePipeSandboxHint")}</li>
          )}
          {(checks?.root ?? server.user === "root") && <li>{tr("nodeRootHint")}</li>}
          {checks?.bwrap === false && <li>{tr("nodeProgramHint", "/usr/bin/bwrap", "Bubblewrap")}</li>}
          {checks?.prlimit === false && <li>{tr("nodeProgramHint", "/usr/bin/prlimit", "util-linux")}</li>}
          {(node.git === false || checks?.git === false) && <li>{tr("nodeGitHint")}</li>}
          {python === "unavailable" ? (
            <li>{tr("nodeProgramHint", "/usr/bin/python3", "Python 3.11+")}</li>
          ) : python === "outdated" ? (
            <li>{tr("nodePythonOld")}</li>
          ) : python === "failed" ? (
            <li>{tr("nodePythonFailed")}</li>
          ) : agent && node.agent_runtime === false ? (
            <li>{tr("nodeRuntimeHint")}</li>
          ) : null}
          {sandbox && !checks && <li>{tr("nodeIsolationHint")}</li>}
          {missingSize && <li>{tr("nodeBwrapSizeHint")}</li>}
          {jammyPackage && <li>{tr("nodeJammyPackageHint")}</li>}
          {missingSize && !jammyPackage && <li>{tr("nodeBwrapPackageHint")}</li>}
          {sandbox && !missingSize && checks?.bwrap && checks.prlimit && <li>{tr("nodePolicyHint")}</li>}
        </ul>
      )}
    </div>
  );
}

function UploadProgress({ upload }: { upload: NonNullable<Server["node_upload"]> }) {
  const { tr, locale } = useLanguage();
  const { received, reused, total, elapsed_seconds: elapsed } = upload;
  const label = tr(upload.updating ? "nodeUpdating" : "nodeInstalling");
  return (
    <div className="space-y-2 rounded-lg bg-[var(--bg2)] p-3 text-xs tabular-nums">
      <div className="flex justify-between gap-2 font-semibold">
        <span>{received === total ? tr("nodeVerifying") : label}</span>
        <span>{Math.floor((received * 100) / total)}%</span>
      </div>
      <progress
        className="j-relay-progress block h-2 w-full overflow-hidden rounded-full"
        aria-label={label}
        max={total}
        value={received}
      />
      <p>
        {tr("nodeReceived", tr("handoffBytes", received.toLocaleString(locale), total.toLocaleString(locale)), elapsed)}
      </p>
      {!!reused && <p className="j-muted">{tr("nodeReused", reused.toLocaleString(locale))}</p>}
    </div>
  );
}

function ServerCard({
  api,
  refresh,
  server,
  onProbe,
  onOffboard,
  humanAdmin,
  preparing,
  updatingOffline,
  admin,
}: {
  api: Api;
  refresh: () => Promise<void>;
  server: Server;
  onProbe: (action: ProbeAction) => Promise<Probe>;
  onOffboard: (done: boolean) => Promise<void>;
  humanAdmin: boolean;
  preparing: boolean;
  updatingOffline: boolean;
  admin: boolean;
}) {
  const { tr, term, time, locale } = useLanguage();
  const pending = server.status === "revoking";
  const manage = !pending && (admin || server.permissions?.manage);
  const operate = !pending && (admin || server.permissions?.operate);
  const [permissionsOpen, setPermissionsOpen] = useState(false);
  const [editing, setEditing] = useState<Server>();
  const editButton = useRef<HTMLButtonElement>(null);
  const restoreFocus = useRef(false);
  useLayoutEffect(() => {
    if (!editing && restoreFocus.current) {
      restoreFocus.current = false;
      editButton.current?.focus();
    }
  }, [editing]);
  const [saved, setSaved] = useState(false);
  const [expanded, setExpanded] = useState(pending);
  const [latest, setLatest] = useState<{ probe: Probe; previousAt: Server["probed_at"]; prepared: boolean }>();
  // A remounted card cannot consume the old card's receipt. Require a fresh comparison.
  const [prepareBlocked, setPrepareBlocked] = useState<"update" | "probe" | undefined>(updatingOffline ? "update" : undefined);
  // A refresh can fail or still contain the sample from before installation.
  const worker =
    latest && latest.previousAt === server.probed_at && humanAdmin && server.status === "ready"
      ? { ...server, last_probe: latest.probe }
      : server;
  const result = worker.last_probe ?? latest?.probe;
  const eligible =
    humanAdmin &&
    server.status === "ready" &&
    server.host_key_confirmed === 1 &&
    !!server.host_key_fingerprint.trim() &&
    (server.role === "worker" || server.role === "trusted") &&
    worker.last_probe?.node.os === "linux";
  const jobsReady = jobWorker(worker);
  const gib = (value?: number | null) =>
    value == null ? "—" : `${(value / 2 ** 30).toLocaleString(locale, { maximumFractionDigits: 2 })} GiB`;
  const [localBusy, setBusy] = useState<
    "probe" | "install" | "prepare" | "check" | "apply" | "offline" | "key" | "offboard" | null
  >(null);
  const upload = manage && server.node_upload;
  const busy = localBusy ?? (preparing ? "prepare" : updatingOffline ? "offline" : upload && (upload.updating ? "apply" : "install"));
  const [update, setUpdate] = useState<NodeUpdate>();
  const [error, setError] = useFeedback();
  const canPrepare = eligible && !jobsReady && !prepareBlocked;
  async function probe(action: Exclude<ProbeAction, { kind: "rollout" }> | "check" = "probe") {
    if (busy) return;
    const host = `${server.user}@${server.host}:${server.port}`;
    if (action === "prepare") {
      const target = tr("confirmPrepareWorker", host, server.host_key_fingerprint);
      if (!canPrepare || !window.confirm(`${target}\n\n${tr("prepareWorkerHint")}`)) return;
    }
    if (action === "install" && !window.confirm(tr("confirmNodeInstall", host))) return;
    if (typeof action === "object") {
      const { installed_sha256, bundled_sha256 } = action.update;
      if (action.kind === "offline" && (!eligible || jobsReady || installed_sha256 === bundled_sha256)) return;
      const prompt =
        action.kind === "offline"
          ? tr("confirmOfflineNode", host, server.host_key_fingerprint, installed_sha256, bundled_sha256)
          : tr("confirmNodeUpdate", host);
      if (!window.confirm(prompt)) return;
    }
    setBusy(typeof action === "object" ? action.kind : action);
    setUpdate(undefined);
    setError("");
    setExpanded(true);
    try {
      if (action === "check") {
        const next = await api<NodeUpdate>(`/api/v1/servers/${encodeURIComponent(server.id)}/node-update`, {
          method: "POST",
          body: JSON.stringify({ action: "check" }),
          signal: AbortSignal.timeout(45000),
        });
        if (!validNodeUpdate(next)) throw new ApiError("node_check_invalid", 502);
        setUpdate(next);
        // Discarding the displayed hashes must not clear a known mismatch.
        // A successful probe alone can be from the old, still-running node.
        if (next.installed_sha256 !== next.bundled_sha256) setPrepareBlocked("update");
        else if (prepareBlocked === "update") setPrepareBlocked("probe");
      } else {
        const probe = await onProbe(action);
        setLatest({ probe, previousAt: server.probed_at, prepared: action === "prepare" });
        if (typeof action === "object" || (action === "probe" && prepareBlocked === "probe")) setPrepareBlocked(undefined);
        if (typeof action === "object") {
          const { arch, bundled_sha256 } = action.update;
          setUpdate({ arch, installed_sha256: bundled_sha256, bundled_sha256 });
        }
      }
    } catch (e) {
      if (typeof action === "object") setPrepareBlocked("update");
      if (action === "prepare") {
        setLatest(undefined);
        if (e instanceof ApiError && e.code === "worker_prepare_update") setPrepareBlocked("update");
        if (e instanceof ApiError && e.code === "node_receipt_unknown") setPrepareBlocked("probe");
      }
      setError(asError(e));
    } finally {
      setBusy(null);
    }
  }
  const online = statusKind(server.status) === "ok" || server.status === "online";
  return (
    <div className="j-card flex min-w-0 flex-col gap-3 p-4 [overflow-wrap:anywhere]">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2 className="flex min-w-0 items-center gap-2 text-[15px] font-bold">
          <span className={`h-2 w-2 shrink-0 rounded-full ${online ? "bg-[var(--ok)]" : "bg-[var(--faint)]"}`} />
          {server.name}
        </h2>
        <div className="flex shrink-0 items-center gap-1">
          <Chip value={server.status || "pending"} />
          {manage && (
            <button
              ref={editButton}
              className="j-btn j-btn-sm"
              aria-haspopup="dialog"
              disabled={!!busy}
              onClick={() => {
                setSaved(false);
                setEditing(server);
              }}
            >
              <Icon name="gear" size={14} />
              {tr("editServer")}
            </button>
          )}
        </div>
      </div>
      {/* A rename can move the card in the sorted list. Moving an open native dialog breaks modality. */}
      {editing &&
        manage &&
        createPortal(
          <EditServer
            api={api}
            server={editing}
            refresh={refresh}
            close={(done) => {
              restoreFocus.current = true;
              setSaved(done);
              setEditing(undefined);
            }}
          />,
          document.body,
        )}
      {saved && (
        <p className="text-xs text-[var(--ok)]" role="status">
          {tr("serverSaved")}
        </p>
      )}
      <div className="font-mono text-xs text-[var(--muted)]">
        {server.user}@{server.host}:{server.port}
      </div>
      <p className="text-xs text-[var(--muted)]">
        {server.region || tr("noRegion")} · {term(server.role)}
      </p>
      {result && (
        <div className="space-y-1">
          <NodeDisk sample={result.node} />
          {server.probed_at && (
            <p className="text-xs text-[var(--muted)]">{tr("lastSuccessfulProbe", time(server.probed_at))}</p>
          )}
        </div>
      )}
      <div className="flex flex-wrap gap-1.5">
        <span className="j-chip">
          {server.host_key_confirmed ? tr("identityVerified") : tr("awaitingVerification")}
        </span>
        <span className="j-chip">SSH</span>
        {server.permissions &&
          (["manage", "operate", "can_use", "deploy"] as const).map(
            (k) =>
              server.permissions?.[k] && (
                <span key={k} className="j-chip">
                  {tr(
                    (
                      {
                        manage: "rightManage",
                        operate: "rightOperate",
                        can_use: "rightUse",
                        deploy: "rightDeploy",
                      } as const
                    )[k],
                  )}
                </span>
              ),
          )}
      </div>
      <WorkerChecks server={worker} expanded={expanded} />
      {server.host_key_fingerprint && (
        <p className="truncate font-mono text-[10px] text-[var(--faint)]" title={server.host_key_fingerprint}>
          {server.host_key_fingerprint}
        </p>
      )}
      {expanded && (
        <div className="space-y-2 rounded-lg bg-[var(--bg2)] p-3 text-xs [overflow-wrap:anywhere]">
          <p>
            {tr("concurrency")}
            {server.capacity} {tr("labels")}
            {server.labels === "[]" ? tr("noneLabel") : JSON.parse(server.labels).join(" · ")}
          </p>
          <p>
            {tr("hostFingerprint")}
            {server.host_key_fingerprint || tr("notSet")}
          </p>
          {result && (
            <div className="space-y-2" role="status">
              <p>
                jewel-node {result.node.version || "—"} · {result.node.os} / {result.node.arch}
              </p>
              <p>{tr("nodeResources", result.node.parallelism, gib(result.node.memory_total_bytes))}</p>
              <div className="flex flex-wrap gap-1.5">
                {(
                  [
                    ["Git", result.node.git],
                    [tr("nodeAgentRuntime"), result.node.agent_runtime],
                    [tr("nodeAgentSandbox"), result.node.agent_sandbox === 1],
                    ...(server.role === "worker"
                      ? ([[tr("nodePlannerHarness"), result.node.planner_harness === 1]] as const)
                      : []),
                    ["Docker", result.node.docker],
                    ["Podman", result.node.podman],
                    ["Bubblewrap", result.node.bubblewrap],
                    [tr("nodeSandbox"), result.node.job_sandbox === 1],
                    [tr("nodeDeadline"), result.node.job_deadline === 1],
                    [tr("nodeEnvPipe"), result.node.job_env_pipe === 1],
                    [tr("nodeUserNamespace"), result.node.user_namespace],
                    [tr("nodeSystemdUser"), result.node.systemd_user],
                  ] as const
                ).map(([label, present]) => (
                  <span key={label} className="j-chip h-auto min-h-[22px] max-w-full whitespace-normal">
                    {label} · {present == null ? "—" : present ? tr("nodeDetected") : tr("nodeNotDetected")}
                  </span>
                ))}
              </div>
              {result.link && (
                <p>
                  {tr(
                    "nodeLink",
                    (result.link.rtt_us / 1000).toFixed(1),
                    (result.link.bytes_per_second / 1024).toFixed(1),
                  )}
                </p>
              )}
            </div>
          )}
          {eligible && (latest?.prepared || !jobsReady || busy === "prepare") && (
            <div className="space-y-2 leading-relaxed">
              {latest?.prepared && !busy && (
                <p role="status" className={jobsReady ? "text-[var(--ok)]" : "text-[var(--warn)]"}>
                  {tr(jobsReady ? "workerPrepared" : "workerStillBlocked")}
                </p>
              )}
              {(!jobsReady || busy === "prepare") && (
                <>
                  <p>
                    {tr(
                      prepareBlocked === "update" ? "prepareWorkerUpdate" : prepareBlocked ? "prepareWorkerProbe" : "prepareWorkerHint",
                    )}
                  </p>
                  <button
                    type="button"
                    className="j-btn j-btn-sm h-auto min-h-9 max-w-full whitespace-normal py-1 max-sm:min-h-11"
                    data-prepare-worker={server.id}
                    disabled={!!busy || !canPrepare}
                    onClick={() => probe("prepare")}
                  >
                    {tr(busy === "prepare" ? "preparingWorker" : "prepareWorker")}
                  </button>
                </>
              )}
            </div>
          )}
          {manage && !!server.host_key_confirmed && (
            <div className="space-y-2 [&_.j-btn]:h-auto [&_.j-btn]:min-h-11 [&_.j-btn]:max-w-full [&_.j-btn]:whitespace-normal [&_.j-btn]:py-1">
              <button className="j-btn j-btn-sm" disabled={!!busy} onClick={() => probe("check")}>
                {busy === "check"
                  ? tr("checking")
                  : busy === "apply" || busy === "offline"
                    ? tr("nodeUpdating")
                    : tr("checkNodeUpdate")}
              </button>
              {update && (
                <div role="status" className="space-y-2">
                  <p>
                    {tr("installedNodeHash")} <code>{update.installed_sha256}</code>
                  </p>
                  {update.installed_sha256 === update.bundled_sha256 ? (
                    <p>{tr("nodeMatches")}</p>
                  ) : (
                    <>
                      <p>
                        {tr("bundledNodeHash")} <code>{update.bundled_sha256}</code>
                      </p>
                      {update.resume && (
                        <p data-node-resume={server.id}>
                          {tr("nodeResumeVerified", update.resume.verified_bytes, update.resume.total_bytes)}
                        </p>
                      )}
                      <button
                        className="j-btn j-btn-sm j-btn-primary"
                        disabled={!!busy}
                        onClick={() => probe({ kind: "apply", update })}
                      >
                        {tr("applyNodeUpdate")}
                      </button>
                      {eligible && !jobsReady && (
                        <div className="space-y-2 border-t border-[var(--line)] pt-2 leading-relaxed">
                          <p id={`offline-hint-${server.id}`}>{tr("offlineNodeHint")}</p>
                          <button
                            type="button"
                            className="j-btn j-btn-sm"
                            data-node-offline={server.id}
                            aria-describedby={`offline-hint-${server.id}`}
                            disabled={!!busy}
                            onClick={() => probe({ kind: "offline", update })}
                          >
                            {tr("applyOfflineNode")}
                          </button>
                        </div>
                      )}
                    </>
                  )}
                </div>
              )}
            </div>
          )}
          {manage && !!server.host_key_confirmed && (
            <PageBoundary inline>
              <KeyRotation
                api={api}
                server={server}
                disabled={!!busy}
                onBusy={(active) => {
                  if (active) setError("");
                  setBusy(active ? "key" : null);
                }}
              />
            </PageBoundary>
          )}
          {(admin || manage || operate) && (!busy || busy === "key" || busy === "offboard") && (
            <PageBoundary inline>
              <ProbeHistory api={api} server={server} />
            </PageBoundary>
          )}
          {humanAdmin && !!server.host_key_confirmed && (
            <PageBoundary inline>
              <OffboardServer
                api={api}
                server={server}
                disabled={!!busy}
                onBusy={(active) => {
                  if (active) setError("");
                  setBusy(active ? "offboard" : null);
                }}
                onResult={onOffboard}
              />
            </PageBoundary>
          )}
          {error && (
            <p role="alert" className="text-[var(--bad)]">
              {error}
            </p>
          )}
        </div>
      )}
      {upload && <UploadProgress upload={upload} />}
      {manage && !!server.host_key_confirmed && !result && !busy && server.status === "pending" && (
        <p className="text-xs text-[var(--muted)]">{tr("nodeFirstInstall")}</p>
      )}
      <div className="grid grid-cols-2 gap-2 [&_.j-btn]:h-auto [&_.j-btn]:min-h-8 [&_.j-btn]:whitespace-normal [&_.j-btn]:py-1 max-[620px]:[&_.j-btn]:min-h-11">
        <button
          className="j-btn j-btn-sm"
          disabled={busy === "offboard" || busy === "key" || (busy === "prepare" && expanded)}
          aria-expanded={expanded}
          onClick={() => setExpanded(!expanded)}
        >
          {expanded ? tr("collapse") : tr("details")}
        </button>
        {(manage || operate) && (
          <button className="j-btn j-btn-sm" disabled={!!busy || !server.host_key_confirmed} onClick={() => probe()}>
            {busy === "probe" ? tr("checking") : tr("checkCapabilities")}
          </button>
        )}
        {manage && !!server.host_key_confirmed && !online && (
          <button
            className={`j-btn j-btn-sm col-span-full ${server.status === "pending" ? "j-btn-primary" : ""}`}
            disabled={!!busy}
            onClick={() => probe("install")}
          >
            {busy === "install" ? tr("nodeInstalling") : tr("installNode")}
          </button>
        )}
        {operate && server.role === "deploy" && server.status === "ready" && (
          <a className="j-btn j-btn-sm col-span-full" href={`#/servers/${server.id}/engine`}>
            {tr("containersAndImages")}
          </a>
        )}
        {manage && server.role !== "trusted" && (
          <button
            className="j-btn j-btn-sm col-span-full"
            aria-expanded={permissionsOpen}
            onClick={() => setPermissionsOpen(!permissionsOpen)}
          >
            <Icon name="shield" size={14} />
            {tr("serverPermissions")}
          </button>
        )}
      </div>
      {manage && server.role !== "trusted" && permissionsOpen && (
        <PageBoundary inline>
          <ServerAccess api={api} id={server.id} role={server.role} admin={admin} />
        </PageBoundary>
      )}
    </div>
  );
}

function EditServer({
  api,
  server,
  refresh,
  close,
}: {
  api: Api;
  server: Server;
  refresh: () => Promise<void>;
  close: (saved: boolean) => void;
}) {
  const { tr, term } = useLanguage();
  const errorText = useErrorText();
  const expected = {
    name: server.name,
    region: server.region,
    labels: JSON.parse(server.labels) as string[],
    capacity: server.capacity,
  };
  const [name, setName] = useState(expected.name);
  const [region, setRegion] = useState(expected.region);
  const [labels, setLabels] = useState(expected.labels.join(", "));
  const [capacity, setCapacity] = useState(String(server.role === "deploy" ? 1 : expected.capacity));
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<Error>();
  const nameField = useRef<HTMLInputElement>(null);
  const alert = useRef<HTMLParagraphElement>(null);
  const conflict = error instanceof ApiError && error.code === "server_name_taken";
  const stale =
    error instanceof ApiError && (error.code === "server_settings_changed" || error.code === "server_edit_unknown");
  useLayoutEffect(() => {
    if (!saving) (error && !conflict ? alert : nameField).current?.focus();
  }, [error, conflict, saving]);
  const settings = {
    name,
    region,
    capacity: Number(capacity),
    labels:
      labels === expected.labels.join(", ")
        ? expected.labels
        : [
            ...new Set(
              labels
                .split(/[,，]/)
                .map((s) => s.trim())
                .filter(Boolean),
            ),
          ],
  };
  async function submit() {
    if (saving || stale) return;
    setSaving(true);
    setError(undefined);
    try {
      const reply = await api<typeof settings>(`/api/v1/servers/${encodeURIComponent(server.id)}/settings`, {
        method: "PUT",
        body: JSON.stringify({ expected, settings }),
        signal: AbortSignal.timeout(15000),
      });
      if (
        reply?.name !== name ||
        reply.region !== region ||
        reply.capacity !== settings.capacity ||
        JSON.stringify(reply.labels) !== JSON.stringify(settings.labels)
      )
        throw new ApiError("server_edit_unknown", 0);
      await refresh();
      close(true);
    } catch (e) {
      const failure =
        e instanceof ApiError && (!e.status || e.status >= 500) ? new ApiError("server_edit_unknown", 0) : asError(e);
      if (failure.message === "server_settings_changed" || failure.message === "server_edit_unknown") await refresh();
      setError(failure);
      setSaving(false);
    }
  }
  return (
    <CreateDialog type="editServer" saving={saving} close={() => close(false)}>
      <form
        className="flex min-h-0 flex-col"
        onSubmit={(e) => {
          e.preventDefault();
          void submit();
        }}
      >
        <fieldset
          disabled={saving || stale}
          className="grid min-w-0 grid-cols-2 gap-4 overflow-y-auto overscroll-contain p-5 max-[620px]:grid-cols-1 max-[620px]:p-4 max-[620px]:[&_.j-input]:h-11 max-[620px]:[&_.j-input]:text-base"
        >
          <div className="col-span-full space-y-1 rounded-lg bg-[var(--bg2)] p-3 text-xs text-[var(--muted)]">
            <p className="font-mono text-[var(--text)]">
              {server.user}@{server.host}:{server.port} · {term(server.role)}
            </p>
            <p>{tr("serverIdentityHint")}</p>
          </div>
          <Field label={tr("name")}>
            <input
              className="j-input"
              required
              ref={nameField}
              autoCapitalize="none"
              spellCheck={false}
              pattern="(?!\.{1,2}$)[A-Za-z0-9_.\-]{1,100}"
              title={tr("useOnlyLettersNumbersUnderscoresDotsAnd")}
              aria-invalid={conflict}
              aria-describedby={conflict ? "server-edit-error" : undefined}
              value={name}
              onChange={(e) => {
                setName(e.target.value);
                if (conflict) setError(undefined);
              }}
            />
          </Field>
          <Field label={tr("region")}>
            <input className="j-input" value={region} onChange={(e) => setRegion(e.target.value)} />
          </Field>
          {server.role !== "deploy" && (
            <Field label={tr("concurrencyLabel")}>
              <input
                className="j-input"
                type="number"
                min="1"
                max="1024"
                required
                value={capacity}
                onChange={(e) => setCapacity(e.target.value)}
              />
            </Field>
          )}
          <Field label={tr("serverLabels")} full={server.role === "deploy"}>
            <input
              className="j-input"
              autoCapitalize="none"
              spellCheck={false}
              maxLength={512}
              placeholder="linux, x86_64"
              value={labels}
              onChange={(e) => setLabels(e.target.value)}
            />
          </Field>
        </fieldset>
        {error && (
          <p
            role="alert"
            tabIndex={-1}
            ref={alert}
            id="server-edit-error"
            className="px-5 pb-2 text-sm text-[var(--bad)]"
          >
            {errorText(error)}
          </p>
        )}
        <footer className="flex shrink-0 justify-end gap-2 border-t border-[var(--line)] p-4">
          <button className="j-btn" type="button" disabled={saving} onClick={() => close(false)}>
            {tr("cancel")}
          </button>
          <button
            className="j-btn j-btn-primary"
            disabled={
              saving ||
              stale ||
              (name === expected.name &&
                region === expected.region &&
                settings.capacity === expected.capacity &&
                JSON.stringify(settings.labels) === JSON.stringify(expected.labels))
            }
          >
            {tr(saving ? "working" : "saveChanges")}
          </button>
        </footer>
      </form>
    </CreateDialog>
  );
}
