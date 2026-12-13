import { mockIPC } from "@tauri-apps/api/mocks";
import { renderHook, waitFor } from "@testing-library/react";
import type { ReactNode } from "react";
import { I18nextProvider } from "react-i18next";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "@/i18n";
import type { Environment } from "@/ipc/bindings";
import { useWindowTitle } from "./useWindowTitle";

const t = i18n.getFixedT("en");
const NAME = t("app.name");
const PROD = t("app.title_prod", { name: NAME });

/** Every `set_title` call, in order, with whether it succeeded. */
let calls: { title: string; ok: boolean }[];
/** Titles whose next `set_title` fails. */
let failOnce: Set<string>;
/** Resolvers of `set_title` calls held back (when `hold` is set). */
let held: (() => void)[];
let hold: boolean;

function wrapper({ children }: { children: ReactNode }) {
  return <I18nextProvider i18n={i18n}>{children}</I18nextProvider>;
}

beforeEach(async () => {
  await i18n.changeLanguage("en");
  calls = [];
  failOnce = new Set();
  held = [];
  hold = false;
  vi.spyOn(console, "warn").mockImplementation(() => undefined);
  mockIPC((cmd, args) => {
    if (cmd !== "plugin:window|set_title") return null;
    const title = (args as { value: string }).value;
    if (failOnce.delete(title)) {
      calls.push({ title, ok: false });
      return Promise.reject(new Error("window gone"));
    }
    calls.push({ title, ok: true });
    return hold ? new Promise<null>((resolve) => held.push(() => resolve(null))) : null;
  });
});

describe("useWindowTitle", () => {
  it("a title that could not be set is set again on the next change to it", async () => {
    failOnce.add(PROD);
    const { rerender } = renderHook(({ env }: { env: Environment | null }) => useWindowTitle(env), {
      wrapper,
      initialProps: { env: "Prod" },
    });
    await waitFor(() => expect(calls).toEqual([{ title: PROD, ok: false }]));
    // The window still has the app name: nothing to set for a Dev tab.
    rerender({ env: "Dev" });
    rerender({ env: "Prod" });
    await waitFor(() => expect(calls).toHaveLength(2));
    expect(calls[1]).toEqual({ title: PROD, ok: true });
  });

  it("ends with the latest title when it changes while one is being set", async () => {
    hold = true;
    const { rerender } = renderHook(({ env }: { env: Environment | null }) => useWindowTitle(env), {
      wrapper,
      initialProps: { env: "Prod" },
    });
    await waitFor(() => expect(held).toHaveLength(1));
    // Back to a Dev tab before the Prod title was set.
    rerender({ env: "Dev" });
    hold = false;
    held[0]!();
    await waitFor(() => expect(calls.at(-1)).toEqual({ title: NAME, ok: true }));
    expect(calls.map((c) => c.title)).toEqual([PROD, NAME]);
  });
});
