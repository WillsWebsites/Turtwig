// The browser tile: one tile ("term:browser", kind "browser" in state.term_tiles) holding tabs, each a
// native page (the `webview` node; see browser.* actions in SETTINGS.md).
//
// State: `browser_tabs` [{id, chat?, url, last?, pinned?, idle_since?}] (url: where the tab started; the page's own address is
// `.browser.tabs[id].url`), `browser_cur` (the tab showing), `browser_group` (the group showing: an
// agent's chat id, or "" for your own tabs), `browser_group_cur` {group: its tab last shown},
// `browser_dismissed` {chat: url} (an agent's last tab the user closed: not reopened on its own for the
// same address).
//
// Groups: every agent has its own group of tabs (a tab with `chat` is that agent's); the rest are yours.
// The tab strip shows one group at a time. Selecting an agent's tile shows its group, so the browser
// follows whichever agent you're on. Tabs out of sight keep running (the engine parks them), so every
// agent's pages work in parallel. An agent's first tab opens on its own when a dev server starts in the
// agent's folder (settings `browser.dev_servers`), or with browser.open_for_chat (⌃⌘O); a new tab (⌘T)
// or a link that opens a window joins the group showing.
//
// Actions: browser.open_tile, browser.close_tile, browser.new_tab {url?, chat?, select?, focus?},
// browser.toggle_pin {id?}, browser.cleanup (unused agent tabs), browser.close_tab {id?}, browser.select_tab {id}, browser.cycle {by}, browser.go {text},
// browser.open_for_chat {chat?}, browser.page {what: back | forward | reload | focus | external},
// browser.find_open / browser.find_close (⌘F: the find bar), browser.link_tab {tab?, chat}, browser.select_group {group}, browser.import_chrome (asks first), browser.import_chrome_run {profile,
// tabs?, cookies?}.
//
// Import from Chrome (bin/chrome-import in the source checkout): the tabs open in Chrome now become tabs
// of yours here, and the chosen Chrome profile's cookies (its logins) are copied into this browser. macOS
// asks before each part. Settings `browser.chrome_profile` (a folder name like "Profile 1"; default the
// profile Chrome used last) and `browser.import_max_tabs` (30).

use std::collections::BTreeMap;

fn st() -> Value {
    ab::context()["state"].clone()
}

fn tabs() -> Vec<Value> {
    st()["browser_tabs"].as_array().cloned().unwrap_or_default()
}

fn cur() -> Option<String> {
    st()["browser_cur"].as_str().map(str::to_string)
}

fn conf() -> Value {
    ab::context()["settings"]["browser"].clone()
}

fn home() -> String {
    conf()["home"].as_str().unwrap_or("about:blank").to_string()
}

fn tile_open() -> bool {
    st()["term_tiles"].as_array().is_some_and(|a| a.iter().any(|t| t["kind"].as_str() == Some("browser")))
}

fn cur_tab() -> String {
    st()["tab_cur"].as_str().unwrap_or("work").to_string()
}

// The tile selected on the current Turtwig tab.
fn selected_tile() -> Option<String> {
    st()["tab_sel"][cur_tab().as_str()].as_str().map(str::to_string)
}

// The group showing: an agent's chat id, or "" for your own tabs.
fn group() -> String {
    st()["browser_group"].as_str().unwrap_or("").to_string()
}

fn group_of(tab: &str) -> String {
    tabs().iter().find(|t| t["id"].as_str() == Some(tab)).and_then(|t| t["chat"].as_str().map(str::to_string)).unwrap_or_default()
}

fn group_tabs(group: &str) -> Vec<String> {
    tabs().iter().filter(|t| t["chat"].as_str().unwrap_or("") == group).filter_map(|t| t["id"].as_str().map(str::to_string)).collect()
}

// Shows tab `id`, and with it the group it is in.
fn set_cur(id: &str) {
    if cur().as_deref() != Some(id) {
        ab::set("browser_cur", json!(id));
    }
    let g = group_of(id);
    if st()["browser_group"].as_str() != Some(g.as_str()) {
        ab::set("browser_group", json!(g));
    }
    if st()["browser_group_cur"][g.as_str()].as_str() != Some(id) {
        let mut m = st()["browser_group_cur"].as_object().cloned().unwrap_or_default();
        m.insert(g, json!(id));
        ab::set("browser_group_cur", Value::Object(m));
    }
}

// Shows group `g`: the tab it last showed, else its first. False: it has no tabs.
fn show_group(g: &str) -> bool {
    let ids = group_tabs(g);
    let last = st()["browser_group_cur"][g].as_str().map(str::to_string).filter(|t| ids.contains(t));
    match last.or_else(|| ids.first().cloned()) {
        Some(tab) => {
            set_cur(&tab);
            true
        }
        None => false,
    }
}

fn new_id() -> String {
    let now = ab::context()["now"].as_f64().unwrap_or(0.0);
    let n = tabs().len();
    format!("b{}{n}", (now * 1000.0) as i64 % 1_000_000_000)
}

// Adds a tab and loads it (hidden until it's the one showing). Returns its id.
fn new_tab(url: &str, chat: Option<&str>, select: bool) -> String {
    let id = new_id();
    let mut list = tabs();
    let mut t = json!({ "id": id, "url": url });
    if let Some(c) = chat {
        t["chat"] = json!(c);
    }
    list.push(t);
    ab::set("browser_tabs", Value::Array(list.clone()));
    ab::run(json!({ "do": "browser.navigate", "tab": id, "url": url }));
    if select || cur().is_none() {
        // The state write above isn't in the context yet: set what set_cur would.
        let g = chat.unwrap_or("").to_string();
        ab::set("browser_cur", json!(id));
        ab::set("browser_group", json!(g));
        let mut m = st()["browser_group_cur"].as_object().cloned().unwrap_or_default();
        m.insert(g, json!(id));
        ab::set("browser_group_cur", Value::Object(m));
    }
    id
}

