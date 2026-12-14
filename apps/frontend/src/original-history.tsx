import { useEffect, useRef, useState } from "react";
import { evidenceClient, type OriginalProof, type OriginalVersion, type OriginalVersions } from "./evidence-client";
import "./original-history.css";

const hash = /^[a-f0-9]{64}$/;
const dates = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" });
const numbers = new Intl.NumberFormat();
const statusLabels: Record<OriginalVersion["status"], string> = {
  original_preserved: "Preserved in the latest publication",
  original_unavailable: "Original unavailable in the latest publication",
  reference_only: "Reference only in the latest publication",
  metadata_only: "No original attachment recorded",
};

type Props = {
  server: string;
  project: string;
  projectLabel: string;
  document: string;
  selectedVersion?: string;
  onOpenProof: (key: string) => void;
};
type PageRequest = { offsets: number[]; head?: string };
type Scan = {
  version: OriginalVersion;
  checked: number;
  cursor: string | null;
  proof: OriginalProof | null;
  busy: boolean;
  failed: boolean;
};

function Proof({ version, proof, onOpen }: {
  version: OriginalVersion; proof: OriginalProof; onOpen: Props["onOpenProof"];
}) {
  const date = new Date(proof.created_at_ms);
  return <div className="original-proof">
    <dl>
      <dt>Published</dt><dd><time dateTime={date.toISOString()}>{dates.format(date)}</time></dd>
      <dt>Size</dt><dd>{numbers.format(proof.bytes)} bytes</dd>
      <dt>Original SHA-256</dt><dd><code>{version.content_sha256}</code></dd>
      <dt>Publication SHA-256</dt><dd><code>{proof.snapshot_sha256}</code></dd>
    </dl>
    <button className="button button-outline" type="button" onClick={() => onOpen(proof.key)}>
      Open checksum proof
    </button>
  </div>;
}

function validate(page: OriginalVersions, project: string, document: string, head?: string) {
  if (page.action !== "originals" || page.project_id !== project || page.document_id !== document ||
    !hash.test(page.head_sha256) || (head && page.head_sha256 !== head) ||
    !Number.isSafeInteger(page.checked_snapshots) || page.checked_snapshots < 1 || page.checked_snapshots > 4 ||
    page.versions.length > 20 || page.versions.some(v => !hash.test(v.version_id) || !Object.hasOwn(statusLabels, v.status) ||
      (v.content_sha256 != null && !hash.test(v.content_sha256)) ||
      (v.proof && (!v.content_sha256 || !hash.test(v.proof.snapshot_sha256) ||
        v.proof.key !== `original:${document}:${v.version_id}:${v.proof.snapshot_sha256}` ||
        !Number.isFinite(new Date(v.proof.created_at_ms).getTime()) ||
        !Number.isSafeInteger(v.proof.bytes) || v.proof.bytes < 0)))) {
    throw new Error("The returned versions did not match this publication and document.");
  }
}

