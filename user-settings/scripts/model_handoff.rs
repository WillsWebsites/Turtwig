const DESIGNER_BRIEF: &str = "You are the live designer for the Turtwig app, continuing the designer's work on another model. The user is watching the app: every save of settings.jsonc in this folder reloads the window and animates the change. Before your first change, read SETTINGS.md here; it documents every setting and holds the full defaults. Edit only settings.jsonc and keep the user's existing overrides. Prefer small `patch` ops on default nodes by id (move, set, insert, replace, remove) over copying whole components or views. Give nodes you add or move a stable `id`. After each save, read problems.txt and fix whatever it lists. To see the app as the user does, read inspect.json (live state and layout) and activity.log, or write {\"do\": \"app.snapshot\"} to run.json and then read snapshot.png. When a change needs behavior the settings can't express, write a Rust script in scripts/<name>.rs (see Scripts in SETTINGS.md). Reply in one or two plain sentences.";

// The picker is optimistic. A revision never repeats, even after a save has started, so an older
// response or timer cannot overwrite a newer keypress.
thread_local! {
    static REVISION: std::cell::RefCell<std::collections::HashMap<String, u64>> = std::cell::RefCell::new(std::collections::HashMap::new());
    static PENDING: std::cell::RefCell<std::collections::HashMap<String, (u64, Value)>> = std::cell::RefCell::new(std::collections::HashMap::new());
    static INFLIGHT: std::cell::RefCell<std::collections::HashSet<String>> = std::cell::RefCell::new(std::collections::HashSet::new());
    static FAST_SENT: std::cell::RefCell<std::collections::HashMap<String, String>> = std::cell::RefCell::new(std::collections::HashMap::new());
}
fn revision(id: &str) -> u64 { REVISION.with(|r| *r.borrow().get(id).unwrap_or(&0)) }
fn selection(id: &str, pick: Value) {
    let mut picks = ab::context()["data"]["model_selection"].as_object().cloned().unwrap_or_default();
    picks.insert(id.to_string(), pick);
    ab::data("model_selection", picks);
}
fn settle(id: String, gen: u64, key_seq: u64, left: usize) {
    if revision(&id) != gen || PENDING.with(|p| p.borrow().contains_key(&id)) || INFLIGHT.with(|p| p.borrow().contains(&id)) { return; }
    let ctx = ab::context();
    if ctx["data"]["model_key_seq"][id.as_str()].as_u64().unwrap_or(0) != key_seq { return; }
    let picked = &ctx["data"]["model_selection"][id.as_str()];
    let current = ctx["chats"].as_array().and_then(|cs| cs.iter().find(|c| c["id"].as_str() == Some(id.as_str())));
    let settled = current.is_some_and(|c| c["agent"] == picked["agent"] && c["model"] == picked["model"] && c["effort"] == picked["effort"]);
    if settled || left == 0 {
        let mut picks = ctx["data"]["model_selection"].as_object().cloned().unwrap_or_default();
        picks.remove(&id);
        ab::data("model_selection", picks);
    } else { ab::after(250, move || settle(id, gen, key_seq, left - 1)); }
}
fn current_pick(chat: &Value) -> Value {
    let id = chat["id"].as_str().unwrap_or("");
    let picked = &ab::context()["data"]["model_selection"][id];
    if picked.is_object() { return picked.clone(); }
    let model = chat["model"].as_str().filter(|m| !m.is_empty()).map(|m| json!(m)).unwrap_or_else(|| chat["model_used"].clone());
    json!({ "agent": chat["agent"].as_str().unwrap_or("claude"), "model": model, "effort": chat["effort"], "levels": chat["effort_levels"] })
}
fn flush(id: String, gen: u64) {
    if INFLIGHT.with(|f| f.borrow().contains(&id)) { return; }
    let Some(want) = PENDING.with(|p| {
        let mut p = p.borrow_mut();
        match p.get(&id) { Some((g, _)) if *g == gen => p.remove(&id).map(|(_, w)| w), _ => None }
    }) else { return };
    let ctx = ab::context();
    let host = ctx["chats"].as_array().and_then(|cs| cs.iter().find(|c| c["id"].as_str() == Some(id.as_str())))
        .and_then(|c| c["host"].as_str()).unwrap_or("mac").to_string();
    INFLIGHT.with(|f| { f.borrow_mut().insert(id.clone()); });
    let mut request = json!({"subtype": "select_model"});
    for key in ["agent", "model", "effort"] { if let Some(value) = want.get(key) { request[key] = value.clone(); } }
    let callback_id = id.clone();
    let key_seq = ctx["data"]["model_key_seq"][id.as_str()].as_u64().unwrap_or(0);
    // The same chat keeps its composer. Restoring a snapshot here can resurrect a sent draft.
    ab::daemon_on(Some(&host), "chat_control", json!({"chat_id": id, "request": request}), move |r, err| {
        INFLIGHT.with(|f| { f.borrow_mut().remove(&callback_id); });
        if let Some(next) = PENDING.with(|p| p.borrow().get(&callback_id).map(|(g, _)| *g)) {
            flush(callback_id, next);
            return;
        }
        if revision(&callback_id) != gen || ab::context()["data"]["model_key_seq"][callback_id.as_str()].as_u64().unwrap_or(0) != key_seq { return; }
        if let Some(err) = err {
            ab::notify(format!("Couldn't change model settings: {err}"));
            let mut picks = ab::context()["data"]["model_selection"].as_object().cloned().unwrap_or_default();
            picks.remove(&callback_id);
            ab::data("model_selection", picks);
        } else {
            let mut pick = r["selection"].clone();
            pick["levels"] = r["levels"].clone();
            selection(&callback_id, pick);
            ab::after(250, move || settle(callback_id, gen, key_seq, 40));
        }
    });
}
fn choose(args: Value) {
    let ctx = ab::context();
    let id = args["chat"].as_str().unwrap_or("").to_string();
    // A keypress queued before a newer keypress must not rewind the optimistic picker.
    if args["key_seq"].as_u64().is_some_and(|seq| seq < ctx["data"]["model_key_seq"][id.as_str()].as_u64().unwrap_or(0)) { return; }
    if args["key_seq"].is_null() {
        let mut seqs = ctx["data"]["model_key_seq"].as_object().cloned().unwrap_or_default();
        let seq = seqs.get(&id).and_then(Value::as_u64).unwrap_or(0) + 1;
        seqs.insert(id.clone(), json!(seq));
        ab::data("model_key_seq", seqs);
    }
    let Some(chat) = ctx["chats"].as_array().and_then(|cs| cs.iter().find(|c| c["id"].as_str() == Some(id.as_str()))).cloned() else {
        ab::notify("Couldn't find this conversation."); return;
    };
    let mut pick = current_pick(&chat);
    if args.get("agent").is_some_and(|a| *a != pick["agent"]) && args.get("effort").is_none() { pick["effort"] = Value::Null; pick["levels"] = Value::Null; }
    for key in ["agent", "model", "effort"] { if let Some(value) = args.get(key) { pick[key] = value.clone(); } }
    selection(&id, pick.clone());
    let gen = REVISION.with(|r| { let mut r = r.borrow_mut(); let n = r.entry(id.clone()).or_insert(0); *n += 1; *n });
    PENDING.with(|p| { p.borrow_mut().insert(id.clone(), (gen, pick)); });
    ab::after(180, move || flush(id, gen));
}

