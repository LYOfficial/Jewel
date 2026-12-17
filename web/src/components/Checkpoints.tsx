// SPDX-License-Identifier: GPL-3.0-or-later
import { useCallback, useState, type ReactNode } from "react";
import { useLanguage } from "../i18n";
import type { Api, CommitSummary } from "./JewelApp";
import { Empty, shortId } from "./RunShared";
import { useResource } from "./useResource";
import { count, oid, text, unique } from "./workflowTriggers";

type History = { run_id: string; head: string | null; items: CommitSummary[] };
type Replay = { run_id: string; commit: string; files: Record<string, string> };
const names = ["plan.md", "manifest.json", "usage.json", "tools.ndjson", "transcript.ndjson"];

function validHistory(value: History, run: string) {
  return (
    value?.run_id === run &&
    Array.isArray(value.items) &&
    value.items.length <= 50 &&
    value.items.every(
      (row) =>
        oid(row?.id) &&
        row.id.length === value.head?.length &&
        text(row.authored_at) &&
        Number.isFinite(Date.parse(row.authored_at)) &&
        [row.author_name, row.author_email, row.subject].every((v) => typeof v === "string"),
    ) &&
    value.head === (value.items[0]?.id ?? null) &&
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

export default function Checkpoints({
  api,
  run,
  revision,
  checkpoint,
  select,
  filename,
  open,
  children,
}: {
  api: Api;
  run: string;
  revision?: string;
  checkpoint: string;
  select: (id: string) => void;
  filename: string;
  open: (name: string) => void;
  children: ReactNode;
}) {
  const { tr, time } = useLanguage();
  const [historyRetry, reload] = useState(0);
  const [fileRetry, retry] = useState(0);
  const base = `/api/v1/runs/${encodeURIComponent(run)}/checkpoints`;
  const checkHistory = useCallback((value: History) => validHistory(value, run), [run]);
  const history = useResource(api, `${base}/history`, `${revision}:${historyRetry}`, 12000, checkHistory);
  const commit = checkpoint || history.value?.head || "";
  const checkReplay = useCallback((value: Replay) => validReplay(value, run, commit), [run, commit]);
  const replay = useResource(
    api,
    commit ? `${base}/${encodeURIComponent(commit)}` : undefined,
    fileRetry,
    20000,
    checkReplay,
  );
  const rows = history.value?.items ?? [];
  const failure = history.error ?? replay.error;
  return (
    <div className="space-y-3 p-4 text-sm">
      {failure && (
        <p role="alert" className="text-[var(--bad)]">
          {failure}
          <button className="j-btn ml-2" onClick={() => (history.error ? reload : retry)((n) => n + 1)}>
            {tr("retry")}
          </button>
        </p>
      )}
      {children}
      {commit ? (
        <>
          <select
            aria-label={tr("selectCheckpoint")}
            className="j-input"
            value={commit}
            onChange={(e) => select(e.target.value)}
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
                className="j-input"
                aria-label={tr("snapshotFile")}
                value={filename}
                onChange={(e) => open(e.target.value)}
              >
                {names.map((name) => (
                  <option key={name}>{name}</option>
                ))}
              </select>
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
    </div>
  );
}
