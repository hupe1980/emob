// The month close: what a month bills, what holds it, and closing it. The account system issues the
// bill; an amount shown here is the one billd computed.
import { type ReactNode, useState } from "react";
import { useAct, useRead } from "../api/client.ts";
import type { AccountList, MonthLine, MonthView, Unbilled } from "../api/schema.ts";
import { lastMonth, money, month } from "../format.ts";
import { Page } from "../Shell";
import { useSession } from "../session";
import {
  Button,
  ButtonLink,
  Disclosure,
  Facts,
  Field,
  Loading,
  Notice,
  Panel,
  Reference,
  Refusal,
  Row,
  Said,
  Select,
  Shown,
  Status,
  Submit,
} from "../ui";
import { t } from "../words.ts";
import { accountName } from "./Contracts";

type Asked = { account: string; period: string; review?: string };

/** The payer and the month, from the list or by reference. */
export function PickMonth({
  title,
  account,
  children,
  send,
}: {
  title: string;
  account?: string;
  children: ReactNode;
  send: (asked: Asked, action: string) => void;
}) {
  const accounts = useRead<AccountList>("/accounts");
  const [byHand, setByHand] = useState(false);
  const known = accounts.data?.accounts ?? [];
  const listed = !byHand && !account;
  return (
    <Panel title={title}>
      <Shown read={accounts} rows={2}>
        {() => (
          <form
            className="grid gap-3"
            onSubmit={(event) => {
              event.preventDefault();
              const fields = new FormData(event.currentTarget);
              const pressed = (event.nativeEvent as SubmitEvent).submitter as HTMLButtonElement | null;
              send(
                {
                  account: String(fields.get("account") ?? "").trim(),
                  period: String(fields.get("period") ?? ""),
                },
                pressed?.value ?? "",
              );
            }}
          >
            {listed ? (
              <Select
                label={t.common.account}
                name="account"
                required
                defaultValue={known.length === 1 ? known[0]?.id : ""}
                empty={t.common.choose}
                hint={known.length ? undefined : t.common.noAccount}
                options={known.map((item) => [item.id, accountName(item)])}
              />
            ) : (
              <Field
                key={account}
                label={t.common.account}
                name="account"
                required
                maxLength={32}
                defaultValue={account}
                readOnly={Boolean(account)}
              />
            )}
            {!account && (
              <Button className="justify-self-start" onClick={() => setByHand(!byHand)}>
                {byHand ? t.months.fromList : t.months.byReference}
              </Button>
            )}
            <Field
              label={t.common.month}
              hint={t.months.monthHint}
              name="period"
              type="month"
              required
              pattern="[0-9]{4}-[0-9]{2}"
              placeholder="2026-11"
              defaultValue={lastMonth()}
              max={lastMonth()}
            />
            <Row>{children}</Row>
          </form>
        )}
      </Shown>
    </Panel>
  );
}

function withheldReason(code: string) {
  const many = /^(\d+)_agreements_exceed_100$/.exec(code);
  if (many?.[1]) return t.months.tooMany(many[1]);
  return t.months.reasons[code] ?? t.months.otherReason(code);
}

function Withheld({ title, note, items }: { title: string; note: string; items: Unbilled[] }) {
  if (!items.length) return null;
  return (
    <Panel title={title} note={note}>
      <ul className="grid gap-3">
        {items.map((item) => (
          <li key={item.source + item.reason}>
            <p>{withheldReason(item.reason)}</p>
            <p className="text-callout text-text-2">
              <Reference>{item.source}</Reference>
            </p>
          </li>
        ))}
      </ul>
    </Panel>
  );
}

function Line({ line, currency }: { line: MonthLine; currency: string }) {
  const amount = (text: string) => money(text, currency);
  const name = line.kind === "session" && line.cpo ? t.months.partner : t.months.kinds[line.kind];
  return (
    <li className="grid gap-1 border-b border-separator py-2.5 last:border-0">
      <p className="flex flex-wrap justify-between gap-x-4">
        <strong className="font-semibold">{name}</strong>
        <span className="num">{amount(line.gross)}</span>
      </p>
      <Disclosure summary={t.months.evidence}>
        <Facts
          rows={[
            [t.months.net, amount(line.net)],
            [t.months.tax, amount(line.tax)],
            line.cpo !== null && [t.roaming.session, line.cpo],
            line.cpo_net !== null && [t.months.partnerNet, amount(line.cpo_net)],
            line.cpo_gross !== null && [t.months.partnerGross, amount(line.cpo_gross)],
            [t.months.source, <Reference key="source">{line.source}</Reference>],
            [t.common.agreement, <Reference key="agreement">{line.agreement}</Reference>],
            [t.contracts.digest, <Reference key="offer">{line.offer}</Reference>],
          ]}
        />
      </Disclosure>
    </li>
  );
}

