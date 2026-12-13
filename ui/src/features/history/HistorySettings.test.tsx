import { mockIPC } from "@tauri-apps/api/mocks";
import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { i18n } from "@/i18n";
import { renderWithProviders } from "@/test/render";
import { HistorySettings } from "./HistorySettings";

const t = i18n.getFixedT("en");
let enabled: boolean;
let sets: boolean[];

beforeEach(async () => {
  await i18n.changeLanguage("en");
  enabled = true;
  sets = [];
  mockIPC((cmd, args) => {
    switch (cmd) {
      case "list_profiles":
        return { profiles: [], active: "p1", os_keychain_available: true };
      case "get_history_enabled":
        return enabled;
      case "set_history_enabled":
        enabled = (args as { enabled: boolean }).enabled;
        sets.push(enabled);
        return null;
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
});

describe("HistorySettings", () => {
  it("toggle calls set_history_enabled and shows the new value", async () => {
    const user = userEvent.setup();
    renderWithProviders(<HistorySettings />);
    const box = await screen.findByRole("checkbox", { name: t("history.settings.enabled") });
    await waitFor(() => expect(box).toBeEnabled());
    expect(box).toBeChecked();
    await user.click(box);
    await waitFor(() => expect(sets).toEqual([false]));
    await waitFor(() => expect(box).not.toBeChecked());
    await user.click(box);
    await waitFor(() => expect(sets).toEqual([false, true]));
    await waitFor(() => expect(box).toBeChecked());
  });
});
