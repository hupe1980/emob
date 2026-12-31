// Driver contracts: enrol a card for one offer, open an agreement by its reference, replace its card
// or end it. Every change is reviewed first, and the review shows exactly what is confirmed.
import { useState } from "react";
import { useAct, useRead } from "../api/client.ts";
import type {
  Agreement,
  AgreementChange,
  ChangeKind,
  ChangeReview,
  Enrolment,
  EnrolmentReview,
  OfferView,
  WaitingOrder,
} from "../api/schema.ts";
import { money, percent } from "../format.ts";
import { hand, useHanded } from "../navigation";
import { Page } from "../Shell";
import { useSession, useWho } from "../session";
import {
  Button,
  Disclosure,
  Facts,
  Field,
  Form,
  Loading,
  Notice,
  Panel,
  Partial,
  Reference,
  Refusal,
  Revise,
  Row,
  Said,
  Select,
  Shown,
  Status,
  Submit,
  Table,
  Time,
} from "../ui";
import { t } from "../words.ts";

export const accountName = (account: { id: string; kind: "private" | "fleet" }) =>
  `${account.id} (${account.kind === "fleet" ? t.common.fleet : t.common.private})`;
/** The shape of an agreement's reference, checked before anything is sent. */
export const AGREEMENT = { pattern: "[0-9a-f]{64}", maxLength: 64, required: true } as const;
const STAGE = { received: "info", held: "info", approved: "done", declined: "critical" } as const;

export function FindAgreement({
  title,
  action,
  busy,
  find,
}: {
  title: string;
  action: string;
  busy: boolean;
  find: (agreement: string) => void;
}) {
  return (
    <Panel title={title}>
      <Form send={(fields) => find((fields.agreement ?? "").trim())}>
        <Field label={t.common.agreement} hint={t.common.agreementHint} name="agreement" {...AGREEMENT} />
        <Submit busy={busy} look="quiet" className="justify-self-start">
          {action}
        </Submit>
      </Form>
    </Panel>
  );
}

function Terms({ offer }: { offer: OfferView }) {
  const amount = (text: string) => money(text, offer.currency);
  return (
    <Panel title={t.contracts.prices} note={offer.name}>
      <Facts
        rows={[
          ...offer.prices.map((price): [string, string] => {
            const [name, unit] = t.contracts.per[price.per] as [string, string];
            return [name, `${amount(price.amount)} / ${unit}`];
          }),
          [t.contracts.monthly, amount(offer.monthly)],
          [t.contracts.vat, percent(offer.vat)],
          [t.contracts.point, offer.point],
          [t.contracts.provider, offer.provider],
          [t.contracts.planName, offer.plan],
          [t.contracts.from, <Time key="from" at={offer.from} />],
          [t.contracts.until, offer.until ? <Time key="until" at={offer.until} /> : t.contracts.openEnd],
        ]}
      />
      <Disclosure summary={t.contracts.fees}>
        <Facts
          rows={[
            [t.contracts.energyFee, `${amount(offer.energy_fee)} / kWh`],
            [t.contracts.sessionFee, amount(offer.session_fee)],
            [t.contracts.roamingFee, amount(offer.roaming_fee)],
            [t.contracts.version, offer.version],
            [t.contracts.digest, <Reference key="digest">{offer.reference}</Reference>],
          ]}
        />
      </Disclosure>
    </Panel>
  );
}

const orderKey = (order: WaitingOrder) => `${order.sender}|${order.client_reference}|${order.item}`;

function Orders({ orders, pick }: { orders: WaitingOrder[] | null; pick: (order: WaitingOrder) => void }) {
  return (
    <Panel title={t.contracts.orders} note={t.contracts.ordersHint}>
      {orders === null ? (
        <Partial>{t.contracts.ordersUnread}</Partial>
      ) : orders.length === 0 ? (
        <p className="text-text-2">{t.contracts.noOrders}</p>
      ) : (
        <Table
          label={t.contracts.orders}
          head={[t.contracts.sender, t.contracts.orderRef, t.contracts.offer, t.palette.action]}
        >
          {orders.map((order) => (
            <tr key={orderKey(order)}>
              <td>{order.sender}</td>
              <td>{order.client_reference}</td>
              <td>{order.offer ?? "–"}</td>
              <td>
                <Button
                  aria-label={t.contracts.pickLabel(order.client_reference)}
                  onClick={() => pick(order)}
                >
                  {t.contracts.pick}
                </Button>
              </td>
            </tr>
          ))}
        </Table>
      )}
    </Panel>
  );
}

type Intake = { account: string; point: string; plan: string; stock: string };
type Confirm = { operation: string; order?: Pick<WaitingOrder, "sender" | "client_reference" | "item"> };

