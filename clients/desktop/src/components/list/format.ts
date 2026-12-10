// Display helpers for list rows; pure, so rows stay pure. A sender's name
// and address are read in `@/lib/mailbox`.

const sameDay = (a: Date, b: Date) =>
  a.getFullYear() === b.getFullYear() && a.getMonth() === b.getMonth() && a.getDate() === b.getDate();

// Building an `Intl` formatter costs far more than formatting with one, and
// `toLocaleTimeString` with options builds one per call: a list of a few
// dozen rows spent 17 to 145 ms on it at startup. The three formatters are
// built once, in UTC, and each call hands them the local wall clock as a UTC
// instant: a formatter fixes its time zone when it is built, while `getHours`
// and the like read the zone of the moment, so the times follow a time zone
// change (a laptop that travels) without rebuilding anything. The locale is
// the default one, fixed for the page's life as the browser fixes it.
const formatter = (o: Intl.DateTimeFormatOptions) => {
  let f: Intl.DateTimeFormat | undefined;
  return (wall: number) => (f ??= new Intl.DateTimeFormat(undefined, { ...o, timeZone: "UTC" })).format(wall);
};
const time = formatter({ hour: "2-digit", minute: "2-digit" });
const dayMonth = formatter({ day: "numeric", month: "short" });
const dayMonthYear = formatter({ day: "numeric", month: "short", year: "numeric" });

/**
 * `date_sort` is the UTC sort key (`2026-09-29T09:12:00`): today shows the
 * time, this year the day and month, older mail the year too.
 */
export function shortDate(dateSort: string, now: Date = new Date()): string {
  if (!dateSort) return "";
  const d = new Date(/[zZ]|[+-]\d\d:?\d\d$/.test(dateSort) ? dateSort : `${dateSort}Z`);
  if (Number.isNaN(d.getTime())) return "";
  const y = d.getFullYear();
  let wall = Date.UTC(y, d.getMonth(), d.getDate(), d.getHours(), d.getMinutes(), d.getSeconds());
  // `Date.UTC` reads the years 0 to 99 as 1900 to 1999.
  if (y >= 0 && y < 100) wall = new Date(wall).setUTCFullYear(y);
  if (sameDay(d, now)) return time(wall);
  if (d.getFullYear() === now.getFullYear()) return dayMonth(wall);
  return dayMonthYear(wall);
}

export function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(0)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}
