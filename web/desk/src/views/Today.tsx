// Heute: what needs a person today, in the order it needs them, beside the charging success rate.
import type { ReactNode } from "react";
import { useRead } from "../api/client.ts";
import type {
  AgentHold,
  Collision,
  Consignment,
  Delivery,
  DeliveryReading,
  Document,
  Duty,
  Fleet,
  Handover,
  Journal,
  RateView,
  Refusal,
  Station,
  Today as View,
  Window,
} from "../api/schema.ts";
import { Icon } from "../design/Icon";
import { clock, count, date, elapsed, exact, month, percent, today, total, weekday } from "../format.ts";
import { Link, withParams } from "../navigation";
import { Page } from "../Shell";
import { useSession } from "../session";
import {
  ButtonLink,
  Disclosure,
  Empty,
  Facts,
  Notice,
  Onward,
  Panel,
  Shown,
  Status,
  Time,
  type Tone,
  walk,
} from "../ui";
import { say, t } from "../words.ts";
import { Findings } from "./Findings";

const EVERY = 15_000;
const LISTS = ["refused", "silent", "invoices", "consignments", "handovers", "collisions", "agent"] as const;

export const stationUrl = (identity: string) => `/station/${encodeURIComponent(identity)}`;
const slug = (text: string) => text.replace(/[^\w-]/g, "-");
export const toolName = (tool: string) => t.today.tools[tool as keyof typeof t.today.tools] ?? tool;

/** One thing to look at: its state, what it is, why it is here. The hash of its address opens it. */
function Item({
  id,
  tone,
  word,
  title,
  children,
}: {
  id: string;
  tone: Tone;
  word: string;
  title: ReactNode;
  children?: ReactNode;
}) {
  return (
    <li id={id} tabIndex={-1} className="group grid gap-1 border-b border-separator py-3 last:border-0">
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <Status tone={tone}>{word}</Status>
        <span className="min-w-0 flex-1">{title}</span>
        <a
          href={`#${id}`}
          aria-label={`${t.today.link}: ${id}`}
          className="no-print grid size-6 place-items-center rounded-control text-text-2 opacity-0 group-hover:opacity-100 focus-visible:opacity-100"
        >
          <Icon name="copy" size={14} />
        </a>
      </div>
      {children}
    </li>
  );
}

function Group<T>({
  name,
  title,
  page,
  lead,
  stations = false,
  row,
}: {
  name: (typeof LISTS)[number];
  title: string;
  page: { total: number; items: T[]; older: number | null };
  lead?: ReactNode;
  stations?: boolean;
  row: (item: T) => ReactNode;
}) {
  const url = new URL(window.location.href);
  const moved = url.searchParams.has(name);
  if (!page.total && !moved) return null;
  return (
    <section id={name} aria-labelledby={`${name}-title`} className="grid gap-1">
      <h3 id={`${name}-title`} className="text-title3 font-semibold">
        {title} <span className="num font-normal text-text-2">{count(page.total)}</span>
      </h3>
      {lead}
      <ol onKeyDown={walk}>{page.items.map(row)}</ol>
      {(page.older !== null || moved) && (
        <p className="no-print flex flex-wrap gap-4 text-callout text-text-2">
          <span>{t.common.of(count(page.items.length), count(page.total))}</span>
          {moved && (
            <Link className="tap" href={withParams({ [name]: null })}>
              {stations ? t.common.start : t.common.newest}
            </Link>
          )}
          {page.older !== null && (
            <Link className="tap" href={withParams({ [name]: page.older })}>
              {stations ? t.common.more : t.common.older}
            </Link>
          )}
        </p>
      )}
    </section>
  );
}

const Refused = ({ item }: { item: Refusal }) => (
  <Item
    id={`s-${item.position}`}
    tone="critical"
    word={t.today.notBilled}
    title={
      <>
        <Link href={`/sessions/${item.position}`} data-row className="font-semibold">
          {t.today.session} {item.transaction}
        </Link>{" "}
        · <Link href={stationUrl(item.identity)}>{item.identity}</Link>
      </>
    }
  >
    <p>
      {say(item.why.headline)}{" "}
      {item.why.cite && <span className="text-callout text-text-2">{item.why.cite}</span>}
    </p>
    <Findings why={item.why} />
  </Item>
);

