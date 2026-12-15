import { Hash, X } from "lucide-react";
import { createPortal } from "react-dom";
import { Fragment, useEffect, useLayoutEffect, useMemo, useRef, useState, type ClipboardEvent, type ReactNode } from "react";
import { formulaKey, MathExpression, MathResults, useMarkdownMath, type Formula } from "./markdown-math";
import "./markdown-preview.css";

export type PdfCitation = { documentId: string; versionId: string; page: number };

export function parsePdfCitation(target: string): PdfCitation | undefined {
  const match = /^knowledge:\/\/pdf\/([a-f0-9]{64})\/([a-f0-9]{64})\/([0-9]+)$/i.exec(target);
  if (!match) return;
  const page = Number(match[3]);
  if (page >= 1 && page <= 0xffff_ffff) {
    return { documentId: match[1].toLowerCase(), versionId: match[2].toLowerCase(), page };
  }
}

type FollowCitation = (citation: PdfCitation) => void;
type ReplaceText = (start: number, end: number, text: string) => void;
type SourceText = { text: string; start: number };
type OutlineEntry = { line: number; level: number; title: string };
type PreviewActions = {
  headings: OutlineEntry[];
  follow: FollowCitation; replace?: ReplaceText; remove?: (start: number) => void;
  math: (latex: string, display: boolean, source: string) => ReactNode; focusedStart?: number;
};

