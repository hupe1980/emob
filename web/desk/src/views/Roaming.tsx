import { useAct, useRead } from "../api/client.ts";
import type { Partner, PartnerSession, Published, Roaming as View } from "../api/schema.ts";
import { count, quantity } from "../format.ts";
import { Page } from "../Shell";
import { useSession } from "../session";
import { Button, Facts, Notice, Panel, Partial, Refusal, Said, Shown, Status, Table, Time } from "../ui";
import { t } from "../words.ts";
import { LastTap } from "./Today";

function PartnerPanel({ partner, reopen, busy }: { partner: Partner; reopen?: () => void; busy: boolean }) {
  const { attempt, pushed } = partner;
  return (
    <li className="grid gap-2 border-b border-separator py-3 last:border-0">
      <p className="flex flex-wrap items-center gap-2">
        <strong className="font-semibold">{partner.party}</strong>
        {partner.registered ? (
          <Status tone="done">{t.roaming.registered}</Status>
        ) : partner.open ? (
          <Status tone="info">{t.roaming.openA}</Status>
        ) : (
          <Status tone="critical">{t.roaming.spent}</Status>
        )}
      </p>
      <Facts
        rows={[
          partner.roles.length > 0 && [t.roaming.roles, partner.roles.join(", ")],
          attempt && [
            t.roaming.attempt,
            <>
              <Time at={attempt.at} />, {attempt.failed ?? t.roaming.attemptOk}
            </>,
          ],
          partner.cards_read_at !== null && [
            t.roaming.cards,
            <>
              {count(partner.cards)}, <Time at={partner.cards_read_at} />
            </>,
          ],
          pushed && [
            t.roaming.push,
            <>
              {pushed.failed ? (
                <span className="text-critical">{pushed.failed}</span>
              ) : (
                pushed.ok_at !== null && <Time at={pushed.ok_at} />
              )}
              {pushed.waiting > 0 && ` · ${t.roaming.waiting(count(pushed.waiting))}`}
            </>,
          ],
        ]}
      />
      {!partner.registered && (
        <p className="text-callout text-text-2">{partner.open ? t.roaming.openHint : t.roaming.spentHint}</p>
      )}
      {!partner.registered && !partner.open && reopen && (
        <Button
          className="justify-self-start"
          aria-label={t.roaming.reopenLabel(partner.party)}
          disabled={busy}
          onClick={reopen}
        >
          {t.roaming.reopen}
        </Button>
      )}
    </li>
  );
}

const Unread = () => <Partial>{t.roaming.unread}</Partial>;

function Partners({ partners, again }: { partners: Partner[] | null; again: () => void }) {
  const { write } = useSession();
  const reopen = useAct<{ party: string }>("/roaming/reopen");
  return (
    <Panel title={t.roaming.partners}>
      <Said>{reopen.sent && !reopen.busy && !reopen.problem && t.roaming.reopened}</Said>
      <Refusal act={reopen} />
      {partners === null ? (
        <Unread />
      ) : partners.length === 0 ? (
        <p className="text-text-2">{t.roaming.none}</p>
      ) : (
        <ol>
          {partners.map((partner) => (
            <PartnerPanel
              key={partner.party}
              partner={partner}
              busy={reopen.busy}
              reopen={write ? () => void reopen.run({ party: partner.party }, again) : undefined}
            />
          ))}
        </ol>
      )}
    </Panel>
  );
}

function Directory({ published }: { published: Published | null }) {
  return (
    <Panel title={t.roaming.published}>
      {published ? (
        <>
          <p>
            {t.roaming.counts(count(published.locations), count(published.evses), count(published.tariffs))}
          </p>
          {published.excluded.length > 0 && (
            <>
              <Notice tone="critical">{t.roaming.excluded}</Notice>
              <Facts rows={published.excluded.map((item): [string, string] => [item.what, item.reason])} />
            </>
          )}
        </>
      ) : (
        <Unread />
      )}
    </Panel>
  );
}

function Sessions({ sessions }: { sessions: PartnerSession[] | null }) {
  return (
    <Panel title={t.roaming.sessions}>
      {sessions === null ? (
        <Unread />
      ) : sessions.length === 0 ? (
        <p className="text-text-2">{t.roaming.noSessions}</p>
      ) : (
        <Table
          label={t.roaming.sessions}
          head={[
            t.roaming.session,
            t.roaming.partners,
            t.roaming.status,
            t.roaming.energy,
            t.roaming.card,
            t.reliability.point,
          ]}
        >
          {sessions.map((session) => (
            <tr key={session.owner + session.id}>
              <td>{session.id}</td>
              <td>{session.owner}</td>
              <td>{session.status}</td>
              <td className="whitespace-nowrap">
                {session.kwh === null ? "–" : quantity(session.kwh, "kWh")}
              </td>
              <td>…{session.card}</td>
              <td>{session.evse}</td>
            </tr>
          ))}
        </Table>
      )}
    </Panel>
  );
}

export function Roaming() {
  const read = useRead<View>("/roaming", 30_000);
  return (
    <Page area="roaming" title={t.roaming.title}>
      <Shown read={read} rows={8}>
        {(view) => (
          <>
            <Partners partners={view.partners} again={read.again} />
            <Panel title={t.roaming.collisions} note={t.roaming.collisionHint}>
              {view.collisions === null ? (
                <Unread />
              ) : view.collisions.items.length === 0 ? (
                <p className="text-text-2">{t.roaming.noCollisions}</p>
              ) : (
                <Table
                  label={t.roaming.collisions}
                  head={[t.roaming.card, t.roaming.holders, t.roaming.since, t.today.lastTap]}
                >
                  {view.collisions.items.map((item) => (
                    <tr key={item.card}>
                      <td>…{item.last4}</td>
                      <td>{item.holders.join(", ")}</td>
                      <td>
                        <Time at={item.since} />
                      </td>
                      <td>
                        <LastTap last={item.last} />
                      </td>
                    </tr>
                  ))}
                </Table>
              )}
            </Panel>
            <Directory published={view.published} />
            <Sessions sessions={view.sessions} />
          </>
        )}
      </Shown>
    </Page>
  );
}