function Enrol({
  options,
  order,
  unpick,
  done,
}: {
  options: Enrolment;
  order?: WaitingOrder;
  unpick: () => void;
  done: (agreement: Agreement) => void;
}) {
  const review = useAct<Intake, EnrolmentReview>("/contracts/preview");
  const confirm = useAct<Confirm, Agreement>("/contracts/confirm", { confirms: true });
  const held = review.data;
  const link = order && { sender: order.sender, client_reference: order.client_reference, item: order.item };
  if (held)
    return (
      <>
        <Panel title={t.contracts.enrol}>
          <Facts
            rows={[
              [t.contracts.card, held.card],
              [t.common.account, held.account],
              order && [t.contracts.orderRef, order.client_reference],
              [t.common.confirmBy, <Time key="by" at={held.expires_at} />],
            ]}
          />
          <Notice tone="info">{t.contracts.effect}</Notice>
          <Row>
            <Submit
              type="button"
              busy={confirm.busy}
              onClick={() => void confirm.run({ operation: held.operation, order: link }, done)}
            >
              {t.contracts.confirm}
            </Submit>
            <Revise review={review} confirm={confirm} />
          </Row>
          <Refusal
            act={confirm}
            check={{
              words: t.contracts.check,
              go: () => hand({ to: "agreement", agreement: held.operation }, "/contracts"),
            }}
          />
        </Panel>
        <Terms offer={held.offer} />
      </>
    );
  if (!options.accounts.length || !options.offers.length)
    return (
      <Panel title={t.contracts.enrol}>
        <p className="text-text-2">{options.offers.length ? t.common.noAccount : t.contracts.noOffers}</p>
      </Panel>
    );
  return (
    <Panel title={t.contracts.enrol} note={order && t.contracts.picked(order.client_reference)}>
      <Form
        send={(fields) => {
          const offer = options.offers[Number.parseInt(fields.offer ?? "", 10)];
          if (offer)
            void review.run({
              account: fields.account ?? "",
              point: offer.point,
              plan: offer.plan,
              stock: (fields.stock ?? "").trim(),
            });
        }}
      >
        <Select
          label={t.common.account}
          name="account"
          required
          defaultValue={options.accounts.length === 1 ? options.accounts[0]?.id : ""}
          empty={t.common.choose}
          options={options.accounts.map((account) => [account.id, accountName(account)])}
        />
        <Select
          label={t.contracts.plan}
          name="offer"
          required
          defaultValue=""
          empty={t.common.choose}
          options={options.offers.map((offer, i) => [String(i), `${offer.name} · ${offer.point}`])}
        />
        <Field
          label={t.contracts.stock}
          hint={t.contracts.stockHint}
          name="stock"
          required
          pattern="[A-Z0-9\-]+"
          maxLength={64}
        />
        <Row>
          <Submit busy={review.busy}>{t.contracts.review}</Submit>
          {order && <Button onClick={unpick}>{t.contracts.unpick}</Button>}
        </Row>
      </Form>
      <Refusal act={review} />
    </Panel>
  );
}

function Changed({ change }: { change: AgreementChange }) {
  const who = useWho();
  return (
    <Panel title={change.action === "end" ? t.contracts.ended : t.contracts.replaced}>
      <Facts
        rows={[
          [t.contracts.retiredCard, change.previous_card],
          change.current_card !== null && [t.contracts.replacement, change.current_card],
          [t.contracts.changedAt, <Time key="at" at={change.at} />],
          [t.contracts.changedBy, who(change.actor)],
        ]}
      />
    </Panel>
  );
}