const Silent = ({ item }: { item: Station }) => (
  <Item
    id={`cp-${slug(item.identity)}`}
    tone="critical"
    word={t.presence.offline}
    title={
      <>
        <Link href={stationUrl(item.identity)} data-row className="font-semibold">
          {item.identity}
        </Link>{" "}
        · {[item.evse, item.carrier ?? item.network].filter(Boolean).join(" · ")}
      </>
    }
  >
    <p>
      {t.today.heard} <Time at={item.silent_since} relative /> · {t.today.beat(count(item.heartbeat_secs))}
    </p>
    {item.reserved_until && (
      <p>
        <Status tone="info">
          {t.today.held} {clock(item.reserved_until)}
        </Status>
      </p>
    )}
    {item.note && <p className="border-l-2 border-separator pl-2 text-text-2">{item.note}</p>}
  </Item>
);

/** Silent stations by network: one network with all of them is an outage, not a fault. */
function Networks({ fleet }: { fleet: Fleet }) {
  const shares = fleet.networks.filter((share) => share.silent > 0);
  if (!shares.length) return null;
  const all = shares.length === 1 && shares[0]?.silent === fleet.silent.total && fleet.silent.total > 1;
  return (
    <p className="text-callout text-text-2">
      {t.today.networks}:{" "}
      {shares.map((share, i) => (
        <span key={share.network}>
          {i > 0 && " · "}
          <Link href={`/stations?${new URLSearchParams({ q: `${share.network} offline` })}`}>
            {share.carrier ?? share.network}
          </Link>{" "}
          {t.today.networkSilent(count(share.silent), count(share.stations))}
        </span>
      ))}
      {all && `. ${t.today.outage}`}
    </p>
  );
}

const Held = ({ item }: { item: AgentHold }) => (
  <Item
    id={`a-${slug(`${item.station}-${item.tool}`)}`}
    tone="critical"
    word={t.today.agentUnanswered}
    title={
      <>
        <strong className="font-semibold">{toolName(item.tool)}</strong> ·{" "}
        <Link href={`${stationUrl(item.station)}#agents`} data-row>
          {item.station}
        </Link>
      </>
    }
  >
    <p>
      {t.today.sentBy} {item.agent}, <Time at={item.at} relative />
    </p>
  </Item>
);

const Sent = ({ item }: { item: Consignment }) => {
  const refused = item.delivery === "refused";
  return (
    <Item
      id={`c-${slug(item.key)}`}
      tone={refused ? "critical" : "info"}
      word={refused ? t.today.refusedBadge : t.today.pendingBadge}
      title={
        <>
          <strong className="font-semibold">{item.key}</strong> → {item.recipient}
        </>
      }
    >
      <p>{refused ? (item.reason ?? t.today.noReason) : t.today.notTaken}</p>
    </Item>
  );
};

export const LastTap = ({ last }: { last: Collision["last"] }) =>
  last ? (
    <>
      <Time at={last.at} relative />,{" "}
      {last.outcome === "accepted" && last.party ? t.today.allowedBy(last.party) : t.today.tapRefused}
    </>
  ) : (
    t.today.noTap
  );
const Shared = ({ item }: { item: Collision }) => (
  <Item
    id={`k-${slug(item.card).slice(0, 16)}`}
    tone="info"
    word={t.today.collisionBadge}
    title={<strong className="font-semibold">{t.today.cardEnds(item.last4)}</strong>}
  >
    <p>{item.holders.join(", ")}</p>
    <p className="text-text-2">
      {t.today.lastTap}: <LastTap last={item.last} />
    </p>
  </Item>
);

const Invoice = ({ item }: { item: Document }) => {
  const rejected = typeof item.submission === "object" && "rejected" in item.submission;
  return (
    <Item
      id={`i-${slug(item.number)}`}
      tone={rejected ? "critical" : "info"}
      word={rejected ? t.today.rejected : t.today.waiting}
      title={
        <>
          <strong className="font-semibold">{item.number}</strong> ·{" "}
          <span className="num">{total(item.total)}</span>
        </>
      }
    >
      <p>
        {typeof item.submission === "object" && "rejected" in item.submission
          ? item.submission.rejected.reason
          : t.today.issuedHint}
      </p>
    </Item>
  );
};

const Handed = ({ item }: { item: Handover }) => (
  <Item
    id={`h-${slug(item.reference)}`}
    tone={item.state === "refused" ? "critical" : "info"}
    word={t.handovers.states[item.state] ?? item.state}
    title={
      <strong className="font-semibold">
        {t.handovers.kinds[item.kind] ?? item.kind}
        {item.period && ` ${month(item.period)}`}
      </strong>
    }
  >
    {(item.account || item.reason) && <p>{[item.account, item.reason].filter(Boolean).join(" · ")}</p>}
  </Item>
);

