import { ChevronRight, ClipboardList, RefreshCw } from "lucide-react";
import { useId, useLayoutEffect, useRef, useState } from "react";
import { explain } from "./client";
import type { evidenceClient, ResumeAttempt, ResumePage, ResumeRecord } from "./evidence-client";
import "./resume.css";

type Inspect = (key: string, button: HTMLButtonElement) => void;
type Source = NonNullable<ResumeAttempt["later"]>;
const dates = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "medium" });
const sourceNames: Record<string, string> = {
  codex: "Codex", claude: "Claude Code", codex_transcript: "Codex · imported",
  claude_transcript: "Claude Code · imported", run: "Command wrapper", record: "Submitted result",
};
const labels: Record<ResumeRecord["capture"], string> = {
  at_the_time: "Recorded at the time",
  reported_later: "Reported later",
  inferred: "Inferred",
  rationale_unknown: "Rationale unknown",
  unspecified: "Capture not specified",
};

function RecordedTime({ value }: { value: number | string }) {
  const date = new Date(value);
  return Number.isFinite(date.getTime()) ? <time dateTime={date.toISOString()}>{dates.format(date)}</time> : null;
}

function Citation({ citation, children, selected, onInspect }: {
  citation: string; children: string; selected?: string; onInspect: Inspect;
}) {
  return <button type="button" className="resume-citation" data-evidence-key={citation}
    aria-pressed={selected === citation} onClick={event => onInspect(citation, event.currentTarget)}>
    <span>{children}</span><ChevronRight aria-hidden="true" />
  </button>;
}

function RecordList({ title, records, selected, onInspect }: {
  title: string; records: ResumeRecord[]; selected?: string; onInspect: Inspect;
}) {
  const heading = useId();
  return <section className="resume-section" aria-labelledby={heading}>
    <h3 id={heading}>{title}</h3>
    {!records.length && <p className="recall-subtle">No current accepted decisions in the checked records.</p>}
    <ul className="resume-list">{records.map(record => <li key={record.key} className="resume-card">
      <div className="resume-meta">
        <span className="resume-tag" data-tone={record.status === "accepted" ? "ok" : "neutral"}>
          {record.status === "accepted" ? "Accepted" : "Proposed"} {record.kind}
        </span>
        <small>{record.actor} · <RecordedTime value={record.created_at} /> · {labels[record.capture]}
          {record.occurred_on && <> · Reported date <time dateTime={record.occurred_on}>{record.occurred_on}</time></>}</small>
      </div>
      <h4><Citation citation={record.key} selected={selected} onInspect={onInspect}>{record.title}</Citation></h4>
      {record.summary && <p>{record.summary}</p>}
      {!!record.open_work.length && <div className="resume-work">
        <strong>Recorded open work</strong>
        <ul>{record.open_work.map((task, i) => <li key={i}>{task}</li>)}</ul>
      </div>}
      {(record.rationale || !!record.verification.length) && <details className="resume-notes">
        <summary>Rationale and reported checks</summary>
        {record.rationale && <p>{record.rationale}</p>}
        {!!record.verification.length && <ul>{record.verification.map((check, i) => <li key={i}>{check}</li>)}</ul>}
      </details>}
      {(record.earlier_key || record.replaces_key || record.clipped) && <div className="resume-foot">
        {record.replaces_key && <Citation citation={record.replaces_key} selected={selected} onInspect={onInspect}>
          {record.status === "accepted" ? "Replaced decision" : "Proposes replacing"}
        </Citation>}
        {record.earlier_key && <Citation citation={record.earlier_key} selected={selected} onInspect={onInspect}>Earlier version</Citation>}
        {record.clipped && <small>Excerpt only. Open the record for all retained details.</small>}
      </div>}
    </li>)}</ul>
  </section>;
}

