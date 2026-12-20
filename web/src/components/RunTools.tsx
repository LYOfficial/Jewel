// SPDX-License-Identifier: GPL-3.0-or-later
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useVirtualizer } from "@tanstack/react-virtual";
import { useLanguage } from "../i18n";
import type { Api } from "./JewelApp";
import { bytes, verifyFile } from "./fileSnapshot";
import { useResource } from "./useResource";
import { Icon } from "./Icon";
import { EditorTree } from "./EditorTree";
import { RunHtmlPreview } from "./RunHtmlPreview";
import type { Checkout, Tool } from "./toolHistory";
import "./code-editor.css";

type FileView = { text: string; previous?: string; mark?: string; ranges?: [number, number][] };
type FileSnapshot = {
  path: string;
  content: string;
  attempt: string;
  role: string;
  base: string;
  sha256: string;
  ranges: [number, number][];
};

type BlobView = { path: string; content: string; ref: string };

function validRanges({ content, ranges }: FileSnapshot) {
  if (content.includes("\r") || !Array.isArray(ranges) || ranges.length > 1024) return false;
  const lines = content.split("\n").length - (content.endsWith("\n") || !content ? 1 : 0);
  return ranges.every(
    (pair, i) =>
      Array.isArray(pair) &&
      pair.length === 2 &&
      pair.every(Number.isSafeInteger) &&
      pair[0] >= (i ? ranges[i - 1][0] : 1) &&
      pair[0] <= pair[1] &&
      pair[1] <= lines,
  );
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

function Preview({ view }: { view: FileView }) {
  const { tr } = useLanguage();
  const ref = useRef<HTMLDivElement>(null);
  const { lines, removed } = useMemo(() => {
    const before = view.previous?.split(/\r\n?|\n/) ?? [];
    const after = view.text.split(/\r\n?|\n/);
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
  const first = view.ranges?.[0]?.[0];
  const visible = !!list.scrollRect?.height;
  useLayoutEffect(() => {
    if (first && visible) list.scrollToIndex(first - 1, { align: "center" });
  }, [first, list, visible]);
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
            data-change={
              index < removed
                ? "removed"
                : view.mark || view.ranges?.some(([start, end]) => index >= start - 1 && index < end)
                  ? "added"
                  : undefined
            }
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

type Props = {
  api: Api;
  repo?: string;
  checkout?: Checkout;
  base: string;
  browsing: string;
  pauseFollow: () => void;
  browse: (path: string) => void;
  filter: string;
  tools: Tool[];
  tool?: Tool;
  group: boolean;
  select: (seq: number) => void;
};

function FilePanel({
  api,
  base,
  repo,
  checkout,
  role,
  tool,
  path,
  pauseFollow,
}: Pick<Props, "api" | "base" | "repo" | "checkout" | "tool" | "pauseFollow"> & { role: string; path: string }) {
  const { tr } = useLanguage();
  const view = tool && snapshot(tool);
  const receipt =
    view?.mark === "edit" && tool?.result && typeof tool.result === "object" && "sha256" in tool.result
      ? tool.result.sha256
      : undefined;
  const url =
    checkout && receipt && tool?.resultSequence
      ? `${base}/edits/${tool.resultSequence}`
      : !tool && path && repo && checkout
        ? repo + "/blob?" + new URLSearchParams({ ref_name: checkout.base, path })
        : undefined;
  const [retry, setRetry] = useState(0);
  const oid = checkout?.base;
  const attempt = checkout?.attempt;
  const validate = useCallback(
    async (data: FileSnapshot | BlobView) => {
      if (data?.path !== path || typeof data.content !== "string") return false;
      if (!receipt) return "ref" in data && data.ref === oid && bytes(data.content) <= 1024 * 1024;
      return (
        !("ref" in data) &&
        data.role === role &&
        data.attempt === attempt &&
        data.base === oid &&
        data.sha256 === receipt &&
        (await verifyFile(data, path)) &&
        validRanges(data)
      );
    },
    [receipt, path, role, attempt, oid],
  );
  const { value, error, status } = useResource(api, url, retry, 12000, validate);
  const missing = !!receipt && status === 404;
  const file = value && { text: value.content, ranges: "ref" in value ? undefined : value.ranges };
  if (error && !missing)
    return (
      <p role="alert" className="p-3 text-xs">
        {error}{" "}
        <button className="j-btn j-btn-sm" onClick={() => setRetry((n) => n + 1)}>
          {tr("retry")}
        </button>
      </p>
    );
  if (url && !missing && !file) return <p className="j-muted p-3 text-xs">{tr("loadingSnapshot")}</p>;
  // Render only a complete response validated above. Tool arguments, read output
  // and the fallback edit fragment are never a document, even on a .html path.
  const code = file && <Preview view={file} />;
  const documentView =
    value && /\.html?$/i.test(path) && ("ref" in value || crypto.subtle) ? (
      <RunHtmlPreview source={value.content} onOpen={pauseFollow}>
        {code}
      </RunHtmlPreview>
    ) : (
      code
    );
  if (!tool)
    return file ? (
      <>
        {documentView}
        <p className="j-muted px-3 py-2 text-xs">
          {tr("runBase")} · {oid?.slice(0, 8)}
        </p>
      </>
    ) : (
      <p className="j-muted p-4 text-sm">{tr("runChooseFile")}</p>
    );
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
  if (!view) return details;
  return (
    <>
      {documentView ?? <Preview view={view} />}
      <details>
        <summary className="cursor-pointer px-3 py-2 text-xs text-[var(--muted)]">
          {file ? tr("runVerifiedEdit") : view.mark === "edit" ? tr("editFragment") : tr("readOnly")} ·{" "}
          {tr("arguments")} / {tr("result")}
        </summary>
        {details}
      </details>
    </>
  );
}

export function RunTools({
  tools,
  tool,
  group,
  select,
  checkout,
  api,
  repo,
  base,
  filter,
  browsing,
  browse,
  pauseFollow,
}: Props) {
  const { tr, term } = useLanguage();
  const list = useRef<HTMLDivElement>(null);
  const [expanded, setExpanded] = useState(false);
  const roleOf = (t?: Tool) => (group && typeof t?.call_id === "string" ? t.call_id.split(":")[0] : "coder");
  const role = filter || (tool ? roleOf(tool) : group ? "planner" : "coder");
  const changes = new Map<string, Tool>();
  if (checkout && tool)
    for (const t of tools) {
      if (t.sequence > tool.sequence) break;
      if (t.checkout === checkout && roleOf(t) === role && t.args?.path && snapshot(t)?.mark)
        changes.set(t.args.path, t);
    }
  const current = browsing ? changes.get(browsing) : tool;
  const path = browsing || String(current?.args?.path ?? "");
  const title = (t: Tool) => `#${t.sequence} · ${group ? term(roleOf(t)) + " · " : ""}${term(t.name)}`;
  useEffect(() => {
    const active = list.current?.querySelector<HTMLElement>("[aria-pressed=true]");
    if (active && list.current)
      list.current.scrollTop = active.offsetTop - (list.current.clientHeight - active.offsetHeight) / 2;
  }, [tool?.sequence]);
  const picker = (
    <select
      className="j-input"
      value={browsing || !tool ? "" : tool.sequence}
      aria-label={tr("tools")}
      onChange={(e) => {
        setExpanded(false);
        select(Number(e.target.value));
      }}
    >
      {(browsing || !tool) && (
        <option value="" disabled>
          {tr("toolHistory")}
        </option>
      )}
      {tools.map((t) => (
        <option key={t.sequence} value={t.sequence}>
          {title(t)} {String(t.args?.path ?? "")}
        </option>
      ))}
    </select>
  );
  const panel = (
    <div
      key={JSON.stringify([base, repo, checkout, role, path, current?.sequence, current?.resultSequence])}
      className="j-run-preview j-scrollbar"
    >
      <FilePanel
        api={api}
        base={base}
        repo={repo}
        checkout={checkout}
        tool={current}
        role={role}
        path={path}
        pauseFollow={pauseFollow}
      />
    </div>
  );
  if (checkout && repo)
    return (
      <div className="j-run-tools j-run-workspace" data-open={expanded}>
        <div className="j-work-head">
          <button
            type="button"
            className="j-btn j-btn-sm"
            aria-expanded={expanded}
            onClick={() => setExpanded(!expanded)}
          >
            <Icon name="folder" size={14} />
            {tr("runFiles")}
          </button>
          <span title={`${tr("runBase")} · ${checkout.base}`}>
            {group ? term(role) + " · " : ""}
            <code>{checkout.base.slice(0, 8)}</code>
          </span>
          {picker}
        </div>
        <EditorTree
          key={JSON.stringify([base, repo, checkout, role])}
          api={api}
          url={repo}
          oid={checkout.base}
          initial={path}
          selected={path}
          dirty={new Set(changes.keys())}
          overlay
          disabled={false}
          open={(p) => {
            setExpanded(false);
            browse(p);
          }}
        />
        {panel}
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
      {picker}
      {panel}
    </div>
  );
}
