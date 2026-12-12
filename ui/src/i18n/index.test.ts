import { describe, expect, it } from "vitest";
import { applyLanguageSetting, i18n, resolveLanguage, systemLanguage } from "./index";

describe("i18n language selection", () => {
  it("system language is vi only for Vietnamese locales", () => {
    expect(systemLanguage("vi")).toBe("vi");
    expect(systemLanguage("vi-VN")).toBe("vi");
    expect(systemLanguage("en-US")).toBe("en");
    expect(systemLanguage("fr-FR")).toBe("en");
    expect(systemLanguage("")).toBe("en");
  });

  it("a saved language wins over the system language", () => {
    expect(resolveLanguage("en", "vi-VN")).toBe("en");
    expect(resolveLanguage("vi", "en-US")).toBe("vi");
    expect(resolveLanguage(null, "vi-VN")).toBe("vi");
    expect(resolveLanguage("xx", "en-US")).toBe("en");
  });

  it("applying a setting switches i18n and <html lang>", async () => {
    await applyLanguageSetting("vi");
    expect(i18n.language).toBe("vi");
    expect(document.documentElement.lang).toBe("vi");
    await applyLanguageSetting("en");
    expect(i18n.language).toBe("en");
  });
});