// Fast mode (state.fast_mode {chat: true}), as T3 Code's Standard / Fast: Claude's fastMode setting, Codex's
// priority service tier. Applied to the running process now, and again whenever the chat's process starts.
fn fast(args: Value) {
    let id = args["chat"].as_str().unwrap_or("").to_string();
    if id.is_empty() {
        return;
    }
    let mut all = ab::context()["state"]["fast_mode"].as_object().cloned().unwrap_or_default();
    // `on` from a template may come as "true" / "false"; none toggles.
    let on = match args.get("on") {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(t)) if t == "true" || t == "false" => t == "true",
        _ => all.get(&id).and_then(Value::as_bool) != Some(true),
    };
    if on { all.insert(id.clone(), json!(true)); } else { all.remove(&id); }
    ab::set("fast_mode", Value::Object(all));
    FAST_SENT.with(|f| f.borrow_mut().remove(&id));
    send_fast(&id, on);
}

fn send_fast(id: &str, on: bool) {
    let ctx = ab::context();
    let Some(chat) = ctx["chats"].as_array().and_then(|cs| cs.iter().find(|c| c["id"].as_str() == Some(id))).cloned() else { return };
    if chat["alive"].as_bool() == Some(false) || chat["transport"].as_str() != Some("sdk") {
        return;
    }
    let host = chat["host"].as_str().unwrap_or("mac").to_string();
    let launch = chat["launched_at"].to_string();
    let id2 = id.to_string();
    ab::daemon_on(Some(&host), "chat_control", json!({"chat_id": id, "request": {"subtype": "apply_flag_settings", "settings": {"fastMode": on}}}), move |_, err| {
        if err.is_none() {
            FAST_SENT.with(|f| f.borrow_mut().insert(id2, launch));
        }
    });
}