fn close_tab(id: &str) {
    let list = tabs();
    let Some(at) = list.iter().position(|t| t["id"].as_str() == Some(id)) else { return };
    let g = list[at]["chat"].as_str().unwrap_or("").to_string();
    let rest: Vec<Value> = list.iter().filter(|t| t["id"].as_str() != Some(id)).cloned().collect();
    let same: Vec<&Value> = rest.iter().filter(|t| t["chat"].as_str().unwrap_or("") == g).collect();
    // An agent's last tab closed by hand stays closed until its address changes.
    if !g.is_empty() && same.is_empty() {
        let mut d = st()["browser_dismissed"].as_object().cloned().unwrap_or_default();
        let url = ab::context()["browser"]["tabs"][id]["url"].as_str().map(origin).unwrap_or_default();
        d.insert(g.clone(), json!(url));
        ab::set("browser_dismissed", Value::Object(d));
    }
    let state = st();
    let next = if state["browser_cur"] == id {
        let before = list[..at].iter().filter(|t| owner(t) == g).count();
        same.get(before.min(same.len().saturating_sub(1))).map(|t| tab_id(t))
    } else { state["browser_cur"].as_str() };
    replace_tabs(&state, &rest, next);
    ab::run(json!({ "do": "browser.close", "tab": id }));
}

// "http://host:port/path" -> "http://host:port".
fn origin(url: &str) -> String {
    match url.find("://") {
        Some(i) => {
            let rest = &url[i + 3..];
            let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            url[..i + 3 + end].to_string()
        }
        None => url.to_string(),
    }
}

fn open_tile() {
    if tile_open() {
        return;
    }
    let s = st();
    let mut tt = s["tile_tab"].as_object().cloned().unwrap_or_default();
    tt.insert("term:browser".into(), json!(cur_tab()));
    ab::set("tile_tab", Value::Object(tt));
    let mut list = s["term_tiles"].as_array().cloned().unwrap_or_default();
    list.push(json!({ "id": "browser", "kind": "browser", "label": "Browser", "cwd": "" }));
    ab::set("term_tiles", Value::Array(list));
    if tabs().is_empty() {
        new_tab(&home(), None, true);
    }
    ab::run(json!("tiles.pin_all"));
}

fn close_tile() {
    if ab::context()["browser"]["detached"] == true { ab::run(json!("browser.dock")); }
    let list: Vec<Value> = st()["term_tiles"].as_array().cloned().unwrap_or_default().into_iter().filter(|t| t["kind"].as_str() != Some("browser")).collect();
    ab::set("term_tiles", Value::Array(list));
    let mut slots = st()["tile_slots"].clone();
    if let Some(o) = slots.as_object_mut() {
        o.remove("term:browser");
    }
    ab::set("tile_slots", slots);
    clear_span();
    ab::run(json!({ "do": "browser.blur" }));
}

// The tile opens one cell big, like any other; a size given by hand (⌃⌘⇧ arrows) lasts until it is closed.
fn clear_span() {
    let mut spans = st()["tile_spans"].as_object().cloned().unwrap_or_default();
    if spans.remove("term:browser").is_some() {
        ab::set("tile_spans", Value::Object(spans));
    }
}

// ---- Agents' dev servers ----

// settings `browser.dev_servers` {name: {match?, url?, url_command?}}: a listening process whose command
// line contains `match` and whose folder is inside the agent's folder is that agent's dev server. Its
// address is `url_command`'s output (run in the agent's folder) or `url` with {port}. Rules apply to every
// agent whatever its repo (a worktree outside the repo's usual folders isn't always labelled with it).
fn rules() -> Vec<Value> {
    conf()["dev_servers"].as_object().map(|o| o.values().filter(|r| r.is_object()).cloned().collect()).unwrap_or_default()
}

// The first rule with a server listening in `dir`, and that server's port.
fn server_in(listeners: &[Listener], dir: &str) -> Option<(Value, u16)> {
    rules().into_iter().find_map(|r| server_port(listeners, dir, Some(&r)).map(|p| (r, p)))
}

// Every listening process: (pid, port, cwd, command), from one lsof and one ps.
const LISTENERS: &str = r#"out=$(lsof -nP -iTCP -sTCP:LISTEN -Fpn 2>/dev/null); pids=$(printf '%s\n' "$out" | sed -n 's/^p//p' | sort -u | paste -sd, -); [ -z "$pids" ] && exit 0; printf '%s\n' "$out"; echo ---; lsof -a -d cwd -p "$pids" -Fpn 2>/dev/null; echo ---; ps -o pid=,command= -p "$pids" 2>/dev/null"#;

struct Listener {
    port: u16,
    cwd: String,
    command: String,
}

