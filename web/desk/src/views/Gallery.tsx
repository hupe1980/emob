// Every part of the desk in every state it has, for whoever changes one. The data is made up.
import type { Act, Problem, Read } from "../api/client.ts";
import type { Map as Drawn, RateView } from "../api/schema.ts";
import { type Appearance, appearance, chooseAppearance } from "../preferences";
import { Page } from "../Shell";
import {
  Area,
  Button,
  ButtonLink,
  Copy,
  Disclosure,
  Empty,
  Facts,
  Field,
  Notice,
  Onward,
  Panel,
  Partial,
  Reference,
  Refusal,
  Row,
  Segments,
  Select,
  Shown,
  Status,
  Table,
} from "../ui";
import { t } from "../words.ts";
import { FleetMap } from "./FleetMap";
import { Bar } from "./Today";

const rate: RateView = { attempted: 40, billed: 37, percent: "92.5", failed: [] };
const map: Drawn = {
  width: 1000,
  height: 500,
  land: "M60 90l320 -60l420 80l120 210l-260 140l-430 -30z",
  points: [
    { identity: "CP-0001", presence: "online", x: 300, y: 180 },
    { identity: "CP-0002", presence: "offline", x: 480, y: 260 },
    { identity: "CP-0003", presence: "unknown", x: 660, y: 200 },
  ],
  cells: [],
};
const nothing = () => {};
const problem = (code: Problem["code"]): Problem => ({ code, owner: "csmsd", field: null, reason: null });
const reading = (read: { data?: string; problem?: Problem; stale?: boolean }): Read<string> => ({
  stale: false,
  again: nothing,
  ...read,
});
const act: Act<string, void> = {
  run: async () => {},
  repeat: nothing,
  reset: nothing,
  busy: false,
  sent: "",
  problem: problem("unconfirmed"),
};
export function Gallery() {
  const looks: [Appearance, string][] = [
    ["system", t.shell.system],
    ["light", t.shell.light],
    ["dark", t.shell.dark],
  ];
  return (
    <Page title="Gallery" width="wide">
      <div className="grid items-start gap-4 lg:grid-cols-2">
        <Panel title="Status">
          <Row>
            <Status tone="critical">{t.today.notBilled}</Status>
            <Status tone="soon">{t.today.dueIn("12")}</Status>
            <Status tone="done">{t.presence.online}</Status>
            <Status tone="info">{t.today.waiting}</Status>
            <Status>{t.presence.unknown}</Status>
          </Row>
          <Notice tone="critical" title={t.problems.title}>
            {t.problems.conflict}
          </Notice>
          <Notice tone="done">{t.today.calm}</Notice>
          <Notice tone="info">{t.contracts.effect}</Notice>
        </Panel>
        <Panel title="Actions" note="One strong action per panel.">
          <Row>
            <Button look="strong">{t.months.close}</Button>
            <Button>{t.common.change}</Button>
            <Button look="danger">{t.station.retire}</Button>
            <Button disabled>{t.common.change}</Button>
            <ButtonLink href="/stations" icon="grid">
              {t.stations.title}
            </ButtonLink>
          </Row>
          <Row>
            <Onward href="/reliability">{t.today.report}</Onward>
            <Copy text="emob" />
          </Row>
          <Segments label={t.shell.appearance} value={appearance} options={looks} choose={chooseAppearance} />
        </Panel>
        <Panel title="Fields">
          <Field label={t.form.identity} hint="CP-0042" name="a" />
          <Field label={t.form.evse} name="b" defaultValue="DE*ABC" error={t.problems.invalid} />
          <Select label={t.form.connector} name="c" options={Object.entries(t.form.connectors)} />
          <Area label={t.station.note} hint={t.station.noteHint} name="d" />
        </Panel>
        <Panel title="Facts and tables">
          <Facts
            rows={[
              [
                t.months.payable,
                <span key="n" className="num">
                  {"1.234,56 €"}
                </span>,
              ],
              [t.common.reference, <Reference key="r">{"0123456789abcdef".repeat(4)}</Reference>],
            ]}
          />
          <Table label="Table" head={[t.stations.station, t.stations.state]}>
            <tr>
              <td>CP-0001</td>
              <td>
                <Status tone="done">{t.presence.online}</Status>
              </td>
            </tr>
          </Table>
          <Disclosure summary={t.today.why}>{t.station.metersHint}</Disclosure>
        </Panel>
        <Panel title="Loading">
          <Shown read={reading({})}>{(text) => text}</Shown>
        </Panel>
        <Panel title="Empty">
          <Empty title={t.stations.none}>
            <p>{t.stations.noneHint}</p>
            <ButtonLink strong href="/stations/new">
              {t.stations.add}
            </ButtonLink>
          </Empty>
        </Panel>
        <Panel title="Refused, stale and unsure">
          <Shown read={reading({ problem: problem("unavailable") })}>{(text) => text}</Shown>
          <Shown read={reading({ data: "CP-0001", stale: true })}>{(text) => <p>{text}</p>}</Shown>
          <Refusal act={act} check={{ words: t.contracts.check, go: nothing }} />
          <Partial>{t.roaming.unread}</Partial>
        </Panel>
        <Panel title="Map and share">
          <Bar rate={rate} label={t.today.billedOf("37", "40")} />
          <FleetMap map={map} />
        </Panel>
      </div>
    </Page>
  );
}