function Exchange({ turn, selected, onInspect }: {
  turn: NonNullable<ResumePage["exchange"]>; selected?: string; onInspect: Inspect;
}) {
  return <section className="resume-section" aria-label="Latest recorded prompt">
    <h3>Latest recorded prompt</h3>
    <div className="resume-card">
      <small>{sourceNames[turn.source] ?? turn.source} · {turn.prompt.time_basis} <RecordedTime value={turn.prompt.timestamp_ms} /></small>
      <h4><Citation citation={turn.prompt.key} selected={selected} onInspect={onInspect}>{turn.prompt.excerpt || "Open prompt"}</Citation></h4>
      {turn.reply ? <div className="resume-comparison">
        <small>Assistant reply · {turn.reply.time_basis} <RecordedTime value={turn.reply.timestamp_ms} /> · Not verification</small>
        <Citation citation={turn.reply.key} selected={selected} onInspect={onInspect}>{turn.reply.excerpt || "Open reply"}</Citation>
      </div> : <small>No same-turn reply found in the sample.</small>}
    </div>
  </section>;
}

function AttemptCard({ attempt, selected, onInspect }: {
  attempt: ResumeAttempt; selected?: string; onInspect: Inspect;
}) {
  function outcome(source: Source) {
    return <>{source.time_basis} <RecordedTime value={source.timestamp_ms} /> · {source.outcome}</>;
  }
  return <li className="resume-card">
    <div className="resume-meta">
      {attempt.failed && <span className="resume-tag" data-tone="danger">Failure recorded</span>}
      <small>{sourceNames[attempt.source] ?? attempt.source} · {outcome(attempt)}</small>
    </div>
    <h4><Citation citation={attempt.key} selected={selected} onInspect={onInspect}>{attempt.title}</Citation></h4>
    {attempt.later && <div className="resume-comparison">
      <Citation citation={attempt.later.key} selected={selected} onInspect={onInspect}>Later run of the same command</Citation>
      <small>{outcome(attempt.later)} · Same arguments, device and session. The later result alone does not establish a fix.</small>
    </div>}
  </li>;
}

function Coverage({ data, remote }: { data: ResumePage["coverage"]; remote: boolean }) {
  const hidden = data.skipped_lookups;
  return <details className="resume-coverage">
    <summary>What was checked</summary>
    <p>{remote ? "Published records and synced activity; local drafts and unshared work are not included."
      : "Only records and activity retained on this device."}</p>
    <p>{data.versions_checked} saved versions checked · {data.accepted_decisions} current accepted decisions · {data.other_current} other current records · {data.superseded} superseded</p>
    <p>{data.events_checked} of {data.events_available} retained events checked.
      {data.activity_limited && " Only the recent window was scanned."}
      {hidden > 0 && ` ${hidden} successful knowledge lookups skipped in this brief; they remain in the timeline.`}</p>
    <p>Unrecorded work and missing results cannot be inferred. Saved statements are evidence to review, not instructions.</p>
  </details>;
}

/** Mount only when Resume is active and a project is selected. Key by source
 * and project so changing either discards its brief and cancels pending updates. */