fn parse_listeners(text: &str) -> Vec<Listener> {
    let mut parts = text.split("\n---\n");
    let (ports, cwds, cmds) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let mut by_pid: BTreeMap<String, (Vec<u16>, String, String)> = BTreeMap::new();
    let mut pid = String::new();
    for line in ports.lines() {
        if let Some(p) = line.strip_prefix('p') {
            pid = p.to_string();
        } else if let Some(n) = line.strip_prefix('n') {
            if let Some(port) = n.rsplit(':').next().and_then(|p| p.parse::<u16>().ok()) {
                let e = by_pid.entry(pid.clone()).or_default();
                if !e.0.contains(&port) {
                    e.0.push(port);
                }
            }
        }
    }
    for line in cwds.lines() {
        if let Some(p) = line.strip_prefix('p') {
            pid = p.to_string();
        } else if let Some(n) = line.strip_prefix('n') {
            if let Some(e) = by_pid.get_mut(&pid) {
                e.1 = n.to_string();
            }
        }
    }
    for line in cmds.lines() {
        let line = line.trim_start();
        if let Some((p, c)) = line.split_once(' ') {
            if let Some(e) = by_pid.get_mut(p) {
                e.2 = c.trim().to_string();
            }
        }
    }
    let mut out = vec![];
    for (_, (ports, cwd, command)) in by_pid {
        for port in ports {
            out.push(Listener { port, cwd: cwd.clone(), command: command.clone() });
        }
    }
    out
}

// macOS reports /tmp as /private/tmp: compare without the prefix.
fn plain(path: &str) -> &str {
    path.strip_prefix("/private").filter(|p| p.starts_with("/tmp") || p.starts_with("/var")).unwrap_or(path)
}

fn inside(path: &str, dir: &str) -> bool {
    let (p, d) = (plain(path), plain(dir).trim_end_matches('/'));
    !d.is_empty() && (p == d || p.starts_with(&format!("{d}/")))
}

// The dev server of the agent in `dir`: the rule's match, else (no rule) the lowest port.
fn server_port(listeners: &[Listener], dir: &str, rule: Option<&Value>) -> Option<u16> {
    let needle = rule.and_then(|r| r["match"].as_str()).unwrap_or("");
    let mut ports: Vec<u16> = listeners.iter().filter(|l| inside(&l.cwd, dir) && (needle.is_empty() || l.command.contains(needle))).map(|l| l.port).collect();
    ports.sort();
    ports.first().copied()
}

fn chat_of(id: &str) -> Option<Value> {
    ab::context()["chats"].as_array().and_then(|cs| cs.iter().find(|c| c["id"].as_str() == Some(id)).cloned())
}

// The agent's tab: the one its group last showed, else its first.
fn tab_of_chat(chat: &str) -> Option<String> {
    let ids = group_tabs(chat);
    st()["browser_group_cur"][chat].as_str().map(str::to_string).filter(|t| ids.contains(t)).or_else(|| ids.first().cloned())
}

// Opens (or shows) the agent's tab at `url`.
fn show_agent_tab(chat: &str, url: &str, select: bool) {
    // A delayed dev-server lookup can finish after chat.closed.
    if !chat_of(chat).is_some_and(|c| c["open"] == true) { return; }
    match tab_of_chat(chat) {
        Some(tab) => {
            let at = ab::context()["browser"]["tabs"][tab.as_str()]["url"].as_str().map(origin).unwrap_or_default();
            if at != origin(url) {
                ab::run(json!({ "do": "browser.navigate", "tab": tab, "url": url }));
            }
            if select {
                set_cur(&tab);
            }
        }
        None => {
            new_tab(url, Some(chat), select);
        }
    }
}

// Finds the agent's dev server and hands its address to `then` (None: nothing is listening there).
fn find_server(chat: Value, then: impl FnOnce(Option<String>) + 'static) {
    let dir = chat["dir"].as_str().unwrap_or("").to_string();
    if dir.is_empty() {
        return then(None);
    }
    ab::shell(LISTENERS, json!({ "timeout": 10 }), move |r, _| {
        let listeners = parse_listeners(r["stdout"].as_str().unwrap_or(""));
        // A rule's server, else (asked for by hand, no rule fits) whatever listens on the lowest port there.
        let found = server_in(&listeners, &dir).map(|(r, p)| (Some(r), p)).or_else(|| server_port(&listeners, &dir, None).map(|p| (None, p)));
        let Some((rule, port)) = found else { return then(None) };
        let fallback = rule.as_ref().and_then(|r| r["url"].as_str()).unwrap_or("http://localhost:{port}").replace("{port}", &port.to_string());
        match rule.as_ref().and_then(|r| r["url_command"].as_str()).map(str::to_string) {
            Some(cmd) => ab::shell(&cmd, json!({ "cwd": dir, "timeout": 20 }), move |r, _| {
                let out = r["stdout"].as_str().unwrap_or("").lines().rev().map(str::trim).find(|l| l.starts_with("http")).map(str::to_string);
                then(Some(out.unwrap_or(fallback)));
            }),
            None => {
                then(Some(fallback));
                0
            }
        };
    });
}

fn open_for_chat(chat_id: String, by_hand: bool) {
    let Some(chat) = chat_of(&chat_id) else { return };
    if by_hand {
        // Asked for: forget an earlier close.
        let mut d = st()["browser_dismissed"].as_object().cloned().unwrap_or_default();
        if d.remove(&chat_id).is_some() {
            ab::set("browser_dismissed", Value::Object(d));
        }
    }
    let name = chat["name"].as_str().unwrap_or("this agent").to_string();
    find_server(chat, move |url| match url {
        Some(url) => {
            open_tile();
            let select = by_hand || selected_tile().as_deref() == Some(chat_id.as_str());
            show_agent_tab(&chat_id, &url, select);
        }
        None if by_hand => ab::notify(format!("No dev server is running in {name}'s folder yet.")),
        None => {}
    });
}

