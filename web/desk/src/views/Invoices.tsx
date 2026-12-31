// The partners' invoices, and cancelling one: a preview of the cancellation and of the invoice in its
// place, then the confirmation of exactly that. An issued invoice is never changed.
import { type ReactNode, useEffect, useRef } from "react";
import { type Act, useAct, useRead } from "../api/client.ts";
import type {
  CancellationPreview,
  Cancelled,
  InvoiceRow,
  InvoiceView,
  PageOfInvoiceRow,
  Proposal,
  Sums,
} from "../api/schema.ts";
import { count, date, money, month } from "../format.ts";
import { Link, withParams } from "../navigation";
import { Page } from "../Shell";
import { useSession, useWho } from "../session";
import {
  Button,
  ButtonLink,
  Empty,
  Facts,
  Field,
  Form,
  Loading,
  Notice,
  Outside,
  Panel,
  Partial,
  Refusal,
  Revise,
  Row,
  refusedAt,
  Select,
  Shown,
  Status,
  Submit,
  Table,
  Time,
  type Tone,
} from "../ui";
import { t } from "../words.ts";

export const invoiceUrl = (number: string) => `/invoices/${encodeURIComponent(number)}`;

type Asked = { number: string; reason: string; reissue: boolean; review?: string };

function State({ row }: { row: InvoiceRow }) {
  const { submission } = row;
  let [tone, word]: [Tone | undefined, string] = ["info", t.today.waiting];
  if (row.cancelled_by)
    [tone, word] = [undefined, row.replaced_by ? t.invoices.replaced : t.invoices.cancelled];
  else if (typeof submission === "object")
    [tone, word] = "rejected" in submission ? ["critical", t.today.rejected] : ["done", t.invoices.accepted];
  return <Status tone={tone}>{word}</Status>;
}

/** The documents an invoice belongs with, each a link. */
const beside = (row: InvoiceRow) =>
  (
    [
      [t.invoices.cancels, row.cancels],
      [t.invoices.replaces, row.replaces],
      [t.invoices.cancelledBy, row.cancelled_by],
      [t.invoices.replacedBy, row.replaced_by],
    ] as const
  ).flatMap(([how, number]) => (number === null ? [] : [{ how, number }]));

function Line({ row }: { row: InvoiceRow }) {
  return (
    <li className="flex flex-wrap items-start gap-x-4 gap-y-1 border-b border-separator py-3 last:border-0">
      <State row={row} />
      <div className="min-w-40 flex-1">
        <p>
          <Link href={invoiceUrl(row.number)} data-row className="font-semibold">
            {row.number}
          </Link>{" "}
          · {row.partner}, {month(row.period)}
        </p>
        <p className="text-callout text-text-2">
          {date(row.issued_on)}
          {beside(row).map(({ how, number }) => (
            <span key={how}>
              {" "}
              · {how} <Link href={invoiceUrl(number)}>{number}</Link>
            </span>
          ))}
        </p>
        {row.proposed && <p className="text-callout">{t.invoices.proposed}</p>}
      </div>
      <span className="num">{money(row.total, row.currency)}</span>
    </li>
  );
}

export function Invoices({ url }: { url: URL }) {
  const { finance } = useSession();
  const after = url.searchParams.get("after");
  const read = useRead<PageOfInvoiceRow>(
    finance ? `/invoices${after ? `?${new URLSearchParams({ after })}` : ""}` : null,
    30_000,
  );
  return (
    <Page area="invoices" title={t.invoices.title}>
      {!finance ? (
        <p>{t.invoices.needsFinance}</p>
      ) : (
        <Shown read={read}>
          {(list) =>
            list.items.length ? (
              <Panel>
                <ol>
                  {list.items.map((row) => (
                    <Line key={row.number} row={row} />
                  ))}
                </ol>
                <p className="flex gap-4">
                  {after && (
                    <Link className="tap" href={withParams({ after: null })}>
                      {t.common.newest}
                    </Link>
                  )}
                  {list.older !== null && (
                    <Link className="tap" href={withParams({ after: list.older })}>
                      {t.invoices.older}
                    </Link>
                  )}
                </p>
              </Panel>
            ) : (
              <Empty title={t.invoices.none}>
                <p>{t.invoices.noneHint}</p>
              </Empty>
            )
          }
        </Shown>
      )}
    </Page>
  );
}

