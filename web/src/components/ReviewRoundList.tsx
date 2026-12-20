// SPDX-License-Identifier: GPL-3.0-or-later
import { useLanguage } from "../i18n";
import { ReviewBody } from "./ReviewDiff";
import type { ReviewRound } from "./reviewRounds";

export default function ReviewRoundList({
  rounds,
  replay,
}: {
  rounds: ReviewRound[];
  replay: (sequence: number) => void;
}) {
  const { tr, term, time } = useLanguage();
  if (!rounds.length) return <p className="j-muted p-3 text-sm">{tr("noReviewsYet")}</p>;
  return (
    <ol aria-label={tr("reviewRounds")} className="min-w-0 text-[13px] [overflow-wrap:anywhere]">
      {rounds.map(({ review, sequence, current }, index) => {
        const { decision, submitted_at, target_oid: target, source_oid: source } = review;
        const result =
          decision === "approve" ? "approved" : decision === "request_changes" ? "changes_requested" : decision;
        const round = tr("reviewRound", index + 1);
        return (
          <li key={review.id} data-review-round data-current={current} className="border-t border-[var(--line2)] p-3">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="min-w-0">
                <div className="flex flex-wrap items-center gap-1.5">
                  <h3 className="text-sm font-semibold">
                    {round} · {term(result)}
                  </h3>
                  <span className={`j-chip max-w-full whitespace-normal ${current ? "j-chip-run" : ""}`}>
                    {tr(current ? "reviewRoundCurrent" : "reviewRoundHistorical")}
                  </span>
                </div>
                <time className="j-muted text-xs" dateTime={submitted_at} title={submitted_at}>
                  {time(submitted_at)}
                </time>
              </div>
              <button
                type="button"
                data-review-replay
                className="j-btn h-auto min-h-[44px] min-w-[44px] max-w-full whitespace-normal"
                onClick={() => replay(sequence)}
              >
                {tr("reviewRoundReplay", index + 1)}
              </button>
            </div>
            <details className="text-xs">
              <summary className="min-h-[44px] cursor-pointer rounded-lg py-3 text-[var(--brand)] focus-visible:outline-2 focus-visible:outline-[var(--brand)]">
                <span className="sr-only">
                  {round} · {tr("targetBranch")} → {tr("sourceBranch")}:{" "}
                </span>
                <code title={`${target || "—"} → ${source || "—"}`}>
                  {target?.slice(0, 8) || "—"} → {source?.slice(0, 8) || "—"}
                </code>
              </summary>
              <dl className="mb-2 rounded-lg bg-[var(--bg2)] p-2">
                <dt className="j-muted">{tr("targetBranch")}</dt>
                <dd>
                  <code>{target || "—"}</code>
                </dd>
                <dt className="j-muted mt-2">{tr("sourceBranch")}</dt>
                <dd>
                  <code>{source || "—"}</code>
                </dd>
              </dl>
            </details>
            <ReviewBody review={review} />
          </li>
        );
      })}
    </ol>
  );
}
