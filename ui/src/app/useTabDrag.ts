import { type PointerEvent as ReactPointerEvent, type RefObject, useCallback, useEffect, useRef, useState } from "react";
import { useTabs } from "./tabsStore";

/** Pixels the pointer must travel before a press on a tab becomes a drag. */
const DRAG_THRESHOLD = 4;

export interface TabDrag {
  /** The tab being dragged, once the pointer has moved past the threshold. */
  draggingId: string | null;
  /** Where the dragged tab would be inserted: 0..tabs.length (before that tab; length = after the last). */
  dropIndex: number | null;
  /** The pointer's x while dragging, for the floating copy of the tab. */
  pointerX: number | null;
  /** The strip's top edge (viewport px), measured when the drag starts. */
  stripTop: number;
  /** Attach to each tab's `onPointerDown`. */
  onPointerDown: (e: ReactPointerEvent<HTMLElement>, id: string) => void;
}

/**
 * Drag-to-reorder for the tab strip, built on pointer events (not HTML5
 * drag and drop, which the Windows webview can swallow). Each tab element in
 * `stripRef` must carry `data-tab-id`. Esc or a cancelled pointer aborts.
 */
export function useTabDrag(stripRef: RefObject<HTMLElement | null>): TabDrag {
  const [draggingId, setDraggingId] = useState<string | null>(null);
  const [dropIndex, setDropIndex] = useState<number | null>(null);
  const [pointerX, setPointerX] = useState<number | null>(null);
  const [stripTop, setStripTop] = useState(0);
  const cleanup = useRef<(() => void) | null>(null);

  useEffect(() => () => cleanup.current?.(), []);

  const onPointerDown = useCallback(
    (e: ReactPointerEvent<HTMLElement>, id: string) => {
      if (e.button !== 0) return;
      // The close button and other controls inside a tab are not drag handles.
      if ((e.target as HTMLElement).closest("[data-no-drag]")) return;
      cleanup.current?.();
      const startX = e.clientX;
      let dragging = false;
      let index: number | null = null;

      const insertionIndex = (x: number): number => {
        const els = Array.from(stripRef.current?.querySelectorAll<HTMLElement>("[data-tab-id]") ?? []);
        const at = els.findIndex((el) => {
          const r = el.getBoundingClientRect();
          return x < r.left + r.width / 2;
        });
        return at < 0 ? els.length : at;
      };
      const stop = () => {
        window.removeEventListener("pointermove", move);
        window.removeEventListener("pointerup", up);
        window.removeEventListener("pointercancel", stop);
        window.removeEventListener("keydown", key);
        window.removeEventListener("dragstart", block, true);
        window.removeEventListener("selectstart", block, true);
        cleanup.current = null;
        setDraggingId(null);
        setDropIndex(null);
        setPointerX(null);
      };
      const move = (ev: PointerEvent) => {
        if (!dragging) {
          if (Math.abs(ev.clientX - startX) < DRAG_THRESHOLD) return;
          dragging = true;
          setStripTop(stripRef.current?.getBoundingClientRect().top ?? 0);
          setDraggingId(id);
        }
        index = insertionIndex(ev.clientX);
        setDropIndex(index);
        setPointerX(ev.clientX);
      };
      // While the button is held, a native drag or a text selection would
      // cancel the pointer stream in WebKit: keep both from starting.
      const block = (ev: Event) => ev.preventDefault();
      const up = () => {
        if (dragging && index !== null) {
          const { tabs, move: moveTab } = useTabs.getState();
          const from = tabs.findIndex((t) => t.id === id);
          // An insertion point after the tab's own position shifts by one once it is removed.
          moveTab(id, from < index ? index - 1 : index);
        }
        stop();
      };
      const key = (ev: KeyboardEvent) => {
        if (ev.key === "Escape") stop();
      };
      window.addEventListener("pointermove", move);
      window.addEventListener("pointerup", up);
      window.addEventListener("pointercancel", stop);
      window.addEventListener("keydown", key);
      window.addEventListener("dragstart", block, true);
      window.addEventListener("selectstart", block, true);
      cleanup.current = stop;
    },
    [stripRef],
  );

  return { draggingId, dropIndex, pointerX, stripTop, onPointerDown };
}
