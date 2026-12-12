import { mockIPC } from "@tauri-apps/api/mocks";
import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { i18n } from "@/i18n";
import type { KnownHost } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { KnownHostsSection } from "./KnownHostsSection";

const t = i18n.getFixedT("en");

let hosts: KnownHost[];
let calls: { cmd: string; args: Record<string, unknown> }[];

beforeEach(async () => {
  await i18n.changeLanguage("en");
  calls = [];
  hosts = [
    { host: "bastion", port: 22, key_type: "ssh-ed25519", fingerprint_sha256: "SHA256:aaa", public_key_b64: "AAAA" },
  ];
  mockIPC((cmd, args) => {
    calls.push({ cmd, args: args as Record<string, unknown> });
    switch (cmd) {
      case "list_profiles":
        return { profiles: [], active: "p1", os_keychain_available: true };
      case "list_known_hosts":
        return hosts;
      case "delete_known_host":
        hosts = [];
        return null;
      case "import_known_hosts":
        hosts = [{ host: "git.example", port: 22, key_type: "ssh-rsa", fingerprint_sha256: "SHA256:bbb", public_key_b64: "BBBB" }];
        return 1;
      default:
        throw { code: "test.unknown_command", params: {}, detail: cmd };
    }
  });
});

describe("KnownHostsSection", () => {
  it("lists, deletes and imports host keys", async () => {
    const user = userEvent.setup();
    renderWithProviders(<KnownHostsSection />);
    expect(await screen.findByText("SHA256:aaa")).toBeInTheDocument();
    expect(screen.getByText("bastion:22")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: t("known_hosts.delete", { host: "bastion:22" }) }));
    await waitFor(() =>
      expect(calls).toContainEqual({
        cmd: "delete_known_host",
        args: { host: "bastion", port: 22, keyType: "ssh-ed25519" },
      }),
    );
    expect(await screen.findByText(t("known_hosts.empty"))).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: t("known_hosts.import") }));
    expect(await screen.findByText(t("known_hosts.imported", { count: 1 }))).toBeInTheDocument();
    expect(await screen.findByText("git.example:22")).toBeInTheDocument();
  });
});
