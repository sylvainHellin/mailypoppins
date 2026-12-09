// The result file's shape and the statistics every metric reports.

export type Sampled = { name: string; scale: number | null; unit: string; p50: number; p95: number | null; n: number; noisy?: string };
export type Single = { name: string; scale: number | null; unit: string; value: number; noisy?: string };
export type Metric = Sampled | Single;

export type Result = {
  harness: string;
  started: string;
  git: { sha: string; dirty: boolean };
  machine: { host: string; cpus: string; cores: number; memory_gb: number; load_avg: number[]; node: string; browser: string };
  /** Metrics measured but with no other form than a breakdown, such as the commands of a move. */
  details: Record<string, unknown>;
  /** What could not be measured, with why, by metric group and scale. */
  failures: { group: string; scale: number | null; reason: string }[];
  metrics: Metric[];
};

/** The q-quantile by linear interpolation between closest ranks. */
export function quantile(sorted: number[], q: number): number {
  if (sorted.length === 0) return NaN;
  const at = (sorted.length - 1) * q;
  const lo = Math.floor(at);
  const hi = Math.ceil(at);
  return sorted[lo] + (sorted[hi] - sorted[lo]) * (at - lo);
}

const round = (v: number) => (Math.abs(v) >= 100 ? Math.round(v * 10) / 10 : Math.round(v * 1000) / 1000);

/** Median and, from 5 samples on, the 95th percentile of the samples. */
export function sampled(name: string, scale: number | null, unit: string, samples: number[]): Sampled {
  const s = samples.filter((v) => Number.isFinite(v)).sort((a, b) => a - b);
  return { name, scale, unit, p50: round(quantile(s, 0.5)), p95: s.length >= 5 ? round(quantile(s, 0.95)) : null, n: s.length };
}

export function single(name: string, scale: number | null, unit: string, value: number): Single {
  return { name, scale, unit, value: round(value) };
}

/** The number a comparison reads: the median, or the value. */
export const headline = (m: Metric): number => ("p50" in m ? m.p50 : m.value);

export const metricKey = (m: { name: string; scale: number | null }) => `${m.name}@${m.scale ?? "-"}`;

/**
 * A timing in units of the run's calibration workload at the same scale
 * (`calibration`, see run.ts), which takes out the CPU share the host gave
 * the run; null for a metric that is not a timing or a result without the
 * calibration.
 */
export function calibrated(r: Result, m: Metric): number | null {
  if (m.unit !== "ms" || m.name === "calibration") return null;
  const cal = r.metrics.find((c) => c.name === "calibration" && c.scale === m.scale);
  return cal && headline(cal) > 0 ? headline(m) / headline(cal) : null;
}
