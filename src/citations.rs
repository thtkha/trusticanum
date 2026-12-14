use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::library::{Document, Library};
use crate::workspace::Workspace;

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CitationTarget {
    Page { page: u32 },
    Highlight { highlight_id: String },
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct NoteCitation {
    pub start: usize,
    pub end: usize,
    pub document_id: String,
    pub version_id: String,
    pub page: u32,
}

impl Workspace {
    pub fn compose_citation(
        &self,
        pdf_id: &str,
        version_id: &str,
        target: CitationTarget,
        content: &str,
    ) -> Result<String> {
        ensure!(
            content.len() <= 2 * 1024 * 1024,
            "Markdown exceeds the 2 MiB limit"
        );
        self.read(|library| compose(library, pdf_id, version_id, target, content))
    }

    pub fn cite_pdf_page(
        &self,
        pdf_id: &str,
        version_id: &str,
        page: u32,
        note_id: &str,
        expected_version_id: &str,
    ) -> Result<Document> {
        self.save_citation(
            pdf_id,
            version_id,
            CitationTarget::Page { page },
            note_id,
            expected_version_id,
        )
    }

    pub fn send_highlight_to_note(
        &self,
        pdf_id: &str,
        version_id: &str,
        highlight_id: &str,
        note_id: &str,
        expected_version_id: &str,
    ) -> Result<Document> {
        self.save_citation(
            pdf_id,
            version_id,
            CitationTarget::Highlight {
                highlight_id: highlight_id.into(),
            },
            note_id,
            expected_version_id,
        )
    }

    pub fn note_citations(&self, note_id: &str, version_id: &str) -> Result<Vec<NoteCitation>> {
        Ok(note_citations(&self.get_note(note_id, version_id)?))
    }

    pub fn remove_note_citation(
        &self,
        note_id: &str,
        expected_version_id: &str,
        citation_start: usize,
    ) -> Result<Document> {
        self.write(|library| {
            let content = library.read_note(note_id, expected_version_id)?;
            let updated = remove_citation_from_draft(&content, citation_start)?;
            library.save_note(note_id, expected_version_id, &updated)
        })
    }

    fn save_citation(
        &self,
        pdf_id: &str,
        version_id: &str,
        target: CitationTarget,
        note_id: &str,
        expected_version_id: &str,
    ) -> Result<Document> {
        self.write(|library| {
            let content = library.read_note(note_id, expected_version_id)?;
            let updated = compose(library, pdf_id, version_id, target, &content)?;
            library.save_note(note_id, expected_version_id, &updated)
        })
    }
}

pub fn remove_citation_from_draft(content: &str, citation_start: usize) -> Result<String> {
    ensure!(
        content.len() <= 2 * 1024 * 1024,
        "Markdown exceeds the 2 MiB limit"
    );
    let citation = note_citations(content)
        .into_iter()
        .find(|citation| citation.start == citation_start)
        .context("The citation is no longer at this position in the note")?;
    let mut updated = content.to_owned();
    updated.replace_range(citation.start..citation.end, "");
    Ok(updated)
}

pub(crate) fn note_citations(content: &str) -> Vec<NoteCitation> {
    let mut citations = Vec::new();
    let mut fence: Option<(usize, &str)> = None;
    let mut offset = 0;
    for raw in content.split_inclusive('\n') {
        let line = raw.trim_end_matches(['\r', '\n']);
        let (body, depth) = strip_quote_prefix(line);
        if fence.is_some_and(|(level, _)| depth < level) {
            fence = None;
        }
        if let Some((marker, suffix)) = fence_marker(body) {
            match fence {
                None => fence = Some((depth, marker)),
                Some((level, opening))
                    if level == depth
                        && marker.starts_with(opening)
                        && suffix.trim().is_empty() =>
                {
                    fence = None;
                }
                Some(_) => {}
            }
        } else if fence.is_none() {
            collect_inline_citations(body, offset + line.len() - body.len(), &mut citations);
        }
        offset += raw.len();
    }
    citations
}

fn strip_quote_prefix(mut line: &str) -> (&str, usize) {
    let mut depth = 0;
    loop {
        let trimmed = line.trim_start_matches(' ');
        if line.len() - trimmed.len() > 3 {
            break;
        }
        let Some(quoted) = trimmed.strip_prefix('>') else {
            break;
        };
        line = quoted.strip_prefix(' ').unwrap_or(quoted);
        depth += 1;
    }
    (line, depth)
}

fn collect_inline_citations(line: &str, offset: usize, citations: &mut Vec<NoteCitation>) {
    let bytes = line.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b'`' => {
                let width = bytes[at..].iter().take_while(|&&byte| byte == b'`').count();
                at += width;
                if let Some(close) = closing_backticks(&bytes[at..], width) {
                    at += close;
                }
            }
            b'[' | b'!' => {
                let image = bytes[at] == b'!';
                let label = at + usize::from(image);
                if let Some((target, end)) = markdown_link(line, label) {
                    if !image && let Some((document_id, version_id, page)) = citation_target(target)
                    {
                        citations.push(NoteCitation {
                            start: offset + at,
                            end: offset + end,
                            document_id: document_id.to_ascii_lowercase(),
                            version_id: version_id.to_ascii_lowercase(),
                            page,
                        });
                    }
                    at = end;
                } else {
                    at += 1;
                }
            }
            _ => at += 1,
        }
    }
}

