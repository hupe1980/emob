import { useEffect, useRef } from "react";
import { useRead } from "../api/client.ts";
import type { StationList, Row as StationRow } from "../api/schema.ts";
import { count } from "../format.ts";
import { Link, navigate, withParams } from "../navigation";
import { Page } from "../Shell";
import { useSession } from "../session";
import { ButtonLink, Empty, Field, Form, Panel, Shown, Status, Submit, Table } from "../ui";
import { t } from "../words.ts";
import { FleetMap } from "./FleetMap";
import { stationUrl } from "./Today";

export function PresenceStatus({ state }: { state: string }) {
  if (state === "online") return <Status tone="done">{t.presence.online}</Status>;
  if (state === "offline") return <Status tone="critical">{t.presence.offline}</Status>;
  return <Status>{t.presence.unknown}</Status>;
}

const Line = ({ row }: { row: StationRow }) => (
  <tr>
    <td>
      <Link href={stationUrl(row.identity)} data-row className="font-semibold">
        {row.identity}
      </Link>
      <div className="text-callout whitespace-nowrap text-text-2">{row.evse}</div>
    </td>
    <td>
      <PresenceStatus state={row.presence} />
      {row.reserved_until && (
        <div className="mt-1">
          <Status tone="info">{t.stations.held(row.reserved_until)}</Status>
        </div>
      )}
    </td>
    <td>{[row.vendor, row.model].filter(Boolean).join(" ") || "–"}</td>
    <td>
      {row.firmware ?? "–"}
      <div className="text-callout whitespace-nowrap text-text-2">{t.stations.ocpp(row.ocpp)}</div>
    </td>
    <td>{row.carrier ?? row.network ?? "–"}</td>
  </tr>
);

function Pages({ list, offset }: { list: StationList; offset: number }) {
  const last = offset + list.items.length;
  if (!offset && last >= list.total) return null;
  return (
    <nav aria-label={t.common.pages} className="flex flex-wrap items-center gap-4">
      <span className="num text-text-2">
        {t.common.range(count(offset + 1), count(last), count(list.total))}
      </span>
      {offset > 0 && (
        <Link
          rel="prev"
          className="tap"
          href={withParams({ offset: Math.max(0, offset - list.limit) || null })}
        >
          {t.common.previous}
        </Link>
      )}
      {last < list.total && (
        <Link rel="next" className="tap" href={withParams({ offset: last })}>
          {t.common.next}
        </Link>
      )}
    </nav>
  );
}

function Results({ list, offset, filtered }: { list: StationList; offset: number; filtered: boolean }) {
  const { write } = useSession();
  if (!list.items.length) {
    if (offset > 0)
      return (
        <Empty title={t.stations.offPage}>
          <ButtonLink href={withParams({ offset: null })}>{t.common.start}</ButtonLink>
        </Empty>
      );
    return filtered ? (
      <Empty title={t.stations.noMatch}>
        <p>{t.stations.noMatchHint}</p>
        <ButtonLink href="/stations">{t.stations.whole}</ButtonLink>
      </Empty>
    ) : (
      <Empty title={t.stations.none}>
        <p>{t.stations.noneHint}</p>
        {write && (
          <ButtonLink strong href="/stations/new">
            {t.stations.add}
          </ButtonLink>
        )}
      </Empty>
    );
  }
  return (
    <div className="grid items-start gap-4 xl:grid-cols-[minmax(0,1fr)_minmax(0,22rem)]">
      <Panel>
        <Table
          label={t.stations.table}
          head={[
            t.stations.station,
            t.stations.state,
            t.stations.model,
            t.station.firmwareReport,
            t.stations.network,
          ]}
        >
          {list.items.map((row) => (
            <Line key={row.identity} row={row} />
          ))}
        </Table>
        <Pages list={list} offset={offset} />
      </Panel>
      {list.map && (
        <Panel title={t.stations.map} className="max-xl:order-first">
          <FleetMap map={list.map} />
        </Panel>
      )}
    </div>
  );
}

export function Stations({ url }: { url: URL }) {
  const { write } = useSession();
  const q = url.searchParams.get("q") ?? "";
  const area = url.searchParams.get("area") ?? "";
  const offset = Number.parseInt(url.searchParams.get("offset") ?? "0", 10) || 0;
  const asked = new URLSearchParams({ q, offset: String(offset) });
  if (area) asked.set("area", area);
  const read = useRead<StationList>(`/stations?${asked}`, 30_000);
  const timer = useRef(0);
  const field = useRef<HTMLInputElement>(null);
  // Back, a link or the palette changed the address: the field says what is shown.
  useEffect(() => {
    if (!field.current || field.current.value.trim() === q) return;
    window.clearTimeout(timer.current);
    field.current.value = q;
  }, [q]);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  // While typing the address follows in place, so Back leaves the list and not a letter.
  const search = (text: string) => navigate(withParams({ q: text.trim(), offset: null }), true);
  const total = read.data ? ` (${count(read.data.total)})` : "";
  return (
    <Page area="stations" title={`${t.stations.title}${total}`} width="wide">
      <div className="flex flex-wrap items-end gap-3">
        <Form
          role="search"
          className="min-w-0 flex-1 basis-72 grid-cols-[minmax(0,24rem)_auto] items-end justify-start"
          send={(fields) => {
            window.clearTimeout(timer.current);
            search(fields.q ?? "");
          }}
        >
          <Field
            ref={field}
            label={t.stations.hint}
            name="q"
            type="search"
            data-page-search
            defaultValue={q}
            onChange={(e) => {
              const text = e.currentTarget.value;
              window.clearTimeout(timer.current);
              timer.current = window.setTimeout(() => search(text), 250);
            }}
          />
          <Submit look="quiet" icon="search">
            {t.stations.label}
          </Submit>
        </Form>
        {write && (
          <ButtonLink strong href="/stations/new">
            {t.stations.add}
          </ButtonLink>
        )}
      </div>
      {area && (
        <p className="flex flex-wrap items-center gap-3">
          <Status tone="info">
            {t.stations.area} {area}
          </Status>
          <Link className="tap" href={withParams({ area: null, offset: null })}>
            {t.stations.whole}
          </Link>
        </p>
      )}
      <Shown read={read} rows={8}>
        {(list) => <Results list={list} offset={offset} filtered={Boolean(q || area)} />}
      </Shown>
    </Page>
  );
}
