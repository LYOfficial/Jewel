// SPDX-License-Identifier: GPL-3.0-or-later
import { useLayoutEffect, useMemo, useState, type RefObject } from "react";
import { useLanguage, type Translator } from "../i18n";
import { Icon, type IconName } from "./Icon";
import type { DataState } from "./JewelApp";
import { shortId } from "./RunShared";

type SearchItem = {
  label: string;
  group: string;
  icon: IconName;
  detail?: string;
  keywords?: string;
} & ({ href: string; command?: never } | { command: "newTask" | "notifications" | "switchTheme"; href?: never });

type Resources = Pick<DataState, "tasks" | "servers" | "repositories" | "pullRequests" | "runs" | "deployments">;

function searchIndex(
  data: Resources,
  { tr, term }: Translator,
  links: SearchItem[],
  allowTask: boolean,
  resources: boolean,
) {
  const rows: SearchItem[] = [
    ...links,
    { href: "/settings", label: tr("personalSettings"), group: tr("navigation"), icon: "gear" },
  ];
  const group = tr("quickCommands");
  if (allowTask) rows.push({ command: "newTask", label: tr("newTask"), icon: "plus", group });
  rows.push(
    { command: "notifications", label: tr("notifications"), icon: "bell", group },
    { command: "switchTheme", label: tr("switchTheme"), icon: "moon", group },
  );
  if (resources) {
    const tasks = new Map(data.tasks.map((t) => [t.id, t]));
    const servers = new Map(data.servers.map((s) => [s.id, s.name]));
    for (const r of data.repositories) {
      rows.push({
        href: `/r/${encodeURIComponent(`${r.owner}~${r.name}`)}`,
        label: `${r.owner}/${r.name}`,
        group: tr("repositories"),
        icon: "book",
        keywords: r.id,
      });
    }
    for (const r of data.runs) {
      const task = tasks.get(r.task_id);
      const repo = task ? `${task.repository_owner}/${task.repository_name} · ` : "";
      rows.push({
        href: `/run/${encodeURIComponent(r.id)}`,
        label: task?.title || r.id,
        group: tr("runs"),
        icon: "play",
        detail: `${repo}${term(r.state)} · …${r.id.slice(-8)}`,
        keywords: `${r.task_id} ${r.state}`,
      });
    }
    for (const p of data.pullRequests) {
      rows.push({
        href: `/pr/${encodeURIComponent(p.id)}`,
        label: p.title,
        group: tr("pullRequests"),
        icon: "pr",
        detail: `${p.repository_owner}/${p.repository_name} · ${p.source_branch} → ${p.target_branch} · ${term(p.state)}`,
        keywords: p.state,
      });
    }
    for (const d of data.deployments) {
      rows.push({
        href: `/deploys/${encodeURIComponent(d.id)}`,
        label: servers.get(d.server_id) ?? tr("serverId", shortId(d.server_id)),
        group: tr("deployments"),
        icon: "cloud",
        detail: `${/^[a-f0-9]{40,64}$/.test(d.revision) ? shortId(d.revision) : d.revision} · ${term(d.state)}`,
        keywords: `${d.revision} ${d.state}`,
      });
    }
  }
  return rows.map((row) => ({
    row,
    text: [row.label, row.detail, row.href, row.group, row.keywords].join(" ").toLowerCase(),
  }));
}

function matches(index: ReturnType<typeof searchIndex>, query: string) {
  const input = query.trim().toLowerCase();
  const commands = input.startsWith(">");
  const text = commands ? input.slice(1).trim() : input;
  const words = text.split(/\s+/);
  const exact: SearchItem[] = [],
    prefix: SearchItem[] = [],
    other: SearchItem[] = [];
  let count = 0;
  for (const item of index) {
    const { row } = item;
    if (commands && !row.command) continue;
    if (!words.every((word) => item.text.includes(word))) continue;
    const label = row.label.toLowerCase();
    const bucket =
      text && (label === text || row.href?.endsWith(`/${text}`)) ? exact : label.startsWith(text) ? prefix : other;
    if (bucket.length < 20) bucket.push(row);
    count++;
  }
  return { rows: [...exact, ...prefix, ...other].slice(0, 20), count };
}

