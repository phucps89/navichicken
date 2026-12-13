import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { openFileDialog, saveFileDialog } from "./fileDialog";

let calls: string[];

beforeEach(() => {
  calls = [];
  mockIPC((cmd) => {
    calls.push(cmd);
    return cmd === "plugin:dialog|open" ? ["/a", "/b"] : "/from/native.ncprofile";
  });
});

afterEach(() => {
  vi.unstubAllEnvs();
  delete window.__NC_E2E_DIALOG_PATH__;
});

describe("file dialogs", () => {
  it("ignore a queued path outside E2E builds", async () => {
    vi.stubEnv("VITE_E2E", "");
    window.__NC_E2E_DIALOG_PATH__ = "/queued.ncprofile";
    expect(await saveFileDialog({})).toBe("/from/native.ncprofile");
    expect(calls).toEqual(["plugin:dialog|save"]);
    // Several paths (never asked for) count as no choice.
    expect(await openFileDialog({})).toBeNull();
  });

  it("return the queued path once in E2E builds, then the native dialog again", async () => {
    vi.stubEnv("VITE_E2E", "1");
    window.__NC_E2E_DIALOG_PATH__ = "/queued.ncprofile";
    expect(await openFileDialog({})).toBe("/queued.ncprofile");
    expect(calls).toEqual([]);
    expect(window.__NC_E2E_DIALOG_PATH__).toBeUndefined();
    window.__NC_E2E_DIALOG_PATH__ = null;
    expect(await saveFileDialog({})).toBeNull();
    expect(await saveFileDialog({})).toBe("/from/native.ncprofile");
    expect(calls).toEqual(["plugin:dialog|save"]);
  });
});