const TONE = { ready: "info", held: "critical", closed: "done" } as const;
function Month({ view, close, busy }: { view: MonthView; close: () => void; busy: boolean }) {
  const { write, finance } = useSession();
  const amount = (text: string) => money(text, view.currency);
  return (
    <>
      <Panel
        title={`${view.account}, ${month(view.period)}`}
        aside={<Status tone={TONE[view.state]}>{t.months.states[view.state]}</Status>}
        note={view.revision !== null && view.revision > 1 ? t.months.revision(view.revision) : undefined}
      >
        <Facts
          rows={[
            [
              t.months.net,
              <span key="net" className="num">
                {amount(view.net)}
              </span>,
            ],
            [
              t.months.tax,
              <span key="tax" className="num">
                {amount(view.tax)}
              </span>,
            ],
            [
              t.months.gross,
              <span key="gross" className="num">
                {amount(view.gross)}
              </span>,
            ],
            [
              t.months.rounding,
              <span key="rounding" className="num">
                {amount(view.rounding)}
              </span>,
            ],
            view.fed_back !== null && [
              t.months.earned,
              <span key="earned" className="num">
                {amount(view.fed_back)}
              </span>,
            ],
            [
              t.months.payable,
              <strong key="payable" className="num text-title2 font-semibold">
                {amount(view.payable)}
              </strong>,
            ],
          ]}
        />
        {view.state === "ready" && write && (
          <>
            <Notice tone="info">{t.months.closeHint}</Notice>
            <Submit type="button" busy={busy} onClick={close} className="justify-self-start">
              {t.months.close}
            </Submit>
          </>
        )}
        {view.state === "closed" && finance && (
          <Row>
            <ButtonLink href="/line-credits">{t.months.credit}</ButtonLink>
            <ButtonLink href="/handovers">{t.credits.openHandovers}</ButtonLink>
          </Row>
        )}
      </Panel>
      <Withheld title={t.months.withheld} note={t.months.withheldHint} items={view.withheld} />
      <Withheld title={t.months.aside} note={t.months.asideHint} items={view.set_aside} />
      {view.lines.length > 0 && (
        <Panel title={t.months.lines}>
          <ol>
            {view.lines.map((line) => (
              <Line key={line.source + line.kind} line={line} currency={view.currency} />
            ))}
          </ol>
        </Panel>
      )}
    </>
  );
}

export function MonthClose() {
  const review = useAct<Asked, MonthView>("/months/review");
  const lookup = useAct<Asked, MonthView>("/months/lookup");
  const close = useAct<Asked, MonthView>("/months/close", { confirms: true });
  const only = (act: "review" | "lookup", asked: Asked) => {
    for (const other of [review, lookup, close]) other.reset();
    void { review, lookup }[act].run(asked);
  };
  const view = close.data ?? review.data ?? lookup.data;
  const busy = review.busy || lookup.busy;
  return (
    <Page area="months" title={t.months.title}>
      <PickMonth
        title={t.months.pick}
        send={({ account, period }, action) =>
          only(action === "lookup" ? "lookup" : "review", { account, period })
        }
      >
        <Submit busy={busy || close.busy}>{t.months.review}</Submit>
        <Submit busy={busy || close.busy} look="quiet" value="lookup">
          {t.months.lookup}
        </Submit>
      </PickMonth>
      {busy && <Loading />}
      <Refusal act={review} />
      <Refusal act={lookup} says={{ not_found: t.months.notFound }} />
      <Said>{close.data && t.months.closed}</Said>
      <Refusal
        act={close}
        check={{
          words: t.months.check,
          go: () => close.sent && only("lookup", { account: close.sent.account, period: close.sent.period }),
        }}
      />
      {view && (
        <Month
          view={view}
          busy={close.busy}
          close={() =>
            void close.run({ account: view.account, period: view.period, review: view.review ?? undefined })
          }
        />
      )}
    </Page>
  );
}
