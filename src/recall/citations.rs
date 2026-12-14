//! Test the references a particular version actually saved, not the related
//! items suggested by search. A reachable source does not prove a claim.
use std::collections::BTreeMap;

use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::{Fetch, Request, Response, clip, scoped_reader, valid_key};
use crate::journal::handoff::read_record;

/// Deliberately do not distinguish another project's citation from a missing
/// one. Abort on authentication, stale publication, transport and storage
/// errors. Legacy 0.9 receivers may also use 404 for an unreadable source;
/// the result only says that it could not be opened here.
#[derive(Debug)]
pub(crate) struct UnavailableHere;

impl std::fmt::Display for UnavailableHere {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("Citation not found in this scope")
    }
}
impl std::error::Error for UnavailableHere {}

#[derive(Debug, Serialize, Deserialize)]
pub struct Report {
    pub project_id: String,
    pub record_key: String,
    pub remote: bool,
    pub opened: usize,
    pub unavailable: usize,
    pub unchecked: usize,
    pub items: Vec<Item>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Item {
    /// One-based position in the saved references array; duplicates are real.
    pub position: usize,
    pub key: Option<String>,
    pub status: Status,
    pub kind: Option<String>,
    pub title: Option<String>,
    pub more_text: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Opened,
    UnavailableHere,
    NeedsWorkspace,
    NotPinned,
    NotACitation,
}

fn inspect(fetch: &mut Fetch<'_>, project: &str, remote: bool, reference: &str) -> Result<Item> {
    let mut item = Item {
        position: 0,
        key: None,
        status: Status::NotACitation,
        kind: None,
        title: None,
        more_text: false,
    };
    // A legacy bare record ID follows the *current* version. Never replace
    // it with a guess about which revision was meant at decision time.
    if reference.len() == 32 && reference.bytes().all(|c| c.is_ascii_hexdigit()) {
        item.status = Status::NotPinned;
        return Ok(item);
    }
    let key = reference
        .strip_prefix("knowledge://git/")
        .map_or_else(|| reference.to_owned(), |id| format!("git:{id}"));
    if !valid_key(&key) {
        return Ok(item);
    }
    item.key = Some(key.clone());
    if !remote && key.starts_with("original:") {
        item.status = Status::NeedsWorkspace;
        return Ok(item);
    }
    match fetch(&Request::Read {
        project: Some(project.to_owned()),
        key,
        offset: 0,
    }) {
        Ok(Response::Evidence {
            hit, next_offset, ..
        }) => {
            item.status = Status::Opened;
            item.kind = Some(clip(&hit.kind, 32));
            item.title = Some(clip(&hit.title, 140));
            item.more_text = next_offset.is_some();
        }
        Ok(_) => bail!("Expected the cited source"),
        Err(e) if e.is::<UnavailableHere>() => item.status = Status::UnavailableHere,
        Err(e) => return Err(e),
    }
    Ok(item)
}

pub(crate) fn check(
    project: &str,
    key: &str,
    remote: bool,
    fetch: &mut Fetch<'_>,
) -> Result<Response> {
    let mut read = scoped_reader(project, fetch);
    let (parent, _) = read_record(&mut read, project, key)?;
    ensure!(
        parent.project_id == project && parent.references.len() <= 32,
        "Expected an in-scope decision or iteration with at most 32 references"
    );
    let mut items = Vec::with_capacity(parent.references.len());
    let mut seen = BTreeMap::<&str, Item>::new();
    for (index, reference) in parent.references.iter().enumerate() {
        let mut row = if let Some(known) = seen.get(reference.as_str()) {
            known.clone()
        } else {
            let item = inspect(&mut read, project, remote, reference)?;
            seen.insert(reference, item.clone());
            item
        };
        row.position = index + 1;
        items.push(row);
    }
    let opened = items.iter().filter(|r| r.status == Status::Opened).count();
    let unavailable = items
        .iter()
        .filter(|r| r.status == Status::UnavailableHere)
        .count();
    let mut report = Report {
        project_id: project.to_owned(),
        record_key: key.to_owned(),
        remote,
        opened,
        unavailable,
        unchecked: items.len() - opened - unavailable,
        items,
    };
    // Long receipt IDs and JSON-escaped titles can otherwise exhaust the
    // agent's response budget. Keys and outcomes take priority over prose.
    if serde_json::to_vec(&report)?.len() > 16 * 1024 - 64 {
        for row in &mut report.items {
            row.title = None;
        }
    }
    Ok(Response::Citations {
        report: Box::new(report),
    })
}