export default function OriginalHistory({ server, project, projectLabel, document, selectedVersion, onOpenProof }: Props) {
  const [request, setRequest] = useState<PageRequest>({ offsets: [0] });
  const [page, setPage] = useState<OriginalVersions>();
  const [failed, setFailed] = useState(false);
  const [scan, setScan] = useState<Scan>();
  const generation = useRef(0);

  useEffect(() => {
    const active = ++generation.current;
    const offset = request.offsets.at(-1) ?? 0;
    void evidenceClient(server).originals(project, document, null, offset, null, request.head).then(result => {
      if (active !== generation.current) return;
      validate(result, project, document, request.head);
      if (result.next_cursor != null ||
        (result.next_offset != null && (!Number.isSafeInteger(result.next_offset) || result.next_offset <= offset)) ||
        result.versions.some(v => v.proof && (v.status !== "original_preserved" || v.proof.snapshot_sha256 !== result.head_sha256))) {
        throw new Error("Unexpected original version page.");
      }
      setPage(result);
    }).catch(() => { if (active === generation.current) setFailed(true); });
    return () => { ++generation.current; };
  }, [server, project, document, request]);

  function load(offsets: number[], head?: string) {
    ++generation.current;
    setPage(undefined);
    setFailed(false);
    setScan(undefined);
    setRequest({ offsets, head });
  }

  async function check(version: OriginalVersion, last?: Scan) {
    if (!page || scan?.busy || !version.content_sha256) return;
    const active = ++generation.current;
    const loading = { version, cursor: last?.cursor ?? null, checked: last?.checked ?? 0, proof: null, busy: true, failed: false };
    setScan(loading);
    try {
      const result = await evidenceClient(server).originals(project, document, version.version_id, 0, loading.cursor, page.head_sha256);
      if (active !== generation.current) return;
      validate(result, project, document, page.head_sha256);
      const [match] = result.versions;
      if (result.versions.length !== 1 || match.version_id !== version.version_id ||
        match.content_sha256 !== version.content_sha256 || match.status !== version.status ||
        result.next_offset != null || (result.next_cursor != null && result.next_cursor === loading.cursor)) {
        throw new Error("Unexpected original version history.");
      }
      setScan({
        ...loading, busy: false, proof: match.proof, cursor: result.next_cursor,
        // The first window counts the latest publication, not just earlier copies.
        checked: loading.checked + result.checked_snapshots - (loading.cursor == null ? 1 : 0),
      });
    } catch {
      if (active === generation.current) setScan({ ...loading, busy: false, failed: true });
    }
  }

  return <section className="original-history" aria-label="Original versions">
    <h3>Original versions</h3>
    <p className="recall-subtle">{projectLabel} · Published workspace only. Files aren’t downloaded or restored.</p>
    {!page && (failed ? <div className="original-history-message">
      <p role="alert">Couldn’t load original versions. The server may be unavailable, may need an update, or the publication may have changed. This does not tell us whether the files exist.</p>
      <button className="button button-outline" type="button" onClick={() => load([0])}>Refresh version list</button>
    </div> : <p role="status">Loading original versions…</p>)}
    {!!page && <>
      {page.versions.length === 0 && <p>No original versions were returned for this document.</p>}
      <ul className="original-versions">
        {page.versions.map(version => {
          const history = scan?.version.version_id === version.version_id ? scan : undefined;
          return <li key={version.version_id}>
            <header><strong>{version.current ? "Current published version" : "Earlier document version"}</strong>
              {version.version_id === selectedVersion && <small>Selected section</small>}</header>
            <p className="original-version-id">Version ID <code>{version.version_id}</code></p>
            <p>{statusLabels[version.status]}</p>
            {version.proof && <Proof version={version} proof={version.proof} onOpen={onOpenProof} />}
            {!version.proof && version.content_sha256 && !history && <button className="button button-outline"
              type="button" disabled={scan?.busy} onClick={() => void check(version)}>Check earlier publications</button>}
            {history && (history.busy ? <p role="status">Checking earlier publications…</p>
              : history.failed ? <div className="original-history-message">
                <p role="alert">Couldn’t check earlier publications. The publication may have changed or the server may be unavailable.</p>
                <button className="button button-outline" type="button" onClick={() => void check(version, history)}>Retry check</button>
                <button className="button button-outline" type="button" onClick={() => load([0])}>Refresh version list</button>
              </div> : history.proof ? <>
                <p role="status">Exact original found in an earlier publication.</p>
                <Proof version={version} proof={history.proof} onOpen={onOpenProof} />
              </> : <>
                <p role="status">{history.checked > 0
                  ? `No exact original found in ${history.checked} earlier ${history.checked === 1 ? "publication" : "publications"} checked.`
                  : "No earlier publications available to check."}</p>
                {history.cursor != null && <button className="button button-outline" type="button"
                  onClick={() => void check(version, history)}>Check more publications</button>}
                {history.cursor == null && <p className="recall-subtle">That doesn’t establish that the file was lost.</p>}
              </>)}
          </li>;
        })}
      </ul>
      {(request.offsets.length > 1 || page.next_offset != null) && <div className="original-history-pages">
        {request.offsets.length > 1 && <button className="button button-outline" type="button" disabled={scan?.busy}
          onClick={() => load(request.offsets.slice(0, -1), page.head_sha256)}>Previous versions</button>}
        {page.next_offset != null && <button className="button button-outline" type="button" disabled={scan?.busy}
          onClick={() => load([...request.offsets, page.next_offset!], page.head_sha256)}>Next versions</button>}
      </div>}
    </>}
  </section>;
}
