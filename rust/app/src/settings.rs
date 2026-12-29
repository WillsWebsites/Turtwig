/*! Settings are the whole app: views, components, theme, state, keys, and commands, as JSON with
comments, deep-merged over the built-in defaults (which are themselves just settings). */

use anyhow::{Context as _, Result};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::path::PathBuf;

pub const DEFAULTS: &str = include_str!("../default-settings.jsonc");

#[derive(Debug, Clone, Deserialize)]
pub struct Settings {
    /** The default host's connection; `local` (this Mac's daemon) and `hosts.<name>.connection` are read
    from `raw` (see `behavior::host_specs`). */
    pub connection: Connection,
    /** Named colors, fonts, and sizes; nodes refer to them as `@name`. */
    pub theme: std::rc::Rc<Map<String, Value>>,
    /** UI state and its starting values; actions change it, expressions read it as `.state`. */
    pub state: Map<String, Value>,
    /** Root views by name; `main` is the window. */
    pub views: Map<String, Value>,
    /** Reusable nodes, used as `{"type": "<Name>", "props": {...}}`. */
    pub components: Map<String, Value>,
    pub keys: Vec<Value>,
    /** Extra command palette entries: `{"label", "do", "if"}`. */
    pub commands: Vec<Value>,
    pub chat: std::rc::Rc<Value>,
    /** Layout glides, enter animations, and style easing (see SETTINGS.md, Motion). */
    #[serde(default)]
    pub motion: Value,
    /** Actions to run when something happens: chat.waiting, chat.finished, chat.stopped, designer.finished. */
    #[serde(default)]
    pub events: Map<String, Value>,
    /** Inline Rust scripts by name (more in `scripts/NAME.rs`); see SETTINGS.md, Scripts. */
    #[serde(default)]
    pub scripts: Map<String, Value>,
    /** `badge`: a template for the Dock icon's badge (empty or null hides it). */
    #[serde(default)]
    pub dock: Value,
    /** Where chats and worktrees run, by host (`box`, `mac`): `label`, `icon`, `color`. Read as `.hosts`. */
    #[serde(default)]
    pub hosts: Value,
    /** A sound per event (`chat.finished`, `chat.question`, `chat.waiting`, ...), plus `volume`, `when`, `enabled`. */
    #[serde(default)]
    pub sounds: Value,
    /** The designer agent: `add_dirs` (folders it may read besides the settings folder), `tools`, `permission_mode`. */
    #[serde(default)]
    pub designer: Value,
    /** The logo (art, colors, tile) drawn by `logo` nodes, the Dock, and the bundle icon; see SETTINGS.md, Logo. */
    #[serde(default)]
    pub logo: Value,
    /** Look of the built-in diff view. */
    #[serde(default)]
    pub diff: Value,
    pub terminal: TerminalSettings,
    /** Every other top-level section (window, strings, dialogs, palette, mouse, sidebar, daemon, inspect, ...),
    read with `Settings::get("section.key")`. */
    #[serde(flatten)]
    pub extra: Map<String, Value>,
    /** Problems applying `patch` (unknown ids and the like), shown with other settings problems. */
    #[serde(skip)]
    pub warnings: Vec<String>,
    /** The merged settings as JSON (after `patch`), for `.settings` and runtime patches from scripts. */
    #[serde(skip)]
    pub raw: Value,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Connection {
    pub ssh_host: String,
    /** Extra `ssh` arguments for the box connection. */
    #[serde(default = "default_ssh_options")]
    pub ssh_options: Vec<String>,
    /** How often to copy skills, CLAUDE.md and the like to the box (`bin/env-push`); 0 turns it off. */
    #[serde(default = "default_env_push")]
    pub env_push_seconds: u64,
}

fn default_ssh_options() -> Vec<String> {
    ["-o", "ConnectTimeout=20", "-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=3"].map(String::from).to_vec()
}

fn default_env_push() -> u64 {
    60
}

#[derive(Debug, Clone, Deserialize)]
pub struct TerminalSettings {
    pub font_family: String,
    pub font_size: f32,
    pub line_height: f32,
    pub padding: [f32; 2],
    pub foreground: String,
    pub background: String,
    /** Key combos (`cmd-backspace`, `alt-left`, `shift-enter`) to the text they send; `{"paste": true}`
    pastes the clipboard; null leaves the combo to the app. Checked before the terminal's own keys. */
    #[serde(default)]
    pub keys: Map<String, Value>,
    /** Everything else under `terminal`: palette, cursor, size, scrollback, wheel, select, copy_key. */
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for Settings {
    fn default() -> Self {
        from_raw(defaults_value()).expect("built-in settings are complete")
    }
}

/** The settings folder: `AGENT_BOX_SETTINGS_DIR`, else ~/.agent-box/state/settings. */
/** Files the app keeps for itself, not backed up: beside the test settings when AGENT_BOX_SETTINGS_DIR
is set, else ~/.agent-box/cache. */
pub fn cache_dir() -> PathBuf {
    match std::env::var("AGENT_BOX_SETTINGS_DIR") {
        Ok(d) if !d.is_empty() => PathBuf::from(d).join("cache"),
        _ => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".agent-box/cache"),
    }
}

pub fn dir() -> PathBuf {
    match std::env::var("AGENT_BOX_SETTINGS_DIR") {
        Ok(d) if !d.is_empty() => PathBuf::from(d),
        _ => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".agent-box/state/settings"),
    }
}

