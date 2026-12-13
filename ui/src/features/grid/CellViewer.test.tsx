import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, type MockInstance, vi } from "vitest";
import { i18n } from "@/i18n";
import type { CellInput } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { CellViewer, type ViewerTarget } from "./CellViewer";

const t = i18n.getFixedT("en");

const target: ViewerTarget = {
  key: "grid-1:0:created_at",
  column: "created_at",
  value: { t: "date_time", v: "2026-11-28T02:16:50" },
  editable: true,
  temporal: "datetime",
};

let saved: CellInput[];
let closed: number;
let consoleError: MockInstance<typeof console.error>;

function renderViewer() {
  return renderWithProviders(
    <CellViewer
      target={target}
      onSave={(v) => saved.push(v)}
      onClose={() => {
        closed += 1;
      }}
    />,
  );
}

const viewer = () => screen.getByRole("dialog", { name: t("grid.viewer.title", { column: "created_at" }) });
const picker = () => screen.findByRole("dialog", { name: t("temporal.pick") });
const pickButton = () => screen.getByRole("button", { name: t("temporal.pick") });

beforeEach(async () => {
  await i18n.changeLanguage("en");
  saved = [];
  closed = 0;
  consoleError = vi.spyOn(console, "error");
});

afterEach(() => {
  consoleError.mockRestore();
});

describe("CellViewer date/time picker", () => {
  it("opens the picker on screen, anchored to its button", async () => {
    const user = userEvent.setup();
    renderViewer();
    await user.click(pickButton());
    const content = await picker();
    // Radix keeps unanchored content off-screen (`translate(0, -200%)`) until
    // the trigger element is known: the trigger's ref must reach the <button>.
    const wrapper = content.closest("[data-radix-popper-content-wrapper]") as HTMLElement;
    await waitFor(() => expect(wrapper.style.transform).not.toContain("-200%"));
    expect(pickButton()).toHaveAttribute("aria-expanded", "true");
    const refWarnings = consoleError.mock.calls.filter((c) => String(c[0]).includes("cannot be given refs"));
    expect(refWarnings).toEqual([]);
  });

  it("reads the ISO value and writes back in the column's format", async () => {
    const user = userEvent.setup();
    renderViewer();
    await user.click(pickButton());
    await picker();
    expect(screen.getByRole("button", { name: /November 28th, 2026/ }).closest("td")).toHaveAttribute("aria-selected", "true");
    expect(screen.getByRole("textbox", { name: t("temporal.hour") })).toHaveValue("02");
    await user.click(screen.getByRole("button", { name: /November 3rd, 2026/ }));
    const minutes = screen.getByRole("textbox", { name: t("temporal.minute") });
    await user.clear(minutes);
    await user.type(minutes, "45");
    expect(minutes).toHaveFocus();
    await user.click(screen.getByRole("button", { name: t("temporal.use") }));
    await waitFor(() => expect(screen.queryByRole("dialog", { name: t("temporal.pick") })).toBeNull());
    expect(screen.getByRole("textbox", { name: t("grid.viewer.value") })).toHaveValue("2026-11-03 02:45:50");
    await user.click(screen.getByRole("button", { name: t("grid.viewer.apply") }));
    expect(saved).toEqual([{ t: "text", v: "2026-11-03 02:45:50" }]);
  });

  it("Escape closes only the picker; clicks inside it keep the viewer open", async () => {
    const user = userEvent.setup();
    renderViewer();
    await user.click(pickButton());
    await user.click(screen.getByRole("button", { name: /November 10th, 2026/ }));
    await user.click(screen.getByRole("textbox", { name: t("temporal.second") }));
    expect(viewer()).toBeInTheDocument();
    expect(await picker()).toBeInTheDocument();
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog", { name: t("temporal.pick") })).toBeNull());
    expect(viewer()).toBeInTheDocument();
    expect(closed).toBe(0);
    expect(screen.getByRole("textbox", { name: t("grid.viewer.value") })).toHaveValue("2026-11-28T02:16:50");
    // A second Escape is for the viewer.
    await user.keyboard("{Escape}");
    expect(closed).toBe(1);
  });

  it("the button toggles the picker closed again", async () => {
    const user = userEvent.setup();
    renderViewer();
    await user.click(pickButton());
    await picker();
    await user.click(pickButton());
    await waitFor(() => expect(screen.queryByRole("dialog", { name: t("temporal.pick") })).toBeNull());
    expect(viewer()).toBeInTheDocument();
  });

  it("a text value's field takes text as typed", async () => {
    renderWithProviders(
      <CellViewer target={{ ...target, temporal: null, value: { t: "text", v: "it's" } }} onSave={() => undefined} onClose={() => undefined} />,
    );
    const field = await screen.findByRole("textbox", { name: t("grid.viewer.value") });
    expect(field).toHaveAttribute("spellcheck", "false");
    expect(field).toHaveAttribute("autocorrect", "off");
    expect(field).toHaveAttribute("autocapitalize", "off");
    expect(field).toHaveAttribute("autocomplete", "off");
  });
});
