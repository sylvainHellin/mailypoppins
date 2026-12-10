// Display helpers for list rows; pure, so rows stay pure. A sender's name
// and address are read in `@/lib/mailbox`.

const sameDay = (a: Date, b: Date) =>
  a.getFullYear() === b.getFullYear() && a.getMonth() === b.getMonth() && a.getDate() === b.getDate();

// Building an `Intl` formatter costs far more than formatting with one, and
// `toLocaleTimeString` with options builds one per call, about 0.1 ms per
// date once the locale data is loaded. The three formatters are
// built once, in UTC, and each call hands them the local wall clock as a UTC
// instant: a formatter fixes its time zone when it is built, while `getHours`
// and the like read the zone of the moment, so the times follow a time zone
// change (a laptop that travels) without rebuilding anything. The locale is
// the default one, fixed for the page's life as the browser fixes it.
//
// The shift is exact only for a calendar whose day is the Gregorian civil
// day: an astronomical one (islamic, chinese, dangi) dates the instant, so a
// UTC formatter fed the wall clock can land on another day. Only the
// calendars `format.test.ts` compares reuse the formatter; any other takes
// the per-call path, which reads the zone of the moment itself.
const REUSABLE = new Set(["gregory", "buddhist", "japanese"]);

const formatter = (locale: string | undefined, o: Intl.DateTimeFormatOptions, perCall: (d: Date) => string) => {
  let f: Intl.DateTimeFormat | undefined;
  let reuse = false;
  return (d: Date, wall: number) => {
    if (!f) {
      f = new Intl.DateTimeFormat(locale, { ...o, timeZone: "UTC" });
      reuse = REUSABLE.has(f.resolvedOptions().calendar);
    }
    return reuse ? f.format(wall) : perCall(d);
  };
};

/** {@link shortDate} in `locale`, the default one when unset; tests name one. */
export function shortDateIn(locale?: string): (dateSort: string, now?: Date) => string {
  const t: Intl.DateTimeFormatOptions = { hour: "2-digit", minute: "2-digit" };
  const dm: Intl.DateTimeFormatOptions = { day: "numeric", month: "short" };
  const dmy: Intl.DateTimeFormatOptions = { ...dm, year: "numeric" };
  const time = formatter(locale, t, (d) => d.toLocaleTimeString(locale, t));
  const dayMonth = formatter(locale, dm, (d) => d.toLocaleDateString(locale, dm));
  const dayMonthYear = formatter(locale, dmy, (d) => d.toLocaleDateString(locale, dmy));
  return (dateSort, now = new Date()) => {
    if (!dateSort) return "";
    const d = new Date(/[zZ]|[+-]\d\d:?\d\d$/.test(dateSort) ? dateSort : `${dateSort}Z`);
    if (Number.isNaN(d.getTime())) return "";
    const y = d.getFullYear();
    let wall = Date.UTC(y, d.getMonth(), d.getDate(), d.getHours(), d.getMinutes(), d.getSeconds());
    // `Date.UTC` reads the years 0 to 99 as 1900 to 1999.
    if (y >= 0 && y < 100) wall = new Date(wall).setUTCFullYear(y);
    if (sameDay(d, now)) return time(d, wall);
    if (d.getFullYear() === now.getFullYear()) return dayMonth(d, wall);
    return dayMonthYear(d, wall);
  };
}

/**
 * `date_sort` is the UTC sort key (`2026-09-29T09:12:00`): today shows the
 * time, this year the day and month, older mail the year too.
 */
export const shortDate = shortDateIn();

export function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(0)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}
