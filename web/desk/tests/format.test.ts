import assert from "node:assert/strict";
import { beforeEach, test } from "node:test";
import * as format from "../src/format.ts";
import { speak } from "../src/words.ts";

beforeEach(() => {
  speak("de");
  format.setZone("Europe/Berlin");
});
/** `Intl` separates with several kinds of space. */
const plain = (text: string | undefined) => text?.replace(/\s/g, " ");

test("an amount keeps every digit it came with and at least two", () => {
  assert.equal(plain(format.money("1234.5")), "1.234,50 €");
  assert.equal(plain(format.money("0.4999999999999999999")), "0,4999999999999999999 €");
  assert.equal(plain(format.money("-3.10", "CHF")), "−3,10 CHF");
  assert.equal(format.money("viel"), "viel");
  assert.equal(plain(format.total("85.78 EUR")), "85,78 €");
  assert.equal(format.total("on request"), "on request");
});

test("a quantity is a decimal, never a float", () => {
  assert.equal(plain(format.quantity("11.250", "kWh")), "11,25 kWh");
  assert.equal(plain(format.quantity("9007199254740993.1", "kWh")), "9.007.199.254.740.993,1 kWh");
  assert.equal(format.percent(null), "–");
  assert.equal(format.typed(" 5,00 "), "5.00");
});

test("a time is told in the estate's zone and the chosen language", () => {
  assert.equal(plain(format.instant("2026-06-01T08:00:00Z")), "01.06.2026, 10:00");
  speak("en");
  assert.equal(plain(format.instant("2026-06-01T08:00:00Z")), "01 Jun 2026, 10:00");
  format.setZone("Europe/London");
  assert.equal(plain(format.instant("2026-06-01T08:00:00Z")), "01 Jun 2026, 09:00");
  assert.equal(format.month("2026-06"), "June 2026");
});

test("a time typed in the estate's zone is the instant it names, across a clock change", () => {
  assert.equal(format.instantOf("2026-06-01T10:00"), "2026-06-01T08:00:00.000Z");
  assert.equal(format.instantOf("2027-01-05T17:00"), "2027-01-05T16:00:00.000Z");
  assert.equal(format.instantOf("2026-10-25T04:00"), "2026-10-25T03:00:00.000Z");
  assert.equal(format.instantOf("2026-03-29T01:30"), "2026-03-29T00:30:00.000Z");
  assert.equal(format.localOf("2026-06-01T08:00:00Z"), "2026-06-01T10:00");
});

test("spans are short, and another clock's future is left alone", () => {
  const now = "2026-06-01T08:00:00Z";
  assert.equal(plain(format.ago("2026-06-01T07:33:00Z", now)), "vor 27 min");
  assert.equal(format.ago("2026-05-30T07:33:00Z", now), undefined);
  assert.equal(format.ago("2026-12-25T07:33:00Z", now), undefined);
  assert.equal(plain(format.left("2026-06-01T09:05:00Z", now)), "1 h 5 min");
  assert.equal(format.elapsed(now, "2026-05-01T08:00:00Z"), undefined);
  assert.equal(format.years("2020-06-02", now), 5);
  assert.equal(format.years("2020-06-01", now), 6);
  assert.equal(format.utc("2026-06-01T10:00"), "2026-06-01T10:00:00Z");
});

test("the last month is counted in the billing zone, not in the desk's", () => {
  format.setZone("UTC");
  format.setBillingZone("Europe/Berlin");
  assert.equal(format.lastMonth(new Date("2026-06-30T21:59:59Z")), "2026-05");
  assert.equal(format.lastMonth(new Date("2026-06-30T22:00:00Z")), "2026-06");
  assert.equal(format.lastMonth(new Date("2026-12-31T23:30:00Z")), "2026-12");
  format.setBillingZone("UTC");
  assert.equal(format.lastMonth(new Date("2026-12-31T23:30:00Z")), "2026-11");
});

test("a day so many days ago is one of the desk's zone", () => {
  format.setZone("Europe/Berlin");
  assert.equal(format.daysAgo(1, new Date("2026-12-31T23:30:00Z")), "2026-12-31");
  assert.equal(format.daysAgo(30, new Date("2026-03-01T12:00:00Z")), "2026-01-30");
});
