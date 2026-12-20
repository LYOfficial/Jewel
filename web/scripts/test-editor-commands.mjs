// SPDX-License-Identifier: GPL-3.0-or-later
// Run from web/: node --experimental-strip-types --test scripts/test-editor-commands.mjs
import assert from "node:assert/strict";
import test from "node:test";
import { history, redoDepth, undoDepth } from "@codemirror/commands";
import { indentUnit } from "@codemirror/language";
import { EditorState, StateEffect, Transaction } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { editCommand, editorHistory, goToEditorLine } from "../src/components/editorCommands.ts";

function editor(doc, selection, extensions = []) {
  const view = {
    state: EditorState.create({ doc, selection, extensions: [history(), extensions] }),
    focuses: 0,
    focus() {
      view.focuses++;
    },
    dispatch(spec) {
      const tr = spec instanceof Transaction ? spec : view.state.update(spec);
      assert.equal(tr.startState, view.state);
      view.state = tr.state;
      view.effects = tr.effects;
    },
  };
  return view;
}

test("line navigation collapses the selection at the centered line start, including the final empty line", () => {
  const view = editor("一\n  two\n", { anchor: 5, head: 1 });
  for (const [raw, anchor] of [["2", 2], ["3", 8], ["1", 0]]) {
    assert.equal(goToEditorLine(view, raw), true);
    assert.deepEqual(view.state.selection.toJSON().ranges, [{ anchor, head: anchor }]);
    assert.deepEqual(view.effects, [EditorView.scrollIntoView(anchor, { y: "center" })]);
  }
  assert.equal(view.focuses, 3);
  assert.deepEqual(editorHistory(view.state), { canUndo: false, canRedo: false });
  assert.equal(goToEditorLine(editor(""), "1"), true);
});

test("invalid or out-of-range line numbers have no side effects", () => {
  const view = editor("a\nb", { anchor: 1 });
  const initial = view.state;
  for (const raw of ["", " ", "0", "01", "-1", "+1", " 1", "1 ", "1.0", "1e0", "0x1", "2x", "3", "9".repeat(400)]) {
    assert.equal(goToEditorLine(view, raw), false, raw);
  }
  assert.equal(view.state, initial);
  assert.equal(view.focuses, 0);
});

test("indentation follows the configured unit and preserves a backward selection ending at a line boundary", () => {
  const view = editor("a\nb\nc", { anchor: 4, head: 0 }, indentUnit.of("\t"));
  const original = view.state;
  assert.equal(editCommand(view, "indent"), true);
  const indented = view.state;
  assert.equal(indented.doc.toString(), "\ta\n\tb\nc");
  assert.deepEqual(indented.selection.toJSON().ranges, [{ anchor: 6, head: 1 }]);
  for (const [command, expected] of [["undo", original], ["redo", indented], ["outdent", original]]) {
    assert.equal(editCommand(view, command), true);
    assert.ok(view.state.doc.eq(expected.doc));
    assert.ok(view.state.selection.eq(expected.selection));
  }
  assert.equal(view.focuses, 4);
});

test("each toolbar edit and adjacent typing undo separately; a new edit clears redo", () => {
  const view = editor("x");
  assert.equal(editCommand(view, "undo"), false);
  assert.equal(editCommand(view, "redo"), false);
  assert.equal(editCommand(view, "indent"), true);
  assert.equal(editCommand(view, "indent"), true);
  view.dispatch({ ...view.state.replaceSelection("y"), userEvent: "input.type" });
  assert.equal(editCommand(view, "outdent"), true);
  assert.equal(editCommand(view, "outdent"), true);
  assert.equal(view.state.doc.toString(), "yx");
  assert.equal(undoDepth(view.state), 5);
  assert.deepEqual(editorHistory(view.state), { canUndo: true, canRedo: false });
  for (const doc of ["  yx", "    yx", "    x", "  x", "x"]) {
    assert.equal(editCommand(view, "undo"), true);
    assert.equal(view.state.doc.toString(), doc);
  }
  assert.deepEqual(editorHistory(view.state), { canUndo: false, canRedo: true });
  assert.equal(editCommand(view, "redo"), true);
  assert.deepEqual(editorHistory(view.state), { canUndo: true, canRedo: true });
  assert.equal(goToEditorLine(view, "1"), true);
  assert.equal(redoDepth(view.state), 4);
  assert.equal(editCommand(view, "indent"), true);
  assert.equal(redoDepth(view.state), 0);
});

test("read-only, non-editable and composing views reject navigation and edits even with history", () => {
  for (const lock of [EditorState.readOnly.of(true), EditorView.editable.of(false), "composing", "compositionStarted"]) {
    const view = editor("a\nb");
    editCommand(view, "indent");
    editCommand(view, "indent");
    editCommand(view, "undo");
    if (typeof lock === "string") view[lock] = true;
    else {
      view.dispatch({ effects: StateEffect.appendConfig.of(lock) });
      assert.deepEqual(editorHistory(view.state), { canUndo: false, canRedo: false });
    }
    const { state, focuses } = view;
    assert.equal(undoDepth(state), 1);
    assert.equal(redoDepth(state), 1);
    assert.equal(goToEditorLine(view, "2"), false);
    for (const command of ["indent", "outdent", "undo", "redo"]) assert.equal(editCommand(view, command), false);
    assert.equal(view.state, state);
    assert.equal(view.focuses, focuses);
  }
});
