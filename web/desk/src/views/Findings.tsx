import type { Explanation } from "../api/schema.ts";
import { count } from "../format.ts";
import { Disclosure } from "../ui";
import { say, t } from "../words.ts";

/** Why a session was not billed: each finding with its paragraph, what it takes and the way out. */
export function Findings({ why, open = false }: { why: Explanation; open?: boolean }) {
  const omitted = why.omitted_findings + why.omitted_reasons;
  if (!why.findings.length && !why.diagnostics.length && !omitted) return null;
  return (
    <Disclosure summary={t.today.why} open={open}>
      <div className="grid gap-3">
        {why.findings.length > 0 && (
          <ol className="grid gap-3">
            {why.findings.map((finding) => (
              <li key={finding.cite + finding.detail} className="grid gap-0.5">
                <p>
                  <strong className="font-semibold">{say(finding.what)}</strong>{" "}
                  <span className="text-callout text-text-2">{finding.cite}</span>
                </p>
                {finding.detail && <p className="text-text-2">{finding.detail}</p>}
                <p>
                  <span className="text-text-2">{t.today.takes}:</span> {say(finding.takes)}
                </p>
                <p>
                  <span className="text-text-2">{t.today.fix}:</span> {say(finding.fix)}
                </p>
              </li>
            ))}
          </ol>
        )}
        {why.diagnostics.length > 0 && (
          <div>
            <p className="text-text-2">{t.today.diagnostics}</p>
            <ul className="grid gap-1" lang="en">
              {why.diagnostics.map((line) => (
                <li key={line}>{line}</li>
              ))}
            </ul>
          </div>
        )}
        {omitted > 0 && <p className="text-text-2">{t.today.omitted(count(omitted))}</p>}
      </div>
    </Disclosure>
  );
}
