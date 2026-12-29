# gpui-base 0.7.3, patched for a.box

Copied from crates.io and wired in by `[patch.crates-io]` in `rust/Cargo.toml`. Changes:

- `src/input/base/state.rs`: in a soft-wrapped textarea, Home / End (cmd-left / cmd-right) go to the start or
  end of the row the caret is drawn on, every time, as a macOS text view does. The code editor is unchanged.
- `src/input/base/kind.rs`, `state.rs`, `element.rs`, `editor/decorations.rs`: a textarea paints styles its
  owner sets with `set_text_decorations` (the message box's live markdown); clipped to the text at paint.
- `src/text/markdown_ext.rs`, `src/text/format/markdown.rs`: `MarkdownExtensions::soft_breaks_as_newlines` renders a
  soft break as a line break (GitHub's "breaks" mode) instead of a space, and maps it to the source line ending for
  selection. The chat transcript turns it on (`chat.soft_breaks_as_newlines`).

- `src/text/text_view.rs`, `state.rs`, `node.rs`, `src/scrollable_mask.rs`: `TextView::table_overlay` lays an
  element (Turtwig: a scrollbar and a Shift + wheel layer) over each horizontally scrolling markdown table, with
  the table's scroll handle; and in that layout a definite `max_width` on `table_cell` caps every column at it
  (natural width up to the cap, wrapping beyond), instead of the adaptive floors.

- `src/text_selection.rs`, `element_ext.rs`, `lib.rs`: selection roots. `TextSelectionRootId`,
  `text_selection_root(root, element)` / `ElementExt::text_selection_root`, `TextSelectionRegistration::with_root`:
  a selection that starts on text inside a root takes in only that root's text (endpoint resolution, snapshots,
  touch handles and copy all skip the rest); `TextSelection::active_root` and `has_geometry_selection` read it.
  Unlike scopes, roots need no activation, so the component Root's per-frame scope reset leaves them alone.

- `src/text/state.rs`, `text_view.rs`: the state a `TextView` element creates for itself
  (`TextView::markdown(id, text)`) starts with the element's Markdown extensions and parses its text on the
  spot (`TextViewState::for_element`, up to 64 KiB: about 10 ms) instead of in the background past 4 KiB. The first layout
  then has the content's real height. A chat transcript is a virtual list: it measures a row once as it nears
  the viewport and keeps that height, and the row's state is dropped while it is off screen. A long message
  measured as an empty row until its parse landed, so scrolling into it jumped over the message or to the end
  of the transcript, the scrollbar thumb changed size, and the message flashed in blank. It also saves the
  second parse the first layout ran whenever the extensions differ from the default (soft breaks).
  Test: `long_markdown_row_is_measured_at_its_real_height_before_it_is_seen` in `text_view.rs`. The vendored
  crate's tests are not part of the workspace: copy the crate two folders deep in a scratch folder with a
  `README.md` beside the outer one, add the workspace `Cargo.lock`, and run `cargo test --lib long_markdown_row`.

To move to a newer gpui-base: copy it here and redo these, or drop the patch once upstream has them.
