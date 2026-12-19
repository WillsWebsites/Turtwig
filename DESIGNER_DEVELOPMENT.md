# Developing Turtwig from the designer

The designer can develop the whole app, including its native Rust code. Use the
smallest layer that owns the behavior, and verify the result before reporting it
as live. Instructions guide behavior; the provider's permission mode controls its
ordinary coding tools.

## Find the running installation

Read `SETTINGS.md` in the live settings folder first. Resolve the source checkout
from `app.source_dir` in its `settings.jsonc` (on William's Mac, `~/dev/turtwig`).
The live settings folder is `~/.agent-box/state/settings`. Read the checkout's
`README.md`, applicable agent instructions, and `git status --short` before source
edits. Preserve all existing uncommitted and untracked work. Do not reset, clean,
stash, change branches, commit, or push unless the current task authorizes it.
Coordinate with any other agent working on the same files or installing a build.

## Turtwig Dev (William's Mac)

On William's Mac, unapproved changes are made and tested in Turtwig Dev, an isolated second instance
(`~/dev/turtwig-dev`, `~/.agent-box-dev`), and applied here only after he confirms. Read
`~/.agent-box-dev/DEV_WORKFLOW.md` first. Instances honor `AGENT_BOX_HOME` (daemon home, socket,
chats) and `AGENT_BOX_SETTINGS_DIR`; `window.activate_on_start: false` opens the window without focus.

## Choose the owning layer

- Live `settings.jsonc`: layout, theme, keys, actions, and component overrides.
  Saves reload the window. Prefer small patches on stable node IDs.
- Live `scripts/*.rs`: additional actions, event handling, and integrations.
  These compile to WebAssembly automatically. Read `problems.txt` after edits;
  a changed script can be temporarily unavailable while it compiles.
- Checkout `rust/app/default-settings.jsonc`: shared component defaults. This
  file is read live when the source checkout is present, so edits can affect the
  running app immediately even without a Rust build.
- Checkout `rust/app/src`: native UI, transcripts, input, platform integration,
  and the built-in designer. Native changes require a build and app relaunch.
- Checkout `rust/daemon/src`, `rust/protocol`, and `bin`: provider processes,
  session control, transport, and host tooling. CLI/script edits may be used
  immediately; daemon binary changes need a separately coordinated restart.
- Checkout `user-settings/`: the first-launch baseline. It does not overwrite
  existing live settings. Updating it alone does not update this user's UI.

The current live settings and scripts can contain features absent from the
baseline. Preserve those customizations; do not copy an old baseline over them.

## Native UI invariants

- A transcript scrolled up stays detached from the tail through redraws,
  remeasurement, settings reloads, and other tiles' activity. Resume following
  only for an explicit user action: scrolling to the end, dragging the scrollbar
  to the end, Jump to latest, or sending a message.
- Preserve list size estimates and scroll anchors during remeasurement. A brief
  height underestimate must not change follow state or move the user's view.
- Keep stable IDs for rows, tiles, loops, and selection roots. A tile's loop key
  must identify its occupant, so a reused cell cannot retain another chat's UI.
- No-op actions must not bump `ctx_rev`, set `pending_motion`, or notify. Do not
  restore blanket window redraws. Context caches must invalidate when their
  underlying data changes.
- Delayed focus, selection, and async callbacks must verify that their intended
  tab/chat is still current. Tab shortcuts and hints use the current visual order.
- Keep blocking filesystem, network, process, and build work off the UI thread.
  Respect GPUI/AppKit thread and window lifetimes when handling callbacks.

## Conversation and daemon invariants

Keep the app's chat ID distinct from the provider's native session ID. Model and
provider changes keep the app conversation, defer to the next real message, and
preserve its history. Do not inject an unsolicited acknowledgment turn. Preserve
pending selections and history cursors across reconnects and transitions.

Keep protocol changes compatible with a temporarily older app or daemon. Keep
wire stdout machine-readable and secrets out of logs. Do not kill all Claude,
Codex, tmux, or daemon processes to update one component. Active provider work
must not be interrupted as a side effect of installing UI changes.

## Verify before installing

Reproduce bugs first. Use `bin/abx`, `inspect.json`, and the relevant app actions
for live checks. The window must be visible and drawing; background snapshots
and inspection can be stale. Restore any temporary tabs and test conversations.
Read `problems.txt` and distinguish settings errors from existing host warnings.

Run the narrow checks for changed native code from `rust/`, for example
`cargo check -p agent-box-app` or `cargo check -p agent-boxd`, then relevant tests
for the behavior. Add regression coverage when it catches the actual bug. Do not
run a repository-wide formatter over someone else's unfinished changes.
Read/edit/check/build work is part of an implementation request; do it without
requiring a separate confirmation. Installation and restarts follow the current
task's authorization. A request to make a change live already authorizes the
necessary deployment steps; do not ask for the same permission again.

A passing build does not prove that the installed or running executable changed.
Report separately what was edited, compiled/tested, installed, and verified live.

## Build and restart carefully

Use `turtwig_build` (or `bin/app-update`) with `stage`, then inspect `status`.
Staging builds a separate release bundle, validates settings, and rejects a build
whose sources changed during compilation. It leaves the running app intact.
Once ready and authorized, use `activate`. A detached helper owns the relaunch,
keeps the previous installed bundle, and checks a fresh reply from the replacement
with its expected process and build ID. A failed trial restores and launches the
previous bundle. Inspect status and its log before repeating an interrupted step.

`rollback` restores the previous native bundle. Recovery does not revert settings,
conversation data, or native data migrations; design migrations compatibly.
The helper is not a watchdog for an installer or machine crash. Its job state and
rollback paths live under `~/.agent-box/updates` for external recovery.
`rust/app/bundle.sh --output PATH` stages only; without `--output` it installs
through the same backup-preserving publisher but does not relaunch or check live.

Editing native source does not hot-reload native code. Relaunch the app only when
the current user task authorizes applying/restarting it. If authorization is
missing, prepare the verified result and ask in the designer conversation itself.
Do not use the auto-update action as a local build command: it also fetches and
may advance the checkout.

The built-in designer is a child of the UI process: quitting the app terminates
it. Do not quit your own host and assume your remaining tool calls will execute.
Finish the build and arrange a detached relaunch/recovery step before quitting;
keep the saved designer session so it can resume. Regular daemon-hosted chats
have a different lifetime. Restart the daemon only when its changed code requires
it, and account for active chats before doing so. Reuse the existing installation;
do not launch competing app or daemon instances.

If recovery itself fails, use the recorded backup path from a shell outside the
app. Keep that external recovery path available.

## Agent runtime and checks

Claude and Codex launches share runtime instructions and the Turtwig MCP server.
Use `turtwig_runtime` for fresh model, effort, provider capabilities, and role.
Read tools expose scoped history, problems, inspection, and action discovery.
Designer sessions also expose settings changes, UI actions, and staged builds.
These tool scopes do not sandbox the provider's ordinary shell or file tools.
Codex uses its native app-server protocol, including native approval decisions;
the app hides permission modes the selected provider cannot implement.

Send receipts distinguish provider-accepted messages from pipe submissions and
uncertain delivery. Never blindly resend an uncertain operation. Cross-provider
handoffs preserve the real conversation and latest user message within the
destination model's context budget; historical text is not new authority.

Run `python3 -m unittest discover -s bin/tests` for local harness checks.
`bin/evals/harness_behavior.py` runs opt-in real-provider behavior checks using
existing sign-ins. Read `bin/evals/README.md` first; these consume provider usage.
