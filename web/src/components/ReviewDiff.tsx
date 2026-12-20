// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useMemo, useRef, useState } from "react";
import { asError, useFeedback, useLanguage, type Translator } from "../i18n";
import { Icon } from "./Icon";
import { ReviewDraftControls, SaveReviewDraft } from "./ReviewDraftControls";
import { useReviewDraft, type DraftScope } from "./useReviewDraft";
import "./review-diff.css";

export type Anchor = { path: string; side: "source" | "target"; line: number };
export type Annotation = { severity: (typeof ranks)[number]; suggestion: string };
export type InlineReview = { anchor: Anchor; annotation?: Annotation };
export type DiffJump = Anchor | { path: string };
export type DiffFile = { path: string; start: number; additions: number; deletions: number; binary: boolean };
export type Review = {
  edit_revision: number;
  id: string;
  pull_request_id: string;
  reviewer: string;
  decision: string;
  body: string;
  submitted_at: string;
  source_oid: string | null;
  target_oid: string | null;
  anchor?: Anchor;
  findings?: Finding[];
  confidence?: number;
};
const ranks = ["critical", "error", "warning", "info"] as const;
type Finding = Annotation & { file: string; line: number; message: string };
const severityLabel = {
  critical: "findingCritical",
  error: "findingError",
  warning: "findingWarning",
  info: "findingInfo",
} as const;

function FindingText({ finding: f }: { finding: Finding }) {
  const { tr } = useLanguage();
  return (
    <div className="j-finding" data-severity={f.severity}>
      <b>{tr(severityLabel[f.severity])} · </b>
      {f.message}
      {f.suggestion && <p className="mt-1">{tr("findingSuggestion", f.suggestion)}</p>}
    </div>
  );
}

export function ReviewBody({ review, jump }: { review: Review; jump?: (a: Anchor) => void }) {
  const { tr } = useLanguage();
  const { findings, confidence } = review;
  function location(a: Anchor) {
    const name = `${a.path}:${a.side === "target" ? "−" : "+"}${a.line}`;
    return jump ? (
      <button className="j-anchor" onClick={() => jump(a)}>
        {name}
      </button>
    ) : (
      <code className="block mt-2">{name}</code>
    );
  }
  return (
    <div className="mt-1 whitespace-pre-wrap [overflow-wrap:anywhere]">
      {review.anchor && location(review.anchor)}
      {review.anchor && findings?.length ? (
        <FindingText finding={findings[0]} />
      ) : findings && confidence !== undefined ? (
        <>
          <p className="j-muted">{tr("reviewConfidence", Math.round(confidence * 100))}</p>
          {ranks.map((severity) => {
            const group = findings.filter((f) => f.severity === severity);
            return (
              group.length > 0 && (
                <section key={severity} className="j-finding-group">
                  <h4>
                    {tr(severityLabel[severity])} · {group.length}
                  </h4>
                  {group.map((f, i) => (
                    <div key={i}>
                      {location({ path: f.file, side: "source", line: f.line })}
                      <FindingText finding={f} />
                    </div>
                  ))}
                </section>
              )
            );
          })}
        </>
      ) : (
        review.body || tr("noDescriptionProvided")
      )}
    </div>
  );
}

type Row = { text: string; old?: number; next?: number; side?: Anchor["side"] };
function describeMeta(text: string, tr: Translator["tr"]) {
  const mode = /^(new file mode|deleted file mode|old mode|new mode) (\d+)$/.exec(text);
  if (mode) {
    const messages = {
      "new file mode": "diffCreated",
      "deleted file mode": "diffDeleted",
      "old mode": "diffOldMode",
      "new mode": "diffNewMode",
    } as const;
    return tr(messages[mode[1] as keyof typeof messages], mode[2]);
  }
  return text.startsWith("\\ ") ? tr("noFinalNewline") : text;
}
function rowsFor(lines: string[], file: DiffFile, end: number) {
  const rows: Row[] = [];
  let old = 0,
    next = 0,
    hunk = false;
  for (let i = file.start + 1; i < end; i++) {
    const text = lines[i];
    if (text.startsWith("diff --git ")) {
      hunk = false;
      continue;
    }
    const header = /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/.exec(text);
    if (header) {
      old = Number(header[1]);
      next = Number(header[2]);
      hunk = true;
    } else if (hunk) {
      if (text.startsWith("+")) {
        rows.push({ text, next: next++, side: "source" });
        continue;
      }
      if (text.startsWith("-")) {
        rows.push({ text, old: old++, side: "target" });
        continue;
      }
      if (text.startsWith(" ")) {
        rows.push({ text, old: old++, next: next++ });
        continue;
      }
    } else if (/^(index |--- |\+\+\+ )/.test(text)) continue;
    rows.push({ text });
  }
  return rows;
}

