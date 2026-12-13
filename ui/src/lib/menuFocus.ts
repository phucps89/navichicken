/**
 * Focus wanted while a menu is open. Radix menus are modal: their focus trap
 * pulls the focus straight back, and on close they return it to the menu's
 * trigger. A request made meanwhile (e.g. "New query" focusing the new
 * tab's editor) is kept here and taken when the menu closes instead.
 *
 * A request expires after [`PENDING_FOCUS_MS`] (a menu closing some other
 * way never takes it), so it cannot surface on an unrelated menu's close.
 */
export const PENDING_FOCUS_MS = 1000;

/** Takes the focus; `false` when it no longer wants it (the menu then focuses as usual). */
type FocusRequest = () => boolean;

let pending: { focus: FocusRequest; timer: ReturnType<typeof setTimeout> } | null = null;

function clearPending() {
  if (pending) clearTimeout(pending.timer);
  pending = null;
}

/** A menu is open (it would trap the focus). */
export function menuOpen(): boolean {
  return document.querySelector('[role="menu"]') !== null;
}

/** Runs `focus` now, or when the open menu closes (within [`PENDING_FOCUS_MS`]). */
export function focusOrWhenMenuCloses(focus: FocusRequest): void {
  clearPending();
  if (!menuOpen()) {
    focus();
    return;
  }
  pending = { focus, timer: setTimeout(clearPending, PENDING_FOCUS_MS) };
}

/** For menus' `onCloseAutoFocus`: a pending request that still wants it gets the focus instead of the trigger. */
export function takePendingFocus(event: Event): void {
  const request = pending;
  clearPending();
  if (request?.focus()) event.preventDefault();
}
