// The file drawer: a link to a source or text file in a chat (chat.link_routes → file.open) opens a drawer over
// the tiles from the right, with the file's text in a code view: syntax highlighted, a line-number gutter,
// scrolled to the line the link names (path:149 or path#L149), with that line marked. Esc, the ×, or a click
// outside closes it. Files bigger than one window (settings file_viewer.window_lines, 2500) show a window
// around the line, with buttons for the lines before and after.
//
//   state.file_drawer  {path, line} while open (null: closed)
//   data.file          {path, name, dir, lang, total, first, last, line, code, gutter, error, loading}
//                      code / gutter: Markdown fences (the drawer draws them with the chat's code look).
//
// Actions: file.open {path, line? | line2?}, file.close, file.shift {by}  (move the window by that many lines).
// Files on this Mac only: a path that isn't here (a Coder box's) says so.

fn lang_of(path: &str) -> &'static str {
    let name = path.rsplit('/').next().unwrap_or("");
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "ts" | "mts" | "cts" => "ts",
        "tsx" => "tsx",
        "js" | "mjs" | "cjs" => "js",
        "jsx" => "jsx",
        "json" | "jsonc" | "webmanifest" => "json",
        "md" | "mdx" => "markdown",
        "rs" => "rust",
        "py" => "python",
        "rb" => "ruby",
        "go" => "go",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "swift" => "swift",
        "c" | "h" => "c",
        "cc" | "cpp" | "hpp" | "cxx" => "cpp",
        "css" | "scss" => "css",
        "html" | "htm" | "vue" | "svelte" => "html",
        "yml" | "yaml" => "yaml",
        "toml" => "toml",
        "sh" | "zsh" | "bash" => "bash",
        "sql" => "sql",
        "graphql" | "gql" => "graphql",
        "xml" | "svg" | "plist" => "xml",
        "lua" => "lua",
        "php" => "php",
        _ => "text",
    }
}

// A fence longer than any run of backticks in the text, so nothing inside can end it early.
fn fence(text: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat((longest + 1).max(3))
}

fn window_lines() -> usize {
    ab::context()["settings"]["file_viewer"]["window_lines"].as_u64().unwrap_or(2500).clamp(200, 20000) as usize
}

fn set_error(path: &str, message: &str) {
    let name = path.rsplit('/').next().unwrap_or(path).to_string();
    ab::data("file", json!({ "path": path, "name": name, "dir": path.strip_suffix(&name).unwrap_or(""), "error": message, "loading": false }));
}

// Reads `path` and shows lines from `from` (0-based; None: around `line`, or the top).
fn load(path: &str, line: Option<usize>, from: Option<usize>) {
    let name = path.rsplit('/').next().unwrap_or(path).to_string();
    let dir = path.strip_suffix(&name).unwrap_or("").to_string();
    let Some(text) = ab::read(path) else {
        return set_error(path, if path.starts_with("/Users/") || path.starts_with("/tmp") || path.starts_with("/private") || path.starts_with("/opt") {
            "This file can't be read: it doesn't exist (any more) or macOS doesn't let Turtwig read it."
        } else {
            "This file isn't on this Mac (it may be on a Coder workspace)."
        });
    };
    let all: Vec<&str> = text.strip_suffix('\n').unwrap_or(&text).split('\n').collect();
    let total = all.len();
    let size = window_lines();
    let start = match from {
        Some(f) => f.min(total.saturating_sub(1)),
        None if total <= size => 0,
        None => line.map(|l| l.saturating_sub(1).saturating_sub(size / 6)).unwrap_or(0),
    };
    let start = start.min(total.saturating_sub(size));
    let end = (start + size).min(total);
    let shown = all[start..end].join("\n");
    let width = end.to_string().len();
    let gutter = (start..end).map(|i| format!("{:>width$}", i + 1)).collect::<Vec<_>>().join("\n");
    let (f1, f2) = (fence(&shown), "```".to_string());
    // Wide enough for the longest line (tabs count as 4): no sideways scrolling for ordinary files, up to
    // 92% of the window. Settings file_viewer.char_width is one code character's width in points.
    let ctx = ab::context();
    let cols = all[start..end].iter().map(|l| l.chars().map(|c| if c == '\t' { 4 } else { 1 }).sum::<usize>()).max().unwrap_or(0);
    let char_w = ctx["settings"]["file_viewer"]["char_width"].as_f64().unwrap_or(7.6);
    let min_w = ctx["settings"]["file_viewer"]["width"].as_f64().unwrap_or(780.0);
    let room = ctx["app"]["window"]["width"].as_f64().unwrap_or(1700.0) * 0.92;
    // The gutter, the code's padding, the scrollbar, and a little air on the right.
    let width = (cols as f64 * char_w + width as f64 * char_w + 28.0 + 20.0 + 14.0 + 24.0).clamp(min_w.min(room), room);
    ab::data("file", json!({
        "path": path, "name": name, "dir": dir, "lang": lang_of(path), "total": total, "first": start + 1, "last": end,
        "line": line, "target_row": line.filter(|l| *l > start && *l <= end).map(|l| l - start - 1),
        "code": format!("{f1}{}\n{shown}\n{f1}", lang_of(path)),
        "gutter": format!("{f2}text\n{gutter}\n{f2}"),
        "bytes": text.len(), "width": width, "loading": false
    }));
}

fn scroll_to_line() {
    let ctx = ab::context();
    let f = &ctx["data"]["file"];
    let Some(row) = f["target_row"].as_u64() else { return };
    let lh = ctx["settings"]["file_viewer"]["line_height"].as_f64().unwrap_or(19.0);
    // The code block's top padding, then the row; put the line a third of the way down the drawer.
    let top = 10.0 + row as f64 * lh;
    ab::run(json!({ "do": "ui.scroll", "handle": "file-scroll", "to": (top - 160.0).max(0.0) }));
}

fn init() {
    ab::action("file.open", |args, _| {
        let path = args["path"].as_str().unwrap_or("").to_string();
        if path.is_empty() {
            return;
        }
        let num = |k: &str| args[k].as_u64().or_else(|| args[k].as_str().and_then(|s| s.parse().ok())).map(|n| n as usize);
        let line = num("line").or_else(|| num("line2")).filter(|l| *l > 0);
        ab::set("file_drawer", json!({ "path": path, "line": line }));
        load(&path, line, None);
        // The drawer draws on the next frame: scroll once its code block has a height.
        ab::after(80, scroll_to_line);
        ab::after(350, scroll_to_line);
    });
    ab::action("file.close", |_, _| {
        ab::set("file_drawer", Value::Null);
    });
    ab::action("file.shift", |args, _| {
        let ctx = ab::context();
        let f = &ctx["data"]["file"];
        let (Some(path), Some(first)) = (f["path"].as_str(), f["first"].as_i64()) else { return };
        let by = args["by"].as_i64().unwrap_or(0);
        let from = (first - 1 + by).max(0) as usize;
        load(path, f["line"].as_u64().map(|l| l as usize), Some(from));
        ab::run(json!({ "do": "ui.scroll", "handle": "file-scroll", "to": 0 }));
    });
}
