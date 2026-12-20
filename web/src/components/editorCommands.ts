// SPDX-License-Identifier: GPL-3.0-or-later
import { indentLess, indentMore, isolateHistory, redo, redoDepth, undo, undoDepth } from "@codemirror/commands";
import type { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";

export type EditCommand = "undo" | "redo" | "indent" | "outdent";

const commands = { undo, redo, indent: indentMore, outdent: indentLess };

function editable(state: EditorState) {
  return !state.readOnly && state.facet(EditorView.editable);
}

function ready(view: EditorView) {
  return editable(view.state) && !view.composing && !view.compositionStarted;
}

export function editorHistory(state: EditorState): { canUndo: boolean; canRedo: boolean } {
  const enabled = editable(state);
  return { canUndo: enabled && undoDepth(state) > 0, canRedo: enabled && redoDepth(state) > 0 };
}

export function editCommand(view: EditorView, command: EditCommand): boolean {
  if (!ready(view)) return false;
  const { state } = view;
  const handled = commands[command]({
    state,
    dispatch(tr) {
      // Keep each toolbar edit separate from adjacent typing and deletion. The command already ran the filters.
      if (command === "indent" || command === "outdent") {
        view.dispatch(state.update(tr, { annotations: isolateHistory.of("full"), filter: false, scrollIntoView: true }));
      } else {
        view.dispatch(tr);
      }
    },
  });
  if (handled) view.focus();
  return handled;
}

export function goToEditorLine(view: EditorView, raw: string): boolean {
  if (!ready(view) || !/^[1-9]\d*$/.test(raw)) return false;
  const line = Number(raw);
  const { doc } = view.state;
  if (line > doc.lines) return false;
  const anchor = doc.line(line).from;
  view.dispatch({ selection: { anchor }, effects: EditorView.scrollIntoView(anchor, { y: "center" }), userEvent: "select" });
  view.focus();
  return true;
}
