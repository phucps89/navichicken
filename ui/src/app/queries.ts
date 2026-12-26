import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { applyLanguageSetting } from "@/i18n";
import { commands, type AppSettings_Serialize, type DdlSettings, type Theme } from "@/ipc/bindings";
import { call } from "@/ipc/client";

export const queryKeys = {
  appInfo: ["app-info"] as const,
  appSettings: ["app-settings"] as const,
  ddlSettings: ["ddl-settings"] as const,
};

export function useAppInfo() {
  return useQuery({ queryKey: queryKeys.appInfo, queryFn: () => call(commands.getAppInfo()), staleTime: Infinity });
}

export function useAppSettings() {
  return useQuery({ queryKey: queryKeys.appSettings, queryFn: () => call(commands.getAppSettings()) });
}

export function useSaveAppSettings() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: ({ language, theme }: { language: string | null; theme: Theme }) =>
      call(commands.setAppSettings(language, theme)),
    onSuccess: async (saved: AppSettings_Serialize) => {
      client.setQueryData(queryKeys.appSettings, saved);
      // Switch right away rather than waiting for the next render's effect.
      await applyLanguageSetting(saved.language);
    },
  });
}

/** The profile's DDL settings (the lock timeout). */
export function useDdlSettings() {
  return useQuery({ queryKey: queryKeys.ddlSettings, queryFn: () => call(commands.getDdlSettings()) });
}

export function useSaveDdlSettings() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: async (settings: DdlSettings) => {
      await call(commands.setDdlSettings(settings));
      return settings;
    },
    onSuccess: (saved) => client.setQueryData(queryKeys.ddlSettings, saved),
  });
}
