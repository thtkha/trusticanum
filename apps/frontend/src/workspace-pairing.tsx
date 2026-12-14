import { useLayoutEffect, useRef, useState, type FormEvent } from "react";
import { historyClient, type Pairing } from "./history-client";

type Phase = { kind: "entry" | "checking" } | { kind: "review" | "confirming"; review: Pairing };

function workspaceOrigin(value: string) {
  try {
    const url = new URL(value.trim());
    if (url.protocol === "https:" && !url.username && !url.password && url.pathname === "/"
      && !url.search && !url.hash) return url.origin;
  } catch {
    // Keep rejected input out of errors; URLs may have been pasted with secrets.
  }
  return undefined;
}

function normalizePairingCode(value: string) {
  const code = value.trim().replaceAll("-", "");
  return /^[a-f\d]{24}$/i.test(code) ? code.toLowerCase() : undefined;
}

const previewError = "Couldn’t review the workspace. Check the URL, certificate and workspace match, and ask the owner if the code is still valid.";
const confirmError = "Couldn’t finish pairing. Check whether the owner can already see this device in their grants. If it isn’t paired, review again with a valid code.";
const expired = "This code has expired. Ask the workspace owner for a new one.";

export function WorkspacePairing({ busy, confirm }: { busy: boolean; confirm: (review: Pairing, code: string, browseOnly: boolean) => Promise<boolean> }) {
  const [url, setUrl] = useState("");
  const [access, setAccess] = useState<"sync" | "receive" | "browse">("sync");
  const receiveOnly = access === "receive";
  const browseOnly = access === "browse";
  const [phase, setPhase] = useState<Phase>({ kind: "entry" });
  const [error, setError] = useState("");
  const codeField = useRef<HTMLInputElement>(null);
  const reviewHeading = useRef<HTMLHeadingElement>(null);
  // Keep the credential out of React render state, history, and diagnostics.
  // The ref is populated only long enough to submit the exact reviewed request.
  const pendingCode = useRef("");
  const generation = useRef(0);
  const focusCode = useRef(false);
  const review = "review" in phase ? phase.review : undefined;

  function reset(message = "") {
    ++generation.current;
    pendingCode.current = "";
    if (codeField.current) codeField.current.value = "";
    focusCode.current = true;
    setPhase({ kind: "entry" });
    setError(message);
  }

  useLayoutEffect(() => () => {
    pendingCode.current = "";
    ++generation.current;
  }, []);

  useLayoutEffect(() => {
    if (phase.kind === "review") reviewHeading.current?.focus({ preventScroll: true });
    if (phase.kind === "entry" && focusCode.current) {
      codeField.current?.focus({ preventScroll: true });
      focusCode.current = false;
    }
  }, [phase.kind]);

  useLayoutEffect(() => {
    if (phase.kind !== "review") return;
    const timer = window.setTimeout(
      () => reset(expired), Math.min(phase.review.expires_at_ms - Date.now(), 2_147_483_647),
    );
    return () => window.clearTimeout(timer);
  }, [phase]);

  async function preview(event: FormEvent) {
    event.preventDefault();
    if (busy || phase.kind !== "entry") return;
    const origin = workspaceOrigin(url);
    if (!origin) {
      if (codeField.current) codeField.current.value = "";
      setError("Enter an HTTPS workspace URL without a path, username, password, or link parameters.");
      return;
    }
    const code = normalizePairingCode(codeField.current?.value ?? "");
    if (codeField.current) codeField.current.value = "";
    if (!code) {
      codeField.current?.focus({ preventScroll: true });
      setError("Enter the owner’s one-time code (24 hexadecimal digits, with or without hyphens).");
      return;
    }
    setError("");
    setPhase({ kind: "checking" });
    const token = ++generation.current;
    try {
      const prepared = await historyClient.pairPreview(origin, code, receiveOnly || browseOnly);
      if (token !== generation.current) return;
      if (prepared.origin !== origin || ((receiveOnly || browseOnly) && !prepared.read_only)
        || !Number.isSafeInteger(prepared.expires_at_ms) || !Number.isFinite(new Date(prepared.expires_at_ms).getTime())) {
        reset(previewError);
        return;
      }
      if (prepared.expires_at_ms <= Date.now()) {
        reset(expired);
        return;
      }
      pendingCode.current = code;
      setPhase({ kind: "review", review: prepared });
    } catch {
      // The transport can include arbitrary remote text. Don't echo it to UI.
      if (token === generation.current) reset(previewError);
    }
  }

  async function pair() {
    if (busy || phase.kind !== "review" || !pendingCode.current) return;
    const { review: preflight } = phase;
    if (Date.now() >= preflight.expires_at_ms) {
      reset(expired);
      return;
    }
    const code = pendingCode.current;
    pendingCode.current = "";
    const token = ++generation.current;
    setPhase({ kind: "confirming", review: preflight });
    const connected = await confirm(preflight, code, browseOnly).catch(() => false);
    if (token === generation.current) reset(connected ? "" : confirmError);
  }

  if (review) {
    const until = new Date(review.expires_at_ms);
    return <section className="activity-review workspace-pairing-review" aria-labelledby="workspace-pairing-review-title">
      <h3 id="workspace-pairing-review-title" ref={reviewHeading} tabIndex={-1}>Review workspace connection</h3>
      <dl>
        <div><dt>Workspace</dt><dd>{review.workspace_id}</dd></div>
        <div><dt>Server</dt><dd><code>{review.origin}</code></dd></div>
        <div><dt>Device access</dt><dd>{browseOnly ? "Browse only" : review.read_only ? "Receive only" : "Receive history and send new activity"}</dd></div>
      </dl>
      <p>{browseOnly ? "Search online without syncing all activity. No uploads. You can save individual projects’ activity for offline use." : review.read_only
        ? !receiveOnly ? "The owner’s code grants read-only access. This device will not upload activity." : "This device retrieves workspace history but does not upload activity."
        : "New activity recorded in approved folders can be sent there. Earlier local activity stays on this device."}</p>
      <p>Connecting does not grant recording permission to any folder or set up an assistant.</p>
      {review.ca_sha256 && <details className="activity-disclosure">
        <summary>Private certificate authority</summary>
        <p>Trust is based on the administrator-provisioned CA. CA fingerprint (SHA-256): <code>{review.ca_sha256}</code></p>
      </details>}
      <p>One-time code valid until <time dateTime={until.toISOString()}>{until.toLocaleTimeString()}</time>.</p>
      <div className="activity-buttons">
        <button type="button" className="button button-primary" disabled={busy || phase.kind === "confirming"}
          onClick={() => void pair()}>{phase.kind === "confirming" ? "Connecting…" : "Confirm connection"}</button>
        <button type="button" className="button button-outline" disabled={phase.kind === "confirming"} onClick={() => reset()}>
          Cancel
        </button>
      </div>
    </section>;
  }

  const checking = phase.kind === "checking";
  return <form className="activity-connect-form workspace-pairing-form" aria-label="Connect to an HTTPS workspace"
    noValidate onSubmit={event => void preview(event)}>
    <label className="history-field"><span>Workspace URL</span>
      <input type="url" placeholder="https://knowledge.example.org" value={url}
        onChange={event => { setUrl(event.target.value); setError(""); }}
        disabled={busy || checking} required maxLength={1024} autoComplete="off" autoCapitalize="none" spellCheck={false} />
    </label>
    <label className="history-field"><span>One-time pairing code</span>
      <input ref={codeField} type="password" placeholder="Code from your workspace owner" maxLength={40}
        disabled={busy || checking} required autoComplete="off" autoCapitalize="none" spellCheck={false}
        onChange={() => { if (error) setError(""); }} />
    </label>
    <fieldset className="workspace-access" disabled={busy || checking}>
      <legend>Activity on this device</legend>
      <label className="history-check"><input type="radio" name="access" checked={access === "sync"}
        onChange={() => setAccess("sync")} /> Sync both ways</label>
      <label className="history-check"><input type="radio" name="access" checked={receiveOnly}
        onChange={() => setAccess("receive")} /> Receive only</label>
      <label className="history-check"><input type="radio" name="access" checked={browseOnly}
        onChange={() => setAccess("browse")} /> Browse only</label>
    </fieldset>
    <p>{browseOnly ? "Search online without uploading or downloading all history. Save individual projects’ activity later."
      : receiveOnly ? "Get a local copy of history without sending this device’s activity."
      : "Receive history and send newly recorded activity if the owner allows it. Existing local history stays here."}</p>
    {error && <p className="workspace-pairing-error" role="alert">{error}</p>}
    {checking && <p role="status">Reviewing workspace…</p>}
    <div className="activity-buttons">
      <button type="submit" className="button button-primary" disabled={busy || checking || !url.trim()}>Review workspace</button>
      {checking && <button type="button" className="button button-outline" onClick={() => reset()}>Cancel</button>}
    </div>
  </form>;
}