const pageSize = 6;
const chunk = 100;
const key = (a: Anchor) => JSON.stringify([a.path, a.side, a.line]);
export function ReviewDiff({
  diff,
  reviews,
  jump,
  send,
  busy,
  onEditing,
  draftScope,
  verifyDraft,
}: {
  diff: { files: DiffFile[]; patch: string };
  reviews?: Review[];
  jump?: DiffJump;
  send?: (inline: InlineReview, body: string) => Promise<void>;
  busy?: boolean;
  onEditing?: (editing: boolean) => void;
  draftScope?: DraftScope;
  verifyDraft?: () => Promise<boolean>;
}) {
  const { tr } = useLanguage();
  const { files, patch } = diff;
  const lines = useMemo(() => patch.replace(/\n$/, "").split(/\r?\n/), [patch]);
  const [start, setStart] = useState(0);
  const [focus, setFocus] = useState<DiffJump>();
  const [pages, setPages] = useState<Record<number, number>>({});
  const [draft, setDraft] = useState<Anchor>();
  const local = useReviewDraft(draftScope);
  const [resumed, setResumed] = useState(false);
  const locked = busy || local.working;
  const uncertain = resumed && local.status === "uncertain";
  useEffect(() => onEditing?.(!!draft || local.working), [draft, local.working, onEditing]);
  const [body, setBody] = useState("");
  const [severity, setSeverity] = useState<Annotation["severity"] | "">("");
  const [suggestion, setSuggestion] = useState("");
  const size = new TextEncoder().encode(suggestion).length;
  const oversized = size > 2000 || suggestion.includes("\0") || new TextEncoder().encode(body).length > 100_000;
  const invalid = !body.trim() || oversized;
  const [failure, setFailure] = useFeedback();
  const root = useRef<HTMLDivElement>(null);
  const resumeAt = useMemo(() => {
    const anchor = local.saved?.anchor;
    if (!anchor) return;
    const index = files.findIndex((f) => f.path === anchor.path && !f.binary);
    if (index < 0) return;
    const rows = rowsFor(lines, files[index], files[index + 1]?.start ?? lines.length);
    const row = rows.findIndex((r) => r.side === anchor.side && (r.next ?? r.old) === anchor.line);
    if (row >= 0) return { index, page: Math.floor(row / chunk) };
  }, [local.saved, files, lines]);
  const notes = useMemo(() => {
    const grouped = new Map<string, { id: string; author: string; body?: string; finding?: Finding }[]>();
    for (const r of reviews ?? []) {
      function add(a: Anchor, id: string, finding?: Finding) {
        const k = key(a);
        if (!grouped.has(k)) grouped.set(k, []);
        grouped.get(k)!.push({ id, author: r.reviewer, body: r.body, finding });
      }
      if (r.anchor) add(r.anchor, r.id, r.findings?.[0]);
      else r.findings?.forEach((f, i) => add({ path: f.file, side: "source", line: f.line }, `${r.id}-${i}`, f));
    }
    return grouped;
  }, [reviews]);
  const visible = useMemo(
    () =>
      files.slice(start, start + pageSize).map((file, i) => ({
        file,
        rows: file.binary ? [] : rowsFor(lines, file, files[start + i + 1]?.start ?? lines.length),
      })),
    [files, lines, start],
  );
  useEffect(() => {
    if (!jump) return;
    const i = files.findIndex((f) => f.path === jump.path);
    if (i >= 0) {
      setStart(files.length <= pageSize ? 0 : i);
      if ("line" in jump) {
        const rows = rowsFor(lines, files[i], files[i + 1]?.start ?? lines.length);
        const row = rows.findIndex((r) => (jump.side === "target" ? r.old : r.next) === jump.line);
        setPages({ [i]: Math.max(0, Math.floor(row / chunk)) });
      } else setPages({});
    }
    setFocus(jump);
  }, [jump, files, lines]);
  useEffect(() => {
    if (!focus) return;
    if ("line" in focus) {
      (root.current?.querySelector<HTMLElement>("[data-focus=true], [data-missing-line]") ?? root.current)?.scrollIntoView({
        block: "center",
      });
    } else {
      const heading = root.current?.querySelector<HTMLElement>("[data-jump=true]");
      heading?.focus({ preventScroll: true });
      heading?.scrollIntoView({ block: "center" });
    }
  }, [focus]);
  function move(index: number) {
    setStart(index);
    setPages({});
    setFocus(undefined);
    root.current?.scrollIntoView({ block: "start" });
  }
  function clearDraft() {
    setDraft(undefined);
    setResumed(false);
    setBody("");
    setSeverity("");
    setSuggestion("");
  }
  function restore() {
    if (!resumeAt || !verifyDraft || draft || locked || !send) return;
    void local.restore(verifyDraft, (saved) => {
      setStart(files.length <= pageSize ? 0 : resumeAt.index);
      setPages({ [resumeAt.index]: resumeAt.page });
      setFocus(saved.anchor);
      setFailure(null);
      setResumed(true);
      setDraft(saved.anchor);
      setBody(saved.body);
      setSeverity(saved.severity);
      setSuggestion(saved.suggestion);
    });
  }
  function snapshot(anchor: Anchor, { source, target, revision }: DraftScope) {
    return { source, target, revision, anchor, body, severity, suggestion };
  }
  async function save() {
    if (!draftScope || !draft || locked || uncertain) return;
    setFailure(null);
    if (await local.save(snapshot(draft, draftScope))) {
      clearDraft();
      requestAnimationFrame(() =>
        root.current?.querySelector<HTMLButtonElement>('[data-testid="review-draft-restore"]')?.focus(),
      );
    }
  }
  async function post() {
    if (!draft || !send || locked || uncertain || invalid) return;
    setFailure(null);
    local.resetFeedback();
    try {
      const publish = () => send({ anchor: draft, annotation: severity ? { severity, suggestion } : undefined }, body);
      if (resumed && draftScope) {
        if (!(await local.publish(snapshot(draft, draftScope), publish))) return;
      } else await publish();
      clearDraft();
    } catch (err) {
      setFailure(asError(err));
    }
  }
  const lineFocus = focus && "line" in focus ? focus : undefined;
  const missing =
    lineFocus &&
    !visible.some(
      ({ file, rows }) =>
        file.path === lineFocus.path &&
        rows.some((r) => (lineFocus.side === "source" ? r.next : r.old) === lineFocus.line),
    );
  return (
    <div ref={root} className="j-diff">
      {!draft && draftScope && (
        <>
          <ReviewDraftControls
            status={local.saved && !resumeAt ? "stale" : local.status}
            busy={!!locked}
            location={
              local.saved && resumeAt
                ? `${local.saved.anchor.path}:${local.saved.anchor.side === "target" ? "−" : "+"}${local.saved.anchor.line}`
                : undefined
            }
            restore={restore}
            discard={local.discard}
          />
          {local.failure && <p className="p-3 text-[var(--bad)]" role="alert">{local.failure}</p>}
        </>
      )}
      {!files.length && <p className="j-muted p-4 text-sm">{tr("noFileDifferencesBetweenTheseBranches")}</p>}
      {files.length > pageSize && (
        <div className="j-diff-nav">
          <select
            className="j-input"
            aria-label={tr("changedFiles")}
            value={start}
            disabled={!!draft}
            onChange={(e) => move(Number(e.target.value))}
          >
            {files.map((f, i) => (
              <option key={i} value={i}>
                {i + 1}/{files.length} · {f.path} {f.binary ? tr("binaryFile") : `+${f.additions} −${f.deletions}`}
              </option>
            ))}
          </select>
          <button
            className="j-btn"
            aria-label={tr("previousFiles")}
            disabled={!!draft || !start}
            onClick={() => move(Math.max(start - pageSize, 0))}
          >
            ←
          </button>
          <button
            className="j-btn"
            aria-label={tr("nextFiles")}
            disabled={!!draft || start + pageSize >= files.length}
            onClick={() => move(start + pageSize)}
          >
            →
          </button>
        </div>
      )}
      {missing && (
        <p role="status" data-missing-line className="p-3 text-[var(--warn)]">
          {tr("outsideDiff")}
        </p>
      )}
      {visible.map(({ file, rows }, index) => {
        const i = start + index;
        const page = pages[i] ?? 0;
        return (
          <section key={file.path} className="j-diff-file">
            <h3 tabIndex={-1} data-jump={!lineFocus && focus?.path === file.path}>
              <Icon name="file" size={15} />
              <bdi className="font-mono whitespace-pre-wrap">{file.path}</bdi>
              {file.binary ? (
                <span className="j-chip">{tr("binaryFile")}</span>
              ) : (
                <>
                  {file.additions > 0 && <span className="j-chip j-chip-ok">+{file.additions}</span>}
                  {file.deletions > 0 && <span className="j-chip j-chip-bad">−{file.deletions}</span>}
                </>
              )}
            </h3>
            {rows.length > chunk && (
              <div className="j-diff-nav">
                <span className="mr-auto">
                  {page * chunk + 1}–{Math.min((page + 1) * chunk, rows.length)} / {rows.length}
                </span>
                {[-1, 1].map((d) => (
                  <button
                    className="j-btn"
                    key={d}
                    aria-label={tr(d < 0 ? "previousLines" : "nextLines")}
                    disabled={!!draft || page + d < 0 || (page + d) * chunk >= rows.length}
                    onClick={() => {
                      setFocus(undefined);
                      setPages({ ...pages, [i]: page + d });
                    }}
                  >
                    {d < 0 ? "←" : "→"}
                  </button>
                ))}
              </div>
            )}
            <div key={page} className="j-diff-scroll j-scrollbar" tabIndex={rows.length ? 0 : undefined}>
              {rows.slice(page * chunk, (page + 1) * chunk).map((r, j) => {
                const line = r.next ?? r.old;
                const a: Anchor | undefined = line ? { path: file.path, side: r.side ?? "source", line } : undefined;
                const k = a && key(a);
                const active = a && draft && k === key(draft);
                const label = a ? tr(a.side === "source" ? "commentAdded" : "commentDeleted", a.line) : "";
                return (
                  <div key={page * chunk + j} data-focus={!!lineFocus && k === key(lineFocus)}>
                    <div className="j-diff-line" data-side={r.side ?? (line ? "context" : "meta")}>
                      {line && (
                        <span className="j-gutter">
                          <span>{r.old}</span>
                          <span>{r.next}</span>
                          {send && r.side && (
                            <button
                              aria-label={label}
                              title={label}
                              disabled={locked || !!draft}
                              onClick={() => {
                                setDraft(a);
                                setFailure(null);
                                local.resetFeedback();
                              }}
                            >
                              <Icon name="plus" size={14} />
                            </button>
                          )}
                        </span>
                      )}
                      <code>{line ? r.text : describeMeta(r.text, tr)}</code>
                    </div>
                    {k &&
                      notes.get(k)?.map((n) => (
                        <div className="j-inline" key={n.id}>
                          <b>{n.author === "jewel[reviewer]" ? tr("independentReviewer") : n.author}</b>
                          {n.finding ? <FindingText finding={n.finding} /> : <p>{n.body}</p>}
                        </div>
                      ))}
                    {active && (
                      <div className="j-inline grid gap-2">
                        <label className="flex flex-wrap items-center justify-between gap-1 font-medium">
                          {tr("reviewSeverity")}
                          <select
                            className="j-input"
                            value={severity}
                            disabled={locked || uncertain}
                            onChange={(e) => setSeverity(e.target.value as typeof severity)}
                          >
                            <option value="" disabled={!!suggestion}>
                              {tr("comment")}
                            </option>
                            {ranks.map((rank) => (
                              <option key={rank} value={rank}>
                                {tr(severityLabel[rank])}
                              </option>
                            ))}
                          </select>
                        </label>
                        <textarea
                          autoFocus
                          className="j-input"
                          value={body}
                          aria-label={label}
                          placeholder={tr("writeAReview")}
                          disabled={locked}
                          readOnly={uncertain}
                          onChange={(e) => setBody(e.target.value)}
                        />
                        {severity && (
                          <label className="grid gap-1">
                            <span className="flex flex-wrap justify-between gap-1">
                              {tr("reviewSuggestion")}
                              <small className={size > 2000 ? "text-[var(--bad)]" : "j-muted"}>
                                {tr("handoffBytes", size, 2000)}
                              </small>
                            </span>
                            <textarea
                              className="j-input"
                              aria-label={tr("reviewSuggestion")}
                              disabled={locked}
                              readOnly={uncertain}
                              value={suggestion}
                              onChange={(e) => setSuggestion(e.target.value)}
                            />
                            <small className="j-muted">{tr("reviewSuggestionHint")}</small>
                          </label>
                        )}
                        {failure && (
                          <p role="alert" className="text-[var(--bad)]">
                            {failure}
                          </p>
                        )}
                        {local.failure && <p role="alert" className="text-[var(--bad)]">{local.failure}</p>}
                        {draftScope && local.enabled && (
                          <SaveReviewDraft
                            busy={!!locked}
                            disabled={oversized || (!body.trim() && !suggestion.trim())}
                            replace={local.status !== "none" && !resumed}
                            save={() => void save()}
                          />
                        )}
                        <div className="flex flex-wrap justify-end gap-2">
                          <button className="j-btn" disabled={locked} onClick={clearDraft}>
                            {tr("cancel")}
                          </button>
                          <button
                            className="j-btn j-btn-primary"
                            disabled={invalid || locked || uncertain}
                            onClick={() => void post()}
                          >
                            {tr("send")}
                          </button>
                        </div>
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          </section>
        );
      })}
      {files.length > pageSize && (
        <div className="j-diff-nav justify-between">
          <button className="j-btn" disabled={!!draft || !start} onClick={() => move(Math.max(start - pageSize, 0))}>
            {tr("previousFiles")}
          </button>
          <button
            className="j-btn"
            disabled={!!draft || start + pageSize >= files.length}
            onClick={() => move(start + pageSize)}
          >
            {tr("nextFiles")}
          </button>
        </div>
      )}
    </div>
  );
}