fn closing_backticks(bytes: &[u8], width: usize) -> Option<usize> {
    let mut at = 0;
    while let Some(open) = bytes[at..].iter().position(|&byte| byte == b'`') {
        at += open;
        let count = bytes[at..].iter().take_while(|&&byte| byte == b'`').count();
        at += count;
        if count == width {
            return Some(at);
        }
    }
    None
}

fn markdown_link(line: &str, open: usize) -> Option<(&str, usize)> {
    let bytes = line.as_bytes();
    if bytes.get(open) != Some(&b'[') {
        return None;
    }
    let mut close = open + 1;
    loop {
        match *bytes.get(close)? {
            b']' => break,
            b'[' => return None,
            b'\\' => close += 2,
            _ => close += 1,
        }
    }
    if close == open + 1 || bytes.get(close + 1) != Some(&b'(') {
        return None;
    }
    let start = close + 2;
    let remainder = &line[start..];
    let end = remainder.find(|ch: char| ch.is_whitespace() || ch == '(' || ch == ')')?;
    let target = &remainder[..end];
    let suffix = &remainder[end..];
    if suffix.starts_with(')') {
        return Some((target, start + end + 1));
    }
    let title = suffix.trim_start().strip_prefix('"')?;
    let close = title.find('"')?;
    title[close + 1..]
        .starts_with(')')
        .then_some((target, line.len() - title.len() + close + 2))
}

fn citation_target(target: &str) -> Option<(&str, &str, u32)> {
    let (scheme, tail) = target.split_at_checked("knowledge://pdf/".len())?;
    if !scheme.eq_ignore_ascii_case("knowledge://pdf/") {
        return None;
    }
    let (document_id, tail) = tail.split_once('/')?;
    let (version_id, page) = tail.split_once('/')?;
    if [document_id, version_id]
        .iter()
        .any(|id| id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()))
        || !page.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let page = page.parse().ok()?;
    (page > 0).then_some((document_id, version_id, page))
}

