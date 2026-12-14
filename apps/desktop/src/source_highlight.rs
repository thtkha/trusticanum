use std::path::Path;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use rusty_knowledge::project_tree::ProjectFilePreview;
use serde::Serialize;
use syntect::highlighting::{Color, HighlightIterator, HighlightState, Highlighter, ThemeSet};
use syntect::parsing::{ParseState, ScopeStack, SyntaxSet};

const MAX_HIGHLIGHT_BYTES: usize = 96 * 1024;
const MAX_LINE_BYTES: usize = 4 * 1024;
const MAX_SPANS: usize = 4_096;
const HIGHLIGHT_TIME: Duration = Duration::from_millis(150);

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(two_face::syntax::extra_newlines);
static THEMES: LazyLock<ThemeSet> = LazyLock::new(ThemeSet::load_defaults);

#[derive(Serialize)]
pub(crate) struct HighlightedPreview {
    #[serde(flatten)]
    preview: ProjectFilePreview,
    highlights: Vec<Highlight>,
}

#[derive(Serialize)]
struct Highlight {
    // UTF-16 offsets match the webview's string indexing, including astral characters.
    start: usize,
    end: usize,
    light: String,
    dark: String,
}

impl HighlightedPreview {
    pub(crate) fn new(path: &Path, preview: ProjectFilePreview) -> Self {
        let highlights = highlight(path, &preview.text).unwrap_or_default();
        Self {
            preview,
            highlights,
        }
    }
}

fn highlight(path: &Path, text: &str) -> Option<Vec<Highlight>> {
    let filename = path.file_name()?.to_str()?;
    let syntaxes = &*SYNTAXES;
    let syntax = syntaxes
        .find_syntax_by_extension(filename)
        .or_else(|| syntaxes.find_syntax_by_extension(path.extension()?.to_str()?))
        .or_else(|| {
            let first = text.lines().next()?;
            (first.len() <= MAX_LINE_BYTES)
                .then(|| syntaxes.find_syntax_by_first_line(first))
                .flatten()
        })?;
    if std::ptr::eq(syntax, syntaxes.find_syntax_plain_text()) {
        return None;
    }

    let light = Highlighter::new(THEMES.themes.get("InspiredGitHub")?);
    let dark = Highlighter::new(THEMES.themes.get("base16-ocean.dark")?);
    let normal = (
        light.get_default().foreground,
        dark.get_default().foreground,
    );
    let mut light_state = HighlightState::new(&light, ScopeStack::new());
    let mut dark_state = HighlightState::new(&dark, ScopeStack::new());
    let mut parser = ParseState::new(syntax);
    let mut highlights: Vec<Highlight> = Vec::new();
    let mut bytes = 0;
    let mut offset = 0;
    let clock = Instant::now();

    for line in text.split_inclusive('\n') {
        bytes += line.len();
        if bytes > MAX_HIGHLIGHT_BYTES
            || line.len() > MAX_LINE_BYTES
            || clock.elapsed() > HIGHLIGHT_TIME
        {
            break;
        }
        let scopes = parser.parse_line(line, syntaxes).ok()?;
        let light_runs = HighlightIterator::new(&mut light_state, &scopes, line, &light);
        let dark_runs = HighlightIterator::new(&mut dark_state, &scopes, line, &dark);
        let line_start = offset;
        for ((light_style, run), (dark_style, _)) in light_runs.zip(dark_runs) {
            let start = offset;
            offset += run.encode_utf16().count();
            let colors = (light_style.foreground, dark_style.foreground);
            if colors == normal {
                continue;
            }
            let (light, dark) = (css_color(colors.0), css_color(colors.1));
            if let Some(previous) = highlights.last_mut().filter(|previous| {
                previous.end == start && previous.light == light && previous.dark == dark
            }) {
                previous.end = offset;
            } else {
                highlights.push(Highlight {
                    start,
                    end: offset,
                    light,
                    dark,
                });
                if highlights.len() == MAX_SPANS {
                    return Some(highlights);
                }
            }
        }
        if offset != line_start + line.encode_utf16().count() {
            return None;
        }
    }
    Some(highlights)
}

fn css_color(color: Color) -> String {
    format!("#{:02x}{:02x}{:02x}", color.r, color.g, color.b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_styles_using_utf16_offsets_without_changing_text() {
        let text = "# 🎉\r\ndef greet():\r\n    return 'Hi'";
        let preview = HighlightedPreview::new(
            Path::new("tools/greet.py"),
            ProjectFilePreview {
                text: text.to_owned(),
                truncated: false,
            },
        );
        assert_eq!(preview.preview.text, text);
        let source: Vec<_> = text.encode_utf16().collect();
        let keyword = preview
            .highlights
            .iter()
            .find(|span| span.start == 6)
            .unwrap();
        assert_eq!(
            String::from_utf16(&source[keyword.start..keyword.end]).unwrap(),
            "def"
        );
        assert_ne!(keyword.light, keyword.dark);
        assert!(
            preview
                .highlights
                .windows(2)
                .all(|pair| pair[0].end <= pair[1].start)
        );
    }

    #[test]
    fn recognizes_project_languages_and_falls_back_to_plain_text() {
        for (path, text) in [
            ("main.rs", "fn main() { let x = 1; }\n"),
            ("Cargo.toml", "[package]\nname = \"demo\"\n"),
            ("view.tsx", "export const status: number = 1;\n"),
            ("Dockerfile", "FROM scratch\n"),
            ("tool", "#!/bin/bash\nif true; then echo ready; fi\n"),
        ] {
            assert!(
                !highlight(Path::new(path), text).unwrap().is_empty(),
                "{path}"
            );
        }
        assert!(highlight(Path::new("notes.unknown"), "Read me.").is_none());
        let long = "a".repeat(MAX_LINE_BYTES + 1);
        assert!(highlight(Path::new("large.py"), &long).unwrap().is_empty());
    }
}
