// The code editor of the regency web client (D64: runbook scripts and YAML).
// Exposed as window.RegencyCodeEditor; the Rust side binds to it (code.rs).
import { basicSetup } from "codemirror";
import { EditorView, keymap, placeholder as placeholderText } from "@codemirror/view";
import { EditorState, Compartment, Transaction } from "@codemirror/state";
import { indentWithTab } from "@codemirror/commands";
import { HighlightStyle, StreamLanguage, syntaxHighlighting } from "@codemirror/language";
import { highlightCode, tags as t } from "@lezer/highlight";
import { shell } from "@codemirror/legacy-modes/mode/shell";
import { powerShell } from "@codemirror/legacy-modes/mode/powershell";
// the plain json mode tells keys and strings alike
import { jsonld as json } from "@codemirror/legacy-modes/mode/javascript";
import { toml } from "@codemirror/legacy-modes/mode/toml";
import { python } from "@codemirror/lang-python";
import { yaml } from "@codemirror/lang-yaml";

// Cedar policies and their schema (no published CodeMirror mode)
const cedar = {
  name: "cedar",
  token(stream) {
    if (stream.eatSpace()) return null;
    if (stream.match("//")) {
      stream.skipToEnd();
      return "comment";
    }
    if (stream.match(/^"(?:[^"\\]|\\.)*"?/)) return "string";
    if (stream.match(/^@\w+/)) return "meta";
    if (stream.match(/^\d+/)) return "number";
    if (stream.match(/^\.\w+/)) return "propertyName";
    if (stream.match(/^\w+(?=\s*::)/)) return "typeName";
    if (stream.match(/^(?:permit|forbid|when|unless|if|then|else|in|has|like|is|entity|action|type|namespace|appliesTo|enum|tags)\b/)) return "keyword";
    if (stream.match(/^(?:true|false)\b/)) return "bool";
    if (stream.match(/^(?:principal|resource|context)\b/)) return "variableName.special";
    if (stream.match(/^[A-Z]\w*/)) return "typeName";
    if (stream.match(/^\w+/)) return "variableName";
    if (stream.match(/^(?:==|!=|<=|>=|&&|\|\||[<>!+*-])/)) return "operator";
    stream.next();
    return null;
  },
  languageData: { commentTokens: { line: "//" } },
};

function language(name) {
  switch (name) {
    case "sh":
    case "bash":
      return StreamLanguage.define(shell);
    case "pwsh":
    case "powershell":
      return StreamLanguage.define(powerShell);
    case "python":
      return python();
    case "yaml":
      return yaml();
    case "json":
      return StreamLanguage.define(json);
    case "toml":
      return StreamLanguage.define(toml);
    case "cedar":
      return StreamLanguage.define(cedar);
    default:
      return []; // cmd and anything else: plain text
  }
}

