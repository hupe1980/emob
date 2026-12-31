// A consumer's withdrawal from an agreement: record what arrived, decide it, and hand the lines it
// touches to the credit desk. The decision is made by a person with the case file; the desk records it.
import { useAct } from "../api/client.ts";
import type {
  Billing,
  Channel,
  Outcome,
  WithdrawalCase,
  WithdrawalFile,
  WithdrawalReview,
} from "../api/schema.ts";
import { utc } from "../format.ts";
import { hand, useHanded } from "../navigation";
import { Page } from "../Shell";
import { useSession, useWho } from "../session";
import {
  Button,
  Empty,
  Facts,
  Field,
  Form,
  Loading,
  Notice,
  Panel,
  Reference,
  Refusal,
  Revise,
  Row,
  refusedAt,
  Select,
  Status,
  Submit,
  Time,
} from "../ui";
import { t } from "../words.ts";
import { FindAgreement } from "./Contracts";

const STAGE = { received: "info", held: "info", approved: "done", declined: "critical" } as const;
const pairs = <T extends object>(words: T) => Object.entries(words) as [string, string][];
const openAgreement = (agreement: string) => hand({ to: "agreement", agreement }, "/contracts");

function Intake({ agreement, done }: { agreement: string; done: () => void }) {
  const record = useAct<
    { agreement: string; request_ref: string; received_at: string; channel: Channel },
    WithdrawalCase
  >("/contracts/withdrawal/intake", { confirms: true });
  return (
    <>
      <Empty title={t.withdrawal.none}>
        <p>{t.withdrawal.noneHint}</p>
        <Button onClick={() => openAgreement(agreement)}>{t.withdrawal.original}</Button>
      </Empty>
      <Panel title={t.withdrawal.record}>
        <Form
          send={(fields) =>
            void record.run(
              {
                agreement,
                request_ref: (fields.request_ref ?? "").trim(),
                received_at: utc(fields.received_at ?? ""),
                channel: fields.channel as Channel,
              },
              done,
            )
          }
        >
          <Field
            label={t.withdrawal.requestRef}
            hint={t.withdrawal.requestRefHint}
            name="request_ref"
            required
            maxLength={64}
            error={refusedAt(record.problem, "request_ref")}
          />
          <Field label={t.withdrawal.received} name="received_at" type="datetime-local" required />
          <Select
            label={t.withdrawal.channel}
            name="channel"
            required
            defaultValue=""
            empty={t.common.choose}
            options={pairs(t.withdrawal.channels)}
          />
          <Submit busy={record.busy} className="justify-self-start">
            {t.withdrawal.record}
          </Submit>
        </Form>
        <Refusal act={record} check={{ words: t.withdrawal.check, go: done }} />
      </Panel>
    </>
  );
}

function Decide({ agreement, done }: { agreement: string; done: () => void }) {
  const review = useAct<
    { agreement: string; outcome: Outcome; evidence_ref: string; billing: Billing },
    WithdrawalReview
  >("/contracts/withdrawal/review");
  const confirm = useAct<{ agreement: string; operation: string }, WithdrawalCase>(
    "/contracts/withdrawal/confirm",
    {
      confirms: true,
    },
  );
  const held = review.data;
  if (held)
    return (
      <Panel title={t.withdrawal.outcomes[held.outcome]}>
        <Facts
          rows={[
            [t.withdrawal.evidence, held.evidence_ref],
            [t.withdrawal.billing, t.withdrawal.billings[held.billing]],
            [t.common.confirmBy, <Time key="by" at={held.expires_at} />],
          ]}
        />
        <Notice tone="info">
          <p>{t.withdrawal.outcomeEffects[held.outcome]}</p>
          {held.billing === "review_required" && <p>{t.withdrawal.creditNote}</p>}
        </Notice>
        <Row>
          <Submit
            type="button"
            busy={confirm.busy}
            onClick={() => void confirm.run({ agreement, operation: held.operation }, done)}
          >
            {t.withdrawal.confirm}
          </Submit>
          <Revise review={review} confirm={confirm} />
        </Row>
        <Refusal act={confirm} check={{ words: t.withdrawal.check, go: done }} />
      </Panel>
    );
  return (
    <Panel title={t.withdrawal.decide}>
      <Form
        send={(fields) =>
          void review.run({
            agreement,
            outcome: fields.outcome as Outcome,
            evidence_ref: (fields.evidence_ref ?? "").trim(),
            billing: fields.billing as Billing,
          })
        }
      >
        <Field
          label={t.withdrawal.evidence}
          hint={t.withdrawal.evidenceHint}
          name="evidence_ref"
          required
          maxLength={64}
          error={refusedAt(review.problem, "evidence_ref")}
        />
        <Select
          label={t.withdrawal.outcome}
          name="outcome"
          required
          defaultValue=""
          empty={t.common.choose}
          options={pairs(t.withdrawal.outcomes)}
        />
        <Select
          label={t.withdrawal.billing}
          name="billing"
          required
          defaultValue=""
          empty={t.common.choose}
          options={pairs(t.withdrawal.billings)}
        />
        <Submit busy={review.busy} look="quiet" className="justify-self-start">
          {t.withdrawal.review}
        </Submit>
      </Form>
      <Refusal act={review} />
    </Panel>
  );
}

