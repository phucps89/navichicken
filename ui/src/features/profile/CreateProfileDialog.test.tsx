import { mockIPC } from "@tauri-apps/api/mocks";
import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi as vitest } from "vitest";
import { i18n } from "@/i18n";
import type { ProfileMeta } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { CreateProfileDialog } from "./CreateProfileDialog";

const t = i18n.getFixedT("en");
const meta: ProfileMeta = { id: "p1", name: "Work", protection: "passphrase", created_at: "2026-12-12T00:00:00Z" };
let calls: { cmd: string; args: Record<string, unknown> }[];

function install(osKeychain: boolean) {
  mockIPC((cmd, args) => {
    calls.push({ cmd, args: args as Record<string, unknown> });
    switch (cmd) {
      case "list_profiles":
        return { profiles: [], active: null, os_keychain_available: osKeychain };
      case "create_profile":
        return meta;
      case "open_profile":
        return meta;
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
}

beforeEach(async () => {
  await i18n.changeLanguage("en");
  calls = [];
});

describe("CreateProfileDialog", () => {
  it("create_profile_forces_passphrase_when_keychain_unavailable", async () => {
    install(false);
    const user = userEvent.setup();
    const onOpenChange = vitest.fn();
    renderWithProviders(<CreateProfileDialog open onOpenChange={onOpenChange} />);

    const os = await screen.findByRole("radio", { name: t("profile.create.protection_os") });
    await waitFor(() => expect(os).toBeDisabled());
    expect(screen.getByRole("radio", { name: t("profile.create.protection_passphrase") })).toBeChecked();
    expect(screen.getByText(t("profile.create.keychain_unavailable"))).toBeInTheDocument();

    await user.type(screen.getByLabelText(t("profile.create.name")), "Work");
    await user.type(screen.getByLabelText(t("profile.create.passphrase")), "correct horse");
    await user.type(screen.getByLabelText(t("profile.create.passphrase_confirm")), "correct horse");
    await user.click(screen.getByRole("button", { name: t("profile.create.submit") }));

    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
    expect(calls).toContainEqual({
      cmd: "create_profile",
      args: { name: "Work", protection: { kind: "passphrase", passphrase: "correct horse" } },
    });
    // The new profile is opened right away with the same passphrase.
    expect(calls).toContainEqual({ cmd: "open_profile", args: { id: "p1", passphrase: "correct horse" } });
  });

  it("defaults to the OS keychain when it is available", async () => {
    install(true);
    const user = userEvent.setup();
    renderWithProviders(<CreateProfileDialog open onOpenChange={vitest.fn()} />);
    const os = await screen.findByRole("radio", { name: t("profile.create.protection_os") });
    await waitFor(() => expect(os).toBeChecked());
    expect(os).toBeEnabled();
    expect(screen.queryByLabelText(t("profile.create.passphrase"))).not.toBeInTheDocument();
    expect(screen.queryByText(t("profile.create.keychain_unavailable"))).not.toBeInTheDocument();

    await user.type(screen.getByLabelText(t("profile.create.name")), "Home");
    await user.click(screen.getByRole("button", { name: t("profile.create.submit") }));
    await waitFor(() =>
      expect(calls).toContainEqual({ cmd: "create_profile", args: { name: "Home", protection: { kind: "os" } } }),
    );
  });

  it("a retry after a failed open opens the profile already created instead of creating another", async () => {
    let openFails = true;
    mockIPC((cmd, args) => {
      calls.push({ cmd, args: args as Record<string, unknown> });
      switch (cmd) {
        case "list_profiles":
          return { profiles: [], active: null, os_keychain_available: true };
        case "create_profile":
          return meta;
        case "open_profile":
          if (openFails) {
            openFails = false;
            throw { code: "profile.io", params: {}, detail: "busy" };
          }
          return meta;
        default:
          throw { code: "test.unknown_command", params: {}, detail: cmd };
      }
    });
    const user = userEvent.setup();
    const onOpenChange = vitest.fn();
    renderWithProviders(<CreateProfileDialog open onOpenChange={onOpenChange} />);
    await waitFor(() => expect(screen.getByRole("radio", { name: t("profile.create.protection_os") })).toBeChecked());
    await user.type(screen.getByLabelText(t("profile.create.name")), "Work");
    await user.click(screen.getByRole("button", { name: t("profile.create.submit") }));
    expect(await screen.findByRole("alert")).toHaveTextContent(t("errors.profile.io"));

    await user.click(screen.getByRole("button", { name: t("profile.create.submit") }));
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
    expect(calls.filter((c) => c.cmd === "create_profile")).toHaveLength(1);
    expect(calls.filter((c) => c.cmd === "open_profile")).toEqual([
      { cmd: "open_profile", args: { id: "p1", passphrase: null } },
      { cmd: "open_profile", args: { id: "p1", passphrase: null } },
    ]);
  });

  it("refuses mismatched passphrases without calling the backend", async () => {
    install(false);
    const user = userEvent.setup();
    renderWithProviders(<CreateProfileDialog open onOpenChange={vitest.fn()} />);
    await screen.findByRole("radio", { name: t("profile.create.protection_os") });
    await user.type(screen.getByLabelText(t("profile.create.name")), "Work");
    await user.type(screen.getByLabelText(t("profile.create.passphrase")), "one");
    await user.type(screen.getByLabelText(t("profile.create.passphrase_confirm")), "two");
    await user.click(screen.getByRole("button", { name: t("profile.create.submit") }));
    expect(screen.getByRole("alert")).toHaveTextContent(t("profile.create.passphrase_mismatch"));
    expect(calls.some((c) => c.cmd === "create_profile")).toBe(false);
  });
});
