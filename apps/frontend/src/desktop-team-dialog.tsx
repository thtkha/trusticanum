import { UsersRound, X } from "lucide-react";
import { lazy, Suspense, useCallback, useId, useLayoutEffect, useRef, useState } from "react";
import { createDesktopTeamClient } from "./desktop-team-client";
import "./team.css";

const TeamPanel = lazy(async () => ({ default: (await import("./team-panel")).TeamPanel }));

export function DesktopTeamDialog({ onClose }: { onClose: () => void }) {
  const [api] = useState(createDesktopTeamClient);
  const [confirm, setConfirm] = useState(false);
  const ref = useRef<HTMLDialogElement>(null);
  const close = useRef<HTMLButtonElement>(null);
  const stay = useRef<HTMLButtonElement>(null);
  const title = useRef<HTMLHeadingElement>(null);
  const before = useRef<HTMLElement | null>(null);
  const dirty = useRef(false);
  const mounted = useRef(false);
  const id = useId();
  const reportDirty = useCallback((value: boolean) => { dirty.current = value; }, []);

  useLayoutEffect(() => {
    const element = ref.current;
    element?.showModal();
    mounted.current = true;
    title.current?.focus({ preventScroll: true });
    return () => { mounted.current = false; element?.close(); };
  }, []);
  useLayoutEffect(() => {
    if (!confirm) return;
    const frame = requestAnimationFrame(() => stay.current?.focus({ preventScroll: true }));
    return () => cancelAnimationFrame(frame);
  }, [confirm]);

  function requestClose() {
    if (!dirty.current) { onClose(); return; }
    before.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    setConfirm(true);
  }

  function cancelClose() {
    setConfirm(false);
    requestAnimationFrame(() => {
      if (before.current?.isConnected) before.current.focus({ preventScroll: true });
      else close.current?.focus({ preventScroll: true });
    });
  }

  function escape() {
    if (confirm) cancelClose();
    else requestClose();
  }

  return <dialog ref={ref} className="history-dialog team-dialog" aria-labelledby={id}
    onKeyDown={event => {
      if (event.key !== "Escape" || event.defaultPrevented || event.nativeEvent.isComposing) return;
      event.preventDefault();
      escape();
    }}
    onCancel={event => { event.preventDefault(); escape(); }}
    onClose={event => {
      // Some platform close requests fire a non-cancelable cancel. Do not
      // let that hide the discard choice or lose the in-memory draft.
      if (!mounted.current || event.currentTarget.open) return;
      if (!dirty.current && !confirm) onClose();
      else {
        event.currentTarget.showModal();
        setConfirm(true);
        requestAnimationFrame(() => stay.current?.focus({ preventScroll: true }));
      }
    }}>
    <div className="team-dialog-frame">
      <header className="history-topline">
        <div className="history-title-icon"><UsersRound aria-hidden="true" /></div>
        <div className="history-title">
          <div className="history-eyebrow">Team work</div>
          <h1 id={id} ref={title} tabIndex={-1}>Shared</h1>
        </div>
        <button type="button" className="icon-btn history-close" ref={close} disabled={confirm}
          aria-label="Close Shared" title="Close Shared" onClick={requestClose}>
          <X aria-hidden="true" />
        </button>
      </header>
      {confirm && <section className="team-dismiss" aria-labelledby={id + "-discard"}>
        <h2 id={id + "-discard"}>Close and discard the draft?</h2>
        <p>Your unsaved team draft will be discarded. If you already sent a save, check the project when you reopen it.</p>
        <div className="team-actions">
          <button type="button" className="team-button" ref={stay} onClick={cancelClose}>Keep editing</button>
          <button type="button" className="team-button team-primary" onClick={onClose}>Discard draft and close</button>
        </div>
      </section>}
      <div className="team-dialog-body" inert={confirm}>
        <Suspense fallback={<p className="team-panel team-muted" role="status">Opening Shared…</p>}>
          <TeamPanel api={api} onDirtyChange={reportDirty} />
        </Suspense>
      </div>
    </div>
  </dialog>;
}
