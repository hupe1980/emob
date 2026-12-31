import assert from "node:assert/strict";
import { after, before, describe, test } from "node:test";
import type {
  Agents,
  CancellationPreview,
  Card,
  CardReview,
  ControlledSite,
  CreditDecision,
  Erasure,
  FeedBackMonthOfText,
  FeedBackView,
  InvoiceView,
  MonthLines,
  Note,
  QuotaFile,
  QuotaPoint,
  QuotaYear,
  SiteNow,
  StationList,
  StationView,
  Today,
} from "../src/api/schema.ts";
import { catalogue } from "../src/words.ts";
import { type Api, Browser, lost, refuse, skip } from "./browser.ts";

const en = catalogue.en;
const session = {
  name: "Ada Muster",
  people: { "ben-digest": "Ben Beispiel" },
  write: true,
  finance: true,
  privacy: true,
  zone: "Europe/Berlin",
  billing_zone: "Europe/Berlin",
};
/** Answers by path; `/api/session` unless a test has its own. */
const api =
  (answers: Record<string, unknown>): Api =>
  (path, body) => {
    const answer = { "/api/session": session as unknown, ...answers }[path];
    return typeof answer === "function" ? answer(body) : answer;
  };
function later<T>() {
  let come: (value: T) => void = () => {};
  const answer = new Promise<T>((done) => {
    come = done;
  });
  return { answer, come };
}

const never = { count: 0, first: null, last: null };
const station = (notes: Note[] = []): StationView => ({
  today: null,
  week: null,
  map: null,
  misplaced: null,
  price_page: null,
  station: {
    version: "1",
    identity: "CP-0001",
    evse: "DE*ABC*E1",
    ocpp: "2.0.1",
    security_profile: 2,
    rated_power_kw: "150",
    commissioned: null,
    certificate: null,
    register: null,
    publicly_accessible: true,
    fully_renewable: null,
    show_price: false,
    station_tariff: null,
    tariff: "ad-hoc",
    connector: "iec62196_t2_combo",
    receipt_display_minutes: null,
    notes,
    agent_holds: [],
    reservation: null,
    price: null,
    location: null,
    presence: null,
    reported_identity: null,
    firmware_history: [],
    meters: [],
    reports: [],
    boots_7d: 0,
    recent: [],
    afir: { card: never, iso15118_2: never, iso15118_20: never },
  },
});
const list: StationList = { total: 0, items: [], limit: 50, map: null };
const at = "2026-06-01T08:00:00Z";

