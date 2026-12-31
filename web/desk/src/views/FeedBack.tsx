// Cars that feed energy back: when each site's cars do, what was fed back, and the months netted
// with the grid operator's values. csmsd steers the cars and computes the months; this shows both.
import { useState } from "react";
import { useAct, useRead } from "../api/client.ts";
import type {
  FedBack,
  FeedBackMonthOfText,
  FeedBackPoint,
  FeedBackSite,
  FeedBackView,
  Figure,
  GridValues,
  MonthStanding,
  PlanForm,
} from "../api/schema.ts";
import { Icon } from "../design/Icon";
import { count, date, instantOf, localOf, money, month, percent, quantity, typed } from "../format.ts";
import { Link, withParams } from "../navigation";
import { Page } from "../Shell";
import { useSession, useWho } from "../session";
import {
  Button,
  Empty,
  Facts,
  Field,
  Form,
  Notice,
  Panel,
  Partial,
  Refusal,
  Row,
  refusedAt,
  Select,
  Shown,
  Status,
  Submit,
  Table,
  Time,
  type Tone,
} from "../ui";
import { say, t } from "../words.ts";
import { stationUrl } from "./Today";

const EVERY = 10_000;
const kw = (text: string) => quantity(text, "kW");
const kwh = (text: string) => quantity(text, "kWh");
export const feedBackUrl = (site: string, period?: string) =>
  `/feed-back/${encodeURIComponent(site)}${period ? `/${period}` : ""}`;

const TONE: Record<MonthStanding, Tone> = { grid_missing: "soon", ready: "info", settled: "done" };
export const MonthState = ({ of }: { of: MonthStanding }) => (
  <Status tone={TONE[of]}>{t.feedBack.standings[of]}</Status>
);

/** What became of a discharge: what it earned, or why nothing. */
export function Earned({ of }: { of: FedBack }) {
  if (!of.payment) return <Status tone="critical">{t.feedBack.unsigned}</Status>;
  const { credit, unpaid } = of.payment;
  if (credit) return <Status tone="done">{t.feedBack.earned(money(credit.amount, credit.currency))}</Status>;
  return <>{t.feedBack.unpaid[unpaid ?? ""] ?? unpaid}</>;
}

function Discharges({ of, later }: { of: FeedBackView["discharges"]; later: boolean }) {
  return (
    <Panel id="discharges" title={t.feedBack.discharges}>
      {of.total === 0 ? (
        <p className="text-text-2">{t.feedBack.nothing}</p>
      ) : (
        <Table label={t.feedBack.discharges} head={t.feedBack.dischargeHead}>
          {of.items.map((item) => (
            <tr key={item.station + item.transaction}>
              <td className="whitespace-nowrap">
                <Time at={item.at} />
              </td>
              <td>
                <Link href={stationUrl(item.station)} data-row className="tap font-semibold">
                  {item.station}
                </Link>
                <span className="block text-callout text-text-2">
                  {t.today.session} {item.transaction}
                </span>
              </td>
              <td className="num whitespace-nowrap">
                {item.kwh === null ? t.feedBack.unknown : kwh(item.kwh)}
              </td>
              <td>
                <Earned of={item} />
              </td>
            </tr>
          ))}
        </Table>
      )}
      {(of.older !== null || later) && (
        <p className="no-print flex flex-wrap gap-4 text-callout text-text-2">
          <span>{t.common.of(count(of.items.length), count(of.total))}</span>
          {later && (
            <Link className="tap" href={withParams({ discharges: null })}>
              {t.common.start}
            </Link>
          )}
          {of.older !== null && (
            <Link className="tap" href={withParams({ discharges: of.older })}>
              {t.common.more}
            </Link>
          )}
        </p>
      )}
    </Panel>
  );
}

/** Every site, and what was fed back anywhere. */
export function FeedBack({ url }: { url: URL }) {
  const from = url.searchParams.get("discharges");
  const read = useRead<FeedBackView>(
    `/feed-back${from ? `?${new URLSearchParams({ discharges: from })}` : ""}`,
    EVERY,
  );
  return (
    <Page area="feedBack" title={t.areas.feedBack}>
      <Shown read={read}>
        {({ sites, discharges }) => (
          <>
            {sites.length === 0 ? (
              <Empty title={t.feedBack.none}>
                <p>{t.feedBack.noneHint}</p>
              </Empty>
            ) : (
              <Panel title={t.feedBack.sites} note={t.feedBack.intro}>
                <ul>
                  {sites.map((site) => {
                    const feeding = site.points.filter((point) => point.feeding_back_kw !== null).length;
                    return (
                      <li key={site.id} className="grid gap-1 border-b border-separator py-3 last:border-0">
                        <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
                          <Link href={feedBackUrl(site.id)} data-row className="tap font-semibold">
                            {site.name}
                          </Link>
                          {feeding > 0 && <Status tone="info">{t.feedBack.feeding(count(feeding))}</Status>}
                        </div>
                        {!site.metering_concept && <Partial>{t.feedBack.noConcept}</Partial>}
                      </li>
                    );
                  })}
                </ul>
              </Panel>
            )}
            {(sites.length > 0 || discharges.total > 0) && (
              <Discharges of={discharges} later={from !== null} />
            )}
          </>
        )}
      </Shown>
    </Page>
  );
}

