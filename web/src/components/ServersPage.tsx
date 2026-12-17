// SPDX-License-Identifier: GPL-3.0-or-later
"use client";

import { lazy, useState } from "react";
import { asError, useFeedback, useLanguage } from "../i18n";
import { Icon } from "./Icon";
import type { Api, DataState, NodeUpdate, Probe, ProbeAction, Server } from "./JewelApp";
import { NodeDisk } from "./NodeDisk";
import { PageBoundary } from "./PageBoundary";
import { Chip, Empty, PageHead, statusKind } from "./RunShared";

const ProbeHistory = lazy(() => import("./ProbeHistory").then((m) => ({ default: m.ProbeHistory })));
const KeyRotation = lazy(() => import("./ProbeHistory").then((m) => ({ default: m.KeyRotation })));
const OffboardServer = lazy(() => import("./ProbeHistory").then((m) => ({ default: m.OffboardServer })));
const ServerAccess = lazy(() => import("./ServerAccess").then((m) => ({ default: m.ServerAccess })));

export default function ServersPage({
  api,
  data,
  onAdd,
  onProbe,
  refresh,
}: {
  api: Api;
  data: DataState;
  onAdd: () => void;
  onProbe: (id: string, action: ProbeAction) => Promise<Probe>;
  refresh: () => Promise<void>;
}) {
  const { tr } = useLanguage();
  const [removed, setRemoved] = useState("");
  return (
    <>
      <PageHead
        title={tr("serverPool")}
        description={tr("connectOverSshToUseAServer")}
        action={
          data.identity?.is_superadmin && (
            <div className="flex flex-wrap gap-2">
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
              admin={!!data.identity?.is_superadmin}
              onProbe={(action) => onProbe(server.id, action)}
              onOffboard={(done) => {
                if (done) setRemoved(server.name);
                void refresh();
              }}
              key={server.id}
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
function ServerCard({
  api,
  server,
  onProbe,
  onOffboard,
  admin,
}: {
  api: Api;
  server: Server;
  onProbe: (action: ProbeAction) => Promise<Probe>;
  onOffboard: (done: boolean) => void;
  admin: boolean;
}) {
  const { tr, term, time, locale } = useLanguage();
  const pending = server.status === "revoking";
  const manage = !pending && (admin || server.permissions?.manage);
  const operate = !pending && (admin || server.permissions?.operate);
  const [permissionsOpen, setPermissionsOpen] = useState(false);
  const [expanded, setExpanded] = useState(pending);
  const [latest, setLatest] = useState<Probe | null>(null);
  const result = server.last_probe ?? latest;
  const gib = (value?: number | null) =>
    value == null ? "—" : `${(value / 2 ** 30).toLocaleString(locale, { maximumFractionDigits: 2 })} GiB`;
  const [busy, setBusy] = useState<"probe" | "install" | "check" | "apply" | "key" | "offboard" | null>(null);
  const [update, setUpdate] = useState<NodeUpdate>();
  const [error, setError] = useFeedback();
  async function probe(action: ProbeAction | "check" = "probe") {
    const host = `${server.user}@${server.host}:${server.port}`;
    if (action === "install" && !window.confirm(tr("confirmNodeInstall", host))) return;
    if (typeof action === "object" && !window.confirm(tr("confirmNodeUpdate", host))) return;
    setBusy(typeof action === "object" ? "apply" : action);
    setUpdate(undefined);
    setError("");
    setExpanded(true);
    try {
      if (action === "check") {
        setUpdate(
          await api<NodeUpdate>(`/api/v1/servers/${encodeURIComponent(server.id)}/node-update`, {
            method: "POST",
            body: JSON.stringify({ action: "check" }),
          }),
        );
      } else {
        setLatest(await onProbe(action));
        if (typeof action === "object") setUpdate({ ...action, installed_sha256: action.bundled_sha256 });
      }
    } catch (e) {
      setError(asError(e));
    } finally {
      setBusy(null);
    }
  }
  const online = statusKind(server.status) === "ok" || server.status === "online";
  return (
    <div className="j-card flex min-w-0 flex-col gap-3 p-4 [overflow-wrap:anywhere]">
      <div className="flex items-center justify-between">
        <h2 className="flex items-center gap-2 text-[15px] font-bold">
          <span className={`h-2 w-2 rounded-full ${online ? "bg-[var(--ok)]" : "bg-[var(--faint)]"}`} />
          {server.name}
        </h2>
        <Chip value={server.status || "pending"} />
      </div>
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
                  <span key={label} className="j-chip">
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
          {manage && !!server.host_key_confirmed && (
            <div className="space-y-2">
              <button className="j-btn j-btn-sm" disabled={!!busy} onClick={() => probe("check")}>
                {busy === "check" ? tr("checking") : busy === "apply" ? tr("nodeUpdating") : tr("checkNodeUpdate")}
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
                      <button className="j-btn j-btn-sm j-btn-primary" disabled={!!busy} onClick={() => probe(update)}>
                        {tr("applyNodeUpdate")}
                      </button>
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
          {admin && !!server.host_key_confirmed && (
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
      <div className="grid grid-cols-2 gap-2 [&_.j-btn]:h-auto [&_.j-btn]:min-h-8 [&_.j-btn]:whitespace-normal [&_.j-btn]:py-1 max-[620px]:[&_.j-btn]:min-h-11">
        <button
          className="j-btn j-btn-sm"
          disabled={busy === "offboard"}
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
          <button className="j-btn j-btn-sm col-span-full" disabled={!!busy} onClick={() => probe("install")}>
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
