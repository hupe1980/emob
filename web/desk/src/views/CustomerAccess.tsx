// Who sees what in the customer portal: invite somebody, open what a person sees, take it away again.
// A person's id travels in the body of a call and never in the address.
import { useState } from "react";
import { useAct } from "../api/client.ts";
import type { Invitation, CustomerAccess as View } from "../api/schema.ts";
import { hand, useHanded } from "../navigation";
import { Page } from "../Shell";
import { useSession } from "../session";
import {
  Button,
  Copy,
  Facts,
  Field,
  Form,
  Loading,
  Notice,
  Panel,
  Reference,
  Refusal,
  Row,
  refusedAt,
  Said,
  Select,
  Submit,
  Time,
} from "../ui";
import { t } from "../words.ts";

type Kind = "account" | "agreement";
type Revoke = { subject: string; revision: number; kind: Kind; reference: string };

function Invite() {
  const invite = useAct<{ kind: Kind; reference: string }, Invitation>("/customer-access/invite");
  const made = invite.data;
  return (
    <Panel title={t.access.invite} note={t.access.inviteHint}>
      {made ? (
        <>
          <div role="status">
            <Notice tone="done" title={t.access.code}>
              {t.access.codeHint}
            </Notice>
          </div>
          <p className="num font-mono text-title1 font-semibold break-all" data-secret>
            {made.code}
          </p>
          <Facts
            rows={[
              [t.access.validUntil, <Time key="until" at={made.expires_at} />],
              invite.sent && [
                t.access.kinds[invite.sent.kind],
                <Reference key="ref">{invite.sent.reference}</Reference>,
              ],
            ]}
          />
          <Row>
            <Copy text={made.code} />
            <Button onClick={invite.reset}>{t.access.another}</Button>
          </Row>
        </>
      ) : (
        <>
          <Form
            send={(fields) =>
              void invite.run({ kind: fields.kind as Kind, reference: (fields.reference ?? "").trim() })
            }
          >
            <Select label={t.access.kind} name="kind" options={Object.entries(t.access.kinds)} />
            <Field
              label={t.access.reference}
              name="reference"
              required
              maxLength={64}
              error={refusedAt(invite.problem, "reference")}
            />
            <Submit busy={invite.busy} className="justify-self-start">
              {t.access.create}
            </Submit>
          </Form>
          <Refusal act={invite} />
        </>
      )}
    </Panel>
  );
}

function Grants({
  title,
  kind,
  items,
  ask,
}: {
  title: string;
  kind: Kind;
  items: string[];
  ask: (kind: Kind, reference: string) => void;
}) {
  if (!items.length) return null;
  return (
    <section className="grid gap-1">
      <h3 className="text-title3 font-semibold">{title}</h3>
      <ul>
        {items.map((reference) => (
          <li
            key={reference}
            className="flex flex-wrap items-center gap-3 border-b border-separator py-2 last:border-0"
          >
            <span className="min-w-0 flex-1">
              <Reference>{reference}</Reference>
            </span>
            <Button aria-label={t.access.revokeLabel(reference)} onClick={() => ask(kind, reference)}>
              {t.access.revoke}
            </Button>
          </li>
        ))}
      </ul>
    </section>
  );
}

function Person({ view, again }: { view: View; again: () => void }) {
  const { privacy } = useSession();
  const revoke = useAct<Revoke, View>("/customer-access/revoke", { confirms: true });
  const [held, setHeld] = useState(view);
  const [asked, setAsked] = useState<{ kind: Kind; reference: string }>();
  const ask = (kind: Kind, reference: string) => {
    revoke.reset();
    setAsked({ kind, reference });
  };
  return (
    <Panel title={held.subject}>
      <Said>{revoke.data && !asked && t.access.revoked}</Said>
      {asked ? (
        <>
          <Facts rows={[[t.access.kinds[asked.kind], <Reference key="ref">{asked.reference}</Reference>]]} />
          <Notice tone="info">{t.access.revokeEffect}</Notice>
          <Row>
            <Submit
              type="button"
              look="danger"
              busy={revoke.busy}
              onClick={() =>
                void revoke.run({ subject: held.subject, revision: held.revision, ...asked }, (next) => {
                  setHeld(next);
                  setAsked(undefined);
                })
              }
            >
              {t.access.confirm}
            </Submit>
            <Button disabled={revoke.busy} onClick={() => setAsked(undefined)}>
              {t.access.keep}
            </Button>
          </Row>
          <Refusal act={revoke} check={{ words: t.access.open, go: again }} />
        </>
      ) : (
        <>
          {!held.accounts.length && !held.agreements.length && <p>{t.access.none}</p>}
          <Grants title={t.access.accounts} kind="account" items={held.accounts} ask={ask} />
          <Grants title={t.access.agreements} kind="agreement" items={held.agreements} ask={ask} />
          {privacy && (
            <Button
              className="justify-self-start"
              onClick={() => hand({ to: "subject", subject: held.subject }, "/customer-erasure")}
            >
              {t.access.toErasure}
            </Button>
          )}
        </>
      )}
    </Panel>
  );
}

export function CustomerAccess() {
  const { write } = useSession();
  const find = useAct<{ subject: string }, View>("/customer-access/open");
  const open = (subject: string) => void find.run({ subject });
  useHanded("subject", ({ subject }) => open(subject));
  return (
    <Page area="access" title={t.access.title}>
      {!write ? (
        <p>{t.problems.read_only}</p>
      ) : (
        <>
          <Invite />
          <Panel title={t.access.find}>
            <Form send={(fields) => open((fields.subject ?? "").trim())}>
              <Field
                label={t.access.subject}
                hint={t.access.subjectHint}
                name="subject"
                required
                maxLength={255}
                error={refusedAt(find.problem, "subject")}
              />
              <Submit busy={find.busy} look="quiet" className="justify-self-start">
                {t.access.open}
              </Submit>
            </Form>
          </Panel>
          {find.busy && <Loading />}
          <Refusal act={find} says={{ not_found: t.access.unknownPerson }} />
          {find.data && (
            <Person
              key={`${find.data.subject}-${find.data.revision}`}
              view={find.data}
              again={() => find.sent && open(find.sent.subject)}
            />
          )}
        </>
      )}
    </Page>
  );
}
