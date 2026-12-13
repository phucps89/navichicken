/**
 * Writes text that is still being produced (e.g. formatted by the backend)
 * to the clipboard. WebKit lets a page write the clipboard only during the
 * user's gesture: a `ClipboardItem` holding the pending text is accepted
 * then, while `writeText` after an `await` may be refused. Rejects when the
 * text fails (the clipboard is left as it was).
 */
export function writeClipboardLater(text: Promise<string>): Promise<void> {
  const Item = (globalThis as { ClipboardItem?: typeof ClipboardItem }).ClipboardItem;
  if (Item && typeof navigator.clipboard?.write === "function") {
    return navigator.clipboard.write([new Item({ "text/plain": text.then((t) => new Blob([t], { type: "text/plain" })) })]);
  }
  return text.then((t) => navigator.clipboard.writeText(t));
}
