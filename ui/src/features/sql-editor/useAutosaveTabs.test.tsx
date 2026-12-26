import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { mockIPC } from "@tauri-apps/api/mocks";
import { act, renderHook, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useTabs } from "@/app/tabsStore";
import type { EditorTab_Deserialize } from "@/ipc/bindings";
import { defaultTabState, parseTabState, serializeTabState } from "@/features/mongo/mongoTabState";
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

/** A stored Mongo collection tab: its query bar state is its content. */
const storedMongo: EditorTab_Deserialize = {
  ...stored,
  id: "t2",
  position: 1,
  title: "orders",
  content: serializeTabState({ ...defaultTabState({ database: "shop", collection: "orders" }), filter: '{status: "paid"}' }),
  cursor: 0,
  kind: "mongo_collection",
};

/** A stored Mongo query tab, in aggregate mode. */
const storedQuery: EditorTab_Deserialize = {
  ...stored,
  id: "t3",
  position: 2,
  title: "Query 1 · orders",
  content: serializeTabState({
    ...defaultTabState({ database: "shop", collection: "orders" }),
    mode: "aggregate",
    pipeline: "[{$match: {}}]",
  }),
  cursor: 0,
  kind: "mongo_query",
};

/** What `load_tabs` returns (each test may change it). */
let loaded: EditorTab_Deserialize[];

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
  loaded = [stored, storedMongo];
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
        return loaded;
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

    // Restored from the profile at start, without saving them back.
    await waitFor(() => expect(useTabs.getState().tabs).toHaveLength(2));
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
    expect(saves).toEqual([[{ ...stored, content: "SELECT 2", cursor: 8 }, storedMongo]]);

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
    await waitFor(() => expect(useTabs.getState().tabs).toHaveLength(2));
    await waitFor(() => expect(listeners[EXIT_REQUESTED_EVENT]).toBeDefined());
    act(() => useTabs.getState().update("t1", { content: "SELECT 'quit'" }));
    order = [];
    act(() => listeners[EXIT_REQUESTED_EVENT]!({ payload: null }));
    await waitFor(() => expect(order).toEqual(["save_tabs", "exit_ready"]));
    expect(saves.at(-1)![0]!.content).toBe("SELECT 'quit'");
  });

  it("quitting and closing commit a field that saves on blur first", async () => {
    renderHook(() => useAutosaveTabs(), { wrapper });
    await waitFor(() => expect(useTabs.getState().tabs).toHaveLength(2));
    await waitFor(() => expect(closeHandler).not.toBeNull());
    await waitFor(() => expect(listeners[EXIT_REQUESTED_EVENT]).toBeDefined());
    const field = document.body.appendChild(document.createElement("input"));
    field.addEventListener("blur", () => useTabs.getState().update("t1", { content: field.value }));
    for (const [value, request] of [
      ["closed", () => void closeHandler!()],
      ["quit", () => listeners[EXIT_REQUESTED_EVENT]!({ payload: null })],
    ] as const) {
      field.focus();
      field.value = value;
      act(request);
      await waitFor(() => expect(saves.at(-1)?.[0]?.content).toBe(value));
    }
    field.remove();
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
    loaded = [stored];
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

  it("autosave_persists_and_restores_mongo_query_and_collection_tabs", async () => {
    /** A row this build cannot restore: a kind from a newer build. */
    const unknown = { ...stored, id: "t9", position: 3, title: "later", content: "x", kind: "redis_console" } as unknown as EditorTab_Deserialize;
    /** A collection row whose state is garbled (its collection is lost). */
    const garbled: EditorTab_Deserialize = { ...storedMongo, id: "t8", position: 4, content: "{not json" };
    loaded = [stored, storedMongo, storedQuery, unknown, garbled];
    const first = renderHook(() => useAutosaveTabs(), { wrapper });

    // Load: both Mongo kinds come back as real tabs, with their state; the
    // unusable rows are skipped and the others kept, in order.
    await waitFor(() => expect(useTabs.getState().tabs).toHaveLength(3));
    const [, collection, query] = useTabs.getState().tabs;
    expect(collection).toMatchObject({
      id: "t2",
      kind: "mongo_collection",
      title: "orders",
      connId: "c1",
      database: "shop",
      target: { database: "shop", collection: "orders" },
      mongoState: { mode: "find", filter: '{status: "paid"}' },
    });
    expect(query).toMatchObject({
      id: "t3",
      kind: "mongo_query",
      target: { database: "shop", collection: "orders" },
      mongoState: { mode: "aggregate", pipeline: "[{$match: {}}]" },
    });
    await waitFor(() => expect(closeHandler).not.toBeNull());
    // Nothing is saved back by the restore itself.
    expect(saves).toHaveLength(0);

    // Edit both Mongo tabs, then save.
    vi.useFakeTimers();
    act(() => {
      useTabs.getState().update("t2", { mongoState: { ...collection!.mongoState!, filter: "{total: {$gt: 10}}", skip: 500 } });
      useTabs.getState().update("t3", { mongoState: { ...query!.mongoState!, pipeline: "[{$count: 'n'}]" } });
    });
    await act(() => vi.advanceTimersByTimeAsync(AUTOSAVE_MS));
    expect(saves).toHaveLength(1);
    const saved = saves[0]!;
    // Every restored tab is saved back (the stored Mongo tabs are not lost).
    expect(saved.map((t) => [t.id, t.position, t.kind, t.database, t.connection_id])).toEqual([
      ["t1", 0, "sql", "shop", "c1"],
      ["t2", 1, "mongo_collection", "shop", "c1"],
      ["t3", 2, "mongo_query", "shop", "c1"],
    ]);
    const fallback = { database: "", collection: "" };
    expect(parseTabState(saved[1]!.content, fallback)).toMatchObject({
      target: { database: "shop", collection: "orders" },
      filter: "{total: {$gt: 10}}",
      skip: 500,
    });
    expect(parseTabState(saved[2]!.content, fallback)).toMatchObject({ mode: "aggregate", pipeline: "[{$count: 'n'}]" });

    // What was saved restores to the same tabs (the next start).
    vi.useRealTimers();
    loaded = saved;
    const before = useTabs.getState().tabs;
    first.unmount();
    const { unmount } = renderHook(() => useAutosaveTabs(), { wrapper });
    await waitFor(() => expect(useTabs.getState().tabs).toHaveLength(3));
    expect(useTabs.getState().tabs).toEqual(before);
    unmount();
  });
});
