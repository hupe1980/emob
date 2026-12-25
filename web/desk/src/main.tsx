import { Component, type ReactNode, useEffect } from "react";
import { createRoot } from "react-dom/client";
import { useRead } from "./api/client.ts";
import type { Session } from "./api/schema.ts";
import { AREAS } from "./areas";
import { setZone } from "./format.ts";
import { useAddress } from "./navigation";
import { begin, usePreferences } from "./preferences";
import { Page } from "./Shell";
import { SessionContext } from "./session";
import { Button, ButtonLink, Empty, Shown } from "./ui";
import { Contracts } from "./views/Contracts";
import { Credits } from "./views/Credits";
import { CustomerAccess } from "./views/CustomerAccess";
import { CustomerErasure } from "./views/CustomerErasure";
import { Gallery } from "./views/Gallery";
import { Handovers } from "./views/Handovers";
import { Lookup } from "./views/Lookup";
import { MonthClose } from "./views/MonthClose";
import { Reliability } from "./views/Reliability";
import { Roaming } from "./views/Roaming";
import { SessionEvidence } from "./views/SessionEvidence";
import { Station } from "./views/Station";
import { StationForm } from "./views/StationForm";
import { Stations } from "./views/Stations";
import { Today } from "./views/Today";
import { Withdrawal } from "./views/Withdrawal";
import { t } from "./words.ts";
import "./desk.css";

function Missing() {
  return (
    <Page title={t.states.missing}>
      <Empty title={t.states.missing}>
        <p>{t.states.missingHint}</p>
        <ButtonLink href={AREAS.today.href} strong>
          {t.states.home}
        </ButtonLink>
      </Empty>
    </Page>
  );
}

/** The path of a view, with the one name it may carry. */
const VIEWS: [RegExp, (url: URL, name: string) => ReactNode][] = [
  [/^\/$/, (url) => <Today url={url} />],
  [/^\/stations$/, (url) => <Stations url={url} />],
  [/^\/stations\/new$/, () => <StationForm />],
  [/^\/station\/([^/]+)$/, (_, id) => <Station key={id} identity={id} />],
  [/^\/station\/([^/]+)\/edit$/, (_, id) => <StationForm key={id} identity={id} />],
  [/^\/sessions\/(\d+)$/, (_, at) => <SessionEvidence key={at} position={at} />],
  [/^\/lookup$/, () => <Lookup />],
  [/^\/contracts$/, () => <Contracts />],
  [/^\/contracts\/withdrawal$/, () => <Withdrawal />],
  [/^\/retail-invoices$/, () => <MonthClose />],
  [/^\/line-credits$/, () => <Credits />],
  [/^\/handovers$/, (url) => <Handovers url={url} />],
  [/^\/customer-access$/, () => <CustomerAccess />],
  [/^\/customer-erasure$/, () => <CustomerErasure />],
  [/^\/roaming$/, () => <Roaming />],
  [/^\/reliability$/, (url) => <Reliability url={url} />],
  [/^\/gallery$/, () => <Gallery />],
];

function View({ url }: { url: URL }) {
  for (const [path, view] of VIEWS) {
    const found = path.exec(url.pathname);
    if (!found) continue;
    try {
      return view(url, decodeURIComponent(found[1] ?? ""));
    } catch {
      break;
    }
  }
  return <Missing />;
}

/** A fault in a view leaves the frame standing and says so. */
class Guard extends Component<{ at: string; children: ReactNode }, { broke?: string }> {
  state: { broke?: string } = {};
  static getDerivedStateFromError() {
    return { broke: window.location.pathname };
  }
  componentDidUpdate(before: { at: string }) {
    if (before.at !== this.props.at && this.state.broke) this.setState({ broke: undefined });
  }
  render() {
    if (!this.state.broke) return this.props.children;
    return (
      <Page title={t.states.broken}>
        <Empty title={t.states.broken}>
          <p>{t.states.brokenHint}</p>
          <Button look="strong" onClick={() => window.location.reload()}>
            {t.states.reload}
          </Button>
        </Empty>
      </Page>
    );
  }
}

function Desk() {
  const url = useAddress();
  usePreferences();
  const session = useRead<Session>("/session");
  const zone = session.data?.zone;
  if (zone) setZone(zone);
  useEffect(() => {
    if (!session.data || !window.location.hash) return;
    const id = decodeURIComponent(window.location.hash.slice(1));
    // The view is still reading; the item is there as soon as it has.
    const seek = new MutationObserver(() => {
      const item = document.getElementById(id);
      if (!item) return;
      seek.disconnect();
      item.scrollIntoView({ block: "center" });
      item.focus({ preventScroll: true });
    });
    seek.observe(document.body, { childList: true, subtree: true });
    return () => seek.disconnect();
  }, [session.data]);
  if (!session.data)
    return (
      <main className="mx-auto max-w-(--page-reading) p-4">
        <h1 className="sr-only">{t.brand}</h1>
        <Shown read={session}>{() => null}</Shown>
      </main>
    );
  return (
    <SessionContext value={session.data}>
      <Guard at={url.pathname}>
        <View url={url} />
      </Guard>
    </SessionContext>
  );
}

begin();
const root = document.getElementById("root");
if (root) createRoot(root).render(<Desk />);
