import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useRef } from "react";
import { commands, type NewProtectionInput, type ProfileMeta } from "@/ipc/bindings";
import { call } from "@/ipc/client";
import { flushTabs } from "@/features/sql-editor/autosave";

export const profileKeys = {
  list: ["profiles"] as const,
};

export function useProfiles() {
  return useQuery({ queryKey: profileKeys.list, queryFn: () => call(commands.listProfiles()) });
}

/** The id of the open profile, or `null`. */
export function useActiveProfileId(): string | null {
  return useProfiles().data?.active ?? null;
}

/**
 * Everything cached belongs to the previous profile (or names it), so after a
 * profile change every query is refetched.
 */
function useRefreshAll() {
  const client = useQueryClient();
  return () => client.invalidateQueries();
}

/** Passphrases are dropped from the mutation cache as soon as the dialog unmounts. */
const SECRET_MUTATION = { gcTime: 0 } as const;

export function useOpenProfile() {
  const refreshAll = useRefreshAll();
  return useMutation({
    ...SECRET_MUTATION,
    mutationFn: async ({ id, passphrase }: { id: string; passphrase: string | null }) => {
      // Pending tab edits belong to the profile being left.
      await flushTabs();
      return call(commands.openProfile(id, passphrase));
    },
    onSuccess: refreshAll,
  });
}

/**
 * Creates a profile and opens it (with the passphrase just chosen, if any).
 * When the create works but the open fails, a retry opens the profile created
 * then instead of creating a second one.
 */
export function useCreateProfile() {
  const refreshAll = useRefreshAll();
  /** Created by an earlier attempt whose open failed. */
  const created = useRef<ProfileMeta | null>(null);
  return useMutation({
    ...SECRET_MUTATION,
    mutationFn: async ({ name, protection }: { name: string; protection: NewProtectionInput }): Promise<ProfileMeta> => {
      const meta = created.current ?? (await call(commands.createProfile(name, protection)));
      created.current = meta;
      await flushTabs();
      const passphrase = protection.kind === "passphrase" ? protection.passphrase : null;
      await call(commands.openProfile(meta.id, passphrase));
      created.current = null;
      return meta;
    },
    // Also after a failed open: the profile itself was created.
    onSettled: refreshAll,
  });
}

export function useRenameProfile() {
  const refreshAll = useRefreshAll();
  return useMutation({
    mutationFn: ({ id, name }: { id: string; name: string }) => call(commands.renameProfile(id, name)),
    onSuccess: refreshAll,
  });
}

export function useDeleteProfile() {
  const refreshAll = useRefreshAll();
  return useMutation({
    mutationFn: (id: string) => call(commands.deleteProfile(id)),
    onSuccess: refreshAll,
  });
}
