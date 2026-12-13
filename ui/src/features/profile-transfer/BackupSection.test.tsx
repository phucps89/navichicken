import { mockIPC } from "@tauri-apps/api/mocks";
import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { i18n } from "@/i18n";
import { renderWithProviders } from "@/test/render";
import { BackupSection } from "./BackupSection";

const t = i18n.getFixedT("en");

function install(active: string | null) {
  mockIPC((cmd) => {
    switch (cmd) {
      case "list_profiles":
        return { profiles: [], active, os_keychain_available: true };
      case "list_connections":
        return [];
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
}

beforeEach(async () => {
  await i18n.changeLanguage("en");
});

describe("BackupSection", () => {
  it("reminds to export regularly and opens the export dialog", async () => {
    install("p1");
    const user = userEvent.setup();
    renderWithProviders(<BackupSection />);
    expect(await screen.findByText(t("transfer.backup.description"))).toBeInTheDocument();
    const exportButton = screen.getByRole("button", { name: t("transfer.backup.export") });
    await waitFor(() => expect(exportButton).toBeEnabled());
    await user.click(exportButton);
    expect(await screen.findByRole("dialog", { name: t("transfer.export.title") })).toBeInTheDocument();
  });

  it("without an open profile only import is possible", async () => {
    install(null);
    renderWithProviders(<BackupSection />);
    expect(await screen.findByText(t("transfer.backup.no_profile"))).toBeInTheDocument();
    expect(screen.getByRole("button", { name: t("transfer.backup.export") })).toBeDisabled();
    expect(screen.getByRole("button", { name: t("transfer.backup.import") })).toBeEnabled();
  });
});
