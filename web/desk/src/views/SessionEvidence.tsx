import type { ReactNode } from "react";
import { useRead } from "../api/client.ts";
import type { SessionView } from "../api/schema.ts";
import { count, exact, quantity } from "../format.ts";
import { hand, Link } from "../navigation";
import { Page } from "../Shell";
import { Button, Facts, Notice, Outside, Panel, Shown, Status } from "../ui";
import { say, t } from "../words.ts";
import { Earned } from "./FeedBack";
import { Findings } from "./Findings";
import { stationUrl } from "./Today";

function Evidence({ view }: { view: SessionView }) {
  const events = [
    [t.session.start, view.started_at, t.session.stationClock],
    [t.session.end, view.ended_at, t.session.stationClock],
    [t.session.decision, view.decided_at, t.session.csmsClock],
  ] as const;
  const card = view.card_reference;
  const station: ReactNode = view.station_registered ? (
    <Link href={stationUrl(view.identity)}>{view.identity}</Link>
  ) : (
    `${view.identity} · ${t.session.gone}`
  );
  return (
    <>
      <Panel
        title={t.session.title(view.transaction)}
        aside={
          view.billed ? (
            <Status tone="done">{t.session.billed}</Status>
          ) : (
            <Status tone="critical">{t.session.notBilled}</Status>
          )
        }
      >
        <Facts
          rows={[
            [t.stations.station, station],
            [t.session.position, count(view.position)],
            view.drawn_kwh !== null && [t.session.drawn, quantity(view.drawn_kwh, "kWh")],
            view.fed_back !== null && [
              t.session.fedBack,
              <>
                {view.fed_back.kwh !== null && `${quantity(view.fed_back.kwh, "kWh")} · `}
                <Earned of={view.fed_back} />
              </>,
            ],
          ]}
        />
        {view.why && (
          <>
            <p>
              {say(view.why.headline)}{" "}
              {view.why.cite && <span className="text-callout text-text-2">{view.why.cite}</span>}
            </p>
            <Findings why={view.why} open />
          </>
        )}
      </Panel>
      <Panel title={t.session.timeline}>
        <ol className="timeline">
          {events.map(
            ([event, at, source]) =>
              at && (
                <li key={event}>
                  <strong className="font-semibold">{event}</strong> <time dateTime={at}>{exact(at)}</time>
                  <p className="text-callout text-text-2">{source}</p>
                </li>
              ),
          )}
        </ol>
        <Facts
          rows={[
            [t.session.observed, count(view.observed_frames)],
            [t.session.missing, count(view.missing_frames)],
          ]}
        />
        {!view.complete && <Notice tone="critical">{t.session.incomplete}</Notice>}
      </Panel>
      <Panel title={t.session.cardAndReceipt}>
        {card ? (
          <Button
            className="justify-self-start"
            onClick={() => hand({ to: "card", reference: card }, "/lookup")}
          >
            {t.session.openCard}
          </Button>
        ) : (
          <p>{t.session.noCard}</p>
        )}
        {view.receipt ? (
          <Outside href={view.receipt}>{t.session.openReceipt}</Outside>
        ) : (
          <p>{t.session.noReceipt}</p>
        )}
      </Panel>
    </>
  );
}

export function SessionEvidence({ position }: { position: string }) {
  const read = useRead<SessionView>(`/sessions/${position}`);
  return (
    <Page
      area="lookup"
      title={t.session.title(read.data?.transaction ?? "")}
      up={{ href: "/lookup", name: t.areas.lookup }}
    >
      <Shown read={read}>{(view) => <Evidence view={view} />}</Shown>
    </Page>
  );
}
