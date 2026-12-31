// The THG-Quote of one year: what counts, what is refused and how to fix it, the operator's
// declaration, the file for the authority, and the day it was sent. csmsd decides and computes.
import { type ReactNode, useRef, useState } from "react";
import { type Act, useAct, useRead } from "../api/client.ts";
import type {
  Declaration,
  Direct,
  QuotaFile,
  QuotaPoint,
  QuotaVehicle,
  QuotaYear,
  Sent,
  Supply,
  Totals,
  VehicleForm,
} from "../api/schema.ts";
import { count, date, quantity, typed } from "../format.ts";
import { Link, withParams } from "../navigation";
import { Page } from "../Shell";
import { useSession, useWho } from "../session";
import {
  Button,
  ButtonLink,
  Disclosure,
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
  walk,
} from "../ui";
import { t } from "../words.ts";
import { stationUrl } from "./Today";

type Route = "points" | "vehicles";
type RouteYear = QuotaYear[Route];

const TONE: Record<string, Tone> = { refused: "critical", counted: "info", filed: "done" };
const mwh = (text: string) => quantity(text, "MWh");
const kwh = (text: string) => quantity(text, "kWh");
const pairs = (words: Record<string, string>) => Object.entries(words);
const yesNo = () => [["no", t.form.no] as const, ["yes", t.form.yes] as const];
/** An empty field is a fact nobody stated. */
const stated = (text: string | undefined) => text?.trim() || null;

function Choice({ label, name, on, error }: { label: string; name: string; on: boolean; error?: string }) {
  return (
    <Select label={label} name={name} defaultValue={on ? "yes" : "no"} options={yesNo()} error={error} />
  );
}

const sums = (of: Totals): [string, ReactNode][] => [
  [t.quota.lines, count(of.lines)],
  [t.quota.energy, mwh(of.mwh)],
  [t.quota.counted, mwh(of.counted_mwh)],
  [t.quota.emissions, quantity(of.kg_co2e, "kg CO₂e")],
];

function File({ file, year, route }: { file: QuotaFile; year: number; route: Route }) {
  const { write, finance } = useSession();
  const who = useWho();
  return (
    <>
      <Facts
        rows={[
          [t.quota.madeBy(who(file.by)), <Time key="at" at={file.at} />],
          ...sums(file.totals),
          file.reference !== null && [t.common.reference, file.reference],
        ]}
      />
      <Table label={t.quota.cover} head={[t.quota.coverWhat, t.quota.coverCount, t.quota.energy]}>
        {file.cover.map((line) => (
          <tr key={line.what}>
            <td lang="de">{line.what}</td>
            <td className="num">{count(line.count)}</td>
            <td className="num">{mwh(line.mwh)}</td>
          </tr>
        ))}
      </Table>
      {file.notices.length > 0 && (
        <p className="text-callout text-text-2">
          {t.quota.notices}: {file.notices.join(", ")}
        </p>
      )}
      {file.large_form && <Notice tone="info">{t.quota.largeForm}</Notice>}
      {route === "points" || write || finance ? (
        <p>
          <a
            download
            href={`/api/quota/${year}/${route}/${file.digest}/file`}
            aria-label={file.filed_on ? t.quota.downloadLabel(date(file.filed_on)) : undefined}
            className="tap font-semibold"
          >
            {t.quota.download}
          </a>
        </p>
      ) : (
        <Partial>{t.quota.needsRole}</Partial>
      )}
    </>
  );
}

