// The sites a grid operator may limit under § 14a: what is allowed now and why, what each point may
// draw and whether it said so, what happened, and the evidence as a file. sited decides; this shows.
import { useState } from "react";
import { useRead } from "../api/client.ts";
import type {
  ControlledSite,
  SiteEvent,
  SiteNow,
  SitePoint,
  SiteToday,
  Sites as View,
} from "../api/schema.ts";
import { Icon } from "../design/Icon";
import { clock, daysAgo, quantity } from "../format.ts";
import { Link } from "../navigation";
import { Page } from "../Shell";
import { Empty, Facts, Field, Notice, Panel, Row, Shown, Status, Table, Time, type Tone } from "../ui";
import { say, t } from "../words.ts";
import { stationUrl } from "./Today";

const EVERY = 10_000;
const kw = (text: string) => quantity(text, "kW");
export const siteUrl = (id: string) => `/sites/${encodeURIComponent(id)}`;

type Brief = Pick<SiteNow, "state" | "ceiling_kw" | "control_box"> & { held?: boolean };
/** The state of a site in two or three words, and how much it matters. */
export function standing(site: Brief): [Tone, string] {
  if (site.state === "released")
    return site.control_box.connected ? ["done", t.sites.full] : ["soon", t.sites.gone];
  if (site.state === "limited" || (site.state === "init" && site.held))
    return ["info", t.sites.limited(kw(site.ceiling_kw))];
  if (site.state === "init") return ["soon", t.sites.starting(kw(site.ceiling_kw))];
  if (site.state === "failsafe") return ["critical", t.sites.failsafe(kw(site.ceiling_kw))];
  return ["critical", t.sites.autonomous];
}

/** What the state means, in a sentence. */
function meaning(site: SiteNow): string {
  if (site.held) return t.sites.meaning.held;
  // Below the Mindestleistung the site keeps to that [BK6-22-300 Anlage 1 Ziff. 4.5].
  const floor = site.ceiling_kw === site.minimum_kw && site.limit_kw !== site.ceiling_kw;
  if (site.state === "limited" && site.limit_kw !== null && floor)
    return t.sites.meaning.floor(kw(site.limit_kw), kw(site.ceiling_kw));
  return t.sites.meaning[site.state];
}

function Point({ of }: { of: SitePoint }) {
  const [tone, word]: [Tone | undefined, string] = !of.connected
    ? ["soon", t.sites.offline]
    : of.controlled
      ? ["done", t.sites.confirmed]
      : of.said === null
        ? [undefined, t.sites.asking]
        : ["critical", t.sites.disobeys];
  return (
    <tr>
      <td>
        <Link href={stationUrl(of.identity)} data-row className="tap font-semibold">
          {of.identity}
        </Link>
        <span className="block text-callout text-text-2">{of.evse}</span>
      </td>
      <td>{of.charging ? t.sites.charging : t.sites.idle}</td>
      <td className="num whitespace-nowrap">{kw(of.allowed_kw)}</td>
      <td className="num whitespace-nowrap">{kw(of.standing_kw)}</td>
      <td>
        <Status tone={tone}>{word}</Status>
        {!of.controlled && of.said !== null && (
          <span className="block text-callout text-text-2">
            <span lang="en">{of.said}</span>
            {of.said_at && (
              <>
                {" · "}
                <Time at={of.said_at} />
              </>
            )}
          </span>
        )}
      </td>
    </tr>
  );
}

/** What happened, in a sentence. */
export function told(event: SiteEvent): string {
  const { said } = t.sites;
  switch (event.event) {
    case "started":
      return event.held ? said.startedHeld(kw(event.held.kw)) : said.started;
    case "instructed": {
      const asked = !event.active
        ? said.released
        : event.kw === null
          ? said.unreadable
          : said.limit(kw(event.kw));
      return event.accepted ? asked : said.refused(asked, event.reason ?? t.today.noReason);
    }
    case "failsafe_written":
      return said.failsafe(kw(event.failsafe.kw));
    case "entered":
      return said.entered(t.sites.states[event.state], kw(event.ceiling_kw));
    case "control_box":
      return event.connected ? said.boxThere : said.boxGone;
    case "csms":
      return event.reachable ? said.csmsThere : said.csmsGone;
    case "told": {
      const now = kw(event.now_kw ?? event.standing_kw);
      return event.confirmed ? said.told(event.station, now) : said.toldNot(event.station, now, event.said);
    }
  }
}

/** The evidence of a period as a file [BK6-22-300 Anlage 1 Ziff. 7.4]. */
function Evidence({ id }: { id: string }) {
  const [from, setFrom] = useState(() => daysAgo(30));
  const [to, setTo] = useState(() => daysAgo(0));
  const days = (Date.parse(to) - Date.parse(from)) / 86_400_000;
  const fits = days >= 0 && days < 366;
  return (
    <Panel id="evidence" title={t.sites.evidence} note={t.sites.evidenceNote}>
      <Row className="items-start!">
        <Field
          type="date"
          name="from"
          label={t.sites.from}
          value={from}
          max={to}
          onChange={(e) => setFrom(e.target.value)}
        />
        <Field
          type="date"
          name="to"
          label={t.sites.to}
          value={to}
          min={from}
          onChange={(e) => setTo(e.target.value)}
          error={fits ? undefined : t.sites.period}
        />
      </Row>
      {fits && (
        <a
          href={`/api${siteUrl(id)}/evidence?${new URLSearchParams({ from, to })}`}
          download
          className="tap inline-flex items-center gap-1 justify-self-start font-semibold"
        >
          <Icon name="download" size={14} />
          {t.sites.download}
        </a>
      )}
    </Panel>
  );
}

