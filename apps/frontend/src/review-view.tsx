import { CalendarRange, ChevronRight } from "lucide-react";
import { useId, useLayoutEffect, useRef, useState } from "react";
import { explain } from "./client";
import type { evidenceClient, ReviewItem, ReviewPage, ReviewRange } from "./evidence-client";
import "./review.css";

type Preset = "previous" | "current" | "custom";
type Horizon = "then" | "now" | "custom";
type Inspect = (key: string, project: string, button: HTMLButtonElement) => void;
type Request = { range: ReviewRange; previous?: ReviewPage };

const DAY = 86_400_000;
const ISO_DAY = /^\d{4}-\d{2}-\d{2}$/;
const UTC_CLOCK = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(?::\d{2})?$/;
const projectId = /^[a-z0-9._:-]{1,128}$/i;
const citationKey = /^(?:(?:event|section):[a-f0-9]{64}|(?:record|git):[a-f0-9]{32}|original:[a-f0-9]{64}:[a-f0-9]{64}:[a-f0-9]{64})$/i;
const dayLabels = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeZone: "UTC" });
const timeLabels = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "medium", timeZone: "UTC" });
const isoDay = (ms: number) => new Date(ms).toISOString().slice(0, 10);
const clockTime = (ms: number) => Number.isSafeInteger(ms) && ms >= 0 && Number.isFinite(new Date(ms).getTime());
const activityLabels: Record<ReviewItem["kind"], string> = {
  document: "File version changed", decision: "Decision", iteration: "Iteration", failure: "Measured failure", passed: "Measured pass",
  reported: "Reported result", interruption: "Interruption", tool_error: "Tool-reported error",
  prompt: "Prompt", reply: "Assistant reply", patch: "Patch", tool: "Tool activity", command: "Command",
};
const sources: Record<string, string> = {
  codex: "Codex", claude: "Claude Code", codex_transcript: "Codex · imported",
  claude_transcript: "Claude Code · imported", run: "Command wrapper", record: "Submitted result",
  record_version: "Saved version", library_publication: "Published document",
};
const totalFields = ["projects", "events", "failures", "passed", "decisions", "changes", "follow_ups",
  "late", "unknown_arrivals", "skipped_lookups"] as const;

function dayStart(day: string): number | undefined {
  if (!ISO_DAY.test(day)) return;
  const ms = Date.parse(day + "T00:00:00Z");
  if (clockTime(ms) && isoDay(ms) === day) return ms;
}

function week(preset: Exclude<Preset, "custom">, now: number) {
  const today = dayStart(isoDay(now))!;
  const monday = today - ((new Date(today).getUTCDay() + 6) % 7) * DAY;
  return preset === "previous"
    ? { from: isoDay(monday - 7 * DAY), through: isoDay(monday - DAY) }
    : { from: isoDay(monday), through: isoDay(today) };
}

function evaluateRange(from: string, through: string, horizon: Horizon, cutoff: string, now: number):
  { range: ReviewRange; error?: never } | { error: string; range?: never } {
  const since = dayStart(from);
  const last = dayStart(through);
  if (since === undefined || last === undefined || last > now || since > last) {
    return { error: "Choose an ordered date range ending today or earlier (UTC)." };
  }
  const until = Math.min(now, last + DAY);
  let knownBefore: number | null = null;
  if (horizon === "then") knownBefore = until;
  if (horizon === "custom") {
    knownBefore = Date.parse(cutoff + "Z");
    if (!UTC_CLOCK.test(cutoff) || dayStart(cutoff.slice(0, 10)) === undefined || !clockTime(knownBefore)) {
      return { error: "Enter a valid knowledge cutoff in UTC." };
    }
  }
  if (knownBefore !== null && (knownBefore < until || knownBefore > now)) {
    return { error: "The cutoff must be at or after the end of the range and no later than now." };
  }
  return { range: { since_ms: since, until_ms: until, known_before_ms: knownBefore } };
}

/** Match the server reply to the authorized scope and exact edition of the report.
 * A continuation is not another independently generated review. */