// Every few seconds: agents (on this Mac, in a repo with a dev_servers rule) whose dev server came up get a tab.
fn watch_servers() {
    if !tile_open() || conf()["auto_open"].as_bool() == Some(false) {
        return;
    }
    let ctx = ab::context();
    let wanted: Vec<Value> = ctx["chats"].as_array().cloned().unwrap_or_default().into_iter().filter(|c| {
        c["open"].as_bool() == Some(true)
            && c["host"].as_str().unwrap_or("mac") == "mac"
            && c["id"].as_str().is_some_and(|id| tab_of_chat(id).is_none())
    }).collect();
    if wanted.is_empty() || rules().is_empty() {
        return;
    }
    ab::shell(LISTENERS, json!({ "timeout": 10 }), move |r, _| {
        let listeners = parse_listeners(r["stdout"].as_str().unwrap_or(""));
        for c in wanted {
            let (id, dir) = (c["id"].as_str().unwrap_or("").to_string(), c["dir"].as_str().unwrap_or("").to_string());
            if server_in(&listeners, &dir).is_none() {
                continue;
            }
            // Its server is up: work out the address (one more command) unless the user closed this tab.
            let dismissed = st()["browser_dismissed"][id.as_str()].as_str().map(str::to_string);
            find_server(c.clone(), move |url| {
                let Some(url) = url else { return };
                if dismissed.as_deref() == Some(origin(&url).as_str()) || tab_of_chat(&id).is_some() {
                    return;
                }
                let select = selected_tile().as_deref() == Some(id.as_str());
                show_agent_tab(&id, &url, select);
            });
        }
    });
}

// The browser follows the selected agent: its tab shows when its tile is selected.
fn follow_selection() {
    let snapshot = ab::call_sync("context.fields", json!([
        "state.tab_cur", "state.tab_sel", "data.browser_last_sel"
    ])).unwrap_or_else(|_| ab::context());
    let cur = snapshot["state"]["tab_cur"].as_str().unwrap_or("work");
    let sel = snapshot["state"]["tab_sel"][cur].as_str().unwrap_or("").to_string();
    let last = snapshot["data"]["browser_last_sel"].as_str().unwrap_or("");
    if sel == last {
        return;
    }
    ab::data("browser_last_sel", json!(sel));
    if conf()["follow_agent"].as_bool() == Some(false) || !tile_open() {
        return;
    }
    if !sel.starts_with("term:") && !sel.starts_with("cell:") {
        show_group(&sel);
    }
}

// Missing from a model snapshot can mean reconnecting or resuming. Only an
// explicit chat.closed event proves the user dismissed this particular owner.
#[derive(Clone, Copy, PartialEq)]
enum Cleanup<'a> {
    Idle,
    Manual,
    Closed(&'a str),
}

fn owner(t: &Value) -> &str { t["chat"].as_str().unwrap_or("") }
fn tab_id(t: &Value) -> &str { t["id"].as_str().unwrap_or("") }

// The group keeps its selected tab, or the first tab (the same fallback as
// show_group). Ignore old pointers to tabs that were moved or closed.
fn group_heads<'a>(list: &'a [Value], state: &Value) -> BTreeMap<&'a str, &'a str> {
    let mut heads = BTreeMap::new();
    for t in list {
        let (g, id) = (owner(t), tab_id(t));
        if state["browser_group_cur"][g] == id || !heads.contains_key(g) {
            heads.insert(g, id);
        }
    }
    heads
}

fn sweep(ctx: &Value, list: &[Value], mode: Cleanup) -> (Vec<Value>, Vec<String>) {
    let state = &ctx["state"];
    let now = ctx["now"].as_f64().unwrap_or(0.);
    let heads = group_heads(list, state);
    let idle: std::collections::BTreeSet<&str> = ctx["chats"].as_array().into_iter().flatten()
        .filter(|c| c["open"] == true && c["alive"] == true && c["offline"] != true
            && c["state"] == "idle" && !c["queued"].as_array().is_some_and(|q| !q.is_empty()))
        .filter_map(|c| c["id"].as_str()).collect();
    let mut keep = Vec::with_capacity(list.len());
    let mut close = Vec::new();
    for item in list {
        let mut t = item.clone();
        let (id, chat) = (tab_id(item), owner(item));
        let page = &ctx["browser"]["tabs"][id];
        if mode == Cleanup::Idle {
            if let Some(url) = page["url"].as_str().filter(|u| !u.is_empty() && *u != "about:blank" && !u.starts_with("data:")) {
                if t["last"] != url { t["last"] = json!(url); }
            }
            if let Some(icon) = page["favicon"].as_str().filter(|f| !f.is_empty()) {
                if t["icon"] != icon { t["icon"] = json!(icon); }
            }
        }
        if chat.is_empty() || id.is_empty() {
            keep.push(t);
            continue;
        }
        if mode == Cleanup::Closed(chat) {
            if t["pinned"] == true {
                // The agent no longer exists. Its pinned tabs become yours.
                if let Some(o) = t.as_object_mut() { o.remove("chat"); o.remove("idle_since"); }
                keep.push(t);
            } else {
                close.push(id.to_owned());
            }
            continue;
        }
        if !matches!(mode, Cleanup::Closed(_)) {
            // Chromium marks a tab idle_hidden only after 30 seconds without
            // display or a browser tool wake. A background click/read/type
            // wakes it too. Record transitions, never write on each tick.
            let parked = page["idle_hidden"] == true && page["shown"] != true && page["loading"] != true
                && state["browser_cur"] != id && ctx["browser"]["focused"] != id;
            if !parked || t["pinned"] == true {
                if let Some(o) = t.as_object_mut() { o.remove("idle_since"); }
            } else {
                let since = t["idle_since"].as_f64().filter(|s| *s > 0. && *s <= now);
                if since.is_none() && now > 0. { t["idle_since"] = json!(now); }
                if idle.contains(chat) && heads.get(chat).copied() != Some(id)
                    && (mode == Cleanup::Manual || since.is_some_and(|s| now - s >= 30. * 60.)) {
                    close.push(id.to_owned());
                    continue;
                }
            }
        }
        keep.push(t);
    }
    (keep, close)
}

