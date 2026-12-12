import { listen } from "@tauri-apps/api/event";
import { useEffect, useRef } from "react";

/**
 * Calls `handler` with the payload of every `event` emitted by the backend
 * while the component is mounted. The latest `handler` is always used.
 */
export function useTauriEvent<T>(event: string, handler: (payload: T) => void) {
  const latest = useRef(handler);
  useEffect(() => {
    latest.current = handler;
  });
  useEffect(() => {
    // Listening only fails without a Tauri backend (e.g. tests that mock no events).
    const unlisten = listen<T>(event, (e) => latest.current(e.payload)).catch(() => null);
    return () => {
      void unlisten
        // `UnlistenFn` is typed `void` but returns a promise at runtime.
        .then((stop) => stop?.() as unknown)
        // The backend is already gone (window closing, or mocks cleared in tests).
        .catch(() => undefined);
    };
  }, [event]);
}
