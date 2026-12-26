import { renderHook } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { i18n } from "@/i18n";
import { call, type IpcError, IpcErrorException, useErrorText } from "./client";

const err = (e: Partial<IpcError> & { code: string }): IpcError => ({ params: {}, detail: null, ...e });

describe("ipc client", () => {
  it("call unwraps ok results", async () => {
    await expect(call(Promise.resolve({ status: "ok" as const, data: 42 }))).resolves.toBe(42);
  });

  it("call throws IpcErrorException carrying the IpcError", async () => {
    const e = err({ code: "db.timeout", params: { secs: "10" } });
    const p = call(Promise.resolve({ status: "error" as const, error: e }));
    await expect(p).rejects.toBeInstanceOf(IpcErrorException);
    await expect(p).rejects.toMatchObject({ error: e });
  });

  it("error_text_uses_code_translation_and_appends_detail", async () => {
    await i18n.changeLanguage("en");
    const { result } = renderHook(() => useErrorText());
    const text = result.current;
    const exc = new IpcErrorException(
      err({ code: "ssh.auth_failed", params: { user: "bob" }, detail: "Permission denied (publickey)" }),
    );
    expect(text(exc)).toBe(
      `${i18n.t("errors.ssh.auth_failed", { replace: { user: "bob" } })} ${i18n.t("errors.details_label")} Permission denied (publickey)`,
    );
    // Params are interpolated into the message.
    expect(text(err({ code: "profile.export.weak_passphrase", params: { min: "12" } }))).toContain("12");
    // No detail: just the translated message.
    expect(text(err({ code: "db.timeout", params: { secs: "10" } }))).toBe(
      i18n.t("errors.db.timeout", { replace: { secs: "10" } }),
    );

    await i18n.changeLanguage("vi");
    const { result: vi } = renderHook(() => useErrorText());
    expect(vi.current(err({ code: "profile.not_found" }))).toBe(i18n.t("errors.profile.not_found"));
    expect(vi.current(err({ code: "profile.not_found" }))).not.toBe(
      i18n.getFixedT("en")("errors.profile.not_found"),
    );
  });

  it("unknown codes and non-IPC errors still produce text", async () => {
    await i18n.changeLanguage("en");
    const { result } = renderHook(() => useErrorText());
    expect(result.current(err({ code: "brand.new_code" }))).toContain("brand.new_code");
    expect(result.current(new Error("boom"))).toContain("boom");
    expect(result.current("plain string")).toContain("plain string");
  });

  it("tauri-level rejections (plain strings) keep their message", async () => {
    await i18n.changeLanguage("en");
    const { result } = renderHook(() => useErrorText());
    // ACL denials, bad arguments, missing state: Tauri rejects with a string,
    // which the generated binding puts in the error branch unchanged.
    const p = call(Promise.resolve({ status: "error" as const, error: "not allowed by ACL" as unknown as IpcError }));
    const caught: unknown = await p.catch((e: unknown) => e);
    expect(caught).not.toBeInstanceOf(IpcErrorException);
    expect(caught).toBeInstanceOf(Error);
    const text = result.current(caught);
    expect(text).toContain("not allowed by ACL");
    expect(text).toContain(i18n.t("errors.unexpected"));
    expect(text).not.toContain("undefined");
  });

  it("a malformed IpcErrorException still produces text", async () => {
    await i18n.changeLanguage("en");
    const { result } = renderHook(() => useErrorText());
    const bogus = new IpcErrorException({ oops: true } as unknown as IpcError);
    expect(result.current(bogus)).not.toContain("undefined");
    expect(result.current(bogus)).toContain(i18n.t("errors.unexpected"));
  });

  it("a timeout whose outcome is unknown warns that the statement may have completed", async () => {
    await i18n.changeLanguage("en");
    const { result } = renderHook(() => useErrorText());
    const unknown = err({ code: "run.timeout", params: { secs: "30", outcome_unknown: "true" } });
    expect(result.current(unknown)).toBe(i18n.t("errors.run.timeout_outcome_unknown", { replace: { secs: "30" } }));
    expect(result.current(err({ code: "run.timeout", params: { secs: "30" } }))).toBe(
      i18n.t("errors.run.timeout", { replace: { secs: "30" } }),
    );
  });

  it("params never act as i18next options", async () => {
    await i18n.changeLanguage("en");
    const { result } = renderHook(() => useErrorText());
    const text = result.current(err({ code: "db.timeout", params: { secs: "5", lng: "vi" } }));
    expect(text).toBe(i18n.getFixedT("en")("errors.db.timeout", { replace: { secs: "5" } }));
  });

  it("error_text_picks_the_sentence_by_reason", async () => {
    await i18n.changeLanguage("en");
    const { result } = renderHook(() => useErrorText());
    const text = result.current;
    const en = i18n.getFixedT("en");
    // config.invalid_uri: one sentence per known reason, the generic one otherwise.
    expect(text(err({ code: "config.invalid_uri", params: { reason: "tls_conflict" } }))).toBe(
      en("errors.config.invalid_uri_tls_conflict"),
    );
    expect(text(err({ code: "config.invalid_uri", params: { reason: "password_in_uri" } }))).toBe(
      en("errors.config.invalid_uri_password_in_uri"),
    );
    const unencoded = text(err({ code: "config.invalid_uri", params: { reason: "unencoded_char", at: "%40", slash: "%2F" } }));
    expect(unencoded).toBe(en("errors.config.invalid_uri_unencoded_char", { replace: { at: "%40", slash: "%2F" } }));
    expect(unencoded).toContain("%40");
    expect(unencoded).toContain("%2F");
    expect(text(err({ code: "config.invalid_uri", params: { reason: "srv_hosts" } }))).toBe(en("errors.config.invalid_uri"));
    expect(text(err({ code: "config.invalid_uri" }))).toBe(en("errors.config.invalid_uri"));
    // A reason never reaches another code's sentences.
    expect(text(err({ code: "db.timeout", params: { secs: "5", reason: "tls_conflict" } }))).toBe(
      en("errors.db.timeout", { replace: { secs: "5" } }),
    );

    // redis.command_refused: an invalid SELECT index gets no key-browser hint.
    const refused = text(err({ code: "redis.command_refused", params: { command: "SELECT", reason: "invalid_index" } }));
    expect(refused).toBe(en("errors.redis.command_refused_invalid_index", { replace: { command: "SELECT" } }));
    expect(refused).not.toBe(en("errors.redis.command_refused", { replace: { command: "SELECT" } }));
    expect(text(err({ code: "redis.command_refused", params: { command: "MONITOR" } }))).toBe(
      en("errors.redis.command_refused", { replace: { command: "MONITOR" } }),
    );

    // db.server_error: what the app could not use names the table, not a server error.
    for (const reason of ["metadata_changed", "columns_hidden"]) {
      const message = text(err({ code: "db.server_error", params: { reason, table: "orders" } }));
      expect(message).toBe(en(`errors.db.server_error_${reason}`, { replace: { table: "orders" } }));
      expect(message).toContain("orders");
    }
    expect(text(err({ code: "db.server_error", params: { server_code: "1168", table: "orders" } }))).toBe(
      en("errors.db.server_error"),
    );

    // ddl.recreate_failed: restored, a DROP of unknown outcome, or a failed restore.
    const recreate = { object: "shop.p", statement: "2" };
    for (const reason of ["restored", "drop_outcome_unknown", "create_outcome_unknown"]) {
      const message = text(err({ code: "ddl.recreate_failed", params: { ...recreate, reason } }));
      expect(message).toBe(en(`errors.ddl.recreate_failed_${reason}`, { replace: recreate }));
      expect(message).toContain("shop.p");
    }
    expect(text(err({ code: "ddl.recreate_failed", params: { ...recreate, restored: "false" } }))).toBe(
      en("errors.ddl.recreate_failed", { replace: recreate }),
    );
    // ddl.probe_failed: a trial copy of unknown outcome names the possible leftover.
    const leftover = text(err({ code: "ddl.probe_failed", params: { object: "p__nc_probe_1", reason: "outcome_unknown" } }));
    expect(leftover).toBe(en("errors.ddl.probe_failed_outcome_unknown", { replace: { object: "p__nc_probe_1" } }));
    expect(leftover).toContain("p__nc_probe_1");

    // session.connection_lost: the statement may have run unless the driver says it was not sent.
    const unknownOutcome = en("errors.session.connection_lost");
    expect(unknownOutcome).toContain("whether it took effect is unknown");
    expect(text(err({ code: "session.connection_lost" }))).toBe(unknownOutcome);
    expect(text(err({ code: "session.connection_lost", params: { outcome: "unknown" } }))).toBe(unknownOutcome);
    expect(text(err({ code: "session.connection_lost", params: { outcome: "sent_maybe" } }))).toBe(unknownOutcome);
    const notSent = text(err({ code: "session.connection_lost", params: { outcome: "not_sent" } }));
    expect(notSent).toBe(en("errors.session.connection_lost_not_sent"));
    expect(notSent).toContain("was not sent");
    expect(notSent).not.toBe(unknownOutcome);

    await i18n.changeLanguage("vi");
    const { result: vi } = renderHook(() => useErrorText());
    expect(vi.current(err({ code: "config.invalid_uri", params: { reason: "tls_conflict" } }))).toBe(
      i18n.getFixedT("vi")("errors.config.invalid_uri_tls_conflict"),
    );
  });

  it("words an unsupported attribute by element kind and attribute", async () => {
    await i18n.changeLanguage("en");
    const text = (params: Record<string, string>) =>
      renderHook(() => useErrorText()).result.current(err({ code: "ddl.unsupported_attribute", params }));
    const en = i18n.getFixedT("en");
    // A known attribute says what to change.
    expect(text({ column: "created", attribute: "timestamp_without_default" })).toBe(
      en("errors.ddl.unsupported_attribute_timestamp_without_default", { column: "created" }),
    );
    expect(text({ column: "a", attribute: "descending", index: "ix_a" })).toBe(
      en("errors.ddl.unsupported_attribute_descending", { column: "a", element: "ix_a" }),
    );
    // Whatever kind of element sends it, no placeholder is left (an INCLUDE primary key).
    expect(text({ column: "c", attribute: "include", primary_key: "t_pkey" })).toBe(
      en("errors.ddl.unsupported_attribute_include", { column: "c", element: "t_pkey" }),
    );
    expect(text({ column: "c", attribute: "include", primary_key: "t_pkey" })).not.toMatch(/\{\{/);
    expect(text({ column: "a", attribute: "descending", index: "ix_a" })).toMatch(/DESC/);
    // An unknown one falls back to the element kind's sentence, not "column".
    expect(text({ column: "fk_a", attribute: "match_full", foreign_key: "fk_a" })).toBe(
      en("errors.ddl.unsupported_attribute_foreign_key", { foreign_key: "fk_a", attribute: "match_full" }),
    );
    expect(text({ column: "fk_a", attribute: "match_full", foreign_key: "fk_a" })).not.toMatch(/column/);
    expect(text({ column: "x", attribute: "srid" })).toBe(en("errors.ddl.unsupported_attribute", { column: "x", attribute: "srid" }));
  });

  it("attribute sentences only use params every sender gives", async () => {
    const en = (await import("@/i18n/en.json")).default as { errors: { ddl: Record<string, string> } };
    const owners = ["index", "foreign_key", "check", "primary_key", "table"].map((k) => `unsupported_attribute_${k}`);
    for (const [key, text] of Object.entries(en.errors.ddl)) {
      if (!key.startsWith("unsupported_attribute_") || owners.includes(key)) continue;
      for (const [, name] of text.matchAll(/\{\{(\w+)\}\}/g)) expect(["column", "element", "attribute"], key).toContain(name);
    }
  });
});
