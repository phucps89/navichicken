import { mockIPC } from "@tauri-apps/api/mocks";
import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { i18n } from "@/i18n";
import type { DdlSettings } from "@/ipc/bindings";
import { useUiStore } from "@/stores/ui";
import { renderWithProviders } from "@/test/render";
import { SettingsDialog } from "./SettingsDialog";

const t = i18n.getFixedT("en");

let saved: DdlSettings[];

beforeEach(async () => {
  await i18n.changeLanguage("en");
  saved = [];
  useUiStore.setState({ settingsOpen: true });
  mockIPC((cmd, args) => {
    switch (cmd) {
      case "get_app_settings":
        return { language: "en", theme: "system" };
      case "list_profiles":
        return { active: "p1", profiles: [], os_keychain_available: true };
      case "get_ddl_settings":
        return { lock_timeout_secs: 5 };
      case "set_ddl_settings":
        saved.push((args as { settings: DdlSettings }).settings);
        return null;
      case "list_known_hosts":
        return [];
      default:
        return null;
    }
  });
});

describe("SettingsDialog", () => {
  it("SettingsDialog_saves_lock_timeout", async () => {
    const user = userEvent.setup();
    renderWithProviders(<SettingsDialog />);
    const field = await screen.findByRole("spinbutton", { name: t("settings.ddl_lock_timeout") });
    await waitFor(() => expect(field).toHaveValue(5));
    await user.clear(field);
    await user.type(field, "30");
    await user.tab();
    await waitFor(() => expect(saved).toEqual([{ lock_timeout_secs: 30 }]));
    // Out of range: not saved, the stored value comes back.
    await user.clear(field);
    await user.type(field, "601");
    await user.tab();
    expect(saved).toHaveLength(1);
    await waitFor(() => expect(field).toHaveValue(30));
  });
});
