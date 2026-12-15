import { invoke } from "@tauri-apps/api/core";
import { AlertTriangle, ChevronRight, ClipboardCheck, X } from "lucide-react";
import { useEffect, useId, useRef, useState } from "react";
import { explain, type ProjectRecord } from "./client";
import { RecordFields } from "./retained-text";
import "./project-handoff.css";

export type HandoffDestination = { server: string; workspace: string; origin: string; canPublish: boolean };
type DifferenceState = "local_only" | "local_ahead" | "workspace_only" | "workspace_ahead" | "diverged";

type HandoffReport = {
  project_id: string;
  workspace_id: string;
  checked_at_ms: number;
  published_at_ms: number | null;
  workspace_project: boolean;
  receive_only: boolean;
  activity: {
    pending: number;
    local_only: number;
    confirmed: number;
    workspace_events: number;
    receipts_ahead: boolean;
  };
  records: Record<DifferenceState, number> & {
    local: number;
    workspace: number;
    matching: number;
    differences: Array<{
      record_id: string;
      kind: "decision" | "iteration";
      title: string;
      local_key: string | null;
      workspace_key: string | null;
      local_sha256: string | null;
      workspace_sha256: string | null;
      state: DifferenceState;
    }>;
    next_offset: number | null;
  };
  backup: {
    publication: "unpublished" | "none" | "behind" | "covered";
    activity: "no_receipts" | "none" | "behind" | "covered";
    last_attempt_failed: boolean;
  };
};

type Page = { offsets: number[]; revision: string };
type Check = (Page & (
  { state: "loading" } |
  { state: "ready"; report: HandoffReport } |
  { state: "error"; message: string }
));

const versions: Record<DifferenceState, string> = {
  local_only: "Only on this device",
  local_ahead: "Newer version on this device",
  workspace_only: "Only in the workspace",
  workspace_ahead: "Newer version in the workspace",
  diverged: "Different versions — review both",
};

const publicationBackup: Record<HandoffReport["backup"]["publication"], string> = {
  unpublished: "There is no published library to back up.",
  none: "The workspace reports no verified backup of its publication.",
  behind: "The reported backup range ends before the latest publication.",
  covered: "The latest publication falls within the reported backup range.",
};

const activityBackup: Record<HandoffReport["backup"]["activity"], string> = {
  no_receipts: "No activity receipts on this device to compare with the backup.",
  none: "The workspace reports no verified backup of confirmed activity.",
  behind: "Some of this device’s project receipts exceed the reported backup range.",
  covered: "This device’s project receipts fall within the reported backup range.",
};

const dateFormat = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "medium" });

function DateLabel({ value }: { value: number }) {
  const date = new Date(value);
  return Number.isFinite(date.getTime())
    ? <time dateTime={date.toISOString()}>{dateFormat.format(date)}</time>
    : <>Time unavailable</>;
}

function Count({ label, value }: { label: string; value: number }) {
  return <div><dt>{label}</dt><dd>{value.toLocaleString()}</dd></div>;
}

type Difference = HandoffReport["records"]["differences"][number];
type VersionState =
  | { state: "loading" }
  | { state: "ready"; item: ProjectRecord }
  | { state: "error"; message: string };

function Version({ project, server, citation, row }: {
  project: string;
  server: string | null;
  citation: string;
  row: Difference;
}) {
  const [page, setPage] = useState<VersionState>();
  const token = useRef(0);
  const id = useId();
  useEffect(() => () => { ++token.current; }, []);

  async function read() {
    const request = ++token.current;
    setPage({ state: "loading" });
    try {
      const sha256 = server ? row.workspace_sha256 : row.local_sha256;
      if (!sha256) throw new Error("Missing comparison fingerprint. Check the handoff again.");
      const item = await invoke<ProjectRecord>("handoff_version", {
        server, project, citation, record: row.record_id, sha256,
      });
      if (token.current !== request) return;
      if (item.project_id !== project || item.id !== row.record_id || item.kind !== row.kind ||
          `record:${item.version_id}` !== citation) {
        throw new Error("The returned version did not match this citation.");
      }
      setPage({ state: "ready", item });
    } catch (error) {
      if (token.current === request) setPage({ state: "error", message: explain(error) });
    }
  }

  function toggle() {
    if (page) { ++token.current; setPage(undefined); }
    else void read();
  }

  const label = server ? "workspace version" : "local version";
  return <div className="handoff-version">
    <button type="button" className="button button-outline" aria-expanded={page !== undefined} aria-controls={id}
      onClick={toggle}>
      {page ? "Close" : "Open"} {label}
    </button>
    <div id={id} hidden={!page}>
      {page?.state === "loading" && <p role="status">Opening saved version…</p>}
      {page?.state === "error" && <>
        <p className="project-error" role="alert">{page.message}</p>
        <p className="handoff-meta">If this version is no longer available, run the handoff check again.</p>
        <button type="button" className="button button-outline" onClick={read}>Retry version</button>
      </>}
      {page?.state === "ready" && <div className="handoff-reading" role="region" aria-label={`Retained ${label}`} tabIndex={0}>
        <strong>{page.item.title}</strong>
        <p className="handoff-meta">{page.item.actor} · {page.item.status}</p>
        <RecordFields record={page.item} />
        <details className="original-record"><summary><ChevronRight aria-hidden="true" /> Saved fields (JSON)</summary>
          <pre tabIndex={0}>{JSON.stringify(page.item, null, 2)}</pre>
        </details>
      </div>}
    </div>
  </div>;
}

