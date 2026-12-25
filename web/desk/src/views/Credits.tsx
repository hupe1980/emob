// Crediting a line of a closed month, for a reason of the operator's own or because its agreement was
// withdrawn. The credit goes to the account system as a negative line.
import { useState } from "react";
import { useAct } from "../api/client.ts";
import type { BilledLine, CreditDecision, MonthLines } from "../api/schema.ts";
import { money, month, typed } from "../format.ts";
import { useHanded } from "../navigation";
import { Page } from "../Shell";
import { useSession } from "../session";
import {
  Button,
  ButtonLink,
  Empty,
  Facts,
  Field,
  Form,
  Loading,
  Notice,
  Panel,
  Partial,
  Reference,
  Refusal,
  Row,
  refusedAt,
  Select,
  Submit,
} from "../ui";
import { t } from "../words.ts";
import { PickMonth } from "./MonthClose";

type Reason = keyof typeof t.credits.reasons;
type Selection = { agreement?: string; account: string; period: string; page: number };
type Credit = {
  agreement?: string;
  reason?: Reason;
  account: string;
  period: string;
  line: string;
  amount: string;
  review?: string;
};

const nameOf = (line: BilledLine) =>
  line.description ?? (line.kind === "monthly" ? t.months.kinds.monthly : t.months.kinds.session);
const spent = (line: BilledLine) => /^-?0+(\.0+)?$/.test(line.left);

function Decide({ month: lines, line, back }: { month: MonthLines; line: BilledLine; back: () => void }) {
  const review = useAct<Credit, CreditDecision>("/credits/review");
  const confirm = useAct<Credit, CreditDecision>("/credits/confirm", { confirms: true });
  const amount = (text: string) => money(text, lines.currency);
  const held = review.data;
  const asked = review.sent;
  if (confirm.data)
    return (
      <Panel title={t.credits.done}>
        <div role="status">
          <Notice tone="done">{t.credits.effect}</Notice>
        </div>
        <Facts
          rows={[
            [t.credits.credited, amount(confirm.data.amount)],
            [t.credits.after, amount(confirm.data.left)],
            confirm.data.credit !== null && [
              t.common.reference,
              <Reference key="credit">{confirm.data.credit}</Reference>,
            ],
          ]}
        />
        <Row>
          <ButtonLink href="/handovers">{t.credits.openHandovers}</ButtonLink>
          <Button onClick={back}>{t.credits.check}</Button>
        </Row>
      </Panel>
    );
  return (
    <Panel title={nameOf(line)} note={`${lines.account}, ${month(lines.period)}`}>
      <Facts
        rows={[
          [t.credits.handed, amount(line.gross)],
          [t.credits.left, amount(line.left)],
          [t.months.source, <Reference key="source">{line.source}</Reference>],
        ]}
      />
      {held && asked ? (
        <>
          <Facts
            rows={[
              [
                t.credits.amount(held.currency),
                <strong key="amount" className="num font-semibold">
                  {amount(held.amount)}
                </strong>,
              ],
              [t.common.reason, asked.reason ? t.credits.reasons[asked.reason] : t.credits.withdrawal],
              [t.credits.after, amount(held.left)],
            ]}
          />
          <Notice tone="info">{t.credits.effect}</Notice>
          <Row>
            <Submit
              type="button"
              busy={confirm.busy}
              onClick={() => void confirm.run({ ...asked, amount: held.amount, review: held.review })}
            >
              {t.credits.confirm}
            </Submit>
            <Button onClick={review.reset}>{t.common.change}</Button>
          </Row>
          <Refusal act={confirm} check={{ words: t.credits.check, go: back }} />
        </>
      ) : (
        <>
          <Form
            send={(fields) =>
              void review.run({
                ...(lines.agreement ? { agreement: lines.agreement } : { reason: fields.reason as Reason }),
                account: lines.account,
                period: lines.period,
                line: line.line,
                amount: typed(fields.amount ?? ""),
              })
            }
          >
            <Field
              label={t.credits.amount(lines.currency)}
              hint={t.credits.amountHint(amount(line.left))}
              name="amount"
              inputMode="decimal"
              required
              pattern="[0-9]+([.,][0-9]{1,2})?"
              error={refusedAt(review.problem, "amount")}
            />
            {!lines.agreement && (
              <Select
                label={t.common.reason}
                name="reason"
                required
                defaultValue=""
                empty={t.common.choose}
                options={Object.entries(t.credits.reasons)}
              />
            )}
            <Row>
              <Submit busy={review.busy}>{t.credits.review}</Submit>
              <Button onClick={back}>{t.shell.back}</Button>
            </Row>
          </Form>
          <Refusal act={review} />
        </>
      )}
    </Panel>
  );
}

