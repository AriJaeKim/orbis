# Choose an installation

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/FIRST_INSTALL_CHOICE.md)

On Windows, a first setup with no default skill folder asks you to choose an
existing skills parent. You may also start the chooser explicitly with:

[Archived example](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/FIRST_INSTALL_CHOICE.md#L6)

Choose an existing **parent** folder. Fleet Watch displays the new `usage-ledger` child
and asks for confirmation before opening setup. Cancelling or a chooser/startup
failure does not install Fleet Watch or create a shortcut. The Install button asks for
confirmation before doing work. It atomically claims the new child and refuses
an existing path. A sibling pending journal is created first so an interrupted
attempt is still recognized even if the child folder was never created. On
Windows the new scheduled task is created without forced
replacement; a task-name collision or registration failure is an error. The
GUI shortcut is reserved before a managed task is created or started. If a
later task or recording step fails, the shortcut and partial folder may remain
for inspection and are not automatically removed. A task that was created before a later start failure
may also remain; inspect its status before retrying. Setup marks an incomplete
fresh installation and disables its retry button rather than treating copied
files alone as a successful watcher installation. While the incomplete marker
remains, update, rollback, start, stop and uninstall refuse to run: a task with
the selected name may have existed before this attempt, and its ownership is
unknown. Inspect the folder, sibling pending journal and task before deciding
how to recover; none is removed automatically on failure. Settings actions in
the first-install window remain disabled: after successful Setup, reopen the
app from its shortcut to use them.

Use `--no-task` with the command to avoid registering a watcher service.
Managed first-install selection is currently supported on Windows only; other
platforms can use the explicit chooser with `--no-task`. The chosen path is not
a request to move an existing install and does not establish whether Claude,
Codex, or another agent will discover the folder. Other tools' discovery remains
unknown. An existing installation and its settings are not migrated.
