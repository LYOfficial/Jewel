// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useState } from "react";
import { asError, useFeedback, useLanguage } from "../i18n";
import { Icon } from "./Icon";

type Entry = { kind: string; name: string; mode: string; added?: boolean };
type Props = {
  api: <T>(url: string, options: RequestInit) => Promise<T>;
  url: string;
  oid: string;
  initial: string;
  selected: string;
  disabled: boolean;
  dirty: Set<string>;
  removed?: Set<string>;
  overlay?: boolean;
  open: (path: string, mode: string) => void;
};

function Folder({ props, path, depth, added }: { props: Props; path: string; depth: number; added?: boolean }) {
  const { tr } = useLanguage();
  const [items, setItems] = useState<Entry[]>();
  const [error, setError] = useFeedback();
  const [attempt, retry] = useState(0);
  const [limit, setLimit] = useState(100);
  const { url, oid, api } = props;
  useEffect(() => {
    if (added || !oid) {
      setItems([]);
      return;
    }
    const controller = new AbortController();
    const { signal } = controller;
    setError("");
    void api<{ items: Entry[] }>(url + "/tree?" + new URLSearchParams({ ref_name: oid, path }), { signal })
      .then((result) => {
        if (!signal.aborted) setItems(result.items);
      })
      .catch((e) => {
        if (!signal.aborted) setError(asError(e));
      });
    return () => controller.abort();
  }, [url, oid, api, path, attempt, added]);
  if (error)
    return (
      <p role="alert">
        {error}{" "}
        <button className="j-btn j-btn-sm" onClick={() => retry((n) => n + 1)}>
          {tr("retry")}
        </button>
      </p>
    );
  if (!items) return <p className="j-muted p-2">{tr("loadingFileTree")}</p>;
  const entries = [...items];
  if (props.overlay) {
    const prefix = path ? path + "/" : "";
    const changed = new Set<string>();
    for (const file of props.dirty) {
      if (!file.startsWith(prefix)) continue;
      const [name, child] = file.slice(prefix.length).split("/");
      changed.add(name);
      if (!entries.some((e) => e.name === name))
        entries.push({ name, kind: child ? "tree" : "blob", mode: child ? "040000" : "100644", added: true });
    }
    const rank = (e: Entry) => Number(!changed.has(e.name));
    entries.sort((a, b) => rank(a) - rank(b));
  }
  return (
    <ul>
      {entries.slice(0, limit).map((entry) => {
        const full = path ? path + "/" + entry.name : entry.name;
        return <Node key={full} props={props} path={full} depth={depth} entry={entry} />;
      })}
      {entries.length > limit && (
        <li>
          <button className="j-btn j-btn-sm" onClick={() => setLimit((n) => n + 100)}>
            {tr("nextFiles")}
          </button>
        </li>
      )}
    </ul>
  );
}

function Node({ props, path, depth, entry }: { props: Props; path: string; depth: number; entry: Entry }) {
  const { tr } = useLanguage();
  const folder = entry.kind === "tree";
  const [expanded, setExpanded] = useState(folder && props.initial.startsWith(path + "/"));
  const dirty =
    props.dirty.has(path) || (props.overlay && folder && [...props.dirty].some((f) => f.startsWith(path + "/")));
  useEffect(() => {
    if (props.overlay && folder && props.selected.startsWith(path + "/")) setExpanded(true);
  }, [props.overlay, props.selected, folder, path]);
  return (
    <li>
      <button
        className="j-tree-row"
        style={{ paddingLeft: 8 + Math.min(depth, 7) * 13 }}
        title={path}
        aria-expanded={folder ? expanded : undefined}
        aria-current={path === props.selected ? "true" : undefined}
        disabled={props.disabled || (!folder && !["100644", "100755"].includes(entry.mode))}
        onClick={() => (folder ? setExpanded(!expanded) : props.open(path, entry.mode))}
      >
        {folder ? <Icon name="chevron" size={12} /> : <span className="w-3" />}
        <Icon name={folder ? "folder" : "file"} size={15} />
        <span className={props.removed?.has(path) ? "truncate line-through" : "truncate"}>{entry.name}</span>
        {dirty && <i className="j-ed-mod" aria-label={tr("editModified")} />}
      </button>
      {expanded && <Folder props={props} path={path} depth={depth + 1} added={entry.added} />}
    </li>
  );
}

export function EditorTree(props: Props) {
  const { tr } = useLanguage();
  return (
    <nav className="j-card j-edit-tree" aria-label={tr("editTree")}>
      <Folder props={props} path="" depth={0} />
    </nav>
  );
}
