// One station: is it there, what does it charge, where is it, what happened to it, and what a person
// can do about it.
import { type ReactNode, useEffect, useState } from "react";
import { useAct, useRead } from "../api/client.ts";
import type { Afir, Map as Drawn, RateView, Shown as Seen, Sheet, StationView } from "../api/schema.ts";
import { clock, count, date, left, percent, quantity, years } from "../format.ts";
import { Link, navigate } from "../navigation";
import { Page } from "../Shell";
import { useSession, useWho } from "../session";
import {
  Area,
  Button,
  ButtonLink,
  Disclosure,
  Facts,
  Field,
  Form,
  Notice,
  Outside,
  Panel,
  Refusal,
  Row,
  refusedAt,
  Select,
  Shown,
  Status,
  Submit,
  Table,
  Time,
} from "../ui";
import { say, t } from "../words.ts";
import { FleetMap } from "./FleetMap";
import { InstallerSheet } from "./StationForm";
import { PresenceStatus } from "./Stations";
import { toolName } from "./Today";

type Part = { view: StationView; api: string; again: () => void };

function Head({ view }: { view: StationView }) {
  const { write } = useSession();
  const { station } = view;
  const presence = station.presence;
  return (
    <div className="flex flex-wrap items-center justify-between gap-3">
      <p className="flex flex-wrap items-center gap-2">
        <PresenceStatus state={presence?.state ?? "unknown"} />
        {presence ? (
          <span className="text-text-2">
            {presence.state === "online" ? t.station.since : t.station.lastHeard}{" "}
            <Time
              at={presence.state === "online" ? presence.since : (presence.last_heard ?? presence.since)}
              relative
            />
          </span>
        ) : (
          <span className="text-text-2">{t.station.never}</span>
        )}
      </p>
      {write && (
        <ButtonLink href={`/station/${encodeURIComponent(station.identity)}/edit`} icon="tune">
          {t.station.edit}
        </ButtonLink>
      )}
    </div>
  );
}

function Agents({ view, api, again }: Part) {
  const { write } = useSession();
  const settle = useAct<{ tool: string }>(
    ({ tool }) => `${api}/agent-holds/${encodeURIComponent(tool)}/settle`,
  );
  const holds = view.station.agent_holds;
  if (!holds.length) return null;
  return (
    <Panel id="agents" title={t.station.agents} note={t.today.agentHint}>
      <ul className="grid gap-3">
        {holds.map((hold) => (
          <li key={hold.tool} className="flex flex-wrap items-center gap-2">
            <Status tone="critical">{t.today.agentUnanswered}</Status>
            <span className="min-w-0 flex-1">
              <strong className="font-semibold">{toolName(hold.tool)}</strong>, {t.today.sentBy} {hold.agent},{" "}
              <Time at={hold.at} relative />
            </span>
            {write && (
              <Button
                aria-label={t.station.settleLabel(toolName(hold.tool))}
                disabled={settle.busy}
                onClick={() => void settle.run({ tool: hold.tool }, again)}
              >
                {t.station.settle}
              </Button>
            )}
          </li>
        ))}
      </ul>
      {write && <p className="text-callout text-text-2">{t.station.settleHint}</p>}
      <Refusal act={settle} />
    </Panel>
  );
}

/** The certificate the station proves itself with, and a way to a new one. */
function Certificate({ view, api, again }: Part) {
  const { write } = useSession();
  const renew = useAct<Record<string, never>>(`${api}/certificate`);
  const held = view.station.certificate;
  if (!held) return null;
  return (
    <Panel id="certificate" title={t.station.certificate}>
      <Facts
        rows={[
          [
            t.station.certificateKey,
            held.key === "P-384" ? (
              held.key
            ) : (
              <>
                {held.key} <Status tone="soon">{t.station.oldCurve}</Status>
              </>
            ),
          ],
          [t.station.validUntil, <Time key="expires" at={held.expires} />],
          held.signed_unused && [
            t.station.renewal,
            <>
              {t.station.signedUnused} <Time at={held.signed_unused} relative />
            </>,
          ],
        ]}
      />
      {write && held.renewable && (
        <Button disabled={renew.busy} onClick={() => void renew.run({}, again)}>
          {t.station.renew}
        </Button>
      )}
      <Refusal act={renew} />
    </Panel>
  );
}

