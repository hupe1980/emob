// What emob handed to the account system, and what became of it.
import { useAct, useRead } from "../api/client.ts";
import type { HandoverList, HandoverRow } from "../api/schema.ts";
import { money, month } from "../format.ts";
import { Link, navigate, withParams } from "../navigation";
import { Page } from "../Shell";
import { useSession } from "../session";
import { Button, Empty, Panel, Refusal, Said, Segments, Shown, Status, Time, type Tone } from "../ui";
import { t } from "../words.ts";

const TONE: Record<string, Tone> = { refused: "critical", waiting: "info", due: "info", accepted: "done" };
const STATES = ["refused", "waiting", "due", "accepted", "superseded"] as const;

function Line({ row, resend, busy }: { row: HandoverRow; resend?: () => void; busy: boolean }) {
  return (
    <li className="flex flex-wrap items-start gap-x-4 gap-y-1 border-b border-separator py-3 last:border-0">
      <Status tone={TONE[row.state]}>{t.handovers.states[row.state] ?? row.state}</Status>
      <div className="min-w-0 flex-1">
        <p>
          <strong className="font-semibold">
            {t.handovers.kinds[row.kind] ?? row.kind}
            {row.period && ` ${month(row.period)}`}
          </strong>{" "}
          · {row.account}
        </p>
        {row.reason && <p>{row.reason}</p>}
        <p className="text-callout text-text-2">
          <Time at={row.at} />
          {row.status !== null && `, ${t.handovers.answer(row.status)}`}
          {row.settled !== null && `, ${t.handovers.settled(money(row.settled))}`} · {row.reference}
        </p>
      </div>
      {row.state === "refused" && resend && (
        <Button aria-label={t.handovers.resendLabel(row.reference)} disabled={busy} onClick={resend}>
          {t.handovers.resend}
        </Button>
      )}
    </li>
  );
}

export function Handovers({ url }: { url: URL }) {
  const { write, finance } = useSession();
  const state = url.searchParams.get("state") ?? "";
  const after = url.searchParams.get("after");
  const asked = new URLSearchParams();
  if (state) asked.set("state", state);
  if (after) asked.set("after", after);
  const read = useRead<HandoverList>(finance ? `/handovers?${asked}` : null, 30_000);
  const resend = useAct<{ reference: string }>("/handovers/resend");
  return (
    <Page area="handovers" title={t.handovers.title}>
      {!finance ? (
        <p>{t.handovers.needsFinance}</p>
      ) : (
        <>
          <Segments
            label={t.handovers.filter}
            value={state}
            options={[
              ["", t.handovers.all] as [string, string],
              ...STATES.map((name): [string, string] => [name, t.handovers.states[name] ?? name]),
            ]}
            choose={(next) => navigate(withParams({ state: next, after: null }))}
          />
          <Said>{resend.sent && !resend.busy && !resend.problem && t.handovers.resent}</Said>
          <Refusal act={resend} />
          <Shown read={read}>
            {(list) =>
              list.items.length ? (
                <Panel>
                  <ol>
                    {list.items.map((row) => (
                      <Line
                        key={row.reference}
                        row={row}
                        busy={resend.busy}
                        resend={
                          write ? () => void resend.run({ reference: row.reference }, read.again) : undefined
                        }
                      />
                    ))}
                  </ol>
                  <p className="flex gap-4">
                    {after && (
                      <Link className="tap" href={withParams({ after: null })}>
                        {t.common.newest}
                      </Link>
                    )}
                    {list.next !== null && (
                      <Link className="tap" href={withParams({ after: list.next })}>
                        {t.handovers.older}
                      </Link>
                    )}
                  </p>
                </Panel>
              ) : (
                <Empty title={t.handovers.none}>
                  <p>{t.handovers.noneHint}</p>
                </Empty>
              )
            }
          </Shown>
        </>
      )}
    </Page>
  );
}
