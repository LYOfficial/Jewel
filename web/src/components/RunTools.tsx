// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useMemo, useRef } from "react";
import { useVirtualizer } from "@tanstack/react-virtual";
import { useLanguage } from "../i18n";
import { Icon } from "./Icon";

type Payload = {
  name?: string;
  call_id?: string;
  args?: { path?: string; content?: string; old?: string; new?: string };
  result?: unknown;
};
type Tool = Payload & { sequence: number; received?: boolean };

// Match only within an attempt. Some protocols omit IDs and group calls can interleave.
export function collectTools(events: { sequence: number; info: { kind: string; data?: Payload } }[]) {
  const tools: Tool[] = [];
  const pending = new Map<string, Tool>();
  for (const { sequence, info } of events) {
    if (["agent.assigned", "run.started", "run.finished", "error"].includes(info.kind)) pending.clear();
    const data = info.data;
    if (!data || typeof data.name !== "string") continue;
    const id = JSON.stringify([data.name, data.call_id ?? null]);
    if (info.kind === "tool.requested") {
      const tool = { sequence, name: data.name, args: data.args, call_id: data.call_id };
      tools.push(tool);
      pending.set(id, tool);
    } else if (info.kind === "tool.result") {
      const tool = pending.get(id);
      if (tool) {
        tool.result = data.result;
        tool.received = true;
        pending.delete(id);
      }
    }
  }
  return tools;
}

function snapshot({ name, args, result, received }: Tool) {
  if (!received || typeof args?.path !== "string") return;
  if (name === "read" && typeof result === "string") return { text: result };
  if (name === "write" && result === args.path && typeof args.content === "string")
    return { text: args.content, mark: "write" };
  if (
    name === "edit" &&
    typeof args.old === "string" &&
    typeof args.new === "string" &&
    result &&
    typeof result === "object" &&
    "path" in result &&
    result.path === args.path &&
    "replacements" in result &&
    Number(result.replacements) > 0
  )
    return { text: args.new, previous: args.old, mark: "edit" };
}

function Preview({ view }: { view: NonNullable<ReturnType<typeof snapshot>> }) {
  const { tr } = useLanguage();
  const ref = useRef<HTMLDivElement>(null);
  const { lines, removed } = useMemo(() => {
    const before = view.previous?.split(/\r?\n/) ?? [];
    const after = view.text.split(/\r?\n/);
    if (before.at(-1) === "") before.pop();
    if (after.at(-1) === "") after.pop();
    return { lines: before.concat(after), removed: before.length };
  }, [view.previous, view.text]);
  const list = useVirtualizer({
    count: lines.length,
    getScrollElement: () => ref.current,
    estimateSize: () => 23,
    overscan: 10,
  });
  return (
    <div
      className="j-run-code j-scrollbar"
      ref={ref}
      tabIndex={0}
      aria-label={view.mark === "edit" ? tr("editFragment") : tr("readOnly")}
    >
      {!lines.length && <p className="j-muted p-3">{tr("emptyFile")}</p>}
      <div className="relative" style={{ height: list.getTotalSize() }}>
        {list.getVirtualItems().map(({ index, start }) => (
          <div
            key={index}
            data-change={index < removed ? "removed" : view.mark ? "added" : undefined}
            style={{ top: start }}
          >
            <span aria-hidden="true">{view.mark === "edit" ? (index < removed ? "−" : "+") : index + 1}</span>
            {lines[index]}
          </div>
        ))}
      </div>
    </div>
  );
}

export function RunTools({
  tools,
  tool,
  group,
  select,
}: {
  tools: Tool[];
  tool: Tool;
  group: boolean;
  select: (seq: number) => void;
}) {
  const { tr, term } = useLanguage();
  const list = useRef<HTMLDivElement>(null);
  const view = snapshot(tool);
  const title = (t: Tool) => {
    const role = group && typeof t.call_id === "string" ? t.call_id.split(":")[0] : "";
    return `#${t.sequence} · ${role ? term(role) + " · " : ""}${term(t.name)}`;
  };
  useEffect(() => {
    const active = list.current?.querySelector<HTMLElement>("[aria-pressed=true]");
    if (active && list.current)
      list.current.scrollTop = active.offsetTop - (list.current.clientHeight - active.offsetHeight) / 2;
  }, [tool.sequence]);
  const details = (
    <div className="p-3 text-xs leading-6">
      <b>{tr("arguments")}</b>
      <pre className="whitespace-pre-wrap">{JSON.stringify(tool.args, null, 2)}</pre>
      <b>{tr("result")}</b>
      <pre className="whitespace-pre-wrap">
        {!tool.received
          ? tr("noResultReceived")
          : typeof tool.result === "string"
            ? tool.result
            : JSON.stringify(tool.result, null, 2)}
      </pre>
    </div>
  );
  return (
    <div className="j-run-tools">
      <div className="j-run-files j-scrollbar" ref={list}>
        {tools.map((t) => (
          <button key={t.sequence} aria-pressed={t === tool} onClick={() => select(t.sequence)}>
            <Icon name={t.args?.path ? "file" : "terminal"} size={14} />
            <span>
              {title(t)}
              {t.args?.path && <small>{String(t.args.path)}</small>}
            </span>
          </button>
        ))}
      </div>
      <select
        className="j-input"
        value={tool.sequence}
        aria-label={tr("tools")}
        onChange={(e) => select(Number(e.target.value))}
      >
        {tools.map((t) => (
          <option key={t.sequence} value={t.sequence}>
            {title(t)} {String(t.args?.path ?? "")}
          </option>
        ))}
      </select>
      <div key={tool.sequence} className="j-run-preview j-scrollbar">
        {view ? (
          <>
            <Preview view={view} />
            <details>
              <summary className="cursor-pointer px-3 py-2 text-xs text-[var(--muted)]">
                {view.mark === "edit" ? tr("editFragment") : tr("readOnly")} · {tr("arguments")} / {tr("result")}
              </summary>
              {details}
            </details>
          </>
        ) : (
          details
        )}
      </div>
    </div>
  );
}