function Point({ of }: { of: FeedBackPoint }) {
  const { car, held } = of;
  return (
    <tr>
      <td>
        <Link href={stationUrl(of.station)} data-row className="tap font-semibold">
          {of.station}
        </Link>
        <span className="block text-callout text-text-2">{of.evse}</span>
      </td>
      <td>
        {!of.charging ? t.feedBack.noCar : car?.bidirectional ? t.feedBack.twoWay : t.feedBack.oneWay}
        {car?.departure && (
          <span className="block text-callout text-text-2">
            {t.feedBack.leaves} <Time at={car.departure} />
          </span>
        )}
      </td>
      <td className="num whitespace-nowrap">{percent(of.soc === null ? null : String(of.soc))}</td>
      <td>
        {of.feeding_back_kw !== null ? (
          <Status tone="info">{kw(of.feeding_back_kw)}</Status>
        ) : (
          of.charging && held && (t.feedBack.held[held.why] ?? held.why)
        )}
      </td>
    </tr>
  );
}

type Draft = { id: number; window?: NonNullable<FeedBackSite["plan"]>["windows"][number] };
const ahead = (site: FeedBackSite) =>
  site.plan?.windows.filter((window) => Date.parse(window.until) > Date.now()) ?? [];

/** The windows cars feed back in, typed in the desk's zone. */
function Windows({ site, again, done }: { site: FeedBackSite; again: () => void; done: () => void }) {
  const act = useAct<PlanForm>(`${feedBackUrl(site.id)}/plan`, { method: "PUT" });
  const [drafts, setDrafts] = useState<Draft[]>(() => ahead(site).map((window, id) => ({ id, window })));
  const [next, setNext] = useState(drafts.length);
  const send = (fields: Record<string, string>) =>
    void act.run(
      {
        min_soc: Number.parseInt(fields.min_soc ?? "", 10),
        windows: drafts.map(({ id }) => ({
          from: instantOf(fields[`from-${id}`] ?? ""),
          until: instantOf(fields[`until-${id}`] ?? ""),
          kw: typed(fields[`kw-${id}`] ?? ""),
          station: fields[`station-${id}`] || null,
        })),
      },
      () => {
        done();
        again();
      },
    );
  return (
    <Form send={send}>
      {drafts.length === 0 && <p className="text-text-2">{t.feedBack.noWindows}</p>}
      {drafts.map(({ id, window }, index) => {
        const at = (name: string) => refusedAt(act.problem, `windows[${index}].${name}`);
        return (
          <fieldset key={id} className="grid gap-3 border-b border-separator pb-3">
            <legend className="font-semibold">{t.feedBack.window(count(index + 1))}</legend>
            <div className="grid gap-3 sm:grid-cols-2">
              <Field
                label={t.feedBack.from}
                name={`from-${id}`}
                type="datetime-local"
                required
                defaultValue={window && localOf(window.from)}
                error={at("from")}
              />
              <Field
                label={t.feedBack.until}
                name={`until-${id}`}
                type="datetime-local"
                required
                defaultValue={window && localOf(window.until)}
                error={at("until")}
              />
              <Field
                label={t.feedBack.power}
                name={`kw-${id}`}
                inputMode="decimal"
                required
                defaultValue={window?.kw}
                error={at("kw")}
              />
              <Select
                label={t.stations.station}
                name={`station-${id}`}
                empty={t.feedBack.everyStation}
                defaultValue={window?.station ?? ""}
                options={site.points.map((point) => [point.station, point.station] as const)}
                error={at("station")}
              />
            </div>
            <Button
              className="justify-self-start"
              aria-label={t.feedBack.removeWindow(count(index + 1))}
              onClick={() => setDrafts((all) => all.filter((other) => other.id !== id))}
            >
              {t.feedBack.remove}
            </Button>
          </fieldset>
        );
      })}
      <Button
        className="justify-self-start"
        onClick={() => {
          setDrafts((all) => [...all, { id: next }]);
          setNext(next + 1);
        }}
      >
        {t.feedBack.addWindow}
      </Button>
      <Field
        label={t.feedBack.minSoc}
        hint={t.feedBack.minSocHint}
        name="min_soc"
        type="number"
        min={10}
        max={100}
        required
        defaultValue={site.plan?.min_soc ?? 40}
        error={refusedAt(act.problem, "min_soc")}
      />
      <Refusal act={act} />
      <Row>
        <Submit busy={act.busy}>{t.feedBack.savePlan}</Submit>
        <Button disabled={act.busy} onClick={done}>
          {t.feedBack.cancel}
        </Button>
      </Row>
    </Form>
  );
}