const escapeToken = /^\\[!$()[\]#*+\-.\\_`|~<>&=]/;
const plainPunctuation = /[!$()[\]#*+\-.\\_`|~<>&=]/g;
// Longer backtick delimiters allow shorter runs inside an inline code span.
const inlineTokens = /(?<!`)(?<codeDelimiter>`+)(?!`)(?<code>.+?)(?<!`)\k<codeDelimiter>(?!`)|\\(?<escaped>[!$()[\]#*+\-.\\_`|~<>&=])|(?<!\$)\$\$(?<displayMath>(?:\\.|[^$\\])+?)\$\$(?!\$)|(?<!\$)\$(?![\s$])(?<inlineMath>(?:\\.|[^$\\])+?)(?<!\s)\$(?![\d$])|(?<image>!)?\[(?<label>(?:\\.|[^\[\]\\])+)\]\((?<target>[^\s()]+)(?:\s+"[^"]*")?\)|\*\*(?<strongStar>(?:\\.|[^*\\])+)\*\*|__(?<strongUnderscore>(?:\\.|[^_\\])+)__|\*(?<emStar>(?:\\.|[^*\\])+)\*|(?<!\w)_(?<emUnderscore>(?:\\.|[^_\\])+)_(?!\w)|~~(?<strike>(?:\\.|[^~\\])+)~~/dg;

function part(source: SourceText, from = 0, to = source.text.length): SourceText {
  return { text: source.text.slice(from, to), start: source.start + from };
}

function rawBoundary(raw: string, characters: number) {
  let at = 0;
  for (let count = 0; count < characters && at < raw.length; count++) {
    at += escapeToken.test(raw.slice(at)) || raw.codePointAt(at)! > 0xffff ? 2 : 1;
  }
  return at;
}

function replaceRun(source: SourceText, value: string, next: string, replace: ReplaceText) {
  const before = Array.from(value);
  const after = Array.from(next);
  let prefix = 0;
  while (prefix < before.length && before[prefix] === after[prefix]) prefix++;
  let suffix = 0;
  while (suffix < before.length - prefix && suffix < after.length - prefix
    && before.at(-suffix - 1) === after.at(-suffix - 1)) suffix++;
  const start = source.start + rawBoundary(source.text, prefix);
  const end = source.start + rawBoundary(source.text, before.length - suffix);
  replace(start, end, after.slice(prefix, after.length - suffix).join("").replace(plainPunctuation, "\\$&"));
}

function EditableRun({ source, value, replace }: { source: SourceText; value: string; replace: ReplaceText }) {
  const editable = useRef<HTMLSpanElement>(null);
  const composing = useRef(false);

  useLayoutEffect(() => {
    const surface = editable.current;
    if (!surface || composing.current || surface.textContent === value) return;
    const selection = surface.ownerDocument.getSelection();
    let position: [number, number] | undefined;
    if (selection?.anchorNode && selection.focusNode
      && surface.contains(selection.anchorNode) && surface.contains(selection.focusNode)) {
      const range = surface.ownerDocument.createRange();
      range.selectNodeContents(surface);
      range.setEnd(selection.anchorNode, selection.anchorOffset);
      const anchor = range.toString().length;
      range.setEnd(selection.focusNode, selection.focusOffset);
      position = [anchor, range.toString().length];
    }
    surface.textContent = value;
    if (selection && position) {
      const text = surface.firstChild ?? surface;
      selection.setBaseAndExtent(text, Math.min(position[0], value.length), text, Math.min(position[1], value.length));
    }
  }, [value]);

  function commit(surface: HTMLSpanElement) {
    const next = (surface.textContent ?? "").replace(/[\r\n]+/g, " ");
    if (!composing.current && next !== value) replaceRun(source, value, next, replace);
  }

  function paste(event: ClipboardEvent<HTMLSpanElement>) {
    event.preventDefault();
    const surface = event.currentTarget;
    const selection = document.getSelection();
    if (!selection?.rangeCount) return;
    const range = selection.getRangeAt(0);
    if (!surface.contains(range.commonAncestorContainer)) return;
    const inserted = document.createTextNode(event.clipboardData.getData("text/plain").replace(/[\r\n]+/g, " "));
    range.deleteContents();
    range.insertNode(inserted);
    range.setStartAfter(inserted);
    range.collapse(true);
    selection.removeAllRanges();
    selection.addRange(range);
    commit(surface);
  }

  return <span ref={editable} className="markdown-editable" role="textbox" aria-label="Edit rendered text"
    data-edit-start={source.start} contentEditable="plaintext-only" onInput={event => {
      if (!(event.nativeEvent as InputEvent).isComposing) commit(event.currentTarget);
    }}
    onCompositionStart={() => { composing.current = true; }} onCompositionEnd={event => {
      composing.current = false;
      commit(event.currentTarget);
    }}
    onPaste={paste} onDrop={event => event.preventDefault()}
    onKeyDown={event => {
      if ((event.key === "Enter" || event.key === "Escape") && !event.nativeEvent.isComposing) {
        event.preventDefault();
        event.currentTarget.blur();
      }
    }} />;
}

function inline(source: SourceText, actions: PreviewActions, editable: boolean, depth = 0): ReactNode {
  const { text } = source;
  if (depth >= 8) return text;
  if (!text && editable && actions.replace) return [<EditableRun key="text-0" source={source} value="" replace={actions.replace} />];

  const nodes: ReactNode[] = [];
  let end = 0, runStart = 0;
  let value = "";
  function pushText(runEnd: number) {
    if (value || (editable && actions.replace && actions.focusedStart === source.start + runStart)) {
      nodes.push(editable && actions.replace
        ? <EditableRun key={`text-${runStart}`} source={part(source, runStart, runEnd)} value={value} replace={actions.replace} />
        : value);
      value = "";
    }
  }
  // Code, escaped punctuation, and links consume their contents before emphasis is considered.
  for (const match of text.matchAll(inlineTokens)) {
    const start = match.index;
    const groups = match.groups!;
    value += text.slice(end, start);
    end = start + match[0].length;
    if (groups.escaped !== undefined) {
      value += groups.escaped;
      continue;
    }
    pushText(start);
    runStart = end;
    const format = (name: string, edit = editable) => {
      const range = match.indices?.groups?.[name];
      return range && inline(part(source, range[0], range[1]), actions, edit, depth + 1);
    };
    let node: ReactNode;
    if (groups.code !== undefined) node = <code>{groups.code}</code>;
    else if (groups.displayMath !== undefined || groups.inlineMath !== undefined) {
      node = actions.math(groups.displayMath ?? groups.inlineMath, groups.displayMath !== undefined, match[0]);
    }
    else if (groups.target !== undefined) {
      const citation = !groups.image && parsePdfCitation(groups.target);
      const label = format("label", false);
      if (citation) {
        node = <span className="markdown-citation">
          <button type="button" className="markdown-link" title={`Open PDF page ${citation.page}`}
            onClick={() => actions.follow(citation)}>{label}</button>
          {actions.remove && <button type="button" className="markdown-citation-remove" aria-label="Remove citation"
            title="Remove citation" onClick={() => actions.remove?.(source.start + start)}><X size={12} aria-hidden="true" /></button>}
        </span>;
      } else {
        const url = /^https?:\/\//i.test(groups.target) ? groups.target : undefined;
        node = <span className="markdown-reference" title={url}>{label}</span>;
      }
    } else if (groups.strongStar || groups.strongUnderscore) node = <strong>{format(groups.strongStar ? "strongStar" : "strongUnderscore")}</strong>;
    else if (groups.emStar || groups.emUnderscore) node = <em>{format(groups.emStar ? "emStar" : "emUnderscore")}</em>;
    else node = <del>{format("strike")}</del>;
    nodes.push(<Fragment key={start}>{node}</Fragment>);
  }
  value += text.slice(end);
  pushText(text.length);
  return nodes;
}

const fencePattern = /^ {0,3}(`{3,}|~{3,})(.*)$/;
const headingPattern = /^ {0,3}(#{1,6})\s+(.*?)\s*$/d;
const subheadingPattern = /^ {0,3}(={2,}|-{2,})\s*$/;
const rulePattern = /^ {0,3}(?:(?:\*\s*){3,}|(?:-\s*){3,}|(?:_\s*){3,})$/;
const quotePattern = /^ {0,3}> ?/;
const listPattern = /^( {0,3})(?:(\d{1,9})[.)]|[-+*])\s+(.*)$/;
const taskPattern = /^\[([ xX])\]\s+/;
const mathFence = /^ {0,3}\$\$\s*$/;

export function findPdfCitations(text: string) {
  const found = new Map<string, PdfCitation>();
  function collect(line: string, depth = 0) {
    if (depth >= 8) return;
    for (const { groups } of line.matchAll(inlineTokens)) {
      if (!groups) continue;
      if (groups.target && !groups.image) {
        const citation = parsePdfCitation(groups.target);
        if (citation) found.set(`${citation.documentId}/${citation.versionId}/${citation.page}`, citation);
      }
      const styled = groups.strongStar ?? groups.strongUnderscore ?? groups.emStar ?? groups.emUnderscore ?? groups.strike;
      if (styled) collect(styled, depth + 1);
    }
  }
  let fence: { marker: string; depth: number } | undefined;
  for (let line of text.split(/\r?\n/)) {
    let depth = 0;
    while (quotePattern.test(line)) {
      line = line.replace(quotePattern, "");
      depth++;
    }
    if (fence && depth < fence.depth) fence = undefined;
    const marker = fencePattern.exec(line);
    if (marker) {
      if (!fence) fence = { marker: marker[1], depth };
      else if (depth === fence.depth && marker[1].startsWith(fence.marker) && !marker[2].trim()) fence = undefined;
    } else if (!fence) collect(line);
  }
  return found;
}

function trimmed(source: SourceText): SourceText {
  return part(source, source.text.length - source.text.trimStart().length, source.text.trimEnd().length);
}

function tableCells(row: SourceText): SourceText[] {
  const source = trimmed(row);
  const cells: SourceText[] = [];
  let start = 0;
  for (const delimiter of source.text.matchAll(/(?<!\\)\|/g)) {
    if (delimiter.index !== 0) cells.push(trimmed(part(source, start, delimiter.index)));
    start = delimiter.index + 1;
  }
  if (start < source.text.length) cells.push(trimmed(part(source, start)));
  return cells;
}

function tableColumns(lines: SourceText[], at: number): SourceText[] | undefined {
  if (!lines[at].text.includes("|") || !lines[at + 1]) return;
  const columns = tableCells(lines[at + 1]);
  if (columns.length && columns.every(cell => /^:?-{3,}:?$/.test(cell.text))) {
    const header = tableCells(lines[at]);
    if (header.length === columns.length) return header;
  }
}

function renderParagraph(lines: SourceText[], actions: PreviewActions) {
  return <p>{lines.map((part, at) => <Fragment key={at}>
    {at > 0 && " "}{inline(part, actions, true)}
  </Fragment>)}</p>;
}

function renderBlocks(lines: SourceText[], actions: PreviewActions, addSourceLines = false, depth = 0): ReactNode[] {
  if (depth >= 12) return [<p key={0}>{lines.map(line => line.text).join("\n")}</p>];

  const blocks: ReactNode[] = [];
  let index = 0;
  const format = (text: SourceText, editable = true) => inline(text, actions, editable);
  const startsBlock = (at: number) => fencePattern.test(lines[at].text) || headingPattern.test(lines[at].text)
    || rulePattern.test(lines[at].text) || quotePattern.test(lines[at].text) || listPattern.test(lines[at].text)
    || mathFence.test(lines[at].text) || tableColumns(lines, at) !== undefined;

  while (index < lines.length) {
    const start = index++;
    const source = lines[start];
    const { text: line } = source;
    const activeLine = actions.replace && actions.focusedStart !== undefined
      && actions.focusedStart >= source.start && actions.focusedStart <= source.start + line.length;
    if (!line.trim() && !activeLine) continue;

    const fence = fencePattern.exec(line);
    const heading = headingPattern.exec(line);
    const subheading = index < lines.length ? subheadingPattern.exec(lines[index].text) : null;
    const columns = tableColumns(lines, start);
    const list = listPattern.exec(line);
    const mathEnd = mathFence.test(line) ? lines.findIndex((item, at) => at > start && mathFence.test(item.text)) : -1;
    let block: ReactNode;

    if (fence) {
      const contentStart = index;
      while (index < lines.length) {
        const close = fencePattern.exec(lines[index].text);
        if (close && close[1].startsWith(fence[1]) && !close[2].trim()) break;
        index += 1;
      }
      block = <pre tabIndex={0}><code>{lines.slice(contentStart, index).map(item => item.text).join("\n")}</code></pre>;
      if (index < lines.length) index += 1;
    } else if (mathEnd > start) {
      const source = lines.slice(start, mathEnd + 1).map(item => item.text).join("\n");
      const latex = lines.slice(start + 1, mathEnd).map(item => item.text).join("\n");
      block = actions.math(latex, true, source);
      index = mathEnd + 1;
    } else if (heading) {
      const Heading = (["h1", "h2", "h3", "h4", "h5", "h6"] as const)[heading[1].length - 1];
      const start = heading.indices![2][0];
      const length = /\s+#+\s*$/.exec(line.slice(start))?.index ?? line.length - start;
      const title = part(source, start, start + length);
      if (addSourceLines && title.text.trim()) actions.headings.push({ line: index, level: heading[1].length, title: title.text });
      block = <Heading>{format(title)}</Heading>;
    } else if (rulePattern.test(line)) {
      block = <hr />;
    } else if (quotePattern.test(line)) {
      while (index < lines.length && quotePattern.test(lines[index].text)) index += 1;
      block = <blockquote>{renderBlocks(lines.slice(start, index).map(item => part(item, quotePattern.exec(item.text)![0].length)),
        actions, false, depth + 1)}</blockquote>;
    } else if (list) {
      const ordered = list[2] !== undefined;
      const List = ordered ? "ol" : "ul";
      const items: ReactNode[] = [];
      index = start;
      while (index < lines.length) {
        const item = listPattern.exec(lines[index].text);
        if (!item || (item[2] !== undefined) !== ordered || item[1] !== list[1]) break;
        const itemAt = index++;
        const task = taskPattern.exec(item[3]);
        const markerLength = lines[itemAt].text.length - item[3].length;
        const body = part(lines[itemAt], markerLength + (task?.[0].length ?? 0));
        const continuations: SourceText[] = [];
        while (index < lines.length && lines[index].text.startsWith(`${item[1]}  `) && lines[index].text.trim()) {
          continuations.push(part(lines[index++], item[1].length + 2));
        }
        items.push(<li key={itemAt}>
          {task && <input type="checkbox" checked={task[1].toLowerCase() === "x"} disabled aria-label="Task" />}
          {format(body)}
          {continuations.length > 0 && renderBlocks(continuations, actions, false, depth + 1)}
        </li>);
      }
      block = <List start={ordered ? Number(list[2]) : undefined}>{items}</List>;
    } else if (columns) {
      index += 1;
      const rows: ReactNode[] = [];
      while (index < lines.length && lines[index].text.includes("|") && lines[index].text.trim()) {
        const cells = tableCells(lines[index]);
        rows.push(<tr key={index}>{columns.map((_, column) => <td key={column}>{cells[column] && format(cells[column], false)}</td>)}</tr>);
        index += 1;
      }
      block = <div className="markdown-table" tabIndex={0}><table>
        <thead><tr>{columns.map((column, i) => <th scope="col" key={i}>{format(column, false)}</th>)}</tr></thead>
        <tbody>{rows}</tbody>
      </table></div>;
    } else if (subheading) {
      if (addSourceLines) actions.headings.push({ line: start + 1, level: subheading[1][0] === "=" ? 1 : 2, title: source.text });
      index += 1;
      block = subheading[1][0] === "=" ? <h1>{format(source)}</h1> : <h2>{format(source)}</h2>;
    } else {
      while (index < lines.length && lines[index].text.trim() && !startsBlock(index)) index += 1;
      block = renderParagraph(lines.slice(start, index), actions);
    }

    blocks.push(addSourceLines
      ? <div key={start} data-source-start={start + 1} data-source-end={index}>{block}</div>
      : <Fragment key={start}>{block}</Fragment>);
  }

  return blocks;
}

export function MarkdownPreview({ text, line, outlineTarget, onCitation, onReplace, onRemoveCitation }: {
  text: string;
  outlineTarget: HTMLDivElement | null;
  line?: number;
  onCitation: FollowCitation;
  onReplace?: ReplaceText;
  onRemoveCitation?: (start: number) => void;
}) {
  const preview = useRef<HTMLDivElement>(null);
  const [focusedStart, setFocusedStart] = useState<number>();
  const [currentHeading, setCurrentHeading] = useState<number>();
  const { blocks, request, headings } = useMemo(() => {
    let start = 0;
    const lines = text.split("\n").map(line => {
      const source = { start, text: line.endsWith("\r") ? line.slice(0, -1) : line };
      start += line.length + 1;
      return source;
    });
    const formulas = new Map<string, Formula>();
    const actions: PreviewActions = {
      headings: [], follow: onCitation, replace: onReplace, remove: onRemoveCitation, focusedStart,
      math: (latex, display, source) => {
        const formula = { latex: latex.trim(), display };
        formulas.set(formulaKey(formula), formula);
        return <MathExpression formula={formula} source={source} />;
      },
    };
    const visible = renderBlocks(lines, actions, true);
    if (!visible.length && onReplace) {
      const emptyLine = lines.length - 1;
      visible.push(<div key={emptyLine} data-source-start={emptyLine + 1} data-source-end={emptyLine + 1}>
        {renderParagraph([{ text: "", start: text.length }], actions)}
      </div>);
    }
    return { blocks: visible, headings: actions.headings, request: JSON.stringify([...formulas.values()]) };
  }, [text, onCitation, onReplace, onRemoveCitation, focusedStart]);
  const math = useMarkdownMath(request);

  useEffect(() => {
    if (!preview.current || !line) return;
    const block = Array.from(preview.current.children).find(child => {
      const element = child as HTMLElement;
      return Number(element.dataset.sourceStart) <= line && Number(element.dataset.sourceEnd) >= line;
    });
    if (block) preview.current.scrollTop = (block as HTMLElement).offsetTop - 16;
  }, [line]);

  useEffect(() => {
    const pane = preview.current;
    if (!pane || !outlineTarget || headings.length < 2) return;
    const lines = new Set(headings.map(entry => entry.line));
    const targets = Array.from(pane.children).filter((block): block is HTMLElement =>
      block instanceof HTMLElement && lines.has(Number(block.dataset.sourceStart)));
    if (!targets.length) return;
    function followViewport() {
      if (!pane?.clientHeight) return;
      // Use the nearest preceding heading. Read only logarithmically many
      // offsets on scroll, even when a long note contains hundreds of sections.
      let low = 0, high = targets.length;
      while (low + 1 < high) {
        const mid = Math.floor((high + low) / 2);
        if (targets[mid].offsetTop <= pane.scrollTop + 26) low = mid;
        else high = mid;
      }
      setCurrentHeading(Number(targets[low].dataset.sourceStart));
    }
    const observer = new ResizeObserver(followViewport);
    observer.observe(pane);
    observer.observe(targets[0]);
    pane.addEventListener("scroll", followViewport);
    followViewport();
    return () => { observer.disconnect(); pane.removeEventListener("scroll", followViewport); };
  }, [headings, outlineTarget]);

  return <><div ref={preview} className="markdown-preview" role="region" aria-label="Markdown preview" tabIndex={0}
    onFocusCapture={event => {
      const start = (event.target as HTMLElement).dataset.editStart;
      setFocusedStart(start === undefined ? undefined : Number(start));
    }}
    onBlurCapture={event => {
      if (!event.currentTarget.contains(event.relatedTarget)) setFocusedStart(undefined);
    }}>
    <MathResults.Provider value={math}>{blocks}</MathResults.Provider>
  </div>
    {outlineTarget && headings.length > 1 && createPortal(
      <nav className="note-outline" aria-label="On this page">
        <h3>On this page</h3>
        <div>{headings.map(entry => <button key={entry.line} type="button" title={entry.title}
          aria-current={entry.line === currentHeading ? "location" : undefined} data-level={entry.level} onClick={() => {
            const pane = preview.current;
            const target = pane?.querySelector<HTMLElement>(`[data-source-start="${entry.line}"]`);
            if (!pane || !target) return;
            pane.focus({ preventScroll: true });
            pane.scrollTop = Math.max(0, target.offsetTop - 20);
          }}><Hash aria-hidden />{entry.title}</button>)}</div>
      </nav>, outlineTarget)}
  </>;
}
