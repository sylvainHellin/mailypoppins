import { afterEach, describe, expect, it } from "vitest";
import { shortDate, shortDateIn } from "./format";

// The implementation before the formatters were cached, kept as the oracle:
// every call builds its formatter, so it reads the time zone of the moment.
function oracle(dateSort: string, now: Date = new Date(), locale?: string): string {
  if (!dateSort) return "";
  const d = new Date(/[zZ]|[+-]\d\d:?\d\d$/.test(dateSort) ? dateSort : `${dateSort}Z`);
  if (Number.isNaN(d.getTime())) return "";
  const same = d.getFullYear() === now.getFullYear() && d.getMonth() === now.getMonth() && d.getDate() === now.getDate();
  if (same) return d.toLocaleTimeString(locale, { hour: "2-digit", minute: "2-digit" });
  if (d.getFullYear() === now.getFullYear()) return d.toLocaleDateString(locale, { day: "numeric", month: "short" });
  return d.toLocaleDateString(locale, { day: "numeric", month: "short", year: "numeric" });
}

const pad = (n: number) => String(n).padStart(2, "0");
const sortKey = (t: number) => {
  const d = new Date(t);
  return `${d.getUTCFullYear()}-${pad(d.getUTCMonth() + 1)}-${pad(d.getUTCDate())}T${pad(d.getUTCHours())}:${pad(d.getUTCMinutes())}:${pad(d.getUTCSeconds())}`;
};

const HOUR = 3_600_000;
// Instants "now" stands at: mid-year, just after a local midnight, New
// Year's Eve and New Year's Day, a DST change day.
const NOWS = [Date.UTC(2026, 5, 15, 12, 0), Date.UTC(2026, 5, 15, 22, 30), Date.UTC(2026, 11, 31, 23, 10), Date.UTC(2027, 0, 1, 0, 20), Date.UTC(2026, 2, 29, 1, 30)];

/** Dates around each "now": the same day either side of midnight, the same year, the year boundary, other years. */
function cases(): { key: string; now: Date }[] {
  const out: { key: string; now: Date }[] = [];
  const offsets = [0, -0.5, 0.5, -1, 1, -6, 6, -11.9, 11.9, -12.1, 12.1, -23.9, 23.9, -24, -25, -48, -24 * 30, -24 * 180, -24 * 364, -24 * 366, -24 * 400, -24 * 365 * 3];
  for (const n of NOWS) {
    for (const h of offsets) out.push({ key: sortKey(n + h * HOUR), now: new Date(n) });
    // Each hour of the day before and after, which crosses midnight in every zone.
    for (let h = -36; h <= 36; h++) out.push({ key: sortKey(n + h * HOUR + 7 * 60_000), now: new Date(n) });
  }
  // The other spellings `date_sort` may carry, and none at all.
  out.push({ key: "2026-12-31T23:30:00Z", now: new Date(NOWS[2]) }, { key: "2026-12-31T23:30:00+02:00", now: new Date(NOWS[2]) }, { key: "2026-12-31T23:30:00-0500", now: new Date(NOWS[2]) });
  out.push({ key: "", now: new Date(NOWS[0]) }, { key: "not a date", now: new Date(NOWS[0]) });
  // Years `Date.UTC` would read as 19xx, and the epoch.
  out.push({ key: "0050-03-01T10:00:00", now: new Date(NOWS[0]) }, { key: "0099-12-31T23:30:00", now: new Date(NOWS[0]) }, { key: "1970-01-01T00:00:00", now: new Date(NOWS[0]) });
  return out;
}

const ZONES = ["Europe/Berlin", "America/Los_Angeles", "Asia/Kolkata", "Pacific/Chatham", "UTC", "Pacific/Kiritimati"];

describe("shortDate", () => {
  afterEach(() => {
    process.env.TZ = "Europe/Berlin";
  });

  it("returns what a formatter built per call returns, in every zone", () => {
    for (const tz of ZONES) {
      process.env.TZ = tz;
      for (const { key, now } of cases()) expect(`${tz} ${key}: ${shortDate(key, now)}`).toBe(`${tz} ${key}: ${oracle(key, now)}`);
    }
  });

  it("returns the per-call output in other calendars and numbering systems, astronomical ones included", () => {
    // The Gregorian-based calendars reuse the UTC formatters; the others,
    // whose day the instant itself may move (islamic, chinese, dangi), must
    // still match the per-call output.
    const locales = ["en-US", "de-DE", "ar-EG", "th-TH", "ja-JP-u-ca-japanese", "ar-u-ca-islamic", "zh-u-ca-chinese", "ko-u-ca-dangi", "fa-IR", "he-IL-u-ca-hebrew"];
    for (const locale of locales) {
      const fmt = shortDateIn(locale);
      for (const tz of [...ZONES, "Asia/Kathmandu"]) {
        process.env.TZ = tz;
        for (const { key, now } of cases()) expect(`${locale} ${tz} ${key}: ${fmt(key, now)}`).toBe(`${locale} ${tz} ${key}: ${oracle(key, now, locale)}`);
      }
    }
    // The instant the review found: 30 Rajab per call, 1 Sha'ban through a UTC formatter.
    process.env.TZ = "Asia/Kathmandu";
    const now = new Date(NOWS[0]);
    expect(shortDateIn("ar-u-ca-islamic")("2026-01-18T18:43:00", now)).toBe(oracle("2026-01-18T18:43:00", now, "ar-u-ca-islamic"));
  });

  it("follows a time zone change while the app runs", () => {
    const now = new Date(NOWS[0]);
    const key = sortKey(NOWS[0] - 2 * HOUR);
    process.env.TZ = "Europe/Berlin";
    // Warm whatever the implementation caches, in each branch.
    const berlin = [shortDate(key, now), shortDate(sortKey(NOWS[0] - 24 * 30 * HOUR), now), shortDate(sortKey(NOWS[0] - 24 * 400 * HOUR), now)];
    expect(berlin).toEqual([oracle(key, now), oracle(sortKey(NOWS[0] - 24 * 30 * HOUR), now), oracle(sortKey(NOWS[0] - 24 * 400 * HOUR), now)]);
    process.env.TZ = "America/Los_Angeles";
    expect(shortDate(key, now)).toBe(oracle(key, now));
    expect(shortDate(key, now)).not.toBe(berlin[0]);
    // A date that is the same day in one zone and the day before in another.
    const late = sortKey(Date.UTC(2026, 5, 15, 3, 0));
    expect(shortDate(late, now)).toBe(oracle(late, now));
    process.env.TZ = "Asia/Kolkata";
    for (const { key: k, now: n } of cases()) expect(shortDate(k, n)).toBe(oracle(k, n));
  });
});
