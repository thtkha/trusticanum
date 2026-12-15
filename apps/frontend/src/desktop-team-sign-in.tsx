import { ExternalLink } from "lucide-react";
import { useEffect, useRef, useState, type FormEvent } from "react";
import { desktopTeamBrowser } from "./desktop-team-client";
import "./desktop-team-sign-in.css";

type Known = Awaited<ReturnType<typeof desktopTeamBrowser.known>>;

export function DesktopTeamSignIn({ id, onOpened }: { id: string; onOpened: (origin: string) => void }) {
  const [known, setKnown] = useState<Known>();
  const [another, setAnother] = useState(false);
  const [origin, setOrigin] = useState("");
  const [review, setReview] = useState("");
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");
  const heading = useRef<HTMLHeadingElement>(null);
  const reviewed = useRef<HTMLDivElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const operation = useRef(false);

  useEffect(() => {
    let active = true;
    heading.current?.focus({ preventScroll: true });
    heading.current?.scrollIntoView({ block: "nearest" });
    void desktopTeamBrowser.known().then(next => {
      if (active) setKnown(next);
    }).catch(() => {
      // An unreadable saved connection doesn't prevent manual entry. Never
      // treat a former address as the known one after that failure.
      if (active) setKnown(null);
    });
    return () => { active = false; };
  }, []);

  useEffect(() => {
    if (review) reviewed.current?.focus();
    else if (another) input.current?.focus();
  }, [review, another]);

  async function perform(task: () => Promise<void>, fallback: string) {
    if (operation.current) return;
    operation.current = true;
    setBusy(true);
    setMessage("");
    setError("");
    try {
      await task();
    } catch {
      setError(fallback);
    } finally {
      operation.current = false;
      setBusy(false);
    }
  }

  function preview(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!origin.trim()) return;
    void perform(async () => { setReview(await desktopTeamBrowser.review(origin)); },
      "Enter only your workspace’s HTTPS address, without a path, query or login details.");
  }

  function open(address: string, grantId?: string) {
    void perform(async () => {
      await desktopTeamBrowser.open(address, grantId);
      onOpened(address);
      setMessage("Opened in your browser. You can stay there to use your private notebook. To connect a project here, get a device code.");
    }, "Couldn’t open that workspace. Review its address or check your system browser.");
  }

  return <section className="desktop-team-sign-in" id={id} aria-labelledby={id + "-heading"}>
    <div className="desktop-team-connect">
      <h2 id={id + "-heading"} ref={heading} tabIndex={-1}>Sign in to your workspace</h2>
      <p>Use your team’s trusted workspace address. Trusticanum opens the sign-in page in your system browser, not inside this app.</p>
      {known === undefined && <p role="status">Checking for a saved workspace…</p>}
      {known && !another && <>
        <p><strong>{known.workspace}</strong> · <code>{known.origin}</code></p>
        <div className="team-actions">
          <button type="button" className="team-button team-primary" disabled={busy}
            onClick={() => open(known.origin, known.grant_id)}>
            <ExternalLink aria-hidden="true" /> Open saved workspace
          </button>
          <button type="button" className="team-button" disabled={busy} onClick={() => { setAnother(true); setMessage(""); setError(""); }}>
            Use another address
          </button>
        </div>
      </>}
      {known !== undefined && (!known || another) && (review
        ? <div ref={reviewed} tabIndex={-1} role="group" aria-label="Review browser destination" className="desktop-team-origin-review">
          <p>Check that this is your team’s site: <strong><code>{review}</code></strong></p>
          <div className="team-actions">
            <button type="button" className="team-button team-primary" disabled={busy}
              onClick={() => open(review)}><ExternalLink aria-hidden="true" /> Open workspace in browser</button>
            <button type="button" className="team-button" disabled={busy} onClick={() => {
              setReview(""); setError(""); setMessage("");
              requestAnimationFrame(() => input.current?.focus());
            }}>Edit address</button>
          </div>
        </div>
        : <form onSubmit={preview}>
          <label><span>Workspace HTTPS address</span>
            <input ref={input} value={origin} onChange={event => setOrigin(event.currentTarget.value)}
              placeholder="https://knowledge.example.org" inputMode="url" required autoComplete="off"
              autoCapitalize="none" spellCheck={false} maxLength={1024} disabled={busy} />
          </label>
          <div className="team-actions">
            <button type="submit" className="team-button" disabled={busy || !origin.trim()}>Review workspace address</button>
            {known && <button type="button" className="team-button team-quiet" disabled={busy}
              onClick={() => { setAnother(false); setError(""); setMessage(""); }}>Use saved workspace instead</button>}
          </div>
        </form>)}
    </div>
    <div className="desktop-team-steps">
      <h3>To connect a shared project</h3>
      <ol>
        <li>Sign in on the website, open a shared project and choose <strong>Connect my device</strong>.</li>
        <li>Name this device, choose the access it needs and select <strong>Get device code</strong>.</li>
        <li>Under <strong>Connect a project</strong> here, check the workspace URL and paste the one-time code. Review the project and role before joining.</li>
      </ol>
    </div>
    <p>This connects just that project. It does not pair your local History or transfer your private notebook. A server using a private CA must also be trusted by your browser.</p>
    {message && <p role="status">{message}</p>}
    {error && <p className="desktop-team-sign-in-error" role="alert">{error}</p>}
  </section>;
}
