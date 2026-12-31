// Erasing a person's portal access: the requests other platforms sent, the review, the one
// confirmation, and the receipt with what is kept and why.
import { useAct, useRead } from "../api/client.ts";
import type { Erasure, ErasureRequest, ErasureRequests } from "../api/schema.ts";
import { count, date } from "../format.ts";
import { useHanded } from "../navigation";
import { Page } from "../Shell";
import { useSession, useWho } from "../session";
import {
  Button,
  Facts,
  Field,
  Form,
  Loading,
  Notice,
  Panel,
  Reference,
  Refusal,
  Row,
  Shown,
  Status,
  Submit,
  Time,
} from "../ui";
import { t } from "../words.ts";

const SOON = 7;
function Request({
  item,
  busy,
  review,
}: {
  item: ErasureRequest;
  busy: boolean;
  review: (subject: string) => void;
}) {
  const about = item.reference;
  return (
    <li className="grid gap-2 border-b border-separator py-3 last:border-0">
      <p className="flex flex-wrap items-center gap-2">
        <Status tone={item.days_left < 0 ? "critical" : item.days_left <= SOON ? "soon" : "info"}>
          {item.days_left < 0 ? t.erasure.overdue : t.erasure.daysLeft(count(item.days_left))}
        </Status>
        <strong className="font-semibold">{item.sender}</strong>
        {item.client_reference}
      </p>
      <Facts
        rows={[
          [
            t.erasure.due,
            <time key="due" dateTime={item.expected_by}>
              {date(item.expected_by)}
            </time>,
          ],
          about && [t.erasure.about, [about.kind, about.id, about.scheme].filter(Boolean).join(" · ")],
        ]}
      />
      <Row>
        {item.subjects.map((subject) => (
          <Button
            key={subject}
            aria-label={t.erasure.reviewLabel(subject)}
            disabled={busy}
            onClick={() => review(subject)}
          >
            {t.erasure.review}: {subject}
          </Button>
        ))}
      </Row>
    </li>
  );
}

const Retained = () => (
  <Panel title={t.erasure.retained}>
    <Facts
      rows={[
        [t.erasure.invoices, t.erasure.invoicesWhy],
        [t.erasure.charging, t.erasure.chargingWhy],
      ]}
    />
  </Panel>
);

export function CustomerErasure() {
  const who = useWho();
  const { privacy } = useSession();
  const requests = useRead<ErasureRequests>(privacy ? "/customer-erasure" : null);
  const status = useAct<{ subject: string }, Erasure>("/customer-erasure/status");
  const review = useAct<{ subject: string }, Erasure>("/customer-erasure/review");
  const confirm = useAct<{ subject: string; operation: string }, Erasure>("/customer-erasure/confirm", {
    confirms: true,
  });
  const only = (act: "status" | "review", subject: string) => {
    for (const other of [status, review, confirm]) other.reset();
    void { status, review }[act].run({ subject });
  };
  useHanded("subject", ({ subject }) => only("review", subject));
  const view = confirm.data ?? review.data ?? status.data;
  const busy = status.busy || review.busy;
  return (
    <Page area="erasure" title={t.erasure.title}>
      {!privacy ? (
        <p>{t.problems.read_only}</p>
      ) : (
        <>
          <Panel title={t.erasure.requests} note={t.erasure.requestHint}>
            <Shown read={requests} rows={2}>
              {({ items }) =>
                items.length ? (
                  <ol>
                    {items.map((item) => (
                      <Request
                        key={item.sender + item.erasure}
                        item={item}
                        busy={confirm.busy}
                        review={(s) => only("review", s)}
                      />
                    ))}
                  </ol>
                ) : (
                  <p className="text-text-2">{t.erasure.noRequests}</p>
                )
              }
            </Shown>
          </Panel>
          <Panel title={t.erasure.find}>
            <Form send={(fields) => only("status", (fields.subject ?? "").trim())}>
              <Field
                label={t.access.subject}
                hint={t.access.subjectHint}
                name="subject"
                required
                maxLength={255}
              />
              <Submit busy={busy || confirm.busy} look="quiet" className="justify-self-start">
                {t.erasure.open}
              </Submit>
            </Form>
          </Panel>
          {busy && <Loading />}
          <Refusal act={status} says={{ not_found: t.erasure.unknownPerson }} />
          <Refusal act={review} says={{ not_found: t.erasure.unknownPerson }} />
          {view && (
            <Panel
              title={
                view.state === "erased"
                  ? t.erasure.erased
                  : view.state === "ready"
                    ? t.erasure.permanent
                    : t.erasure.active
              }
            >
              <Facts
                rows={[
                  [t.access.subject, view.subject],
                  view.state !== "erased" && [t.erasure.agreementGrants, count(view.agreements)],
                  view.state !== "erased" && [t.erasure.accountGrants, count(view.accounts)],
                  view.erased_at !== null && [t.erasure.at, <Time key="at" at={view.erased_at} />],
                  view.actor !== null && [t.erasure.by, who(view.actor)],
                  view.state === "erased" &&
                    view.operation !== null && [
                      t.erasure.receipt,
                      <Reference key="receipt">{view.operation}</Reference>,
                    ],
                ]}
              />
              {view.state === "active" && (
                <Button className="justify-self-start" onClick={() => only("review", view.subject)}>
                  {t.erasure.review}
                </Button>
              )}
              {view.state === "ready" && (
                <>
                  <Notice tone="critical">{t.erasure.effect}</Notice>
                  <Submit
                    type="button"
                    look="danger"
                    busy={confirm.busy}
                    className="justify-self-start"
                    onClick={() =>
                      view.operation !== null &&
                      void confirm.run({ subject: view.subject, operation: view.operation }, requests.again)
                    }
                  >
                    {t.erasure.confirm}
                  </Submit>
                </>
              )}
              <Refusal
                act={confirm}
                check={{
                  words: t.erasure.check,
                  go: () => confirm.sent && only("status", confirm.sent.subject),
                }}
              />
            </Panel>
          )}
          {view && <Retained />}
        </>
      )}
    </Page>
  );
}
