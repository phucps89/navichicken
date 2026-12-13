import { create } from "zustand";

/** Transient UI state that is not backend data. */
interface UiState {
  settingsOpen: boolean;
  setSettingsOpen: (open: boolean) => void;
  /** The ⌘/Ctrl+P object finder. */
  quickOpen: boolean;
  setQuickOpen: (open: boolean) => void;
  /** The ⌘/Ctrl+/ "Keyboard shortcuts" dialog. */
  shortcutsOpen: boolean;
  setShortcutsOpen: (open: boolean) => void;
}

export const useUiStore = create<UiState>((set) => ({
  settingsOpen: false,
  setSettingsOpen: (settingsOpen) => set({ settingsOpen }),
  quickOpen: false,
  setQuickOpen: (quickOpen) => set({ quickOpen }),
  shortcutsOpen: false,
  setShortcutsOpen: (shortcutsOpen) => set({ shortcutsOpen }),
}));
