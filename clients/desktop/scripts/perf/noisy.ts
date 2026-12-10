// Metrics whose median moved more than 10% between baseline runs on an
// unchanged tree: each result marks them `noisy` with the reason, and a
// comparison reads them as indicative only.
// A pattern matches `<name>@<scale>` (`@-` for a metric without a scale),
// since a metric can be stable at one scale and noisy at another.
// Decided on three runs of the unchanged tree (commit 11fb8220, see
// docs/baselines/perf-campaign/desktop-README.md): a timing by its
// calibrated spread, anything else by its raw spread. Counts of renders,
// commits, invokes, bytes, rows and DOM nodes were identical in all three.
// The invalidate.* and ipc.*_per_invalidate metrics changed meaning at
// commit fef15cd6 and were decided again on two full runs of that commit.

export const NOISY: [RegExp, string][] = [
  [/^selection\.down100\.longtasks\.count@1000$/, "1 000-row tasks sit near the 50 ms long-task threshold, so the count flips with host load; 354.7% raw spread over 3 runs"],
  [/^selection\.down100\.longtasks\.total@1000$/, "1 000-row tasks sit near the 50 ms long-task threshold, so the count flips with host load; 273.7% calibrated spread over 3 runs"],
  [/^selection\.down\.cursor_frame@50000$/, "3 sample(s): the 50 000-row gestures run on one page; 104.4% calibrated spread over 3 runs"],
  [/^selection\.down\.reader_shown@50000$/, "3 sample(s): the 50 000-row gestures run on one page; 103.5% calibrated spread over 3 runs"],
  [/^selection\.down3\.style@50000$/, "1 sample(s): the 50 000-row gestures run on one page; 103.4% calibrated spread over 3 runs"],
  [/^selection\.down3\.wall@50000$/, "1 sample(s): the 50 000-row gestures run on one page; 101.0% calibrated spread over 3 runs"],
  [/^selection\.down3\.longtasks\.total@50000$/, "1 sample(s): the 50 000-row gestures run on one page; 100.6% calibrated spread over 3 runs"],
  [/^calibration@1000$/, "measures the host's load by design; 79.1% raw spread over 3 runs"],
  [/^selection\.up\.cursor_frame@50000$/, "2 sample(s): the 50 000-row gestures run on one page; 78.8% calibrated spread over 3 runs"],
  [/^selection\.up\.reader_shown@50000$/, "2 sample(s): the 50 000-row gestures run on one page; 75.4% calibrated spread over 3 runs"],
  [/^calibration@10000$/, "measures the host's load by design; 74.6% raw spread over 3 runs"],
  [/^selection\.fixture_invoke_per_move@50000$/, "a fraction of a millisecond, at the browser timer's 0.1 ms resolution; 69.9% calibrated spread over 3 runs"],
  [/^selection\.down3\.layout@50000$/, "1 sample(s): the 50 000-row gestures run on one page; 67.6% calibrated spread over 3 runs"],
  [/^startup\.fixture_invoke@1000$/, "timing on a shared host whose load moved within and between runs; 67.3% calibrated spread over 3 runs"],
  [/^startup\.longtasks\.count@1000$/, "1 000-row tasks sit near the 50 ms long-task threshold, so the count flips with host load; 66.7% raw spread over 3 runs"],
  [/^selection\.down3\.script@50000$/, "1 sample(s): the 50 000-row gestures run on one page; 61.7% calibrated spread over 3 runs"],
  [/^startup\.fixture_gen@1000$/, "timing on a shared host whose load moved within and between runs; 60.6% calibrated spread over 3 runs"],
  [/^startup\.longtasks\.total@1000$/, "1 000-row tasks sit near the 50 ms long-task threshold, so the count flips with host load; 59.8% calibrated spread over 3 runs"],
  [/^selection\.fixture_invoke_per_move@10000$/, "a fraction of a millisecond, at the browser timer's 0.1 ms resolution; 43.3% calibrated spread over 3 runs"],
  [/^startup\.first_row_dom@1000$/, "timing on a shared host whose load moved within and between runs; 42.1% calibrated spread over 3 runs"],
  [/^selection\.burst10\.reader_shown@10000$/, "timing on a shared host whose load moved within and between runs; 40.8% calibrated spread over 3 runs"],
  [/^selection\.burst10\.after_last_key@10000$/, "timing on a shared host whose load moved within and between runs; 40.8% calibrated spread over 3 runs"],
  [/^startup\.layout@10000$/, "timing on a shared host whose load moved within and between runs; 35.0% calibrated spread over 3 runs"],
  [/^startup\.fixture_gen@50000$/, "timing on a shared host whose load moved within and between runs; 33.2% calibrated spread over 3 runs"],
  [/^startup\.fcp@10000$/, "timing on a shared host whose load moved within and between runs; 31.9% calibrated spread over 3 runs"],
  [/^startup\.first_row_dom@10000$/, "timing on a shared host whose load moved within and between runs; 31.6% calibrated spread over 3 runs"],
  [/^startup\.first_row_paint@1000$/, "timing on a shared host whose load moved within and between runs; 31.3% calibrated spread over 3 runs"],
  [/^startup\.interactive@1000$/, "timing on a shared host whose load moved within and between runs; 31.3% calibrated spread over 3 runs"],
  [/^startup\.script@10000$/, "timing on a shared host whose load moved within and between runs; 31.0% calibrated spread over 3 runs"],
  [/^calibration@50000$/, "measures the host's load by design; 27.5% raw spread over 3 runs"],
  [/^startup\.style@50000$/, "timing on a shared host whose load moved within and between runs; 25.9% calibrated spread over 3 runs"],
  [/^selection\.down\.reader_shown@10000$/, "timing on a shared host whose load moved within and between runs; 25.3% calibrated spread over 3 runs"],
  [/^selection\.down10\.layout@10000$/, "timing on a shared host whose load moved within and between runs; 24.8% calibrated spread over 3 runs"],
  [/^jump\.G\.cursor_frame@10000$/, "timing on a shared host whose load moved within and between runs; 24.6% calibrated spread over 3 runs"],
  [/^startup\.longtasks\.total@10000$/, "timing on a shared host whose load moved within and between runs; 24.0% calibrated spread over 3 runs"],
  [/^selection\.down\.cursor_frame@10000$/, "timing on a shared host whose load moved within and between runs; 23.0% calibrated spread over 3 runs"],
  [/^startup\.first_row_paint@10000$/, "timing on a shared host whose load moved within and between runs; 22.7% calibrated spread over 3 runs"],
  [/^startup\.interactive@10000$/, "timing on a shared host whose load moved within and between runs; 22.7% calibrated spread over 3 runs"],
  [/^startup\.task@10000$/, "timing on a shared host whose load moved within and between runs; 21.9% calibrated spread over 3 runs"],
  [/^selection\.first_j\.reader_shown@10000$/, "timing on a shared host whose load moved within and between runs; 21.8% calibrated spread over 3 runs"],
  [/^selection\.down10\.script@10000$/, "timing on a shared host whose load moved within and between runs; 21.6% calibrated spread over 3 runs"],
  [/^selection\.first_j\.cursor_frame@10000$/, "timing on a shared host whose load moved within and between runs; 21.1% calibrated spread over 3 runs"],
  [/^startup\.fixture_invoke@50000$/, "timing on a shared host whose load moved within and between runs; 20.7% calibrated spread over 3 runs"],
  [/^selection\.fixture_invoke_per_move@1000$/, "a fraction of a millisecond, at the browser timer's 0.1 ms resolution; 19.4% calibrated spread over 3 runs"],
  [/^startup\.fcp@50000$/, "timing on a shared host whose load moved within and between runs; 19.3% calibrated spread over 3 runs"],
  [/^selection\.down10\.longtasks\.total@10000$/, "timing on a shared host whose load moved within and between runs; 18.4% calibrated spread over 3 runs"],
  [/^selection\.down10\.wall@10000$/, "timing on a shared host whose load moved within and between runs; 18.4% calibrated spread over 3 runs"],
  [/^selection\.down10\.style@10000$/, "timing on a shared host whose load moved within and between runs; 18.2% calibrated spread over 3 runs"],
  [/^invalidate\.consistent@1000$/, "timing on a shared host whose load moved within and between runs; 15.1% calibrated spread over 2 runs of commit fef15cd6"],
  [/^startup\.layout@50000$/, "timing on a shared host whose load moved within and between runs; 17.7% calibrated spread over 3 runs"],
  [/^selection\.down100\.layout@1000$/, "timing on a shared host whose load moved within and between runs; 17.6% calibrated spread over 3 runs"],
  [/^jump\.G\.reader_shown@50000$/, "1 sample(s): the 50 000-row gestures run on one page; 17.1% calibrated spread over 3 runs"],
  [/^selection\.down3\.longtasks\.count@50000$/, "1 sample(s): the 50 000-row gestures run on one page; 16.7% raw spread over 3 runs"],
  [/^jump\.G\.cursor_frame@50000$/, "1 sample(s): the 50 000-row gestures run on one page; 16.6% calibrated spread over 3 runs"],
  [/^jump\.G\.reader_shown@10000$/, "timing on a shared host whose load moved within and between runs; 16.5% calibrated spread over 3 runs"],
  [/^selection\.up\.reader_shown@10000$/, "timing on a shared host whose load moved within and between runs; 14.9% calibrated spread over 3 runs"],
  [/^startup\.fcp@1000$/, "timing on a shared host whose load moved within and between runs; 14.1% calibrated spread over 3 runs"],
  [/^selection\.first_j\.cursor_frame@1000$/, "timing on a shared host whose load moved within and between runs; 13.5% calibrated spread over 3 runs"],
  [/^startup\.fixture_invoke@10000$/, "timing on a shared host whose load moved within and between runs; 13.5% calibrated spread over 3 runs"],
  [/^jump\.gg\.cursor_frame@10000$/, "timing on a shared host whose load moved within and between runs; 12.6% calibrated spread over 3 runs"],
  [/^startup\.fixture_gen@10000$/, "timing on a shared host whose load moved within and between runs; 11.9% calibrated spread over 3 runs"],
  [/^selection\.down\.cursor_frame@1000$/, "timing on a shared host whose load moved within and between runs; 11.3% calibrated spread over 3 runs"],
  [/^selection\.up\.cursor_frame@1000$/, "timing on a shared host whose load moved within and between runs; 11.0% calibrated spread over 3 runs"],
  [/^selection\.down\.reader_shown@1000$/, "timing on a shared host whose load moved within and between runs; 10.9% calibrated spread over 3 runs"],
  [/^jump\.gg\.reader_shown@10000$/, "timing on a shared host whose load moved within and between runs; 10.3% calibrated spread over 3 runs"],
];

/** Why `m` is noisy, or undefined when it is not. */
export function noisyReason(m: { name: string; scale: number | null }): string | undefined {
  const key = `${m.name}@${m.scale ?? "-"}`;
  return NOISY.find(([re]) => re.test(key))?.[1];
}
