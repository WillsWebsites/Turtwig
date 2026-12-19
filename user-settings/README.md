# Turtwig's first-launch settings

The app embeds these files using `rust/app/build.rs` and `rust/app/src/baseline.rs`.
It writes missing files to `~/.agent-box/state/settings` on startup and leaves
existing files alone. The `briefs/` directory is for development only.

- `settings.jsonc` overrides the built-in defaults. The Mac runs locally with
  the remote workspace disabled and browser Keychain protection enabled.
- `scripts/*.rs` provides the custom actions and event handlers.
- `ui-state.json` starts with three workspace tabs and a blank personal note.
- The SVG icons, Poimandres theme and Claude usage helper support the toolbar
  and file viewer.

Keep the baseline portable. Use home-relative paths. Exclude real notes, chat
and tab IDs, machine-specific connections, credentials and browser profiles.
**Reset to Turtwig baseline** backs up the settings file, scripts directory
and UI state before reseeding those parts.
