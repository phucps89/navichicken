/**
 * Props for text fields holding code-like text (SQL, filter values, cell
 * values, hosts, user names, URIs): no spell checking, autofill,
 * autocorrection or auto-capitalisation rewriting what is typed. (macOS
 * smart quotes and dashes are turned off for the whole app at start-up.)
 */
export const codeInputProps = {
  spellCheck: false,
  autoComplete: "off",
  autoCorrect: "off",
  autoCapitalize: "off",
} as const;

/** The same for CodeMirror's editable element (`EditorView.contentAttributes`). */
export const codeContentAttributes = {
  spellcheck: "false",
  autocorrect: "off",
  autocapitalize: "off",
  autocomplete: "off",
} as const;