/** What was invoiced, what is taken back, what is owed instead, and the difference. */
function Amounts({ of }: { of: CancellationPreview }) {
  const rows: [string, Sums | null][] = [
    [t.invoices.original(of.number), of.original],
    [t.invoices.cancellation, of.cancellation],
    [t.invoices.newInvoice, of.invoice],
    [t.invoices.difference, of.difference],
  ];
  return (
    <Table
      label={t.invoices.amounts}
      head={[t.invoices.document, t.months.net, t.months.tax, t.months.gross, t.invoices.sessions]}
    >
      {rows.map(
        ([name, sums]) =>
          sums && (
            <tr key={name} className={sums === of.difference ? "font-semibold" : undefined}>
              <td>{name}</td>
              <td className="num">{money(sums.net, of.currency)}</td>
              <td className="num">{money(sums.tax, of.currency)}</td>
              <td className="num">{money(sums.total, of.currency)}</td>
              <td className="num">{count(sums.sessions)}</td>
            </tr>
          ),
      )}
    </Table>
  );
}

function Changes({ of }: { of: CancellationPreview }) {
  if (!of.changes.length) return null;
  return (
    <>
      <Table
        label={t.invoices.changes}
        head={[t.invoices.record, t.invoices.correctedBy, t.invoices.before, t.invoices.after]}
      >
        {of.changes.map((change) => (
          <tr key={change.record}>
            <td>{change.record}</td>
            <td>{change.by ?? "–"}</td>
            <td className="num">{money(change.before, of.currency)}</td>
            <td className="num">
              {change.after === null ? t.invoices.notBilled : money(change.after, of.currency)}
            </td>
          </tr>
        ))}
      </Table>
      {of.changes_omitted > 0 && <Partial>{t.invoices.more(count(of.changes_omitted))}</Partial>}
    </>
  );
}

function Done({ done }: { done: Cancelled }) {
  return (
    <Panel title={t.invoices.done(done.number)}>
      <div role="status">
        <Notice tone="done">{t.invoices.delivered}</Notice>
      </div>
      <Row>
        <ButtonLink href={invoiceUrl(done.cancellation)}>
          {t.invoices.openCancellation(done.cancellation)}
        </ButtonLink>
        {done.invoice !== null && (
          <ButtonLink href={invoiceUrl(done.invoice)}>{t.invoices.openNew(done.invoice)}</ButtonLink>
        )}
      </Row>
    </Panel>
  );
}

function Cancel({
  view,
  review,
  confirm,
  look,
}: {
  view: InvoiceView;
  review: Act<Asked, CancellationPreview>;
  confirm: Act<Asked, Cancelled>;
  look: () => void;
}) {
  const { data: held, sent: asked } = review;
  const prepared = view.proposal?.prepared;
  if (held && asked)
    return (
      <Panel title={t.invoices.previewTitle(held.number)} note={asked.reason}>
        <Amounts of={held} />
        <Changes of={held} />
        {held.terms.length > 0 && (
          <Notice tone="info" title={t.invoices.termsChanged}>
            {held.terms.map((name) => t.invoices.terms[name] ?? name).join(", ")}
          </Notice>
        )}
        <Notice tone="info">{held.reissue ? t.invoices.effectReissue : t.invoices.effectCancel}</Notice>
        <Row>
          <Submit
            type="button"
            busy={confirm.busy}
            onClick={() => void confirm.run({ ...asked, review: held.review })}
          >
            {held.reissue ? t.invoices.confirmReissue : t.invoices.confirmCancel}
          </Submit>
          <Revise review={review} confirm={confirm} />
        </Row>
        <Refusal
          act={confirm}
          says={{ conflict: t.invoices.changed }}
          check={{ words: t.invoices.check, go: look }}
        />
        {confirm.problem?.code === "conflict" && (
          <Row>
            <Button
              icon="renew"
              onClick={() => {
                confirm.reset();
                void review.run(asked);
              }}
            >
              {t.invoices.previewAgain}
            </Button>
          </Row>
        )}
      </Panel>
    );
  return (
    <Panel title={t.invoices.cancel} note={t.invoices.cancelHint}>
      <Form
        key={prepared?.case}
        send={(fields) =>
          void review.run({
            number: view.number,
            reason: (fields.reason ?? "").trim(),
            reissue: fields.reissue === "yes",
          })
        }
      >
        <Field
          label={t.common.reason}
          hint={t.invoices.reasonHint}
          name="reason"
          required
          maxLength={500}
          defaultValue={asked?.reason ?? offered(view.proposal)?.reason}
          error={refusedAt(review.problem, "reason")}
        />
        <Select
          label={t.invoices.afterwards}
          name="reissue"
          defaultValue={(asked ?? offered(view.proposal))?.reissue === false ? "no" : "yes"}
          options={[
            ["yes", t.invoices.reissue],
            ["no", t.invoices.only],
          ]}
        />
        <Row>
          <Submit busy={review.busy}>{t.invoices.preview}</Submit>
        </Row>
      </Form>
      {review.busy && <Loading rows={2} />}
      <Refusal act={review} />
    </Panel>
  );
}

/** What a proposal asks for: the agent's words, or the plain ones of a correction. */
const offered = (proposal: Proposal | null) =>
  proposal && (proposal.prepared ?? { reason: t.invoices.correctedReason, reissue: true });

