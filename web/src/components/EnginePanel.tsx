// SPDX-License-Identifier: GPL-3.0-or-later
import { useCallback, useEffect, useRef, useState } from "react";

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
type Resource = { name: string; driver: string; scope: string; owner: Owner | null };
type Stats = {
  cpu: number | null;
  memory: number | null;
  limit: number | null;
  rx: number;
  tx: number;
  read: number;
  write: number;
};
type Inspect = { started_at: string; image: string; env_names: string[]; restarts: number; state: string };
type Query = <T>(method: string, params?: Record<string, unknown>, signal?: AbortSignal) => Promise<T>;
const tabs = ["概览", "容器", "镜像", "卷", "网络", "项目"] as const;
type Tab = (typeof tabs)[number];
type Snapshot = {
  tab: Tab;
  info?: { rootless: boolean; version: string; containers: number; images: number };
  containers?: Container[];
  images?: Plan;
  resources?: Resource[];
};

function bytes(value: number | null) {
  if (value == null) return "—";
  const index = Math.min(4, Math.floor(Math.log2(Math.max(1, value)) / 10));
  return `${(value / 1024 ** index).toFixed(index ? 1 : 0)} ${["B", "KiB", "MiB", "GiB", "TiB"][index]}`;
}
function Ownership({ owner }: { owner: Owner | null }) {
  return owner ? (
    <p className="text-xs text-[var(--muted)]">
      {owner.repo} · {owner.env} · 部署 {owner.deployment}
    </p>
  ) : (
    <span className="j-chip">非受管 · 只读</span>
  );
}

