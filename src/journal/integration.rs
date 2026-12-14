//! Inspect and configure Trusticanum's managed Codex connector without invoking Codex.
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};

use super::{Journal, capture::routes, has_setup};

pub mod claude;
mod hook;
pub use hook::hook;

const CODEX_EVENTS: [(&str, Option<&str>); 4] = [
    ("UserPromptSubmit", None),
    ("PostToolUse", Some("^(Bash|apply_patch)$")),
    ("Stop", None),
    ("Interrupt", None),
];
const MAX_CONFIG_BYTES: u64 = 2 * 1024 * 1024;
pub(super) const DEVICE_MARKER: &str = "TRUSTICANUM_CODEX_CAPTURE";
pub(super) const CLAUDE_DEVICE_MARKER: &str = "TRUSTICANUM_CLAUDE_CAPTURE";

const CODEX: Connector = Connector {
    name: "Codex",
    executable: "codex",
    home_var: "CODEX_HOME",
    home_basename: ".codex",
    config: "hooks.json",
    hook: "codex-hook",
    marker: DEVICE_MARKER,
    events: &CODEX_EVENTS,
};

struct Connector {
    name: &'static str,
    executable: &'static str,
    home_var: &'static str,
    home_basename: &'static str,
    config: &'static str,
    hook: &'static str,
    marker: &'static str,
    events: &'static [(&'static str, Option<&'static str>)],
}

#[derive(Debug, Serialize)]
pub struct IntegrationStatus {
    /// The assistant executable was found on this process's absolute PATH.
    pub detected: bool,
    /// All managed definitions are present and point to a usable executable.
    /// This does not imply that the assistant has trusted or run them.
    pub installed: bool,
    /// Last inserted event delivered through a marked local hook, if observed.
    pub last_event_ms: Option<i64>,
    pub problem: Option<&'static str>,
}

pub fn inspect(journal: &Journal) -> IntegrationStatus {
    inspect_connector(
        journal,
        &CODEX,
        "Can't read the Codex hook settings safely. Review your user hooks.json.",
        || {
            if !has_setup(&journal.db)? {
                return Ok(None);
            }
            Ok(journal.db.query_row(
                "SELECT codex_last_event_ms FROM activity_settings WHERE singleton=1",
                [],
                |row| row.get(0),
            )?)
        },
    )
}

pub fn install(journal: &Journal, executable_path: &Path) -> Result<()> {
    let registration = Registration::new(journal, &CODEX)?;
    let command = registration.command(executable_path)?;
    let home = connector_home(journal, &CODEX, true)?.context("Codex home was not created")?;
    update_config(&home, &registration, Some(&command), |changed| {
        if changed {
            journal.db.execute(
                "UPDATE activity_settings SET codex_last_event_ms=NULL WHERE singleton=1",
                [],
            )?;
        }
        journal.set_codex_enabled(true)
    })
}

pub fn uninstall(journal: &Journal) -> Result<()> {
    // Refuse to capture even if an externally edited file prevents removal.
    journal.set_codex_enabled(false)?;
    let registration = Registration::new(journal, &CODEX)?;
    if let Some(home) = connector_home(journal, &CODEX, false)? {
        update_config(&home, &registration, None, |_| {
            journal.set_codex_enabled(false)
        })?;
    }
    Ok(())
}

pub fn preview(journal: &Journal, executable_path: &Path) -> Result<Value> {
    preview_connector(journal, &CODEX, executable_path)
}

fn inspect_connector(
    journal: &Journal,
    connector: &'static Connector,
    config_problem: &'static str,
    last_observed: impl FnOnce() -> Result<Option<i64>>,
) -> IntegrationStatus {
    let detected = std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path)
            .any(|dir| dir.is_absolute() && executable(&dir.join(connector.executable)))
    });
    let mut status = IntegrationStatus {
        detected,
        installed: false,
        last_event_ms: None,
        problem: None,
    };
    match (|| -> Result<Option<&'static str>> {
        let Some(home) = connector_home(journal, connector, false)? else {
            return Ok(None);
        };
        let Some(bytes) = read_config(&home.join(connector.config))? else {
            return Ok(None);
        };
        let document = serde_json::from_slice::<UniqueValue>(&bytes)?.0;
        if connector.marker == CLAUDE_DEVICE_MARKER
            && document.get("disableAllHooks").and_then(Value::as_bool) == Some(true)
        {
            return Ok(Some("This assistant's user settings disable all hooks."));
        }
        let registration = Registration::new(journal, connector)?;
        let (installed, problem) = registration.inspect_config(&document)?;
        status.installed = installed;
        Ok(problem)
    })() {
        Ok(problem) => status.problem = problem,
        Err(_) => status.problem = Some(config_problem),
    }
    if status.installed {
        match last_observed() {
            Ok(last) => status.last_event_ms = last,
            Err(_) => status.problem = Some("Can't read the last local capture time."),
        }
    }
    status
}

