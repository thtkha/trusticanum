# One project across multiple folders

Use one Trusticanum project for an initiative that spans services, repositories,
or ordinary folders. Linking does not create a Git repository, copy originals,
change the working tree, or turn on recording. Approve capture separately for
each folder on the device where an assistant will work. Events from separately
approved folders share the same project ID and history.

## Headless

Create a project with an existing folder, or pick an existing project from
the list. `trusticanum add /absolute/path/to/portal` remains a shortcut that
reviews both project creation and **recording** for the first folder. Keep using
the same library selection (`--library` or your configured default).

```sh
trusticanum projects create "Checkout migration" /absolute/path/to/portal
trusticanum projects
trusticanum projects link "$PROJECT_ID" /absolute/path/to/billing
# Review interactively, or add --apply to approve the exact link.
trusticanum projects on "$PROJECT_ID" --folder /absolute/path/to/billing
trusticanum projects off "$PROJECT_ID" --folder /absolute/path/to/billing
trusticanum projects unlink "$PROJECT_ID" /absolute/path/to/billing
```

`projects` is also available as `activity`. Scripted changes take `--apply`;
without it and without a terminal, they return a preview. `projects` reports a
`working_folders` list and per-folder `folder_activity`. Multi-folder recording
requires an explicit `--folder` for `on`; `off` without it stops the project's
matching approvals on this device. Existing manual approvals and exclusions are
not transferred or silently removed.

`trusticanum projects suggest /absolute/path/to/new-clone` compares a
user-selected directory with local folder bindings and Git origins. It does not
search your disk, contact a Git host, disclose origin credentials, or apply any
change. On a replacement machine with no known local clone to compare, choose
the recovered project explicitly before linking its new location.

## Desktop and MCP

Open the project and choose **Overview → Files → Working folders → Link another
folder**. The tree in the left pane lets you choose which folder to browse.
In **Overview → Activity**, approve recording separately for each eligible
folder. Opening a supported project
file in the tree registers it in the library and attaches it to the project;
ordinary source-file previews do not register or collect file contents.

Writable library MCP can call `add_project_folder` or
`remove_project_folder` when launched with an import root. Filesystem reads and
registration use the exact `folder` from `list_projects`, plus a relative file
path. Omitting `folder` selects the first linked folder for older MCP clients.
Folder linking is not a capture grant; approve recording in the headless CLI
or desktop. Existing allow-writes and import-root checks still apply.

Unlinking retires the matching folder approval without changing files or
removing recorded history. Explicitly attached library documents remain
associated with the project. Archiving retires approved folders belonging to
that project on this device; no permission returns on restore. Separate
manual permissions, parent-folder permissions, and other devices are unchanged.

Portable library snapshots preserve project identity and document membership
without moving folder bindings or capture permissions to another device. A
remote reader can therefore locate a project and inspect retained evidence
before checking out a repository. The copy policy determines whether an
original or only its indexed text is available.

Use a 0.9-or-newer client to manage multi-folder recording permissions. An
older client sees the primary folder, but not the additional bindings.
