// The code editor of the regency web client (D64: runbook scripts and YAML).
// Exposed as window.RegencyCodeEditor; the Rust side binds to it (code.rs).
import { basicSetup } from "codemirror";
import { EditorView, keymap } from "@codemirror/view";
import { EditorState, Compartment } from "@codemirror/state";
import { indentWithTab } from "@codemirror/commands";
import { StreamLanguage } from "@codemirror/language";
import { shell } from "@codemirror/legacy-modes/mode/shell";
import { powerShell } from "@codemirror/legacy-modes/mode/powershell";
import { python } from "@codemirror/lang-python";
import { yaml } from "@codemirror/lang-yaml";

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
    default:
      return []; // cmd and anything else: plain text
  }
}

// colours from the page's CSS variables, so both themes follow
const theme = EditorView.theme({
  "&": {
    color: "var(--fg)",
    backgroundColor: "var(--input, var(--panel))",
    border: "1px solid var(--line)",
    borderRadius: "6px",
    fontSize: "13px",
  },
  ".cm-content": { fontFamily: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace", caretColor: "var(--fg)" },
  ".cm-gutters": {
    backgroundColor: "var(--panel)",
    color: "var(--muted)",
    borderRight: "1px solid var(--line)",
  },
  ".cm-activeLine, .cm-activeLineGutter": { backgroundColor: "color-mix(in srgb, var(--accent) 8%, transparent)" },
  "&.cm-focused": { outline: "2px solid var(--focus)" },
  ".cm-scroller": { minHeight: "12em", maxHeight: "40em" },
});

function create(parent, doc, lang, readOnly, onChange) {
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
        languages.of(language(lang)),
        editable.of([EditorState.readOnly.of(!!readOnly), EditorView.editable.of(!readOnly)]),
        EditorView.updateListener.of((update) => {
          if (update.docChanged && onChange) onChange(update.state.doc.toString());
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

window.RegencyCodeEditor = { create };
