import type { ProjectRecord } from "./client";
import type { Original } from "./evidence-client";
import "./retained-text.css";

const fields = ["summary", "rationale", "alternatives", "verification", "open_work", "references",
  "revision", "supersedes", "capture", "occurred_on", "created_at"] as const;

export function RecordFields({ record }: { record: ProjectRecord }) {
  return <dl className="recall-record">{fields.map(name => {
    const value = record[name];
    const shown = Array.isArray(value) ? value.filter(v => typeof v === "string").join("\n") : value;
    if (typeof shown !== "string" || !shown) {
      return name === "rationale" && record.kind === "decision"
        ? <div key={name}><dt>Rationale</dt><dd>No rationale was recorded.</dd></div> : null;
    }
    if (name === "references" && Array.isArray(value)) {
      return <div key={name}><dt>References</dt><dd><details>
        <summary>Show {value.length} original {value.length === 1 ? "reference" : "references"}</summary>
        <code>{shown}</code>
      </details></dd></div>;
    }
    return <div key={name}><dt>{name.replaceAll("_", " ")}</dt><dd>{shown}</dd></div>;
  })}</dl>;
}

// Only parse a complete retained decision. Never render remote markup or
// execute a link from an assistant reply, command, annotation or document.
export function RetainedText({ item }: { item: Original }) {
  if (!item.offset && !item.next_offset && (item.kind === "decision" || item.kind === "iteration")) {
    try {
      const row = JSON.parse(item.text);
      if (row?.kind === item.kind && typeof row.summary === "string") {
        return <RecordFields record={row} />;
      }
    } catch { /* Retain the original text if fields changed. */ }
  }
  return <pre tabIndex={0}>{item.text}</pre>;
}
