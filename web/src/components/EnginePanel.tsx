// SPDX-License-Identifier: GPL-3.0-or-later
import { asError, useFeedback, useLanguage, useNotice, type Message, type Notice } from "../i18n";
import { useCallback, useEffect, useRef, useState } from "react";
import { ContainerHistory, type Stats } from "./ContainerHistory";
import type { Api } from "./JewelApp";

type Owner = { repo: string; env: string; deployment: string };
type Port = { IP?: string; PublicPort?: number; PrivatePort: number; Type: string };
type Container = {
  id: string;
  name: string;
  image: string;
  status: string;
  state: string;
  ports: Port[] | null;
  owner: Owner | null;
};
type Image = {
  id: string;
  tags: string[] | null;
  owner: Owner | null;
  used_by: string[] | null;
  pinned: boolean;
  reclaimable: boolean;
  size: number;
};
type Plan = { items: Image[]; keep: number; preview: string };
type Usage = {
  image_bytes: number | null;
  unreferenced_images: number | null;
  writable_bytes: number | null;
  volume_bytes: number | null;
  build_cache: { bytes: number; idle_bytes: number } | null;
};
type Resource = { name: string; driver: string; scope: string; owner: Owner | null };
type Inspect = { started_at: string; image: string; env_names: string[]; restarts: number; state: string };
type Query = <T>(method: string, params?: Record<string, unknown>, signal?: AbortSignal) => Promise<T>;
const tabs = ["overview", "containers", "images", "volumes", "networks", "portAudit", "projects"] as const;
type Inventory = {
  complete: boolean;
  items: { protocol: "tcp" | "udp"; address: string; pid: number | null; container: string | null }[];
};
type Tab = (typeof tabs)[number];
type Snapshot = {
  tab: Tab;
  info?: { rootless: boolean; version: string; containers: number; images: number };
  containers?: Container[];
  images?: Plan;
  listeners?: Inventory;
  resources?: Resource[];
};

function bytes(value: number | null) {
  if (value == null) return "—";
  const index = Math.min(4, Math.floor(Math.log2(Math.max(1, value)) / 10));
  return `${(value / 1024 ** index).toFixed(index ? 1 : 0)} ${["B", "KiB", "MiB", "GiB", "TiB"][index]}`;
}
function EngineStorage({ query }: { query: Query }) {
  const { tr } = useLanguage();
  const [usage, setUsage] = useState<Usage>();
  const [error, setError] = useFeedback();
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    query<Usage>("df", {}, signal).then(
      (data) => !signal.aborted && setUsage(data),
      (e) => !signal.aborted && setError(asError(e)),
    );
    return () => controller.abort();
  }, [query]);
  const cache = usage?.build_cache;
  return (
    <section className="j-card" aria-busy={!error && !usage}>
      <h2 className="j-card-head font-bold">{tr("engineStorage")}</h2>
      {!usage ? (
        <p role="status" className="p-4 text-[var(--muted)]">
          {error || tr("loadingMetrics")}
        </p>
      ) : (
        <>
          <dl className="grid grid-cols-2 gap-3 p-4 xl:grid-cols-4">
            {(
              [
                ["images", usage.image_bytes, tr("unreferencedImages", usage.unreferenced_images)],
                ["engineBuildCache", cache?.bytes ?? null, tr("idleCache", bytes(cache?.idle_bytes ?? null))],
                ["engineWritableLayers", usage.writable_bytes],
                ["volumes", usage.volume_bytes],
              ] as const
            ).map(([label, size, hint]) => (
              <div key={label} className="rounded-lg bg-[var(--bg2)] p-3 text-xs text-[var(--muted)]">
                <dt>{tr(label)}</dt>
                <dd className="mt-1 text-lg font-bold text-[var(--text)] tabular-nums">{bytes(size)}</dd>
                {hint && <dd>{hint}</dd>}
              </div>
            ))}
          </dl>
          <p className="px-4 pb-4 text-xs text-[var(--muted)]">{tr("engineStorageScope")}</p>
        </>
      )}
    </section>
  );
}

