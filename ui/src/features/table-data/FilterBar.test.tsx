import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { I18nextProvider } from "react-i18next";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "@/i18n";
import { FilterBar } from "./FilterBar";

const t = i18n.getFixedT("en");

beforeEach(async () => {
  await i18n.changeLanguage("en");
});

/** Code-like text is never rewritten by spell checking, autocorrection, autofill or capitalisation. */
function expectCodeInput(el: Element) {
  expect(el).toHaveAttribute("spellcheck", "false");
  expect(el).toHaveAttribute("autocomplete", "off");
  expect(el).toHaveAttribute("autocorrect", "off");
  expect(el).toHaveAttribute("autocapitalize", "off");
}

describe("FilterBar", () => {
  it("a date column gets the date picker for single values, a comma list for IN; typing still works", async () => {
    const user = userEvent.setup();
    const onApply = vi.fn();
    render(
      <I18nextProvider i18n={i18n}>
        <FilterBar
          columns={[
            { name: "name", dbType: "VARCHAR" },
            { name: "born", dbType: "date" },
          ]}
          disabled={false}
          disabledHint=""
          onApply={onApply}
        />
      </I18nextProvider>,
    );
    await user.click(screen.getByRole("button", { name: t("table_data.add_filter") }));
    // A text column: plain input, no picker.
    expect(screen.queryByRole("button", { name: t("temporal.pick") })).toBeNull();

    await user.selectOptions(screen.getByRole("combobox", { name: t("table_data.filter_column") }), "born");
    await user.selectOptions(screen.getByRole("combobox", { name: t("table_data.filter_op") }), "Ge");
    await user.click(screen.getByRole("button", { name: t("temporal.pick") }));
    await user.click(await screen.findByRole("button", { name: t("temporal.today") }));
    const value = screen.getByRole("textbox", { name: t("table_data.filter_value") });
    expect((value as HTMLInputElement).value).toMatch(/^\d{4}-\d{2}-\d{2}$/);
    await user.clear(value);
    await user.type(value, "2000-01-31");
    await user.click(screen.getByRole("button", { name: t("table_data.apply_filters") }));
    expect(onApply).toHaveBeenLastCalledWith(
      expect.objectContaining({
        filters: [{ column: "born", op: "Ge", value: { t: "text", v: "2000-01-31" }, values: [] }],
      }),
    );

    // IN keeps the comma list.
    await user.selectOptions(screen.getByRole("combobox", { name: t("table_data.filter_op") }), "In");
    expect(screen.queryByRole("button", { name: t("temporal.pick") })).toBeNull();
    expect(screen.getByRole("textbox", { name: t("table_data.filter_values") })).toBeInTheDocument();
  });

  it("the WHERE and value fields take code as typed (no autocorrect, spell check or capitalisation)", async () => {
    const user = userEvent.setup();
    render(
      <I18nextProvider i18n={i18n}>
        <FilterBar columns={[{ name: "name", dbType: "VARCHAR" }]} disabled={false} disabledHint="" onApply={vi.fn()} />
      </I18nextProvider>,
    );
    expectCodeInput(screen.getByRole("textbox", { name: t("table_data.raw_where") }));
    await user.click(screen.getByRole("button", { name: t("table_data.add_filter") }));
    expectCodeInput(screen.getByRole("textbox", { name: t("table_data.filter_value") }));
  });
});
