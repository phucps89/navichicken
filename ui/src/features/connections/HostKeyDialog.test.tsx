import { emit } from "@tauri-apps/api/event";
import { mockIPC } from "@tauri-apps/api/mocks";
import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import { i18n } from "@/i18n";
import type { HostKeyPrompt } from "@/ipc/bindings";
import { IpcErrorException } from "@/ipc/client";
import { renderWithProviders } from "@/test/render";
import { HOST_KEY_PROMPT_EVENT, HostKeyDialog } from "./HostKeyDialog";
import { OpenFailureDialog } from "./OpenFailureDialog";
import { useSessions } from "./sessionStore";

const t = i18n.getFixedT("en");

let calls: { cmd: string; args: Record<string, unknown> }[];

beforeEach(async () => {
  await i18n.changeLanguage("en");
  calls = [];
  useSessions.getState().reset();
  mockIPC(
    (cmd, args) => {
      calls.push({ cmd, args: args as Record<string, unknown> });
      if (cmd === "answer_host_key") return null;
      throw { code: "test.unknown_command", params: {}, detail: cmd };
    },
    { shouldMockEvents: true },
  );
});

function prompt(id: string, fingerprint: string): HostKeyPrompt {
  return { prompt_id: id, host: "bastion.example", port: 2222, key_type: "ssh-ed25519", fingerprint };
}

/** Lets the event listener registered on mount become active. */
const listening = () => new Promise((resolve) => setTimeout(resolve, 0));

describe("HostKeyDialog", () => {
  it("HostKeyDialog_shows_fingerprint_and_answers", async () => {
    const user = userEvent.setup();
    renderWithProviders(<HostKeyDialog />);
    await listening();
    await emit(HOST_KEY_PROMPT_EVENT, prompt("p1", "SHA256:aGDPBX6Fe/7Ve/CfcV3gg9FWlrxiWBt0BRlHMmKvI4g"));
    await emit(HOST_KEY_PROMPT_EVENT, prompt("p2", "SHA256:second-key"));

    expect(await screen.findByText("SHA256:aGDPBX6Fe/7Ve/CfcV3gg9FWlrxiWBt0BRlHMmKvI4g")).toBeInTheDocument();
    expect(screen.getByText("ssh-ed25519")).toBeInTheDocument();
    expect(screen.getByText(/bastion\.example:2222/)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: t("host_key.trust") }));
    await waitFor(() =>
      expect(calls).toContainEqual({ cmd: "answer_host_key", args: { promptId: "p1", trust: true } }),
    );

    // The next prompt follows; Cancel answers "no".
    expect(await screen.findByText("SHA256:second-key")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: t("common.cancel") }));
    await waitFor(() =>
      expect(calls).toContainEqual({ cmd: "answer_host_key", args: { promptId: "p2", trust: false } }),
    );
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
  });

  it("a changed host key shows the fingerprints in red with no way to trust it", async () => {
    useSessions.getState().setFailure({
      name: "orders",
      error: new IpcErrorException({
        code: "ssh.host_key_mismatch",
        params: { host: "bastion", port: "22", expected: "SHA256:old-key", presented: "SHA256:new-key" },
        detail: null,
      }),
    });
    renderWithProviders(<OpenFailureDialog />);
    const dialog = await screen.findByRole("alertdialog");
    expect(dialog).toHaveTextContent(t("host_key.mismatch_title"));
    expect(dialog).toHaveTextContent("SHA256:old-key");
    expect(dialog).toHaveTextContent("SHA256:new-key");
    expect(dialog).toHaveTextContent(t("host_key.mismatch_hint"));
    expect(screen.queryByRole("button", { name: t("host_key.trust") })).not.toBeInTheDocument();
  });

  it("other open failures show the translated error", async () => {
    useSessions.getState().setFailure({
      name: "orders",
      error: new IpcErrorException({ code: "db.auth_failed", params: {}, detail: "Access denied" }),
    });
    renderWithProviders(<OpenFailureDialog />);
    const dialog = await screen.findByRole("dialog");
    expect(dialog).toHaveTextContent(t("connections.open_failed", { name: "orders" }));
    expect(dialog).toHaveTextContent(t("errors.db.auth_failed"));
    expect(dialog).toHaveTextContent("Access denied");
  });
});