function Result({ report, start, stale, destination }: {
  report: HandoffReport;
  start: number;
  stale: boolean;
  destination: HandoffDestination;
}) {
  const { activity, records, backup } = report;
  const { server } = destination;
  const canPublish = destination.canPublish && report.receive_only === false;
  const totalDifferences = records.local_only + records.local_ahead + records.workspace_only + records.workspace_ahead + records.diverged;
  const conflicts = records.workspace_only + records.workspace_ahead + records.diverged > 0;
  return <>
    <p className="handoff-meta" role="status">Checked <DateLabel value={report.checked_at_ms} />.
      {report.published_at_ms !== null ? <> Latest workspace publication: <DateLabel value={report.published_at_ms} />.</> : " No library has been published."}
    </p>
    {!report.workspace_project && <p>This project is not yet listed in the workspace.</p>}
    <div className="handoff-totals">
      <section>
        <h3>Activity</h3>
        <dl className="handoff-counts">
          <Count label="Local only" value={activity.local_only} />
          <Count label="Pending upload" value={activity.pending} />
          <Count label="Confirmed here" value={activity.confirmed} />
          <Count label="In the workspace" value={activity.workspace_events} />
        </dl>
        <p className="handoff-meta">The workspace may include activity from other devices.</p>
      </section>
      <section>
        <h3>Current decisions and iterations</h3>
        <dl className="handoff-counts">
          <Count label="On this device" value={records.local} />
          <Count label="In the workspace" value={records.workspace} />
          <Count label="Matching versions" value={records.matching} />
          <Count label="Differences" value={totalDifferences} />
        </dl>
      </section>
    </div>
    <p className="handoff-meta">Matches compare only current decisions and iterations. Counts don’t verify document originals, citation targets, or another device’s access.</p>
    {activity.receipts_ahead && <p className="handoff-warning" role="alert">
      <AlertTriangle aria-hidden="true" /><span>This device has receipts beyond the workspace’s current history. Keep your local evidence and review recovery with the workspace operator before syncing or publishing.</span>
    </p>}
    {totalDifferences > 0 && <section>
      <h3>Record differences</h3>
      <p className="handoff-meta">
        Showing {start + 1}{records.differences.length > 1 ? `–${start + records.differences.length}` : ""} of {totalDifferences}.
        {Object.entries(versions).map(([state, label]) => {
          const count = records[state as DifferenceState];
          return count > 0 ? <span key={state}> · {label}: {count.toLocaleString()}</span> : null;
        })}
      </p>
      <ul className="handoff-differences">
        {records.differences.map(row => <li key={row.record_id}>
          <strong>{row.title}</strong>
          <span className="handoff-meta">{row.kind === "decision" ? "Decision" : "Iteration"} · {versions[row.state]}</span>
          <dl className="handoff-pair">
            <div><dt>This device</dt><dd>{row.local_key ? <>
              <code>{row.local_key}</code>
              {!stale && <Version project={report.project_id} server={null} key={row.local_key} citation={row.local_key} row={row} />}
            </> : "Not present"}</dd></div>
            <div><dt>Workspace</dt><dd>{row.workspace_key ? <>
              <code>{row.workspace_key}</code>
              {!stale && <Version project={report.project_id} server={server} key={row.workspace_key} citation={row.workspace_key} row={row} />}
            </> : "Not present"}</dd></div>
          </dl>
        </li>)}
      </ul>
    </section>}
    {!stale && !activity.receipts_ahead && <ul className="handoff-guidance">
      {conflicts
        ? <li>Stop and compare the saved versions. The workspace holds work that is different or missing here.</li>
        : records.local_only + records.local_ahead > 0 && <li>{canPublish
          ? <>To share these records, review the whole library in History → Library &amp; recovery. A new publication can hide unrelated records from current workspace views. Activity sync does not publish record edits.</>
          : "This device cannot publish. Ask the workspace owner to review the records that are missing online."}</li>}
      {activity.pending > 0 && <li>{canPublish
        ? "Allow activity sync to finish and run this check again before handing over."
        : "This device cannot upload its pending activity with the current connection."}</li>}
      {activity.local_only > 0 && <li>Local-only activity has no upload queued. Keep its local copy.</li>}
    </ul>}
    <section>
      <h3>Reported backup coverage</h3>
      <p>{activityBackup[backup.activity]} {publicationBackup[backup.publication]}</p>
      {backup.last_attempt_failed && <p className="handoff-warning"><AlertTriangle aria-hidden="true" /> The workspace reported a backup problem. Ask the operator to check it.</p>}
      <p className="handoff-meta">Reported ranges don’t prove backup integrity or separate storage. Unpublished versions aren’t in a server backup.</p>
    </section>
  </>;
}