pub fn path() -> PathBuf {
    dir().join("settings.jsonc")
}

/** Turtwig's source checkout: `AGENT_BOX_SOURCE`, else `app.source_dir` from the user's file or the
built-in defaults (read before the merged settings exist, since the live defaults live there). */
pub fn source_dir() -> PathBuf {
    if let Ok(p) = std::env::var("AGENT_BOX_SOURCE") {
        if !p.is_empty() {
            return PathBuf::from(crate::script::expand(&p));
        }
    }
    let from = |text: &str| serde_json_lenient::from_str::<Value>(text).ok().and_then(|v| v.pointer("/app/source_dir").and_then(Value::as_str).map(str::to_string));
    let user = std::fs::read_to_string(path()).ok().and_then(|t| from(&t));
    let dir = user.or_else(|| from(DEFAULTS)).unwrap_or_else(|| "~/dev/turtwig".into());
    PathBuf::from(crate::script::expand(&dir))
}

/** A defaults file read live instead of the built-in copy: `AGENT_BOX_DEFAULTS`, or the source checkout's
`default-settings.jsonc` when it exists. Editing it reloads the app like any settings change. */
pub fn live_defaults_path() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("AGENT_BOX_DEFAULTS") {
        return Some(PathBuf::from(p));
    }
    let p = source_dir().join("rust/app/default-settings.jsonc");
    p.exists().then_some(p)
}

pub fn defaults_text() -> String {
    live_defaults_path().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_else(|| DEFAULTS.to_string())
}

pub fn defaults_value() -> Value {
    serde_json_lenient::from_str(&defaults_text()).or_else(|_| serde_json_lenient::from_str(DEFAULTS)).expect("built-in settings parse")
}

/** The user's file over the defaults. Objects merge key by key; `keys` merge by `id`, else by `key` and
`if` together, and `commands` by `id`, else `label`; an event given as a list of handlers adds to the
default's (by `id`); any other array replaces the default; `null` removes a default. */
pub fn load() -> Result<Settings> {
    let mut base: Value = serde_json_lenient::from_str(&defaults_text()).context("parsing the default settings")?;
    let p = path();
    if p.exists() {
        let text = std::fs::read_to_string(&p).with_context(|| format!("reading {}", p.display()))?;
        let user: Value = serde_json_lenient::from_str(&text).with_context(|| format!("parsing {}", p.display()))?;
        merge(&mut base, user, "");
    }
    let warnings = match base.as_object_mut().and_then(|o| o.remove("patch")) {
        Some(Value::Array(ops)) => crate::ui::patch::apply(&mut base, &ops),
        _ => vec![],
    };
    let mut s = from_raw(base)?;
    s.warnings = warnings;
    Ok(s)
}

/** The user's own settings file, parsed (an empty object when it's missing or doesn't parse). */
pub fn user_value() -> Value {
    std::fs::read_to_string(path()).ok().and_then(|t| serde_json_lenient::from_str(&t).ok()).unwrap_or_else(|| Value::Object(Map::new()))
}

/** Writes one value into the user's settings file (comments and layout kept); `key` is dotted
(`daemon.state_repo_url`). */
pub fn set_value(key: &[String], value: &Value) -> Result<()> {
    let p = path();
    let text = std::fs::read_to_string(&p).unwrap_or_else(|_| "{\n}\n".into());
    let out = crate::jsonc_edit::set(&text, key, value).with_context(|| format!("editing {}", p.display()))?;
    std::fs::write(&p, out).with_context(|| format!("writing {}", p.display()))
}

/** Settings from already-merged JSON (`Settings::raw` with runtime changes on top). */
pub fn from_raw(raw: Value) -> Result<Settings> {
    let mut s: Settings = serde_json::from_value(raw.clone()).context("settings")?;
    s.raw = raw;
    Ok(s)
}

