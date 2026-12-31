// Every number, amount, date and time the desk shows. Amounts and energy arrive as decimal text and
// are formatted as text: nothing here passes through a binary float. A time is shown in the zone the
// estate names.
import { lang, t } from "./words.ts";

let zone = "Europe/Berlin";
export const setZone = (named: string) => {
  zone = named;
  made.clear();
};

/** The zone billing counts its months in; the desk may tell the time in another. */
let billing = zone;
export const setBillingZone = (named: string) => {
  billing = named;
};

const locale = () => (lang === "de" ? "de-DE" : "en-GB");
/** A narrow no-break space keeps a unit beside its value. */
const thin = "\u202f";
const made = new Map<string, Intl.NumberFormat | Intl.DateTimeFormat>();

function numbers(options: Intl.NumberFormatOptions) {
  const key = locale() + JSON.stringify(options);
  const format = (made.get(key) as Intl.NumberFormat | undefined) ?? new Intl.NumberFormat(locale(), options);
  made.set(key, format);
  return format;
}
function dates(options: Intl.DateTimeFormatOptions) {
  const key = locale() + JSON.stringify(options);
  const format =
    (made.get(key) as Intl.DateTimeFormat | undefined) ??
    new Intl.DateTimeFormat(locale(), { timeZone: zone, ...options });
  made.set(key, format);
  return format;
}

const DECIMAL = /^[+-]?\d+(\.\d+)?$/;
/** Text that is no plain decimal is shown as it came. */
function decimal(text: string, options: Intl.NumberFormatOptions) {
  if (!DECIMAL.test(text)) return text;
  return numbers(options)
    .format(text as Intl.StringNumericLiteral)
    .replace("-", "\u2212");
}

export const count = (n: number) => numbers({}).format(n);
/** `12.5` as `12,5 kWh`: every digit that was sent, and none more. */
export const quantity = (text: string, unit: string) =>
  `${decimal(text, { maximumFractionDigits: 20 })}${thin}${unit}`;
export const percent = (text: string | null) => (text === null ? "–" : quantity(text, "%"));
/** An amount with at least the currency's two decimals. */
export const money = (text: string, currency = "EUR") => {
  if (!/^[A-Z]{3}$/.test(currency)) return `${text} ${currency}`;
  return decimal(text, { style: "currency", currency, minimumFractionDigits: 2, maximumFractionDigits: 20 });
};
/** `85.78 EUR`, as a document states its total. */
export const total = (text: string) => {
  const [amount = "", currency = ""] = text.split(" ");
  return /^-?[0-9]+(\.[0-9]+)?$/.test(amount) && currency ? money(amount, currency) : text;
};
/** What a person typed (`5,00`) as the decimal text the API takes. */
export const typed = (text: string) => text.trim().replace(",", ".");

const day = () => ({ day: "2-digit", month: lang === "de" ? "2-digit" : "short", year: "numeric" }) as const;
const time = { hour: "2-digit", minute: "2-digit" } as const;

export const instant = (at: string) => dates({ ...day(), ...time }).format(new Date(at));
export const exact = (at: string) =>
  dates({ ...day(), ...time, second: "2-digit", timeZoneName: "short" }).format(new Date(at));
export const clock = (at: string, seconds = false) =>
  dates(seconds ? { ...time, second: "2-digit" } : time).format(new Date(at));
export const today = (at: string) =>
  dates({ weekday: "long", day: "numeric", month: "long", year: "numeric" }).format(new Date(at));

/** A calendar day, `2026-01-15`; it has no zone. */
export const date = (iso: string) =>
  dates({ ...day(), timeZone: "UTC" }).format(new Date(`${iso}T12:00:00Z`));
export const weekday = (iso: string) =>
  dates({ weekday: "short", timeZone: "UTC" }).format(new Date(`${iso}T12:00:00Z`));
/** A month, `2026-01`. */
export const month = (period: string) =>
  dates({ month: "long", year: "numeric", timeZone: "UTC" }).format(new Date(`${period}-15T12:00:00Z`));

/** How long ago, for less than a day; a time ahead of the clock says so. */
export function ago(at: string, now: string): string | undefined {
  const minutes = Math.floor((Date.parse(now) - Date.parse(at)) / 60_000);
  if (Number.isNaN(minutes) || minutes >= 1440) return undefined;
  // Another clock runs ahead of this one: the instant alone says enough.
  if (minutes < -1) return undefined;
  if (minutes < 1) return t.time.now;
  return t.time.ago(minutes < 60 ? `${minutes}${thin}min` : `${Math.floor(minutes / 60)}${thin}h`);
}
/** How long until, `27 min` or `1 h 5 min`. */
export function left(until: string, now: string): string {
  const minutes = Math.max(0, Math.ceil((Date.parse(until) - Date.parse(now)) / 60_000));
  const hours = Math.floor(minutes / 60);
  return hours ? `${hours}${thin}h ${minutes % 60}${thin}min` : `${minutes}${thin}min`;
}
/** Seconds between two instants, to the millisecond. */
export function elapsed(from: string, to: string): string | undefined {
  const ms = Date.parse(to) - Date.parse(from);
  return ms < 0 ? undefined : `${numbers({ maximumFractionDigits: 3 }).format(ms / 1000)}${thin}s`;
}
/** Whole years since a day. */
export function years(since: string, now: string): number {
  const months = (iso: string) =>
    Number(iso.slice(0, 4)) * 372 + Number(iso.slice(5, 7)) * 31 + Number(iso.slice(8, 10));
  return Math.max(0, Math.floor((months(now) - months(since)) / 372));
}
/** The day `back` days before `now` in the desk's zone, as a date field takes it. */
export function daysAgo(back: number, now = new Date()): string {
  const parts = new Intl.DateTimeFormat("en", {
    timeZone: zone,
    year: "numeric",
    month: "numeric",
    day: "numeric",
  });
  const of = (type: string) => Number(parts.formatToParts(now).find((part) => part.type === type)?.value);
  return new Date(Date.UTC(of("year"), of("month") - 1, of("day") - back)).toISOString().slice(0, 10);
}
/** The month before the one `now` lies in, in the billing zone, as a bill counts it. */
export function lastMonth(now = new Date()): string {
  const parts = new Intl.DateTimeFormat("en", { timeZone: billing, year: "numeric", month: "numeric" });
  const of = (type: string) => Number(parts.formatToParts(now).find((part) => part.type === type)?.value);
  return new Date(Date.UTC(of("year"), of("month") - 2, 1)).toISOString().slice(0, 7);
}
/** An instant as a `datetime-local` field takes it, in the desk's zone. */
export const localOf = (at: string) =>
  new Intl.DateTimeFormat("sv-SE", { timeZone: zone, dateStyle: "short", timeStyle: "short" })
    .format(new Date(at))
    .replace(" ", "T");
/** The instant of a `datetime-local` value in the desk's zone; the later try is across a clock change. */
export function instantOf(local: string): string {
  const wanted = Date.parse(`${local}Z`);
  if (Number.isNaN(wanted)) return local;
  let at = wanted;
  for (let turn = 0; turn < 2; turn += 1)
    at += wanted - Date.parse(`${localOf(new Date(at).toISOString())}Z`);
  return new Date(at).toISOString();
}
/** A `datetime-local` value, read as UTC. */
export const utc = (local: string) => (local ? `${local.length === 16 ? `${local}:00` : local}Z` : "");
