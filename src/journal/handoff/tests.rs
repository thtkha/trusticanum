use super::*;
use crate::{projects::RecordInput, recall, workspace::Workspace};

fn store(ws: &Workspace, project: &str, prior: Option<&ProjectRecord>) -> Result<ProjectRecord> {
    ws.record_project(
        project,
        RecordKind::Iteration,
        RecordInput {
            record_id: prior.map(|r| r.id.clone()),
            expected_version_id: prior.map(|r| r.version_id.clone()),
            title: "試".repeat(62),
            // Both the display title and the citation cross page boundaries.
            summary: format!("{}\n{}", "éa".repeat(2100), prior.is_some()),
            ..Default::default()
        },
        "author",
    )
}

#[test]
fn current_version_is_not_implied_by_save_order_or_title() -> Result<()> {
    let lab = tempfile::tempdir()?;
    let ws = Workspace::init(&lab.path().join("library"))?;
    let project = ws.create_project("Design", "")?.id;
    let first = store(&ws, &project, None)?;
    let later = store(&ws, &project, Some(&first))?;
    store(&ws, &ws.create_project("Another", "")?.id, None)?;
    // A portable history can point to an older version. The importer
    // requires a valid pointer, not necessarily the greatest sequence.
    let lib = Library::open(ws.root())?;
    lib.db.execute(
        "UPDATE project_records SET current_version_id=?1 WHERE id=?2",
        [&first.version_id, &first.id],
    )?;
    drop(lib);
    let (_, local) = local_index(ws.root(), &project)?;
    // The local inventory retains the other side's current version but
    // has selected an older snapshot, so treating it as "ahead" is unsafe.
    let mut newer = Index::default();
    newer.insert(&project, later.clone(), true)?;
    assert_eq!(local.compare(&newer, 0)?.diverged, 1);
    assert_eq!(newer.compare(&local, 0)?.diverged, 1);
    for legacy in [false, true] {
        let mut reads = 0;
        let (_, remote) = remote_index(
            &mut |req| {
                let mut answer = recall::execute_local(None, Some(ws.root()), req, false)?;
                if let Response::Browse { items, .. } = &mut answer {
                    assert_eq!(items.len(), 2);
                    assert_eq!(items[0].version_id.as_ref(), Some(&later.version_id));
                    if legacy {
                        for hit in items {
                            hit.record_stamp = None;
                        }
                    }
                }
                if let Response::Evidence { .. } = &answer {
                    reads += 1;
                }
                req.validate_response(&answer)?;
                Ok(answer)
            },
            &project,
        )?;
        assert_eq!(remote.heads[&first.id].version, first.version_id);
        assert_eq!(local.compare(&remote, 0)?.matching, 1);
        assert_eq!(reads, if legacy { 4 } else { 0 });
    }
    Ok(())
}

