// SPDX-License-Identifier: GPL-3.0-or-later
import { useState } from "react";
import { useLanguage } from "../i18n";
import { StaticPreview } from "./StaticPreview";
import "./run-html-preview.css";

type Props = { source: string; children: React.ReactNode; onOpen: () => void };

export function RunHtmlPreview({ source, children, onOpen }: Props) {
  const { tr } = useLanguage();
  const [preview, setPreview] = useState<string>();

  if (preview !== undefined && preview !== source) {
    setPreview(undefined);
    return null;
  }

  function toggle() {
    if (preview === undefined) onOpen();
    setPreview(preview === undefined ? source : undefined);
  }

  return (
    <div className="j-run-html">
      <div className="j-run-html-bar">
        <button
          type="button"
          className="j-btn j-btn-sm"
          data-testid="run-html-toggle"
          aria-pressed={preview !== undefined}
          onClick={toggle}
        >
          {tr(preview === undefined ? "htmlPreview" : "backToCode")}
        </button>
        <span className="j-muted">{tr("htmlPreviewHint")}</span>
      </div>
      {preview === undefined ? children : <StaticPreview source={preview} />}
    </div>
  );
}
