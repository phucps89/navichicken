import { type QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { useEffect } from "react";
import { I18nextProvider } from "react-i18next";
import { ConnectionDialogs } from "@/features/connections/ConnectionDialogs";
import { ProfileDialogs } from "@/features/profile/ProfileDialogs";
import { applyLanguageSetting, i18n } from "@/i18n";
import { AppShell } from "./AppShell";
import { AppErrorBoundary } from "./ErrorBoundary";
import { useAppSettings } from "./queries";
import { SettingsDialog } from "./SettingsDialog";
import { applyTheme } from "./theme";

/** Applies the saved language and theme whenever settings load or change. */
function SettingsSync() {
  const { data } = useAppSettings();
  const language = data?.language;
  const theme = data?.theme ?? "system";
  useEffect(() => {
    if (data) void applyLanguageSetting(language);
  }, [data, language]);
  useEffect(() => applyTheme(theme), [theme]);
  return null;
}

export function App({ queryClient }: { queryClient: QueryClient }) {
  return (
    <QueryClientProvider client={queryClient}>
      <I18nextProvider i18n={i18n}>
        <AppErrorBoundary>
          <SettingsSync />
          <AppShell />
          <SettingsDialog />
          <ProfileDialogs />
          <ConnectionDialogs />
        </AppErrorBoundary>
      </I18nextProvider>
    </QueryClientProvider>
  );
}
