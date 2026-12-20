// SPDX-License-Identifier: GPL-3.0-or-later
import { useLayoutEffect, useRef, useState } from "react";
import { useLanguage } from "../i18n";
import "./run-html-preview.css";

type Props = { source: string; children: React.ReactNode; onOpen: () => void };
type Preview = { source: string; doc?: string | null };

export function RunHtmlPreview({ source, children, onOpen }: Props) {
  const { tr } = useLanguage();
  const [preview, setPreview] = useState<Preview>();
  const request = useRef(0);
  useLayoutEffect(() => {
    return () => {
      request.current++;
    };
  }, [source]);

  if (preview && preview.source !== source) {
    setPreview(undefined);
    return null;
  }

  function close() {
    request.current++;
    setPreview(undefined);
  }

  async function load() {
    if (!preview) onOpen();
    const id = ++request.current;
    setPreview({ source });
    try {
      const { staticDocument } = await import("./staticDocument");
      if (id === request.current) setPreview({ source, doc: staticDocument(source) });
    } catch {
      if (id === request.current) setPreview({ source, doc: null });
    }
  }

  return (
    <div className="j-run-html">
      <div className="j-run-html-bar">
        <button
          type="button"
          className="j-btn j-btn-sm"
          data-testid="run-html-toggle"
          aria-pressed={!!preview}
          onClick={preview ? close : load}
        >
          {tr(preview ? "backToCode" : "htmlPreview")}
        </button>
        <span className="j-muted">{tr("htmlPreviewHint")}</span>
      </div>
      {!preview ? (
        children
      ) : preview.doc === undefined ? (
        <p role="status" className="j-muted p-3">
          {tr("loadingPreview")}
        </p>
      ) : !preview.doc ? (
        <div role="alert" className="p-3">
          {tr("htmlPreviewFailed")}{" "}
          <button type="button" className="j-btn j-btn-sm" onClick={load}>
            {tr("retry")}
          </button>
        </div>
      ) : (
        <iframe
          sandbox=""
          referrerPolicy="no-referrer"
          title={tr("htmlPreview")}
          srcDoc={preview.doc}
          onErrorCapture={() => setPreview((current) => (current === preview ? { source, doc: null } : current))}
        />
      )}
    </div>
  );
}