function Due({ item }: { item: Duty }) {
  const when =
    item.days < 0
      ? t.today.inForce(date(item.from))
      : item.days === 0
        ? t.today.dueToday
        : item.days === 1
          ? t.today.dueTomorrow
          : t.today.dueIn(count(item.days));
  return (
    <Item
      id={`d-${slug(item.id)}`}
      tone={item.days <= 0 ? "critical" : item.days <= 30 ? "soon" : "info"}
      word={when}
      title={
        <>
          <strong className="font-semibold">{say(item.title)}</strong>{" "}
          <span className="text-callout text-text-2">{item.citation}</span>
        </>
      }
    >
      <p className="text-text-2">
        {say(item.binds)} · <time dateTime={item.from}>{date(item.from)}</time>
      </p>
    </Item>
  );
}

function Down({ owner, since, why }: { owner: string; since: string; why: { de: string; en: string } }) {
  return (
    <Notice
      tone="critical"
      title={`${t.today.down(owner)}, ${t.time.since} ${clock(since, true)} (${say(why)})`}
    >
      {t.today.downHint}
    </Notice>
  );
}

function Queue({ view }: { view: View }) {
  const session = useSession();
  const { csmsd, billd, roamd, duties } = view;
  const fleet = csmsd.state === "up" ? csmsd.view : undefined;
  const bills = billd.state === "up" ? billd.view : undefined;
  const partners = roamd.state === "up" ? roamd.view : undefined;
  const waiting =
    (fleet ? fleet.refused.total + fleet.silent.total + fleet.agent_holds.total : 0) +
    (bills ? bills.invoices.total + bills.handovers.total : 0) +
    (partners ? partners.consignments.total + partners.collisions.total : 0) +
    duties.length;
  const down = [
    ["csmsd", csmsd],
    ["billd", billd],
    ["roamd", roamd],
  ] as const;
  const allUp = down.every(([, reading]) => reading.state === "up");
  return (
    <Panel
      id="queue"
      title={
        <>
          {t.today.needs}{" "}
          {waiting > 0 && <span className="num font-normal text-text-2">{count(waiting)}</span>}
        </>
      }
      className="content-start"
    >
      <div className="grid gap-5">
        {down.map(
          ([owner, reading]) =>
            reading.state === "down" && (
              <Down key={owner} owner={owner} since={reading.since} why={reading.why} />
            ),
        )}
        {waiting === 0 && allUp && <Notice tone="done">{t.today.calm}</Notice>}
        {fleet && (
          <>
            <Group
              name="agent"
              title={t.today.agents}
              page={fleet.agent_holds}
              lead={<p className="text-callout text-text-2">{t.today.agentHint}</p>}
              row={(item) => <Held key={item.station + item.tool} item={item} />}
            />
            <Group
              name="refused"
              title={t.today.refused}
              page={fleet.refused}
              row={(item) => <Refused key={item.position} item={item} />}
            />
            <Group
              name="silent"
              title={t.today.silent}
              page={fleet.silent}
              stations
              lead={<Networks fleet={fleet} />}
              row={(item) => <Silent key={item.identity} item={item} />}
            />
          </>
        )}
        {partners && (
          <>
            <Group
              name="collisions"
              title={t.today.collisions}
              page={partners.collisions}
              lead={<p className="text-callout text-text-2">{t.roaming.collisionHint}</p>}
              row={(item) => <Shared key={item.card} item={item} />}
            />
            <Group
              name="consignments"
              title={t.today.consignments}
              page={partners.consignments}
              row={(item) => <Sent key={item.key + item.recipient} item={item} />}
            />
          </>
        )}
        {bills && (
          <>
            <Group
              name="handovers"
              title={t.today.handovers}
              page={bills.handovers}
              lead={
                bills.handovers.total > 0 &&
                (session.finance ? (
                  <Onward href="/handovers">{t.handovers.title}</Onward>
                ) : (
                  <p className="text-callout text-text-2">{t.handovers.needsFinance}</p>
                ))
              }
              row={(item) => <Handed key={item.reference} item={item} />}
            />
            <Group
              name="invoices"
              title={t.today.invoices}
              page={bills.invoices}
              row={(item) => <Invoice key={item.number} item={item} />}
            />
          </>
        )}
        {duties.length > 0 && (
          <section id="duties" aria-labelledby="duties-title" className="grid gap-1">
            <h3 id="duties-title" className="text-title3 font-semibold">
              {t.today.duties} <span className="num font-normal text-text-2">{count(duties.length)}</span>
            </h3>
            <ol>
              {duties.map((item) => (
                <Due key={item.id} item={item} />
              ))}
            </ol>
          </section>
        )}
      </div>
    </Panel>
  );
}