const HOLDS = [15, 30, 60, 120, 240, 480];
function Reservation({ view, api, again }: Part) {
  const who = useWho();
  const { write } = useSession();
  const reserve = useAct<{ uid: string; minutes: number; reason: string }>(`${api}/reservations`, {
    confirms: true,
  });
  const cancel = useAct<{ number: number }>(({ number }) => `${api}/reservations/${number}/cancel`);
  const held = view.station.reservation;
  return (
    <Panel id="reservation" title={t.station.reservation}>
      {held ? (
        <>
          <p className="flex flex-wrap items-center gap-2">
            <Status tone="info">{t.station.reserved}</Status>
            {t.station.until(clock(held.until), left(held.until, new Date().toISOString()))}
          </p>
          <p className="text-text-2">
            {t.station.forCard} {held.card}, {t.station.by} {who(held.by)}
          </p>
          {write && (
            <Button
              className="justify-self-start"
              disabled={cancel.busy}
              onClick={() => void cancel.run({ number: held.number }, again)}
            >
              {t.station.cancelReservation}
            </Button>
          )}
          <Refusal act={cancel} />
        </>
      ) : (
        <p className="text-text-2">{t.station.noReservation}</p>
      )}
      {write && !held && (
        <Disclosure summary={t.station.reserve}>
          <Form
            send={(fields) =>
              void reserve.run(
                {
                  uid: (fields.uid ?? "").trim(),
                  minutes: Number.parseInt(fields.minutes ?? "", 10),
                  reason: (fields.reason ?? "").trim(),
                },
                again,
              )
            }
          >
            <Field label={t.station.uid} name="uid" required maxLength={36} placeholder="04A1B2C3D4E5F6" />
            <Select
              label={t.station.howLong}
              name="minutes"
              defaultValue="30"
              options={HOLDS.map((m) => [
                String(m),
                m < 60 ? quantity(String(m), "min") : quantity(String(m / 60), "h"),
              ])}
            />
            <Field
              label={t.station.whatFor}
              name="reason"
              required
              maxLength={200}
              hint={t.station.whatForHint}
            />
            <p className="text-callout text-text-2">{t.station.reserveHint}</p>
            <Submit busy={reserve.busy} look="quiet" className="justify-self-start">
              {t.station.hold}
            </Submit>
          </Form>
        </Disclosure>
      )}
      <Refusal act={reserve} />
    </Panel>
  );
}