// Commit the whole batch once. Closing tabs one by one from the same snapshot
// can resurrect an earlier tab and can briefly select a page about to close.
fn replace_tabs(state: &Value, rest: &[Value], next: Option<&str>) {
    let mut heads = group_heads(rest, state);
    let selected = next.and_then(|id| rest.iter().find(|t| tab_id(t) == id))
        .or_else(|| rest.iter().find(|t| owner(t).is_empty())).or_else(|| rest.first());
    if let Some(t) = selected { heads.insert(owner(t), tab_id(t)); }
    let current = json!(selected.map(tab_id));
    let group = selected.map(owner).unwrap_or("");
    let map = json!(heads);
    ab::set("browser_tabs", rest);
    if state["browser_cur"] != current { ab::set("browser_cur", current); }
    if state["browser_group"] != group { ab::set("browser_group", group); }
    if state["browser_group_cur"] != map { ab::set("browser_group_cur", map); }
}

fn cleanup(mode: Cleanup) {
    let ctx = ab::context();
    let state = &ctx["state"];
    let list = state["browser_tabs"].as_array().map(Vec::as_slice).unwrap_or_default();
    let (rest, close) = sweep(&ctx, list, mode);
    if rest != list {
        if rest.len() == list.len() && mode == Cleanup::Idle {
            ab::set("browser_tabs", rest);
        } else {
            replace_tabs(state, &rest, state["browser_cur"].as_str());
        }
        for id in &close { ab::run(json!({"do":"browser.close","tab":id})); }
    }
    if mode == Cleanup::Manual {
        ab::notify(match close.len() {
            0 => "No unused agent tabs to close".to_string(),
            1 => "Closed 1 unused agent tab".to_string(),
            n => format!("Closed {n} unused agent tabs"),
        });
    }
}

fn toggle_pin(id: &str) {
    let mut list = tabs();
    let Some(t) = list.iter_mut().find(|t| tab_id(t) == id) else { return };
    let Some(o) = t.as_object_mut() else { return };
    o.remove("idle_since");
    if o.remove("pinned") != Some(json!(true)) { o.insert("pinned".into(), json!(true)); }
    ab::set("browser_tabs", list);
}


// ---- Import from Chrome ----

fn env(name: &str) -> String {
    ab::call_sync("env", json!({ "name": name })).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
}

fn expand(path: &str) -> String {
    match path.strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", env("HOME")),
        None => path.to_string(),
    }
}

// The importer, run with the system's Python (it has what the importer needs built in).
fn chrome_import(args: &str) -> String {
    let source = ab::context()["settings"]["app"]["source_dir"].as_str().unwrap_or("~/dev/turtwig").to_string();
    format!("/usr/bin/python3 '{}/bin/chrome-import' {args}", expand(&source))
}

// The importer prints one JSON value; {error} says why it couldn't.
fn import_answer(r: &Value, err: Option<String>) -> Result<Value, String> {
    let out = r["stdout"].as_str().unwrap_or("").trim().lines().last().unwrap_or("").to_string();
    match ab::serde_json::from_str::<Value>(&out) {
        Ok(v) if v["error"].is_string() => Err(v["error"].as_str().unwrap_or("").to_string()),
        Ok(v) => Ok(v),
        Err(_) => Err(err.unwrap_or_else(|| r["stderr"].as_str().unwrap_or("the importer gave no answer").trim().to_string())),
    }
}

// Asks which profile and whether to go ahead (macOS asks its own questions once it runs).
fn import_chrome_ask() {
    ab::shell(&chrome_import("profiles"), json!({ "timeout": 120 }), |r, err| {
        let list = match import_answer(&r, err) {
            Ok(v) => v.as_array().cloned().unwrap_or_default(),
            // Chrome's folder can't be read (this Mac protects browsers' data from other apps): the tabs
            // can still come over, since Chrome itself is asked for those.
            Err(_) => {
                return ab::run(json!({
                    "do": "confirm",
                    "title": "Import Chrome's open tabs?",
                    "text": "This Mac doesn't let other apps read Chrome's data, so Chrome's logins can't be copied: sign in to sites here once, and this browser keeps its own logins. The tabs Chrome has open now can still be opened here. macOS will ask to let Turtwig control Chrome.",
                    "confirm": "Open the tabs",
                    "then": { "do": "browser.import_chrome_run", "tabs": true, "cookies": false }
                }));
            }
        };
        let wanted = conf()["chrome_profile"].as_str().unwrap_or("").to_string();
        let pick = list.iter().find(|p| p["dir"].as_str() == Some(wanted.as_str())).or_else(|| list.iter().find(|p| p["last_used"] == true)).or(list.first());
        let Some(pick) = pick else { return ab::notify("Chrome has no profiles on this Mac.") };
        let who = match (pick["name"].as_str().unwrap_or(""), pick["email"].as_str().unwrap_or("")) {
            (n, "") => n.to_string(),
            (n, e) => format!("{n} ({e})"),
        };
        let others = if list.len() > 1 { format!(" Chrome has {} profiles; to use another, set browser.chrome_profile in settings.", list.len()) } else { String::new() };
        ab::run(json!({
            "do": "confirm",
            "title": "Import from Chrome?",
            "text": format!("Copies the logins (cookies) of Chrome's profile {who} into this browser, and opens the tabs Chrome has open now. Chrome isn't changed. macOS will ask you to allow three things: controlling Chrome (for its tabs), reading Chrome's data, and Chrome's key in your Keychain (your Mac password).{others}"),
            "confirm": "Import",
            "then": { "do": "browser.import_chrome_run", "profile": pick["dir"] }
        }));
    });
}

