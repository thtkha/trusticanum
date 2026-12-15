import { ArrowRight, Check, FolderKanban, LockKeyhole, Share2 } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { FormEvent } from "react";
import { AccountDenied, notebookRequest } from "./account-client";
import type { AccountProject } from "./account-client";
import { AccountNotice } from "./account-controls";
import { sameGrant, TeamRejectedError } from "./team-client";
import type { Grant, TeamRecord, WriteAction } from "./team-client";

const opId = () => Array.from(crypto.getRandomValues(new Uint8Array(16)), x => x.toString(16).padStart(2, "0")).join("");
const bytes = (value: string) => new TextEncoder().encode(value).length;

export function ReviewNotebookCopy({ source, sessionId, projects, close, onDenied }: {
  source: TeamRecord; sessionId: string; projects: AccountProject[]; close: () => void; onDenied: () => void;
}) {
  const destinations = projects.filter(project => project.grant?.role === "editor");
  const [target, setTarget] = useState(destinations.length === 1 ? destinations[0].id : "");
  const [title, setTitle] = useState(source.title);
  const [summary, setSummary] = useState(source.summary);
  const [rationale, setRationale] = useState(source.kind === "decision" ? source.rationale : "");
  const [confirmed, setConfirmed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [prepared, setPrepared] = useState<{ grant: Grant; action: WriteAction } | null>(null);
  const [result, setResult] = useState("");
  const [error, setError] = useState("");
  const flight = useRef(false);
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => { heading.current?.focus(); }, [result]);
  const project = destinations.find(candidate => candidate.id === target);
  const common = { title: title.trim(), summary: summary.trim(), references: [], verification: [], open_work: [] };
  const copy: TeamRecord = source.kind === "decision" ? {
    ...common, kind: "decision", rationale: rationale.trim(), status: "proposed", supersedes: null, alternatives: [],
  } : { ...common, kind: "iteration" };
  const valid = Boolean(common.title && common.summary && bytes(common.title) <= 200 &&
    bytes(common.summary) <= 8192 && bytes(rationale.trim()) <= 8192 && bytes(JSON.stringify(copy)) <= 24576);
  const match = project?.grant && (!prepared || sameGrant(project.grant, prepared.grant));
  const ready = Boolean(match && (prepared || (confirmed && valid)));

  async function share(event: FormEvent) {
    event.preventDefault();
    if (flight.current || !ready || !project?.grant || result) return;
    const operation = prepared ?? { grant: project.grant, action: { action: "write", operation_id: opId(),
      content: copy, base: null, resolves: null, reviewed: null } satisfies WriteAction };
    flight.current = true;
    setPrepared(operation);
    setError("");
    setBusy(true);
    try {
      const answer = await notebookRequest(sessionId, operation.grant, operation.action);
      if (answer.action !== "written") throw new Error();
      const actual = answer.entry.content;
      const intended = operation.action.content;
      if (intended.kind === "evidence" || actual.kind === "evidence" || actual.kind !== intended.kind ||
          actual.title !== intended.title || actual.summary !== intended.summary || actual.references.length !== 0 ||
          actual.verification.length !== 0 || actual.open_work.length !== 0 || (actual.kind === "decision" &&
            (intended.kind !== "decision" || actual.status !== "proposed" || actual.rationale !== intended.rationale ||
              actual.supersedes !== null || actual.alternatives.length !== 0))) throw new Error();
      setResult(answer.entry.key);
    } catch (issue) {
      if (issue instanceof AccountDenied) {
        setError("The destination is no longer available to this session. Check your project access.");
        onDenied();
      } else if (issue instanceof TeamRejectedError) {
        setError("The workspace rejected this copy. Review the content and destination.");
      } else {
        setError("The workspace did not confirm the share. Retrying sends the identical copy with the same operation ID.");
      }
    } finally {
      setBusy(false);
      flight.current = false;
    }
  }

  function cancel() {
    if (flight.current || (prepared && !result &&
      !window.confirm("The last response did not confirm the share. Close anyway? Check the destination before trying again."))) return;
    close();
  }

  if (result) return <section className="team-share-review account-copy-result">
    <header>
      <h3 ref={heading} tabIndex={-1}><Check aria-hidden="true" /> Copy shared</h3>
      <p>A new record was saved in <strong>{project?.name ?? target}</strong>. The private record was not changed.</p>
    </header>
    <div className="account-copy-key"><strong>Shared version key</strong><code className="team-key">{result}</code></div>
    <div className="team-actions"><button className="team-button" type="button" onClick={close}>Return to private record</button></div>
  </section>;

  return <form className="team-share-review account-copy" onSubmit={event => void share(event)}>
    <header className="account-copy-heading">
      <h3 ref={heading} tabIndex={-1}>Review a copy to share</h3>
      <p>Only the fields below are copied. The original, version history and references stay private.
        {source.kind === "decision" && " The copy starts as a proposed decision."}</p>
    </header>
    {destinations.length === 0 && <AccountNotice>You need Editor or Manager access to a shared project to publish a copy.</AccountNotice>}
    <fieldset disabled={busy || !!prepared}>
      <legend className="team-sr-only">Content that will be shared</legend>
      <label>Destination project<select required value={target} onChange={event => {
        setTarget(event.currentTarget.value); setConfirmed(false);
      }}>
        <option value="">Select a shared project</option>
        {destinations.map(p => <option key={p.id} value={p.id}>{p.name} · {p.id}</option>)}
      </select></label>
      <div className="account-copy-scope">
        <span><LockKeyhole aria-hidden="true" /> Private notebook</span>
        <ArrowRight aria-label="Copies to" role="img" />
        <span><FolderKanban aria-hidden="true" /> {project?.name ?? "Choose a shared project"}</span>
      </div>
      <label>Title<input required maxLength={200} value={title} onChange={event => { setTitle(event.currentTarget.value); setConfirmed(false); }} /></label>
      <label>Summary<textarea required rows={4} maxLength={8192} value={summary} onChange={event => { setSummary(event.currentTarget.value); setConfirmed(false); }} /></label>
      {source.kind === "decision" && <label>Rationale to share<textarea rows={3} maxLength={8192} value={rationale}
        onChange={event => { setRationale(event.currentTarget.value); setConfirmed(false); }} /></label>}
      <label className="account-check"><input type="checkbox" checked={confirmed} required
        onChange={event => setConfirmed(event.currentTarget.checked)} />
        <span>I’ve reviewed this text, removed anything sensitive, and chosen the intended project.</span>
      </label>
    </fieldset>
    {error && <AccountNotice error>{error}</AccountNotice>}
    <div className="team-actions">
      <button className="team-button team-primary" type="submit" disabled={!ready || busy}>
        <Share2 aria-hidden="true" /> {busy ? "Sharing…" : prepared ? "Retry same share" : "Share this copy"}
      </button>
      <button className="team-button" type="button" disabled={busy} onClick={cancel}>Cancel</button>
    </div>
  </form>;
}
