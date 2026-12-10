// How the reused reader frame moves to the next message's document.
//
// Setting an iframe's `src` once its document loaded is a navigation that
// adds a history entry, so a frame kept from message to message would leave
// one entry per message, and Back (Alt+Left, a mouse's back button, a swipe)
// would take the frame to an earlier message while the list shows another.
// `location.replace` replaces the entry instead. It is one of the two members
// of a cross-origin `Location` a parent may use (the other being the `href`
// setter), so it works on the sandboxed frame's opaque origin without
// loosening the sandbox: the navigation is the parent's, and the frame's next
// document gets the same sandbox flags, referrer policy and response CSP as
// one its `src` loads.

/**
 * Load `src` in `frame` in place of its current document, adding no history
 * entry; false when the frame has no browsing context to navigate.
 */
export function replaceFrameDocument(frame: HTMLIFrameElement, src: string): boolean {
  const w = frame.contentWindow;
  if (!w) return false;
  w.location.replace(src);
  return true;
}