function matches(page: ReviewPage, request: Request, project: string | null, remote: boolean, pages: ReviewPage[]) {
  const { range, previous } = request;
  const end = page.offset + page.items.length;
  const expectedOffset = previous ? previous.offset + previous.items.length : 0;
  const seen = new Set(pages.flatMap(p => p.items.map(item => `${item.project_id}/${item.key}`)));
  if (page.action !== "review" || page.project_id !== project || page.remote !== remote ||
    page.since_ms !== range.since_ms || page.until_ms !== range.until_ms || page.known_before_ms !== range.known_before_ms ||
    !/^[a-f0-9]{64}$/i.test(page.report_id) || page.offset !== expectedOffset || !Number.isSafeInteger(page.total_items) ||
    page.total_items < end || totalFields.some(key => !Number.isSafeInteger(page.totals[key]) || page.totals[key] < 0) ||
    (previous && (page.report_id !== previous.report_id || page.total_items !== previous.total_items ||
      totalFields.some(key => page.totals[key] !== previous.totals[key]))) ||
    (page.next_cursor === null ? end !== page.total_items :
      !page.next_cursor || page.items.length === 0 || end >= page.total_items ||
      pages.some(p => p.next_cursor === page.next_cursor))) return false;
  return page.items.every(item => {
    if (!projectId.test(item.project_id) || (project !== null && item.project_id !== project) ||
      !citationKey.test(item.key) || seen.has(`${item.project_id}/${item.key}`) || !clockTime(item.at_ms) ||
      (item.seen_ms !== null && !clockTime(item.seen_ms)) ||
      (item.late_by_order !== undefined && typeof item.late_by_order !== "boolean") ||
      (item.late_by_order && (!item.late || !item.key.startsWith("event:") ||
        item.seen_ms === null || item.seen_ms >= range.until_ms || range.known_before_ms === range.until_ms))) return false;
    seen.add(`${item.project_id}/${item.key}`);
    return true;
  });
}

function ReviewCitation({ item, citation, selected, title, onInspect }: {
  item: ReviewItem; citation: string; title: string; selected?: string; onInspect: Inspect;
}) {
  return <button type="button" className="review-citation" data-evidence-key={citation}
    aria-pressed={selected === citation}
    onClick={event => onInspect(citation, item.project_id, event.currentTarget)}>
    <span>{title}</span><ChevronRight aria-hidden="true" />
  </button>;
}

function Time({ ms }: { ms: number }) {
  return <time dateTime={new Date(ms).toISOString()}>{timeLabels.format(ms)} UTC</time>;
}

function Row({ item, selected, label, onInspect }: {
  item: ReviewItem; selected?: string; label?: string; onInspect: Inspect;
}) {
  const record = item.kind === "decision" || item.kind === "iteration";
  const kind = activityLabels[item.kind] ?? item.kind;
  const title = item.status ? `${item.status[0].toUpperCase()}${item.status.slice(1)} ${kind.toLowerCase()}` : kind;
  const tone = item.kind === "failure" ? "failure" : item.kind === "passed" || (record && item.active && item.status === "accepted") ? "pass" : "neutral";
  const links = new Map<string, string>();
  const addLink = (key: string | null, relation: string) => {
    if (key && key !== item.key && citationKey.test(key) && !links.has(key)) links.set(key, relation);
  };
  addLink(item.previous_key, "Earlier saved version");
  addLink(item.replaces_key, item.status === "proposed" ? "Proposes replacing" : "Predecessor decision");
  for (const link of item.links) addLink(link.key, link.relation || "Related evidence");
  return <li className="review-entry">
    <div className="review-entry-meta">
      <span className="review-chip" data-tone={tone}>{title}</span>
      {item.late && <span className="review-chip review-late">Available after range</span>}
      {item.kind === "decision" && item.status === "accepted" && (item.active
        ? <span className="review-entry-state">Active at this cutoff</span>
        : <span className="review-entry-state">Not active at this cutoff</span>)}
      {label && <strong title={item.project_id}>{label}</strong>}
    </div>
    <h4><ReviewCitation item={item} citation={item.key}
      title={item.title || "Open retained evidence"} selected={selected} onInspect={onInspect} /></h4>
    {item.text && <p className="review-excerpt">{item.text}</p>}
    <div className="review-entry-provenance">
      <small>{sources[item.source] ?? item.source}{item.actor && ` · ${item.actor}`}</small>
      <small>{record ? "Version recorded " : item.kind === "document" ? "Publication at " : "Source or observation time "}<Time ms={item.at_ms} /></small>
      {item.seen_ms !== null && (item.late_by_order
        ? <small>Receipt clock <Time ms={item.seen_ms} /> · Clock moved back. Receipt order places this after the range.</small>
        : <small>First seen here <Time ms={item.seen_ms} /></small>)}
    </div>
    {item.open_work.length > 0 && <div className="review-open-work">
      <strong>{item.active ? "Recorded follow-ups" : "Follow-ups in this version"}</strong>
      <ul>{item.open_work.map((work, i) => <li key={i}>{work}</li>)}</ul>
    </div>}
    {item.verification.length > 0 && <details className="review-checks">
      <summary>Reported checks (not measured results)</summary>
      <ul>{item.verification.map((check, i) => <li key={i}>{check}</li>)}</ul>
    </details>}
    {links.size > 0 && <div className="review-links">{[...links].map(([key, relation]) =>
      <ReviewCitation key={key} item={item} citation={key} selected={selected} onInspect={onInspect} title={relation} />)}</div>}
  </li>;
}

