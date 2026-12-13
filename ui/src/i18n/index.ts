import i18next from "i18next";
import { initReactI18next } from "react-i18next";
import en from "./en.json";
import vi from "./vi.json";

export const LANGUAGES = ["vi", "en"] as const;
export type Language = (typeof LANGUAGES)[number];

function isLanguage(s: string | null | undefined): s is Language {
  return (LANGUAGES as readonly string[]).includes(s ?? "");
}

/** Vietnamese for any `vi` / `vi-*` system locale, English otherwise. */
export function systemLanguage(navLang: string = navigator.language): Language {
  return navLang.toLowerCase().split("-")[0] === "vi" ? "vi" : "en";
}

/** `AppSettings.language` wins when the user picked one; `null` follows the system. */
export function resolveLanguage(setting: string | null | undefined, navLang?: string): Language {
  return isLanguage(setting) ? setting : systemLanguage(navLang);
}

export const i18n = i18next.createInstance();

void i18n.use(initReactI18next).init({
  resources: { vi: { translation: vi }, en: { translation: en } },
  lng: systemLanguage(),
  fallbackLng: "en",
  supportedLngs: [...LANGUAGES],
  // React already escapes rendered text.
  interpolation: { escapeValue: false },
  initAsync: false,
});

/** Switches the UI language at once (no restart). */
export async function applyLanguageSetting(setting: string | null | undefined): Promise<void> {
  const lang = resolveLanguage(setting);
  document.documentElement.lang = lang;
  if (i18n.language !== lang) await i18n.changeLanguage(lang);
}
