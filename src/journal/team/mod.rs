//! Explicit project sharing. Personal owner devices and team members never
//! inherit each other's privileges. No OS path, raw credential, or automatic
//! reference traversal belongs in the shared history.
use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};

mod access;
pub(super) use access::{
    BROWSER_IDLE_MS, BROWSER_LIMIT_MS, SCHEMA as GRANT_SCHEMA, issue, random_hex,
};
pub(crate) use access::{RejectedAction, RevokedCredential};
mod preview;
pub use preview::{Preview, preview_local};
mod store;
pub(super) use store::execute;
pub(crate) use store::{restore_entry, setup as setup_team_history};

#[derive(
    Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, clap::ValueEnum, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Reader,
    Editor,
}
#[derive(
    Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, clap::ValueEnum, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum MemberKind {
    Person,
    Agent,
}
#[derive(
    Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, clap::ValueEnum, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    Device,
    Browser,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    pub workspace_id: String,
    pub server_id: String,
    pub project_id: String,
    pub grant_id: String,
    pub member: String,
    pub kind: MemberKind,
    pub role: Role,
    pub channel: Channel,
    pub device: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Offer {
    pub grant: Grant,
    pub expires_at_ms: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Invitation {
    pub offer: Offer,
    pub code: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Joined {
    pub grant: Grant,
    pub token: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Packet {
    pub project_id: String,
    pub key: String,
    pub title: String,
    pub source: String,
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Content {
    Evidence {
        packet: Packet,
    },
    Decision {
        title: String,
        summary: String,
        rationale: String,
        status: crate::projects::RecordStatus,
        #[serde(default)]
        supersedes: Option<String>,
        #[serde(default)]
        alternatives: Vec<String>,
        #[serde(default)]
        references: Vec<String>,
        #[serde(default)]
        open_work: Vec<String>,
        #[serde(default)]
        verification: Vec<String>,
    },
    Iteration {
        title: String,
        summary: String,
        #[serde(default)]
        references: Vec<String>,
        #[serde(default)]
        open_work: Vec<String>,
        #[serde(default)]
        verification: Vec<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub project_id: String,
    pub record_id: String,
    pub key: String,
    pub created_at_ms: i64,
    pub author: Grant,
    pub base: Option<String>,
    pub conflict: bool,
    pub resolves: Option<String>,
    pub content: Content,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Summary {
    pub record_id: String,
    pub key: String,
    pub title: String,
    pub kind: String,
    pub member: String,
    pub created_at_ms: i64,
    pub conflict: bool,
    pub unresolved: usize,
    pub status: Option<crate::projects::RecordStatus>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Status,
    List {
        query: Option<String>,
        #[serde(default)]
        offset: usize,
        /// Copy the previous page's snapshot when continuing.
        #[serde(default)]
        snapshot: Option<String>,
    },
    Read {
        key: String,
    },
    /// Read an exact version together with its current, non-conflict head.
    /// Older clients keep using Read, whose wire reply is unchanged.
    ReadWithContext {
        key: String,
    },
    History {
        record_id: String,
        #[serde(default)]
        offset: usize,
        /// Copy the previous page's snapshot when continuing.
        #[serde(default)]
        snapshot: Option<String>,
    },
    Write {
        operation_id: String,
        base: Option<String>,
        resolves: Option<String>,
        content: Box<Content>,
        reviewed: Option<String>,
    },
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub grant: Grant,
    pub action: Action,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    Status {
        grant: Grant,
    },
    List {
        grant: Grant,
        items: Vec<Summary>,
        next_offset: Option<usize>,
        snapshot: String,
    },
    History {
        grant: Grant,
        items: Vec<Summary>,
        next_offset: Option<usize>,
        snapshot: String,
    },
    Read {
        grant: Grant,
        entry: Box<Entry>,
    },
    ReadWithContext {
        grant: Grant,
        entry: Box<Entry>,
        current: Box<Summary>,
        unresolved: bool,
    },
    Written {
        grant: Grant,
        entry: Box<Entry>,
        replayed: bool,
    },
}

impl Reply {
    pub fn grant(&self) -> &Grant {
        match self {
            Self::Status { grant }
            | Self::List { grant, .. }
            | Self::History { grant, .. }
            | Self::Read { grant, .. }
            | Self::ReadWithContext { grant, .. }
            | Self::Written { grant, .. } => grant,
        }
    }
}

pub fn packet_digest(packet: &Packet) -> anyhow::Result<String> {
    Ok(super::digest(&serde_json::to_vec(packet)?))
}
