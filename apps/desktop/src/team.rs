//! Team credentials are kept in the native profile. The webview only sees a
//! verified grant, the explicitly requested records, or one reviewed packet.
use anyhow::{Result, ensure};
use rusty_knowledge::journal::{
    Journal,
    https::{self, TeamClient, TeamDenied, TeamRejected},
    team::{self, Action, Grant, Offer, Preview, Reply},
};
use tauri::State;

use super::{CommandResult, DesktopState};

async fn work<T: Send + 'static>(
    operation: impl FnOnce() -> Result<T> + Send + 'static,
) -> CommandResult<T> {
    tauri::async_runtime::spawn_blocking(operation)
        .await
        .map_err(|_| "Team operation interrupted".to_owned())?
        .map_err(|e| {
            if e.is::<TeamDenied>() {
                "TEAM_DENIED"
            } else if e.is::<TeamRejected>() {
                "TEAM_REJECTED"
            } else {
                "Team operation could not be completed"
            }
            .to_owned()
        })
}

// Do not clear the local credential on an outage or an invalid write. A
// revoked session cannot silently fall back to another profile or project.
fn authorized<T>(
    expected: Option<&Grant>,
    operation: impl FnOnce(&Journal, &TeamClient) -> Result<T>,
) -> Result<Option<T>> {
    let dir = Journal::default_directory()?;
    if !dir.join("journal.sqlite").try_exists()? {
        return Ok(None);
    }
    let journal = Journal::open_read_only(&dir)?;
    let Some(c) = journal.team_client()? else {
        return Ok(None);
    };
    let grant = &c.destination().grant;
    ensure!(expected.is_none_or(|g| g == grant), TeamDenied);
    let response = operation(&journal, &c);
    if response.as_ref().is_err_and(|e| e.is::<TeamDenied>()) {
        // An older request finishing after a new enrollment cannot clear it.
        if let Ok(device) = Journal::open(&dir) {
            let _ = device.clear_team_credential(&grant.grant_id);
        }
    }
    let value = response?;
    ensure!(
        journal
            .team_client()?
            .is_some_and(|active| &active.destination().grant == grant),
        TeamDenied
    );
    Ok(Some(value))
}

/// Metadata identifies which credential would be forgotten. It never grants
/// access, not even to a previously opened record.
#[tauri::command]
pub(super) async fn team_saved() -> CommandResult<Option<Grant>> {
    work(|| {
        let dir = Journal::default_directory()?;
        if !dir.join("journal.sqlite").try_exists()? {
            return Ok(None);
        }
        Ok(Journal::open_read_only(&dir)?
            .team_client()?
            .map(|c| c.destination().grant.clone()))
    })
    .await
}

#[tauri::command]
pub(super) async fn team_forget(grant: Grant) -> CommandResult<()> {
    work(move || {
        let device = Journal::open(&Journal::default_directory()?)?;
        ensure!(
            device
                .team_client()?
                .is_some_and(|c| c.destination().grant == grant),
            TeamDenied
        );
        device.clear_team_credential(&grant.grant_id)
    })
    .await
}

#[tauri::command]
pub(super) async fn team_session() -> CommandResult<Option<Grant>> {
    work(|| authorized(None, |_, c| Ok(c.status()?.grant.clone()))).await
}

#[tauri::command]
pub(super) async fn team_preview(origin: String, code: String) -> CommandResult<Offer> {
    work(move || https::preview_team(&origin, &code, https::configured_ca().as_deref())).await
}

#[tauri::command]
pub(super) async fn team_claim(
    origin: String,
    code: String,
    expected: Offer,
) -> CommandResult<Grant> {
    work(move || {
        let mut device = Journal::open_or_setup(&Journal::default_directory()?)?;
        device.join_team(&origin, &code, https::configured_ca().as_deref(), &expected)
    })
    .await
}

#[tauri::command]
pub(super) async fn team_request(grant: Grant, action: Action) -> CommandResult<Reply> {
    work(move || {
        authorized(Some(&grant), |_, c| c.request(&grant, action))?.ok_or_else(|| TeamDenied.into())
    })
    .await
}

#[tauri::command]
pub(super) async fn team_logout(grant: Grant) -> CommandResult<()> {
    work(move || {
        let device = Journal::open(&Journal::default_directory()?)?;
        ensure!(
            device
                .team_client()?
                .is_some_and(|c| c.destination().grant == grant),
            TeamDenied
        );
        device.leave_team(&grant.grant_id)
    })
    .await
}

#[tauri::command]
pub(super) async fn team_prepare_evidence(
    state: State<'_, DesktopState>,
    grant: Grant,
    key: String,
) -> CommandResult<Preview> {
    let path = state.library_path()?;
    work(move || {
        authorized(Some(&grant), |device, c| {
            c.status()?;
            let preview = team::preview_local(device, Some(&path), &grant, &key)?;
            c.status()?;
            Ok(preview)
        })?
        .ok_or_else(|| TeamDenied.into())
    })
    .await
}