function Mark({
  file,
  year,
  route,
  done,
}: {
  file: QuotaFile;
  year: number;
  route: Route;
  done: () => void;
}) {
  const mark = useAct<Sent>(`/quota/${year}/${route}/filed`, { confirms: true });
  return (
    <Form
      send={(fields) =>
        void mark.run({ digest: file.digest, on: fields.on ?? "", reference: stated(fields.reference) }, done)
      }
    >
      <p className="measure text-text-2">{t.quota.markHint}</p>
      <div className="grid gap-3 sm:grid-cols-2">
        <Field label={t.quota.sentOn} name="on" type="date" required error={refusedAt(mark.problem, "on")} />
        <Field
          label={t.quota.reference}
          name="reference"
          maxLength={80}
          error={refusedAt(mark.problem, "reference")}
        />
      </div>
      <Refusal act={mark} check={{ words: t.form.reload, go: done }} />
      <Submit busy={mark.busy} className="justify-self-start">
        {t.quota.markFiled}
      </Submit>
    </Form>
  );
}

/** One route: its deadline, its sums, its file and the day the file was sent. */
function Notification({
  of,
  year,
  route,
  again,
}: {
  of: RouteYear;
  year: number;
  route: Route;
  again: () => void;
}) {
  const { write, finance } = useSession();
  const may = write || finance;
  const make = useAct<Record<string, never>>(`/quota/${year}/${route}/make`);
  const { made, ready, closed } = of;
  return (
    <Panel title={t.quota.file[route]} note={t.quota.deadline(date(of.deadline))}>
      {ready && (!made || made.changed) && (
        <>
          <h3 className="text-title3 font-semibold">{t.quota.ready}</h3>
          <Facts rows={sums(ready)} />
          {of.notices.length > 0 && (
            <p className="text-callout text-text-2">
              {t.quota.notices}: {of.notices.join(", ")}
            </p>
          )}
        </>
      )}
      {closed !== null && <Notice tone="info">{t.quota.closed[closed] ?? closed}</Notice>}
      {may && closed === null && ready && (!made || made.changed) && (
        <Row>
          <Submit type="button" busy={make.busy} onClick={() => void make.run({}, again)}>
            {made ? t.quota.makeAgain : t.quota.make}
          </Submit>
        </Row>
      )}
      <Refusal act={make} />
      {made && (
        <section className="grid gap-3 border-t border-separator pt-3">
          <h3 className="text-title3 font-semibold">{t.quota.made}</h3>
          {made.changed && <Notice tone="soon">{t.quota.changed}</Notice>}
          <File file={made} year={year} route={route} />
          <Disclosure summary={t.quota.howTo}>
            <ol className="measure grid list-decimal gap-1 pl-5">
              {t.quota.steps[route].map((step) => (
                <li key={step}>{step}</li>
              ))}
            </ol>
          </Disclosure>
          {may && <Mark key={made.digest} file={made} year={year} route={route} done={again} />}
        </section>
      )}
      {of.filed.map((file) => (
        <Disclosure
          key={file.digest}
          summary={
            <>
              {t.quota.filedOn(date(file.filed_on ?? ""))} · {mwh(file.totals.mwh)}
            </>
          }
        >
          <div className="grid gap-3">
            <File file={file} year={year} route={route} />
          </div>
        </Disclosure>
      ))}
    </Panel>
  );
}