fn preview_connector(
    journal: &Journal,
    connector: &'static Connector,
    executable_path: &Path,
) -> Result<Value> {
    let registration = Registration::new(journal, connector)?;
    let command = registration.command(executable_path)?;
    let mut document = json!({});
    registration.edit(&mut document, Some(&command))?;
    Ok(document)
}

struct Registration {
    connector: &'static Connector,
    // Identify this journal's managed handlers even when the binary has moved.
    prefix: String,
    suffix: String,
}

impl Registration {
    fn new(journal: &Journal, connector: &'static Connector) -> Result<Self> {
        ensure!(cfg!(unix), "Hook installation requires a POSIX shell");
        let device = journal.device_id();
        ensure!(
            device.len() == 32 && device.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid journal device identifier"
        );
        let prefix = format!("{}={device} ", connector.marker);
        let suffix = format!(
            " journal --dir {} {}",
            shell_word(&journal.dir)?,
            connector.hook
        );
        Ok(Self {
            connector,
            prefix,
            suffix,
        })
    }

    fn command(&self, executable_path: &Path) -> Result<String> {
        ensure!(
            executable(executable_path),
            "use an absolute, executable Trusticanum CLI path"
        );
        Ok(format!(
            "{}{}{}",
            self.prefix,
            shell_word(executable_path)?,
            self.suffix
        ))
    }

    fn target(&self, handler: &Value) -> Option<PathBuf> {
        if handler.get("type").and_then(Value::as_str) != Some("command") {
            return None;
        }
        let word = handler
            .get("command")?
            .as_str()?
            .strip_prefix(&self.prefix)?
            .strip_suffix(&self.suffix)?
            .strip_prefix('\'')?
            .strip_suffix('\'')?;
        if !word.starts_with('/') || !word.split("'\\''").all(|part| !part.contains('\'')) {
            return None;
        }
        Some(PathBuf::from(word.replace("'\\''", "'")))
    }

    fn inspect_config(&self, document: &Value) -> Result<(bool, Option<&'static str>)> {
        let root = document
            .as_object()
            .context("hook configuration must be an object")?;
        let Some(hooks) = root.get("hooks") else {
            return Ok((false, None));
        };
        let hooks = hooks.as_object().context("hooks must be an object")?;
        validate_hooks(hooks)?;
        let mut common = None;
        let mut seen = 0;
        let mut complete = true;
        let incomplete = "Some Trusticanum hook definitions are missing or have changed. Reinstall the integration.";
        for &(event, matcher) in self.connector.events {
            let mut matching_targets = 0;
            for group in hooks
                .get(event)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                // The config structure was checked before inspecting any group.
                for handler in group["hooks"].as_array().expect("group validated") {
                    if let Some(target) = self.target(handler) {
                        seen += 1;
                        if !executable(&target) {
                            return Ok((
                                false,
                                Some(
                                    "The capture executable has moved or isn't executable. Reinstall the integration.",
                                ),
                            ));
                        }
                        if group.get("matcher").and_then(Value::as_str) != matcher
                            || handler.get("timeout").and_then(Value::as_u64) != Some(3)
                            || handler.get("async").and_then(Value::as_bool) == Some(true)
                            || handler.get("asyncRewake").and_then(Value::as_bool) == Some(true)
                            || common.as_ref().is_some_and(|previous| previous != &target)
                        {
                            return Ok((false, Some(incomplete)));
                        }
                        common = Some(target);
                        matching_targets += 1;
                    }
                }
            }
            complete &= matching_targets == 1;
        }
        Ok((complete, (seen > 0 && !complete).then_some(incomplete)))
    }

    fn edit(&self, document: &mut Value, command: Option<&str>) -> Result<()> {
        let root = document
            .as_object_mut()
            .context("hook configuration must be an object")?;
        if !root.contains_key("hooks") && command.is_none() {
            return Ok(());
        }
        let hooks = root
            .entry("hooks".to_owned())
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .context("hooks must be an object")?;
        validate_hooks(hooks)?;

        for &(event, matcher) in self.connector.events {
            if let Some(groups) = hooks.get_mut(event).and_then(Value::as_array_mut) {
                groups.retain_mut(|group| {
                    let group = group.as_object_mut().expect("group validated");
                    let handlers = group
                        .get_mut("hooks")
                        .and_then(Value::as_array_mut)
                        .expect("handlers validated");
                    let before = handlers.len();
                    handlers.retain(|handler| self.target(handler).is_none());
                    // Drop only the emptied group we created, not unrelated settings.
                    !(handlers.is_empty()
                        && before != 0
                        && group.keys().all(|key| key == "hooks" || key == "matcher"))
                });
            }
            if let Some(command) = command {
                let mut group = json!({
                    "hooks": [{"type": "command", "command": command, "timeout": 3}]
                });
                if let Some(matcher) = matcher {
                    group["matcher"] = json!(matcher);
                }
                hooks
                    .entry(event.to_owned())
                    .or_insert_with(|| json!([]))
                    .as_array_mut()
                    .expect("event array validated")
                    .push(group);
            }
        }
        Ok(())
    }
}

