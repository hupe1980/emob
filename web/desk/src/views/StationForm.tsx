// Adding and changing a station. csmsd decides what is valid and names the field; the desk shows it
// there and keeps what was typed.
import type { ReactNode } from "react";
import { useAct, useRead } from "../api/client.ts";
import type { Form as Fields, Sheet } from "../api/schema.ts";
import { typed } from "../format.ts";
import { navigate } from "../navigation";
import { Page } from "../Shell";
import {
  Button,
  ButtonLink,
  Copy,
  Facts,
  Field,
  Form,
  Notice,
  Panel,
  Refusal,
  Row,
  refusedAt,
  Select,
  Shown,
  Submit,
} from "../ui";
import { t } from "../words.ts";
import { stationUrl } from "./Today";

/** What the ids look like, the same in every language. */
const EXAMPLE = { identity: "CP-0042", evse: "DE*ABC*E00042", tariff: "ad-hoc" };

const NEW: Fields = {
  version: "",
  identity: "",
  ocpp: "2.0.1",
  security_profile: "2",
  evse: "",
  rated_power_kw: "",
  connector: "iec62196_t2_combo",
  publicly_accessible: true,
  fully_renewable: null,
  show_price: false,
  tariff: "",
  location_id: "",
  location_name: "",
  street: "",
  house_number: "",
  postal_code: "",
  city: "",
  country: "DE",
  latitude: "",
  longitude: "",
  time_zone: "Europe/Berlin",
  commissioned: "",
  receipt_display_minutes: "",
  register_id: "",
  register_notified: "",
  register_published: false,
  reason: "",
};

/** What the installer needs, once: the password is shown here and kept nowhere. */
export function InstallerSheet({
  sheet,
  title,
  hint,
  children,
}: {
  sheet: Sheet;
  title: string;
  hint: string;
  children?: ReactNode;
}) {
  return (
    <>
      <div role="status">
        <Notice tone="done" title={title}>
          {hint}
        </Notice>
      </div>
      <Panel title={t.form.sheet}>
        <Facts
          rows={[
            [t.form.url, sheet.url ? <code key="url">{sheet.url}</code> : t.form.noUrl],
            [t.form.identity, <code key="id">{sheet.identity}</code>],
            [t.form.ocpp, sheet.ocpp],
            [
              t.form.profile,
              t.form.profiles[sheet.security_profile as keyof typeof t.form.profiles] ??
                sheet.security_profile,
            ],
            sheet.password !== null && [
              t.form.password,
              <strong key="password" className="font-mono text-title3 break-all" data-secret>
                {sheet.password}
              </strong>,
            ],
          ]}
        />
        {sheet.password !== null && <Notice tone="info">{t.form.once}</Notice>}
        <Row>
          {sheet.password !== null && <Copy text={sheet.password} />}
          <Button onClick={() => window.print()}>{t.common.print}</Button>
          {children}
        </Row>
      </Panel>
    </>
  );
}

const yes = (value: boolean) => String(value);
function Inputs({
  form,
  at,
  adding,
}: {
  form: Fields;
  at: (name: string) => string | undefined;
  adding: boolean;
}) {
  const input = (name: keyof Fields) => ({ name, defaultValue: String(form[name] ?? ""), error: at(name) });
  const pairs = <T extends object>(words: T) => Object.entries(words) as [string, string][];
  return (
    <>
      <Panel title={t.form.station}>
        <div className="grid gap-3 sm:grid-cols-2">
          {adding && (
            <Field label={t.form.identity} placeholder={EXAMPLE.identity} required {...input("identity")} />
          )}
          <Field label={t.form.evse} placeholder={EXAMPLE.evse} required {...input("evse")} />
          <Select
            label={t.form.ocpp}
            {...input("ocpp")}
            options={["1.6", "2.0.1", "2.1"].map((v) => [v, v])}
          />
          <Select label={t.form.profile} {...input("security_profile")} options={pairs(t.form.profiles)} />
          <Field
            label={t.form.power}
            inputMode="decimal"
            placeholder="150"
            required
            {...input("rated_power_kw")}
          />
          <Select label={t.form.connector} {...input("connector")} options={pairs(t.form.connectors)} />
          <Field label={t.form.commissioned} type="date" {...input("commissioned")} />
          <Field
            label={t.form.receipt}
            type="number"
            min="1"
            hint={t.form.receiptHint}
            {...input("receipt_display_minutes")}
          />
        </div>
      </Panel>
      <Panel title={t.form.place}>
        <div className="grid gap-3 sm:grid-cols-2">
          <Field label={t.form.name} required {...input("location_name")} />
          <Field label={t.form.locationId} hint={t.form.locationIdHint} {...input("location_id")} />
          <Field label={t.form.street} required {...input("street")} />
          <Field label={t.form.number} {...input("house_number")} />
          <Field label={t.form.postal} required {...input("postal_code")} />
          <Field label={t.form.city} required {...input("city")} />
          <Field label={t.form.country} maxLength={2} required {...input("country")} />
          <Field label={t.form.zone} required {...input("time_zone")} />
          <Field
            label={t.form.latitude}
            inputMode="decimal"
            placeholder="50.775346"
            required
            {...input("latitude")}
          />
          <Field
            label={t.form.longitude}
            inputMode="decimal"
            placeholder="6.083887"
            required
            {...input("longitude")}
          />
        </div>
      </Panel>
      <Panel title={t.form.publication}>
        <div className="grid gap-3 sm:grid-cols-2">
          <Field label={t.form.tariff} placeholder={EXAMPLE.tariff} required {...input("tariff")} />
          <Select
            label={t.form.access}
            {...input("publicly_accessible")}
            options={[
              [yes(true), t.form.public],
              [yes(false), t.common.private],
            ]}
          />
          <Select
            label={t.form.renewable}
            {...input("fully_renewable")}
            empty={t.form.undeclared}
            options={[
              [yes(true), t.form.yes],
              [yes(false), t.form.no],
            ]}
          />
          <Select
            label={t.form.showPrice}
            {...input("show_price")}
            options={[
              [yes(false), t.form.off],
              [yes(true), t.form.on],
            ]}
          />
        </div>
      </Panel>
      <Panel title={t.form.register} note={t.form.registerHint}>
        <div className="grid gap-3 sm:grid-cols-2">
          <Field label={t.form.registerId} maxLength={40} {...input("register_id")} />
          <Field label={t.form.registerNotified} type="date" {...input("register_notified")} />
          <Select
            label={t.form.registerPublished}
            {...input("register_published")}
            options={[
              [yes(false), t.form.no],
              [yes(true), t.form.yes],
            ]}
          />
        </div>
      </Panel>
    </>
  );
}