export default function ProjectHandoff({ project, destination, revision }: {
  project: string;
  destination: HandoffDestination;
  revision: string;
}) {
  const [check, setCheck] = useState<Check>();
  const id = useId();
  const trigger = useRef<HTMLButtonElement>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  const request = useRef(0);
  const open = check !== undefined;
  const stale = check?.state === "ready" && check.revision !== revision;

  useEffect(() => {
    if (open) heading.current?.focus();
  }, [open]);
  useEffect(() => () => { ++request.current; }, []);

  function run(offsets = [0]) {
    const token = ++request.current;
    const page = { offsets, revision };
    const offset = offsets.at(-1) ?? 0;
    heading.current?.focus();
    setCheck({ state: "loading", ...page });
    void invoke<HandoffReport>("project_handoff", { project, server: destination.server, offset }).then(report => {
      if (token !== request.current) return;
      if (report.project_id !== project || report.workspace_id !== destination.workspace) {
        setCheck({ state: "error", ...page, message: "The project or workspace changed. Try checking again." });
      } else {
        setCheck({ state: "ready", ...page, report });
      }
    }).catch(error => {
      if (token === request.current) setCheck({ state: "error", ...page, message: explain(error) });
    });
  }

  function close() {
    ++request.current;
    setCheck(undefined);
    trigger.current?.focus();
  }

  const next = check?.state === "ready" ? check.report.records.next_offset : null;
  const location = <p className="handoff-meta"><strong>{destination.workspace}</strong> · <code>{destination.origin}</code></p>;
  return <div className="project-handoff">
    <div className="handoff-heading handoff-target">
      <div><h3>Workspace connection</h3>{location}</div>
      <button ref={trigger} type="button" className="button button-outline" aria-expanded={open} aria-controls={id}
        onClick={() => open ? close() : run()}>
        <ClipboardCheck aria-hidden="true" /> {open ? "Hide report" : "Check handoff"}
      </button>
    </div>
    <section id={id} hidden={!open} className="handoff-report" aria-labelledby={id + "-title"}
      onKeyDown={event => {
        if (event.key === "Escape") { event.stopPropagation(); close(); }
      }}>
      <div className="handoff-heading">
        <h2 id={id + "-title"} ref={heading} tabIndex={-1}>Handoff check</h2>
        <button type="button" className="icon-btn" aria-label="Close handoff check" title="Close handoff check" onClick={close}><X aria-hidden="true" /></button>
      </div>
      <p className="handoff-meta">Read-only comparison of this project’s activity and current records. Nothing is published or restored.</p>
      {check?.state === "loading" && <p role="status">Checking workspace…</p>}
      {check?.state === "error" && <>
        <p className="project-error" role="alert">{check.message}</p>
        <button type="button" className="button button-outline" onClick={() => run()}>Try again</button>
      </>}
      {check?.state === "ready" && <>
        {stale && <p className="handoff-warning" role="status"><AlertTriangle aria-hidden="true" /> Project history may have changed since this check. Check again before relying on these results.</p>}
        <Result report={check.report} start={check.offsets.at(-1) ?? 0} stale={stale} destination={destination} />
        <div className="handoff-heading">
          <button type="button" className="button button-outline" onClick={() => run()}>Check again</button>
          {!stale && check.offsets.length > 1 &&
            <button type="button" className="button button-outline" onClick={() => run(check.offsets.slice(0, -1))}>Previous differences</button>}
          {!stale && next !== null &&
            <button type="button" className="button button-outline" onClick={() => run([...check.offsets, next])}>More differences</button>}
        </div>
        {!stale && (check.offsets.length > 1 || next !== null) && <p className="handoff-meta">Each page checks current state. Changes elsewhere may shift the results.</p>}
      </>}
    </section>
  </div>;
}