function PlanOf({ site, again }: { site: FeedBackSite; again: () => void }) {
  const { write } = useSession();
  const who = useWho();
  const [editing, setEditing] = useState(false);
  const { plan } = site;
  const windows = ahead(site);
  return (
    <Panel id="plan" title={t.feedBack.plan} note={t.feedBack.planNote}>
      {site.own_system && <Partial>{t.feedBack.ownSystem}</Partial>}
      {editing ? (
        <Windows site={site} again={again} done={() => setEditing(false)} />
      ) : (
        <>
          {windows.length === 0 ? (
            <p className="text-text-2">{t.feedBack.noWindows}</p>
          ) : (
            <Table label={t.feedBack.plan} head={t.feedBack.planHead}>
              {windows.map((window) => (
                <tr key={window.from + (window.station ?? "")}>
                  <td>
                    <Time at={window.from} />
                  </td>
                  <td>
                    <Time at={window.until} />
                  </td>
                  <td className="num whitespace-nowrap">{kw(window.kw)}</td>
                  <td>{window.station ?? t.feedBack.everyStation}</td>
                </tr>
              ))}
            </Table>
          )}
          {plan && (
            <Facts
              rows={[
                [t.feedBack.minSoc, percent(String(plan.min_soc))],
                [
                  t.feedBack.setBy(plan.by.startsWith("service:") ? t.feedBack.siteSystem : who(plan.by)),
                  <Time key="at" at={plan.at} />,
                ],
              ]}
            />
          )}
          {write && (
            <Button className="justify-self-start" onClick={() => setEditing(true)}>
              {plan ? t.feedBack.changePlan : t.feedBack.makePlan}
            </Button>
          )}
        </>
      )}
    </Panel>
  );
}

function Concept({ of }: { of: FeedBackSite["metering_concept"] }) {
  if (!of) return <Notice tone="soon">{t.feedBack.noConcept}</Notice>;
  return (
    <Facts
      rows={[
        [t.feedBack.concept, of.reference],
        [t.feedBack.approvedOn, date(of.approved_on)],
        [t.feedBack.formelsatz, of.formelsatz],
        [t.feedBack.assignedFrom, date(of.assigned_from)],
      ]}
    />
  );
}

/** One site: its cars now, its plan, its months. */
export function FeedBackSitePage({ id }: { id: string }) {
  const read = useRead<FeedBackView>("/feed-back", EVERY);
  const site = read.data?.sites.find((one) => one.id === id);
  return (
    <Page
      area="feedBack"
      title={site?.name ?? t.areas.feedBack}
      up={{ href: "/feed-back", name: t.areas.feedBack }}
    >
      <Shown read={read} rows={8}>
        {() =>
          site ? (
            <>
              <Panel id="points" title={t.feedBack.points}>
                <Concept of={site.metering_concept} />
                <Table label={t.feedBack.points} head={t.feedBack.pointHead}>
                  {site.points.map((point) => (
                    <Point key={point.station} of={point} />
                  ))}
                </Table>
              </Panel>
              <PlanOf site={site} again={read.again} />
              <Panel id="months" title={t.feedBack.months} note={t.feedBack.monthsNote}>
                {site.months.length === 0 ? (
                  <p className="text-text-2">{t.feedBack.noMonths}</p>
                ) : (
                  <ul>
                    {site.months.map((line) => (
                      <li
                        key={line.month}
                        className="flex flex-wrap items-center justify-between gap-2 border-b border-separator py-2 last:border-0"
                      >
                        <Link href={feedBackUrl(id, line.month)} data-row className="tap font-semibold">
                          {month(line.month)}
                        </Link>
                        <MonthState of={line.standing} />
                      </li>
                    ))}
                  </ul>
                )}
              </Panel>
            </>
          ) : (
            <Empty title={t.feedBack.noSite} />
          )
        }
      </Shown>
    </Page>
  );
}

