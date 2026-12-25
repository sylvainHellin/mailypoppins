/**
 * The id of one request, so that sending it again is the same request: `mp-` and 32 hex digits, as mp-core's
 * `request_id::mint`. getRandomValues, since the browser preview is served over plain http on the tailnet, which is
 * no secure context and has no randomUUID.
 */
export function mintRequestId(): string {
  const hex = Array.from(crypto.getRandomValues(new Uint8Array(16)), (b) => b.toString(16).padStart(2, "0")).join("");
  return `mp-${hex}`;
}