function read(fields: Record<string, string>, form: Fields): Fields {
  return {
    ...form,
    ...fields,
    rated_power_kw: typed(fields.rated_power_kw ?? ""),
    latitude: typed(fields.latitude ?? ""),
    longitude: typed(fields.longitude ?? ""),
    country: (fields.country ?? "").toUpperCase(),
    publicly_accessible: fields.publicly_accessible === yes(true),
    show_price: fields.show_price === yes(true),
    register_published: fields.register_published === yes(true),
    fully_renewable: fields.fully_renewable ? fields.fully_renewable === yes(true) : null,
  };
}

function Add() {
  const create = useAct<Fields, Sheet>("/stations", { confirms: true });
  if (create.data)
    return (
      <InstallerSheet sheet={create.data} title={t.form.created} hint={t.form.createdHint}>
        <ButtonLink strong href={stationUrl(create.data.identity)}>
          {t.form.open}
        </ButtonLink>
        <Button onClick={create.reset}>{t.form.another}</Button>
      </InstallerSheet>
    );
  return (
    <Form send={(fields) => void create.run(read(fields, NEW))} className="gap-4">
      <p className="measure text-text-2">{t.form.addIntro}</p>
      <Inputs form={NEW} adding at={(name) => refusedAt(create.problem, name)} />
      <Refusal
        act={create}
        check={{
          words: t.form.open,
          go: () => create.sent && navigate(stationUrl(create.sent.identity.trim())),
        }}
      />
      <Submit busy={create.busy} className="justify-self-start">
        {t.form.create}
      </Submit>
    </Form>
  );
}

function Change({ identity, form, reload }: { identity: string; form: Fields; reload: () => void }) {
  const save = useAct<Fields>(`/stations/${encodeURIComponent(identity)}`, { method: "PUT", confirms: true });
  return (
    <Form
      send={(fields) => void save.run(read(fields, form), () => navigate(stationUrl(identity)))}
      className="gap-4"
    >
      <p className="measure text-text-2">{t.form.changeIntro}</p>
      <Inputs form={form} adding={false} at={(name) => refusedAt(save.problem, name)} />
      <Panel>
        <Field
          label={t.form.reason}
          hint={t.form.reasonHint}
          name="reason"
          required
          minLength={10}
          error={refusedAt(save.problem, "reason")}
        />
      </Panel>
      <Refusal act={save} check={{ words: t.form.open, go: () => navigate(stationUrl(identity)) }} />
      <Row>
        <Submit busy={save.busy}>{t.form.save}</Submit>
        {save.problem?.code === "changed" && <Button onClick={reload}>{t.form.reload}</Button>}
      </Row>
    </Form>
  );
}

export function StationForm({ identity }: { identity?: string }) {
  const form = useRead<Fields>(identity ? `/stations/${encodeURIComponent(identity)}/form` : null);
  const up = identity
    ? { href: stationUrl(identity), name: identity }
    : { href: "/stations", name: t.areas.stations };
  return (
    <Page area="stations" title={identity ? t.form.changeTitle(identity) : t.form.addTitle} up={up}>
      {identity ? (
        <Shown read={form} rows={8}>
          {(held) => <Change key={held.version} identity={identity} form={held} reload={form.again} />}
        </Shown>
      ) : (
        <Add />
      )}
    </Page>
  );
}
