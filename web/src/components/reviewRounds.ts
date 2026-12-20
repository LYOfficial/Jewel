// SPDX-License-Identifier: GPL-3.0-or-later
import type { DetailState } from "./JewelApp";
import type { Review } from "./ReviewDiff";

export type ReviewRound = { review: Review; sequence: number; current: boolean };

const uuid = (s: unknown): s is string =>
  typeof s === "string" && /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/.test(s);
const oid = (s: unknown): s is string => typeof s === "string" && /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(s);
const utf8 = new TextEncoder();
const fits = (s: string, limit: number) => typeof s === "string" && s.length <= limit && utf8.encode(s).length <= limit;

// Mirror jewel-server's verdict limits. Only the API can attest to a system
// reviewer, so never derive findings or confidence from a JSON-looking body.
function validReport(review: Review) {
  const { decision, findings, confidence } = review;
  if (
    review.anchor !== undefined ||
    !Number.isSafeInteger(review.edit_revision) ||
    review.edit_revision < 0 ||
    !fits(review.body, 64 * 1024) ||
    typeof review.submitted_at !== "string" ||
    !review.submitted_at.trim() ||
    typeof confidence !== "number" ||
    !Number.isFinite(confidence) ||
    confidence < 0 ||
    confidence > 1 ||
    !Array.isArray(findings) ||
    findings.length > 32 ||
    !["approve", "request_changes", "escalate"].includes(decision) ||
    (decision === "request_changes" && !findings.length)
  )
    return false;

  for (const f of findings) {
    if (
      !f ||
      Object.keys(f).length !== 5 ||
      !["critical", "error", "warning", "info"].includes(f.severity) ||
      (decision === "approve" && f.severity !== "info") ||
      !Number.isInteger(f.line) ||
      f.line < 1 ||
      f.line > 0xffffffff ||
      !fits(f.file, 1024) ||
      /[\\:\r\n\0]/.test(f.file) ||
      f.file.split("/").some((part) => !part || part === "." || part === "..") ||
      !fits(f.message, 2000) ||
      !f.message.trim() ||
      !fits(f.suggestion, 2000)
    )
      return false;
  }
  return true;
}

export function reviewRounds(
  events: NonNullable<DetailState>["events"],
  run: string,
  pr: string,
  source: string,
  target: string,
  reviews: Review[],
): ReviewRound[] | undefined {
  if (
    !Array.isArray(events) ||
    !Array.isArray(reviews) ||
    !uuid(run) ||
    !uuid(pr) ||
    !oid(source) ||
    !oid(target) ||
    source.length !== target.length
  )
    return undefined;

  const ids = new Set<string>();
  const pending = new Map<string, Review>();
  for (const review of reviews) {
    if (!review || typeof review.id !== "string" || !review.id || ids.has(review.id)) return undefined;
    ids.add(review.id);
    if (typeof review.reviewer !== "string" || !review.reviewer) return undefined;
    if (review.reviewer !== "jewel[reviewer]") continue;
    if (review.pull_request_id !== pr || !uuid(review.id) || !validReport(review)) return undefined;
    if ("run_id" in review && review.run_id !== run) return undefined;
    pending.set(review.id, review);
  }

  const rounds: ReviewRound[] = [];
  const published = new Set<string>();
  let latest: string | undefined;
  let previous = -1;
  for (const event of events) {
    if (!Number.isSafeInteger(event?.sequence) || event.sequence <= previous || typeof event.info?.kind !== "string")
      return undefined;
    previous = event.sequence;
    // JewelApp preserves the parsed top-level JSON fields on info.
    const info = event.info as typeof event.info & Record<string, unknown>;
    if (info.kind !== "agent.published" && info.kind !== "review.completed") continue;
    if (
      info.pull_request_id !== pr ||
      !oid(info.source_oid) ||
      info.source_oid.length !== source.length ||
      (info.run_id !== undefined && info.run_id !== run)
    )
      return undefined;
    if (info.kind === "agent.published") {
      if (event.state !== "PrCreated" || published.has(info.source_oid)) return undefined;
      latest = info.source_oid;
      published.add(latest);
      continue;
    }

    if (
      event.state !== "Reviewing" ||
      info.run_id !== run ||
      info.source_oid !== latest ||
      !uuid(info.review_id) ||
      !uuid(info.model_id) ||
      !oid(info.target_oid) ||
      info.target_oid.length !== source.length ||
      info.target_oid === latest
    )
      return undefined;
    const review = pending.get(info.review_id);
    if (
      !review ||
      review.source_oid !== latest ||
      review.target_oid !== info.target_oid ||
      review.decision !== info.verdict
    )
      return undefined;

    // review_ready can schedule another review of the same publication when the base moves.
    const last = rounds.at(-1)?.review;
    if (last && last.source_oid === latest && last.target_oid === info.target_oid) return undefined;
    pending.delete(review.id);
    rounds.push({ review, sequence: event.sequence, current: latest === source && info.target_oid === target });
  }
  return pending.size ? undefined : rounds;
}