function Coverage({ page }: { page: ReviewPage }) {
  const { totals, known_before_ms: cutoff } = page;
  return <div className="review-coverage">
    <p>{page.remote ? "Shared records and synced activity; private drafts and unsent activity are not included."
      : "Local records use their original save dates. They may have arrived on this device later."}</p>
    {page.remote && <p>{totals.compared_publications ? `Compared ${totals.documents_compared} documents present at both boundaries. ${totals.documents_changed} changed; ${totals.document_gaps} could not be compared.` : "There was no pair of library publications to compare."}</p>}
    {totals.unknown_arrivals > 0 && <p data-gap="true">
      {totals.unknown_arrivals} {totals.unknown_arrivals === 1 ? "event has" : "events have"} no recorded first-seen time here.
      {cutoff !== null ? " Excluded from this dated view." : " Included without claiming when they became available."}
    </p>}
    {totals.late > 0 && <p>{totals.late} evidence {totals.late === 1 ? "item became" : "items became"} available after the range.</p>}
    <details>
      <summary>What these counts mean</summary>
      <p>Counts describe retained evidence, not everything that happened. A passing run on its own does not prove a fix.
        Earlier decisions and later corrections remain distinct versions. Links in an opened source reflect current access, not necessarily what was visible then.</p>
      <p>{totals.events} events · {totals.changes} saved changes · {totals.projects} projects
        {totals.skipped_lookups > 0 && ` · ${totals.skipped_lookups} prior lookups omitted`}</p>
      <p>Report ID <code>{page.report_id}</code></p>
    </details>
  </div>;
}

/** The browser mounts this only after a project or All projects is chosen.
 * A source/scope change remounts it; it never sends the old query to a new source. */
