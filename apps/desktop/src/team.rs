//! Team credentials are kept in the native profile. The webview only sees a
//! verified grant, the explicitly requested records, or one reviewed packet.
use anyhow::{Result, ensure};
use rusty_knowledge::journal::{
    Journal,
    https::{self, TeamClient, TeamDenied, TeamRejected},
    team::{self, Action, Grant, Offer, Preview, Reply},
};
use tauri::State;

use super::{CommandResult, DesktopState, run_blocking, workspace_browser};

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

#[derive(serde::Serialize)]
pub(super) struct BrowserWorkspace {
    origin: String,
    workspace: String,
    grant_id: String,
}

fn browser_workspace(dir: &std::path::Path) -> Result<Option<BrowserWorkspace>> {
    if !dir.join("journal.sqlite").try_exists()? {
        return Ok(None);
    }
    let journal = Journal::open_read_only(dir)?;
    Ok(journal.team_client()?.map(|c| {
        let destination = c.destination();
        BrowserWorkspace {
            origin: destination.origin.clone(),
            workspace: destination.grant.workspace_id.clone(),
            grant_id: destination.grant.grant_id.clone(),
        }
    }))
}

/// Never creates a profile or requests authentication to display a saved URL.
#[tauri::command]
pub(super) async fn team_browser_workspace() -> CommandResult<Option<BrowserWorkspace>> {
    work(|| browser_workspace(&Journal::default_directory()?)).await
}

#[tauri::command]
pub(super) fn team_review_browser_origin(origin: String) -> CommandResult<String> {
    https::canonical_origin(&origin).map_err(|error| error.to_string())
}

#[tauri::command]
pub(super) async fn team_open_in_browser(
    origin: String,
    grant_id: Option<String>,
) -> CommandResult<()> {
    run_blocking(move || {
        if let Some(grant_id) = grant_id {
            ensure!(
                browser_workspace(&Journal::default_directory()?)?
                    .is_some_and(|known| known.grant_id == grant_id && known.origin == origin),
                "The saved Shared connection changed. Review the current workspace."
            );
        }
        workspace_browser::open(&origin)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_entry_does_not_create_an_owner_or_team_profile() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let profile = temp.path().join("not-started");
        assert!(browser_workspace(&profile)?.is_none());
        assert!(!profile.exists());
        Ok(())
    }

    #[test]
    fn browser_review_rejects_non_https_or_credential_bearing_urls() {
        for invalid in [
            "http://knowledge.example.org",
            "file:///etc/hosts",
            "javascript:alert(1)",
            "https://alice:secret@knowledge.example.org",
            "https://knowledge.example.org/path?key=secret",
            "https://knowledge.example.org#unreviewed",
        ] {
            let error = team_review_browser_origin(invalid.into()).unwrap_err();
            assert!(!error.contains("secret"));
        }
        assert_eq!(
            team_review_browser_origin(" https://WORKSPACE.example.org:443/ ".into()).unwrap(),
            "https://workspace.example.org"
        );
    }
}