fn same_entry(list: &str, a: &Value, b: &Value) -> bool {
    if let (Some(x), Some(y)) = (a.get("id"), b.get("id")) {
        return x == y;
    }
    match list {
        "keys" => a.get("key").is_some() && a.get("key") == b.get("key") && a.get("if") == b.get("if"),
        "commands" => a.get("label").is_some() && a.get("label") == b.get("label"),
        _ => false,
    }
}

fn merge(base: &mut Value, over: Value, path: &str) {
    let key = path.rsplit('.').next().unwrap_or(path);
    let is_event = path.strip_prefix("events.").is_some_and(|e| !e.is_empty());
    match (base, over) {
        // An event's handler list adds to the default's; an object keeps merging into it as before.
        (b, Value::Array(o)) if is_event && !b.is_null() => {
            let mut list = match std::mem::take(b) {
                Value::Array(a) => a,
                one => vec![one],
            };
            for item in o {
                match list.iter_mut().find(|x| same_entry("", x, &item)) {
                    Some(existing) => *existing = item,
                    None => list.push(item),
                }
            }
            *b = Value::Array(list);
        }
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                if k == "$schema" {
                    continue;
                }
                if v.is_null() {
                    b.remove(&k);
                    continue;
                }
                let child = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
                merge(b.entry(k.clone()).or_insert(Value::Null), v, &child);
            }
        }
        (Value::Array(b), Value::Array(o)) if key == "keys" || key == "commands" => {
            for item in o {
                match b.iter_mut().find(|x| same_entry(key, x, &item)) {
                    Some(existing) => *existing = item,
                    None => b.push(item),
                }
            }
        }
        (b, o) => *b = o,
    }
}

pub fn parse_color(hex: &str) -> gpui_kit::Hsla {
    let h = hex.trim_start_matches('#');
    let v = u32::from_str_radix(h, 16).unwrap_or(0xff00ff);
    let (rgb, a) = if h.len() == 8 { (v >> 8, (v & 0xff) as f32 / 255.0) } else { (v, 1.0) };
    let mut c: gpui_kit::Hsla = gpui_kit::rgb(rgb).into();
    c.a = a;
    c
}

impl Settings {
    /** A value by dotted path into any section, e.g. `get("strings.connecting")` or `get("chat.labels.thinking")`. */
    pub fn get(&self, path: &str) -> Option<&Value> {
        let mut parts = path.split('.');
        let first = parts.next()?;
        let mut v = match first {
            "chat" => &self.chat,
            "motion" => &self.motion,
            "diff" => &self.diff,
            "designer" => &self.designer,
            "hosts" => &self.hosts,
            other => self.extra.get(other)?,
        };
        for p in parts {
            v = v.get(p)?;
        }
        Some(v)
    }

    /** A user-facing string from `strings`, else `default`. */
    pub fn text(&self, key: &str, default: &str) -> String {
        self.extra.get("strings").and_then(|s| s.get(key)).and_then(Value::as_str).unwrap_or(default).to_string()
    }

    /** A string by dotted path, else `default`. */
    pub fn text_at(&self, path: &str, default: &str) -> String {
        self.get(path).and_then(Value::as_str).unwrap_or(default).to_string()
    }

    /** A list of strings by dotted path, else `default`. */
    pub fn strings(&self, path: &str, default: &[&str]) -> Vec<String> {
        self.get(path).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_else(|| default.iter().map(|s| s.to_string()).collect())
    }