function Declared({ of, again }: { of: QuotaYear; again: () => void }) {
  const { write, finance } = useSession();
  const act = useAct<Declaration>(`/quota/${of.year}/declaration`, { method: "PUT" });
  const { declaration: held } = of;
  return (
    <Panel title={t.quota.declaration} note={t.quota.declarationNote}>
      {held ? (
        <>
          <Facts
            rows={[
              [t.quota.operatorName, held.operator_name],
              [
                t.quota.signedOn,
                held.conformity_signed_on ? date(held.conformity_signed_on) : t.quota.notSigned,
              ],
              [t.quota.operatorCode, held.operator_code ? t.form.yes : t.form.no],
              [
                t.quota.thirdParty,
                held.third_party
                  ? `${held.third_party.name}, ${date(held.third_party.agreed_on)}`
                  : t.quota.yourself,
              ],
            ]}
          />
          {held.conformity_signed_on && <Partial>{t.quota.keepUntil(date(of.declaration_until))}</Partial>}
        </>
      ) : (
        <Notice tone="soon">{t.quota.undeclared}</Notice>
      )}
      {(write || finance) && (
        <Disclosure summary={t.quota.declare} open={!held}>
          <Form
            send={(fields) => {
              const third = stated(fields.third_party);
              void act.run(
                {
                  operator_name: (fields.operator_name ?? "").trim(),
                  conformity_signed_on: stated(fields.conformity_signed_on),
                  operator_code: fields.operator_code === "yes",
                  third_party: third ? { name: third, agreed_on: fields.agreed_on ?? "" } : null,
                },
                again,
              );
            }}
          >
            <div className="grid gap-3 sm:grid-cols-2">
              <Field
                label={t.quota.operatorName}
                hint={t.quota.operatorNameHint}
                name="operator_name"
                required
                maxLength={80}
                defaultValue={held?.operator_name ?? of.operator_name}
                error={refusedAt(act.problem, "operator_name")}
              />
              <Field
                label={t.quota.signedOn}
                hint={t.quota.signedOnHint}
                name="conformity_signed_on"
                type="date"
                defaultValue={held?.conformity_signed_on ?? ""}
                error={refusedAt(act.problem, "conformity_signed_on")}
              />
              <Choice label={t.quota.operatorCode} name="operator_code" on={held?.operator_code ?? false} />
              <Field
                label={t.quota.thirdParty}
                hint={t.quota.thirdPartyHint}
                name="third_party"
                maxLength={80}
                defaultValue={held?.third_party?.name ?? ""}
                error={refusedAt(act.problem, "third_party")}
              />
              <Field
                label={t.quota.agreedOn}
                name="agreed_on"
                type="date"
                defaultValue={held?.third_party?.agreed_on ?? ""}
                error={refusedAt(act.problem, "agreed_on")}
              />
            </div>
            <Refusal act={act} />
            <Submit busy={act.busy} className="justify-self-start">
              {t.quota.save}
            </Submit>
          </Form>
        </Disclosure>
      )}
    </Panel>
  );
}

function SupplyForm({ of, year, again }: { of: QuotaPoint; year: number; again: () => void }) {
  const act: Act<Supply, void> = useAct<Supply>(`/quota/${year}/supplies/${encodeURIComponent(of.evse)}`, {
    method: "PUT",
  });
  const { direct: held } = of;
  const read = (fields: Record<string, string>): Direct => ({
    source: fields.source ?? "",
    kwh: typed(fields.kwh ?? ""),
    proof: (fields.proof ?? "").trim(),
    evidence: {
      same_connection_point: fields.same_connection_point === "yes",
      quarter_hourly: fields.quarter_hourly === "yes",
      duty_of_care: fields.duty_of_care === "yes",
    },
  });
  return (
    <Form
      aria-label={t.quota.directLabel(of.evse)}
      send={(fields) => void act.run({ supply: read(fields) }, again)}
    >
      <p className="measure text-callout text-text-2">{t.quota.directHint}</p>
      <div className="grid gap-3 sm:grid-cols-2">
        <Select
          label={t.quota.source}
          name="source"
          defaultValue={held?.source}
          options={pairs(t.quota.sources)}
        />
        <Field
          label={t.quota.kwh}
          name="kwh"
          inputMode="decimal"
          required
          defaultValue={held?.kwh}
          error={refusedAt(act.problem, "kwh")}
        />
        <Field
          label={t.quota.proof}
          name="proof"
          maxLength={80}
          defaultValue={held?.proof}
          error={refusedAt(act.problem, "proof")}
        />
        <Choice
          label={t.quota.sameConnection}
          name="same_connection_point"
          on={held?.evidence.same_connection_point ?? false}
        />
        <Choice
          label={t.quota.quarterHourly}
          name="quarter_hourly"
          on={held?.evidence.quarter_hourly ?? false}
        />
        <Choice label={t.quota.dutyOfCare} name="duty_of_care" on={held?.evidence.duty_of_care ?? false} />
      </div>
      <Refusal act={act} />
      <Row>
        <Submit busy={act.busy}>{t.quota.save}</Submit>
        {held && (
          <Button disabled={act.busy} onClick={() => void act.run({ supply: null }, again)}>
            {t.quota.takeBack}
          </Button>
        )}
      </Row>
    </Form>
  );
}