#[test]
fn incomplete_or_inconsistent_heads_are_never_reported_as_matching() -> Result<()> {
    let lab = tempfile::tempdir()?;
    let ws = Workspace::init(&lab.path().join("library"))?;
    let project = ws.create_project("Work", "")?.id;
    let first = store(&ws, &project, None)?;
    let (_, original) = local_index(ws.root(), &project)?;
    store(&ws, &project, Some(&first))?;
    let (_, local) = local_index(ws.root(), &project)?;
    assert_eq!(local.compare(&original, 0)?.local_ahead, 1);
    for failure in [
        "none",
        "two",
        "mixed",
        "unknown",
        "bad_hash",
        "mismatched_marker",
    ] {
        let result = remote_index(
            &mut |req| {
                let mut reply = recall::execute_local(None, Some(ws.root()), req, false)?;
                if let Response::Browse { items, .. } = &mut reply {
                    match failure {
                        "none" => items[0].record_stamp.as_mut().unwrap().current = false,
                        "two" => items[1].record_stamp.as_mut().unwrap().current = true,
                        "mixed" => items[1].record_stamp = None,
                        "unknown" => {
                            items[1].record_stamp.as_mut().unwrap().record_id = "1".repeat(32)
                        }
                        "bad_hash" => items[1].record_stamp.as_mut().unwrap().sha256 = "no".into(),
                        _ => items.iter_mut().for_each(|i| i.record_stamp = None),
                    }
                } else if let Response::Evidence { related, .. } = &mut reply {
                    for link in related
                        .iter_mut()
                        .filter(|l| l.relation == "latest version")
                    {
                        link.key = format!("record:{}", "9".repeat(32));
                    }
                }
                Ok(reply)
            },
            &project,
        );
        assert!(result.is_err(), "Accepted {failure}");
    }
    let (_, corrupt_history) = remote_index(
        &mut |req| {
            let mut reply = recall::execute_local(None, Some(ws.root()), req, false)?;
            if let Response::Browse { items, .. } = &mut reply {
                items[1].record_stamp.as_mut().unwrap().sha256 = "0".repeat(64);
            }
            Ok(reply)
        },
        &project,
    )?;
    // Matching only the record and version IDs would call this "ahead".
    assert_eq!(original.compare(&corrupt_history, 0)?.diverged, 1);
    Ok(())
}

#[test]
fn inventory_cost_is_one_request_per_twenty_versions_plus_catalog() -> Result<()> {
    let lab = tempfile::tempdir()?;
    let ws = Workspace::init(&lab.path().join("library"))?;
    let project = ws.create_project("Many edits", "")?.id;
    let mut previous = None;
    for _ in 0..45 {
        previous = Some(store(&ws, &project, previous.as_ref())?);
    }
    let mut requests = 0;
    let (_, remote) = remote_index(
        &mut |req| {
            assert!(!matches!(req, Request::Read { .. }));
            requests += 1;
            let response = recall::execute_local(None, Some(ws.root()), req, false)?;
            req.validate_response(&response)?;
            Ok(response)
        },
        &project,
    )?;
    assert_eq!(requests, 4);
    assert_eq!(remote.heads.len(), 1);
    assert_eq!(remote.versions.len(), 45);
    let page = |offset| {
        recall::execute_local(
            None,
            Some(ws.root()),
            &Request::Browse {
                project: project.clone(),
                category: Some(Category::Records),
                offset,
            },
            false,
        )
    };
    assert!(matches!(page(45)?, Response::Browse{items,next_offset: None} if items.is_empty()));
    assert!(page(46).is_err());
    assert!(page(usize::MAX).is_err());
    Ok(())
}

#[test]
fn opening_a_compared_version_rejects_replaced_contents_under_the_same_key() -> Result<()> {
    let lab = tempfile::tempdir()?;
    let ws = Workspace::init(&lab.path().join("library"))?;
    let journal = Journal::init(&lab.path().join("journal"), "lab", vec![])?;
    let project = ws.create_project("Work", "")?.id;
    let mut saved = store(&ws, &project, None)?;
    let (_, local) = local_index(ws.root(), &project)?;
    let row = local.compare(&Index::default(), 0)?.differences.remove(0);
    let read = || {
        open_version(
            &journal,
            ws.root(),
            &project,
            &row.record_id,
            row.local_key.as_ref().unwrap(),
            row.local_sha256.as_ref().unwrap(),
            None,
        )
    };
    assert_eq!(read()?, saved);
    // Saving a new version does not invalidate a retained comparison.
    store(&ws, &project, Some(&saved))?;
    assert_eq!(read()?, saved);
    saved.summary = "Different bytes under the same identity".into();
    let lib = Library::open(ws.root())?;
    lib.db.execute(
        "UPDATE project_record_versions SET snapshot=?1 WHERE id=?2",
        [serde_json::to_string(&saved)?, saved.version_id],
    )?;
    drop(lib);
    assert!(read().is_err());
    Ok(())
}