    /** A number by dotted path, else `default`. */
    pub fn num(&self, path: &str, default: f64) -> f64 {
        self.get(path).and_then(Value::as_f64).unwrap_or(default)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn personal_setup_resolves_project_and_model_choices() {
        use crate::ui::expr::{to_val, Exprs};
        let mut local: serde_json::Value = serde_json_lenient::from_str(include_str!("../../../user-settings/settings.jsonc")).unwrap();
        local["daemon"]["local_projects"]["studio"] = json!({"primary":"/tmp/My Studio"});
        let e = Exprs::default();
        let ctx = to_val(&json!({"settings":local,"state":{"agent_repo":"studio"},"value":"claude-sonnet-5-5"}));
        let picker = &local["components"]["ProjectPicker"]["children"][1];
        assert_eq!(e.resolve(&picker["props"]["options"], &ctx), json!(["studio", "turtwig"]));
        assert_eq!(e.resolve(&picker["tooltip"], &ctx), "/tmp/My Studio");
        let model = &local["components"]["SetupBackup"]["children"][1];
        let options = e.resolve(&model["props"]["options"], &ctx);
        assert!(options.as_array().unwrap().iter().any(|o| o["label"] == "Claude Code · Sonnet 5.5"));
        let change = e.resolve_action(&model["on"]["change"], &ctx);
        assert_eq!(change["values"]["new_agent"], json!({"agent":"claude","model":"claude-sonnet-5-5","name":"Sonnet 5.5"}));
        assert_eq!(change["values"]["daemon.default_agent"], "claude");
        assert!(e.errors.borrow().is_empty());
    }

    #[test]
    fn grid_close_does_not_fall_through_to_the_previous_worktree_chat() {
        use crate::ui::expr::{to_val, Exprs};
        let mut base: serde_json::Value = serde_json_lenient::from_str(super::DEFAULTS).unwrap();
        let grid = serde_json_lenient::from_str(include_str!("../../../user-settings/settings.jsonc")).unwrap();
        super::merge(&mut base, grid, "");
        let e = Exprs::default();
        for (id, expected) in [("term:t1", "tiles.close_selected"), ("agent", "tiles.close_selected"), ("term:browser", "browser.close_tab")] {
            let ctx = to_val(&json!({"state":{"tile_slots":{id:0}, "tab_sel":{"work":id}}, "selected":{"chat":{"id":"previous"}}}));
            // GPUI can invoke both the keystroke interceptor and the window key listener.
            for early in [true, false] {
                let binding = base["keys"].as_array().unwrap().iter().rev().find(|k| {
                    k["key"] == "cmd-w" && (k["before_input"] == true) == early
                        && k["if"].as_str().is_none_or(|cond| e.truthy(cond, &ctx))
                });
                let action = binding.map(|k| k["do"].clone()).unwrap_or_default();
                assert_eq!(action, if early { json!(expected) } else { json!(null) }, "{id}");
            }
        }
        assert!(e.errors.borrow().is_empty());
    }

    #[test]
    fn local_setup_replaces_the_workspace_checks() {
        let mut base: serde_json::Value = serde_json_lenient::from_str(include_str!("../default-settings.jsonc")).unwrap();
        let local = serde_json_lenient::from_str(include_str!("../../../user-settings/settings.jsonc")).unwrap();
        super::merge(&mut base, local, "");
        let ops = base["patch"].take();
        let warnings = crate::ui::patch::apply(&mut base, ops.as_array().unwrap());
        assert!(warnings.is_empty(), "{warnings:?}");
        let check = &base["events"]["setup.check"]["do"];
        assert_eq!(check["then"][1]["run"].as_str().unwrap().split_whitespace().last(), Some("check-personal"));
        assert!(base["daemon"]["repos"].is_null());
        assert_eq!(base["setup"]["tools"].as_array().unwrap().len(), 3);
        for command in base["commands"].as_array().unwrap() {
            if command["label"].as_str().unwrap_or("").contains(" in redo") {
                assert_eq!(command["if"], "false");
            }
        }
    }

    #[test]
    fn keys_merge_by_key_and_if_and_events_add_handler_lists() {
        let mut base = json!({
            "keys": [{"key": "cmd-k", "do": "a"}, {"key": "cmd-w", "if": ".x", "do": "b"}],
            "commands": [{"label": "L", "do": "c"}],
            "events": {"chat.finished": {"if": ".app.focused | not", "do": "n"}, "chat.waiting": {"do": "w"}},
        });
        super::merge(&mut base, json!({
            "keys": [{"key": "cmd-k", "do": "a2"}, {"key": "cmd-w", "if": ".y", "do": "b2"}, {"id": "k", "key": "cmd-j", "do": "j"}],
            "commands": [{"label": "L", "do": "c2"}],
            "events": {"chat.finished": [{"id": "mine", "do": "m"}], "chat.waiting": {"do": "w2"}},
        }), "");
        assert_eq!(base["keys"].as_array().unwrap().len(), 4);
        assert_eq!(base["keys"][0]["do"], "a2");
        assert_eq!(base["keys"][1]["do"], "b");
        assert_eq!(base["commands"][0]["do"], "c2");
        assert_eq!(base["events"]["chat.finished"], json!([{"if": ".app.focused | not", "do": "n"}, {"id": "mine", "do": "m"}]));
        assert_eq!(base["events"]["chat.waiting"], json!({"do": "w2"}));
    }

    #[test]
    fn the_defaults_define_each_agent_the_daemon_launches() {
        let v: serde_json::Value = serde_json_lenient::from_str(super::DEFAULTS).expect("defaults parse");
        let agents = &v["daemon"]["agents"];
        assert_eq!(agents["claude"]["session"], "assigned");
        assert_eq!(agents["codex"]["transcripts"], "codex");
        assert_eq!(agents["codex"]["prompt_char"], "›");
        assert!(agents["codex"]["resume"].as_array().is_some_and(|a| a.iter().any(|x| x == "{session}")));
    }
}
