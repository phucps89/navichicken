/**
 * Focus wanted while a menu is open. Radix menus are modal: their focus trap
 * pulls the focus straight back, and on close they return it to the menu's
 * trigger. A request made meanwhile (e.g. "New query" focusing the new
 * tab's editor) is kept here and taken when the menu closes instead.
 */
let pending: (() => void) | null = null;

/** A menu is open (it would trap the focus). */
export function menuOpen(): boolean {
  return document.querySelector('[role="menu"]') !== null;
}

/** Runs `focus` now, or when the open menu closes. */
export function focusOrWhenMenuCloses(focus: () => void): void {
  if (menuOpen()) pending = focus;
  else focus();
}

/** For menus' `onCloseAutoFocus`: a pending request gets the focus instead of the trigger. */
export function takePendingFocus(event: Event): void {
  const focus = pending;
  pending = null;
  if (!focus) return;
  event.preventDefault();
  focus();
}