function Gaps({ of }: { of: string[] }) {
  if (!of.length) return null;
  return (
    <ul className="measure grid list-disc gap-0.5 pl-5">
      {of.map((gap) => (
        <li key={gap}>{t.quota.gaps[gap] ?? gap}</li>
      ))}
    </ul>
  );
}

function Point({ of, year, again }: { of: QuotaPoint; year: number; again: () => void }) {
  const { write, finance } = useSession();
  const { direct } = of;
  const open = of.standing !== "filed" && of.standing !== "outside";
  return (
    <li className="grid gap-1 border-b border-separator py-3 last:border-0">
      <div className="flex flex-wrap items-start gap-x-4 gap-y-1">
        <Status tone={TONE[of.standing]}>{t.quota.standings[of.standing] ?? of.standing}</Status>
        <div className="min-w-40 flex-1">
          <p>
            {of.station ? (
              <Link
                href={stationUrl(of.station)}
                data-row
                className="inline-flex min-h-6 items-center font-semibold"
              >
                {of.evse}
              </Link>
            ) : (
              <>
                <strong className="font-semibold">{of.evse}</strong> ({t.quota.retired})
              </>
            )}
          </p>
          <p className="text-callout text-text-2">{of.place}</p>
        </div>
        <span className="num">{mwh(of.mwh)}</span>
      </div>
      {of.standing !== "filed" && <Gaps of={of.gaps} />}
      {of.unsigned_kwh !== "0" && <Partial>{t.quota.unsigned(kwh(of.unsigned_kwh))}</Partial>}
      {of.fed_back_kwh !== "0" && <Partial>{t.quota.fedBack(kwh(of.fed_back_kwh))}</Partial>}
      {of.access_changed !== null && <Partial>{t.quota.accessChanged(date(of.access_changed))}</Partial>}
      {direct && (
        <Partial>
          {of.direct_proved
            ? t.quota.directProved(kwh(direct.kwh), t.quota.sources[direct.source] ?? direct.source)
            : t.quota.directUnproved(kwh(direct.kwh))}
        </Partial>
      )}
      {open && (write || finance) && (
        <Row>
          {write && of.station && of.gaps.length > 0 && (
            <ButtonLink href={`${stationUrl(of.station)}/edit`}>{t.quota.editStation}</ButtonLink>
          )}
          <Disclosure summary={t.quota.direct}>
            <SupplyForm of={of} year={year} again={again} />
          </Disclosure>
        </Row>
      )}
    </li>
  );
}

function VehicleFields({ of, problem }: { of?: QuotaVehicle; problem: Act<VehicleForm, void>["problem"] }) {
  const at = (name: string) => refusedAt(problem, name);
  return (
    <>
      <div className="grid gap-3 sm:grid-cols-2">
        <Select
          label={t.quota.class}
          name="class"
          defaultValue={of?.class}
          options={pairs(t.quota.classes)}
          error={at("class")}
        />
        <Choice
          label={t.quota.electric}
          name="battery_electric"
          on={Boolean(of)}
          error={at("battery_electric")}
        />
        <Field
          label={t.quota.registeredOn}
          name="registered_on"
          type="date"
          required
          defaultValue={of?.registered_on}
          error={at("registered_on")}
        />
        <Field
          label={t.quota.copyOn}
          hint={t.quota.copyHint}
          name="copy_on"
          type="date"
          required
          defaultValue={of?.copy_on}
          error={at("copy_on")}
        />
        <Field
          label={t.quota.designatedOn}
          hint={t.quota.designatedHint}
          name="designated_on"
          type="date"
          defaultValue={of?.designated_on ?? ""}
          error={at("designated_on")}
        />
        <Field label={t.quota.holder} name="holder" maxLength={80} required={!of} error={at("holder")} />
        <Field label={t.quota.vin} name="vin" maxLength={17} required={!of} error={at("vin")} />
        <Field
          label={t.quota.checkDigit}
          name="check_digit"
          maxLength={1}
          required={!of}
          error={at("check_digit")}
        />
      </div>
      <Partial>{of ? t.quota.keepOnFile : t.quota.keepsPerson}</Partial>
    </>
  );
}

