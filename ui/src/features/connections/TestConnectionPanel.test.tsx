import { screen, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "@/i18n";
import type { TestReport_Serialize } from "@/ipc/bindings";
import { renderWithProviders } from "@/test/render";
import { TestConnectionPanel } from "./TestConnectionPanel";

const t = i18n.getFixedT("en");

beforeEach(async () => {
  await i18n.changeLanguage("en");
});

const failedAtDbAuth: TestReport_Serialize = {
  steps: [
    { step: "SshConnect", ok: true, elapsed_ms: 12, error: null, warnings: [] },
    { step: "SshHostKey", ok: true, elapsed_ms: 1, error: null, warnings: [] },
    { step: "SshAuth", ok: true, elapsed_ms: 30, error: null, warnings: [] },
    {
      step: "Tls",
      ok: true,
      elapsed_ms: 0,
      error: null,
      warnings: [{ code: "tls.prefer_plaintext_fallback", params: {}, detail: null }],
    },
    {
      step: "DbAuth",
      ok: false,
      elapsed_ms: 41,
      error: { code: "db.auth_failed", params: {}, detail: "Access denied for user 'app'" },
      warnings: [],
    },
  ],
  server: null,
};

describe("TestConnectionPanel", () => {
  it("TestConnectionPanel_renders_failed_step_error", () => {
    renderWithProviders(<TestConnectionPanel report={failedAtDbAuth} pending={false} error={null} />);
    const items = screen.getAllByRole("listitem");
    const [ssh, , , tls, dbAuth] = items as [HTMLElement, HTMLElement, HTMLElement, HTMLElement, HTMLElement];
    expect(items).toHaveLength(5);
    expect(ssh).toHaveTextContent(t("connections.test.step.SshConnect"));
    expect(ssh).toHaveTextContent("12 ms");
    expect(within(ssh).getByLabelText(t("connections.test.ok"))).toBeInTheDocument();
    // Warning in yellow on the step that raised it.
    const warning = within(tls).getByText(t("errors.tls.prefer_plaintext_fallback"));
    expect(warning).toHaveClass("text-amber-600");
    // The failed step: ✗ and its translated error with the server's message.
    expect(within(dbAuth).getByLabelText(t("connections.test.not_ok"))).toBeInTheDocument();
    const alert = within(dbAuth).getByRole("alert");
    expect(alert).toHaveTextContent(t("errors.db.auth_failed"));
    expect(alert).toHaveTextContent("Access denied for user 'app'");
    expect(screen.getByText(t("connections.test.failed"))).toBeInTheDocument();
    expect(screen.queryByText(t("connections.test.step.Ping"))).not.toBeInTheDocument();
  });

  it("shows the server and success when every step passed", () => {
    const report: TestReport_Serialize = {
      steps: [{ step: "Ping", ok: true, elapsed_ms: 2, error: null, warnings: [] }],
      server: { product: "PostgreSQL", version: "16.4" },
    };
    renderWithProviders(<TestConnectionPanel report={report} pending={false} error={null} />);
    expect(screen.getByText(new RegExp(t("connections.test.passed")))).toHaveTextContent("PostgreSQL 16.4");
  });

  it("a host key mismatch shows both fingerprints", () => {
    const report: TestReport_Serialize = {
      steps: [
        { step: "SshConnect", ok: true, elapsed_ms: 5, error: null, warnings: [] },
        {
          step: "SshHostKey",
          ok: false,
          elapsed_ms: 1,
          error: {
            code: "ssh.host_key_mismatch",
            params: { host: "bastion", port: "22", expected: "SHA256:old", presented: "SHA256:new" },
            detail: null,
          },
          warnings: [],
        },
      ],
      server: null,
    };
    renderWithProviders(<TestConnectionPanel report={report} pending={false} error={null} />);
    const alert = screen.getByRole("alert");
    expect(alert).toHaveTextContent("SHA256:old");
    expect(alert).toHaveTextContent("SHA256:new");
  });

  it("renders nothing before a test and a spinner while it runs", () => {
    const { container, rerender } = renderWithProviders(
      <TestConnectionPanel report={undefined} pending={false} error={null} />,
    );
    expect(container).toBeEmptyDOMElement();
    rerender(<TestConnectionPanel report={undefined} pending error={null} />);
    expect(screen.getByRole("status")).toHaveTextContent(t("connections.test.running"));
  });

  it("lists two warnings with the same code without a duplicate-key warning", () => {
    const errors = vi.spyOn(console, "error").mockImplementation(() => undefined);
    const fallback = { code: "tls.prefer_plaintext_fallback", params: {}, detail: null };
    const report: TestReport_Serialize = {
      steps: [{ step: "Tls", ok: true, elapsed_ms: 2, error: null, warnings: [fallback, { ...fallback, detail: "2nd" }] }],
      server: null,
    };
    renderWithProviders(<TestConnectionPanel report={report} pending={false} error={null} />);
    expect(screen.getAllByText(t("errors.tls.prefer_plaintext_fallback"), { exact: false })).toHaveLength(2);
    expect(errors.mock.calls.flat().join(" ")).not.toMatch(/same key/);
    errors.mockRestore();
  });
});
