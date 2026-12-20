// SPDX-License-Identifier: GPL-3.0-or-later
import { useLayoutEffect, useRef, useState } from "react";
import { Compartment, EditorState, Text } from "@codemirror/state";
import { Decoration, EditorView, highlightActiveLine, keymap, lineNumbers } from "@codemirror/view";
import { bracketMatching, HighlightStyle, indentOnInput, syntaxHighlighting } from "@codemirror/language";
import { defaultKeymap, history, historyKeymap } from "@codemirror/commands";
import { closeSearchPanel, openSearchPanel, search, searchKeymap, searchPanelOpen } from "@codemirror/search";
import { Chunk, unifiedMergeView } from "@codemirror/merge";
import { tags } from "@lezer/highlight";
import { useLanguage, type Translator } from "../i18n";
import { Icon } from "./Icon";
import { EditorActions } from "./EditorActions";
import { editCommand, editorHistory, goToEditorLine } from "./editorCommands";
import "./code-editor.css";

const syntax = syntaxHighlighting(
  HighlightStyle.define([
    { tag: [tags.keyword, tags.modifier, tags.heading], class: "j-syntax-keyword" },
    { tag: [tags.string, tags.regexp, tags.attributeValue, tags.link], class: "j-syntax-string" },
    { tag: [tags.number, tags.bool, tags.null, tags.atom], class: "j-syntax-value" },
    { tag: [tags.typeName, tags.function(tags.variableName), tags.tagName, tags.propertyName], class: "j-syntax-name" },
    { tag: tags.comment, class: "j-syntax-comment" },
  ]),
);

function language(path: string) {
  const ext = path.split(".").pop()?.toLowerCase();
  switch (ext) {
    case "rs":
      return import("@codemirror/lang-rust").then((m) => m.rust());
    case "py":
    case "pyi":
      return import("@codemirror/lang-python").then((m) => m.python());
    case "js":
    case "mjs":
    case "cjs":
    case "ts":
    case "jsx":
    case "tsx":
      return import("@codemirror/lang-javascript").then((m) =>
        m.javascript({ typescript: ext.startsWith("t"), jsx: ext.endsWith("x") }),
      );
    case "json":
      return import("@codemirror/lang-json").then((m) => m.json());
    case "yml":
    case "yaml":
      return import("@codemirror/lang-yaml").then((m) => m.yaml());
    case "css":
      return import("@codemirror/lang-css").then((m) => m.css());
    case "html":
    case "htm":
      return import("@codemirror/lang-html").then((m) => m.html());
    case "md":
    case "markdown":
      return import("@codemirror/lang-markdown").then((m) => m.markdown());
  }
}

function phrases(tr: Translator["tr"]) {
  return EditorState.phrases.of({
    Find: tr("findInFile"),
    Replace: tr("editReplace"),
    next: tr("nextMatch"),
    previous: tr("previousMatch"),
    all: tr("all"),
    "match case": tr("matchCase"),
    regexp: tr("editRegex"),
    "by word": tr("wholeWord"),
    replace: tr("editReplace"),
    "replace all": tr("replaceAll"),
    close: tr("close"),
    "Go to line": tr("goLine"),
    go: tr("goLine"),
    "current match": tr("currentMatch"),
    "on line": tr("onLine"),
    "replaced match on line $": tr("replacedLine", "$"),
    "replaced $ matches": tr("replacedMatches", "$"),
    "$ more lines": tr("editMoreLines", "$"),
  });
}

export function lineEnding(text: string) {
  if (!text.includes("\r")) return "LF";
  return /\r(?!\n)|(?<!\r)\n/.test(text) ? "mixed" : "CRLF";
}

function marks(base: string, doc: Text) {
  const original = Text.of(base.split(/\r?\n/));
  const chunks = Chunk.build(original, doc, { scanLimit: 500, timeout: 45 });
  let added = 0,
    removed = 0;
  function lines(text: Text, from: number, to: number) {
    // CodeMirror includes a virtual empty line after the final newline.
    if (from === to || from >= text.length) return 0;
    return text.lineAt(Math.min(text.length - 1, to - 1)).number - text.lineAt(from).number + 1;
  }
  const mark = Decoration.line({ class: "j-line-changed" });
  const deleted = Decoration.line({ class: "j-line-deleted" });
  const ranges = [];
  for (const chunk of chunks) {
    added += lines(doc, chunk.fromB, chunk.toB);
    removed += lines(original, chunk.fromA, chunk.toA);
    if (ranges.length >= 5000) continue;
    if (chunk.fromB === chunk.toB) ranges.push(deleted.range(doc.lineAt(Math.min(doc.length, chunk.fromB)).from));
    for (let pos = chunk.fromB; pos < chunk.toB && pos <= doc.length && ranges.length < 5000; ) {
      ranges.push(mark.range(pos));
      pos = doc.lineAt(pos).to + 1;
    }
  }
  return {
    ranges: Decoration.set(ranges, true),
    first: Math.min(doc.length, chunks[0]?.fromB ?? 0),
    added,
    removed,
    precise: chunks.every((c) => c.precise),
  };
}

type Props = {
  path: string;
  text: string;
  label: string;
  base?: string;
  busy?: boolean;
  autoFocus?: boolean;
  onChange?: (value: string) => void;
  compact?: boolean;
  preview?: boolean;
  actions?: boolean;
  location?: import("./CodeSearch").Location;
  onStats?: (stats: { added: number; removed: number; precise: boolean }) => void;
};

