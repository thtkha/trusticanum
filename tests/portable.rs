#![cfg(any(target_os = "linux", target_os = "macos"))]

use anyhow::{Context, Result, ensure};
use lopdf::dictionary;
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use std::process::Command;

use rusty_knowledge::git_evidence::GitPin;
use rusty_knowledge::library::{
    Document, PdfDrawingInput, PdfDrawingKind, PdfHighlightInput, PdfPoint, PdfRect,
};
use rusty_knowledge::portable::{self, GitStatus, Policy, VersionStatus};
use rusty_knowledge::projects::{RecordInput, RecordKind, RecordStatus};
use rusty_knowledge::workspace::Workspace;

fn write_pdf(path: &Path, version: &str) -> Result<()> {
    let mut pdf = lopdf::Document::with_version(version);
    let pages = pdf.new_object_id();
    let font = pdf.add_object(
        dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" },
    );
    let text = pdf.add_object(lopdf::Stream::new(
        dictionary! {},
        b"BT /F1 14 Tf 50 730 Td (A historical finding) Tj ET".to_vec(),
    ));
    let page = pdf.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages, "Contents" => text,
        "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
    });
    pdf.objects.insert(
        pages,
        dictionary! {
            "Type" => "Pages",
            "Kids" => vec![lopdf::Object::Reference(page)],
            "Count" => 1
        }
        .into(),
    );
    let catalog = pdf.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    pdf.trailer.set("Root", catalog);
    pdf.save(path)?;
    Ok(())
}