const UNDO_MS = 10_000;
function Notes({ view, api, again }: Part) {
  const who = useWho();
  const { write } = useSession();
  const add = useAct<{ text: string }>(`${api}/notes`, { confirms: true });
  const remove = useAct<{ number: number }>(({ number }) => `${api}/notes/${number}/remove`);
  const [gone, setGone] = useState<string>();
  // Only a note of one's own empties the form; a colleague's leaves what is being written.
  const [saved, setSaved] = useState(0);
  useEffect(() => {
    if (!gone) return;
    const timer = window.setTimeout(() => setGone(undefined), UNDO_MS);
    return () => window.clearTimeout(timer);
  }, [gone]);
  const notes = view.station.notes;
  return (
    <Panel id="notes" title={t.station.notes}>
      {notes.length === 0 && <p className="text-text-2">{t.station.noNotes}</p>}
      <ol className="grid gap-3">
        {notes.map((note) => (
          <li key={note.number} className="grid gap-0.5 border-l-2 border-separator pl-3">
            <p className="whitespace-pre-wrap">{note.text}</p>
            <p className="flex flex-wrap items-center gap-2 text-callout text-text-2">
              {who(note.by)}, <Time at={note.at} />
              {write && (
                <Button
                  aria-label={t.station.removeNote(note.number)}
                  disabled={remove.busy}
                  onClick={() =>
                    void remove.run({ number: note.number }, () => {
                      setGone(note.text);
                      again();
                    })
                  }
                >
                  {t.station.remove}
                </Button>
              )}
            </p>
          </li>
        ))}
      </ol>
      <div role="status">
        {gone && (
          <Row>
            {t.station.removed}
            <Button
              icon="undo"
              disabled={add.busy}
              onClick={() =>
                void add.run({ text: gone }, () => {
                  setGone(undefined);
                  again();
                })
              }
            >
              {t.station.undo}
            </Button>
          </Row>
        )}
      </div>
      <Refusal act={remove} />
      {write && (
        <Disclosure summary={t.station.addNote}>
          <Form
            key={saved}
            send={(fields) =>
              void add.run({ text: (fields.text ?? "").trim() }, () => {
                setSaved((n) => n + 1);
                again();
              })
            }
          >
            <Area
              label={t.station.note}
              name="text"
              required
              maxLength={500}
              hint={t.station.noteHint}
              error={refusedAt(add.problem, "text")}
            />
            <Submit busy={add.busy} look="quiet" className="justify-self-start">
              {t.station.saveNote}
            </Submit>
          </Form>
        </Disclosure>
      )}
      <Refusal act={add} />
    </Panel>
  );
}

const Figure = ({ label, value, of }: { label: string; value: string; of?: string }) => (
  <div className="min-w-0">
    <dt className="text-callout text-text-2">{label}</dt>
    <dd className="num text-title1 font-semibold">{value}</dd>
    {of && <dd className="num text-callout text-text-2">{of}</dd>}
  </div>
);
function Success({ view }: { view: StationView }) {
  const rate = (label: string, share: RateView | null) => (
    <Figure
      label={label}
      value={percent(share?.percent ?? null)}
      of={share ? t.common.of(count(share.billed), count(share.attempted)) : undefined}
    />
  );
  return (
    <Panel title={t.today.rate}>
      <dl className="grid grid-cols-3 gap-4">
        {rate(t.today.day, view.today)}
        {rate(t.today.week, view.week)}
        <Figure label={t.station.reboots} value={count(view.station.boots_7d)} />
      </dl>
      <h3 className="text-title3 font-semibold">{t.station.recent}</h3>
      {view.station.recent.length === 0 ? (
        <p className="text-text-2">{t.station.noRecent}</p>
      ) : (
        <ol className="[&>li]:border-b [&>li]:border-separator [&>li:last-child]:border-0">
          {view.station.recent.map((session) => (
            <li key={session.position} className="flex flex-wrap items-center gap-x-3 gap-y-1 py-2">
              <Status tone={session.billed ? "done" : "critical"}>
                {session.billed ? t.station.billed : t.today.notBilled}
              </Status>
              <Link href={`/sessions/${session.position}`} className="tap grow">
                {t.today.session} {session.transaction}
              </Link>
              {session.fed_back_kwh !== null && (
                <span className="text-text-2">
                  {t.station.fedBack(quantity(session.fed_back_kwh, "kWh"))}
                </span>
              )}
              <span className="text-text-2">
                <Time at={session.at} />
              </span>
              {session.receipt && <Outside href={session.receipt}>{t.station.receipt}</Outside>}
            </li>
          ))}
        </ol>
      )}
    </Panel>
  );
}

