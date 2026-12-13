import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { mockIPC } from "@tauri-apps/api/mocks";
import { act, renderHook, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useTabs } from "@/app/tabsStore";
import type { EditorTab_Deserialize } from "@/ipc/bindings";
import { AUTOSAVE_MAX_WAIT_MS, AUTOSAVE_MS, EXIT_REQUESTED_EVENT, useAutosaveError, useAutosaveTabs } from "./useAutosaveTabs";

/** The handler the hook registers for the window's close request. */
let closeHandler: (() => Promise<void> | void) | null = null;

/** Backend event listeners the hook registers, by event name. */
const listeners: Record<string, (e: { payload: unknown }) => void> = {};

vi.mock("@tauri-apps/api/event", () => ({
  listen: (name: string, handler: (e: { payload: unknown }) => void) => {
    listeners[name] = handler;
    return Promise.resolve(() => {
      delete listeners[name];
    });
  },
}));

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
  saved_query_id: null,
  missing_database: null,
  missing_dismissed: false,
  kind: "sql",
};

/** A stored Mongo tab: not restored until Mongo editors exist. */
const storedMongo: EditorTab_Deserialize = {
  ...stored,
  id: "t2",
  position: 1,
  title: "orders",
  content: "{}",
  kind: "mongo_collection",
};

let saves: EditorTab_Deserialize[][];
/** Commands in call order. */
let order: string[];
let loadFails: boolean;

function wrapper({ children }: { children: ReactNode }) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
}

beforeEach(() => {
  saves = [];
  order = [];
  loadFails = false;
  closeHandler = null;
  useTabs.getState().restore(null, []);
  mockIPC((cmd, args) => {
    order.push(cmd);
    switch (cmd) {
      case "list_profiles":
        return { profiles: [], active: "p1", os_keychain_available: true };
      case "load_tabs":
        if (loadFails) throw { code: "profile.db", params: {}, detail: null };
        return [stored, storedMongo];
      case "exit_ready":
        return null;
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

    // Restored from the profile at start, without saving them back; only
    // the SQL tab (the stored Mongo tab waits for the Mongo editors).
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

    // Saved 3 s after the last change...
    edit("SELECT 2");
    await act(() => vi.advanceTimersByTimeAsync(AUTOSAVE_MS - 1));
    expect(saves).toHaveLength(0);
    await act(() => vi.advanceTimersByTimeAsync(1));
    expect(saves).toEqual([[{ ...stored, content: "SELECT 2", cursor: 8 }]]);

    // ...each edit restarts the wait, but never past 3 s after the first unsaved change.
    expect(AUTOSAVE_MAX_WAIT_MS).toBe(3000);
    edit("SELECT 3");
    await act(() => vi.advanceTimersByTimeAsync(2000));
    edit("SELECT 33");
    await act(() => vi.advanceTimersByTimeAsync(999));
    expect(saves).toHaveLength(1);
    await act(() => vi.advanceTimersByTimeAsync(1));
    expect(saves).toHaveLength(2);
    expect(saves[1]![0]!.content).toBe("SELECT 33");

    // Typing without a pause still saves every 3 s.
    for (let i = 0; i < 14; i++) {
      edit(`SELECT ${100 + i}`);
      await act(() => vi.advanceTimersByTimeAsync(500));
    }
    expect(saves.length - 2).toBeGreaterThanOrEqual(2);
    await act(() => vi.advanceTimersByTimeAsync(AUTOSAVE_MS));
    expect(saves.at(-1)![0]!.content).toBe("SELECT 113");
    const before = saves.length;

    // Closing the window saves at once, without waiting.
    edit("SELECT 42 -- tiếng Việt");
    await act(async () => {
      await closeHandler!();
    });
    expect(saves).toHaveLength(before + 1);
    expect(saves.at(-1)![0]!.content).toBe("SELECT 42 -- tiếng Việt");

    // Nothing left pending after the flush.
    await act(() => vi.advanceTimersByTimeAsync(AUTOSAVE_MS * 2));
    expect(saves).toHaveLength(before + 1);
  });

  it("quitting saves pending edits, then lets the app exit", async () => {
    renderHook(() => useAutosaveTabs(), { wrapper });
    await waitFor(() => expect(useTabs.getState().tabs).toHaveLength(1));
    await waitFor(() => expect(listeners[EXIT_REQUESTED_EVENT]).toBeDefined());
    act(() => useTabs.getState().update("t1", { content: "SELECT 'quit'" }));
    order = [];
    act(() => listeners[EXIT_REQUESTED_EVENT]!({ payload: null }));
    await waitFor(() => expect(order).toEqual(["save_tabs", "exit_ready"]));
    expect(saves.at(-1)![0]!.content).toBe("SELECT 'quit'");
  });

  it("a failed restore says so and saves nothing over the stored tabs", async () => {
    loadFails = true;
    renderHook(() => useAutosaveTabs(), { wrapper });
    await waitFor(() => expect(useAutosaveError.getState().phase).toBe("load"));
    act(() => {
      useTabs.getState().open({ kind: "sql", title: "Query 1", connId: "c1", content: "SELECT 1" });
    });
    await waitFor(() => expect(closeHandler).not.toBeNull());
    await act(async () => {
      await closeHandler!();
    });
    expect(saves).toHaveLength(0);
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