function Ownership({ owner }: { owner: Owner | null }) {
  const { tr } = useLanguage();
  return owner ? (
    <p className="text-xs text-[var(--muted)]">
      {owner.repo} · {owner.env} {tr("deployment")} {owner.deployment}
    </p>
  ) : (
    <span className="j-chip">{tr("unmanagedReadOnly")}</span>
  );
}

function Drawer({
  container: c,
  serverId,
  api,
  query,
  close,
  changed,
}: {
  container: Container;
  serverId: string;
  api: Api;
  query: Query;
  close: () => void;
  changed: (message: Notice) => void;
}) {
  const { tr, term, time } = useLanguage();
  const dialog = useRef<HTMLDialogElement>(null);
  const [tab, setTab] = useState<"logs" | "metrics" | "containerHistory" | "details">("logs");
  const history = tab === "containerHistory";
  const [logs, setLogs] = useState<string>();
  const [stats, setStats] = useState<Stats>();
  const [inspect, setInspect] = useState<Inspect>();
  const [error, setError] = useFeedback();
  const [actionError, setActionError] = useFeedback();
  const [busy, setBusy] = useState(false);
  const [refresh, setRefresh] = useState(0);
  const [follow, setFollow] = useState(true);
  const [copied, setCopied] = useState(false);
  const [action, setAction] = useState("");
  const [name, setName] = useState("");
  const actions: Record<string, Message> =
    c.state === "running" ? { restart: "restart", stop: "stop" } : { start: "start", rm: "delete" };
  useEffect(() => {
    const d = dialog.current!;
    d.showModal();
    return () => d.close();
  }, []);
  useEffect(() => {
    if (busy || tab === "containerHistory") return;
    const controller = new AbortController();
    const signal = controller.signal;
    let timer: number;
    async function read() {
      try {
        const params = { resource: c.id };
        if (tab === "logs") {
          const data = await query<{ logs: string }>("logs", params, signal);
          if (!signal.aborted) setLogs(data.logs);
        } else if (tab === "metrics") {
          const data = await query<Stats>("stats", params, signal);
          if (!signal.aborted) setStats(data);
        } else {
          const data = await query<Inspect>("inspect", params, signal);
          if (!signal.aborted) setInspect(data);
        }
        if (!signal.aborted) {
          setError("");
          if (follow && tab !== "details") timer = window.setTimeout(read, 5000);
        }
      } catch (e) {
        if (!signal.aborted) setError(asError(e));
      }
    }
    void read();
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [c.id, tab, query, refresh, follow, busy]);
  async function operate() {
    if (busy || name !== c.name || !action) return;
    setBusy(true);
    setActionError("");
    try {
      await query(action, { resource: c.id, confirmation: name });
      changed((tr) => tr("actionCompleted", c.name, tr(actions[action])));
    } catch (e) {
      setActionError(asError(e));
      setBusy(false);
      setFollow(false);
    }
  }
  return (
    <dialog
      ref={dialog}
      aria-label={tr("containerName", c.name)}
      onClose={(event) => {
        if (!event.currentTarget.open) close();
      }}
      onCancel={(e) => {
        e.preventDefault();
        if (!busy) close();
      }}
      className="fixed inset-y-0 right-0 left-auto m-0 h-dvh max-h-none w-[600px] max-w-full overflow-y-auto border-l border-[var(--line)] bg-[var(--card)] p-5 text-sm text-[var(--text)] shadow-xl backdrop:bg-black/30"
    >
      <div className="flex items-center justify-between gap-2">
        <h2 className="text-lg font-bold">{c.name}</h2>
        <button className="j-btn j-btn-sm min-h-11 min-w-11 shrink-0" disabled={busy} onClick={close}>
          {tr("close")}
        </button>
      </div>
      <div className="my-3 space-y-1 break-all">
        <Ownership owner={c.owner} />
        <p className="font-mono text-xs">{c.image}</p>
      </div>
      <div className="flex flex-wrap items-center gap-2 border-y border-[var(--line2)] py-3">
        {(["logs", "metrics", "containerHistory", "details"] as const).map((t) => (
          <button
            key={t}
            type="button"
            data-container-history-tab={t === "containerHistory" ? "" : undefined}
            className={`j-btn j-btn-sm min-h-11 min-w-11 ${t === tab ? "j-btn-primary" : ""}`}
            disabled={busy}
            aria-pressed={t === tab}
            onClick={() => {
              if (t === tab) return;
              setTab(t);
              setError("");
              setCopied(false);
            }}
          >
            {tr(t)}
          </button>
        ))}
        {(tab === "logs" || tab === "metrics") && (
          <label className="ml-auto flex items-center gap-1 text-xs">
            <input type="checkbox" checked={follow} onChange={(e) => setFollow(e.target.checked)} />
            {tr("autoRefresh")}
          </label>
        )}
        {!history && (
          <button className="j-btn j-btn-sm" onClick={() => setRefresh((n) => n + 1)}>
            {tr("refresh")}
          </button>
        )}
      </div>
      {!history && (actionError || error) && (
        <p role="alert" className="my-2 text-[var(--bad)]">
          {actionError || error}
        </p>
      )}
      <div className="my-4 grid min-w-0 grid-cols-1 gap-3">
        {history ? (
          <ContainerHistory api={api} serverId={serverId} containerId={c.id} bytes={bytes} running={c.state === "running"} />
        ) : tab === "logs" ? (
          <>
            <pre className="max-h-[50vh] min-h-28 overflow-auto rounded-lg bg-[var(--bg2)] p-3 font-mono text-xs whitespace-pre-wrap break-all">
              {logs === undefined ? tr("loadingLogs") : logs || tr("noLogsYet")}
            </pre>
            <p className="text-xs text-[var(--muted)]">{tr("lastLinesRegisteredKeysAndCommonCredentials")}</p>
          </>
        ) : tab === "metrics" ? (
          stats ? (
            <div className="grid grid-cols-2 gap-2">
              {Object.entries({
                CPU: stats.cpu == null ? "—" : `${stats.cpu.toFixed(2)}%`,
                [tr("memory")]: `${bytes(stats.memory)} / ${bytes(stats.limit)}`,
                [tr("networkIO")]: `${bytes(stats.rx)} / ${bytes(stats.tx)}`,
                [tr("diskIO")]: `${bytes(stats.read)} / ${bytes(stats.write)}`,
              }).map(([k, v]) => (
                <div key={k} className="rounded-lg bg-[var(--bg2)] p-3">
                  <p className="text-xs text-[var(--muted)]">{k}</p>
                  <b>{v}</b>
                </div>
              ))}
            </div>
          ) : (
            tr("loadingMetrics")
          )
        ) : inspect ? (
          <div className="space-y-2 break-all">
            <p>
              {tr("status")}
              {term(inspect.state)}
            </p>
            <p>
              {tr("started")}
              {time(inspect.started_at)}
            </p>
            <p>
              {tr("image")}
              {inspect.image}
            </p>
            <p>
              {tr("restarts")}
              {inspect.restarts}
            </p>
            <p>{tr("environmentVariables")}</p>
            {inspect.env_names.map((n, i) => (
              <p key={i} className="font-mono text-xs">
                {n}=••••••
              </p>
            ))}
          </div>
        ) : (
          tr("loadingDetails")
        )}
        {!history && (
          <button
            className="j-btn j-btn-sm justify-self-start"
            onClick={async () => {
              try {
                await navigator.clipboard.writeText(
                  JSON.stringify({ name: c.name, status: c.status, stats, logs, inspect }, null, 2),
                );
                setCopied(true);
              } catch {
                setActionError("yourBrowserCannotAccessTheClipboardCopy");
              }
            }}
          >
            {copied ? tr("copied") : tr("copyDiagnostics")}
          </button>
        )}
      </div>
      {!history && c.owner && (
        <div className="flex flex-wrap gap-2 border-t border-[var(--line2)] pt-4">
          {Object.entries(actions).map(([method, label]) => (
            <button
              key={method}
              className={`j-btn j-btn-sm ${method === "rm" ? "j-btn-danger max-sm:hidden" : ""}`}
              disabled={busy}
              onClick={() => {
                setAction(method);
                setName("");
              }}
            >
              {tr(label)}
            </button>
          ))}
          {action && (
            <div className="grid w-full gap-2 rounded-lg bg-[var(--bg2)] p-3">
              <label>
                {tr("enterTheContainerName")} {c.name} {tr("toConfirm")}
                {tr(actions[action])}
                <input className="j-input mt-2" value={name} onChange={(e) => setName(e.target.value)} />
              </label>
              <button className="j-btn j-btn-primary" disabled={busy || name !== c.name} onClick={operate}>
                {busy ? tr("working") : tr("confirmAction", tr(actions[action]))}
              </button>
            </div>
          )}
        </div>
      )}
    </dialog>
  );
}

export function EnginePanel({
  server,
  api,
}: {
  server: { id: string; name: string };
  api: Api;
}) {
  const { tr, term } = useLanguage();
  const [tab, setTab] = useState<Tab>("overview");
  const [snapshot, setSnapshot] = useState<Snapshot>();
  const [selected, setSelected] = useState<Container>();
  const [refresh, setRefresh] = useState(0);
  const [error, setError] = useFeedback();
  const [notice, setNotice] = useNotice();
  const [keep, setKeep] = useState("5");
  const [preview, setPreview] = useState<Plan>();
  const [desktop, setDesktop] = useState(() => matchMedia("(width >= 820px)").matches);
  useEffect(() => {
    const media = matchMedia("(width >= 820px)");
    const change = () => {
      setDesktop(media.matches);
      setPreview(undefined);
    };
    media.addEventListener("change", change);
    return () => media.removeEventListener("change", change);
  }, []);
  const [busy, setBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const query: Query = useCallback(
    async <T,>(method: string, params: Record<string, unknown> = {}, signal?: AbortSignal) => {
      const result = await api<{ docker: T }>(`/api/v1/servers/${encodeURIComponent(server.id)}/docker`, {
        method: "POST",
        body: JSON.stringify({ method, ...params }),
        signal,
      });
      return result.docker;
    },
    [api, server.id],
  );
  useEffect(() => {
    const controller = new AbortController();
    const signal = controller.signal;
    async function load() {
      setError("");
      setSnapshot(undefined);
      setLoading(true);
      setPreview(undefined);
      try {
        const result: Snapshot = { tab };
        if (tab === "overview") result.info = await query("info", {}, signal);
        else if (tab === "containers" || tab === "projects")
          result.containers = (await query<{ items: Container[] }>("ps", {}, signal)).items;
        else if (tab === "images") result.images = await query("images.ls", {}, signal);
        else if (tab === "portAudit") result.listeners = await query("listeners", {}, signal);
        else
          result.resources = (
            await query<{ items: Resource[] }>(tab === "volumes" ? "volumes.ls" : "networks.ls", {}, signal)
          ).items;
        if (!signal.aborted) setSnapshot(result);
      } catch (e) {
        if (!signal.aborted) setError(asError(e));
      } finally {
        if (!signal.aborted) setLoading(false);
      }
    }
    void load();
    return () => controller.abort();
  }, [tab, query, refresh]);
  const current = snapshot?.tab === tab ? snapshot : undefined;
  const info = current?.info;
  const images = preview ?? current?.images;
  const candidates = preview?.items.filter((i) => i.reclaimable) ?? [];
  function changed(message: Notice) {
    setSelected(undefined);
    setPreview(undefined);
    setNotice(message);
    setRefresh((n) => n + 1);
  }
  async function prune(confirm: boolean) {
    if (busy || loading || (confirm && !desktop)) return;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      if (confirm && preview) {
        const result = await query<{ removed: string[] }>("images.prune", {
          keep: preview.keep,
          confirmation: preview.preview,
        });
        changed((tr) => tr("removedImages", result.removed.length));
      } else setPreview(await query<Plan>("images.prune", { keep: Number(keep) }));
    } catch (e) {
      setError(asError(e));
      setPreview(undefined);
    } finally {
      setBusy(false);
    }
  }
  const containers = current?.containers ?? [];
  const groups = tab === "projects" ? [...new Set(containers.map((c) => c.owner?.repo).filter(Boolean))] : [""];
  return (
    <div className="grid min-w-0 grid-cols-1 gap-4 text-sm [overflow-wrap:anywhere]">
      <div className="flex flex-wrap items-center gap-3">
        <a className="text-[var(--brand)]" href="#/servers">
          {tr("serverPool")}
        </a>
        <span>/</span>
        <h1 className="text-xl font-bold">{server.name}</h1>
        <button
          className="j-btn j-btn-sm ml-auto"
          disabled={busy || loading}
          onClick={() => {
            setNotice("");
            setRefresh((n) => n + 1);
          }}
        >
          {tr("refreshInventory")}
        </button>
      </div>
      <div className="flex flex-wrap gap-2">
        {tabs.map((t) => (
          <button
            key={t}
            aria-pressed={tab === t}
            disabled={busy}
            onClick={() => {
              if (t !== tab) {
                setTab(t);
                setNotice("");
                setPreview(undefined);
                setKeep("5");
              }
            }}
            className={`j-btn j-btn-sm max-[820px]:min-w-11 ${t === tab ? "j-btn-primary" : ""}`}
          >
            {tr(t)}
          </button>
        ))}
      </div>
      {error && (
        <p role="alert" className="text-[var(--bad)]">
          {error}
        </p>
      )}
      {notice && (
        <p role="status" className="text-[var(--ok)]">
          {notice}
        </p>
      )}
      {loading && <p>{tr("loadingDeploymentHost")}</p>}
      {info && (
        <section className="j-card grid gap-3 p-5">
          <h2 className="font-bold">Docker Engine · {info.version}</h2>
          <p>
            {info.containers} {tr("containersLabel")} {info.images} {tr("imagesLabel")}
          </p>
          <p className={info.rootless ? "text-[var(--ok)]" : "text-[var(--warn)]"}>
            {info.rootless ? tr("rootlessMode") : tr("standardModeDockerAccessGrantsRootPrivileges")}
          </p>
        </section>
      )}
      {info && <EngineStorage query={query} />}
      {current?.listeners && (
        <section className="j-card divide-y divide-[var(--line2)]">
          <div className="space-y-2 p-4">
            <h2 className="font-bold">{tr("nonLoopback", current.listeners.items.length)}</h2>
            <p className="text-xs text-[var(--muted)]">{tr("listenerScope")}</p>
            {!current.listeners.complete && (
              <p role="alert" className="text-[var(--warn)]">
                {tr("portAuditIncomplete")}
              </p>
            )}
          </div>
          {current.listeners.items.map((item, index) => (
            <div className="flex flex-wrap items-center gap-2 p-4" key={index}>
              <span className="j-chip">{item.protocol.toUpperCase()}</span>
              <code className="min-w-0 flex-1 basis-40">{item.address}</code>
              <span className="text-xs text-[var(--muted)]">
                {[
                  item.container && tr("listenerContainer", item.container.slice(0, 12)),
                  item.pid && tr("listenerProcess", item.pid),
                ]
                  .filter(Boolean)
                  .join(" · ") || term("unknown")}
              </span>
            </div>
          ))}
        </section>
      )}
      {current?.containers && (!containers.length || !groups.length) && (
        <p>
          {tr("nothingToShow")}
          {tr(tab)}
        </p>
      )}
      {current?.containers &&
        groups.map((group) => (
          <section className="j-card divide-y divide-[var(--line2)]" key={group}>
            {group && <h2 className="p-4 font-bold">{group}</h2>}
            {containers
              .filter((c) => !group || c.owner?.repo === group)
              .map((c) => (
                <div className="flex items-center gap-3 p-4" key={c.id}>
                  <div className="min-w-0 flex-1 space-y-1">
                    <b>{c.name}</b>{" "}
                    <span className={`j-chip ${c.state === "running" ? "j-chip-ok" : ""}`}>{term(c.state)}</span>
                    <p className="font-mono text-xs">{c.image}</p>
                    <Ownership owner={c.owner} />
                    {c.ports
                      ?.filter((port) => port.PublicPort)
                      .map((port, index) => (
                        <p
                          key={index}
                          className={`font-mono text-xs ${port.IP === "127.0.0.1" || port.IP === "::1" ? "" : "text-[var(--warn)]"}`}
                        >
                          {port.IP}:{port.PublicPort} → {port.PrivatePort}/{port.Type}
                        </p>
                      ))}
                  </div>
                  <button
                    className="j-btn j-btn-sm max-[820px]:min-w-11 max-[820px]:shrink-0"
                    aria-label={tr("viewNamed", c.name)}
                    onClick={() => setSelected(c)}
                  >
                    {tr("view")}
                  </button>
                </div>
              ))}
          </section>
        ))}
      {images && (
        <>
          <div className="j-card flex flex-wrap items-center gap-3 p-4">
            <label>
              {tr("forEachRepositoryAndEnvironmentKeepThe")}{" "}
              <input
                className="j-input inline-block max-w-20"
                type="number"
                min={1}
                max={100}
                value={keep}
                disabled={busy || loading}
                onChange={(e) => {
                  setKeep(e.target.value);
                  setPreview(undefined);
                }}
              />{" "}
              {tr("releases")}
            </label>
            <button
              className="j-btn j-btn-sm"
              disabled={loading || busy || !Number.isInteger(+keep) || +keep < 1 || +keep > 100}
              onClick={() => prune(false)}
            >
              {tr("previewCleanup")}
            </button>
            {preview && (
              <div className="w-full space-y-2" role="status">
                <p>
                  {tr("previewRemove")} {candidates.length} {tr("imagesInUseAndPinnedVersionsWill")}
                </p>
                {candidates.map((i) => (
                  <p className="font-mono text-xs" key={i.id}>
                    {i.tags?.join(", ")} · {bytes(i.size)} · {i.id}
                  </p>
                ))}
                {!!candidates.length && (
                  <>
                    <p className="text-xs text-[var(--muted)]">{tr("imageLayerSizes")}</p>
                    {desktop ? (
                      <button
                        className="j-btn j-btn-sm j-btn-danger"
                        disabled={busy || loading}
                        onClick={() => prune(true)}
                      >
                        {tr("confirmCleanup")} {candidates.length} {tr("imagesLabel")}
                      </button>
                    ) : (
                      <p className="text-xs">{tr("desktopCleanup")}</p>
                    )}
                  </>
                )}
              </div>
            )}
          </div>
          <div className="j-card divide-y divide-[var(--line2)]">
            {!images.items.length && <p className="p-4">{tr("noImages")}</p>}
            {images.items.map((i) => (
              <div key={i.id} className="space-y-1 p-4">
                <b>{i.tags?.join(", ") || i.id}</b> <span className="j-chip">{bytes(i.size)}</span>{" "}
                {i.pinned && <span className="j-chip j-chip-run">{tr("pinned")}</span>}{" "}
                {i.reclaimable && <span className="j-chip j-chip-warn">{tr("removable")}</span>}
                <Ownership owner={i.owner} />
                {i.used_by && (
                  <p className="text-xs">
                    {tr("inUse")}
                    {i.used_by.join(tr("listSeparator"))}
                  </p>
                )}
              </div>
            ))}
          </div>
        </>
      )}
      {current?.resources && (
        <div className="j-card divide-y divide-[var(--line2)]">
          {!current.resources.length && (
            <p className="p-4">
              {tr("none")}
              {tr(tab)}
            </p>
          )}
          {current.resources.map((v, i) => (
            <div key={i} className="space-y-1 p-4">
              <b>{v.name}</b> · {v.driver} · {term(v.scope)}
              <Ownership owner={v.owner} />
            </div>
          ))}
        </div>
      )}
      {selected && (
        <Drawer
          key={selected.id}
          container={selected}
          serverId={server.id}
          api={api}
          close={() => setSelected(undefined)}
          changed={changed}
          query={query}
        />
      )}
    </div>
  );
}
