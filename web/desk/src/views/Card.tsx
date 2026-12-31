// One charging card at its provider: its state, its history, and blocking or unblocking it in two
// steps, of which the first shows what the second does.
import { useState } from "react";
import { useAct } from "../api/client.ts";
import type { CardChange, CardReview, Card as View } from "../api/schema.ts";
import { hand } from "../navigation";
import { useSession, useWho } from "../session";
import {
  Disclosure,
  Facts,
  Form,
  Notice,
  Panel,
  Reference,
  Refusal,
  Revise,
  Row,
  Said,
  Select,
  Submit,
  Time,
} from "../ui";
import { t } from "../words.ts";
import { cardState } from "./Lookup";

const REASONS = {
  block: ["lost", "stolen", "suspected_misuse", "correction"],
  unblock: ["recovered", "cleared", "correction"],
};
const reason = (code: string) => t.card.reasons[code] ?? code;

function Change({ card, done }: { card: View; done: (change: CardChange) => void }) {
  const review = useAct<{ reference: string; blocked: boolean; reason: string }, CardReview>(
    "/cards/preview",
  );
  const confirm = useAct<{ operation: string; reference: string }, CardChange>("/cards/confirm", {
    confirms: true,
  });
  const blocked = !card.blocked;
  const held = review.data;
  const again = () => hand({ to: "card", reference: card.reference }, "/lookup");
  if (!held)
    return (
      <Panel title={blocked ? t.card.block : t.card.unblock}>
        <Form
          send={(fields) =>
            void review.run({ reference: card.reference, blocked, reason: fields.reason ?? "" })
          }
        >
          <Select
            label={t.common.reason}
            name="reason"
            required
            defaultValue=""
            empty={t.common.choose}
            options={(blocked ? REASONS.block : REASONS.unblock).map((code) => [code, reason(code)])}
          />
          <Submit busy={review.busy} look="quiet" className="justify-self-start">
            {t.card.review}
          </Submit>
        </Form>
        <Refusal act={review} />
      </Panel>
    );
  return (
    <Panel title={held.blocked ? t.card.block : t.card.unblock}>
      <Facts
        rows={[
          [t.card.number, held.visual],
          [t.common.reason, reason(held.reason)],
          [t.common.confirmBy, <Time key="by" at={held.expires_at} />],
        ]}
      />
      <Notice tone="info">
        <p>{t.card.effects[held.effect]}</p>
        <p>{t.card.offline}</p>
      </Notice>
      <Row>
        <Submit
          type="button"
          busy={confirm.busy}
          look={held.blocked ? "danger" : "strong"}
          onClick={() => void confirm.run({ operation: held.operation, reference: held.reference }, done)}
        >
          {held.blocked ? t.card.confirmBlock : t.card.confirmUnblock}
        </Submit>
        <Revise review={review} confirm={confirm} />
      </Row>
      <Refusal act={confirm} check={{ words: t.card.check, go: again }} />
    </Panel>
  );
}

export function Card({ card: opened }: { card: View }) {
  const who = useWho();
  const { write } = useSession();
  const [card, setCard] = useState(opened);
  const [changed, setChanged] = useState<CardChange>();
  return (
    <>
      <Said>{changed && `${t.card.done} ${reason(changed.reason)}.`}</Said>
      <Panel title={`${t.card.title} ${card.visual}`} aside={cardState(card)}>
        {card.retired && <p>{t.card.retiredHint}</p>}
        <Disclosure summary={t.common.reference}>
          <Reference>{card.reference}</Reference>
        </Disclosure>
      </Panel>
      {write && !card.retired && (
        <Change
          key={String(card.blocked)}
          card={card}
          done={(change) => {
            setChanged(change);
            setCard({ ...card, blocked: change.blocked, history: [change, ...card.history] });
          }}
        />
      )}
      <Panel title={t.card.history}>
        {card.history.length === 0 && <p className="text-text-2">{t.card.noHistory}</p>}
        <ol className="timeline">
          {card.history.map((change) => (
            <li key={change.operation}>
              <p>
                <strong className="font-semibold">
                  {change.blocked ? t.card.blocked : t.card.unblocked}
                </strong>{" "}
                · {reason(change.reason)} · {who(change.actor)}
              </p>
              <p className="text-callout text-text-2">
                {t.card.reviewed} <Time at={change.reviewed_at} />, {t.card.applied} <Time at={change.at} />
              </p>
            </li>
          ))}
        </ol>
      </Panel>
    </>
  );
}