function Delivered({ view }: { view: StationView }) {
  const { station } = view;
  const attempt = station.station_tariff;
  if (station.ocpp !== "2.1") return t.station.deliveryNone;
  if (!station.show_price) return t.station.deliveryOff;
  if (!attempt) return t.station.deliveryOpen;
  if (attempt.outcome === "Accepted")
    return (
      <>
        <Status tone="done">{t.station.deliveryAccepted}</Status> <Time at={attempt.at} />
      </>
    );
  return (
    <>
      <Status tone="critical">{t.station.deliveryRefused}</Status> <Time at={attempt.at} />
      <span className="block">{attempt.outcome}</span>
      <span className="block text-text-2">
        {attempt.retry ? t.station.deliveryRetry : t.station.deliveryCheck}
      </span>
    </>
  );
}

function Asset({ view }: { view: StationView }) {
  const { station } = view;
  const reported = station.reported_identity;
  const network = reported?.network;
  return (
    <Panel title={t.station.asset}>
      <Facts
        rows={[
          [
            t.station.price,
            station.price ? (
              <>
                {say(station.price.line)}{" "}
                <span className="text-text-2">
                  · {t.station.priceVersion} {station.price.preisstand}
                </span>
                {view.price_page && (
                  <>
                    {" "}
                    <Outside href={view.price_page}>{t.station.pricePage}</Outside>
                  </>
                )}
              </>
            ) : (
              t.station.noPrice
            ),
          ],
          [t.station.delivery, <Delivered key="tariff" view={view} />],
          [t.station.onSite, t.station.onSiteHint],
          [t.form.evse, station.evse],
          [t.station.power, quantity(station.rated_power_kw, "kW")],
          [
            t.form.connector,
            t.form.connectors[station.connector as keyof typeof t.form.connectors] ?? station.connector,
          ],
          [t.form.ocpp, station.ocpp],
          [
            t.form.profile,
            t.form.profiles[String(station.security_profile) as keyof typeof t.form.profiles] ??
              station.security_profile,
          ],
          reported && [t.station.vendor, `${reported.vendor} ${reported.model}`],
          reported?.serial && [t.station.serial, reported.serial],
          reported?.firmware && [
            t.station.firmwareReport,
            <>
              {reported.firmware} <span className="text-text-2">· {t.station.atBoot}</span>{" "}
              <Time at={reported.at} />
            </>,
          ],
          network && [
            t.station.network,
            <Link key="network" href={`/stations?${new URLSearchParams({ q: network })}`}>
              {[reported.carrier, network].filter(Boolean).join(" · ")}
            </Link>,
          ],
          station.commissioned && [
            t.form.commissioned,
            <>
              <time dateTime={station.commissioned}>{date(station.commissioned)}</time>{" "}
              <span className="text-text-2">
                · {t.station.years(years(station.commissioned, new Date().toISOString()))}
              </span>
            </>,
          ],
        ]}
      />
    </Panel>
  );
}

function Place({ view }: { view: StationView }) {
  const { write } = useSession();
  const place = view.station.location;
  if (!place) return null;
  const { latitude, longitude } = place;
  const numbers = /^[+-]?\d+(\.\d+)?$/.test(latitude) && /^[+-]?\d+(\.\d+)?$/.test(longitude);
  const map: Drawn | null = view.map;
  return (
    <Panel id="place" title={t.station.place}>
      {view.misplaced && (
        <div role="note">
          <Notice
            tone="critical"
            title={`${view.misplaced.swapped ? t.station.swapped : t.station.outside} (${place.country}).`}
          >
            {view.misplaced.swapped ? t.station.swappedHint : t.station.outsideHint}{" "}
            {write && (
              <Link href={`/station/${encodeURIComponent(view.station.identity)}/edit`}>
                {t.station.fixPlace}
              </Link>
            )}
          </Notice>
        </div>
      )}
      {map && <FleetMap map={map} only={view.station.identity} />}
      <Facts
        rows={[
          [t.form.name, place.name],
          [
            t.station.address,
            `${place.street} ${place.house_number}, ${place.postal_code} ${place.city}, ${place.country}`,
          ],
          [t.station.coordinates, <span key="at" className="num">{`${latitude}, ${longitude}`}</span>],
          [t.form.zone, place.time_zone],
        ]}
      />
      {numbers && (
        <Row className="gap-4">
          <Outside
            href={`https://www.openstreetmap.org/?mlat=${latitude}&mlon=${longitude}#map=18/${latitude}/${longitude}`}
          >
            {t.station.osm}
          </Outside>
          <a href={`geo:${latitude},${longitude}`} className="tap">
            {t.station.maps}
          </a>
        </Row>
      )}
    </Panel>
  );
}

