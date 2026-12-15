import { screen, within } from "@testing-library/react";
import { beforeAll, beforeEach, describe, expect, it } from "vitest";
import { i18n } from "@/i18n";
import { renderWithProviders } from "@/test/render";
import { HexView } from "./HexView";
import { giveElementsHeight, t } from "./testing";

beforeAll(giveElementsHeight);
beforeEach(() => i18n.changeLanguage("en"));

describe("HexView", () => {
  it("HexView_renders_offsets_and_ascii", () => {
    const bytes = new Uint8Array([...new TextEncoder().encode("0123456789abcdefGHIJ"), 0x00, 0x7f, 0xff, 0x20]);
    renderWithProviders(<HexView bytes={bytes} />);
    const table = screen.getByRole("table", { name: t("redis.value.hex.table") });
    expect(within(table).getAllByRole("columnheader").map((h) => h.textContent)).toEqual([
      t("redis.value.hex.offset"),
      t("redis.value.hex.bytes"),
      t("redis.value.hex.ascii"),
    ]);
    const rows = within(table)
      .getAllByRole("row")
      .slice(1)
      .map((r) => within(r).getAllByRole("cell").map((c) => c.textContent));
    expect(rows).toEqual([
      ["00000000", "30 31 32 33 34 35 36 37 38 39 61 62 63 64 65 66", "0123456789abcdef"],
      // Bytes outside printable ASCII show as ".".
      ["00000010", "47 48 49 4a 00 7f ff 20", "GHIJ... "],
    ]);
  });

  it("renders only the rows in view of a large value", () => {
    renderWithProviders(<HexView bytes={new Uint8Array(1024 * 1024)} />);
    const table = screen.getByRole("table", { name: t("redis.value.hex.table") });
    const rows = within(table).getAllByRole("row");
    expect(rows.length).toBeGreaterThan(2);
    expect(rows.length).toBeLessThan(200);
    expect(table).toHaveAttribute("aria-rowcount", String(1024 * 1024 / 16 + 1));
  });

  it("says when the value is empty", () => {
    renderWithProviders(<HexView bytes={new Uint8Array()} />);
    expect(screen.getByText(t("redis.value.empty"))).toBeInTheDocument();
  });
});
