// SPDX-License-Identifier: GPL-3.0-or-later
import { useId, useMemo, useRef, useState } from "react";
import { useLanguage } from "../i18n";
import { Icon } from "./Icon";
import type { Api, DetailState } from "./JewelApp";
import type { Review } from "./ReviewDiff";
import ReviewRoundList from "./ReviewRoundList";
import { reviewRounds } from "./reviewRounds";
import { useResource } from "./useResource";

type Props = {
  api: Api;
  events: NonNullable<DetailState>["events"];
  run: string;
  pr: string;
  source: string;
  target: string;
  revision: number;
  replay: (sequence: number) => void;
};

export default function RunReviews(props: Props) {
  const { tr } = useLanguage();
  const id = useId();
  const toggle = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  return (
    <section data-review-rounds className="border-b border-[var(--line2)] text-sm">
      <button
        type="button"
        data-review-rounds-toggle
        className="flex min-h-11 w-full items-center gap-2 px-4 py-2 text-left font-semibold hover:bg-[var(--bg2)]"
        ref={toggle}
        aria-controls={id}
        aria-expanded={open}
        onClick={() => setOpen(!open)}
      >
        <Icon name="chevron" size={16} className={open ? "rotate-90" : ""} />
        {tr("reviewRounds")}
      </button>
      <div id={id} hidden={!open}>
        {open && <History {...props} focusToggle={() => toggle.current?.focus()} />}
      </div>
    </section>
  );
}

// Closing the panel drops both the response and the in-flight request. A new
// review event invalidates the snapshot without refetching for every log line.
function History({
  api,
  events,
  run,
  pr,
  source,
  target,
  revision,
  replay,
  focusToggle,
}: Props & { focusToggle: () => void }) {
  const { tr } = useLanguage();
  const [retry, setRetry] = useState(0);
  const { value, error } = useResource<{ items: Review[] }>(
    api,
    `/api/v1/pull-requests/${encodeURIComponent(pr)}/reviews`,
    `${revision}:${retry}`,
    15000,
  );
  const rounds = useMemo(
    () => (Array.isArray(value?.items) ? reviewRounds(events, run, pr, source, target, value.items) : undefined),
    [events, run, pr, source, target, value],
  );
  if (rounds?.length) return <ReviewRoundList rounds={rounds} replay={replay} />;
  if (!error && value === undefined)
    return (
      <p role="status" className="j-muted p-4">
        {tr("loadingHistory")}
      </p>
    );
  return (
    <div role="alert" className="flex flex-wrap items-center gap-2 px-4 pb-3">
      <p className="text-[var(--bad)]">{error || tr("couldNotLoadDataTryAgain")}</p>
      <button
        type="button"
        data-review-rounds-retry
        className="j-btn min-h-11 min-w-11"
        onClick={() => {
          focusToggle();
          setRetry((n) => n + 1);
        }}
      >
        {tr("retry")}
      </button>
    </div>
  );
}