fn executable(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let Ok(meta) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.is_file() && meta.mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    meta.is_file()
}

fn shell_word(path: &Path) -> Result<String> {
    let path = path.to_str().context("hook paths must be UTF-8")?;
    ensure!(
        !path.chars().any(char::is_control),
        "hook paths must not contain control characters"
    );
    Ok(format!("'{}'", path.replace('\'', "'\\''")))
}

fn validate_hooks(hooks: &Map<String, Value>) -> Result<()> {
    for groups in hooks.values() {
        for group in groups
            .as_array()
            .context("hook event must contain an array of groups")?
        {
            let group = group.as_object().context("hook group must be an object")?;
            ensure!(
                group
                    .get("matcher")
                    .is_none_or(|value| value.is_null() || value.is_string()),
                "hook matcher must be a string"
            );
            let handlers = group
                .get("hooks")
                .and_then(Value::as_array)
                .context("hook group needs a hooks array")?;
            for handler in handlers {
                let handler = handler
                    .as_object()
                    .context("hook handler must be an object")?;
                let kind = handler
                    .get("type")
                    .and_then(Value::as_str)
                    .context("hook handler needs a type")?;
                ensure!(
                    kind != "command" || handler.get("command").is_some_and(Value::is_string),
                    "command hook needs a command string"
                );
            }
        }
    }
    Ok(())
}

fn connector_home(
    journal: &Journal,
    connector: &Connector,
    create: bool,
) -> Result<Option<PathBuf>> {
    let home = std::env::var_os(connector.home_var)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|p| !p.is_empty())
                .map(|p| PathBuf::from(p).join(connector.home_basename))
        })
        .with_context(|| {
            format!(
                "set {} or HOME to an absolute user directory",
                connector.home_var
            )
        })?;
    ensure!(
        home.is_absolute()
            && home.parent().is_some()
            && home
                .components()
                .all(|c| !matches!(c, Component::ParentDir)),
        "{} home must be an absolute user directory without parent traversal",
        connector.name
    );
    // Trailing slashes and `/.` can make symlink_metadata follow a final
    // symlink. Strip redundant separators and current-directory components.
    let home: PathBuf = home.components().collect();
    let (parent, exists) = match metadata(&home)? {
        Some(found) => {
            ensure!(
                found.is_dir(),
                "assistant home must not be a symlink or regular file"
            );
            (home.as_path(), true)
        }
        None if !create => return Ok(None),
        None => {
            let mut parent = home.parent().expect("non-root path");
            while metadata(parent)?.is_none() {
                parent = parent
                    .parent()
                    .context("could not resolve assistant home")?;
            }
            (parent, false)
        }
    };
    let path = parent.canonicalize()?.join(home.strip_prefix(parent)?);
    ensure!(
        routes(&journal.db)?
            .iter()
            .all(|route| !path.starts_with(&route.path)),
        "refusing to install user hooks inside a registered project"
    );
    for ancestor in path.ancestors() {
        let marker = ancestor.join(".git");
        if let Some(meta) = metadata(&marker)? {
            // A linked worktree uses a file; a repository directory has
            // HEAD. Some sandboxes create empty .git mount placeholders.
            ensure!(
                meta.is_dir() && metadata(&marker.join("HEAD"))?.is_none(),
                "refusing to install user hooks inside a Git working tree"
            );
        }
    }
    if !exists {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&path).context("create assistant home")?;
    }
    let metadata = fs::symlink_metadata(&path)?;
    ensure!(metadata.is_dir(), "assistant home must be a real directory");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            metadata.mode() & 0o022 == 0,
            "assistant home is writable by other users"
        );
    }
    Ok(Some(path))
}

fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn read_config(path: &Path) -> Result<Option<Vec<u8>>> {
    let Some(meta) = metadata(path)? else {
        return Ok(None);
    };
    ensure!(
        meta.is_file(),
        "hook settings must be a regular file, not a symlink"
    );
    let file = File::open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let opened = file.metadata()?;
        ensure!(
            opened.dev() == meta.dev()
                && opened.ino() == meta.ino()
                && meta.nlink() == 1
                && meta.mode() & 0o022 == 0,
            "hook settings changed, have other links, or are writable by other users"
        );
    }
    bounded(file, MAX_CONFIG_BYTES)
        .map(Some)
        .context("read hook settings")
}

fn update_config(
    home: &Path,
    registration: &Registration,
    command: Option<&str>,
    complete: impl FnOnce(bool) -> Result<()>,
) -> Result<()> {
    // Serialize cooperating installers without leaving a lock file in assistant home.
    let directory = File::open(home)?;
    directory.lock().context("lock assistant home")?;
    let path = home.join(registration.connector.config);
    let previous = read_config(&path)?;
    if command.is_none() && previous.is_none() {
        return complete(false);
    }
    let original = match &previous {
        Some(bytes) => {
            serde_json::from_slice::<UniqueValue>(bytes)
                .context("refusing to modify invalid hook settings")?
                .0
        }
        None => json!({}),
    };
    let mut document = original.clone();
    registration.edit(&mut document, command)?;
    if document == original {
        return complete(false);
    }
    let mut pending = tempfile::NamedTempFile::new_in(home)?;
    let bytes = serde_json::to_vec_pretty(&document)?;
    ensure!(
        (bytes.len() as u64) < MAX_CONFIG_BYTES,
        "updated hook settings would exceed the size limit"
    );
    pending.write_all(&bytes)?;
    pending.write_all(b"\n")?;
    pending.as_file().sync_all()?;
    ensure!(
        read_config(&path)? == previous,
        "hook settings were edited concurrently; retry"
    );
    if previous.is_some() {
        pending.persist(&path).context("replace hook settings")?;
    } else {
        pending
            .persist_noclobber(&path)
            .context("create hook settings")?;
    }
    directory.sync_all()?;
    complete(true)
}

// serde_json::Value alone would silently discard duplicate object keys before
// rewriting the user's config. Reject ambiguous JSON and leave it untouched.
struct UniqueValue(Value);

impl<'de> Deserialize<'de> for UniqueValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Unique;
        impl<'de> Visitor<'de> for Unique {
            type Value = UniqueValue;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("JSON without duplicate keys")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut source: A) -> Result<Self::Value, A::Error> {
                let mut map = Map::new();
                while let Some((key, UniqueValue(value))) =
                    source.next_entry::<String, UniqueValue>()?
                {
                    if map.insert(key, value).is_some() {
                        return Err(de::Error::custom("duplicate JSON key"));
                    }
                }
                Ok(UniqueValue(Value::Object(map)))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut source: A) -> Result<Self::Value, A::Error> {
                let mut array = Vec::new();
                while let Some(UniqueValue(value)) = source.next_element()? {
                    array.push(value);
                }
                Ok(UniqueValue(Value::Array(array)))
            }
            fn visit_bool<E: de::Error>(self, value: bool) -> Result<Self::Value, E> {
                Ok(UniqueValue(Value::from(value)))
            }
            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
                Ok(UniqueValue(Value::from(value)))
            }
            fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
                Ok(UniqueValue(Value::from(value)))
            }
            fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
                Ok(UniqueValue(Value::from(value)))
            }
            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(UniqueValue(Value::from(value)))
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(UniqueValue(Value::Null))
            }
        }
        deserializer.deserialize_any(Unique)
    }
}

fn bounded(reader: impl Read, max: u64) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    reader.take(max + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= max, "input exceeds the size limit");
    Ok(data)
}