function Lines({
  view,
  choose,
  page,
  turn,
}: {
  view: MonthLines;
  choose: (line: BilledLine) => void;
  page: number;
  turn: (page: number) => void;
}) {
  const { write, finance } = useSession();
  if (!view.lines.length)
    return (
      <Empty title={t.credits.none}>
        <p>{t.credits.noneHint}</p>
      </Empty>
    );
  return (
    <Panel title={t.credits.lines} note={`${view.account}, ${month(view.period)}`}>
      <ol>
        {view.lines.map((line) => (
          <li
            key={line.line}
            className="flex flex-wrap items-center gap-x-4 gap-y-1 border-b border-separator py-2.5 last:border-0"
          >
            <span className="min-w-0 flex-1">
              <strong className="font-semibold">{nameOf(line)}</strong>{" "}
              <span className="num">{money(line.gross, view.currency)}</span>
              <span className="block text-callout text-text-2">
                {t.credits.left}: <span className="num">{money(line.left, view.currency)}</span>
                {line.credit !== null && ` · ${t.credits.recorded(line.credit)}`}
              </span>
            </span>
            {write && finance && !spent(line) && line.credit === null && (
              <Button aria-label={t.credits.chooseLabel(nameOf(line))} onClick={() => choose(line)}>
                {t.credits.choose}
              </Button>
            )}
          </li>
        ))}
      </ol>
      <Row>
        {page > 0 && <Button onClick={() => turn(page - 1)}>{t.common.previous}</Button>}
        {view.next_page !== null && (
          <Button onClick={() => view.next_page !== null && turn(view.next_page)}>{t.common.next}</Button>
        )}
      </Row>
      {!(write && finance) && <Partial>{t.credits.finance}</Partial>}
    </Panel>
  );
}

export function Credits() {
  const find = useAct<Selection, MonthLines>("/credits/lines");
  const [withdrawn, setWithdrawn] = useState<{ agreement: string; account: string }>();
  const [line, setLine] = useState<BilledLine>();
  const open = (asked: Selection) => {
    setLine(undefined);
    void find.run(asked);
  };
  useHanded("credit", ({ agreement, account }) => {
    find.reset();
    setLine(undefined);
    setWithdrawn({ agreement, account });
  });
  return (
    <Page area="credits" title={t.credits.title}>
      {!line && (
        <>
          {withdrawn && <Notice tone="info">{t.credits.forAgreement}</Notice>}
          <PickMonth
            title={t.credits.pick}
            account={withdrawn?.account}
            send={({ account, period }) =>
              open({ account, period, page: 0, ...(withdrawn && { agreement: withdrawn.agreement }) })
            }
          >
            <Submit busy={find.busy}>{t.credits.openLines}</Submit>
          </PickMonth>
        </>
      )}
      {find.busy && <Loading />}
      <Refusal act={find} says={{ not_found: t.months.notFound }} />
      {find.data &&
        (line ? (
          <Decide month={find.data} line={line} back={() => find.sent && open(find.sent)} />
        ) : (
          <Lines
            view={find.data}
            choose={setLine}
            page={find.sent?.page ?? 0}
            turn={(page) => find.sent && open({ ...find.sent, page })}
          />
        ))}
    </Page>
  );
}