function Drawer({
  container: c,
  query,
  close,
  changed,
}: {
  container: Container;
  query: Query;
  close: () => void;
  changed: (s: string) => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [tab, setTab] = useState("日志");
  const [logs, setLogs] = useState<string>();
  const [stats, setStats] = useState<Stats>();
  const [inspect, setInspect] = useState<Inspect>();
  const [error, setError] = useState("");
  const [actionError, setActionError] = useState("");
  const [busy, setBusy] = useState(false);
  const [refresh, setRefresh] = useState(0);
  const [follow, setFollow] = useState(true);
  const [copied, setCopied] = useState(false);
  const [action, setAction] = useState("");
  const [name, setName] = useState("");
  const actions: Record<string, string> =
    c.state === "running" ? { restart: "重启", stop: "停止" } : { start: "启动", rm: "删除" };
  useEffect(() => {
    const d = dialog.current!;
    d.showModal();
    return () => d.close();
  }, []);
  useEffect(() => {
    if (busy) return;
    const controller = new AbortController();
    const signal = controller.signal;
    let timer: number;
    async function read() {
      try {
        const params = { resource: c.id };
        if (tab === "日志") {
          const data = await query<{ logs: string }>("logs", params, signal);
          if (!signal.aborted) setLogs(data.logs);
        } else if (tab === "指标") {
          const data = await query<Stats>("stats", params, signal);
          if (!signal.aborted) setStats(data);
        } else {
          const data = await query<Inspect>("inspect", params, signal);
          if (!signal.aborted) setInspect(data);
        }
        if (!signal.aborted) {
          setError("");
          if (follow && tab !== "详情") timer = window.setTimeout(read, 5000);
        }
      } catch (e) {
        if (!signal.aborted) setError(String(e));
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
      changed(`${c.name} 已${actions[action]}`);
    } catch (e) {
      setActionError(String(e));
      setBusy(false);
      setFollow(false);
    }
  }
  return (
    <dialog
      ref={dialog}
      aria-label={`容器 ${c.name}`}
      onCancel={(e) => {
        e.preventDefault();
        if (!busy) close();
      }}
      className="fixed inset-y-0 right-0 left-auto m-0 h-dvh max-h-none w-[600px] max-w-full overflow-y-auto border-l border-[var(--line)] bg-[var(--card)] p-5 text-sm text-[var(--text)] shadow-xl backdrop:bg-black/30"
    >
      <div className="flex items-center justify-between gap-2">
        <h2 className="text-lg font-bold">{c.name}</h2>
        <button className="j-btn j-btn-sm" disabled={busy} onClick={close}>
          关闭
        </button>
      </div>
      <div className="my-3 space-y-1 break-all">
        <Ownership owner={c.owner} />
        <p className="font-mono text-xs">{c.image}</p>
      </div>
      <div className="flex flex-wrap items-center gap-2 border-y border-[var(--line2)] py-3">
        {["日志", "指标", "详情"].map((t) => (
          <button
            key={t}
            className={`j-btn j-btn-sm ${t === tab ? "j-btn-primary" : ""}`}
            aria-pressed={t === tab}
            onClick={() => {
              setTab(t);
              setCopied(false);
            }}
          >
            {t}
          </button>
        ))}
        {tab !== "详情" && (
          <label className="ml-auto flex items-center gap-1 text-xs">
            <input type="checkbox" checked={follow} onChange={(e) => setFollow(e.target.checked)} />
            自动刷新
          </label>
        )}
        <button className="j-btn j-btn-sm" onClick={() => setRefresh((n) => n + 1)}>
          刷新
        </button>
      </div>
      {(actionError || error) && (
        <p role="alert" className="my-2 text-[var(--bad)]">
          {actionError || error}
        </p>
      )}
      <div className="my-4 grid gap-3">
        {tab === "日志" ? (
          <>
            <pre className="max-h-[50vh] min-h-28 overflow-auto rounded-lg bg-[var(--bg2)] p-3 font-mono text-xs whitespace-pre-wrap break-all">
              {logs === undefined ? "读取日志中…" : logs || "暂无日志"}
            </pre>
            <p className="text-xs text-[var(--muted)]">最近 100 行 · 已遮盖已登记密钥和常见凭据</p>
          </>
        ) : tab === "指标" ? (
          stats ? (
            <div className="grid grid-cols-2 gap-2">
              {Object.entries({
                CPU: stats.cpu == null ? "—" : `${stats.cpu.toFixed(2)}%`,
                内存: `${bytes(stats.memory)} / ${bytes(stats.limit)}`,
                "网络接收 / 发送": `${bytes(stats.rx)} / ${bytes(stats.tx)}`,
                "磁盘读取 / 写入": `${bytes(stats.read)} / ${bytes(stats.write)}`,
              }).map(([k, v]) => (
                <div key={k} className="rounded-lg bg-[var(--bg2)] p-3">
                  <p className="text-xs text-[var(--muted)]">{k}</p>
                  <b>{v}</b>
                </div>
              ))}
            </div>
          ) : (
            "读取指标中…"
          )
        ) : inspect ? (
          <div className="space-y-2 break-all">
            <p>状态：{inspect.state}</p>
            <p>启动时间：{inspect.started_at}</p>
            <p>镜像：{inspect.image}</p>
            <p>重启计数：{inspect.restarts}</p>
            <p>环境变量</p>
            {inspect.env_names.map((n, i) => (
              <p key={i} className="font-mono text-xs">
                {n}=••••••
              </p>
            ))}
          </div>
        ) : (
          "读取详情中…"
        )}
        <button
          className="j-btn j-btn-sm justify-self-start"
          onClick={async () => {
            try {
              await navigator.clipboard.writeText(
                JSON.stringify({ name: c.name, status: c.status, stats, logs, inspect }, null, 2),
              );
              setCopied(true);
            } catch {
              setActionError("当前浏览器无法写入剪贴板，请手动复制。");
            }
          }}
        >
          {copied ? "已复制" : "复制当前诊断"}
        </button>
      </div>
      {c.owner && (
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
              {label}
            </button>
          ))}
          {action && (
            <div className="grid w-full gap-2 rounded-lg bg-[var(--bg2)] p-3">
              <label>
                输入容器名 {c.name} 以确认{actions[action]}
                <input className="j-input mt-2" value={name} onChange={(e) => setName(e.target.value)} />
              </label>
              <button className="j-btn j-btn-primary" disabled={busy || name !== c.name} onClick={operate}>
                {busy ? "操作中…" : `确认${actions[action]}`}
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
  api: <T>(path: string, init?: RequestInit) => Promise<T>;
}) {
  const [tab, setTab] = useState<Tab>("概览");
  const [snapshot, setSnapshot] = useState<Snapshot>();
  const [selected, setSelected] = useState<Container>();
  const [refresh, setRefresh] = useState(0);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [keep, setKeep] = useState("5");
  const [preview, setPreview] = useState<Plan>();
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
      setLoading(true);
      setPreview(undefined);
      try {
        const result: Snapshot = { tab };
        if (tab === "概览") result.info = await query("info", {}, signal);
        else if (tab === "容器" || tab === "项目")
          result.containers = (await query<{ items: Container[] }>("ps", {}, signal)).items;
        else if (tab === "镜像") result.images = await query("images.ls", {}, signal);
        else
          result.resources = (
            await query<{ items: Resource[] }>(tab === "卷" ? "volumes.ls" : "networks.ls", {}, signal)
          ).items;
        if (!signal.aborted) setSnapshot(result);
      } catch (e) {
        if (!signal.aborted) setError(String(e));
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
  function changed(message: string) {
    setSelected(undefined);
    setPreview(undefined);
    setNotice(message);
    setRefresh((n) => n + 1);
  }
  async function prune(confirm: boolean) {
    if (busy || loading) return;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      if (confirm && preview) {
        const result = await query<{ removed: string[] }>("images.prune", {
          keep: preview.keep,
          confirmation: preview.preview,
        });
        changed(`已回收 ${result.removed.length} 个镜像`);
      } else setPreview(await query<Plan>("images.prune", { keep: Number(keep) }));
    } catch (e) {
      setError(String(e));
      setPreview(undefined);
    } finally {
      setBusy(false);
    }
  }
  const containers = current?.containers ?? [];
  const groups = tab === "项目" ? [...new Set(containers.map((c) => c.owner?.repo).filter(Boolean))] : [""];
  return (
    <div className="grid min-w-0 gap-4 text-sm">
      <div className="flex flex-wrap items-center gap-3">
        <a className="text-[var(--brand)]" href="#/servers">
          服务器池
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
          刷新清单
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
            className={`j-btn j-btn-sm ${t === tab ? "j-btn-primary" : ""}`}
          >
            {t}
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
      {loading && <p>读取部署机数据中…</p>}
      {info && (
        <section className="j-card grid gap-3 p-5">
          <h2 className="font-bold">Docker Engine · {info.version}</h2>
          <p>
            {info.containers} 个容器 · {info.images} 个镜像
          </p>
          <p className={info.rootless ? "text-[var(--ok)]" : "text-[var(--warn)]"}>
            {info.rootless
              ? "Rootless 模式"
              : "标准模式 · Docker 访问权限等同于主机 root 权限，建议使用 Rootless Docker。"}
          </p>
        </section>
      )}
      {current?.containers && (!containers.length || !groups.length) && <p>暂无可显示的{tab}</p>}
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
                    <span className={`j-chip ${c.state === "running" ? "j-chip-ok" : ""}`}>{c.status}</span>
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
                  <button className="j-btn j-btn-sm" aria-label={`查看 ${c.name}`} onClick={() => setSelected(c)}>
                    查看
                  </button>
                </div>
              ))}
          </section>
        ))}
      {images && (
        <>
          <div className="j-card flex flex-wrap items-center gap-3 p-4 max-sm:hidden">
            <label>
              每个仓库和环境保留最近{" "}
              <input
                className="j-input inline-block max-w-20"
                type="number"
                min={1}
                max={100}
                value={keep}
                disabled={busy}
                onChange={(e) => {
                  setKeep(e.target.value);
                  setPreview(undefined);
                }}
              />{" "}
              个版本
            </label>
            <button
              className="j-btn j-btn-sm"
              disabled={loading || busy || !Number.isInteger(+keep) || +keep < 1 || +keep > 100}
              onClick={() => prune(false)}
            >
              预览清理
            </button>
            {preview && (
              <div className="w-full space-y-2">
                <p>预览：可回收 {candidates.length} 个镜像，保留使用中和已钉住的版本。</p>
                {candidates.map((i) => (
                  <p className="font-mono text-xs" key={i.id}>
                    {i.tags?.join(", ")} · {bytes(i.size)}
                  </p>
                ))}
                {!!candidates.length && (
                  <button
                    className="j-btn j-btn-sm j-btn-danger"
                    disabled={busy || loading}
                    onClick={() => prune(true)}
                  >
                    确认回收 {candidates.length} 个镜像
                  </button>
                )}
              </div>
            )}
          </div>
          <div className="j-card divide-y divide-[var(--line2)]">
            {!images.items.length && <p className="p-4">暂无镜像</p>}
            {images.items.map((i) => (
              <div key={i.id} className="space-y-1 p-4">
                <b>{i.tags?.join(", ") || i.id}</b> <span className="j-chip">{bytes(i.size)}</span>{" "}
                {i.pinned && <span className="j-chip j-chip-run">已钉住</span>}{" "}
                {i.reclaimable && <span className="j-chip j-chip-warn">可回收</span>}
                <Ownership owner={i.owner} />
                {i.used_by && <p className="text-xs">使用中：{i.used_by.join("、")}</p>}
              </div>
            ))}
          </div>
        </>
      )}
      {current?.resources && (
        <div className="j-card divide-y divide-[var(--line2)]">
          {!current.resources.length && <p className="p-4">暂无{tab}</p>}
          {current.resources.map((v, i) => (
            <div key={i} className="space-y-1 p-4">
              <b>{v.name}</b> · {v.driver} · {v.scope}
              <Ownership owner={v.owner} />
            </div>
          ))}
        </div>
      )}
      {selected && <Drawer container={selected} close={() => setSelected(undefined)} changed={changed} query={query} />}
    </div>
  );
}