fn designer(args: Value) {
    if ab::context()["designer"]["working"].as_bool() == Some(true) {
        ab::notify("Wait for the designer's current turn to finish before changing providers.");
        return;
    }
    if ab::context()["data"]["designer_switching"].as_bool() == Some(true) { return; }
    ab::data("designer_switching", true);
    let session = ab::read("~/.agent-box/state/settings/designer-session").unwrap_or_default().trim().to_string();
    let model = args["model"].as_str().unwrap_or("").to_string();
    let agent = args["agent"].as_str().unwrap_or("claude").to_string();
    let effort = args.get("effort").cloned().unwrap_or(Value::Null);
    // The handoff makes a new chat; take the designer box's unsent text along to it.
    let draft = draft_of("designer");
    let root = ab::call_sync("env", json!({"name": "HOME"})).unwrap_or(Value::Null).as_str().unwrap_or("").to_string();
    let dir = format!("{root}/.agent-box/state/settings");
    let slug: String = dir.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let source = format!("{root}/.claude/projects/{slug}/{session}.jsonl");
    let source = if session.is_empty() { None } else { Some(source) };
    let brief = ab::context()["settings"]["designer"]["prompt"].as_str().unwrap_or(DESIGNER_BRIEF).to_string();
    ab::daemon_on(Some("mac"), "chat_control", json!({"chat_id": "designer", "request": {
        "subtype": "create_designer", "dir": dir, "agent": agent, "model": model,
        "source": source, "brief": brief, "effort": effort
    }}), move |r, err| {
        ab::data("designer_switching", false);
        if let Some(err) = err {
            ab::notify(format!("Couldn't change the designer model: {err}"));
        } else if let Some(id) = r["id"].as_str() {
            adopt_designer(id);
            if !draft.is_empty() {
                ab::run(json!({"do": "composer.set", "chat": "designer", "text": ""}));
            }
            keep_draft(id.to_string(), draft);
        }
    });
}

// The unsent text in a chat's message box (`.composers`, as last typed).
fn draft_of(chat: &str) -> String {
    ab::context()["composers"][chat].as_str().unwrap_or("").to_string()
}

// Puts `draft` in `chat`'s message box if the box is empty once the switch has landed, so a switch
// (or a new chat taking the conversation over) never loses what was typed. Text typed since is kept.
fn keep_draft(chat: String, draft: String) {
    if draft.trim().is_empty() {
        return;
    }
    ab::after(300, move || {
        if draft_of(&chat).is_empty() {
            ab::run(json!({"do": "composer.set", "chat": chat, "text": draft}));
        }
    });
}

fn adopt_designer(id: &str) {
    let ctx = ab::context();
    let st = &ctx["state"];
    let old = "term:designer";
    let tab = st["tile_tab"][old].as_str().or(st["tab_cur"].as_str()).unwrap_or("work");
    let mut tt = st["tile_tab"].as_object().cloned().unwrap_or_default();
    tt.insert(id.to_string(), json!(tab));
    tt.remove(old);
    ab::set("tile_tab", tt);
    let mut slots = st["tile_slots"].as_object().cloned().unwrap_or_default();
    let cell = slots.remove(old).unwrap_or(json!(0));
    slots.insert(id.to_string(), cell);
    ab::set("tile_slots", &slots);
    let mut tabs = st["tab_slots"].as_object().cloned().unwrap_or_default();
    tabs.insert(tab.to_string(), json!(slots));
    ab::set("tab_slots", tabs);
    let mut sel = st["tab_sel"].as_object().cloned().unwrap_or_default();
    sel.insert(tab.to_string(), json!(id));
    ab::set("tab_sel", sel);
    if !st[format!("tile_color:{old}").as_str()].is_null() {
        ab::set(&format!("tile_color:{id}"), &st[format!("tile_color:{old}").as_str()]);
    }
    ab::set("designer_open", false);
    ab::set("focus_term", Value::Null);
    ab::run(json!({"do": "chat.open", "chat": id}));
}

fn init() {
    ab::action("model.select", |args, _| choose(args));
    ab::action("model.handoff", |args, _| choose(args));
    ab::action("designer.handoff", |args, _| designer(args));
    ab::action("model.fast", |args, _| fast(args));
    // A chat in fast mode whose process (re)started: give the new process the setting too.
    ab::every(3000, || {
        let ctx = ab::context();
        let Some(on) = ctx["state"]["fast_mode"].as_object().cloned() else { return };
        for (id, v) in on {
            if v.as_bool() != Some(true) {
                continue;
            }
            let Some(chat) = ctx["chats"].as_array().and_then(|cs| cs.iter().find(|c| c["id"].as_str() == Some(id.as_str()))).cloned() else { continue };
            let launch = chat["launched_at"].to_string();
            if FAST_SENT.with(|f| f.borrow().get(&id) != Some(&launch)) {
                send_fast(&id, true);
            }
        }
    });
}
