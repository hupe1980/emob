// The month's charging success: the figure, what it is made of, what it cannot say, and what a
// publication would show.
import { useState } from "react";
import { useAct, useRead } from "../api/client.ts";
import type { PointShare, Reliability as View } from "../api/schema.ts";
import { count, exact, month, percent } from "../format.ts";
import { Link, navigate, withParams } from "../navigation";
import { Page } from "../Shell";
import { useSession, useWho } from "../session";
import {
  Button,
  Empty,
  Facts,
  Field,
  Form,
  Notice,
  Outside,
  Panel,
  Reference,
  Refusal,
  Row,
  Shown,
  Status,
  Submit,
  Table,
  Time,
} from "../ui";
import { say, t } from "../words.ts";
import { Bar, stationUrl } from "./Today";

function Figure({ view }: { view: View }) {
  if (view.percent === null)
    return <Empty title={t.reliability.unavailable[view.unavailable ?? "no_outcome"] ?? view.unavailable} />;
  const of = `${count(view.estate.billed)} / ${count(view.estate.attempted)}`;
  return (
    <Panel>
      <p className="num text-large-title font-semibold">{percent(view.percent)}</p>
      <Bar rate={view.estate} label={`${percent(view.percent)}, ${of}`} />
      <p className="num text-text-2">
        {of} {t.reliability.billedOf}
      </p>
      {!view.closed && <Notice tone="info">{t.reliability.running}</Notice>}
    </Panel>
  );
}

function Causes({ view }: { view: View }) {
  if (!view.estate.failed.length) return null;
  return (
    <Panel title={t.reliability.causes}>
      <Table label={t.reliability.causes} head={[t.reliability.cause, t.reliability.count]}>
        {view.estate.failed.map((failed) => (
          <tr key={failed.cause.de}>
            <td>{say(failed.cause)}</td>
            <td>{count(failed.count)}</td>
          </tr>
        ))}
      </Table>
      <p>
        <Link href="/#refused" className="tap">
          {t.today.refused}
        </Link>
      </p>
    </Panel>
  );
}

const FIRST = 20;
function Points({ points }: { points: PointShare[] }) {
  const [all, setAll] = useState(false);
  if (!points.length) return null;
  const shown = all ? points : points.slice(0, FIRST);
  return (
    <Panel title={t.reliability.points}>
      <Table
        label={t.reliability.points}
        head={[t.reliability.point, t.reliability.settled, t.reliability.share]}
      >
        {shown.map((point) => (
          <tr key={point.identity}>
            <td>
              <Link href={stationUrl(point.identity)} data-row className="tap">
                {point.identity}
              </Link>
            </td>
            <td>
              {count(point.billed)} / {count(point.attempted)}
            </td>
            <td>{percent(point.percent)}</td>
          </tr>
        ))}
      </Table>
      {shown.length < points.length && (
        <Button className="justify-self-start" onClick={() => setAll(true)}>
          {t.reliability.morePoints(count(points.length - shown.length))}
        </Button>
      )}
    </Panel>
  );
}

function About({ view }: { view: View }) {
  return (
    <Panel title={t.reliability.about}>
      <Facts
        rows={[
          [
            t.reliability.period,
            `${exact(view.from)} – ${exact(view.to)} (${t.reliability.hours(count(view.hours))}, ${view.zone})`,
          ],
          [t.reliability.days, t.common.of(count(view.days_with_outcomes), count(view.days))],
          [t.reliability.notRecorded, t.reliability.notRecordedHint],
          [t.reliability.method, <Reference key="method">{view.method}</Reference>],
          [t.reliability.position, count(view.position)],
          ...view.external.map((other): [string, string] => [
            other.method,
            `${t.reliability.notComputed}, ${t.reliability.missing}: ${other.missing.join(", ")}`,
          ]),
        ]}
      />
    </Panel>
  );
}

function Publish({ view, again }: { view: View; again: () => void }) {
  const who = useWho();
  const { write } = useSession();
  const publish = useAct<{ review: string }>(`/reliability/${view.month}/publish`, { confirms: true });
  const { published, public: shown } = view;
  if (published)
    return (
      <Panel title={t.reliability.public}>
        <p className="flex flex-wrap items-center gap-2">
          <Status tone="done">{t.reliability.publishedBy(who(published.by))}</Status>
          <Time at={published.at} />
        </p>
        {!published.current && <Notice tone="info">{t.reliability.outdated}</Notice>}
        {published.page && <Outside href={published.page}>{t.reliability.openPublic}</Outside>}
      </Panel>
    );
  const hidden = t.reliability.hidden;
  return (
    <Panel title={t.reliability.public} note={t.reliability.publicHint}>
      {!view.closed || view.percent === null ? (
        <p>{t.reliability.onlyClosed}</p>
      ) : (
        <>
          <Facts
            rows={[
              [t.reliability.recorded, shown.attempted === null ? hidden : count(shown.attempted)],
              [t.reliability.share, shown.percent === null ? hidden : percent(shown.percent)],
              [
                t.reliability.causes,
                shown.causes === null
                  ? hidden
                  : shown.causes.map((c) => `${say(c.cause)} ${count(c.count)}`).join(", ") || t.common.none,
              ],
            ]}
          />
          {shown.withheld !== null && (
            <p className="text-text-2">{t.reliability.withheld[shown.withheld] ?? shown.withheld}</p>
          )}
          {write ? (
            <>
              <Notice tone="info">{t.reliability.publishHint}</Notice>
              <Submit
                type="button"
                busy={publish.busy}
                className="justify-self-start"
                onClick={() => void publish.run({ review: view.review }, again)}
              >
                {t.reliability.publish}
              </Submit>
              <Refusal
                act={publish}
                says={{ changed: t.reliability.changed }}
                check={{ words: t.states.again, go: again }}
              />
              {publish.problem?.code === "changed" && (
                <Button className="justify-self-start" onClick={again}>
                  {t.form.reload}
                </Button>
              )}
            </>
          ) : (
            <p className="text-text-2">{t.reliability.needsWrite}</p>
          )}
        </>
      )}
    </Panel>
  );
}

export function Reliability({ url }: { url: URL }) {
  const asked = url.searchParams.get("month");
  const read = useRead<View>(`/reliability${asked ? `?${new URLSearchParams({ month: asked })}` : ""}`);
  const view = read.data;
  return (
    <Page
      area="reliability"
      title={view ? `${t.reliability.title}: ${month(view.month)}` : t.reliability.title}
    >
      <Shown read={read}>
        {(view) => (
          <>
            <div className="flex flex-wrap items-end justify-between gap-3">
              <Form
                key={view.month}
                className="grid-cols-[minmax(0,12rem)_auto] items-end"
                send={(fields) => navigate(withParams({ month: fields.month }))}
              >
                <Field
                  label={t.reliability.pick}
                  name="month"
                  type="month"
                  required
                  pattern="[0-9]{4}-[0-9]{2}"
                  defaultValue={view.month}
                />
                <Submit look="quiet">{t.reliability.show}</Submit>
              </Form>
              <Row className="gap-4">
                <Link rel="prev" className="tap" href={withParams({ month: view.previous })}>
                  {month(view.previous)}
                </Link>
                <Link rel="next" className="tap" href={withParams({ month: view.next })}>
                  {month(view.next)}
                </Link>
              </Row>
            </div>
            <Figure view={view} />
            <Causes view={view} />
            <Points points={view.points} />
            <Publish view={view} again={read.again} />
            <About view={view} />
          </>
        )}
      </Shown>
    </Page>
  );
}