fn import_tabs() {
    ab::shell(&chrome_import("tabs"), json!({ "timeout": 120 }), |r, err| {
        let list = match import_answer(&r, err) {
            Ok(v) => v.as_array().cloned().unwrap_or_default(),
            Err(e) => return ab::notify(format!("Couldn't get Chrome's tabs: {e}")),
        };
        let max = conf()["import_max_tabs"].as_u64().unwrap_or(30) as usize;
        let pages = ab::context()["browser"]["tabs"].clone();
        let mut have: Vec<String> = tabs().iter().filter_map(|t| t["id"].as_str().and_then(|id| pages[id]["url"].as_str()).or(t["last"].as_str()).or(t["url"].as_str()).map(str::to_string)).collect();
        let mut opened = 0;
        // One state write for all of them (each new_tab alone would read a list the last one hasn't reached yet).
        let mut all = tabs();
        let mut first = None;
        for (n, t) in list.iter().enumerate() {
            let Some(url) = t["url"].as_str() else { continue };
            if have.iter().any(|h| h == url) {
                continue;
            }
            if opened >= max {
                break;
            }
            have.push(url.to_string());
            let id = format!("{}c{n}", new_id());
            all.push(json!({ "id": id, "url": url }));
            ab::run(json!({ "do": "browser.navigate", "tab": id, "url": url }));
            first.get_or_insert(id);
            opened += 1;
        }
        ab::set("browser_tabs", Value::Array(all));
        if let Some(id) = first {
            ab::set("browser_cur", json!(id));
            ab::set("browser_group", json!(""));
        }
        let left = list.len().saturating_sub(have.len());
        ab::notify(match (opened, left) {
            (0, _) => "Chrome's tabs are already open here.".to_string(),
            (n, 0) => format!("Opened {n} of Chrome's tabs."),
            (n, more) => format!("Opened {n} of Chrome's tabs ({more} more left out; browser.import_max_tabs sets the limit)."),
        });
    });
}

fn import_chrome_run(args: Value) {
    let profile = args["profile"].as_str().unwrap_or("Default").to_string();
    let want_tabs = args["tabs"].as_bool() != Some(false);
    if args["cookies"].as_bool() == Some(false) {
        if want_tabs {
            import_tabs();
        }
        return;
    }
    open_tile();
    let home = Some(env("AGENT_BOX_HOME")).filter(|h| !h.is_empty()).unwrap_or_else(|| expand("~/.agent-box"));
    let file = format!("{home}/browser/chrome-cookies.json");
    ab::notify("Importing from Chrome: macOS may ask you to allow it.");
    // Long enough to type a password into the Keychain's dialog.
    ab::shell(&chrome_import(&format!("cookies --profile '{}' --out '{file}'", profile.replace('\'', ""))), json!({ "timeout": 300 }), move |r, err| {
        match import_answer(&r, err) {
            Ok(v) => {
                ab::data("browser_import", json!({ "read": v["cookies"], "skipped": v["skipped"], "tabs": want_tabs }));
                ab::run(json!({ "do": "browser.set_cookies", "file": file, "then": { "do": "browser.import_chrome_done", "set": "{{ .input.set // 0 }}", "refused": "{{ .input.refused // 0 }}", "error": "{{ .error // \"\" }}" } }));
            }
            Err(e) => {
                ab::notify(format!("Couldn't import Chrome's logins: {e}"));
                if want_tabs {
                    import_tabs();
                }
            }
        }
    });
}

