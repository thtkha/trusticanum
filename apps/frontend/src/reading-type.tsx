import { Check, Minus, Plus } from "lucide-react";
import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import "./reading-type.css";

const faces = { console: "Console", room: "Reading Room" };
const sizes = { small: 15, normal: 17, large: 19, largest: 21 };
const scale = Object.keys(sizes) as (keyof typeof sizes)[];
type Choice = { font: keyof typeof faces; size: keyof typeof sizes };
const standard: Choice = { font: "console", size: "normal" };
const key = "trusticanum.reading-type";

function savedChoice(): Choice {
  try {
    const saved = JSON.parse(localStorage.getItem(key) ?? "null");
    if (typeof saved?.font === "string" && Object.hasOwn(faces, saved.font)
      && scale.includes(saved.size)) return { font: saved.font, size: saved.size };
  } catch { /* Continue with the default if local storage is unavailable. */ }
  return standard;
}

/** Desktop keeps these two display preferences. The website never writes browser storage. */
export function ReadingType({ desktop = false }: { desktop?: boolean }) {
  const [choice, setChoice] = useState(() => desktop ? savedChoice() : standard);
  const [open, setOpen] = useState(false);
  const panel = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const id = useId();
  const index = scale.indexOf(choice.size);
  useLayoutEffect(() => {
    const style = document.documentElement.dataset;
    style.readingFont = choice.font;
    style.readingSize = choice.size;
  }, [choice]);

  useEffect(() => {
    if (!open) return;
    function leave(event: Event) {
      if (!panel.current?.contains(event.target as Node)) setOpen(false);
    }
    function escape(event: KeyboardEvent) {
      if (event.key !== "Escape" || event.isComposing) return;
      event.preventDefault();
      event.stopPropagation();
      setOpen(false);
      trigger.current?.focus();
    }
    document.addEventListener("pointerdown", leave, true);
    document.addEventListener("focusin", leave, true);
    document.addEventListener("keydown", escape, true);
    return () => {
      document.removeEventListener("pointerdown", leave, true);
      document.removeEventListener("focusin", leave, true);
      document.removeEventListener("keydown", escape, true);
    };
  }, [open]);

  function update(next: Choice) {
    setChoice(next);
    if (desktop) {
      try { localStorage.setItem(key, JSON.stringify(next)); } catch { /* Session only. */ }
    }
  }

  return <div className="reading-type" ref={panel}>
    <button type="button" className={desktop ? "icon-btn" : "team-button team-quiet team-theme"}
      ref={trigger} title={`Reading settings: ${faces[choice.font]}, ${sizes[choice.size]} px`}
      aria-label="Reading settings" aria-expanded={open} aria-controls={open ? id : undefined}
      onClick={() => setOpen(value => !value)}>Aa</button>
    {open && <div className="type-options" role="group" id={id} aria-label="Reading settings">
      <fieldset>
        <legend>Reading font</legend>
        {(Object.keys(faces) as (keyof typeof faces)[]).map(font => <label key={font} data-font={font}>
          <input type="radio" name={id} checked={choice.font === font} onChange={() => update({ ...choice, font })} />
          <span>{faces[font]}</span>
          {choice.font === font && <Check aria-hidden />}
        </label>)}
      </fieldset>
      <div className="reading-scale">
        <span>Text size</span>
        <button type="button" aria-label="Decrease reading size" disabled={index === 0}
          onClick={() => update({ ...choice, size: scale[index - 1] })}><Minus aria-hidden /></button>
        <output aria-label="Reading text size">{sizes[choice.size]} px</output>
        <button type="button" aria-label="Increase reading size" disabled={index === scale.length - 1}
          onClick={() => update({ ...choice, size: scale[index + 1] })}><Plus aria-hidden /></button>
      </div>
      <p>{desktop ? "Saved on this device." : "Applies to this browser tab."} Source code and PDFs keep their own fonts.</p>
    </div>}
  </div>;
}