fn git(path: &Path, args: &[&str]) -> Result<String> {
    let result = Command::new("git")
        .arg("-C")
        .arg(path)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Local Test")
        .env("GIT_COMMITTER_NAME", "Local Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .args(args)
        .output()?;
    ensure!(
        result.status.success(),
        "Fixture Git command failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(String::from_utf8(result.stdout)?.trim().to_owned())
}

fn find_status(preview: &portable::Preview, version: &Document) -> VersionStatus {
    preview
        .versions_detail
        .iter()
        .find(|entry| entry.version_id == version.version_id)
        .expect("listed historical version")
        .status
}

#[test]
fn restores_exact_historical_document_and_git_citations_with_the_source_absent() -> Result<()> {
    let isolated = tempfile::tempdir()?;
    let input = isolated.path().join("input");
    let working = input.join("working");
    fs::create_dir_all(&working)?;
    let source_root = input.join("library");
    let workspace = Workspace::init(&source_root)?;
    let project =
        workspace.create_project_with_directory("Kestrel", "Rehearsal", Some(&working), None)?;
    git(&working, &["init", "-q"])?;
    fs::write(
        working.join("check.txt"),
        "skip no slots\nrequire manifestation\n",
    )?;
    git(&working, &["add", "check.txt"])?;
    git(&working, &["commit", "-qm", "Require manifest"])?;
    let auto_document = workspace.register_file(&working.join("check.txt"), None)?;
    assert_eq!(
        workspace.list_project_documents(&project.id)?[0].id,
        auto_document.id
    );
    let repo = workspace.link_git_repository(&project.id, &working, None)?;
    let pin = workspace.pin_git_evidence(
        &project.id,
        GitPin {
            repository_id: repo.id.clone(),
            revision: None,
            path: Some("check.txt".to_owned()),
            line_start: Some(2),
            line_end: Some(2),
        },
        None,
    )?;
    let commit = workspace.pin_git_evidence(
        &project.id,
        GitPin {
            repository_id: repo.id.clone(),
            revision: None,
            path: None,
            line_start: None,
            line_end: None,
        },
        None,
    )?;
    let git_original = workspace
        .open_git_evidence(&project.id, &pin.reference)?
        .text;
    assert!(
        git_original
            .as_deref()
            .is_some_and(|s| s.contains("require manifestation"))
    );

    let pdf_path = input.join("manual.pdf");
    write_pdf(&pdf_path, "1.5")?;
    let first_bytes = fs::read(&pdf_path)?;
    let original = workspace.import_file(&pdf_path)?;
    let highlight = workspace.create_pdf_highlight(
        &original.id,
        &original.version_id,
        PdfHighlightInput {
            page: 1,
            quote: "Old export rule".into(),
            note: Some("Keep before migration".into()),
            rects: vec![PdfRect {
                x: 0.1,
                y: 0.2,
                width: 0.3,
                height: 0.2,
            }],
            color: "#cc4400".into(),
        },
    )?;
    let drawing = workspace.create_pdf_drawing(
        &original.id,
        &original.version_id,
        PdfDrawingInput {
            page: 1,
            kind: PdfDrawingKind::Line,
            points: vec![PdfPoint { x: 0.1, y: 0.2 }, PdfPoint { x: 0.2, y: 0.3 }],
            color: "#cc4400".into(),
            width: 0.02,
            note: None,
        },
    )?;
    let note = workspace.create_note("Evidence")?;
    let cited = workspace.send_highlight_to_note(
        &original.id,
        &original.version_id,
        &highlight.id,
        &note.id,
        &note.version_id,
    )?;
    let cited_text = workspace.get_note(&cited.id, &cited.version_id)?;
    let current_note = workspace.save_note(
        &cited.id,
        &cited.version_id,
        &format!("{cited_text}\nCheck the historical manifest in this report."),
    )?;
    let original_citations = workspace.note_citations(&cited.id, &cited.version_id)?;
    write_pdf(&pdf_path, "1.6")?;
    let updated = workspace.import_file(&pdf_path)?;
    assert_ne!(original.version_id, updated.version_id);
    workspace.set_project_document(&project.id, &updated.id, true)?;
    workspace.set_project_document(&project.id, &note.id, true)?;
    workspace.add_tag(&note.id, "research evidence")?;
    workspace.add_to_collection(&note.id, "Papers")?;
    workspace.create_collection("Empty")?;

    let revision = pin.revision.clone();
    let record = workspace.record_project(
        &project.id,
        RecordKind::Decision,
        RecordInput {
            title: "Manifest rule".into(),
            summary: "Require old manifest support".into(),
            rationale: "Fallback canonicalization".into(),
            references: vec![pin.reference.clone()],
            revision: Some(revision.clone()),
            status: RecordStatus::Accepted,
            ..Default::default()
        },
        "operator",
    )?;
    // A Git alias pins a retained reference. The local reader does not need
    // to open a checkout or pretend the reference is an archived excerpt.
    let report = rusty_knowledge::recall::execute_local(
        None,
        Some(workspace.root()),
        &rusty_knowledge::recall::Request::CheckCitations {
            project: project.id.clone(),
            key: format!("record:{}", record.version_id),
        },
        false,
    )?;
    let rusty_knowledge::recall::Response::Citations { report } = report else {
        anyhow::bail!("Expected a citation check");
    };
    assert_eq!(report.opened, 1);
    assert_eq!(report.items[0].kind.as_deref(), Some("git"));
    assert_eq!(
        report.items[0].key.as_ref().unwrap(),
        &pin.reference.replace("knowledge://git/", "git:")
    );
    let revised = workspace.record_project(
        &project.id,
        RecordKind::Decision,
        RecordInput {
            record_id: Some(record.id.clone()),
            expected_version_id: Some(record.version_id.clone()),
            title: "Manifest rule clarified".into(),
            summary: "Require old manifest support".into(),
            rationale: "Fallback canonicalization moved".into(),
            references: vec![pin.reference.clone()],
            revision: Some(revision.clone()),
            status: RecordStatus::Accepted,
            ..Default::default()
        },
        "operator",
    )?;
    let iteration = workspace.record_project(
        &project.id,
        RecordKind::Iteration,
        RecordInput {
            title: "Iteration 36".into(),
            summary: "Verified restore with an isolated receiver".into(),
            references: vec![record.id.clone()],
            verification: vec!["manual restore rerun".into()],
            ..Default::default()
        },
        "reviewer",
    )?;

    // Add a 0.8-style archive preference beside a schema-9 canonical library.
    let db = Connection::open(source_root.join("library.sqlite"))?;
    db.execute_batch("CREATE TABLE project_archives(project_id TEXT PRIMARY KEY NOT NULL, archived_at_ms INTEGER NOT NULL)")?;
    db.execute(
        "INSERT INTO project_archives VALUES(?1,1234567)",
        [&project.id],
    )?;
    drop(db);
    let archive = isolated.path().join("approved.lib");
    let policy = Policy {
        originals: vec![],
        git_excerpts: true,
    };
    let review = portable::preview(&source_root, &policy)?;
    assert_eq!(review.source_schema, 9);
    assert_eq!(review.project_titles[&project.id], "Kestrel");
    assert_eq!(review.git_excerpts_preserved, 2);
    let excerpt = review
        .git_detail
        .iter()
        .find(|item| item.reference == pin.reference)
        .context("Git citation included in the review")?;
    assert_eq!(excerpt.status, GitStatus::ExcerptPreserved);
    assert_eq!(excerpt.path.as_deref(), Some("check.txt"));
    assert_eq!(excerpt.line_start, Some(2));
    assert_eq!(excerpt.line_end, Some(2));
    let references_only = portable::preview(&source_root, &Policy::default())?;
    assert!(
        references_only
            .git_detail
            .iter()
            .all(|item| item.status == GitStatus::ReferenceOnly)
    );
    assert_ne!(review.content_sha256, references_only.content_sha256);
    assert_eq!(review.records, 2);
    assert_eq!(review.originals_preserved, 5);
    assert_eq!(portable::export(&source_root, &policy, &archive)?, review);
    assert_eq!(portable::verify(&archive)?, review);
    assert_eq!(
        review.content_sha256,
        format!("{:x}", Sha256::digest(fs::read(&archive)?))
    );
    assert!(portable::export(&source_root, &policy, &archive).is_err());
    let archive_bytes = fs::read(&archive)?;
    assert!(
        !archive_bytes
            .windows(working.as_os_str().len())
            .any(|x| x == working.as_os_str().as_encoded_bytes())
    );

    drop(workspace);
    // Schema 7 had Git pins but no per-repository access_root column. A
    // read-only preview still verifies the exact object within the repository.
    let legacy = Connection::open(source_root.join("library.sqlite"))?;
    legacy.execute_batch(
        "ALTER TABLE project_git_repositories DROP COLUMN access_root;
                          PRAGMA user_version=7;",
    )?;
    drop(legacy);
    let old = portable::preview(&source_root, &policy)?;
    assert_eq!(old.source_schema, 7);
    assert_eq!(old.git_excerpts_preserved, 2);
    // Stand-in for a permanently inaccessible source computer.
    fs::rename(&input, isolated.path().join("source-offline"))?;
    let recovered_root = isolated.path().join("restored");
    assert_eq!(portable::restore(&archive, &recovered_root)?, review);
    assert!(portable::restore(&archive, &recovered_root).is_err());
    let recovered = Workspace::open(&recovered_root)?;
    assert_eq!(recovered.get_project(&project.id)?.working_directory, None);
    let recovered_documents = recovered.list_project_documents(&project.id)?;
    assert_eq!(recovered_documents.len(), 3);
    assert!(
        recovered_documents
            .iter()
            .any(|d| d.id == auto_document.id && d.source_path.is_none() && d.attachment.is_none())
    );
    assert_eq!(recovered.collections()?, ["Empty", "Papers"]);
    assert_eq!(
        recovered.inspect(&cited.id)?.document.tags,
        ["research evidence"]
    );
    assert_eq!(
        recovered.inspect(&cited.id)?.document.version_id,
        current_note.version_id
    );
    assert_eq!(
        recovered.get_note(&cited.id, &cited.version_id)?,
        cited_text
    );
    assert_eq!(
        recovered.note_citations(&cited.id, &cited.version_id)?,
        original_citations
    );
    assert_eq!(
        recovered.read_pdf(&original.id, &original.version_id)?,
        first_bytes
    );
    assert_eq!(
        recovered.pdf_backlinks(&original.id)?[0].version_id,
        original.version_id
    );
    assert_eq!(
        recovered.list_pdf_highlights(&original.id, &original.version_id)?[0],
        highlight
    );
    assert_eq!(
        recovered.list_pdf_drawings(&original.id, &original.version_id)?[0],
        drawing
    );
    assert_eq!(
        recovered.get_project_record(&project.id, &record.id, Some(&record.version_id))?,
        record
    );
    assert_eq!(
        recovered.get_project_record(&project.id, &record.id, None)?,
        revised
    );
    assert_eq!(
        recovered.get_project_record(&project.id, &iteration.id, None)?,
        iteration
    );
    assert_eq!(
        recovered
            .open_git_evidence(&project.id, &pin.reference)?
            .text,
        git_original
    );
    assert_eq!(
        recovered
            .open_git_evidence(&project.id, &commit.reference)?
            .text,
        None
    );
    assert!(
        recovered
            .pin_git_evidence(
                &project.id,
                GitPin {
                    repository_id: repo.id,
                    revision: None,
                    path: None,
                    line_start: None,
                    line_end: None,
                },
                None
            )
            .is_err()
    );
    assert_eq!(
        recovered.search("historical manifest", 5)?.results[0].document_id,
        current_note.id
    );
    assert_eq!(
        recovered
            .search_project(&project.id, "historical manifest", 5)?
            .results[0]
            .document_id,
        current_note.id
    );
    assert!(
        recovered
            .get_project_context(&project.id, "canonicalization", Some(&revision), 5)?
            .records
            .iter()
            .any(|r| r.id == record.id)
    );
    assert!(
        recovered
            .get_project_context(&project.id, "check.txt", None, 5)?
            .records
            .iter()
            .any(|r| r.id == record.id)
    );
    let db = Connection::open(recovered_root.join("library.sqlite"))?;
    assert_eq!(
        db.query_row(
            "SELECT archived_at_ms FROM project_archives WHERE project_id=?1",
            [&project.id],
            |r| r.get::<_, i64>(0)
        )?,
        1234567
    );
    let republished = portable::preview(&recovered_root, &policy)?;
    assert_eq!(republished.git_excerpts_preserved, 2);
    Ok(())
}

#[test]
fn linked_files_are_reference_only_by_default_and_copy_only_exact_approved_versions() -> Result<()>
{
    let isolated = tempfile::tempdir()?;
    let source = isolated.path().join("library");
    let workspace = Workspace::init(&source)?;
    let path = isolated.path().join("linked.md");
    let reference_path = isolated.path().join("report.pdf");
    let private = isolated.path().join("private.md");
    fs::write(&path, "quokka original revision")?;
    fs::write(&private, "do not archive this")?;
    write_pdf(&reference_path, "1.5")?;
    let first = workspace.register_file(&path, None)?;
    let reference = workspace.register_file(&reference_path, None)?;
    let annotation = workspace.create_pdf_highlight(
        &reference.id,
        &reference.version_id,
        PdfHighlightInput {
            page: 1,
            quote: "A historical finding".into(),
            note: None,
            rects: vec![PdfRect {
                x: 0.1,
                y: 0.2,
                width: 0.3,
                height: 0.2,
            }],
            color: "#ff8800".into(),
        },
    )?;
    fs::write(&path, "quokka updated revision")?;
    let current = workspace.refresh_registered_file(&first.id, None)?;
    let hidden = workspace.register_file(&private, None)?;
    let local = portable::review(&source, &Policy::default())?;
    assert_eq!(
        local.linked_paths[&current.id],
        [path.to_string_lossy().to_string()]
    );
    let base = local.preview;
    assert_eq!(base.reference_only, 4);
    let policy = Policy {
        originals: vec![current.id.clone()],
        git_excerpts: false,
    };
    let copied = isolated.path().join("copied.lib");
    let review = portable::export(&source, &policy, &copied)?;
    assert!(
        !fs::read(&copied)?
            .windows(path.as_os_str().len())
            .any(|value| value == path.as_os_str().as_encoded_bytes())
    );
    assert_ne!(review.content_sha256, base.content_sha256);
    assert_eq!(
        find_status(&review, &first),
        VersionStatus::OriginalUnavailable
    );
    assert_eq!(
        find_status(&review, &current),
        VersionStatus::OriginalPreserved
    );
    assert_eq!(find_status(&review, &hidden), VersionStatus::ReferenceOnly);
    let offline = isolated.path().join("copy");
    portable::restore(&copied, &offline)?;
    let recovered = Workspace::open(&offline)?;
    assert_eq!(
        recovered.get_note(&first.id, &current.version_id)?,
        "quokka updated revision"
    );
    assert!(recovered.get_note(&first.id, &first.version_id).is_err());
    assert_eq!(recovered.inspect(&first.id)?.document.source_path, None);
    assert_eq!(recovered.inspect(&hidden.id)?.document.source_path, None);
    assert_eq!(recovered.inspect(&hidden.id)?.document.attachment, None);
    assert!(recovered.get_note(&hidden.id, &hidden.version_id).is_err());
    assert!(recovered.refresh_registered_file(&hidden.id, None).is_err());
    let preview = recovered.read_preview(&first.id, &first.version_id)?;
    assert_eq!(preview[0].text, "quokka original revision");
    assert_eq!(preview[0].line_start, Some(1));
    assert!(
        recovered
            .read_preview(&first.id, &current.version_id)
            .is_err(),
        "ordinary preserved Markdown should continue using the source reader"
    );
    let versions = recovered.inspect(&first.id)?.versions;
    let format = |id| {
        versions
            .iter()
            .find(|v| v.id == id)
            .unwrap()
            .retained_format
            .as_deref()
    };
    assert_eq!(format(first.version_id.as_str()), Some("md"));
    assert_eq!(format(current.version_id.as_str()), None);
    assert_eq!(
        recovered.search("do not archive", 5)?.results[0].document_id,
        hidden.id
    );
    assert!(
        recovered
            .read_pdf(&reference.id, &reference.version_id)
            .is_err()
    );
    assert_eq!(
        recovered.list_pdf_highlights(&reference.id, &reference.version_id)?[0],
        annotation
    );
    let refs = recovered.inspect(&reference.id)?.versions;
    assert_eq!(refs[0].retained_format.as_deref(), Some("pdf"));
    let preview = recovered.read_preview(&reference.id, &reference.version_id)?;
    assert_eq!(preview[0].page, Some(1));
    assert!(preview[0].text.contains("A historical finding"));
    assert!(
        recovered
            .read_preview(&hidden.id, &reference.version_id)
            .is_err(),
        "retained sections must still be looked up through the correct document"
    );
    assert_eq!(fs::read_dir(offline.join("originals"))?.count(), 1);
    // Backing up a restored library does not forget it contains references.
    assert_eq!(
        portable::preview(&offline, &Policy::default())?.reference_only,
        2
    );

    #[cfg(unix)]
    {
        let outside = isolated.path().join("outside.md");
        fs::rename(&path, &outside)?;
        assert_eq!(
            find_status(&portable::preview(&source, &Policy::default())?, &current),
            VersionStatus::OriginalUnavailable,
            "The default preview should flag a missing file before approval"
        );
        std::os::unix::fs::symlink(&outside, &path)?;
        assert_eq!(
            find_status(&portable::preview(&source, &Policy::default())?, &current),
            VersionStatus::OriginalUnavailable
        );
        assert_eq!(
            find_status(&portable::preview(&source, &policy)?, &current),
            VersionStatus::OriginalUnavailable
        );
    }
    Ok(())
}

#[test]
fn detects_tampering_and_structural_mismatches_without_touching_destination() -> Result<()> {
    let isolated = tempfile::tempdir()?;
    let source = isolated.path().join("library");
    let workspace = Workspace::init(&source)?;
    let note = workspace.create_note("Smoke")?;
    let updated = workspace.save_note(&note.id, &note.version_id, "A searchable manifest")?;
    let snapshot = isolated.path().join("snapshot.lib");
    portable::export(&source, &Policy::default(), &snapshot)?;
    let mut bytes = fs::read(&snapshot)?;
    let db = Connection::open(source.join("library.sqlite"))?;
    db.execute("UPDATE sections SET page=4294967296", [])?;
    assert!(portable::preview(&source, &Policy::default()).is_err());
    db.execute("UPDATE sections SET page=NULL,line_start=-1", [])?;
    assert!(portable::preview(&source, &Policy::default()).is_err());
    db.execute("UPDATE sections SET line_start=1", [])?;
    drop(db);
    let footer = bytes.len() - 32;
    bytes[footer] ^= 0x10;
    let broken = isolated.path().join("corrupt.lib");
    fs::write(&broken, bytes)?;
    let destination = isolated.path().join("cannot-restore");
    assert!(
        portable::verify(&broken)
            .unwrap_err()
            .to_string()
            .contains("checksum")
    );
    assert!(portable::restore(&broken, &destination).is_err());
    assert!(!destination.exists());
    let base = fs::read(snapshot)?;
    let db = Connection::open(source.join("library.sqlite"))?;
    let section: String = db.query_row(
        "SELECT id FROM sections WHERE version_id=?1",
        [&updated.version_id],
        |r| r.get(0),
    )?;
    // Even a rehashed archive cannot provide an identifier as a filesystem path.
    let mut unsafe_row = base.clone();
    let at = base
        .windows(section.len())
        .position(|slice| slice == section.as_bytes())
        .context("Section ID exists")?;
    unsafe_row[at..at + 3].copy_from_slice(b"../");
    let checksum = Sha256::digest(&unsafe_row[..footer]);
    unsafe_row[footer..].copy_from_slice(&checksum);
    fs::write(&broken, unsafe_row)?;
    assert!(
        portable::restore(&broken, &destination)
            .unwrap_err()
            .to_string()
            .contains("identifier")
    );
    assert!(!destination.exists());
    fs::write(&broken, &base[..base.len() - 1])?;
    assert!(portable::verify(&broken).is_err());
    let mut trailing = base;
    trailing.push(0);
    fs::write(&broken, trailing)?;
    assert!(
        portable::verify(&broken)
            .unwrap_err()
            .to_string()
            .contains("Trailing")
    );
    assert!(!destination.exists());
    Ok(())
}

#[test]
fn previews_and_recovers_legacy_schema_without_upgrading_the_source() -> Result<()> {
    let isolated = tempfile::tempdir()?;
    let source = isolated.path().join("library");
    let ws = Workspace::init(&source)?;
    let path = isolated.path().join("legacy.pdf");
    write_pdf(&path, "1.5")?;
    let pdf = ws.import_file(&path)?;
    let db = Connection::open(source.join("library.sqlite"))?;
    db.execute_batch(
        "ALTER TABLE pdf_highlights DROP COLUMN color;
         DROP TABLE pdf_drawings;
         DROP TABLE project_documents;
         DROP TABLE project_git_evidence;
         DROP TABLE project_git_repositories;
         DROP TABLE project_record_text;
         DROP TABLE project_record_refs;
         DROP TABLE project_record_versions;
         DROP TABLE project_records;
         DROP TABLE workspace_sessions;
         DROP TABLE projects;
         PRAGMA user_version=3;",
    )?;
    db.execute(
        "INSERT INTO pdf_highlights(version_id,page,rects,quote,note) VALUES (?1,1,?2,'old highlight',NULL)",
        params![pdf.version_id, "[{\"x\":0.1,\"y\":0.2,\"width\":0.3,\"height\":0.2}]"],
    )?;
    let snapshot = isolated.path().join("old.lib");
    assert_eq!(
        portable::export(&source, &Policy::default(), &snapshot)?.source_schema,
        3
    );
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
        3
    );
    let recovered = isolated.path().join("new-library");
    portable::restore(&snapshot, &recovered)?;
    let ws = Workspace::open(&recovered)?;
    assert_eq!(
        ws.list_pdf_highlights(&pdf.id, &pdf.version_id)?[0].color,
        "#ffcf3b"
    );
    Ok(())
}

#[test]
fn rejects_a_snapshot_with_an_unusable_record_clock() -> Result<()> {
    let lab = tempfile::tempdir()?;
    let root = lab.path().join("library");
    let ws = Workspace::init(&root)?;
    let project = ws.create_project("History", "")?;
    ws.record_project(
        &project.id,
        RecordKind::Iteration,
        RecordInput {
            title: "Initial build".into(),
            summary: "Ran tests".into(),
            ..Default::default()
        },
        "operator",
    )?;
    // This export has a valid checksum and matching identities. The calendar
    // date is impossible; importing it must not poison unrelated timelines.
    Connection::open(root.join("library.sqlite"))?.execute(
        "UPDATE project_record_versions SET snapshot=json_set(snapshot,'$.created_at','2026-02-29T01:02:03.123Z')", []
    )?;
    let archive = lab.path().join("invalid.lib");
    portable::export(&root, &Policy::default(), &archive)?;
    assert!(portable::verify(&archive).is_err());
    let destination = lab.path().join("restore");
    assert!(portable::restore(&archive, &destination).is_err());
    assert!(!destination.exists());
    Ok(())
}