fn compose(
    library: &Library,
    document_id: &str,
    version_id: &str,
    target: CitationTarget,
    content: &str,
) -> Result<String> {
    let document = library.document(document_id)?;
    let (page, highlight) = match target {
        CitationTarget::Page { page } => {
            library.verify_pdf_page(document_id, version_id, page)?;
            (page, None)
        }
        CitationTarget::Highlight { highlight_id } => {
            let highlight = library
                .list_pdf_highlights(document_id, version_id)?
                .into_iter()
                .find(|item| item.id == highlight_id)
                .context("PDF highlight not found in the requested version")?;
            (highlight.page, Some(highlight))
        }
    };
    let title = escape_text(&document.title.replace(['\r', '\n'], " "));
    let url = format!("knowledge://pdf/{document_id}/{version_id}/{page}");
    let citation = format!("[{title}, p. {page}]({url})");
    let Some(highlight) = highlight else {
        return Ok(insert_block(content, &citation, &format!("]({url})")));
    };
    let quote = escape_text(&highlight.quote);
    let mut block = quote
        .split('\n')
        .map(|line| {
            if line.is_empty() {
                ">".to_owned()
            } else {
                format!("> {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    if let Some(comment) = highlight
        .note
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        block.push_str("\n\n**Comment** — ");
        block.push_str(&escape_text(comment));
    }
    block.push_str("\n\n");
    block.push_str(&citation);
    Ok(insert_block(content, &block, &block))
}

fn escape_text(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut escaped = String::new();
    for (line_number, line) in normalized.split('\n').enumerate() {
        if line_number > 0 {
            escaped.push('\n');
        }
        let leading = line.len() - line.trim_start_matches([' ', '\t']).len();
        let digit_end = leading
            + line[leading..]
                .bytes()
                .take_while(u8::is_ascii_digit)
                .count();
        for (index, ch) in line.char_indices() {
            let starts_block = index == leading && matches!(ch, '+' | '#' | '-');
            let starts_list = index == digit_end
                && digit_end > leading
                && matches!(ch, '.' | ')')
                && matches!(line.as_bytes().get(index + 1), Some(b' ' | b'\t'));
            if "\\`*_[]~|<>&=".contains(ch) || starts_block || starts_list {
                escaped.push('\\');
            }
            escaped.push(ch);
        }
    }
    escaped
}

fn fence_marker(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let first = trimmed.as_bytes().first()?;
    if !matches!(first, b'`' | b'~') {
        return None;
    }
    let count = trimmed.bytes().take_while(|byte| byte == first).count();
    (count >= 3).then(|| trimmed.split_at(count))
}

fn insert_block(content: &str, block: &str, duplicate: &str) -> String {
    let mut open: Option<(usize, &str)> = None;
    let mut normal_start = 0;
    let mut offset = 0;
    for line in content.split_inclusive('\n') {
        if let Some((marker, suffix)) = fence_marker(line) {
            if let Some((_, opening)) = open {
                if marker.starts_with(opening) && suffix.trim().is_empty() {
                    open = None;
                    normal_start = offset + line.len();
                }
            } else {
                if content[normal_start..offset]
                    .replace("\r\n", "\n")
                    .contains(duplicate)
                {
                    return content.to_owned();
                }
                open = Some((offset, marker));
            }
        }
        offset += line.len();
    }
    if open.is_none()
        && content[normal_start..]
            .replace("\r\n", "\n")
            .contains(duplicate)
    {
        return content.to_owned();
    }
    let split = open.map_or(content.len(), |(offset, _)| offset);
    let (before, after) = content.split_at(split);
    let separator = if before.is_empty()
        || before
            .strip_suffix('\n')
            .is_some_and(|tail| tail.trim_end_matches('\r').ends_with('\n'))
    {
        ""
    } else if before.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    let trailing = if after.is_empty() { "" } else { "\n" };
    format!("{before}{separator}{block}\n{trailing}{after}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn citations_remain_outside_open_fences_and_deduplicate() {
        let block = "[Paper, p. 1](knowledge://pdf/id/version/1)";
        let existing = format!("Draft\r\n\r\n~~~text\r\n{block}");
        let result = insert_block(&existing, block, block);
        assert_eq!(
            result,
            format!("Draft\r\n\r\n{block}\n\n~~~text\r\n{block}")
        );
        assert_eq!(insert_block(&result, block, block), result);
    }

    #[test]
    fn quoted_markdown_is_preserved_as_literal_text() {
        assert_eq!(
            escape_text("1. `x`\r\n- [fake](link)\n**x** & <y>"),
            "1\\. \\`x\\`\n\\- \\[fake\\](link)\n\\*\\*x\\*\\* \\& \\<y\\>"
        );
    }

    #[test]
    fn removes_one_occurrence_preserving_unicode_and_markdown_bytes() -> Result<()> {
        let target = format!("knowledge://pdf/{}/{}/2", "A".repeat(64), "b".repeat(64));
        let link = format!(r#"[See \[page\]]({target} "evidence")"#);
        let previous = format!(
            "🧪 first {link}; again **{link}**.\r\n\r\n````md\r\n{link}\r\n````\r\n`{link}`; !{link}; \\{link}\r\n> {link}\r\n"
        );
        let citations = note_citations(&previous);
        assert_eq!(citations.len(), 3);
        assert_eq!(citations[0].document_id, "a".repeat(64));
        assert_eq!(citations[1].page, 2);
        let selected = &citations[1];
        assert_eq!(&previous[selected.start..selected.end], link);
        assert_eq!(
            remove_citation_from_draft(&previous, selected.start)?,
            previous.replacen(&format!("**{link}**"), "****", 1)
        );
        assert!(remove_citation_from_draft(&previous, selected.start + 1).is_err());
        assert!(remove_citation_from_draft(&previous, 1).is_err());
        Ok(())
    }

    #[test]
    fn removal_saves_a_version_and_rejects_an_old_draft_position() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let workspace = Workspace::init(temp.path())?;
        let note = workspace.create_note("Draft note")?;
        let target = format!("knowledge://pdf/{}/{}/1", "a".repeat(64), "b".repeat(64));
        let link = format!("[Evidence]({target})");
        let content = format!("Intro\n\n> Passage\n\n{link}\n");
        let saved = workspace.save_note(&note.id, &note.version_id, &content)?;
        let citations = workspace.note_citations(&note.id, &saved.version_id)?;
        let updated =
            workspace.remove_note_citation(&note.id, &saved.version_id, citations[0].start)?;
        assert_eq!(workspace.get_note(&note.id, &saved.version_id)?, content);
        assert_eq!(
            workspace.get_note(&note.id, &updated.version_id)?,
            "Intro\n\n> Passage\n\n\n"
        );
        assert!(
            workspace
                .note_citations(&note.id, &updated.version_id)?
                .is_empty()
        );
        assert!(
            workspace
                .remove_note_citation(&note.id, &saved.version_id, citations[0].start)
                .is_err()
        );
        Ok(())
    }
}