// colours from the page's CSS variables, so both themes follow
const theme = EditorView.theme({
  "&": {
    color: "var(--code-fg)",
    backgroundColor: "var(--code-bg)",
    border: "1px solid var(--line)",
    borderRadius: "6px",
    fontSize: "14px",
  },
  ".cm-content": { fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace", caretColor: "var(--code-cursor)" },
  ".cm-cursor, .cm-dropCursor": { borderLeftColor: "var(--code-cursor)", borderLeftWidth: "2px" },
  "&.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground, .cm-selectionBackground, .cm-content ::selection": {
    backgroundColor: "var(--code-selection)",
  },
  ".cm-selectionMatch, .cm-searchMatch": { backgroundColor: "var(--code-match)" },
  ".cm-searchMatch-selected": { outline: "1px solid var(--accent)" },
  "&.cm-focused .cm-matchingBracket": { backgroundColor: "var(--code-match)", outline: "1px solid var(--line-strong)" },
  ".cm-placeholder": { color: "var(--code-comment)" },
  ".cm-foldPlaceholder": { backgroundColor: "var(--panel-2)", borderColor: "var(--line)", color: "var(--muted)" },
  ".cm-panels, .cm-tooltip": { backgroundColor: "var(--panel-2)", color: "var(--fg)", border: "1px solid var(--line)" },
  ".cm-tooltip.cm-tooltip-autocomplete > ul > li[aria-selected]": { backgroundColor: "var(--primary)", color: "#fff" },
  ".cm-textfield": { backgroundColor: "var(--input)", color: "var(--fg)", border: "1px solid var(--line-strong)" },
  ".cm-button": { backgroundImage: "none", backgroundColor: "var(--panel)", color: "var(--fg)", border: "1px solid var(--line-strong)" },
  ".cm-gutters": {
    backgroundColor: "var(--code-bg)",
    color: "var(--code-gutter)",
    borderRight: "none",
  },
  // translucent: the selection is drawn below the line
  ".cm-activeLine": { backgroundColor: "color-mix(in srgb, var(--code-line) 60%, transparent)" },
  ".cm-activeLineGutter": { backgroundColor: "var(--code-line)", color: "var(--code-gutter-active)" },
  "&.cm-focused": { outline: "2px solid var(--focus)" },
  ".cm-scroller": { lineHeight: "1.6", minHeight: "var(--editor-min, 12em)", maxHeight: "40em" },
});

// replaces basicSetup's default palette, made for a white background only;
// the classes' colours are in style.css, for the editor and highlight() alike
const style = HighlightStyle.define([
  { tag: t.comment, class: "tok-comment" },
  { tag: [t.meta, t.processingInstruction], class: "tok-meta" },
  { tag: [t.keyword, t.operatorKeyword, t.modifier], class: "tok-keyword" },
  { tag: [t.string, t.special(t.string), t.regexp, t.escape], class: "tok-string" },
  { tag: [t.number, t.bool, t.null, t.atom, t.literal], class: "tok-number" },
  { tag: t.attributeName, class: "tok-option" },
  { tag: [t.definition(t.variableName), t.special(t.variableName)], class: "tok-variable" },
  { tag: [t.standard(t.variableName), t.function(t.variableName), t.function(t.definition(t.variableName))], class: "tok-function" },
  { tag: [t.className, t.typeName], class: "tok-type" },
  { tag: [t.propertyName, t.labelName, t.tagName], class: "tok-property" },
  { tag: t.operator, class: "tok-operator" },
  { tag: t.invalid, class: "tok-invalid" },
]);

/// `text` as lines of [text, classes] pieces.
function pieces(text, lang) {
  const support = language(lang);
  const parser = (support.language || support).parser;
  const lines = [[]];
  if (!parser) return text.split("\n").map((line) => [[line, ""]]);
  highlightCode(
    text,
    parser.parse(text),
    style,
    (piece, classes) => lines[lines.length - 1].push([piece, classes]),
    () => lines.push([]),
  );
  return lines;
}

function fill(element, line) {
  element.replaceChildren(
    ...line.map(([piece, classes]) => {
      if (!classes) return document.createTextNode(piece);
      const span = document.createElement("span");
      span.className = classes;
      span.textContent = piece;
      return span;
    }),
  );
}

/// Colours an element's text in place.
function highlight(element, lang) {
  const lines = pieces(element.textContent, lang);
  fill(element, lines.flatMap((line, i) => (i ? [["\n", ""], ...line] : line)));
}

/// Colours a diff's `.diff-text` lines, each side parsed as a whole.
function highlightDiff(root, lang) {
  const rows = [...root.querySelectorAll(".diff-line")];
  for (const other of ["added", "removed"]) {
    const side = rows.filter((row) => !row.classList.contains(other)).map((row) => row.querySelector(".diff-text"));
    pieces(side.map((element) => element.textContent).join("\n"), lang).forEach((line, i) => side[i] && fill(side[i], line));
  }
}

function create(parent, doc, lang, readOnly, onChange, placeholder, label) {
  const languages = new Compartment();
  const editable = new Compartment();
  const view = new EditorView({
    parent,
    state: EditorState.create({
      doc: doc || "",
      extensions: [
        basicSetup,
        keymap.of([indentWithTab]),
        theme,
        syntaxHighlighting(style),
        placeholder ? placeholderText(placeholder) : [],
        label ? EditorView.contentAttributes.of({ "aria-label": label }) : [],
        languages.of(language(lang)),
        editable.of([EditorState.readOnly.of(!!readOnly), EditorView.editable.of(!readOnly)]),
        EditorView.updateListener.of((update) => {
          if (!update.docChanged) return;
          if (onChange) onChange(update.state.doc.toString());
          // a paste or an undo gives no native input event: dialogs watch it
          if (update.transactions.some((tr) => tr.annotation(Transaction.userEvent)))
            update.view.dom.dispatchEvent(new Event("input", { bubbles: true }));
        }),
      ],
    }),
  });
  return {
    getDoc: () => view.state.doc.toString(),
    setDoc: (text) => {
      if (text === view.state.doc.toString()) return;
      view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: text } });
    },
    setLanguage: (name) => view.dispatch({ effects: languages.reconfigure(language(name)) }),
    setReadOnly: (flag) =>
      view.dispatch({
        effects: editable.reconfigure([EditorState.readOnly.of(!!flag), EditorView.editable.of(!flag)]),
      }),
    destroy: () => view.destroy(),
  };
}

window.RegencyCodeEditor = { create, highlight, highlightDiff };