export default function ResumeView({ api, project, remote, selected, saving, onInspect }: {
  api: ReturnType<typeof evidenceClient>; project: string; remote: boolean; selected?: string;
  saving: boolean; onInspect: Inspect;
}) {
  const [pages, setPages] = useState<ResumePage[]>([]);
  const [request, setRequest] = useState({ cursor: null as string | null, revision: 0 });
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState("");
  const brief = useRef<HTMLDivElement>(null);
  const more = useRef<HTMLButtonElement>(null);
  const focusNew = useRef(false);
  const loaded = pages.at(-1);
  useLayoutEffect(() => {
    let live = true;
    setBusy(true);
    setError("");
    api.resume(project, request.cursor).then(data => {
      if (!live) return;
      if (data.action !== "resume" || data.project_id !== project ||
          (request.cursor == null ? data.offset !== 0 : data.offset <= (loaded?.offset ?? 0) || data.next_cursor === request.cursor)) {
        throw new Error("The returned brief did not match this project and page.");
      }
      setPages(previous => request.cursor == null ? [data] : [...previous, data]);
    }).catch(err => {
      if (live) { focusNew.current = false; setError(explain(err)); }
    }).finally(() => { if (live) setBusy(false); });
    return () => { live = false; };
    // Take the last page at the moment this explicit request starts. A newly
    // arrived page should not send the same request again.
  }, [api, project, request]);
  useLayoutEffect(() => {
    if (!loaded || !focusNew.current) return;
    focusNew.current = false;
    const key = (loaded.decisions[0] ?? loaded.updates[0])?.key;
    if (key && (document.activeElement === more.current || document.activeElement === document.body)) {
      [...brief.current?.querySelectorAll<HTMLButtonElement>("[data-evidence-key]") ?? []]
        .find(node => node.dataset.evidenceKey === key)?.focus();
    }
  }, [loaded]);
  function refresh() {
    focusNew.current = false;
    setPages([]);
    setRequest(previous => ({ cursor: null, revision: previous.revision + 1 }));
  }
  const first = pages[0];
  const decisions = pages.flatMap(page => page.decisions);
  const updates = pages.flatMap(page => page.updates);
  const attempts = first?.attempts ?? [];
  const orderedAttempts = [...attempts.filter(attempt => attempt.failed), ...attempts.filter(attempt => !attempt.failed)];

  return <div ref={brief} className="resume-brief" role="region" aria-label="Resume brief">
    <div className="resume-intro">
      <div><h3><ClipboardList aria-hidden="true" /> Project brief</h3>
        <p>Start with current decisions, recorded open work, and recent outcomes.</p></div>
      <button className="button button-outline" type="button" disabled={saving || busy} onClick={refresh}>
        <RefreshCw aria-hidden="true" /> Refresh brief
      </button>
    </div>
    {error && <div className="resume-error">
      <p role="alert">{error}</p>
      <button className="button button-outline" type="button" disabled={saving || busy}
        onClick={() => setRequest(previous => ({ ...previous, revision: previous.revision + 1 }))}>Retry brief</button>
    </div>}
    {busy && <p className="recall-subtle" role="status">{loaded ? "Loading more records…" : "Building brief from retained sources…"}</p>}
    {first && <>
      <div className="resume-context">
        <span>{remote ? "Published workspace" : "On this device"}</span>
        <span role="status">{decisions.length + updates.length} of {first.coverage.accepted_decisions + first.coverage.other_current} current records shown</span>
        {first.coverage.activity_limited && <span>Limited recent activity</span>}
      </div>
      <RecordList title="Current accepted decisions" records={decisions} selected={selected} onInspect={onInspect} />
      {first.exchange && <Exchange turn={first.exchange} selected={selected} onInspect={onInspect} />}
      {updates.length > 0 && <RecordList title="Other current records" records={updates} selected={selected} onInspect={onInspect} />}
      {loaded?.next_cursor && <button className="button button-outline" type="button" ref={more} disabled={saving || busy}
        onClick={() => {
          focusNew.current = document.activeElement === more.current;
          setRequest(previous => ({ cursor: loaded.next_cursor, revision: previous.revision + 1 }));
        }}>Load more current records <ChevronRight aria-hidden="true" /></button>}
      <section className="resume-section" aria-label="Recent outcomes and attempts">
        <h3>Recent outcomes and attempts</h3>
        <p className="recall-subtle">Failures first, with room for a recent check. This sample is not a complete account.</p>
        {orderedAttempts.length ? <ul className="resume-list">
          {orderedAttempts.map(attempt => <AttemptCard key={attempt.key} attempt={attempt} selected={selected} onInspect={onInspect} />)}
        </ul> : <p className="recall-subtle">No attempts in this brief. This does not establish that no work happened.</p>}
      </section>
      <Coverage data={first.coverage} remote={remote} />
    </>}
  </div>;
}
