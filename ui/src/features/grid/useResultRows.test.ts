import { mockIPC } from "@tauri-apps/api/mocks";
import { act, renderHook, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it } from "vitest";
import type { IpcValue } from "@/ipc/bindings";
import { BLOCK_ROWS, useResultRows } from "./useResultRows";

let pages: { offset: number; limit: number }[];
/** What `fetch_page` answers: rows tagged with the current order. */
let order: string;

const rowsAt = (offset: number, limit: number): IpcValue[][] =>
  Array.from({ length: limit }, (_, i) => [{ t: "text", v: `${order} ${offset + i}` }]);

beforeEach(() => {
  pages = [];
  order = "asc";
  mockIPC((cmd, args) => {
    const a = args as Record<string, number>;
    if (cmd !== "fetch_page") throw { code: "test.unknown_command", params: {}, detail: cmd };
    pages.push({ offset: a.offset!, limit: a.limit! });
    return rowsAt(a.offset!, a.limit!);
  });
});

describe("useResultRows", () => {
  it("loads the blocks the grid scrolls to, once", async () => {
    const { result } = renderHook(() => useResultRows("r1", 5000, rowsAt(0, BLOCK_ROWS)));
    act(() => result.current.requestRows(3000, 3030));
    await waitFor(() => expect(result.current.row(3010)).toEqual([{ t: "text", v: "asc 3010" }]));
    act(() => result.current.requestRows(3005, 3035));
    expect(pages).toEqual([{ offset: 3000, limit: BLOCK_ROWS }]);
  });

  it("after a reset (sort) reloads the rows the grid shows, in the new order", async () => {
    const { result } = renderHook(() => useResultRows("r1", 5000, rowsAt(0, BLOCK_ROWS)));
    // Scrolled to row 3,000.
    act(() => result.current.requestRows(2990, 3030));
    await waitFor(() => expect(result.current.row(3010)).toBeDefined());
    pages = [];

    // Sorted: the grid does not scroll, so it asks for nothing; the shown rows still load.
    order = "desc";
    act(() => result.current.reset(rowsAt(0, BLOCK_ROWS)));
    await waitFor(() => expect(result.current.row(3010)).toEqual([{ t: "text", v: "desc 3010" }]));
    expect(result.current.row(2995)).toEqual([{ t: "text", v: "desc 2995" }]);
    expect(pages).toEqual([
      { offset: 2500, limit: BLOCK_ROWS },
      { offset: 3000, limit: BLOCK_ROWS },
    ]);
    expect(result.current.row(0)).toEqual([{ t: "text", v: "desc 0" }]);
  });
});
