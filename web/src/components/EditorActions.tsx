// SPDX-License-Identifier: GPL-3.0-or-later
import { useId, useState } from "react";
import { useLanguage } from "../i18n";
import type { EditCommand } from "./editorCommands";
import "./editor-actions.css";

const actions = [
  ["undo", "M9 4 3 10l6 6M3 10h11a6 6 0 0 1 6 6v3"],
  ["redo", "M15 4l6 6-6 6M21 10H10a6 6 0 0 0-6 6v3"],
  ["outdent", "M3 4h18M3 20h18M12 9h9M12 15h9M7 9l-4 3 4 3"],
  ["indent", "M3 4h18M3 20h18M12 9h9M12 15h9M3 9l4 3-4 3"],
] as const;

type Props = {
  busy: boolean;
  canUndo: boolean;
  canRedo: boolean;
  lines: number;
  command: (c: EditCommand) => void;
  go: (raw: string) => boolean;
};

export function EditorActions({ busy, canUndo, canRedo, lines, command, go }: Props) {
  const { tr } = useLanguage();
  const [raw, setRaw] = useState("");
  const [invalid, setInvalid] = useState(false);
  const errorId = useId();

  function jump() {
    if (busy) return;
    const valid = /^[1-9]\d*$/.test(raw) && Number(raw) <= lines;
    setInvalid(!valid || !go(raw));
  }

  return (
    <div className="j-editor-actions" role="group" aria-label={tr("tools")}>
      {actions.map(([name, path]) => (
        <button
          key={name}
          type="button"
          data-testid={`editor-${name}`}
          title={tr(name)}
          aria-label={tr(name)}
          disabled={busy || (name === "undo" && !canUndo) || (name === "redo" && !canRedo)}
          onClick={() => command(name)}
        >
          <svg
            aria-hidden="true"
            width="18"
            height="18"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.8"
            strokeLinecap="round"
            strokeLinejoin="round"
          >
            <path d={path} />
          </svg>
        </button>
      ))}
      <div className="j-editor-jump">
        <input
          className="j-input"
          data-testid="editor-line"
          inputMode="numeric"
          enterKeyHint="go"
          autoComplete="off"
          aria-label={tr("lineNumber")}
          placeholder={tr("lineNumber")}
          aria-invalid={invalid}
          aria-describedby={invalid ? errorId : undefined}
          disabled={busy}
          value={raw}
          onChange={(event) => {
            setRaw(event.target.value);
            setInvalid(false);
          }}
          onKeyDown={(event) => {
            if (event.key !== "Enter" || event.nativeEvent.isComposing || event.keyCode === 229) return;
            event.preventDefault();
            event.stopPropagation();
            if (!event.repeat) jump();
          }}
        />
        <button type="button" data-testid="editor-go" title={tr("goLine")} disabled={busy} onClick={jump}>
          {tr("go")}
        </button>
      </div>
      {invalid && (
        <p id={errorId} role="alert">
          {tr("lineRange", lines)}
        </p>
      )}
    </div>
  );
}
