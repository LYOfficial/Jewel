// SPDX-License-Identifier: GPL-3.0-or-later
import { useCallback, useMemo, useState } from "react";
import type { Api } from "./JewelApp";
import type { DiffSummary } from "./PullRequestPage";
import { ChangePreviewControls, type PreviewSelection } from "./ChangePreviewControls";
import { previewFiles } from "./previewFiles";
import { readBlob } from "./repositoryRead";
import { StaticPreview } from "./StaticPreview";

type Props = {
  api: Api;
  repo: string;
  diff: Pick<DiffSummary, "files" | "patch" | "source_oid" | "target_oid">;
};

export default function ChangePreview({ api, repo, diff }: Props) {
  const files = useMemo(() => previewFiles(diff), [diff]);
  const [choice, select] = useState<PreviewSelection>();
  const { source_oid: source, target_oid: target } = diff;
  const oid = choice?.side === "target" ? target : source;
  // The patch determines which files to offer. Only a new authorized read
  // of the complete blob at the selected commit can supply a document.
  const load = useCallback(
    (signal: AbortSignal) => readBlob(api, repo, oid, choice?.path ?? "", signal),
    [api, repo, oid, choice],
  );
  if (!files.length) return null;
  return (
    <ChangePreviewControls files={files} source={source} target={target} selection={choice} onSelect={select}>
      {choice && <StaticPreview key={JSON.stringify([oid, choice.path])} source={load} />}
    </ChangePreviewControls>
  );
}
