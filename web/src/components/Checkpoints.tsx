// SPDX-License-Identifier: GPL-3.0-or-later
import { useCallback, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { ApiError, MessageError, useErrorText, useLanguage } from "../i18n";
import type { Api, CommitSummary } from "./JewelApp";
import { filenames as names, type Replay } from "./checkpointArchive";
import { CheckpointCopy } from "./CheckpointCopy";
import { Empty, shortId } from "./RunShared";
import { useResource } from "./useResource";
import { count, oid, text, unique } from "./workflowTriggers";

type History = { run_id: string; head: string | null; items: CommitSummary[]; next_offset?: number };
type Page = { head: string; offset: number; previous: Set<string>; newer: boolean };
const pageSize = 50;

function validHistory(value: History, run: string, page?: Page) {
  const offset = page?.offset ?? 0;
  return (
    value?.run_id === run &&
    Array.isArray(value.items) &&
    value.items.length <= pageSize &&
    (!page || (value.head === page.head && value.items.length > 0)) &&
    (offset > 0 || value.head === (value.items[0]?.id ?? null)) &&
    (value.next_offset === undefined
      ? !page?.newer
      : value.items.length === pageSize &&
        value.next_offset === offset + pageSize &&
        value.next_offset <= 2147483647) &&
    value.items.every(
      (row) =>
        oid(row?.id) &&
        row.id.length === value.head?.length &&
        (!offset || row.id !== value.head) &&
        !page?.previous.has(row.id) &&
        text(row.authored_at) &&
        Number.isFinite(Date.parse(row.authored_at)) &&
        [row.author_name, row.author_email, row.subject].every((v) => typeof v === "string"),
    ) &&
    unique(value.items.map((row) => row.id))
  );
}

function validReplay(value: Replay, run: string, commit: string) {
  if (value?.run_id !== run || value.commit !== commit || !oid(commit)) return false;
  const { files } = value;
  if (!files || Object.keys(files).length !== names.length || !names.every((name) => typeof files[name] === "string"))
    return false;
  try {
    const manifest = JSON.parse(files["manifest.json"]);
    const usage = JSON.parse(files["usage.json"]);
    if (
      manifest.run_id !== run ||
      !["coder", "tester", "committer"].includes(manifest.role) ||
      !oid(manifest.business_commit) ||
      manifest.business_commit.length !== commit.length ||
      !count(manifest.redactions) ||
      !count(usage.input_tokens) ||
      !count(usage.output_tokens)
    )
      return false;
    const transcript = files["transcript.ndjson"];
    if (!transcript.endsWith("\n")) return false;
    const lines = transcript.slice(0, -1).split("\n");
    const tools: string[] = [];
    for (const [i, line] of lines.entries()) {
      const event = JSON.parse(line);
      if (event.run_id !== run || !text(event.kind) || (event.kind === "run.started") !== (i === 0)) return false;
      if ((event.kind === "run.finished") !== (i === lines.length - 1)) return false;
      if (event.kind === "tool.requested" || event.kind === "tool.result") tools.push(line + "\n");
      if (event.kind === "run.finished") {
        const final = event.data.usage;
        if (usage.input_tokens !== final.input_tokens || usage.output_tokens !== final.output_tokens) return false;
      }
    }
    return tools.join("") === files["tools.ndjson"];
  } catch {
    return false;
  }
}

type Props = {
  api: Api;
  run: string;
  revision?: string;
  checkpoint: string;
  select: (id: string) => void;
  filename: string;
  open: (name: string) => void;
  children: ReactNode;
};

export default function Checkpoints({ api, ...props }: Props) {
  const { tr } = useLanguage();
  const errorText = useErrorText();
  const panel = useRef<HTMLDivElement>(null);
  const [denied, setDenied] = useState<Error>();
  useLayoutEffect(() => {
    if (denied) panel.current?.querySelector("button")?.focus();
  }, [denied]);
  // Either read can revoke access. Unmount both resources, including any in-flight requests.
  const read = useCallback(
    async <T,>(...args: Parameters<Api>) => {
      try {
        return await api<T>(...args);
      } catch (error) {
        if (
          !args[1]?.signal?.aborted &&
          ((error instanceof ApiError && [401, 403, 404].includes(error.status)) ||
            (error instanceof MessageError && error.key === "sessionChanged"))
        )
          setDenied(error);
        throw error;
      }
    },
    [api],
  );
  return (
    <div
      ref={panel}
      role="region"
      aria-label={tr("checkpointsTab")}
      tabIndex={-1}
      className="min-w-0 space-y-3 p-4 text-sm [overflow-wrap:anywhere]"
    >
      {denied ? (
        <p role="alert" className="text-[var(--bad)]">
          {errorText(denied)}
          <button
            className="j-btn ml-2 min-h-11"
            onClick={() => {
              panel.current?.focus();
              setDenied(undefined);
            }}
          >
            {tr("retry")}
          </button>
        </p>
      ) : (
        <HistoryView key={props.run} api={read} {...props} />
      )}
    </div>
  );
}

function HistoryView({ api, run, revision, checkpoint, select, filename, open, children }: Props) {
  const { tr, time } = useLanguage();
  const picker = useRef<HTMLSelectElement>(null);
  const retryButton = useRef<HTMLButtonElement>(null);
  const [page, setPage] = useState<Page>();
  const [historyRequest, reload] = useState(0);
  const [fileRequest, retry] = useState(0);
  const base = `/api/v1/runs/${encodeURIComponent(run)}/checkpoints`;
  const checkHistory = useCallback((value: History) => validHistory(value, run, page), [run, page]);
  const query = page ? `?head=${page.head}&offset=${page.offset}` : "";
  // Returning to offset zero still belongs to the pinned chain until the user requests Latest.
  const version = page ? historyRequest : `${revision}:${historyRequest}`;
  const history = useResource(api, `${base}/history${query}`, version, 12000, checkHistory);
  const commit = checkpoint || page?.head || history.value?.head || "";
  const checkReplay = useCallback((value: Replay) => validReplay(value, run, commit), [run, commit]);
  const replay = useResource(
    api,
    commit ? `${base}/${encodeURIComponent(commit)}` : undefined,
    fileRequest,
    20000,
    checkReplay,
  );
  const rows = history.value?.items ?? [];
  const failure = history.error ?? replay.error;
  const loading = !history.value && !history.error;
  const offset = page?.offset ?? 0;
  const next = history.value?.next_offset;
  useLayoutEffect(() => {
    if (failure && document.activeElement === picker.current) retryButton.current?.focus();
  }, [failure]);
  function turn(to?: number) {
    const head = page?.head || history.value?.head;
    if (!head) return;
    picker.current?.focus();
    if (!checkpoint) select(commit);
    const previous = new Set(rows.map((row) => row.id));
    setPage(to === undefined ? undefined : { head, offset: to, previous, newer: to < offset });
    reload((n) => n + 1);
  }
  return (
    <>
      {(history.value || replay.value) && children}
      {failure && (
        <p role="alert" className="text-[var(--bad)]">
          {failure}
          <button
            ref={retryButton}
            className="j-btn ml-2 min-h-11"
            onClick={(event) => {
              (picker.current ?? event.currentTarget.closest<HTMLElement>("[role=region]"))?.focus();
              (history.error ? reload : retry)((n) => n + 1);
            }}
          >
            {tr("retry")}
          </button>
        </p>
      )}
      {commit ? (
        <>
          {(page || next !== undefined) && (
            <div className="flex flex-wrap items-center gap-2">
              <span role="status" className="basis-full text-xs text-[var(--muted)]">
                {loading ? tr("loadingHistory") : tr("historyPage", offset / pageSize + 1)}
              </span>
              <button
                className="j-btn min-h-11"
                data-checkpoint-page="newer"
                disabled={!offset || loading}
                onClick={() => turn(offset - pageSize)}
              >
                {tr("inboxPrevious")}
              </button>
              <button
                className="j-btn min-h-11"
                data-checkpoint-page="older"
                disabled={next === undefined}
                onClick={() => turn(next)}
              >
                {tr("inboxNext")}
              </button>
              {page && (
                <button className="j-btn min-h-11" data-checkpoint-page="latest" onClick={() => turn()}>
                  {tr("latestJobs")}
                </button>
              )}
            </div>
          )}
          <select
            ref={picker}
            aria-label={tr("selectCheckpoint")}
            className="j-input min-h-11 min-w-0 max-[820px]:text-base"
            value={commit}
            onChange={(e) => {
              select(e.target.value);
              retry((n) => n + 1);
            }}
          >
            {!rows.some((c) => c.id === commit) && (
              <option value={commit}>
                {tr("checkpointLabel")} · {shortId(commit)}
              </option>
            )}
            {rows.map((c) => (
              <option key={c.id} value={c.id}>
                {time(c.authored_at)} · {shortId(c.id)} ·{" "}
                {c.subject.replace(/^Checkpoint for (?=[a-f0-9]{40,64}$)/, `${tr("codeCommit")} `)}
              </option>
            ))}
          </select>
          {replay.value ? (
            <>
              <select
                className="j-input min-h-11 min-w-0 max-[820px]:text-base"
                aria-label={tr("snapshotFile")}
                value={filename}
                onChange={(e) => open(e.target.value)}
              >
                {names.map((name) => (
                  <option key={name}>{name}</option>
                ))}
              </select>
              <CheckpointCopy key={commit} api={api} url={`${base}/${encodeURIComponent(commit)}`} replay={replay.value} />
              <pre className="max-h-96 overflow-auto whitespace-pre-wrap bg-[var(--code)] p-3 text-xs leading-6">
                {replay.value.files[filename] || tr("emptyFile")}
              </pre>
            </>
          ) : (
            !replay.error && <p>{tr("loadingSnapshot")}</p>
          )}
        </>
      ) : (
        !history.error && <Empty title={history.value ? tr("noCheckpoints") : tr("loadingHistory")} />
      )}
    </>
  );
}
