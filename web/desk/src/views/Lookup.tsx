// Search by an identifier of a session or a card. What is typed goes in the body of the call and is
// kept on this page only (SR-137).
import { useState } from "react";
import { useAct } from "../api/client.ts";
import type { Card as CardView, Matches } from "../api/schema.ts";
import { hand, Link, useHanded } from "../navigation";
import { Page } from "../Shell";
import {
  Button,
  Empty,
  Field,
  Form,
  Loading,
  Panel,
  Refusal,
  Segments,
  Status,
  Submit,
  Time,
  walk,
} from "../ui";
import { t } from "../words.ts";
import { Card } from "./Card";
import { stationUrl } from "./Today";

type Kind = keyof typeof t.lookup.kinds;
type Asked = { kind: Kind; value: string; cursor?: string };

export function cardState(card: CardView) {
  if (card.retired) return <Status tone="critical">{t.card.retired}</Status>;
  return card.blocked ? (
    <Status tone="critical">{t.card.blocked}</Status>
  ) : (
    <Status tone="done">{t.card.unblocked}</Status>
  );
}

function Results({ found, more }: { found: Matches; more: (cursor: string) => void }) {
  if (found.found === "card") return <Card card={found.card} key={found.card.reference} />;
  if (!found.items.length)
    return (
      <Empty title={t.lookup.none}>
        <p>{t.lookup.noneHint}</p>
      </Empty>
    );
  return (
    <Panel title={t.lookup.matches}>
      <ol onKeyDown={walk} className="[&>li]:border-b [&>li]:border-separator [&>li:last-child]:border-0">
        {found.found === "sessions"
          ? found.items.map((item) => (
              <li key={item.position} className="flex flex-wrap items-center gap-x-3 gap-y-1 py-2.5">
                <Link href={`/sessions/${item.position}`} data-row className="tap font-semibold">
                  {t.today.session} {item.transaction}
                </Link>
                <Link className="tap" href={stationUrl(item.identity)}>
                  {item.identity}
                </Link>
                <span className="text-text-2">
                  <Time at={item.decided_at} />
                </span>
              </li>
            ))
          : found.items.map((card) => (
              <li key={card.reference} className="flex flex-wrap items-center gap-x-3 gap-y-1 py-2.5">
                <strong className="font-semibold">{card.visual}</strong>
                {cardState(card)}
                <Button data-row onClick={() => hand({ to: "card", reference: card.reference }, "/lookup")}>
                  {t.session.openCard}
                </Button>
              </li>
            ))}
      </ol>
      {found.next && (
        <Button onClick={() => found.next && more(found.next)} className="justify-self-start">
          {t.common.next}
        </Button>
      )}
    </Panel>
  );
}

export function Lookup() {
  const [kind, setKind] = useState<Kind>("transaction");
  const [value, setValue] = useState("");
  const find = useAct<Asked, Matches>("/lookup");
  const ask = (next: Asked) => {
    setKind(next.kind);
    setValue(next.value);
    void find.run(next);
  };
  useHanded("card", ({ reference }) => ask({ kind: "reference", value: reference }));
  useHanded("transaction", (what) => ask({ kind: "transaction", value: what.value }));
  const kinds = Object.keys(t.lookup.kinds) as Kind[];
  return (
    <Page area="lookup" title={t.lookup.title}>
      <Form
        role="search"
        send={() => ask({ kind, value })}
        className="panel rounded-panel border border-separator bg-surface p-4"
      >
        <Segments
          label={t.lookup.by}
          value={kind}
          options={kinds.map((key) => [key, t.lookup.kinds[key]])}
          choose={setKind}
        />
        <Field
          label={t.lookup.kinds[kind]}
          hint={t.lookup.hints[kind]}
          name="value"
          type="search"
          data-page-search
          required
          maxLength={256}
          value={value}
          onChange={(e) => setValue(e.target.value)}
        />
        <Submit busy={find.busy} icon="search" className="justify-self-start">
          {t.lookup.go}
        </Submit>
        <p className="text-callout text-text-2">{t.lookup.privacy}</p>
      </Form>
      {find.busy && <Loading />}
      <Refusal act={find} says={{ not_found: `${t.lookup.none}. ${t.lookup.noneHint}` }} />
      {find.data && (
        <Results found={find.data} more={(cursor) => find.sent && ask({ ...find.sent, cursor })} />
      )}
    </Page>
  );
}