export function CodeEditor({
  path,
  text,
  label,
  base,
  busy,
  autoFocus,
  onChange,
  compact,
  preview,
  actions,
  onStats,
  location,
}: Props) {
  const { tr } = useLanguage();
  const container = useRef<HTMLDivElement>(null);
  const editor = useRef<EditorView | null>(null);
  const options = useRef(new Compartment());
  const changes = useRef(new Compartment());
  const update = useRef(onChange);
  const stats = useRef(onStats);
  const syncing = useRef(false);
  const ending = useRef<ReturnType<typeof lineEnding>>("LF");
  const editable = !!onChange;
  const [available, setAvailable] = useState({ canUndo: false, canRedo: false });
  useLayoutEffect(() => {
    update.current = onChange;
    stats.current = onStats;
  }, [onChange, onStats]);
  useLayoutEffect(() => {
    const lang = new Compartment();
    ending.current = lineEnding(text);
    const view = new EditorView({
      parent: container.current!,
      doc: text,
      extensions: [
        options.current.of([]),
        changes.current.of([]),
        lang.of([]),
        syntax,
        lineNumbers(),
        bracketMatching(),
        search({ top: true }),
        keymap.of([...searchKeymap, ...defaultKeymap]),
        editable ? [history(), keymap.of(historyKeymap), indentOnInput(), highlightActiveLine()] : [],
        EditorView.updateListener.of(({ docChanged, state }) => {
          if (!docChanged) return;
          if (editable) {
            const next = editorHistory(state);
            setAvailable((prev) => (prev.canUndo === next.canUndo && prev.canRedo === next.canRedo ? prev : next));
          }
          if (!syncing.current)
            update.current?.(state.doc.toString().replace(/\n/g, ending.current === "CRLF" ? "\r\n" : "\n"));
        }),
      ],
    });
    editor.current = view;
    if (editable) setAvailable(editorHistory(view.state));
    if (autoFocus && editable) view.focus();
    void language(path)
      ?.then((extension) => {
        if (editor.current === view) view.dispatch({ effects: lang.reconfigure(extension) });
      })
      .catch(() => {
        /* The plain text editor remains usable if a grammar is unavailable. */
      });
    return () => {
      editor.current = null;
      view.destroy();
    };
  }, [path, editable]);
  useLayoutEffect(() => {
    const view = editor.current!;
    const reopen = searchPanelOpen(view.state);
    if (reopen) closeSearchPanel(view);
    const write = editable && !busy;
    view.dispatch({
      effects: options.current.reconfigure([
        phrases(tr),
        EditorView.editable.of(write),
        EditorState.readOnly.of(!write),
        EditorView.contentAttributes.of({
          "aria-label": label,
          "aria-readonly": String(!write),
          tabindex: "0",
          spellcheck: "false",
        }),
      ]),
    });
    if (reopen && !busy) openSearchPanel(view);
  }, [tr, label, busy, editable, path]);
  useLayoutEffect(() => {
    const view = editor.current!;
    const doc = text.replace(/\r\n?/g, "\n");
    if (text.includes("\n")) ending.current = lineEnding(text);
    if (doc !== view.state.doc.toString()) {
      syncing.current = true;
      try {
        view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: doc } });
      } finally {
        syncing.current = false;
      }
    }
    if (base === undefined) return;
    if (preview) {
      view.dispatch({
        effects: changes.current.reconfigure(
          unifiedMergeView({
            original: Text.of(base.split(/\r?\n/)),
            mergeControls: false,
            diffConfig: { scanLimit: 500, timeout: 45 },
          }),
        ),
      });
      return;
    }
    const highlight = () => {
      const { ranges, first, added, removed, precise } = marks(base, view.state.doc);
      stats.current?.({ added, removed, precise });
      view.dispatch({
        effects: [
          changes.current.reconfigure(EditorView.decorations.of(ranges)),
          ...(compact && !view.hasFocus ? [EditorView.scrollIntoView(first, { y: "center" })] : []),
        ],
      });
    };
    const timer = window.setTimeout(highlight, compact ? 0 : 160);
    return () => window.clearTimeout(timer);
  }, [base, text, path, editable, compact, preview]);
  useLayoutEffect(() => {
    const view = editor.current!;
    if (!location || location.line < 1 || location.line > view.state.doc.lines) return;
    const line = view.state.doc.line(location.line);
    const at = line.text.indexOf(location.query);
    if (at < 0) return;
    const anchor = line.from + at;
    view.dispatch({
      selection: { anchor, head: anchor + location.query.length },
      effects: EditorView.scrollIntoView(anchor, { y: "center", x: "center" }),
    });
    view.focus();
  }, [location, path, editable]);
  const showActions = actions && editable && !compact && !preview;
  const lines = text.split(/\r\n?|\n/).length;
  return (
    <div className="j-editor" data-compact={compact}>
      {showActions && (
        <EditorActions
          key={path}
          busy={!!busy}
          lines={lines}
          {...available}
          command={(command) => {
            if (!busy && editor.current) editCommand(editor.current, command);
          }}
          go={(raw) => !busy && !!editor.current && goToEditorLine(editor.current, raw)}
        />
      )}
      <div ref={container} />
      {!compact && (
        <div className="j-editor-footer">
          <button type="button" onClick={() => editor.current && openSearchPanel(editor.current)}>
            <Icon name="search" size={14} />
            {tr("findInFile")}
          </button>
          <span>UTF-8</span>
          <span>{lineEnding(text) === "mixed" ? tr("mixedLines") : lineEnding(text)}</span>
          <span>{tr("editorLines", lines)}</span>
        </div>
      )}
    </div>
  );
}
