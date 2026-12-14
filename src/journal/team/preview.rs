//! Explicit, bounded review of ONE local evidence item. No background push,
//! path lookup, related-record expansion, or request to the shared server.
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::path::Path;

use super::{Grant, Packet, Role, packet_digest};
use crate::{
    journal::Journal,
    recall::{self, Request, Response},
};

#[derive(Serialize)]
pub struct Preview {
    pub packet: Packet,
    pub reviewed: String,
}

pub fn preview_local(
    journal: &Journal,
    library: Option<&Path>,
    grant: &Grant,
    key: &str,
) -> Result<Preview> {
    ensure!(
        grant.role == Role::Editor,
        "This team membership is read-only"
    );
    // A standalone capture profile may not have a document library at all.
    let library = if key.starts_with("event:") {
        None
    } else {
        library
    };
    let mut body = String::new();
    let mut offset = 0;
    let mut first = None;
    loop {
        let q = Request::Read {
            project: Some(grant.project_id.clone()),
            key: key.to_owned(),
            offset,
        };
        let answer = recall::execute_local(Some(journal), library, &q, false)?;
        q.validate_response(&answer)?;
        let Response::Evidence {
            hit,
            text,
            offset: at,
            next_offset,
            ..
        } = answer
        else {
            anyhow::bail!("Expected a local evidence item");
        };
        ensure!(
            at == offset
                && hit.project_id.as_deref() == Some(grant.project_id.as_str())
                && hit.key == key,
            "Local source is outside the chosen project"
        );
        first.get_or_insert((hit.title, hit.kind));
        body.push_str(&text);
        ensure!(
            body.len() <= super::store::MAX_EVIDENCE,
            "This source exceeds the sharing limit; write a short, attributed note instead"
        );
        let Some(next) = next_offset else { break };
        ensure!(
            next > offset && next == body.chars().count(),
            "Evidence changed during preview"
        );
        offset = next;
    }
    let (mut title, source) = first.context("No local evidence to share")?;
    if title.len() > 200 {
        title.truncate(title.floor_char_boundary(200));
    }
    let packet = Packet {
        project_id: grant.project_id.clone(),
        key: key.to_owned(),
        title,
        source,
        text: body,
    };
    let reviewed = packet_digest(&packet)?;
    Ok(Preview { packet, reviewed })
}
