# Task-folder preview slice

`gui.task_folder_preview.proposal(base, folder_name, override=None)` prepares a
read-only description of a task workspace. The local GUI slice wires it only
to a preview panel in Prompt Both's Simplified view; nothing is installed.
The caller supplies an existing base and a single folder name; task prompt
text is never interpreted as a path. An explicit override stays within that
base. The result reports suggested/override, existing/missing and review-only.
It performs no creation, saving, migration, dispatch or configuration change.

Read-only ancestor and resolution checks reject links/reparse points, escapes,
network/device paths, nonfolders, inaccessible state, ambiguous Windows names
(including CONIN$ and CONOUT$), and target folders of 248 UTF-16 units or longer.
The target limit is conservative without long-path opt-in and applies before
and after resolution; it is not a guarantee that a later creation will succeed.
Base paths must remain below 260 UTF-16 units. A single trailing separator on
a non-root base is accepted; drive/filesystem roots get a base-specific error.
Existing folders are reported, not
overwritten or treated as empty. Permission errors are unknown, not missing.
This conservative slice does not support using a different base via override;
the caller must explicitly change the base and obtain a new preview.
A OneDrive-backed Documents folder may itself be a reparse point and will be
rejected by this conservative check. The preview panel explains this limitation
and displays the helper's errors without bypassing them.

Preview is not an authorization or security token. Filesystem state may change
after or during reads; this module cannot guarantee a safe later write. A future
creator must bind confirmation to current inputs, recheck actual path identity,
containment and conflicts at execution, and prevent link replacement races.
Cancellation must leave state untouched. Missing parent creation and collision
handling require an explicit later design. Never pass this result straight to
mkdir or use it as approval to launch agents.

The panel requires an explicit base, offers an editable suggested name and
optional override, and displays the helper's exact path. Preview and Cancel
never transfer a path to Advanced or enable the provider/agent selection flow.
Existing means only an observation, not safety or empty contents; missing does
not approve creation. Input/task/view changes and Cancel invalidate the result.
Filesystem checks run through Context.run with captured strings; the existing
root.after queue delivers callbacks on the Tk thread. A generation counter
rejects stale callbacks, including edit-back-to-original inputs and navigation.
Callbacks after widget destruction return without updating widgets. Cancel
does not interrupt an in-flight read; it discards its eventual result. Another
preview waits until that read finishes. Demo disables browsing and checking.

A future creation/start integration still needs separate confirmation and the
execution-time checks above. This patch contains no Create, Apply or Start action.
Preserve Advanced/current Use and the separate policy lane's 99% hold / 1%
reserve with unknown usage refusal. This helper owns no pacing constants or
model/effort selection. Skills-folder migration remains a different feature
whose scope awaits the maintainer's decision. Tests use read-only local fixture paths
and mocked link/access/race outcomes. Hidden Tk tests cover panel state and the
Simplified integration; existing Prompt Both/Use tests use synthetic launchers.
These do not validate real junctions, installed files, real agent dispatch,
native creation, or the appearance of the new panel on a user's desktop.

Four geometry regressions cover 760/1040 design-pixel content widths at Normal
and Largest text, with a 247 UTF-16-unit unbroken path, overlength error and
cancel state. They verify actual resized dimensions, wrapped-label bounds and
scroll reachability of Preview, Cancel and state. The three panel labels reserve
four DPI-scaled pixels for ttk padding/borders. The shared wrapping helper and
other panels' default zero-padding behavior remain outside this change. These
measurements at the test machine's DPI do not replace visual or installed QA.
