// SPDX-License-Identifier: GPL-3.0-or-later
import { useLanguage } from "../i18n";
import "./change-preview.css";

export type PreviewFile = { path: string; source: boolean; target: boolean };
export type PreviewSelection = { path: string; side: "source" | "target" };

type Props = {
  files: PreviewFile[];
  source: string;
  target: string;
  selection?: PreviewSelection;
  onSelect: (value: PreviewSelection | undefined) => void;
  children: React.ReactNode;
};

export function ChangePreviewControls({ files, source, target, selection, onSelect, children }: Props) {
  const { tr } = useLanguage();
  const file = selection && files.find((f) => f.path === selection.path && f[selection.side]);

  function open(f: PreviewFile) {
    onSelect({ path: f.path, side: f.source ? "source" : "target" });
  }

  return (
    <div className="j-change-preview">
      <div className="j-change-preview-bar">
        <button
          type="button"
          className="j-btn j-btn-sm"
          data-testid="change-preview-toggle"
          aria-expanded={!!file}
          onClick={(event) => {
            if (!file) return open(files[0]);
            event.currentTarget.focus();
            onSelect(undefined);
          }}
        >
          {file ? tr("editCloseFile", tr("htmlPreview")) : tr("htmlPreview")}
        </button>
        {file && (
          <>
            <select
              className="j-input"
              data-testid="change-preview-file"
              aria-label={tr("previewFile")}
              title={file.path}
              value={file.path}
              onChange={(event) => open(files[event.currentTarget.selectedIndex])}
            >
              {files.map(({ path }) => (
                <option key={path} value={path}>
                  {path}
                </option>
              ))}
            </select>
            <div className="j-change-preview-sides">
              {(["target", "source"] as const).map((side) => {
                if (!file[side]) return null;
                const oid = side === "source" ? source : target;
                return (
                  <button
                    key={side}
                    type="button"
                    className="j-btn j-btn-sm"
                    data-testid={`change-preview-${side}`}
                    aria-pressed={selection.side === side}
                    title={oid}
                    onClick={() => {
                      if (selection.side !== side) onSelect({ path: file.path, side });
                    }}
                  >
                    {tr(side === "source" ? "previewSource" : "previewTarget")} <code>{oid.slice(0, 8)}</code>
                  </button>
                );
              })}
            </div>
            <p className="j-muted">{tr("htmlPreviewHint")}</p>
          </>
        )}
      </div>
      {file && children}
    </div>
  );
}
