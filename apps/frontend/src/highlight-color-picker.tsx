import { Check } from "lucide-react";
import { useRef, useState, type PointerEvent } from "react";
import "./highlight-color-picker.css";

type WheelColor = { hue: number; saturation: number; brightness: number };

const presets = [
  { label: "Yellow", color: "#ffcf3b" },
  { label: "Green", color: "#66bf72" },
  { label: "Blue", color: "#59a8ec" },
  { label: "Pink", color: "#ed77a6" },
  { label: "Purple", color: "#ad80e7" },
];

function toWheel(hex: string): WheelColor {
  const [red, green, blue] = [1, 3, 5].map(start => parseInt(hex.slice(start, start + 2), 16) / 255);
  const brightness = Math.max(red, green, blue);
  const spread = brightness - Math.min(red, green, blue);
  let hue = 0;
  if (spread > 0) {
    if (brightness === red) hue = (green - blue) / spread;
    else if (brightness === green) hue = 2 + (blue - red) / spread;
    else hue = 4 + (red - green) / spread;
  }
  return { hue: (hue * 60 + 360) % 360, saturation: brightness ? spread / brightness : 0, brightness };
}

function toHex({ hue, saturation, brightness }: WheelColor) {
  const channels = [5, 3, 1].map(offset => {
    const position = (offset + hue / 60) % 6;
    const value = brightness * (1 - saturation * Math.max(0, Math.min(position, 4 - position, 1)));
    return Math.round(value * 255).toString(16).padStart(2, "0");
  });
  return `#${channels.join("")}`;
}

function normalizeHex(value: string) {
  return /^#?[0-9a-f]{6}$/i.test(value) ? `#${value.replace(/^#/, "").toLowerCase()}` : undefined;
}

export function HighlightColorPicker({ color, onChange, disabled }: {
  color: string;
  onChange: (color: string) => void;
  disabled?: boolean;
}) {
  const popover = useRef<HTMLDialogElement>(null);
  const hexField = useRef<HTMLInputElement>(null);
  const dragPointer = useRef<number | null>(null);
  const [wheel, setWheel] = useState(() => toWheel(color));
  const [draft, setDraft] = useState(color);
  const angle = wheel.hue * Math.PI / 180;

  function updateWheel(next: WheelColor) {
    const hex = toHex(next);
    setWheel(next);
    setDraft(hex);
    onChange(hex);
  }

  function selectColor(event: PointerEvent<HTMLDivElement>) {
    const bounds = event.currentTarget.getBoundingClientRect();
    const x = (event.clientX - bounds.left) / bounds.width * 2 - 1;
    const y = (event.clientY - bounds.top) / bounds.height * 2 - 1;
    updateWheel({
      hue: (Math.atan2(x, -y) * 180 / Math.PI + 360) % 360,
      saturation: Math.min(1, Math.hypot(x, y)),
      brightness: wheel.brightness,
    });
  }

  return <>
    <button type="button" className="icon-btn highlight-color-button" aria-label="Annotation color"
      title={`Annotation color (${color})`} disabled={disabled} aria-haspopup="dialog"
      onClick={event => {
        const panel = popover.current;
        if (!panel || panel.open) return;
        const bounds = event.currentTarget.getBoundingClientRect();
        panel.style.setProperty("--color-trigger-end", `${bounds.right}px`);
        panel.style.setProperty("--color-trigger-bottom", `${bounds.bottom}px`);
        setWheel(toWheel(color));
        setDraft(color);
        event.currentTarget.focus();
        panel.showModal();
        hexField.current?.focus();
      }}>
      <span className="highlight-color-swatch" style={{ backgroundColor: color }} aria-hidden="true" />
    </button>
    <dialog ref={popover} className="highlight-color-picker" aria-label="Annotation color"
      onKeyDown={event => {
        if (event.key !== "Escape") return;
        event.preventDefault();
        event.currentTarget.close();
      }}
      onClick={event => {
        const panel = event.currentTarget;
        if (event.target !== panel) return;
        const bounds = panel.getBoundingClientRect();
        if (event.clientX < bounds.left || event.clientX > bounds.right || event.clientY < bounds.top || event.clientY > bounds.bottom) panel.close();
      }}>
      <div className="highlight-color-presets" role="group" aria-label="Color presets">
        {presets.map(preset => <button key={preset.color} className="icon-btn" type="button"
          aria-label={preset.label} title={preset.label} aria-pressed={color === preset.color}
          onClick={() => updateWheel(toWheel(preset.color))}>
          <span className="highlight-color-swatch" style={{ backgroundColor: preset.color }} aria-hidden="true" />
        </button>)}
      </div>
      <div className="highlight-color-wheel" aria-hidden="true"
        onPointerDown={event => {
          if (!event.isPrimary || event.button !== 0) return;
          event.preventDefault();
          dragPointer.current = event.pointerId;
          event.currentTarget.setPointerCapture(event.pointerId);
          selectColor(event);
        }}
        onPointerMove={event => {
          if (dragPointer.current === event.pointerId && event.buttons === 1) selectColor(event);
        }}
        onPointerUp={event => {
          if (dragPointer.current === event.pointerId) selectColor(event);
          dragPointer.current = null;
        }}
        onPointerCancel={() => { dragPointer.current = null; }}
        onLostPointerCapture={() => { dragPointer.current = null; }}>
        <span className="highlight-color-shade" style={{ opacity: 1 - wheel.brightness }} />
        <span className="highlight-color-marker" style={{
          left: `${50 + Math.sin(angle) * wheel.saturation * 50}%`,
          top: `${50 - Math.cos(angle) * wheel.saturation * 50}%`,
        }} />
      </div>
      <label className="highlight-color-brightness">
        Brightness
        <input type="range" min={0} max={100} value={Math.round(wheel.brightness * 100)}
          onChange={event => updateWheel({ ...wheel, brightness: event.target.valueAsNumber / 100 })} />
      </label>
      <div className="highlight-color-controls">
        <label className="highlight-color-hex">
          Hex
          <input ref={hexField} type="text" value={draft} maxLength={7} autoComplete="off" spellCheck={false}
            onChange={event => {
              const value = event.target.value;
              setDraft(value);
              const hex = normalizeHex(value);
              if (hex) {
                setWheel(toWheel(hex));
                onChange(hex);
              }
            }}
            onBlur={() => setDraft(color)}
            onKeyDown={event => {
              if (event.key === "Enter" && normalizeHex(draft)) popover.current?.close();
            }} />
        </label>
        <button type="button" className="icon-btn" aria-label="Apply annotation color" title="Apply annotation color"
          onClick={() => popover.current?.close()}><Check aria-hidden="true" /></button>
      </div>
    </dialog>
  </>;
}
