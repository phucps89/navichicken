import { create } from "zustand";
import type { ProfileMeta } from "@/ipc/bindings";

export type ProfileDialog =
  | { kind: "create" }
  | { kind: "unlock"; profile: ProfileMeta }
  | { kind: "rename"; profile: ProfileMeta }
  | { kind: "delete"; profile: ProfileMeta };

interface ProfileUiState {
  dialog: ProfileDialog | null;
  /** Last failure to open a keychain profile (no dialog to show it in). */
  openError: unknown;
  show: (dialog: ProfileDialog | null) => void;
  setOpenError: (error: unknown) => void;
}

export const useProfileUi = create<ProfileUiState>((set) => ({
  dialog: null,
  openError: null,
  show: (dialog) => set({ dialog }),
  setOpenError: (openError) => set({ openError }),
}));