/** A share drawn as a bar; the words beside it say the same. */
export function Bar({ rate, label }: { rate: RateView; label: string }) {
  return (
    <svg
      viewBox="0 0 100 4"
      preserveAspectRatio="none"
      role="img"
      aria-label={label}
      className="h-1.5 w-full overflow-hidden rounded-full"
    >
      <rect width="100" height="4" className="fill-fill-strong" />
      <rect
        width={rate.attempted ? (100 * rate.billed) / rate.attempted : 0}
        height="4"
        className="fill-accent"
      />
    </svg>
  );
}

function Rate({ title, none, window }: { title: string; none: string; window: Window }) {
  const rate = window.estate;
  const of = t.today.billedOf(count(rate.billed), count(rate.attempted));
  if (!rate.attempted)
    return (
      <div>
        <h3 className="text-callout text-text-2">{title}</h3>
        <p>{none}</p>
      </div>
    );
  return (
    <div className="grid content-start gap-1.5">
      <h3 className="text-callout text-text-2">{title}</h3>
      <p className="num text-large-title font-semibold">{percent(rate.percent)}</p>
      <Bar rate={rate} label={`${title}: ${of}`} />
      <p className="num text-callout text-text-2">{of}</p>
      {rate.failed.length > 0 ? (
        <>
          <h4 className="mt-1 text-callout text-text-2">{t.today.failed}</h4>
          <ul className="grid gap-0.5">
            {rate.failed.map((failed) => (
              <li key={failed.cause.de} className="flex justify-between gap-3">
                <span>{say(failed.cause)}</span>
                <span className="num">{count(failed.count)}</span>
              </li>
            ))}
          </ul>
        </>
      ) : (
        <p className="text-callout text-text-2">{t.today.allBilled}</p>
      )}
      {window.worst.length > 0 && (
        <>
          <h4 className="mt-1 text-callout text-text-2">{t.today.weakest}</h4>
          <ol className="grid gap-0.5">
            {window.worst.map((weak) => (
              <li key={weak.point} className="flex justify-between gap-3">
                <Link href={stationUrl(weak.point)} className="tap min-w-0 wrap-anywhere">
                  {weak.point}
                </Link>
                <span className="num whitespace-nowrap">{percent(weak.rate.percent)}</span>
              </li>
            ))}
          </ol>
        </>
      )}
    </div>
  );
}

/** Seven days as bars: how many sessions there were, and how many of them were billed. */
function Week({ days }: { days: Fleet["days"] }) {
  const most = Math.max(1, ...days.map((day) => day.rate.attempted));
  return (
    <figure className="grid gap-1.5">
      <figcaption className="text-callout text-text-2">{t.today.daily}</figcaption>
      <ol className="flex h-24 items-end gap-1.5">
        {days.map((day) => {
          const says = day.rate.attempted
            ? t.today.billedOf(count(day.rate.billed), count(day.rate.attempted))
            : t.today.noSessions;
          return (
            <li
              key={day.date}
              className="grid h-full flex-1 grid-rows-[1fr_auto] gap-1"
              title={`${date(day.date)}: ${says}`}
            >
              <svg viewBox="0 0 10 100" preserveAspectRatio="none" aria-hidden="true" className="size-full">
                <rect
                  x="0"
                  width="10"
                  y={100 - (100 * day.rate.attempted) / most}
                  height={(100 * day.rate.attempted) / most}
                  className="fill-fill-strong"
                />
                <rect
                  x="0"
                  width="10"
                  y={100 - (100 * day.rate.billed) / most}
                  height={(100 * day.rate.billed) / most}
                  className="fill-chart-1"
                />
              </svg>
              <span className="text-center text-caption text-text-2">
                <time dateTime={day.date}>{weekday(day.date)}</time>
                <span className="sr-only">: {says}</span>
              </span>
            </li>
          );
        })}
      </ol>
    </figure>
  );
}

function Rates({ fleet }: { fleet: Fleet }) {
  const session = useSession();
  return (
    <Panel id="rate" title={t.today.rate}>
      {fleet.station_count === 0 ? (
        <Empty title={t.today.first}>
          {session.write && (
            <ButtonLink strong href="/stations/new">
              {t.today.addFirst}
            </ButtonLink>
          )}
        </Empty>
      ) : (
        <>
          <div className="grid grid-cols-2 gap-5">
            <Rate title={t.today.day} none={t.today.noneToday} window={fleet.today} />
            <Rate title={t.today.week} none={t.today.noneWeek} window={fleet.week} />
          </div>
          <Week days={fleet.days} />
          <Onward href="/reliability">{t.today.report}</Onward>
        </>
      )}
    </Panel>
  );
}

