import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { mockIPC } from "@tauri-apps/api/mocks";
import { act, renderHook } from "@testing-library/react";
import type { ReactNode } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { useSessions } from "@/features/connections/sessionStore";
import { completionQuery } from "@/features/sql-editor/completion";
import { explorerKeys } from "./queries";
import { MIN_OBJECT_NEEDLE, RESCAN_THROTTLE_MS, searchCache, useExplorerSearch } from "./search";

let client: QueryClient;
const wrapper = ({ children }: { children: ReactNode }) => <QueryClientProvider client={client}>{children}</QueryClientProvider>;

const tables = (n: number) => Array.from({ length: n }, (_, i) => ({ schema: null, name: `tbl_${i}`, columns: [] }));

beforeEach(() => {
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  useSessions.getState().reset();
  act(() => {
    useSessions.getState().opened({ conn_id: "c1", server: { product: "MySQL", version: "8.0" }, via_tunnel: false, warnings: [] });
  });
  mockIPC((cmd) => {
    if (cmd === "list_databases") return ["shop"];
    if (cmd === "completion_schema") return [];
    throw { code: "test.unknown_command", params: {}, detail: cmd };
  });
});

describe("explorer search", () => {
  it("objects are searched from two characters on", async () => {
    await client.prefetchQuery({ ...completionQuery("c1", "shop"), queryFn: () => tables(5) });
    expect(MIN_OBJECT_NEEDLE).toBe(2);
    const one = renderHook(() => useExplorerSearch("t"), { wrapper });
    expect(one.result.current.size).toBe(0);
    const two = renderHook(() => useExplorerSearch("tb"), { wrapper });
    expect(two.result.current.get("c1")?.databases[0]?.objects).toHaveLength(5);
  });

  it("a burst of cache updates is searched a bounded number of times; other queries are ignored", async () => {
    vi.useFakeTimers();
    try {
      const findAll = vi.spyOn(client.getQueryCache(), "findAll");
      const scans = () => findAll.mock.calls.filter((c) => (c[0]?.queryKey as unknown[] | undefined)?.[0] === "explorer").length;
      renderHook(() => useExplorerSearch("tb"), { wrapper });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(RESCAN_THROTTLE_MS * 2);
      });
      const before = scans();
      await act(async () => {
        for (let i = 0; i < 50; i++) client.setQueryData(["history", i], [i]);
        await vi.advanceTimersByTimeAsync(RESCAN_THROTTLE_MS * 2);
      });
      expect(scans()).toBe(before);
      await act(async () => {
        for (let i = 0; i < 50; i++) {
          client.setQueryData(explorerKeys.objects("c1", { database: "shop", schema: null, kind: "Table" }), [
            { kind: "Table", database: "shop", schema: null, name: `tbl_${i}`, parent: null, signature: null },
          ]);
        }
        await vi.advanceTimersByTimeAsync(RESCAN_THROTTLE_MS * 2);
      });
      expect(scans() - before).toBeGreaterThanOrEqual(1);
      expect(scans() - before).toBeLessThanOrEqual(2);
    } finally {
      vi.useRealTimers();
    }
  });

  it("flags a connection whose user databases exceed the cap", () => {
    const dbs = Array.from({ length: 25 }, (_, i) => `db_${i}`);
    client.setQueryData(explorerKeys.databases("c1"), [...dbs, "mysql"]);
    const hits = searchCache(client, new Set(["c1"]), "db_1");
    expect(hits.get("c1")?.capped).toBe(true);
    client.setQueryData(explorerKeys.databases("c1"), dbs.slice(0, 20));
    expect(searchCache(client, new Set(["c1"]), "db_1").get("c1")?.capped).toBe(false);
  });
});
