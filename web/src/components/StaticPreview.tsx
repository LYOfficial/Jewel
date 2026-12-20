// SPDX-License-Identifier: GPL-3.0-or-later
import { useEffect, useState } from "react";
import { asError, useFeedback, useLanguage } from "../i18n";

type Source = string | ((signal: AbortSignal) => Promise<string>);

// Both the live view and the published diff use this one path to srcDoc.
// The caller unmounts the frame when the selected revision or file changes.
export function StaticPreview({ source }: { source: Source }) {
  const { tr } = useLanguage();
  const [failure, setFailure] = useFeedback();
  const [doc, setDoc] = useState<string>();
  const [retry, setRetry] = useState(0);
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    async function render() {
      const text = typeof source === "string" ? source : await source(signal);
      signal.throwIfAborted();
      const { staticDocument } = await import("./staticDocument");
      if (signal.aborted) return;
      const value = staticDocument(text);
      if (value) setDoc(value);
      else setFailure("htmlPreviewFailed");
    }
    void render().catch((error) => {
      if (!signal.aborted) setFailure(asError(error, "htmlPreviewFailed"));
    });
    return () => controller.abort();
  }, [source, retry, setFailure]);

  if (failure)
    return (
      <div role="alert" className="p-3">
        {failure}{" "}
        <button
          type="button"
          className="j-btn j-btn-sm min-h-11 min-w-11"
          onClick={() => {
            setDoc(undefined);
            setFailure(null);
            setRetry((n) => n + 1);
          }}
        >
          {tr("retry")}
        </button>
      </div>
    );
  if (!doc)
    return (
      <p role="status" className="j-muted p-3">
        {tr("loadingPreview")}
      </p>
    );
  return (
    <iframe
      sandbox=""
      referrerPolicy="no-referrer"
      title={tr("htmlPreview")}
      srcDoc={doc}
      onErrorCapture={() => setFailure("htmlPreviewFailed")}
    />
  );
}