function VehicleSheet({ of, again }: { of?: QuotaVehicle; again: () => void }) {
  const reference = useRef(of?.reference ?? "");
  // A form that was taken starts empty: nothing about a person stays on screen.
  const [taken, setTaken] = useState(0);
  const act = useAct<VehicleForm>(() => `/quota-vehicles/${encodeURIComponent(reference.current)}`, {
    method: "PUT",
  });
  return (
    <Form
      key={taken}
      aria-label={of ? t.quota.changeVehicleLabel(of.reference) : t.quota.addVehicle}
      send={(fields) => {
        const [holder, vin, digit] = [fields.holder, fields.vin, fields.check_digit].map(stated);
        if (!of) reference.current = (fields.reference ?? "").trim();
        void act.run(
          {
            class: fields.class ?? "",
            registered_on: fields.registered_on ?? "",
            copy_on: fields.copy_on ?? "",
            designated_on: stated(fields.designated_on),
            battery_electric: fields.battery_electric === "yes",
            certificate:
              holder || vin || digit
                ? { holder: holder ?? "", vin: vin ?? "", check_digit: digit ?? "" }
                : null,
          },
          () => {
            setTaken((n) => n + 1);
            again();
          },
        );
      }}
    >
      {!of && (
        <Field
          label={t.quota.vehicle}
          hint={t.quota.vehicleHint}
          name="reference"
          required
          maxLength={40}
          error={refusedAt(act.problem, "reference")}
        />
      )}
      <VehicleFields of={of} problem={act.problem} />
      <Refusal act={act} />
      <Submit busy={act.busy} className="justify-self-start">
        {of ? t.quota.save : t.quota.addVehicle}
      </Submit>
    </Form>
  );
}

function Vehicle({ of, again }: { of: QuotaVehicle; again: () => void }) {
  const { write, finance } = useSession();
  const remove = useAct<Record<string, never>>(`/quota-vehicles/${encodeURIComponent(of.reference)}/remove`);
  return (
    <li className="grid gap-1 border-b border-separator py-3 last:border-0">
      <div className="flex flex-wrap items-start gap-x-4 gap-y-1">
        <Status tone={TONE[of.standing]}>{t.quota.standings[of.standing] ?? of.standing}</Status>
        <p className="min-w-40 flex-1">
          <strong className="font-semibold">{of.reference}</strong> · {t.quota.classes[of.class] ?? of.class}
        </p>
      </div>
      <p className="text-callout text-text-2">
        {t.quota.registeredOn} {date(of.registered_on)} · {t.quota.copyOn} {date(of.copy_on)}
        {of.designated_on !== null && ` · ${t.quota.designatedOn} ${date(of.designated_on)}`}
      </p>
      {of.standing !== "filed" && <Gaps of={of.gaps} />}
      {(write || finance) && (
        <Row>
          <Button
            aria-label={t.quota.removeVehicleLabel(of.reference)}
            disabled={remove.busy}
            onClick={() => void remove.run({}, again)}
          >
            {t.quota.removeVehicle}
          </Button>
          <Disclosure
            summary={
              <>
                {t.quota.changeVehicle}
                <span className="sr-only"> {of.reference}</span>
              </>
            }
          >
            <VehicleSheet of={of} again={again} />
          </Disclosure>
        </Row>
      )}
      <Refusal act={remove} />
    </li>
  );
}