function Manage({ agreement, done }: { agreement: string; done: () => void }) {
  const review = useAct<{ agreement: string; action: ChangeKind; stock?: string }, ChangeReview>(
    "/contracts/change/preview",
  );
  const confirm = useAct<{ agreement: string; operation: string }, AgreementChange>(
    "/contracts/change/confirm",
    {
      confirms: true,
    },
  );
  const held = review.data;
  if (held) {
    const ends = held.action === "end";
    return (
      <Panel title={ends ? t.contracts.end : t.contracts.replace}>
        <Facts
          rows={[
            [t.contracts.current, held.current_card],
            held.replacement_card !== null && [t.contracts.replacement, held.replacement_card],
            [t.common.account, held.account],
            [t.common.confirmBy, <Time key="by" at={held.expires_at} />],
          ]}
        />
        <Notice tone="info">{ends ? t.contracts.endEffect : t.contracts.replaceEffect}</Notice>
        <Row>
          <Submit
            type="button"
            busy={confirm.busy}
            look={ends ? "danger" : "strong"}
            onClick={() => void confirm.run({ agreement, operation: held.operation }, done)}
          >
            {ends ? t.contracts.confirmEnd : t.contracts.confirmReplace}
          </Submit>
          <Revise review={review} confirm={confirm} />
        </Row>
        <Refusal act={confirm} check={{ words: t.contracts.check, go: done }} />
      </Panel>
    );
  }
  return (
    <Panel title={t.contracts.manage} className="no-print">
      <Disclosure summary={t.contracts.replace}>
        <Form
          send={(fields) =>
            void review.run({ agreement, action: "replace", stock: (fields.stock ?? "").trim() })
          }
        >
          <Field
            label={t.contracts.replaceStock}
            hint={t.contracts.stockHint}
            name="stock"
            required
            pattern="[A-Z0-9\-]+"
            maxLength={64}
          />
          <Submit busy={review.busy} look="quiet" className="justify-self-start">
            {t.contracts.reviewReplace}
          </Submit>
        </Form>
      </Disclosure>
      <Disclosure summary={t.contracts.end}>
        <p className="mb-3 text-text-2">{t.contracts.endEffect}</p>
        <Button disabled={review.busy} onClick={() => void review.run({ agreement, action: "end" })}>
          {t.contracts.reviewEnd}
        </Button>
      </Disclosure>
      <Refusal act={review} />
    </Panel>
  );
}

function Opened({ view, again }: { view: Agreement; again: () => void }) {
  const who = useWho();
  const { write } = useSession();
  return (
    <>
      <Panel
        title={t.contracts.agreement}
        aside={
          view.withdrawal ? (
            <Status tone={STAGE[view.withdrawal]}>{t.contracts.stages[view.withdrawal]}</Status>
          ) : (
            view.change?.action === "end" && <Status>{t.contracts.ended}</Status>
          )
        }
      >
        <Facts
          rows={[
            [t.lookup.kinds.emaid, view.emaid],
            [t.common.account, view.account ?? t.contracts.unassigned],
            [t.contracts.card, view.card],
            [t.contracts.issuedAt, <Time key="at" at={view.at} />],
            [t.contracts.issuedBy, who(view.actor)],
            [t.common.agreement, <Reference key="ref">{view.reference}</Reference>],
          ]}
        />
        <Row>
          <Button onClick={() => hand({ to: "card", reference: view.card_reference }, "/lookup")}>
            {t.contracts.openCard}
          </Button>
          {write && (
            <Button
              onClick={() => hand({ to: "withdrawal", agreement: view.reference }, "/contracts/withdrawal")}
            >
              {t.contracts.openWithdrawal}
            </Button>
          )}
        </Row>
      </Panel>
      {view.change && <Changed change={view.change} />}
      {write && view.change?.action !== "end" && view.withdrawal !== "approved" && (
        <Manage agreement={view.reference} done={again} />
      )}
      <Terms offer={view.offer} />
    </>
  );
}

function Start({
  opened,
  find,
  busy,
}: {
  opened: (a: Agreement) => void;
  find: (id: string) => void;
  busy: boolean;
}) {
  const { write } = useSession();
  const options = useRead<Enrolment>(write ? "/contracts" : null);
  const [order, setOrder] = useState<WaitingOrder>();
  return (
    <>
      <FindAgreement title={t.contracts.find} action={t.contracts.open} busy={busy} find={find} />
      {write && (
        <Shown read={options}>
          {(held) => (
            <>
              <Orders orders={held.orders} pick={setOrder} />
              <Enrol
                key={order ? orderKey(order) : ""}
                options={held}
                order={order}
                unpick={() => setOrder(undefined)}
                done={opened}
              />
            </>
          )}
        </Shown>
      )}
    </>
  );
}

export function Contracts() {
  const find = useAct<{ agreement: string }, Agreement>("/contracts/lookup");
  const [created, setCreated] = useState<Agreement>();
  const open = (agreement: string) => {
    setCreated(undefined);
    void find.run({ agreement });
  };
  useHanded("agreement", ({ agreement }) => open(agreement));
  const view = created ?? find.data;
  return (
    <Page area="contracts" title={t.contracts.title}>
      <Said>{created && t.contracts.created}</Said>
      <Refusal act={find} />
      {find.busy && !view ? (
        <Loading />
      ) : view ? (
        <>
          <Opened key={view.reference} view={view} again={() => open(view.reference)} />
          <Button
            icon="back"
            className="justify-self-start"
            onClick={() => {
              setCreated(undefined);
              find.reset();
            }}
          >
            {t.contracts.title}
          </Button>
        </>
      ) : (
        <Start opened={setCreated} find={open} busy={find.busy} />
      )}
    </Page>
  );
}