function Now({ site }: { site: SiteNow }) {
  const [tone, word] = standing(site);
  return (
    <>
      <Panel id="state" title={t.sites.now} aside={<Status tone={tone}>{word}</Status>}>
        <p className="measure">{meaning(site)}</p>
        {!site.csms.connected && <Notice tone="critical">{t.sites.noCsms}</Notice>}
        <Facts
          rows={[
            [
              t.sites.ceiling,
              <strong key="c" className="num font-semibold">
                {kw(site.ceiling_kw)}
              </strong>,
            ],
            site.limit_kw !== null && site.state === "limited" && [t.sites.asked, kw(site.limit_kw)],
            [t.sites.since, <Time key="s" at={site.since} relative />],
            site.until !== null && [t.sites.until, <Time key="u" at={site.until} />],
            [
              t.sites.box,
              <>
                {site.control_box.connected ? t.sites.there : t.sites.silent}
                {site.control_box.since && (
                  <>
                    {`, ${t.time.since} `}
                    <Time at={site.control_box.since} relative />
                  </>
                )}
              </>,
            ],
            [t.sites.connection, kw(site.connection_kw)],
            [t.sites.minimum, kw(site.minimum_kw)],
            [t.sites.fallback, kw(site.failsafe_kw)],
          ]}
        />
      </Panel>
      <Panel id="points" title={t.sites.points} note={t.sites.pointsNote}>
        <Table
          label={t.sites.points}
          head={[t.sites.point, t.sites.car, t.sites.allowed, t.sites.standing, t.sites.answer]}
        >
          {site.points.map((point) => (
            <Point key={point.identity} of={point} />
          ))}
        </Table>
      </Panel>
      <Panel id="history" title={t.sites.history}>
        <ol className="grid gap-1.5">
          {site.history.map((event) => (
            <li key={event.at + told(event)} className="grid gap-x-4 sm:grid-cols-[12rem_minmax(0,1fr)]">
              <span className="num text-text-2">
                <Time at={event.at} />
              </span>
              <span className="min-w-0 wrap-anywhere">{told(event)}</span>
            </li>
          ))}
        </ol>
      </Panel>
    </>
  );
}

function Shows({ site }: { site: ControlledSite }) {
  if (site.sited.state === "down")
    return (
      <Notice
        tone="critical"
        title={`${t.today.down("sited")}, ${t.time.since} ${clock(site.sited.since, true)} (${say(site.sited.why)})`}
      >
        {t.sites.away}
      </Notice>
    );
  return (
    <>
      <Now site={site.sited.view} />
      <Evidence id={site.id} />
    </>
  );
}

export function Site({ id }: { id: string }) {
  const read = useRead<ControlledSite>(siteUrl(id), EVERY);
  return (
    <Page area="sites" title={read.data?.name ?? t.areas.sites} up={{ href: "/sites", name: t.areas.sites }}>
      <Shown read={read} rows={8}>
        {(site) => <Shows site={site} />}
      </Shown>
    </Page>
  );
}

export function Sites() {
  const read = useRead<View>("/sites", EVERY);
  return (
    <Page area="sites" title={t.areas.sites}>
      <Shown read={read}>
        {({ sites }) =>
          sites.length === 0 ? (
            <Empty title={t.sites.none}>
              <p>{t.sites.noneHint}</p>
            </Empty>
          ) : (
            <Panel note={t.sites.intro} title={t.sites.title}>
              <ul>
                {sites.map((site) => (
                  <OnList key={site.id} site={site} />
                ))}
              </ul>
            </Panel>
          )
        }
      </Shown>
    </Page>
  );
}

/** One site in a line: what it is allowed now, and what is wrong there. */
export function OnList({ site }: { site: ControlledSite | SiteToday }) {
  const up = site.sited.state === "up" ? site.sited.view : undefined;
  const [tone, word]: [Tone, string] = up ? standing(up) : ["critical", t.today.down("sited")];
  return (
    <li
      id={`site-${site.id}`}
      tabIndex={-1}
      className="grid gap-1 border-b border-separator py-3 last:border-0"
    >
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <Status tone={tone}>{word}</Status>
        <Link href={siteUrl(site.id)} data-row className="tap font-semibold">
          {site.name}
        </Link>
        {up && (
          <span className="text-callout text-text-2">
            {t.time.since} <Time at={up.since} />
          </span>
        )}
      </div>
      {up && !up.control_box.connected && <p>{t.sites.boxSilent}</p>}
      {up && "disobeying" in up && up.disobeying.length > 0 && (
        <p>{t.sites.disobeying(up.disobeying.join(", "))}</p>
      )}
    </li>
  );
}
