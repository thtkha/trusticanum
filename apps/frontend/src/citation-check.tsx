import { ChevronRight, ListChecks } from "lucide-react";
import { useId, useLayoutEffect, useRef, useState } from "react";
import { explain } from "./client";
import type { CitationItem, CitationReport, evidenceClient } from "./evidence-client";

const retainedKey = /^(?:(?:event|section):[a-fA-F0-9]{64}|(?:record|git):[a-fA-F0-9]{32}|original:[a-fA-F0-9]{64}:[a-fA-F0-9]{64}:[a-fA-F0-9]{64})$/;
const labels: Record<CitationItem["status"], string> = {
  opened: "Opened here",
  unavailable_here: "Unavailable here",
  needs_workspace: "Needs workspace",
  not_pinned: "Not pinned to a version",
  not_a_citation: "Not a retained citation",
};

function matches(report: CitationReport, project: string, key: string, remote: boolean) {
  if (!report || report.action !== "citations" || report.project_id !== project || report.record_key !== key ||
      report.remote !== remote || !Array.isArray(report.items) || report.items.length > 32) return false;
  const validItems = report.items.every((item, index) => {
    if (!item || item.position !== index + 1 || !Object.hasOwn(labels, item.status) ||
        typeof item.more_text !== "boolean" || (item.title != null && typeof item.title !== "string")) return false;
    if (item.status !== "opened" && (item.kind !== null || item.title !== null || item.more_text)) return false;
    if (item.status === "not_pinned" || item.status === "not_a_citation") return item.key === null;
    if (typeof item.key !== "string" || !retainedKey.test(item.key)) return false;
    const original = item.key.startsWith("original:");
    if (!remote && original) return item.status === "needs_workspace";
    if (item.status !== "opened") return item.status === "unavailable_here";
    return original ? item.kind === "original" && !item.more_text : typeof item.kind === "string" && item.kind !== "original";
  });
  if (!validItems) return false;
  const opened = report.items.filter(item => item.status === "opened").length;
  const unavailable = report.items.filter(item => item.status === "unavailable_here").length;
  return report.opened === opened && report.unavailable === unavailable &&
    report.unchecked === report.items.length - opened - unavailable;
}

function resultLabel(item: CitationItem) {
  if (item.status === "opened") {
    if (item.key?.startsWith("original:")) return "Retained checksum proof opened";
    if (item.key?.startsWith("git:")) return "Pinned Git reference opened · may not include an excerpt";
    return item.more_text ? "First page opened · more text available" : "Retained text opened";
  }
  switch (item.status) {
    case "needs_workspace": return "Use the paired workspace to check this original.";
    case "unavailable_here": return "Could not open in this project and source. That does not establish loss.";
    case "not_pinned": return "A current-record pointer is not a fixed citation. Open a specific saved version to cite it.";
    case "not_a_citation": return "Freeform text, URLs, and other non-citations are not followed.";
  }
}

/** Mount for one exact record and source. On navigation a pending check can
 * complete in Rust but must not update a different record's detail pane. */
export function CitationCheck({ api, project, recordKey, remote, onOpen }: {
  api: ReturnType<typeof evidenceClient>; project: string; recordKey: string; remote: boolean;
  onOpen: (key: string, project: string) => void;
}) {
  const live = useRef(false);
  const pending = useRef(false);
  const [busy, setBusy] = useState(false);
  const [report, setReport] = useState<CitationReport>();
  const [error, setError] = useState("");
  const results = useId();
  useLayoutEffect(() => {
    live.current = true;
    return () => { live.current = false; };
  }, []);

  async function check() {
    if (pending.current) return;
    pending.current = true;
    setBusy(true); setError(""); setReport(undefined);
    try {
      const data = await api.checkCitations(project, recordKey);
      if (!live.current) return;
      if (!matches(data, project, recordKey, remote)) throw new Error("The returned check did not match this record and source.");
      setReport(data);
    } catch (e) {
      if (live.current) setError(explain(e));
    } finally {
      if (live.current) setBusy(false);
      pending.current = false;
    }
  }

  return <section className="citation-check" aria-label="Citation check">
    <button className="button button-outline" type="button" aria-controls={results}
      aria-disabled={busy} onClick={() => void check()}>
      <ListChecks aria-hidden="true" /> {error ? "Retry citation check" : report ? "Recheck citations" : "Check citations"}
    </button>
    {busy && <p className="recall-subtle" role="status">Checking direct citations…</p>}
    <div id={results} aria-busy={busy}>
      {error && <p className="recall-subtle" role="alert">{error}</p>}
      {report && <>
        <p className="citation-totals" role="status">{report.items.length
          ? `${report.opened} opened · ${report.unavailable} unavailable here · ${report.unchecked} unchecked`
          : "This record has no references."}</p>
        {report.items.length > 0 && <>
          <p className="recall-subtle">Checks only the first retained text page or an original’s checksum proof in this project.
            It does not assess whether the source supports the record. No original file is downloaded.</p>
          <ol className="citation-check-list">{report.items.map(item => <li key={item.position} data-status={item.status}>
            <p><small>Reference {item.position} · {labels[item.status]}</small></p>
            {item.status === "opened" && item.key != null
              ? <button className="citation-target" type="button" data-evidence-key={item.key}
                onClick={() => { if (item.key != null) onOpen(item.key, project); }}>
                <span>{item.title || item.key}</span><ChevronRight aria-hidden="true" />
              </button>
              : item.key && <code>{item.key}</code>}
            <p className="recall-subtle">{resultLabel(item)}</p>
          </li>)}</ol>
        </>}
      </>}
    </div>
  </section>;
}
