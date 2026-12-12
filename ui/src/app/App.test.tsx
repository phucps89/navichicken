import { QueryClient } from "@tanstack/react-query";
import { mockIPC } from "@tauri-apps/api/mocks";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { i18n } from "@/i18n";
import { useUiStore } from "@/stores/ui";
import type { AppInfo, AppSettings_Serialize } from "@/ipc/bindings";
import { App } from "./App";

const info: AppInfo = {
  version: "0.1.0",
  os: "macos",
  drivers: [
    { kind: "MySql", display_name: "MySQL", default_port: 3306, capabilities: ["query"] },
    { kind: "Postgres", display_name: "PostgreSQL", default_port: 5432, capabilities: ["query"] },
  ],
};

let settings: AppSettings_Serialize;
let calls: { cmd: string; args: unknown }[];

function installIpc() {
  mockIPC((cmd, args) => {
    calls.push({ cmd, args });
    switch (cmd) {
      case "get_app_info":
        return info;
      case "get_app_settings":
        return settings;
      case "set_app_settings": {
        const a = args as { language: string | null; theme: AppSettings_Serialize["theme"] };
        settings = { ...settings, language: a.language, theme: a.theme };
        return settings;
      }
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
}

const vi = i18n.getFixedT("vi");
const en = i18n.getFixedT("en");

function renderApp() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(<App queryClient={client} />);
}

beforeEach(async () => {
  settings = { language: "vi", theme: "system", last_profile: null, profiles: [] };
  calls = [];
  useUiStore.setState({ settingsOpen: false });
  await i18n.changeLanguage("en");
  installIpc();
});

describe("App shell", () => {
  it("app_shell_renders_tree_tabs_and_status_bar", async () => {
    renderApp();
    // The saved language (vi) wins over the default.
    expect(await screen.findByRole("button", { name: vi("toolbar.new_query") })).toBeInTheDocument();
    expect(screen.getByRole("navigation", { name: vi("tree.title") })).toBeInTheDocument();
    expect(screen.getByRole("main", { name: vi("tabs.title") })).toBeInTheDocument();
    const status = screen.getByRole("contentinfo");
    expect(within(status).getByText(vi("status.not_connected"))).toBeInTheDocument();
    expect(await within(status).findByText(/0\.1\.0/)).toBeInTheDocument();
    expect(within(status).getByText(vi("language.vi"))).toBeInTheDocument();
  });

  it("switching_language_in_settings_updates_ui_immediately", async () => {
    const user = userEvent.setup();
    renderApp();
    await user.click(await screen.findByRole("button", { name: vi("toolbar.settings") }));
    const dialog = await screen.findByRole("dialog");
    await user.click(within(dialog).getByRole("button", { name: vi("language.en") }));

    // The open dialog and the shell behind it (aria-hidden while modal) switch at once.
    await waitFor(() => expect(within(dialog).getByText(en("settings.title"))).toBeInTheDocument());
    expect(screen.getByRole("button", { name: en("toolbar.new_query"), hidden: true })).toBeInTheDocument();
    expect(within(dialog).getByRole("button", { name: en("language.en") })).toHaveAttribute("aria-pressed", "true");
    expect(calls).toContainEqual({ cmd: "set_app_settings", args: { language: "en", theme: "system" } });
    expect(i18n.language).toBe("en");
    expect(document.documentElement.lang).toBe("en");
  });

  it("a failed settings save shows the translated error", async () => {
    const user = userEvent.setup();
    renderApp();
    await user.click(await screen.findByRole("button", { name: vi("toolbar.settings") }));
    const dialog = await screen.findByRole("dialog");
    mockIPC((cmd) => {
      if (cmd === "set_app_settings") throw { code: "profile.io", params: {}, detail: "disk full" };
      return cmd === "get_app_info" ? info : settings;
    });
    await user.click(within(dialog).getByRole("button", { name: vi("theme.dark") }));
    const alert = await within(dialog).findByRole("alert");
    expect(alert).toHaveTextContent(vi("errors.profile.io"));
    expect(alert).toHaveTextContent("disk full");
  });
});