function Pending({ view, now }: { view: Delivery; now: string }) {
  const { pending_since: since } = view;
  if (since) {
    const waited = elapsed(since, now);
    const late = Date.parse(now) - Date.parse(since) > 60_000;
    return (
      <Notice tone={late || !waited ? "critical" : "info"} title={`${t.today.openChange}: ${exact(since)}`}>
        {waited ? (late ? t.today.overdue : t.today.awaiting) : t.today.checkClock}
      </Notice>
    );
  }
  if (view.problem)
    return (
      <Notice tone="critical" title={t.today.checkSource}>
        <span lang="en">{view.problem}</span>
      </Notice>
    );
  if (!view.snapshot_at) return <Notice tone="critical">{t.today.neverDelivered}</Notice>;
  return <Notice tone="done">{t.today.allDelivered}</Notice>;
}

function Deliveries({ reading, now }: { reading: DeliveryReading | null; now: string }) {
  if (!reading)
    return (
      <Panel id="publication" title={t.today.delivery}>
        <p className="text-text-2">{t.today.noPublisher}</p>
      </Panel>
    );
  if (reading.state === "down")
    return (
      <Panel id="publication" title={t.today.delivery}>
        <Down owner="poid" since={reading.since} why={reading.why} />
      </Panel>
    );
  const view = reading.view;
  const known = (n: number | null) => (n === null ? t.common.unknown : count(n));
  const at = (instant: string | null) => (instant ? <Time at={instant} /> : t.today.noAck);
  const took = view.last_source_change && view.last_measured_at;
  return (
    <Panel id="publication" title={t.today.delivery}>
      <Pending view={view} now={now} />
      <Facts
        rows={[
          [t.today.lastAck, at(view.accepted_at)],
          [
            t.today.changeToAck,
            took && view.last_source_change && view.last_measured_at
              ? (elapsed(view.last_source_change, view.last_measured_at) ?? t.today.clocksDisagree)
              : t.common.unknown,
          ],
          [t.today.late, count(view.missed_deadlines)],
        ]}
      />
      <Disclosure summary={t.today.detail}>
        <Facts
          rows={[
            [t.today.snapshot, at(view.snapshot_at)],
            [t.today.deltas, count(view.changes)],
            [t.today.tries, known(view.attempts)],
            [
              t.today.table,
              <>
                {at(view.static_accepted_at)} · {t.today.tries}: {known(view.static_attempts)}
              </>,
            ],
          ]}
        />
      </Disclosure>
    </Panel>
  );
}

function Journals({ journals }: { journals: Journal[] }) {
  return (
    <Panel id="journals" title={t.today.journals}>
      {journals.length === 0 && <p className="text-text-2">{t.today.notWitnessed}</p>}
      <ul className="grid gap-3">
        {journals.map((journal) => (
          <li key={journal.daemon} className="grid gap-0.5">
            <p className="flex flex-wrap items-center gap-2">
              <strong className="font-semibold">{journal.daemon}</strong>
              {journal.alarm ? (
                <Status tone="critical">{say(journal.alarm.word)}</Status>
              ) : (
                <Status tone="done">{t.today.witnessed}</Status>
              )}
            </p>
            {journal.alarm ? (
              <p>{say(journal.alarm.says)}</p>
            ) : (
              <p className="text-callout text-text-2">
                {t.today.at(count(journal.position))}, {clock(journal.at)} ·{" "}
                {journal.key_from_estate ? t.today.keyFromEstate : t.today.keyPinned}
              </p>
            )}
          </li>
        ))}
      </ul>
    </Panel>
  );
}

export function Today({ url }: { url: URL }) {
  const at = new URLSearchParams();
  for (const list of LISTS) {
    const cursor = url.searchParams.get(list);
    if (cursor) at.set(list, cursor);
  }
  const read = useRead<View>(`/today${at.size ? `?${at}` : ""}`, EVERY);
  return (
    <Page area="today" title={t.areas.today} width="wide">
      <Shown read={read} rows={8}>
        {(view) => (
          <>
            <p className="text-text-2">
              {today(view.now)} · {t.time.asOf} <time dateTime={view.now}>{clock(view.now)}</time>
            </p>
            <div className="grid items-start gap-4 lg:grid-cols-[minmax(0,1fr)_22rem]">
              <Queue view={view} />
              <div className="grid min-w-0 gap-4">
                {view.csmsd.state === "up" && <Rates fleet={view.csmsd.view} />}
                <Deliveries reading={view.publication} now={view.now} />
                <Journals journals={view.journals} />
              </div>
            </div>
          </>
        )}
      </Shown>
    </Page>
  );
}