describe("the desk in a browser", { skip, timeout: 120_000 }, () => {
  const desk = new Browser();
  before(() => desk.start());
  after(() => desk.stop());
  const calls = (path: string) => desk.sent.filter((call) => call.path === path).map((call) => call.body);

  test("a review shows the person asked for last", async () => {
    const review = (subject: string): Erasure => ({
      policy: "portal_access_v1",
      subject,
      accounts: 1,
      agreements: 1,
      state: "ready",
      operation: `erase-${subject}`,
      actor: null,
      erased_at: null,
    });
    const first = later<Erasure>();
    const request = {
      sender: "konto",
      erasure: "1",
      client_reference: null,
      reference: null,
      expected_by: "2026-07-01",
      days_left: 20,
      subjects: ["ada", "ben"],
    };
    await desk.open(
      "/customer-erasure",
      api({
        "/api/customer-erasure": { items: [request] },
        "/api/customer-erasure/review": ({ subject }: { subject: string }) =>
          subject === "ada" ? first.answer : review(subject),
        "/api/customer-erasure/confirm": ({ subject }: { subject: string }) => ({
          ...review(subject),
          state: "erased",
        }),
      }),
    );
    await desk.click(en.erasure.reviewLabel("ada"));
    await desk.click(en.erasure.reviewLabel("ben"));
    await desk.sees(en.erasure.permanent);
    first.come(review("ada"));
    await desk.js("new Promise((done) => setTimeout(done, 200))");
    await desk.click(en.erasure.confirm);
    await desk.sees(en.erasure.erased);
    assert.deepEqual(calls("/api/customer-erasure/confirm"), [{ subject: "ben", operation: "erase-ben" }]);
  });

  const card: Card = { reference: "c1", visual: "DE-ABC-1", blocked: false, retired: false, history: [] };
  const cards = (confirm: (body: { operation: string }) => unknown) => {
    let reviews = 0;
    return api({
      "/api/lookup": { found: "card", card },
      "/api/cards/preview": ({ reason }: { reason: string }): CardReview => {
        reviews += 1;
        return {
          operation: `op-${reviews}`,
          reference: "c1",
          visual: card.visual,
          blocked: true,
          reason,
          expires_at: at,
          effect: "refuse_online",
          offline_cache: "unchanged",
        };
      },
      "/api/cards/confirm": confirm,
    });
  };
  async function reviewCard(reason: string) {
    await desk.choose(en.common.reason, reason);
    await desk.click(en.card.review);
  }
  async function openCard() {
    await desk.type(en.lookup.kinds.transaction, "7");
    await desk.click(en.lookup.go);
  }

  test("after a change of the input the old confirmation cannot be repeated", async () => {
    await desk.open(
      "/lookup",
      cards(() => lost),
    );
    await openCard();
    await reviewCard("lost");
    await desk.click(en.card.confirmBlock);
    await desk.sees(en.problems.same);
    await desk.click(en.common.change);
    await reviewCard("stolen");
    await desk.sees(en.common.confirmBy);
    assert.doesNotMatch(await desk.text(), /Repeat the same confirmation/);
  });

  test("a credit confirmed once more is the credit on screen", async () => {
    const line = {
      line: "l1",
      agreement: null,
      source: "s1",
      kind: "session",
      description: null,
      gross: "10.00",
      left: "10.00",
      credit: null,
    };
    const lines: MonthLines = {
      agreement: null,
      account: "A-1",
      period: "2026-05",
      revision: 1,
      currency: "EUR",
      lines: [line],
      next_page: null,
    };
    await desk.open(
      "/line-credits",
      api({
        "/api/accounts": { accounts: [{ id: "A-1", kind: "private" }] },
        "/api/credits/lines": lines,
        "/api/credits/review": ({ amount }: { amount: string }): CreditDecision => ({
          account: "A-1",
          period: "2026-05",
          line: "l1",
          amount,
          currency: "EUR",
          left: "0.00",
          state: "ready",
          review: `r-${amount}`,
          credit: null,
        }),
        "/api/credits/confirm": () => lost,
      }),
    );
    await desk.click(en.credits.openLines);
    await desk.until(`document.querySelector("#workspace li button")`);
    await desk.js(`document.querySelector("#workspace li button").click()`);
    for (const amount of ["2.00", "3.00"]) {
      await desk.type(en.credits.amount("EUR"), amount);
      await desk.js(`document.querySelector("[name=reason]").selectedIndex = 1`);
      await desk.click(en.credits.review);
      await desk.sees(en.common.change);
      assert.doesNotMatch(await desk.text(), /Repeat the same confirmation/);
      await desk.click(en.credits.confirm);
      await desk.sees(en.problems.same);
      if (amount === "2.00") await desk.click(en.common.change);
    }
  });

  test("a confirmation that goes through when repeated is shown as done", async () => {
    let tries = 0;
    await desk.open(
      "/lookup",
      cards(({ operation }) => {
        tries += 1;
        return tries === 1
          ? lost
          : { ...card, operation, blocked: true, reason: "lost", actor: "ada", reviewed_at: at, at };
      }),
    );
    await openCard();
    await reviewCard("lost");
    await desk.click(en.card.confirmBlock);
    await desk.click(en.problems.same);
    await desk.sees(en.card.unblock);
    assert.deepEqual(calls("/api/cards/confirm"), [
      { operation: "op-1", reference: "c1" },
      { operation: "op-1", reference: "c1" },
    ]);
  });

  const adding = api({
    "/api/stations": {
      identity: "CP-9",
      url: null,
      ocpp: "2.0.1",
      security_profile: "2",
      password: "once-only",
    },
    "/api/stations?q=&offset=0": list,
  });
  test("Esc keeps a filled form and leaves an empty one", async () => {
    await desk.open("/stations/new", adding);
    await desk.type(en.form.identity, "CP-9");
    await desk.js("document.activeElement.blur()");
    await desk.key("Escape");
    assert.equal(await desk.path(), "/stations/new");
    assert.equal(await desk.js(`field("${en.form.identity}").value`), "CP-9");
    await desk.js(`document.querySelector("#workspace form").reset()`);
    await desk.key("Escape");
    assert.equal(await desk.path(), "/stations");
  });

  test("Esc keeps a one-time password on screen", async () => {
    await desk.open("/stations/new", adding);
    await desk.until(`document.querySelector("#workspace form")`);
    await desk.js(`document.querySelector("#workspace form").noValidate = true`);
    await desk.click(en.form.create);
    await desk.sees("once-only");
    await desk.key("Escape");
    assert.equal(await desk.path(), "/stations/new");
    assert.match(await desk.text(), /once-only/);
  });

  test("single keys are switched off beside the language, and stay off", async () => {
    await desk.open("/stations", api({ "/api/stations?q=&offset=0": list }));
    await desk.click("Keys on");
    await desk.key("?");
    await desk.until(`document.querySelector("dialog[open]")`);
    await desk.key("Escape");
    await desk.click("Keys off");
    await desk.js("document.activeElement.blur()");
    for (const key of ["?", "/", "g", "f"]) await desk.key(key);
    assert.equal(await desk.path(), "/stations");
    assert.equal(await desk.js(`document.querySelector("dialog[open]") === null`), true);
    assert.equal(await desk.js("document.activeElement === document.body"), true);
    await desk.js("location.reload()");
    await desk.until(`window.button && button("Keys off")?.ariaPressed === "true"`);
  });

  test("a half-written note survives a colleague's, and goes when it is saved", async () => {
    const note = (number: number, text: string): Note => ({ number, by: "operator:ben-digest", text, at });
    const notes = [note(1, "first")];
    await desk.open("/station/CP-0001", (path, body) => {
      if (path === "/api/session") return session;
      if (path === "/api/stations/CP-0001/notes") notes.push(note(notes.length + 1, String(body.text)));
      return station([...notes]);
    });
    await desk.click(en.station.addNote);
    await desk.type(en.station.note, "half a th");
    notes.push(note(2, "a colleague's"));
    await desk.js(`document.dispatchEvent(new Event("visibilitychange"))`);
    await desk.sees("a colleague's");
    assert.equal(await desk.js(`field("${en.station.note}").value`), "half a th");
    await desk.click(en.station.saveNote);
    await desk.until(`field("${en.station.note}").value === ""`);
    assert.deepEqual(calls("/api/stations/CP-0001/notes"), [{ text: "half a th" }]);
  });

  test("a record's digest is shown as a name, or as its start", async () => {
    const by = ["operator:ben-digest", "operator:c3Jv0123456789", "agent:support"];
    const notes = by.map((by, i): Note => ({ number: i, by, text: `note ${i}`, at }));
    await desk.open("/station/CP-0001", api({ "/api/stations/CP-0001": station(notes) }));
    for (const name of ["Ben Beispiel", "Person c3Jv0123,", "Agent support"]) await desk.sees(name);
  });

  test("signed out, the desk reads nothing and leads back in", async () => {
    await desk.open("/signed-out?why=failed", () => assert.fail("nothing is read"));
    await desk.sees(en.signedOut.failed);
    assert.equal(await desk.js(`document.querySelector("main a").getAttribute("href")`), "/signin?to=%2F");
  });

  test("somebody without a role is told so and can leave", async () => {
    await desk.open("/stations", () => refuse(403, "no_role"));
    await desk.sees(en.noRole.title);
    await desk.until(`button("${en.account.signOut}")`);
  });

  test("a malformed fragment is no fault", async () => {
    await desk.open("/stations#%", api({ "/api/stations?q=&offset=0": list }));
    await desk.sees(en.areas.stations);
  });

  test("a fragment is followed inside the desk", async () => {
    await desk.open(
      "/stations",
      api({ "/api/stations/CP-0001": station(), "/api/stations?q=&offset=0": list }),
    );
    await desk.sees(en.areas.stations);
    await desk.js(`
      history.pushState(null, "", "/station/CP-0001#notes");
      dispatchEvent(new PopStateEvent("popstate"));
      window.followed = [];
      Element.prototype.scrollIntoView = function () { followed.push(this.id) };`);
    await desk.until(`followed.includes("notes")`);
  });

  test("the search field follows the address", async () => {
    await desk.open(
      "/stations?q=north",
      api({ "/api/stations?q=north&offset=0": list, "/api/stations?q=&offset=0": list }),
    );
    const search = `document.querySelector("[data-page-search]").value`;
    await desk.until(`${search} === "north"`);
    await desk.click(en.stations.whole);
    await desk.until(`location.search === "" && ${search} === ""`);
    await desk.js("history.back()");
    await desk.until(`${search} === "north"`);
  });

  test("a session that ended clears the desk and repeats nothing", async () => {
    let ended = false;
    await desk.open("/station/CP-0001?lang=en", (path) => {
      if (ended) return refuse(401, "denied");
      return path === "/api/session" ? session : station();
    });
    await desk.click(en.station.addNote);
    await desk.type(en.station.note, "lost");
    ended = true;
    await desk.click(en.station.saveNote);
    await desk.sees("Signed out");
    assert.doesNotMatch(await desk.text(), /CP-0001/);
    assert.equal(await desk.js("document.title"), "Signed out · emob");
    assert.equal(
      await desk.js(`button("Sign in").getAttribute("href")`),
      "/signin?to=%2Fstation%2FCP-0001%3Flang%3Den",
    );
    const sent = desk.sent.length;
    await desk.js(`document.dispatchEvent(new Event("visibilitychange"))`);
    await desk.js("new Promise((done) => setTimeout(done, 200))");
    assert.equal(desk.sent.length, sent);
    assert.equal(calls("/api/stations/CP-0001/notes").length, 1);
  });

  test("the account menu names the person, what they may do, and signs out", async () => {
    await desk.open(
      "/stations",
      api({
        "/api/session": { ...session, finance: false },
        "/api/stations?q=&offset=0": list,
        "/signout": { to: "/goodbye" },
      }),
    );
    await desk.click("Account: Ada Muster");
    const menu = await desk.js<string>(`document.querySelector("dialog[open]").innerText`);
    assert.match(menu, /Ada Muster/);
    assert.match(menu, /Change stations, cards and contracts/);
    assert.doesNotMatch(menu, /credits/i);
    await desk.click("Sign out");
    await desk.until(`location.pathname === "/goodbye"`);
    assert.equal(desk.sent.filter((call) => call.path === "/signout")[0]?.method, "POST");
  });

  const invoice = (own: Partial<InvoiceView> = {}): InvoiceView => ({
    number: "R-2026-0007",
    kind: "invoice",
    partner: "NL*XYZ",
    period: "2026-05",
    issued_on: "2026-06-01",
    due_on: "2026-06-15",
    total: "119.00",
    currency: "EUR",
    submission: "issued",
    cancels: null,
    replaces: null,
    cancelled_by: null,
    replaced_by: null,
    proposed: true,
    net: "100.00",
    tax: "19.00",
    sessions: 2,
    notes: [],
    page: null,
    collection: { state: "no_account", reason: null },
    cancellable: true,
    proposal: {
      proposal: "p1",
      corrections: [{ record: "DE*CPO/1", by: "DE*CPO/1-C" }],
      prepared: {
        by: "agent:support",
        case: "case-9",
        reason: "Meter read twice",
        reissue: true,
        at,
      },
    },
    ...own,
  });
  const sums = (net: string, tax: string, total: string, sessions: number) => ({ net, tax, total, sessions });
  const cancelling = (confirm: (body: { review: string }) => unknown) => {
    let previews = 0;
    return api({
      "/api/invoices/R-2026-0007": invoice(),
      "/api/invoices/preview": (asked: { reissue: boolean }): CancellationPreview => {
        previews += 1;
        return {
          review: `review-${previews}`,
          number: "R-2026-0007",
          partner: "NL*XYZ",
          currency: "EUR",
          reissue: asked.reissue,
          issued_on: "2026-06-20",
          original: sums("100.00", "19.00", "119.00", 2),
          cancellation: sums("-100.00", "-19.00", "-119.00", -2),
          invoice: asked.reissue ? sums("90.00", "17.10", "107.10", 2) : null,
          difference: asked.reissue
            ? sums("-10.00", "-1.90", "-11.90", 0)
            : sums("-100.00", "-19.00", "-119.00", -2),
          changes: [{ record: "DE*CPO/1", by: "DE*CPO/1-C", before: "50.00", after: "40.00" }],
          changes_omitted: 0,
          terms: [],
        };
      },
      "/api/invoices/confirm": confirm,
    });
  };

  test("a proposal opens its preview, and what is confirmed is what was shown", async () => {
    await desk.open(
      "/invoices/R-2026-0007?preview=1",
      cancelling(({ review }) =>
        review === "review-1"
          ? refuse(409, "conflict")
          : { number: "R-2026-0007", cancellation: "R-2026-0008", invoice: "R-2026-0009" },
      ),
    );
    await desk.sees(en.invoices.previewTitle("R-2026-0007"));
    await desk.sees("−€11.90");
    const asked = { number: "R-2026-0007", reason: "Meter read twice", reissue: true };
    assert.deepEqual(calls("/api/invoices/preview"), [asked]);
    await desk.click(en.invoices.confirmReissue);
    await desk.sees(en.invoices.changed);
    await desk.click(en.invoices.previewAgain);
    await desk.until(`!document.body.innerText.includes(${JSON.stringify(en.invoices.changed)})`);
    await desk.click(en.invoices.confirmReissue);
    await desk.sees(en.invoices.done("R-2026-0007"));
    await desk.until(`button("${en.invoices.openNew("R-2026-0009")}")`);
    assert.deepEqual(calls("/api/invoices/confirm"), [
      { ...asked, review: "review-1" },
      { ...asked, review: "review-2" },
    ]);
  });

  test("nothing is previewed unasked, and an invoice may be cancelled alone", async () => {
    await desk.open(
      "/invoices/R-2026-0007",
      cancelling(() => ({ number: "R-2026-0007", cancellation: "R-2026-0008", invoice: null })),
    );
    await desk.sees(en.invoices.cancelHint);
    await desk.sees(en.invoices.collections.no_account ?? "");
    assert.deepEqual(calls("/api/invoices/preview"), []);
    await desk.choose(en.invoices.afterwards, "no");
    await desk.click(en.invoices.preview);
    await desk.sees(en.invoices.effectCancel);
    await desk.click(en.invoices.confirmCancel);
    await desk.until(`button("${en.invoices.openCancellation("R-2026-0008")}")`);
  });

  test("a clerk who may not write sees no cancellation, a cancelled invoice links on", async () => {
    await desk.open(
      "/invoices/R-2026-0007",
      api({
        "/api/session": { ...session, write: false },
        "/api/invoices/R-2026-0007": invoice(),
      }),
    );
    await desk.sees(en.invoices.needsWriter);
    assert.equal(await desk.js(`button("${en.invoices.preview}") === undefined`), true);
    const {
      net: _n,
      tax: _t,
      sessions: _s,
      notes: _o,
      page: _p,
      collection: _c,
      cancellable: _a,
      proposal: _r,
      ...row
    } = invoice({
      proposed: false,
      cancelled_by: "R-2026-0008",
      replaced_by: "R-2026-0009",
    });
    await desk.open("/invoices", api({ "/api/invoices": { total: 1, older: null, items: [row] } }));
    await desk.sees(en.invoices.replaced);
    assert.equal(await desk.js(`button("R-2026-0008").getAttribute("href")`), "/invoices/R-2026-0008");
  });

  const point = (change: Partial<QuotaPoint> = {}): QuotaPoint => ({
    evse: "DE*ABC*E1",
    station: "CP-0001",
    place: "Musterstr. 1, Berlin",
    standing: "counted",
    gaps: [],
    mwh: "3.4567",
    sessions: 12,
    unsigned_kwh: "0",
    fed_back_kwh: "0",
    access_changed: null,
    direct: null,
    direct_proved: false,
    ...change,
  });
  const totals = { lines: 1, mwh: "3.4567", counted_mwh: "10.3701", kg_co2e: "1777.018" };
  const file: QuotaFile = {
    digest: "d1",
    by: "operator:ben-digest",
    at: "2027-01-08T09:00:00Z",
    totals,
    cover: [{ what: "Stromnetz", count: 1, mwh: "3.4567" }],
    notices: ["BAnz AT 05.11.2025 B7"],
    large_form: false,
    changed: false,
    filed_on: null,
    reference: null,
  };
  const quota = (points: Partial<QuotaYear["points"]> = {}): QuotaYear => ({
    year: 2026,
    declaration: null,
    operator_name: "Stadtwerke Musterstadt",
    declaration_until: "2030-02-28",
    points: {
      deadline: "2027-02-28",
      closed: null,
      ready: totals,
      notices: file.notices,
      made: null,
      filed: [],
      lines: { total: 1, items: [point()], older: null },
      ...points,
    },
    forgone: { points: 0, mwh: "0" },
    vehicles: {
      deadline: "2026-11-15",
      closed: "deadline_passed",
      ready: null,
      notices: [],
      made: null,
      filed: [],
      lines: { total: 0, items: [], older: null },
    },
  });

  test("a year of quota is made into a file and marked as filed", async () => {
    let year = quota();
    await desk.open(
      "/quota",
      api({
        "/api/session": { ...session, write: false, privacy: false },
        "/api/quota": () => year,
        "/api/quota/2026/points/make": () => {
          year = quota({ made: file });
          return {};
        },
        "/api/quota/2026/points/filed": () => {
          const filed = { ...file, filed_on: "2027-01-08", reference: "UBA-1" };
          const items = [point({ standing: "filed" })];
          year = quota({
            filed: [filed],
            ready: null,
            closed: "nothing",
            lines: { total: 1, items, older: null },
          });
          return {};
        },
      }),
    );
    await desk.sees(en.quota.title("2026"));
    await desk.sees("1,777.018\u202fkg CO₂e");
    await desk.click(en.quota.make);
    await desk.sees(en.quota.made);
    await desk.sees("Ben Beispiel");
    assert.equal(
      await desk.js(`button("${en.quota.download}").getAttribute("href")`),
      "/api/quota/2026/points/d1/file",
    );
    await desk.choose(en.quota.sentOn, "2027-01-08");
    await desk.click(en.quota.markFiled);
    await desk.sees(en.quota.closed.nothing ?? "");
    assert.deepEqual(calls("/api/quota/2026/points/filed"), [
      { digest: "d1", on: "2027-01-08", reference: null },
    ]);
    assert.equal(await desk.js(`Boolean(button("${en.quota.make}"))`), false);
  });

  test("a point that forgoes the quota says how to earn it, and the declaration is saved", async () => {
    const gaps = ["no_conformity_declaration", "not_notified"];
    const lines = { total: 1, items: [point({ standing: "refused", gaps })], older: null };
    const year = {
      ...quota({ lines, ready: null, closed: "nothing" }),
      forgone: { points: 1, mwh: "3.4567" },
    };
    await desk.open(
      "/quota?year=2026",
      api({ "/api/quota?year=2026": year, "/api/quota/2026/declaration": {} }),
    );
    await desk.sees(en.quota.forgone("1", "3.4567\u202fMWh"));
    for (const gap of gaps) await desk.sees(en.quota.gaps[gap] ?? "");
    await desk.choose(en.quota.signedOn, "2026-12-01");
    await desk.choose(en.quota.operatorCode, "yes");
    await desk.click(en.quota.save);
    await desk.until(`true`);
    await desk.js("new Promise((done) => setTimeout(done, 100))");
    assert.deepEqual(calls("/api/quota/2026/declaration"), [
      {
        operator_name: "Stadtwerke Musterstadt",
        conformity_signed_on: "2026-12-01",
        operator_code: true,
        third_party: null,
      },
    ]);
  });

  test("a plan is typed in the desk's zone, and a refusal stands at its field", async () => {
    let refused = true;
    const site: FeedBackView["sites"][number] = {
      id: "hof",
      name: "Betriebshof",
      metering_concept: null,
      plan: null,
      own_system: false,
      points: [
        {
          station: "V2G-1",
          evse: "DE*ABC*E1",
          charging: true,
          car: { bidirectional: true, departure: null, wants_kwh: null },
          soc: 80,
          feeding_back_kw: null,
          held: { why: "no_window" },
        },
      ],
      months: [],
    };
    const nothing = { total: 0, items: [], older: null };
    await desk.open(
      "/feed-back/hof",
      api({
        "/api/feed-back": { sites: [site], discharges: nothing },
        "/api/feed-back/hof/plan": () => {
          if (!refused) return {};
          refused = false;
          const reason = { de: "Zu viel.", en: "The power is above the station's." };
          return refuse(422, "refused", { field: "windows[0].kw", reason });
        },
      }),
    );
    await desk.sees(en.feedBack.held.no_window ?? "");
    await desk.sees(en.feedBack.noConcept);
    await desk.click(en.feedBack.makePlan);
    await desk.click(en.feedBack.addWindow);
    await desk.choose(en.feedBack.from, "2027-01-05T17:00");
    await desk.choose(en.feedBack.until, "2027-01-05T20:00");
    await desk.type(en.feedBack.power, "8,5");
    await desk.click(en.feedBack.savePlan);
    await desk.sees("The power is above the station's.");
    await desk.click(en.feedBack.savePlan);
    await desk.sees(en.feedBack.makePlan);
    assert.deepEqual(calls("/api/feed-back/hof/plan")[1], {
      min_soc: 40,
      windows: [
        {
          from: "2027-01-05T16:00:00.000Z",
          until: "2027-01-05T19:00:00.000Z",
          kw: "8.5",
          station: null,
        },
      ],
    });
  });

  test("a month says what is missing, and is settled into a file", async () => {
    const figures = [{ number: "21", value: "7200" }];
    let month: FeedBackMonthOfText = {
      site: "hof",
      name: "Betriebshof",
      month: "2026-11",
      metering_concept: null,
      records: 0,
      grid_at: null,
      settled: null,
      figures: null,
      refused: { de: "Es fehlt etwas.", en: "The values are missing." },
    };
    const at = "/api/feed-back/hof/months/2026-11";
    const answers = api({
      [at]: () => month,
      [`${at}/settle`]: () => {
        const settled = {
          revision: 1,
          by: "operator:ben-digest",
          at: "2026-12-02T08:00:00Z",
          figures,
          outdated: false,
        };
        month = { ...month, settled };
        return {};
      },
    });
    await desk.open("/feed-back/hof/2026-11", answers);
    await desk.sees("The values are missing.");
    assert.equal(await desk.js(`Boolean(button("${en.feedBack.settle}"))`), false);
    month = { ...month, refused: null, records: 3, grid_at: "2026-12-02T07:00:00Z", figures };
    await desk.open("/feed-back/hof/2026-11", answers);
    await desk.sees(en.feedBack.figure["21"] ?? "");
    await desk.click(en.feedBack.settle);
    await desk.sees(en.feedBack.settledTitle);
    await desk.sees("Ben Beispiel");
    assert.equal(await desk.js(`button("${en.feedBack.download}").getAttribute("href")`), `${at}/file`);
  });

  test("a vehicle is recorded by a number of the operator's own", async () => {
    let plate = true;
    const refused = { de: "Kennzeichen", en: "This looks like a number plate." };
    await desk.open(
      "/quota",
      api({
        "/api/quota": quota(),
        "/api/quota-vehicles/BUS%2012": () => {
          if (!plate) return {};
          plate = false;
          return refuse(422, "refused", { field: "reference", reason: refused });
        },
      }),
    );
    await desk.click(en.quota.addVehicle);
    await desk.type(en.quota.vehicle, "BUS 12");
    await desk.choose(en.quota.class, "m3");
    await desk.choose(en.quota.electric, "yes");
    await desk.choose(en.quota.registeredOn, "2025-04-01");
    await desk.choose(en.quota.copyOn, "2026-10-01");
    await desk.type(en.quota.holder, "Muster GmbH");
    await desk.type(en.quota.vin, "WVWZZZ1JZXW000001");
    await desk.type(en.quota.checkDigit, "4");
    const send = `document.querySelector("form[aria-label='${en.quota.addVehicle}']").requestSubmit()`;
    await desk.js(send);
    await desk.sees(refused.en);
    // What was typed is still there, and is gone once it was taken.
    await desk.js(send);
    await desk.until(`field("${en.quota.holder}").value === ""`);
    const [, sent] = calls("/api/quota-vehicles/BUS%2012");
    assert.deepEqual(sent, {
      class: "m3",
      registered_on: "2025-04-01",
      copy_on: "2026-10-01",
      designated_on: null,
      battery_electric: true,
      certificate: { holder: "Muster GmbH", vin: "WVWZZZ1JZXW000001", check_digit: "4" },
    });
  });

  test("a reader sees the quota and nothing to change it", async () => {
    const year = quota({ made: file });
    year.vehicles = { ...year.vehicles, filed: [{ ...file, filed_on: "2026-11-02" }] };
    await desk.open(
      "/quota",
      api({
        "/api/session": { ...session, write: false, finance: false, privacy: false },
        "/api/quota": year,
      }),
    );
    await desk.sees(en.quota.readOnly);
    assert.equal(await desk.js(`document.querySelectorAll("#workspace form").length`), 0);
    const files = await desk.js<string[]>(
      `[...document.querySelectorAll("a[download]")].map((link) => link.getAttribute("href"))`,
    );
    assert.deepEqual(files, ["/api/quota/2026/points/d1/file"], "the vehicles' file names people");
  });

  const down = { state: "down", since: at, why: { de: "keine Antwort", en: "no answer" } } as const;
  const step = { tool: "reset", answer: "accepted", reason: null, at };
  const helpers = (paused: Agents["agents"][number]["paused"] = null): Today => ({
    now: at,
    csmsd: down,
    billd: down,
    roamd: down,
    publication: null,
    agents: {
      state: "up",
      view: {
        agents: [
          {
            name: "station_recovery",
            title: { de: "Stationshilfe", en: "Station recovery" },
            purpose: null,
            tools: ["reset"],
            paused,
            working: 0,
            trouble: null,
          },
        ],
        findings: [
          {
            key: "CP-7",
            agent: "station_recovery",
            since: at,
            kind: "station",
            subject: "CP-7",
            headline: { de: "CP-7 bleibt gestört", en: "CP-7 stays faulted" },
            next: { de: "Vor Ort prüfen.", en: "Have it checked on site." },
            cite: null,
            cause: null,
            evidence: ["CP-7"],
            covers: 1,
            energy: null,
            tried: [step, step],
          },
        ],
        findings_total: 1,
        done: [{ agent: "station_recovery", subject: "CP-1", outcome: "recovered", steps: [step], at }],
        waiting: 0,
      },
    },
    sites: [],
    duties: [],
    journals: [],
  });

  test("what an agent did and could not fix is told, and a writer pauses it", async () => {
    let paused = false;
    await desk.open(
      "/",
      api({
        "/api/today": () => helpers(paused ? { by: "ben-digest", at } : null),
        "/api/agents/station_recovery/pause": () => {
          paused = true;
          return {};
        },
      }),
    );
    await desk.sees("CP-7 stays faulted");
    await desk.sees("Have it checked on site.");
    await desk.sees(en.today.foundBy("Station recovery"));
    await desk.sees(en.today.outcomes.recovered ?? "");
    await desk.click(en.today.pauseLabel("Station recovery"));
    await desk.sees(en.today.pausedBy);
    assert.equal(calls("/api/agents/station_recovery/pause").length, 1);
  });

  test("a reader sees the agents and no switch", async () => {
    await desk.open("/", api({ "/api/session": { ...session, write: false }, "/api/today": helpers() }));
    await desk.sees("CP-7 stays faulted");
    assert.equal(await desk.js(`document.querySelectorAll("#agents button").length`), 0);
  });

  const now: SiteNow = {
    site: "hof",
    connection_kw: "22",
    minimum_kw: "7.56",
    failsafe_kw: "7.56",
    failsafe_seconds: 7200,
    state: "limited",
    since: at,
    until: null,
    held: false,
    limit_kw: "4.2",
    ceiling_kw: "7.56",
    control_box: { connected: true, since: at },
    csms: { connected: true, since: at },
    points: [
      {
        identity: "DEPOT-1",
        evse: "DE*ABC*E00101",
        connected: true,
        charging: true,
        controlled: true,
        allowed_kw: "5.16",
        standing_kw: "5.16",
        said: "Accepted",
        said_at: at,
      },
      {
        identity: "DEPOT-2",
        evse: "DE*ABC*E00102",
        connected: true,
        charging: true,
        controlled: false,
        allowed_kw: "11",
        standing_kw: "2.4",
        said: "Rejected",
        said_at: at,
      },
    ],
    history: [
      { event: "instructed", at, kw: "4.2", active: true, seconds: null, accepted: true, reason: null },
      { event: "control_box", at, connected: true },
    ],
  };
  const site = (view: SiteNow): ControlledSite => ({ id: "hof", name: "Hof", sited: { state: "up", view } });

  test("a site says what is allowed, who obeys and what happened, and gives the evidence", async () => {
    await desk.open("/sites", api({ "/api/sites": { sites: [site(now)] }, "/api/sites/hof": site(now) }));
    await desk.sees(en.sites.limited("7.56\u202fkW"));
    await desk.click("Hof");
    await desk.sees(en.sites.meaning.floor("4.2\u202fkW", "7.56\u202fkW"));
    await desk.sees(en.sites.confirmed);
    await desk.sees(en.sites.disobeys);
    await desk.sees(en.sites.said.limit("4.2\u202fkW"));
    // As the browser's own date picker sets it, so the page notices.
    const pick = (label: string, day: string) =>
      desk.js(`(() => {
        const input = field("${label}");
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(input, "${day}");
        input.dispatchEvent(new Event("input", { bubbles: true }));
      })()`);
    await pick(en.sites.from, "2026-06-01");
    await pick(en.sites.to, "2026-06-30");
    const link = `document.querySelector("#evidence a")?.getAttribute("href")`;
    assert.equal(await desk.js(link), "/api/sites/hof/evidence?from=2026-06-01&to=2026-06-30");
    await pick(en.sites.from, "2026-07-01");
    await desk.sees(en.sites.period);
    assert.equal(await desk.js(`Boolean(${link})`), false);
  });

  test("a site whose controller is away says what the stations do", async () => {
    await desk.open("/sites/hof", api({ "/api/sites/hof": { ...site(now), sited: down } }));
    await desk.sees(en.sites.away);
  });

  test("Heute names a silent control box and a station that does not obey", async () => {
    const view = {
      state: "failsafe",
      since: at,
      ceiling_kw: "7.56",
      control_box: { connected: false, since: at },
      disobeying: ["DEPOT-2"],
    } as const;
    const sites = [{ id: "hof", name: "Hof", sited: { state: "up", view } }];
    await desk.open("/", api({ "/api/today": { ...helpers(), sites } }));
    await desk.sees(en.sites.failsafe("7.56\u202fkW"));
    await desk.sees(en.sites.boxSilent);
    await desk.sees(en.sites.disobeying("DEPOT-2"));
  });
});
