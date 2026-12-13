import { CompletionContext, completionStatus, currentCompletions, startCompletion } from "@codemirror/autocomplete";
import { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { act, render, screen, waitFor } from "@testing-library/react";
import { I18nextProvider } from "react-i18next";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "@/i18n";
import type { DataSourceKind } from "@/ipc/bindings";
import { FilterBar } from "./FilterBar";
import { sqlIdent, whereCompletionSource } from "./WhereInput";

const t = i18n.getFixedT("en");
const COLUMNS = ["id", "created_at", "order", "Tên KH", "createdBy"];

function renderBar(kind: DataSourceKind = "MySql", disabled = false) {
  const onApply = vi.fn();
  render(
    <I18nextProvider i18n={i18n}>
      <FilterBar
        columns={COLUMNS.map((name) => ({ name, dbType: "VARCHAR" }))}
        disabled={disabled}
        disabledHint=""
        onApply={onApply}
        kind={kind}
      />
    </I18nextProvider>,
  );
  const field = screen.getByRole("textbox", { name: t("table_data.raw_where") });
  const view = EditorView.findFromDOM(field)!;
  return { onApply, view };
}

function key(view: EditorView, keyName: string) {
  act(() => {
    view.contentDOM.dispatchEvent(new KeyboardEvent("keydown", { key: keyName, bubbles: true, cancelable: true }));
  });
}

function type(view: EditorView, text: string) {
  act(() => view.dispatch(view.state.replaceSelection(text)));
}

beforeEach(async () => {
  await i18n.changeLanguage("en");
});

describe("sqlIdent", () => {
  it("leaves plain names bare and quotes reserved or odd ones per dialect", () => {
    expect(sqlIdent("created_at", "MySql")).toBe("created_at");
    expect(sqlIdent("order", "MySql")).toBe("`order`");
    expect(sqlIdent("key", "MySql")).toBe("`key`");
    expect(sqlIdent("Tên KH", "MySql")).toBe("`Tên KH`");
    expect(sqlIdent("createdBy", "MySql")).toBe("createdBy");
    expect(sqlIdent("a`b", "MySql")).toBe("`a``b`");
    // Postgres folds unquoted names to lower case: mixed case must be quoted.
    expect(sqlIdent("createdBy", "Postgres")).toBe('"createdBy"');
    expect(sqlIdent("user", "Postgres")).toBe('"user"');
    expect(sqlIdent("order", "Postgres")).toBe('"order"');
    expect(sqlIdent("id", "Postgres")).toBe("id");
    expect(sqlIdent("name", "Postgres")).toBe("name");
    expect(sqlIdent("2fa", "Postgres")).toBe('"2fa"');
  });
});

describe("whereCompletionSource", () => {
  const complete = (doc: string, kind: DataSourceKind, explicit = false) => {
    const state = EditorState.create({ doc });
    return whereCompletionSource(() => COLUMNS, () => kind)(new CompletionContext(state, doc.length, explicit));
  };

  it("offers the table's columns (quoted as needed) and the WHERE keywords", () => {
    const result = complete("cre", "Postgres")!;
    expect(result.from).toBe(0);
    const byLabel = new Map(result.options.map((o) => [o.label, o]));
    for (const c of COLUMNS) expect(byLabel.has(c)).toBe(true);
    expect(byLabel.get("createdBy")!.apply).toBe('"createdBy"');
    expect(byLabel.get("created_at")!.apply).toBe("created_at");
    for (const k of ["AND", "OR", "NOT", "IN", "LIKE", "IS NULL", "BETWEEN"]) expect(byLabel.has(k)).toBe(true);
  });

  it("stays quiet inside a string literal and before anything is typed", () => {
    expect(complete("name = 'cre", "MySql")).toBeNull();
    expect(complete("", "MySql")).toBeNull();
    expect(complete("", "MySql", true)).not.toBeNull();
  });
});

describe("WHERE field in the filter bar", () => {
  it("keeps the placeholder and is one line: pasted line breaks become spaces", () => {
    const { view } = renderBar();
    expect(view.dom.querySelector(".cm-placeholder")).toHaveTextContent(t("table_data.raw_where_placeholder"));
    type(view, "id = 1\nAND\r\norder > 2");
    expect(view.state.doc.lines).toBe(1);
    expect(view.state.doc.toString()).toBe("id = 1 AND order > 2");
  });

  it("Enter applies the filter and inserts no line break", () => {
    const { view, onApply } = renderBar();
    type(view, "created_at > '2026-01-01'");
    key(view, "Enter");
    expect(onApply).toHaveBeenCalledWith(expect.objectContaining({ rawWhere: "created_at > '2026-01-01'" }));
    expect(view.state.doc.toString()).toBe("created_at > '2026-01-01'");
  });

  it("Enter applies right after typing, while the completion is still being worked out", () => {
    const { view, onApply } = renderBar();
    // Typed (not pasted): CodeMirror starts looking for completions.
    act(() => view.dispatch({ ...view.state.replaceSelection("id = 1"), userEvent: "input.type" }));
    expect(completionStatus(view.state)).toBe("pending");
    key(view, "Enter");
    expect(onApply).toHaveBeenCalledWith(expect.objectContaining({ rawWhere: "id = 1" }));
    expect(view.state.doc.toString()).toBe("id = 1");
  });

  it("Enter does not apply while the bar is disabled (pending edits)", () => {
    const { view, onApply } = renderBar("MySql", true);
    type(view, "id = 1");
    key(view, "Enter");
    expect(onApply).not.toHaveBeenCalled();
  });

  it("the completion lists the columns; Enter accepts (quoted), Escape closes it before anything else", async () => {
    const { view, onApply } = renderBar("MySql");
    type(view, "ord");
    act(() => {
      startCompletion(view);
    });
    await waitFor(() => expect(completionStatus(view.state)).toBe("active"));
    expect(currentCompletions(view.state).map((c) => c.label)).toContain("order");
    // Right after opening, Enter is ignored (CodeMirror's interaction delay), never a line break.
    key(view, "Enter");
    expect(view.state.doc.toString()).toBe("ord");
    expect(onApply).not.toHaveBeenCalled();
    await act(() => new Promise((r) => setTimeout(r, 100)));
    key(view, "Enter");
    expect(view.state.doc.toString()).toBe("`order`");
    expect(onApply).not.toHaveBeenCalled();

    type(view, " > 1 AND cre");
    act(() => {
      startCompletion(view);
    });
    await waitFor(() => expect(completionStatus(view.state)).toBe("active"));
    key(view, "Escape");
    expect(completionStatus(view.state)).toBeNull();
    expect(onApply).not.toHaveBeenCalled();
    key(view, "Enter");
    expect(onApply).toHaveBeenCalledWith(expect.objectContaining({ rawWhere: "`order` > 1 AND cre" }));
  });
});