function Figures({ of }: { of: Figure[] }) {
  return (
    <Table label={t.feedBack.figures} head={t.feedBack.figureHead}>
      {of.map(({ number, value }) => {
        const plain = number.replace(/A11$/, "");
        return (
          <tr key={number}>
            <td className="num whitespace-nowrap">({number})</td>
            <td>{t.feedBack.figure[plain] ?? number}</td>
            <td className="num whitespace-nowrap">{plain === "14" ? value : kwh(value)}</td>
          </tr>
        );
      })}
    </Table>
  );
}

/** The grid operator's quarter hours, taken in whole or refused with the line. */
function Upload({ at, again, had }: { at: string; again: () => void; had: boolean }) {
  const act = useAct<GridValues>(`${at}/grid`, { method: "PUT" });
  const [csv, setCsv] = useState<string>();
  return (
    <Form send={() => csv !== undefined && void act.run({ csv }, again)}>
      <Field
        label={had ? t.feedBack.uploadAgain : t.feedBack.upload}
        hint={t.feedBack.uploadHint}
        type="file"
        accept=".csv,text/csv"
        required
        onChange={(e) => {
          act.reset();
          void e.target.files?.[0]?.text().then(setCsv);
        }}
        error={refusedAt(act.problem, "csv")}
      />
      {act.problem?.field !== "csv" && <Refusal act={act} />}
      <Submit busy={act.busy} look={had ? "quiet" : "strong"} className="justify-self-start">
        {t.feedBack.take}
      </Submit>
    </Form>
  );
}

function Month({ of, at, again }: { of: FeedBackMonthOfText; at: string; again: () => void }) {
  const { write, finance } = useSession();
  const who = useWho();
  const may = write || finance;
  const settle = useAct<Record<string, never>>(`${at}/settle`);
  const { settled, figures, refused } = of;
  const open = figures !== null && (!settled || settled.outdated);
  return (
    <>
      {settled && (
        <Panel
          title={t.feedBack.settledTitle}
          aside={<MonthState of="settled" />}
          note={settled.revision > 1 ? t.months.revision(settled.revision) : undefined}
        >
          {settled.outdated && <Notice tone="soon">{t.feedBack.outdated}</Notice>}
          <Facts rows={[[t.feedBack.settledBy(who(settled.by)), <Time key="at" at={settled.at} />]]} />
          <Figures of={settled.figures} />
          <a
            href={`/api${at}/file`}
            download
            className="tap inline-flex items-center gap-1 justify-self-start font-semibold"
          >
            <Icon name="download" size={14} />
            {t.feedBack.download}
          </a>
        </Panel>
      )}
      {refused && (
        <Panel title={t.feedBack.notYet}>
          <Notice tone={of.grid_at === null ? "soon" : "critical"}>{say(refused)}</Notice>
        </Panel>
      )}
      {open && (
        <Panel title={t.feedBack.wouldBe} note={t.feedBack.sessions(count(of.records))}>
          <Figures of={figures} />
          <Refusal act={settle} />
          {may && (
            <Submit
              type="button"
              busy={settle.busy}
              className="justify-self-start"
              onClick={() => void settle.run({}, again)}
            >
              {settled ? t.feedBack.settleAgain : t.feedBack.settle}
            </Submit>
          )}
        </Panel>
      )}
      <Panel title={t.feedBack.grid} note={t.feedBack.gridNote}>
        {of.grid_at !== null && <Facts rows={[[t.feedBack.takenIn, <Time key="at" at={of.grid_at} />]]} />}
        {may ? (
          <Upload key={of.grid_at} at={at} again={again} had={of.grid_at !== null} />
        ) : (
          <Partial>{t.feedBack.needsRole}</Partial>
        )}
      </Panel>
    </>
  );
}

export function FeedBackMonth({ site, period }: { site: string; period: string }) {
  const at = `/feed-back/${encodeURIComponent(site)}/months/${encodeURIComponent(period)}`;
  const read = useRead<FeedBackMonthOfText>(at);
  const { data } = read;
  return (
    <Page
      area="feedBack"
      title={data ? `${data.name}, ${month(data.month)}` : t.areas.feedBack}
      up={{ href: feedBackUrl(site), name: data?.name ?? t.areas.feedBack }}
    >
      <Shown read={read} rows={8}>
        {(of) => <Month of={of} at={at} again={read.again} />}
      </Shown>
    </Page>
  );
}
