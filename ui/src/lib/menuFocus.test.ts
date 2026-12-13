import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { focusOrWhenMenuCloses, PENDING_FOCUS_MS, takePendingFocus } from "./menuFocus";

let menu: HTMLElement;

beforeEach(() => {
  menu = document.createElement("div");
  menu.setAttribute("role", "menu");
  document.body.append(menu);
});

afterEach(() => {
  menu.remove();
  takePendingFocus(new Event("x", { cancelable: true }));
  vi.useRealTimers();
});

const closeEvent = () => new Event("focusScope.autoFocusOnUnmount", { cancelable: true });

describe("menuFocus", () => {
  it("focuses at once when no menu is open", () => {
    menu.remove();
    const focus = vi.fn(() => true);
    focusOrWhenMenuCloses(focus);
    expect(focus).toHaveBeenCalledOnce();
  });

  it("hands the focus to the request when the menu closes, once", () => {
    const focus = vi.fn(() => true);
    focusOrWhenMenuCloses(focus);
    expect(focus).not.toHaveBeenCalled();
    const event = closeEvent();
    takePendingFocus(event);
    expect(focus).toHaveBeenCalledOnce();
    expect(event.defaultPrevented).toBe(true);
    // An unrelated menu's close later: nothing pending any more.
    const later = closeEvent();
    takePendingFocus(later);
    expect(focus).toHaveBeenCalledOnce();
    expect(later.defaultPrevented).toBe(false);
  });

  it("a request expires, so it cannot steal the focus on a later menu's close", () => {
    vi.useFakeTimers();
    const focus = vi.fn(() => true);
    focusOrWhenMenuCloses(focus);
    vi.advanceTimersByTime(PENDING_FOCUS_MS + 1);
    const event = closeEvent();
    takePendingFocus(event);
    expect(focus).not.toHaveBeenCalled();
    expect(event.defaultPrevented).toBe(false);
  });

  it("a request that no longer wants the focus leaves it to the menu", () => {
    const focus = vi.fn(() => false);
    focusOrWhenMenuCloses(focus);
    const event = closeEvent();
    takePendingFocus(event);
    expect(focus).toHaveBeenCalledOnce();
    expect(event.defaultPrevented).toBe(false);
  });

  it("a newer request replaces an older one", () => {
    const first = vi.fn(() => true);
    const second = vi.fn(() => true);
    focusOrWhenMenuCloses(first);
    focusOrWhenMenuCloses(second);
    takePendingFocus(closeEvent());
    expect(first).not.toHaveBeenCalled();
    expect(second).toHaveBeenCalledOnce();
  });
});