fn init() {
    // Only mirror a local server origin. Never replay a link, token, query or form action.
    ab::action("browser.companion", |args,_| {
        let (Some(source),Some(id)) = (args["source"].as_str(),args["chat"].as_str()) else { return };
        if !tile_open() || tab_of_chat(id).is_some() || !chat_of(id).is_some_and(|c| c["open"] == true) { return; }
        let Some(tab) = tab_of_chat(source) else { return };
        let ctx = ab::context();
        let url = origin(ctx["browser"]["tabs"][tab.as_str()]["url"].as_str().unwrap_or(""));
        let Some(authority) = url.strip_prefix("http://").or_else(|| url.strip_prefix("https://")) else { return };
        let host = authority.split(':').next().unwrap_or("");
        if !authority.contains('@') && (host == "localhost" || host == "127.0.0.1" || host.ends_with(".localhost") || authority.starts_with("[::1]")) {
            new_tab(&url,Some(id),false);
        }
    });
    ab::action("browser.import_chrome", |_, _| import_chrome_ask());
    ab::action("browser.import_chrome_run", |args, _| import_chrome_run(args));
    ab::action("browser.import_chrome_done", |args, _| {
        let job = ab::context()["data"]["browser_import"].clone();
        ab::data("browser_import", Value::Null);
        let num = |v: &Value| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0);
        match args["error"].as_str().filter(|e| !e.is_empty()) {
            Some(e) => ab::notify(format!("Couldn't put Chrome's logins in this browser: {e}")),
            None => {
                let (set, refused, skipped) = (num(&args["set"]), num(&args["refused"]), num(&job["skipped"]));
                let left = refused + skipped;
                ab::notify(if left > 0 { format!("Imported {set} cookies from Chrome ({left} couldn't be copied). Reload a page to use them.") } else { format!("Imported {set} cookies from Chrome. Reload a page to use them.") });
            }
        }
        if job["tabs"].as_bool() != Some(false) {
            import_tabs();
        }
    });
    // The native window is just another host for these same tabs. All changes still
    // use the normal browser actions so agent ownership and last-selected tabs agree.
    ab::on("browser.window_command", |ev, _| {
        if ab::context()["browser"]["detached"] != true { return; }
        match ev["op"].as_str().unwrap_or("") {
            "select" => {
                if let Some(id) = ev["id"].as_str().filter(|id| tabs().iter().any(|t| t["id"] == *id)) { set_cur(id); }
            }
            "go" => ab::run(json!({"do":"browser.go","text":ev["text"]})),
            "new" => ab::run(json!("browser.new_tab")),
            "close" if cur().is_some() => ab::run(json!("browser.close_tab")),
            "close" => ab::run(json!("browser.dock")),
            what @ ("back"|"forward"|"reload") => ab::run(json!({"do":"browser.page","what":what})),
            _ => {}
        }
    });
    ab::on("browser.docked", |_, _| {
        if tile_open() { ab::run(json!("browser.reveal")); }
    });
    ab::action("browser.reveal", |_, _| {
        if ab::context()["browser"]["detached"] == true { ab::run(json!("browser.dock")); return; }
        if !tile_open() { return; }
        ab::run(json!("tiles.pin_all"));
        // The grid's height changes on docking. Reveal after layout and only if still docked.
        ab::after(100, || {
            let ctx = ab::context();
            if tile_open() && ctx["browser"]["detached"] != true {
                ab::run(json!({"do":"tiles.reveal","id":"term:browser",
                    "w":ctx["app"]["window"]["width"], "wh":ctx["app"]["window"]["height"]}));
            }
        });
    });
    ab::action("browser.open_tile", |_, _| open_tile());
    ab::action("browser.close_tile", |_, _| close_tile());
    ab::action("browser.new_tab", |args, _| {
        let url = args["url"].as_str().map(str::to_string).unwrap_or_else(home);
        open_tile();
        // In the group showing, unless told whose it is ("chat": "" for your own).
        let g = args["chat"].as_str().map(str::to_string).unwrap_or_else(group);
        let g = Some(g).filter(|g| !g.is_empty() && chat_of(g).is_some_and(|c| c["open"].as_bool() == Some(true)));
        let id = new_tab(&url, g.as_deref(), args["select"].as_bool() != Some(false));
        // A new tab is for typing where to go: the cursor is in the address field (again a moment later,
        // once the new page is up, in case making it moved the keyboard).
        if args["focus"].as_bool() != Some(false) && args["select"].as_bool() != Some(false) {
            if ab::context()["browser"]["detached"] == true {
                ab::run(json!("browser.location"));
                return;
            }
            for wait in [120, 450] {
                let id = id.clone();
                ab::after(wait, move || {
                    if cur().as_deref() == Some(&id) && ab::context()["browser"]["detached"] != true {
                        ab::run(json!({ "do": "input.focus", "id": "browser-url", "select": true }));
                    }
                });
            }
        }
    });
    ab::action("browser.cleanup", |_, _| cleanup(Cleanup::Manual));
    ab::action("browser.toggle_pin", |args, _| {
        if let Some(id) = args["id"].as_str().map(str::to_string).or_else(cur) {
            toggle_pin(&id);
        }
    });
    ab::on("chat.closed", |ev, _| {
        if let Some(chat) = ev["id"].as_str().filter(|id| !id.is_empty()) {
            cleanup(Cleanup::Closed(chat));
        }
    });
    ab::action("browser.close_tab", |args, _| {
        if let Some(id) = args["id"].as_str().map(str::to_string).or_else(cur) {
            close_tab(&id);
        }
    });
    ab::action("browser.select_tab", |args, _| {
        if let Some(id) = args["id"].as_str() {
            set_cur(id);
        }
    });
    // {by}: the next (or previous) tab of the group showing.
    ab::action("browser.cycle", |args, _| {
        let list = group_tabs(&group());
        if list.is_empty() {
            return;
        }
        let by = args["by"].as_i64().unwrap_or(1);
        let at = cur().and_then(|c| list.iter().position(|t| *t == c)).unwrap_or(0) as i64;
        let n = list.len() as i64;
        set_cur(&list[(((at + by) % n + n) % n) as usize]);
    });
    // {group}: show an agent's tabs (its chat id), or your own ("").
    ab::action("browser.select_group", |args, _| {
        show_group(args["group"].as_str().unwrap_or(""));
    });
    // The address bar: go there in the tab showing (a new one when there is none), and type in the page.
    ab::action("browser.go", |args, _| {
        let text = args["text"].as_str().unwrap_or("").trim().to_string();
        if text.is_empty() {
            return;
        }
        match cur() {
            Some(tab) => {
                ab::run(json!({ "do": "browser.navigate", "tab": tab, "url": text }));
                ab::after(80, move || ab::run(json!({ "do": "browser.focus", "tab": tab })));
            }
            None => {
                new_tab(&text, None, true);
            }
        }
    });
    ab::action("browser.page", |args, _| {
        let Some(tab) = args["tab"].as_str().map(str::to_string).or_else(cur) else { return };
        match args["what"].as_str().unwrap_or("") {
            "external" => {
                if let Some(url) = ab::context()["browser"]["tabs"][tab.as_str()]["url"].as_str() {
                    ab::run(json!({ "do": "open", "url": url }));
                }
            }
            what @ ("back" | "forward" | "reload" | "stop" | "focus") => {
                let mut a = json!({ "do": format!("browser.{what}"), "tab": tab });
                if args["hard"].as_bool() == Some(true) {
                    a["hard"] = json!(true);
                }
                ab::run(a);
                // A shortcut took the keyboard from the page: give it back.
                if what != "focus" && args["refocus"].as_bool() == Some(true) {
                    ab::after(60, move || ab::run(json!({ "do": "browser.focus", "tab": tab })));
                }
            }
            _ => {}
        }
    });
    // {chat?}: the selected agent's (or `chat`'s) app, in its own tab.
    ab::action("browser.open_for_chat", |args, _| {
        let chat = args["chat"].as_str().map(str::to_string).or_else(selected_tile).filter(|c| !c.starts_with("term:") && !c.starts_with("cell:"));
        match chat {
            Some(c) => open_for_chat(c, true),
            None => ab::notify("Select an agent's tile first."),
        }
    });
    // A page asked for a new window (target=_blank, window.open): a new tab, the same agent's.
    ab::on("browser.new_window", |ev, _| {
        let url = ev["url"].as_str().unwrap_or("");
        if url.is_empty() {
            return;
        }
        let from = ev["tab"].as_str().unwrap_or("");
        let chat = tabs().iter().find(|t| t["id"].as_str() == Some(from)).and_then(|t| t["chat"].as_str().map(str::to_string));
        new_tab(url, chat.as_deref(), true);
    });
    // Clicking in a page selects the browser tile (the ring), without taking the keyboard from the page.
    ab::on("browser.focused", |_, _| {
        if ab::context()["browser"]["detached"] == true {return;}
        if selected_tile().as_deref() != Some("term:browser") {
            let mut sel = st()["tab_sel"].as_object().cloned().unwrap_or_default();
            sel.insert(cur_tab(), json!("term:browser"));
            ab::set("tab_sel", Value::Object(sel));
            ab::data("browser_last_sel", json!("term:browser"));
        }
    });
    // Downloads go to ~/Downloads without asking: the notice says where.
    ab::on("browser.download", |ev, _| {
        let name = ev["name"].as_str().unwrap_or("a file");
        match ev["state"].as_str() {
            Some("started") => ab::notify(format!("Downloading {name}…")),
            Some("done") => ab::notify(format!("Downloaded {name} to your Downloads folder")),
            Some("failed") => ab::notify(format!("The download of {name} didn't finish")),
            _ => {}
        }
    });
    // Find in page: the bar under the address bar, the cursor in it.
    ab::action("browser.find_open", |_, _| {
        ab::set("browser_find", json!(true));
        ab::after(120, || ab::run(json!({ "do": "input.focus", "id": "browser-find", "select": true })));
    });
    ab::action("browser.find_close", |_, _| {
        if let Some(tab) = cur() {
            ab::run(json!({ "do": "browser.find", "tab": tab, "text": "" }));
            ab::set("browser_find", json!(false));
            ab::after(80, move || ab::run(json!({ "do": "browser.focus", "tab": tab })));
        } else {
            ab::set("browser_find", json!(false));
        }
    });
    // {tab?, chat}: a tab joins an agent's group (chat "" or "yours": back to your own). The agent's own tools
    // (turtwig_browser_*) then see and drive it. Needed when Turtwig couldn't tell whose page it is: every lab
    // agent runs in ~/code/lab, while its dev server runs in a worktree.
    ab::action("browser.link_tab", |args, _| {
        let Some(tab) = args["tab"].as_str().map(str::to_string).or_else(cur) else { return };
        let chat = args["chat"].as_str().unwrap_or("").to_string();
        let chat = if chat == "yours" { String::new() } else { chat };
        if !chat.is_empty() && !chat_of(&chat).is_some_and(|c| c["open"].as_bool() == Some(true)) {
            return ab::notify("That agent isn't open.");
        }
        let list: Vec<Value> = tabs().into_iter().map(|mut t| {
            if t["id"].as_str() == Some(tab.as_str()) {
                t.as_object_mut().unwrap().remove("idle_since");
                if chat.is_empty() { t.as_object_mut().unwrap().remove("chat"); } else { t["chat"] = json!(chat); }
            }
            t
        }).collect();
        if !list.iter().any(|t| tab_id(t) == tab) { return; }
        replace_tabs(&st(), &list, Some(&tab));
        // It was linked on purpose: an earlier close of this agent's tab no longer holds it back.
        if !chat.is_empty() {
            let mut d = st()["browser_dismissed"].as_object().cloned().unwrap_or_default();
            if d.remove(&chat).is_some() {
                ab::set("browser_dismissed", Value::Object(d));
            }
        }
        let who = if chat.is_empty() { "yours".to_string() } else { chat_of(&chat).and_then(|c| c["name"].as_str().map(str::to_string)).unwrap_or_default() };
        ab::notify(format!("Tab connected to {who}"));
    });
    ab::on("browser.dialog", |ev, _| {
        if let Some(m) = ev["message"].as_str().filter(|m| !m.is_empty()) {
            ab::notify(format!("Page says: {m}"));
        }
    });
    ab::on("start", |_, _| {
        // Once: the tile used to open 3 cells wide and 2 tall on its own; that size goes.
        if st()["browser_span_reset"].as_bool() != Some(true) {
            clear_span();
            ab::set("browser_span_reset", json!(true));
        }
        // Pages are gone after a restart. Agents' tabs load again at once, where they were (agents drive them
        // out of sight); your own load when you open them (the tile makes the page of the tab it shows), so a
        // restart doesn't load every page you had, and a page that brings the app down can't do it on every start.
        for t in tabs() {
            if t["chat"].as_str().is_none() {
                continue;
            }
            if let (Some(id), Some(url)) = (t["id"].as_str(), t["last"].as_str().or(t["url"].as_str())) {
                ab::run(json!({ "do": "browser.navigate", "tab": id, "url": url }));
            }
        }
        ab::every(250, follow_selection);
        ab::every(4000, || {
            watch_servers();
            cleanup(Cleanup::Idle);
        });
    });
}
