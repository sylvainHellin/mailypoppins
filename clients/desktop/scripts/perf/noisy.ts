// Metrics whose median moved more than 10% between baseline runs on an
// unchanged tree: each result marks them `noisy` with the reason, and a
// comparison reads them as indicative only.
// A pattern matches `<name>@<scale>` (`@-` for a metric without a scale),
// since a metric can be stable at one scale and noisy at another.

export const NOISY: [RegExp, string][] = [];

/** Why `m` is noisy, or undefined when it is not. */
export function noisyReason(m: { name: string; scale: number | null }): string | undefined {
  const key = `${m.name}@${m.scale ?? "-"}`;
  return NOISY.find(([re]) => re.test(key))?.[1];
}
