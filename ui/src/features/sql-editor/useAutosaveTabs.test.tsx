import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { mockIPC } from "@tauri-apps/api/mocks";
import { act, renderHook, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useTabs } from "@/app/tabsStore";
import type { EditorTab_Deserialize } from "@/ipc/bindings";
import { AUTOSAVE_MS, useAutosaveTabs } from "./useAutosaveTabs";

/** The handler the hook registers for the window's close request. */
let closeHandler: (() => Promise<void> | void) | null = null;

vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({
    onCloseRequested: (handler: () => Promise<void>) => {
      closeHandler = handler;
      return Promise.resolve(() => {
        closeHandler = null;
      });
    },
  }),
}));

const stored: EditorTab_Deserialize = {
  id: "t1",
  position: 0,
  title: "Query 1",
  connection_id: "c1",
  database: "shop",
  content: "SELECT 1",
  cursor: 8,
};

let saves: EditorTab_Deserialize[][];

function wrapper({ children }: { children: ReactNode }) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
}

beforeEach(() => {
  saves = [];
  closeHandler = null;
  useTabs.getState().restore(null, []);
  mockIPC((cmd, args) => {
    switch (cmd) {
      case "list_profiles":
        return { profiles: [], active: "p1", os_keychain_available: true };
      case "load_tabs":
        return [stored];
      case "save_tabs":
        saves.push((args as { tabs: EditorTab_Deserialize[] }).tabs);
        return null;
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
});

afterEach(() => {
  vi.useRealTimers();
});

describe("useAutosaveTabs", () => {
  it("autosave_debounces_3s_and_flushes_on_close", async () => {
    renderHook(() => useAutosaveTabs(), { wrapper });

    // Restored from the profile at start, without saving them back.
    await waitFor(() => expect(useTabs.getState().tabs).toHaveLength(1));
    expect(useTabs.getState()).toMatchObject({ profileId: "p1", activeId: "t1" });
    expect(useTabs.getState().tabs[0]).toMatchObject({
      id: "t1",
      kind: "sql",
      connId: "c1",
      database: "shop",
      content: "SELECT 1",
      cursor: 8,
    });
    await waitFor(() => expect(closeHandler).not.toBeNull());

    vi.useFakeTimers();
    const edit = (content: string) => act(() => useTabs.getState().update("t1", { content, cursor: content.length }));

    edit("SELECT 2");
    await act(() => vi.advanceTimersByTimeAsync(AUTOSAVE_MS - 1));
    expect(saves).toHaveLength(0);
    // Each edit restarts the wait.
    edit("SELECT 3");
    await act(() => vi.advanceTimersByTimeAsync(AUTOSAVE_MS - 1));
    expect(saves).toHaveLength(0);
    await act(() => vi.advanceTimersByTimeAsync(1));
    expect(saves).toEqual([[{ ...stored, content: "SELECT 3", cursor: 8 }]]);

    // Closing the window saves at once, without waiting.
    edit("SELECT 42 -- tiếng Việt");
    await act(async () => {
      await closeHandler!();
    });
    expect(saves).toHaveLength(2);
    expect(saves[1]![0]!.content).toBe("SELECT 42 -- tiếng Việt");

    // Nothing left pending after the flush.
    await act(() => vi.advanceTimersByTimeAsync(AUTOSAVE_MS * 2));
    expect(saves).toHaveLength(2);
  });

  it("saves only editor tabs, in order", async () => {
    renderHook(() => useAutosaveTabs(), { wrapper });
    await waitFor(() => expect(useTabs.getState().tabs).toHaveLength(1));
    await waitFor(() => expect(closeHandler).not.toBeNull());
    act(() => {
      useTabs.getState().open({ kind: "ddl", title: "users", connId: "c1" });
      useTabs.getState().open({ kind: "sql", title: "Query 2", connId: "c2", content: "" });
    });
    await act(async () => {
      await closeHandler!();
    });
    expect(saves.at(-1)!.map((t) => [t.title, t.position, t.connection_id])).toEqual([
      ["Query 1", 0, "c1"],
      ["Query 2", 1, "c2"],
    ]);
  });
});