function Case({ view, again }: { view: WithdrawalCase; again: () => void }) {
  const who = useWho();
  const { finance } = useSession();
  const { decision } = view;
  const decided = view.stage === "approved" || view.stage === "declined";
  return (
    <>
      <Panel
        title={t.withdrawal.case}
        aside={<Status tone={STAGE[view.stage]}>{t.contracts.stages[view.stage]}</Status>}
      >
        <Facts
          rows={[
            [t.common.account, view.account],
            [t.withdrawal.accepted, <Time key="accepted" at={view.accepted_at} />],
            [t.withdrawal.requestRef, view.request_ref],
            [t.withdrawal.receivedAt, <Time key="received" at={view.received_at} />],
            [t.withdrawal.channel, t.withdrawal.channels[view.channel]],
            [t.withdrawal.recordedBy, view.recorded_by],
            [t.common.agreement, <Reference key="ref">{view.agreement}</Reference>],
          ]}
        />
        <Row>
          <Button onClick={() => openAgreement(view.agreement)}>{t.withdrawal.original}</Button>
          {view.stage === "approved" && finance && (
            <Button
              onClick={() =>
                hand({ to: "credit", agreement: view.agreement, account: view.account }, "/line-credits")
              }
            >
              {t.withdrawal.credit}
            </Button>
          )}
        </Row>
      </Panel>
      {decision && (
        <Panel title={t.withdrawal.decision}>
          <Facts
            rows={[
              [t.withdrawal.outcome, t.withdrawal.outcomes[decision.outcome]],
              [t.withdrawal.evidence, decision.evidence_ref],
              [t.withdrawal.billing, t.withdrawal.billings[decision.billing]],
              [t.withdrawal.decidedAt, <Time key="at" at={decision.at} />],
              [t.withdrawal.decidedBy, who(decision.actor)],
            ]}
          />
        </Panel>
      )}
      {!decided && <Decide key={decision?.operation ?? ""} agreement={view.agreement} done={again} />}
    </>
  );
}

export function Withdrawal() {
  const { write } = useSession();
  const find = useAct<{ agreement: string }, WithdrawalFile>("/contracts/withdrawal/lookup");
  const open = (agreement: string) => void find.run({ agreement });
  useHanded("withdrawal", ({ agreement }) => open(agreement));
  const file = find.data;
  return (
    <Page area="contracts" title={t.withdrawal.title} up={{ href: "/contracts", name: t.areas.contracts }}>
      {!write && <p>{t.problems.read_only}</p>}
      {write && !file && (
        <FindAgreement title={t.withdrawal.find} action={t.withdrawal.open} busy={find.busy} find={open} />
      )}
      {find.busy && <Loading />}
      <Refusal act={find} />
      {file &&
        (file.case ? (
          <Case view={file.case} again={() => open(file.agreement)} />
        ) : (
          <Intake agreement={file.agreement} done={() => open(file.agreement)} />
        ))}
    </Page>
  );
}