function Lines<L>({
  of,
  cursor,
  none,
  row,
}: {
  of: { total: number; items: L[]; older: number | null };
  cursor: { name: Route; at: string | null };
  none: string;
  row: (line: L) => ReactNode;
}) {
  if (!of.total) return <p className="text-text-2">{none}</p>;
  return (
    <>
      <ol onKeyDown={walk}>{of.items.map(row)}</ol>
      {(of.older !== null || cursor.at) && (
        <p className="no-print flex flex-wrap gap-4 text-callout text-text-2">
          <span>{t.common.of(count(of.items.length), count(of.total))}</span>
          {cursor.at && (
            <Link className="tap" href={withParams({ [cursor.name]: null })}>
              {t.common.start}
            </Link>
          )}
          {of.older !== null && (
            <Link className="tap" href={withParams({ [cursor.name]: of.older })}>
              {t.common.more}
            </Link>
          )}
        </p>
      )}
    </>
  );
}

export function Quota({ url }: { url: URL }) {
  const { write, finance } = useSession();
  const may = write || finance;
  const asked = new URLSearchParams();
  for (const name of ["year", "points", "vehicles"]) {
    const value = url.searchParams.get(name);
    if (value) asked.set(name, value);
  }
  const read = useRead<QuotaYear>(`/quota${asked.size ? `?${asked}` : ""}`);
  const at = (name: Route) => ({ name, at: url.searchParams.get(name) });
  const other = (year: number) => withParams({ year, points: null, vehicles: null });
  const named = read.data?.year ?? url.searchParams.get("year");
  return (
    <Page area="quota" title={named ? t.quota.title(String(named)) : t.areas.quota}>
      <Shown read={read} rows={8}>
        {(year) => (
          <>
            <p className="measure text-text-2">{t.quota.intro}</p>
            {!may && <Partial>{t.quota.readOnly}</Partial>}
            <nav aria-label={t.quota.years} className="no-print flex gap-4">
              <Link className="tap" href={other(year.year - 1)}>
                {year.year - 1}
              </Link>
              <strong aria-current="page" className="tap">
                {year.year}
              </strong>
              <Link className="tap" href={other(year.year + 1)}>
                {year.year + 1}
              </Link>
            </nav>
            <Panel id="points" title={t.quota.points} note={t.quota.pointsNote}>
              {year.forgone.points > 0 && (
                <Notice
                  tone="soon"
                  title={t.quota.forgone(count(year.forgone.points), mwh(year.forgone.mwh))}
                >
                  {t.quota.fix}
                </Notice>
              )}
              <Lines
                of={year.points.lines}
                cursor={at("points")}
                none={t.quota.noPoints}
                row={(line: QuotaPoint) => (
                  <Point key={line.evse} of={line} year={year.year} again={read.again} />
                )}
              />
            </Panel>
            <Declared key={`d-${year.year}`} of={year} again={read.again} />
            <Notification
              key={`p-${year.year}`}
              of={year.points}
              year={year.year}
              route="points"
              again={read.again}
            />
            <Panel id="vehicles" title={t.quota.vehicles} note={t.quota.vehiclesNote}>
              <Lines
                of={year.vehicles.lines}
                cursor={at("vehicles")}
                none={t.quota.noVehicles}
                row={(line: QuotaVehicle) => <Vehicle key={line.reference} of={line} again={read.again} />}
              />
              {may && (
                <Disclosure summary={t.quota.addVehicle}>
                  <VehicleSheet again={read.again} />
                </Disclosure>
              )}
            </Panel>
            {(year.vehicles.lines.total > 0 || year.vehicles.filed.length > 0) && (
              <Notification
                key={`v-${year.year}`}
                of={year.vehicles}
                year={year.year}
                route="vehicles"
                again={read.again}
              />
            )}
          </>
        )}
      </Shown>
    </Page>
  );
}
