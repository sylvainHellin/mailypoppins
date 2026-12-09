// Metrics whose median moved more than 10% between baseline runs on an
// unchanged tree: each result marks them `noisy` with the reason, and a
// comparison reads them as indicative only.

export const NOISY: [RegExp, string][] = [];