function Meters({ view }: { view: StationView }) {
  const { meters } = view.station;
  if (!meters.length) return null;
  return (
    <Panel title={t.station.meters} note={t.station.metersHint}>
      <Table
        label={t.station.meters}
        head={[t.form.evse, t.station.vendor, t.station.serial, t.station.firmwareReport, t.station.key]}
      >
        {meters.map((meter) => (
          <tr key={meter.evse}>
            <td className="whitespace-nowrap">{meter.evse}</td>
            <td>{[meter.vendor, meter.model].filter(Boolean).join(" ") || "–"}</td>
            <td>{meter.serial ?? "–"}</td>
            <td>{meter.firmware ?? "–"}</td>
            <td>
              <Status tone={meter.key_registered ? "done" : "critical"}>
                {meter.key_registered ? t.station.registered : t.station.unregistered}
              </Status>
              {meter.registered_key && (
                <Disclosure summary={t.station.compareKey}>
                  <p>{t.station.curve(meter.registered_key.curve)}</p>
                  <code className="break-all">{meter.registered_key.sec1}</code>
                </Disclosure>
              )}
            </td>
          </tr>
        ))}
      </Table>
    </Panel>
  );
}

const Cite = ({ children }: { children: string }) => (
  <span className="text-callout font-normal text-text-2">{children}</span>
);
function Operation({ afir }: { afir: Afir }) {
  const rows: [string, string, Seen][] = [
    [t.station.cardPaid, "[AFIR Art. 5(1)]", afir.card],
    ["Plug & Charge, ISO 15118-20", "[DA-656 Anh. 2.1.2]", afir.iso15118_20],
    ["Plug & Charge, ISO 15118-2", "[DA-656 Anh. 2.1.2]", afir.iso15118_2],
  ];
  return (
    <Panel title={t.station.afir} note={t.station.afirHint}>
      <dl className="grid gap-3">
        {rows.map(([what, cite, seen]) => (
          <div key={what}>
            <dt>
              {what} <Cite>{cite}</Cite>
            </dt>
            <dd className="text-text-2">
              {seen.count && seen.first && seen.last
                ? t.station.shown(
                    count(seen.count),
                    date(seen.last.slice(0, 10)),
                    date(seen.first.slice(0, 10)),
                  )
                : t.station.neverShown}
            </dd>
          </div>
        ))}
      </dl>
    </Panel>
  );
}

function History({ view }: { view: StationView }) {
  const { firmware_history: changes, reports } = view.station;
  return (
    <>
      <Panel
        title={
          <>
            {t.station.firmware} <Cite>[MessEG §31(2) Nr. 4]</Cite>
          </>
        }
        note={t.station.firmwareHint}
      >
        {changes.length === 0 && <p className="text-text-2">{t.station.noFirmware}</p>}
        <ol className="timeline">
          {changes.map((change) => (
            <li key={change.at + change.component}>
              <strong className="font-semibold">
                {change.from ?? "–"} → {change.to}
              </strong>
              <p className="text-callout text-text-2">
                {change.component === "station" ? t.stations.station : t.station.meterOf(change.component)},{" "}
                <Time at={change.at} />
              </p>
            </li>
          ))}
        </ol>
      </Panel>
      {reports.length > 0 && (
        <Panel title={t.station.reports}>
          <ol className="timeline">
            {reports.map((report) => (
              <li key={report.at + report.kind + (report.event ?? report.status ?? "")}>
                <strong className="font-semibold">
                  {report.kind === "security" ? t.station.security : t.station.firmwareReport}:{" "}
                  {report.event ?? report.status ?? t.common.unknown}
                </strong>
                <p className="text-callout text-text-2">
                  <Time at={report.at} />
                  {report.detail && `, ${report.detail}`}
                </p>
              </li>
            ))}
          </ol>
        </Panel>
      )}
    </>
  );
}