function Proposed({ view, look }: { view: InvoiceView; look: () => void }) {
  const { write } = useSession();
  const who = useWho();
  const dismiss = useAct<{ number: string; proposal: string }>("/invoices/dismiss");
  const { proposal } = view;
  if (!proposal) return null;
  const { prepared, corrections } = proposal;
  return (
    <Panel title={t.invoices.proposed} id="proposal">
      {corrections.length > 0 && (
        <>
          <p>{t.invoices.corrections(count(corrections.length))}</p>
          <ul className="grid gap-1">
            {corrections.slice(0, 20).map(({ record, by }) => (
              <li key={record} className="num">
                {record} → {by}
              </li>
            ))}
          </ul>
          {corrections.length > 20 && <Partial>{t.invoices.more(count(corrections.length - 20))}</Partial>}
        </>
      )}
      {prepared && (
        <Facts
          rows={[
            [t.invoices.preparedBy, who(prepared.by)],
            [t.common.reason, prepared.reason],
            [t.invoices.case, prepared.case],
            [t.invoices.preparedAt, <Time key="at" at={prepared.at} />],
          ]}
        />
      )}
      {write && (
        <Row>
          <Button
            disabled={dismiss.busy}
            onClick={() => void dismiss.run({ number: view.number, proposal: proposal.proposal }, look)}
          >
            {t.invoices.dismiss}
          </Button>
        </Row>
      )}
      <p className="text-callout text-text-2">{t.invoices.dismissHint}</p>
      <Refusal act={dismiss} />
    </Panel>
  );
}

function Document({ view }: { view: InvoiceView }) {
  const { submission, collection } = view;
  const amount = (text: string) => money(text, view.currency);
  return (
    <Panel
      title={
        <>
          <span className="num">{amount(view.total)}</span> <State row={view} />
        </>
      }
      note={`${view.partner}, ${month(view.period)}`}
    >
      {typeof submission === "object" && "rejected" in submission && (
        <Notice tone="critical">{submission.rejected.reason}</Notice>
      )}
      <Facts
        rows={[
          ...beside(view).map(({ how, number }): [string, ReactNode] => [
            how,
            <Link key={how} href={invoiceUrl(number)}>
              {number}
            </Link>,
          ]),
          [t.invoices.issued, date(view.issued_on)],
          view.due_on !== null && [t.invoices.due, date(view.due_on)],
          [t.months.net, amount(view.net)],
          [t.months.tax, amount(view.tax)],
          [t.invoices.sessions, count(view.sessions)],
          collection && [
            t.invoices.collection,
            [
              t.invoices.collections[collection.state] ??
                t.handovers.states[collection.state] ??
                collection.state,
              collection.reason,
            ]
              .filter(Boolean)
              .join(": "),
          ],
        ]}
      />
      {view.notes.map((note) => (
        <p key={note}>{note}</p>
      ))}
      <Row>
        {view.page !== null && <Outside href={view.page}>{t.invoices.openPage}</Outside>}
        {collection && <Link href="/handovers">{t.handovers.title}</Link>}
      </Row>
    </Panel>
  );
}

export function Invoice({ number, url }: { number: string; url: URL }) {
  const { finance, write } = useSession();
  const read = useRead<InvoiceView>(finance ? `/invoices/${encodeURIComponent(number)}` : null);
  const review = useAct<Asked, CancellationPreview>("/invoices/preview");
  const confirm = useAct<Asked, Cancelled>("/invoices/confirm", { confirms: true });
  const look = () => {
    confirm.reset();
    review.reset();
    read.again();
  };
  // Whoever comes from the proposal in Heute sees its preview at once.
  const opened = useRef(false);
  const view = read.data;
  useEffect(() => {
    const asks = view && write && view.cancellable && offered(view.proposal);
    if (opened.current || !asks || !url.searchParams.has("preview")) return;
    opened.current = true;
    void review.run({ number: view.number, reason: asks.reason, reissue: asks.reissue });
  });
  return (
    <Page
      area="invoices"
      title={
        view?.kind === "cancellation" ? t.invoices.cancellationTitle(number) : t.invoices.invoice(number)
      }
      up={{ href: "/invoices", name: t.invoices.title }}
    >
      {!finance ? (
        <p>{t.invoices.needsFinance}</p>
      ) : (
        <Shown read={read}>
          {(view) => (
            <>
              {confirm.data ? (
                <Done done={confirm.data} />
              ) : (
                <>
                  {!review.data && <Proposed view={view} look={look} />}
                  {view.cancellable && write && (
                    <Cancel view={view} review={review} confirm={confirm} look={look} />
                  )}
                  {view.cancellable && !write && <Partial>{t.invoices.needsWriter}</Partial>}
                </>
              )}
              <Document view={view} />
            </>
          )}
        </Shown>
      )}
    </Page>
  );
}
