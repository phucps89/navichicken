import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { renderHook } from "@testing-library/react";
import type { ReactNode } from "react";
import { describe, expect, it } from "vitest";
import { useSessions } from "@/features/connections/sessionStore";
import type { ObjectRef_Serialize } from "@/ipc/bindings";
import { explorerKeys } from "./queries";
import { useQuickItems } from "./QuickOpen";

describe("useQuickItems", () => {
  it("keeps each Postgres overload as its own item", () => {
    const client = new QueryClient();
    const overload = (signature: string): ObjectRef_Serialize => ({
      kind: "Function",
      database: "shop",
      schema: "public",
      name: "f",
      parent: null,
      signature,
    });
    client.setQueryData(explorerKeys.objects("c1", { database: "shop", schema: "public", kind: "Function" }), [
      overload("integer"),
      overload("text"),
    ]);
    useSessions.setState({ open: { c1: {} as never } });
    const wrapper = ({ children }: { children: ReactNode }) => <QueryClientProvider client={client}>{children}</QueryClientProvider>;
    const { result } = renderHook(() => useQuickItems(true), { wrapper });
    expect(result.current.map((i) => i.obj.signature).sort()).toEqual(["integer", "text"]);
    useSessions.setState({ open: {} });
  });
});