export default function ReviewView({ api, project, remote, label, selected, onInspect, onReset }: {
  api: ReturnType<typeof evidenceClient>; project: string | null; remote: boolean;
  label: (id: string) => string; selected?: string; onInspect: Inspect; onReset: () => void;
}) {
  const [preset, setPreset] = useState<Preset>("previous");
  const [days, setDays] = useState(() => week("previous", Date.now()));
  const [horizon, setHorizon] = useState<Horizon>("then");
  const [cutoff, setCutoff] = useState("");
  const [pages, setPages] = useState<ReviewPage[]>([]);
  const [request, setRequest] = useState<Request>();
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const generation = useRef(0);
  const formId = useId();
  const feedback = formId + "-feedback";
  const heading = useRef<HTMLHeadingElement>(null);
  const formButton = useRef<HTMLButtonElement>(null);
  const moreButton = useRef<HTMLButtonElement>(null);
  const first = pages[0];
  const last = pages.at(-1);
  const shown = pages.flatMap(page => page.items);
  const now = Date.now();
  const { range, error: validation } = evaluateRange(days.from, days.through, horizon, cutoff, now);
  useLayoutEffect(() => {
    if (!request) return;
    const identity = ++generation.current;
    const loaded = pages;
    setBusy(true);
    setError("");
    api.review(project, request.range, request.previous?.next_cursor ?? null).then(page => {
      if (identity !== generation.current) return;
      if (!matches(page, request, project, remote, request.previous ? loaded : [])) {
        throw new Error("The returned review did not match this scope, cutoff or report page. Build a fresh review.");
      }
      setPages([...(request.previous ? loaded : []), page]);
      requestAnimationFrame(() => {
        if (identity === generation.current &&
          (document.activeElement === formButton.current || document.activeElement === moreButton.current ||
            document.activeElement === document.body)) heading.current?.focus({ preventScroll: true });
      });
    }).catch(err => {
      if (identity === generation.current) setError(explain(err));
    }).finally(() => {
      if (identity === generation.current) setBusy(false);
    });
    return () => { generation.current++; };
  }, [api, project, remote, request]);

  function reset() {
    generation.current++;
    setBusy(false);
    setError("");
    setPages([]);
    setRequest(undefined);
    onReset();
  }
  function start() {
    if (!range || busy) return;
    reset();
    const fresh = evaluateRange(days.from, days.through, horizon, cutoff, Date.now()).range;
    if (fresh) setRequest({ range: fresh });
  }
  function choosePreset(value: Preset) {
    reset();
    setPreset(value);
    if (value !== "custom") {
      setDays(week(value, Date.now()));
      setHorizon(value === "current" ? "now" : "then");
    }
  }

  return <div className="review-workbench" role="region" aria-label="Dated review">
    <form className="review-form" aria-label="Review dates and cutoff" aria-describedby={formId} onSubmit={event => {
      event.preventDefault();
      start();
    }}>
      <div className="review-intro">
        <h3><CalendarRange aria-hidden="true" /> Review a period</h3>
        <p id={formId}>Choose a UTC range and how much later evidence to include. Building a review does not change the original records.</p>
      </div>
      <div className="review-scope">
        <span>{remote ? "Published workspace" : "This device"}</span>
        <span>{project === null ? "All projects" : label(project)}</span>
      </div>
      <div className="review-controls">
        <label><span>Period</span><select value={preset} onChange={event => choosePreset(event.target.value as Preset)}>
          <option value="previous">Previous full week</option>
          <option value="current">This week so far</option>
          <option value="custom">Custom dates</option>
        </select></label>
        <label><span>Evidence cutoff</span><select value={horizon} onChange={event => {
          reset();
          setHorizon(event.target.value as Horizon);
        }}>
          <option value="then">As known then</option>
          <option value="now">Include later evidence</option>
          <option value="custom">Choose cutoff</option>
        </select></label>
        {preset === "custom" && <>
          <label><span>From (UTC)</span><input type="date" min="1970-01-01" max={isoDay(now)} value={days.from}
            aria-describedby={validation ? feedback : undefined} onChange={event => {
              reset(); setDays({ ...days, from: event.target.value });
            }} /></label>
          <label><span>Through (UTC)</span><input type="date" min="1970-01-01" max={isoDay(now)} value={days.through}
            aria-describedby={validation ? feedback : undefined} onChange={event => {
              reset(); setDays({ ...days, through: event.target.value });
            }} /></label>
        </>}
        {horizon === "custom" && <label className="review-cutoff"><span>Known before (UTC)</span>
          <input type="datetime-local" step="1" value={cutoff}
            aria-describedby={validation ? feedback : undefined} onChange={event => { reset(); setCutoff(event.target.value); }} />
        </label>}
      </div>
      <div className="review-form-footer">
        <p className="recall-subtle">{range ? <>
          {dayLabels.format(range.since_ms)} – {dayLabels.format(range.until_ms - 1)} UTC
          {range.known_before_ms !== null ? <> · Available before <Time ms={range.known_before_ms} /></> : " · Includes later evidence"}
        </> : <span id={feedback} role="status">{validation}</span>}</p>
        <button ref={formButton} type="submit" className="button button-primary" disabled={!range}
          aria-disabled={busy}>{first ? "Build fresh review" : "Build review"}</button>
      </div>
    </form>
    {busy && <p role="status" className="recall-subtle">{last ? "Loading more evidence…" : "Building review from retained evidence…"}</p>}
    {error && <div className="review-error">
      <p role="alert">{error}</p>
      {remote && <p className="recall-subtle">If this workspace has an older receiver, use Timeline until the receiver supports dated reviews.</p>}
      <button className="button button-outline" disabled={busy || !request} type="button"
        onClick={() => { if (request) setRequest({ ...request }); }}>Retry {request?.previous ? "page" : "review"}</button>
    </div>}
    {first && <section className="review-result" aria-label="Review summary">
      <h3 tabIndex={-1} ref={heading}>{first.known_before_ms !== null ? (remote ? "What could be seen then" : "Saved history at the cutoff") : "Review with later evidence"}</h3>
      <dl className="review-totals">
        <div><dt>Active decisions</dt><dd>{first.totals.decisions}</dd></div>
        <div><dt>Follow-ups</dt><dd>{first.totals.follow_ups}</dd></div>
        <div><dt>Measured failures</dt><dd>{first.totals.failures}</dd></div>
        <div><dt>Measured passes</dt><dd>{first.totals.passed}</dd></div>
      </dl>
      <Coverage page={first} />
      {shown.length === 0 ? <p className="review-empty">No retained entries match this range and cutoff. This does not establish that no work happened.</p> : <>
        <div className="review-list-head">
          <h3>Cited evidence</h3>
          <small role="status">{shown.length} of {first.total_items} entries shown</small>
        </div>
        <ol className="review-list">{shown.map(item => <Row key={`${item.project_id}/${item.key}`} item={item} selected={selected}
          label={project === null ? label(item.project_id) : undefined} onInspect={onInspect} />)}</ol>
      </>}
      {last?.next_cursor && <button className="button button-outline" type="button" ref={moreButton} aria-disabled={busy}
        onClick={() => {
          if (!busy && first) setRequest({ range: { since_ms: first.since_ms, until_ms: first.until_ms, known_before_ms: first.known_before_ms }, previous: last });
        }}>Load more evidence <ChevronRight aria-hidden="true" /></button>}
    </section>}
  </div>;
}
