import { ArrowUpRight, ChevronDown, ChevronRight, Clock3 } from "lucide-react";
import { useEffect, useId, useState } from "react";
import type { Project } from "./client";
import { evidenceClient, type TimelineEntry, type TimelineFilters } from "./evidence-client";
import "./project-console.css";

const storage = "trusticanum.project-console.expanded";
const local = evidenceClient(null);
const recent: TimelineFilters = {
  since_ms: null, until_ms: null, source: null, device_id: null, session_id: null, query: null, oldest_first: false,
};
const limits = 3;
const shortTime = new Intl.DateTimeFormat(undefined, { timeStyle: "medium", hourCycle: "h23" });
const shortDate = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric" });
const fullTime = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "medium" });

type Row = { key: string; at: number; timeBasis: string; label: string; outcome?: string; tone?: "success" | "warning" };
type Result = { projectId: string; rows: Row[] } | { projectId: string; unavailable: true };

function summarize(entry: TimelineEntry): Row {
  const { key, kind, source, location, timestamp_ms: at, time_basis } = entry;
  const timeBasis = time_basis === "recorded" ? "Version saved" : time_basis === "occurred" ? "Source time" : "Observed";
  const first = location.split(" · ", 1)[0];
  if (source === "record_version" && (kind === "decision" || kind === "iteration")) {
    // A user-assigned notebook title is metadata, unlike a captured title
    // (which might be the first line of a prompt or the full command line).
    return {
      key, at, timeBasis,
      label: `${kind === "decision" ? "Decision" : "Iteration"} · ${entry.title}`,
      outcome: first === "accepted" ? "Accepted" : first === "proposed" ? "Proposed" : undefined,
    };
  }
  const labels = {
    command: "Command", prompt: "Prompt", reply: "Assistant reply", patch: "Patch",
    tool: "Tool call", interruption: "Interruption",
  };
  const label = Object.hasOwn(labels, kind) ? labels[kind as keyof typeof labels] : "Recorded activity";
  if (kind === "command" && (source === "run" || source === "record")) {
    if (/^exit -?\d{1,10}$/.test(first)) {
      return { key, at, timeBasis, label, outcome: "Exit " + first.slice(5), tone: first === "exit 0" ? "success" : "warning" };
    }
    if (/^signal \d{1,3}$/.test(first)) return { key, at, timeBasis, label, outcome: "Signal " + first.slice(7), tone: "warning" };
    if (first.startsWith("launch error:")) return { key, at, timeBasis, label, outcome: "Launch error", tone: "warning" };
  }
  if (first === "tool reported an error") return { key, at, timeBasis, label, outcome: "Reported error", tone: "warning" };
  return { key, at, timeBasis, label };
}

function readExpanded() {
  try { return localStorage.getItem(storage) !== "false"; }
  catch { return true; }
}

export function ProjectConsole({ project, onOpen }: { project: Project; onOpen: (key?: string) => void }) {
  const [expanded, setExpanded] = useState(readExpanded);
  const [result, setResult] = useState<Result>();
  const bodyId = useId();
  const headingId = useId();
  const projectId = project.id;
  const current = result?.projectId === projectId ? result : undefined;

  useEffect(() => {
    if (!expanded || !projectId) return;
    let active = true;
    let generation = 0;
    function refresh() {
      const request = ++generation;
      void local.timeline(projectId, recent, null, limits).then(page => {
        if (!active || generation !== request) return;
        if (page.action !== "timeline" || page.items.length > limits ||
          page.items.some(item => item.project_id !== projectId || !/^(?:event:[a-f0-9]{64}|record:[a-f0-9]{32})$/i.test(item.key))) {
          throw new Error("Timeline did not match the project");
        }
        setResult({ projectId, rows: page.items.map(summarize) });
      }).catch(() => {
        if (active && generation === request) setResult({ projectId, unavailable: true });
      });
    }
    refresh();
    window.addEventListener("focus", refresh);
    return () => { active = false; window.removeEventListener("focus", refresh); };
  }, [expanded, projectId]);

  function toggle() {
    if (!expanded) setResult(undefined);
    setExpanded(!expanded);
    try { localStorage.setItem(storage, String(!expanded)); }
    catch { /* Still usable without persistent preferences. */ }
  }

  return <section className="project-console" aria-labelledby={headingId}>
    <header className="project-console-bar">
      <button type="button" className="project-console-toggle" aria-expanded={expanded} aria-controls={bodyId} onClick={toggle}>
        {expanded ? <ChevronDown aria-hidden /> : <ChevronRight aria-hidden />}
        <span id={headingId}>Recent evidence · {project.title}</span>
      </button>
      {expanded && (!current || "unavailable" in current || !current.rows.length) && <span className="project-console-status" role="status">
        {!current ? "Loading…" : "unavailable" in current ? "Unavailable on this device" : "No retained activity"}
      </span>}
      <button type="button" className="project-console-open" aria-haspopup="dialog" aria-label="Open project timeline" onClick={() => onOpen()}>
        <span>Open project timeline</span><ArrowUpRight aria-hidden />
      </button>
    </header>
    <div className="project-console-entries" id={bodyId} hidden={!expanded || !current || "unavailable" in current || !current.rows.length}>
      {current && "rows" in current && <ol>{current.rows.map(row => {
        const date = new Date(row.at);
        const valid = Number.isFinite(date.getTime());
        const today = new Date().toDateString() === date.toDateString();
        return <li key={row.key}>
          <button type="button" className="project-console-entry" aria-haspopup="dialog" onClick={() => onOpen(row.key)}>
            <Clock3 aria-hidden />
            {valid ? <time dateTime={date.toISOString()} title={`${row.timeBasis}: ${fullTime.format(date)}`}
              aria-label={`${row.timeBasis}: ${fullTime.format(date)}`}>
              {today ? shortTime.format(date) : shortDate.format(date)}
            </time> : <span>Unknown time</span>}
            <span className="project-console-label">{row.label}</span>
            {row.outcome && <span className="project-console-outcome" data-tone={row.tone}>{row.outcome}</span>}
          </button>
        </li>;
      })}</ol>}
    </div>
  </section>;
}