type Props = {
  input: RefObject<HTMLInputElement | null>;
  data: Resources;
  links: SearchItem[];
  query: string;
  actions: { newTask?: () => void; notifications: () => void; switchTheme: () => void };
  close: () => void;
};

export default function SearchResults({ input, data, links, query, actions, close }: Props) {
  const language = useLanguage();
  const { tr } = language;
  const resources = !!query.trim() && !query.trimStart().startsWith(">");
  const { tasks, servers, repositories, pullRequests, runs, deployments } = data;
  const allowTask = !!actions.newTask;
  const index = useMemo(
    () =>
      searchIndex(
        { tasks, servers, repositories, pullRequests, runs, deployments },
        language,
        links,
        allowTask,
        resources,
      ),
    [tasks, servers, repositories, pullRequests, runs, deployments, language, links, allowTask, resources],
  );
  const { rows, count } = useMemo(() => matches(index, query), [index, query]);
  const [choice, choose] = useState<{ query: string; key: string }>();
  const selected = choice?.query === query ? rows.findIndex((r) => (r.href ?? r.command) === choice.key) : 0;
  const active = rows.length ? Math.max(0, selected) : -1;
  function execute(row: SearchItem) {
    close();
    if (row.command) actions[row.command]?.();
    else window.location.hash = row.href;
  }
  useLayoutEffect(() => {
    const field = input.current!;
    if (active >= 0) field.setAttribute("aria-activedescendant", `quick-${active}`);
    const keydown = (event: KeyboardEvent) => {
      if (event.isComposing || event.keyCode === 229 || event.defaultPrevented || active < 0) return;
      if (event.key === "Enter") {
        event.preventDefault();
        if (!event.repeat) execute(rows[active]);
      } else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        event.preventDefault();
        const row = rows[(active + (event.key === "ArrowUp" ? -1 : 1) + rows.length) % rows.length];
        choose({ query, key: row.href ?? row.command });
      }
    };
    field.addEventListener("keydown", keydown);
    return () => {
      field.removeEventListener("keydown", keydown);
      field.removeAttribute("aria-activedescendant");
    };
  });
  useLayoutEffect(() => {
    document.getElementById(`quick-${active}`)?.scrollIntoView({ block: "nearest" });
  }, [active, query]);
  return (
    <>
      <div
        id="quick-results"
        role="listbox"
        aria-label={tr("globalSearch")}
        className="max-h-[min(48dvh,460px)] overflow-y-auto overscroll-contain p-1.5"
      >
        {rows.map((row, i) => {
          const props = {
            role: "option",
            id: `quick-${i}`,
            "aria-selected": i === active,
            tabIndex: -1,
            title: [row.label, row.detail].filter(Boolean).join(" · "),
            className: `flex w-full min-h-11 items-center gap-2.5 rounded-lg px-3 py-2 text-left text-sm hover:bg-[var(--bg2)] ${i === active ? "bg-[var(--brand-soft)] text-[var(--brand)]" : ""}`,
            children: (
              <>
                <Icon name={row.icon} size={16} />
                <span className="min-w-0 flex-1">
                  <span className="block truncate font-medium">{row.label}</span>
                  {row.detail && <small className="block truncate text-[var(--muted)]">{row.detail}</small>}
                </span>
                <small className="max-w-[34%] truncate text-[var(--muted)]">{row.group}</small>
              </>
            ),
          };
          return row.command ? (
            <button key={row.command} type="button" {...props} onClick={() => execute(row)} />
          ) : (
            <a key={row.href} href={`#${row.href}`} {...props} onClick={close} />
          );
        })}
      </div>
      <p role="status" className="border-t border-[var(--line2)] px-4 py-2 text-xs text-[var(--muted)]">
        {!count ? tr("noMatches") : count > rows.length ? tr("quickLimit", rows.length, count) : tr("quickHint")}
      </p>
    </>
  );
}
