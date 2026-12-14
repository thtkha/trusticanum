//! Public, path-free receipts for exact original bytes in a reviewed publication.
//! A proof is not an attachment, a local file grant or an offsite-backup claim.
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::{Hit, Link, Request};
use crate::portable::VersionStatus;

pub(crate) const PAGE: usize = 20;
pub(crate) const WINDOW: usize = 4;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    pub project_id: String,
    pub document_id: String,
    pub head_sha256: String,
    pub versions: Vec<Version>,
    pub next_offset: Option<usize>,
    pub checked_snapshots: usize,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Version {
    pub version_id: String,
    pub current: bool,
    pub content_sha256: Option<String>,
    /// Always refers to the current publication, even for an older proof.
    pub status: VersionStatus,
    pub proof: Option<Proof>,
    /// Derived after reply validation. Keep the 0.9.3 HTTPS wire unchanged:
    /// its clients strictly reject unknown fields on the original roster.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub availability: Option<Availability>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    RetainedHere,
    RetainedEarlier,
    CheckEarlier,
    ContinueSearch,
    NoVerifiedCopy,
    NoDigest,
}

impl Version {
    fn availability(&self, selected: bool, more: bool) -> Availability {
        match (&self.proof, self.status) {
            (Some(_), VersionStatus::OriginalPreserved) => Availability::RetainedHere,
            (Some(_), _) => Availability::RetainedEarlier,
            (None, _) if self.content_sha256.is_none() => Availability::NoDigest,
            (None, _) if !selected => Availability::CheckEarlier,
            (None, _) if more => Availability::ContinueSearch,
            (None, _) => Availability::NoVerifiedCopy,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proof {
    pub key: String,
    pub snapshot_sha256: String,
    pub created_at_ms: i64,
    pub bytes: u64,
}

pub(crate) fn valid_hash(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|c| c.is_ascii_hexdigit())
}

pub(crate) fn parse_key(key: &str) -> Option<(&str, &str, &str)> {
    let mut ids = key.strip_prefix("original:")?.split(':');
    let (doc, version, snapshot) = (ids.next()?, ids.next()?, ids.next()?);
    (ids.next().is_none() && [doc, version, snapshot].into_iter().all(valid_hash))
        .then_some((doc, version, snapshot))
}

impl Request {
    pub(crate) fn is_original_lookup(&self) -> bool {
        matches!(self, Self::Originals { .. })
            || matches!(self, Self::Read { key, .. } if key.starts_with("original:"))
    }
}

pub(super) fn matches_read(hit: &Hit, next: Option<usize>, related: &[Link]) -> bool {
    if let Some((doc, version, _)) = parse_key(&hit.key) {
        hit.kind == "original"
            && hit.document_id.as_deref() == Some(doc)
            && hit.version_id.as_deref() == Some(version)
            && next.is_none()
            && related.is_empty()
    } else {
        hit.kind != "original"
    }
}

impl Page {
    pub(crate) fn explain(&mut self, request: &Request) {
        let selected = matches!(
            request,
            Request::Originals {
                version_id: Some(_),
                ..
            }
        );
        for version in &mut self.versions {
            version.availability = Some(version.availability(selected, self.next_cursor.is_some()));
        }
    }

    pub(super) fn matches(&self, request: &Request) -> bool {
        let Request::Originals {
            project,
            document_id,
            version_id,
            head_sha256,
            offset,
            cursor,
        } = request
        else {
            return false;
        };
        let latest = VersionStatus::OriginalPreserved;
        let mut ids = BTreeSet::new();
        if self.project_id != *project
            || self.document_id != *document_id
            || !valid_hash(&self.head_sha256)
            || head_sha256.as_ref().is_some_and(|h| h != &self.head_sha256)
            || !(1..=WINDOW).contains(&self.checked_snapshots)
            || self.versions.len() > PAGE
            || self.versions.iter().filter(|v| v.current).count() > 1
        {
            return false;
        }
        if let Some(selected) = version_id {
            if self.versions.len() != 1
                || self.versions[0].version_id != *selected
                || self.next_offset.is_some()
                || self.next_cursor.as_ref().is_some_and(|c| {
                    c.is_empty()
                        || c.len() > 256
                        || Some(c) == cursor.as_ref()
                        || self.versions[0].proof.is_some()
                })
            {
                return false;
            }
        } else if self.next_cursor.is_some()
            || (self.versions.iter().position(|v| v.current) != (*offset == 0).then_some(0))
            || self.checked_snapshots != 1
            || self
                .next_offset
                .is_some_and(|n| self.versions.len() != PAGE || offset.checked_add(PAGE) != Some(n))
        {
            return false;
        }
        self.versions.iter().all(|v| {
            valid_hash(&v.version_id)
                && ids.insert(&v.version_id)
                && v.content_sha256.as_deref().is_none_or(valid_hash)
                && v.availability.is_none_or(|a| {
                    a == v.availability(version_id.is_some(), self.next_cursor.is_some())
                })
                && match &v.proof {
                    Some(proof) => {
                        v.content_sha256.is_some()
                            && proof.created_at_ms >= 0
                            && proof.bytes <= crate::portable::MAX_ORIGINAL_BYTES
                            && (v.status == latest) == (proof.snapshot_sha256 == self.head_sha256)
                            && (version_id.is_some() || v.status == latest)
                            && parse_key(&proof.key)
                                == Some((
                                    document_id.as_str(),
                                    v.version_id.as_str(),
                                    proof.snapshot_sha256.as_str(),
                                ))
                    }
                    None => v.status != latest,
                }
        })
    }
}

/// A human-readable receipt; original bytes never travel in a recall result.
pub(crate) fn evidence(
    project: &str,
    doc: &str,
    version: &Version,
    proof: &Proof,
) -> super::Response {
    let mut hit = super::sources::hit(
        proof.key.clone(),
        Some(project),
        "original",
        "Verified original file",
        "workspace publication",
        "Retained bytes verified on the server · no file downloaded",
    );
    hit.document_id = Some(doc.to_owned());
    hit.version_id = Some(version.version_id.clone());
    hit.timestamp_ms = Some(proof.created_at_ms);
    let text = format!(
        "Verified original · {} bytes\nFile SHA-256: {}\nSnapshot SHA-256: {}\nDocument: {doc}\nVersion: {}\n\nThe retained snapshot contains these exact bytes. This check did not restore files or verify an independent backup.",
        proof.bytes,
        version.content_sha256.as_deref().unwrap_or_default(),
        proof.snapshot_sha256,
        version.version_id
    );
    super::Response::Evidence {
        hit: Box::new(hit),
        text,
        offset: 0,
        next_offset: None,
        related: vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recall::Response;
    use serde_json::{Value, json};

    fn request() -> Request {
        Request::Originals {
            project: "atlas".into(),
            document_id: "a".repeat(64),
            version_id: None,
            head_sha256: Some("b".repeat(64)),
            offset: 0,
            cursor: None,
        }
    }

    fn reply() -> Value {
        let (doc, version, head) = ("a".repeat(64), "c".repeat(64), "b".repeat(64));
        json!({
            "action":"originals", "project_id":"atlas", "document_id":doc, "head_sha256":head,
            "checked_snapshots":1, "versions":[{
                "version_id":version, "current":true, "content_sha256":"d".repeat(64),
                "status":"original_preserved",
                "proof":{"key":format!("original:{doc}:{version}:{head}"),
                         "snapshot_sha256":head, "bytes":412, "created_at_ms":100}
            }]
        })
    }

    fn valid(request: &Request, value: Value) -> bool {
        serde_json::from_value::<Response>(value)
            .is_ok_and(|response| request.validate_response(&response).is_ok())
    }

    #[test]
    fn client_explains_the_validated_receipt_without_changing_the_server_wire() {
        let request = request();
        let mut response: Response = serde_json::from_value(reply()).unwrap();
        request.validate_response(&response).unwrap();
        let wire = serde_json::to_value(&response).unwrap();
        assert!(wire["versions"][0].get("availability").is_none());
        let Response::Originals { page } = &mut response else {
            panic!("expected roster")
        };
        page.explain(&request);
        assert_eq!(
            page.versions[0].availability,
            Some(Availability::RetainedHere)
        );
        request.validate_response(&response).unwrap();
        let mut forged = wire;
        forged["versions"][0]["availability"] = json!("no_verified_copy");
        assert!(!valid(&request, forged));
    }

    #[test]
    fn roster_checks_head_membership_proof_and_limits() {
        let request = request();
        assert!(request.validate().is_ok() && valid(&request, reply()));
        for (path, replacement) in [
            ("/project_id", json!("other")),
            ("/document_id", json!("f".repeat(64))),
            ("/head_sha256", json!("e".repeat(64))),
            ("/checked_snapshots", json!(5)),
            ("/versions/0/current", json!(false)),
            ("/versions/0/content_sha256", json!("not a digest")),
            ("/versions/0/proof", Value::Null),
            (
                "/versions/0/proof/bytes",
                json!(crate::portable::MAX_ORIGINAL_BYTES + 1),
            ),
            ("/versions/0/proof/created_at_ms", json!(-1)),
            ("/versions/0/proof/key", json!("original:wrong")),
            ("/versions/0/proof/snapshot_sha256", json!("f".repeat(64))),
        ] {
            let mut value = reply();
            *value.pointer_mut(path).unwrap() = replacement;
            assert!(!valid(&request, value), "accepted {path}");
        }
        let mut value = reply();
        value["versions"][0]["proof"]["path"] = json!("/local/only");
        assert!(!valid(&request, value));
        let mut value = reply();
        let mut duplicate = value["versions"][0].clone();
        duplicate["current"] = json!(false);
        value["versions"].as_array_mut().unwrap().push(duplicate);
        assert!(!valid(&request, value));
    }

    #[test]
    fn continuation_cannot_change_heads_or_return_a_proof_and_more_work() {
        let mut request = request();
        if let Request::Originals {
            version_id, cursor, ..
        } = &mut request
        {
            *version_id = Some("c".repeat(64));
            *cursor = Some("first".into());
        }
        let mut value = reply();
        value["versions"][0]["status"] = json!("original_unavailable");
        let proof = &mut value["versions"][0]["proof"];
        proof["snapshot_sha256"] = json!("e".repeat(64));
        proof["key"] = json!(format!(
            "original:{}:{}:{}",
            "a".repeat(64),
            "c".repeat(64),
            "e".repeat(64)
        ));
        assert!(valid(&request, value.clone()));
        value["next_cursor"] = json!("second");
        assert!(!valid(&request, value.clone()));
        value["versions"][0]["proof"] = Value::Null;
        assert!(valid(&request, value.clone()));
        value["next_cursor"] = json!("first");
        assert!(!valid(&request, value.clone()));
        value["next_cursor"] = json!("second");
        value["head_sha256"] = json!("f".repeat(64));
        assert!(!valid(&request, value));
    }

    #[test]
    fn original_citations_are_exact_project_scoped_and_not_pageable() {
        let key = reply()["versions"][0]["proof"]["key"]
            .as_str()
            .unwrap()
            .to_owned();
        let read = |key: String, project: Option<&str>, offset| {
            Request::Read {
                key,
                project: project.map(str::to_owned),
                offset,
            }
            .validate()
        };
        assert!(read(key.clone(), Some("atlas"), 0).is_ok());
        assert!(read(key.clone(), None, 0).is_err());
        assert!(read(key.clone(), Some("atlas"), 1).is_err());
        for malformed in [
            key[1..].to_string(),
            format!("{key}:more"),
            format!("{key}a"),
        ] {
            assert!(read(malformed, Some("atlas"), 0).is_err());
        }
    }
}
