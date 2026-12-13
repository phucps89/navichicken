import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { I18nextProvider } from "react-i18next";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "@/i18n";
import type { TemporalKind } from "./temporal";
import { TemporalInput } from "./TemporalInput";

const t = i18n.getFixedT("en");

/** Holds the text like a form would; `changes` records every onChange. */
let changes: string[];
function Field({ kind, initial, original }: { kind: TemporalKind; initial: string; original?: string }) {
  const [value, setValue] = useState(initial);
  return (
    <TemporalInput
      kind={kind}
      label="value"
      value={value}
      original={original}
      onChange={(v) => {
        changes.push(v);
        setValue(v);
      }}
    />
  );
}

function renderField(props: { kind: TemporalKind; initial: string; original?: string }) {
  return render(
    <I18nextProvider i18n={i18n}>
      <Field {...props} />
    </I18nextProvider>,
  );
}

const textbox = () => screen.getByRole("textbox", { name: "value" });
const openPicker = (user: ReturnType<typeof userEvent.setup>) => user.click(screen.getByRole("button", { name: t("temporal.pick") }));

beforeEach(async () => {
  await i18n.changeLanguage("en");
  changes = [];
});

afterEach(() => {
  vi.useRealTimers();
});

describe("TemporalInput", () => {
  it("picking a day writes the date text at once", async () => {
    const user = userEvent.setup();
    renderField({ kind: "date", initial: "2024-02-29" });
    await openPicker(user);
    await user.click(await screen.findByRole("button", { name: /February 15th, 2024/ }));
    expect(textbox()).toHaveValue("2024-02-15");
    await waitFor(() => expect(screen.queryByRole("button", { name: /February 15th/ })).toBeNull());
  });

  it("the picker is placed on screen next to its button (no dialog around it, as in the filter bar)", async () => {
    const user = userEvent.setup();
    renderField({ kind: "datetime", initial: "2026-11-28T02:16:50.5+07:00" });
    await openPicker(user);
    const content = await screen.findByRole("dialog", { name: t("temporal.pick") });
    const wrapper = content.closest("[data-radix-popper-content-wrapper]") as HTMLElement;
    // Unanchored Radix content stays at translate(0, -200%), above the window.
    await waitFor(() => expect(wrapper.style.transform).not.toContain("-200%"));
    expect(screen.getByRole("button", { name: /November 28th, 2026/ }).closest("td")).toHaveAttribute("aria-selected", "true");
    await user.click(screen.getByRole("button", { name: t("temporal.use") }));
    expect(textbox()).toHaveValue("2026-11-28 02:16:50.5");
  });

  it("date and time: day, time fields and Use; the fraction is kept", async () => {
    const user = userEvent.setup();
    renderField({ kind: "datetime", initial: "2024-02-29 13:14:15.123456" });
    await openPicker(user);
    await user.click(await screen.findByRole("button", { name: /February 3rd, 2024/ }));
    const hours = screen.getByRole("textbox", { name: t("temporal.hour") });
    await user.clear(hours);
    await user.type(hours, "08");
    expect(screen.getByRole("textbox", { name: t("temporal.fraction") })).toHaveValue("123456");
    await user.click(screen.getByRole("button", { name: t("temporal.use") }));
    expect(textbox()).toHaveValue("2024-02-03 08:14:15.123456");
  });

  it("Escape closes the picker without changing the value", async () => {
    const user = userEvent.setup();
    renderField({ kind: "datetime", initial: "2024-02-29 13:14:15" });
    await openPicker(user);
    await user.click(await screen.findByRole("button", { name: /February 3rd, 2024/ }));
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("button", { name: t("temporal.use") })).toBeNull());
    expect(textbox()).toHaveValue("2024-02-29 13:14:15");
    expect(changes).toEqual([]);
  });

  it("the value can still be typed; an empty field stays empty", async () => {
    const user = userEvent.setup();
    renderField({ kind: "time", initial: "" });
    await user.type(textbox(), "23:59:58");
    expect(textbox()).toHaveValue("23:59:58");
    expect(changes.at(-1)).toBe("23:59:58");
    await user.clear(textbox());
    expect(changes.at(-1)).toBe("");
  });

  it("Today / Now, and the original's offset for timestamptz", async () => {
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(new Date(2026, 11, 13, 10, 20, 30));
    const user = userEvent.setup();
    renderField({ kind: "date", initial: "" });
    await openPicker(user);
    await user.click(await screen.findByRole("button", { name: t("temporal.today") }));
    expect(textbox()).toHaveValue("2026-12-13");

    changes = [];
    const { unmount } = renderField({ kind: "timestamptz", initial: "", original: "2024-01-02T03:04:05+05:30" });
    const pickers = screen.getAllByRole("button", { name: t("temporal.pick") });
    await user.click(pickers.at(-1)!);
    await user.click(await screen.findByRole("button", { name: t("temporal.now") }));
    await user.click(screen.getByRole("button", { name: t("temporal.use") }));
    expect(changes).toEqual(["2026-12-13 10:20:30+05:30"]);
    unmount();
  });

  it("Vietnamese: localized names and weeks from Monday", async () => {
    await act(() => i18n.changeLanguage("vi"));
    const user = userEvent.setup();
    renderField({ kind: "date", initial: "2024-02-29" });
    await user.click(screen.getByRole("button", { name: i18n.getFixedT("vi")("temporal.pick") }));
    const grid = await screen.findByRole("grid");
    expect(grid).toHaveAttribute("aria-label", "Tháng Hai 2024");
    // The weekday row is hidden from assistive tech (each day button names its weekday).
    const headers = within(grid).getAllByRole("columnheader", { hidden: true });
    expect(headers[0]).toHaveAttribute("aria-label", "Thứ Hai");
    expect(headers[6]).toHaveAttribute("aria-label", "Chủ Nhật");
  });
});