function Manage({
  api,
  identity,
  renewed,
}: {
  api: string;
  identity: string;
  renewed: (sheet: Sheet) => void;
}) {
  const password = useAct<{ reason: string }, Sheet>(`${api}/password`, { confirms: true });
  const retire = useAct<{ reason: string }>(`${api}/retire`, { confirms: true });
  const step = (words: string, hint: string, children: ReactNode) => (
    <Disclosure summary={words}>
      <p className="mb-3 text-text-2">{hint}</p>
      {children}
    </Disclosure>
  );
  const reason = (error?: string) => (
    <Field
      label={t.station.why}
      hint={t.station.whyHint}
      name="reason"
      required
      minLength={10}
      error={error}
    />
  );
  return (
    <Panel title={t.station.manage} className="no-print">
      {step(
        t.station.newPassword,
        t.station.passwordHint,
        <Form send={(fields) => void password.run({ reason: (fields.reason ?? "").trim() }, renewed)}>
          {reason(refusedAt(password.problem, "reason"))}
          <Submit busy={password.busy} look="quiet" className="justify-self-start">
            {t.station.newPassword}
          </Submit>
          <Refusal act={password} />
        </Form>,
      )}
      {step(
        t.station.retire,
        t.station.retireHint,
        <Form
          send={(fields) =>
            void retire.run({ reason: (fields.reason ?? "").trim() }, () =>
              navigate(`/stations?${new URLSearchParams({ q: identity })}`),
            )
          }
        >
          {reason(refusedAt(retire.problem, "reason"))}
          <Submit busy={retire.busy} look="danger" className="justify-self-start">
            {t.station.retire}
          </Submit>
          <Refusal act={retire} />
        </Form>,
      )}
    </Panel>
  );
}

export function Station({ identity }: { identity: string }) {
  const { write } = useSession();
  const api = `/stations/${encodeURIComponent(identity)}`;
  const read = useRead<StationView>(api, 30_000);
  const [sheet, setSheet] = useState<Sheet>();
  return (
    <Page area="stations" title={identity} up={{ href: "/stations", name: t.areas.stations }} width="wide">
      {sheet ? (
        <InstallerSheet sheet={sheet} title={t.form.renewed} hint={t.form.renewedHint}>
          <Button look="strong" onClick={() => setSheet(undefined)}>
            {t.form.open}
          </Button>
        </InstallerSheet>
      ) : (
        <Shown read={read} rows={8}>
          {(view) => {
            const part = { view, api, again: read.again };
            return (
              <>
                <Head view={view} />
                <div className="grid items-start gap-4 lg:grid-cols-[minmax(0,1fr)_minmax(0,24rem)]">
                  <div className="grid min-w-0 gap-4">
                    <Agents {...part} />
                    <Certificate {...part} />
                    <Success view={view} />
                    <Asset view={view} />
                    <Meters view={view} />
                    <History view={view} />
                  </div>
                  <div className="grid min-w-0 gap-4">
                    <Reservation {...part} />
                    <Notes {...part} />
                    <Place view={view} />
                    <Operation afir={view.station.afir} />
                    {write && <Manage api={api} identity={identity} renewed={setSheet} />}
                  </div>
                </div>
              </>
            );
          }}
        </Shown>
      )}
    </Page>
  );
}
