use std::path::Path;

use crate::journal::Evidence;

/// A directly observed, successful Trusticanum knowledge lookup. Searching
/// normally should not return the previous question as evidence of its answer.
/// This deliberately does not interpret shell strings, wrappers, or hook text.
pub(super) fn is_lookup(evidence: &Evidence) -> bool {
    if evidence.exit_code != Some(0)
        || evidence.signal.is_some()
        || evidence.spawn_error.is_some()
        || evidence.tool_reported_error
    {
        return false;
    }
    is_lookup_argv(&evidence.argv)
}

pub(super) fn is_lookup_argv(argv: &[String]) -> bool {
    let mut args = argv.iter().map(String::as_str);
    if args.next().and_then(|path| Path::new(path).file_name()) != Some("trusticanum".as_ref()) {
        return false;
    }
    match action(&mut args, false) {
        Some(
            "find" | "query" | "vsearch" | "search" | "timeline" | "resume" | "handoff" | "review",
        ) => true,
        Some("recall") => matches!(
            action(&mut args, false),
            Some("read" | "browse" | "projects" | "originals" | "check")
        ),
        Some("journal") => matches!(action(&mut args, true), Some("list" | "show")),
        _ => false,
    }
}

fn action<'a>(args: &mut impl Iterator<Item = &'a str>, journal: bool) -> Option<&'a str> {
    while let Some(arg) = args.next() {
        match arg {
            "--library" | "--model" | "-L" => {
                args.next()?;
            }
            "--dir" if journal => {
                args.next()?;
            }
            option
                if option.starts_with("--library=")
                    || option.starts_with("--model=")
                    || option.starts_with("-L")
                    || (journal && option.starts_with("--dir=")) => {}
            option if option.starts_with('-') => return None,
            command => return Some(command),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observed(args: &[&str]) -> Evidence {
        Evidence {
            argv: args.iter().map(|arg| (*arg).into()).collect(),
            exit_code: Some(0),
            ..Default::default()
        }
    }

    #[test]
    fn classifies_only_direct_recognized_lookup_commands() {
        for args in [
            &["trusticanum", "find", "--remote", "--all", "a question"][..],
            &[
                "/usr/bin/trusticanum",
                "--library",
                "find",
                "query",
                "retry",
            ],
            &[
                "./trusticanum",
                "--model=local.gguf",
                "-Lnotes",
                "vsearch",
                "word",
            ],
            &["trusticanum", "search", "word"],
            &["trusticanum", "timeline"],
            &["trusticanum", "review", "--all"],
            &["trusticanum", "resume", "--remote"],
            &["trusticanum", "handoff"],
            &["trusticanum", "recall", "-L", "notes", "read", "record:id"],
            &["trusticanum", "recall", "browse"],
            &["trusticanum", "recall", "check", "record:id"],
            &["trusticanum", "recall", "projects"],
            &["trusticanum", "journal", "--dir", "notes", "show", "id"],
            &["trusticanum", "journal", "--dir=notes", "list"],
        ] {
            assert!(is_lookup(&observed(args)), "{args:?}");
        }
        for args in [
            &[][..],
            &["bash", "-c", "trusticanum find --all topic"],
            &["rusty_knowledge", "find", "--all", "a question"],
            &["other-trusticanum", "find"],
            &["trusticanum", "library", "snapshots"],
            &["trusticanum", "recall", "cache"],
            &["trusticanum", "journal", "run", "--", "trusticanum", "find"],
            &["trusticanum", "add", "find"],
            &["trusticanum", "--library", "find"],
            &["trusticanum", "--unknown", "find"],
        ] {
            assert!(!is_lookup(&observed(args)), "{args:?}");
        }
    }

    #[test]
    fn preserves_every_non_successful_attempt() {
        let args = ["trusticanum", "find", "question"];
        for evidence in [
            Evidence {
                exit_code: Some(1),
                ..observed(&args)
            },
            Evidence {
                exit_code: None,
                spawn_error: Some("not_found".into()),
                ..observed(&args)
            },
            Evidence {
                exit_code: None,
                signal: Some(9),
                ..observed(&args)
            },
            Evidence {
                tool_reported_error: true,
                ..observed(&args)
            },
        ] {
            assert!(!is_lookup(&evidence));
        }
    }
}
