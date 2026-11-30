// The browser preview's reader document (src/fixture/preview.ts): the policy
// and the bridge it reads out of the Rust sources at import, so a rename
// there fails here rather than in the first preview someone opens.

import { afterEach, describe, expect, it, vi } from "vitest";

afterEach(() => vi.restoreAllMocks());

function text(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result));
    reader.onerror = () => reject(reader.error);
    reader.readAsText(blob);
  });
}

describe("the preview's reader frame", () => {
  it("serves a rendition under the strict policy plus a nonce, with the bridge under that nonce", async () => {
    const blobs: Blob[] = [];
    URL.createObjectURL = vi.fn((blob: Blob) => `blob:preview/${blobs.push(blob)}`);
    const { readerSrc } = await import("@/fixture/preview");

    expect(readerSrc("mpmsg://localhost/work/1001")).toBe("blob:preview/1");
    const html = await text(blobs[0]);
    const m = /<meta http-equiv="Content-Security-Policy" content="([^"]*); script-src 'nonce-([0-9a-f]{32})'"><script nonce="([0-9a-f]{32})">\(function\(\)\{/.exec(html);
    expect(m, html.slice(0, 400)).not.toBeNull();
    const [, policy, nonce, scriptNonce] = m as RegExpExecArray;
    expect(scriptNonce).toBe(nonce);
    // The strict policy: fixture mode keeps it whatever `[reader] remote_images` says.
    expect(policy.startsWith("default-src 'none'; ")).toBe(true);
    expect(policy).toContain("img-src data:;");
    expect(policy).not.toContain("https:");
    expect(policy).not.toContain("script-src");
  });
});
