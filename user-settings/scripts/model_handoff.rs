const DESIGNER_BRIEF: &str = "You are the live designer for the Turtwig app, continuing the designer's work on another model. The user is watching the app: every save of settings.jsonc in this folder reloads the window and animates the change. Before your first change, read SETTINGS.md here; it documents every setting and holds the full defaults. Edit only settings.jsonc and keep the user's existing overrides. Prefer small `patch` ops on default nodes by id (move, set, insert, replace, remove) over copying whole components or views. Give nodes you add or move a stable `id`. After each save, read problems.txt and fix whatever it lists. To see the app as the user does, read inspect.json (live state and layout) and activity.log, or write {\"do\": \"app.snapshot\"} to run.json and then read snapshot.png. When a change needs behavior the settings can't express, write a Rust script in scripts/<name>.rs (see Scripts in SETTINGS.md). Reply in one or two plain sentences.";

fn selection(chat: &str, pick: Value) {
    let ctx = ab::context();
    let mut picks = ctx["data"]["model_selection"].as_object().cloned().unwrap_or_default();
    picks.insert(chat.to_string(), pick);
    ab::data("model_selection", picks);
    let id = chat.to_string();
    ab::after(250, move || settle(id, 40));
}

fn settle(id: String, left: usize) {
    let ctx = ab::context();
    let picked = &ctx["data"]["model_selection"][id.as_str()];
    let current = ctx["chats"].as_array().and_then(|cs| cs.iter().find(|c| c["id"].as_str() == Some(id.as_str())));
    let settled = current.is_some_and(|c| c["agent"] == picked["agent"] && c["model"] == picked["model"] && c["effort"] == picked["effort"]);
    if settled || left == 0 {
        let mut picks = ctx["data"]["model_selection"].as_object().cloned().unwrap_or_default();
        picks.remove(&id);
        ab::data("model_selection", picks);
    } else {
        ab::after(250, move || settle(id, left - 1));
    }
}

fn choose(args: Value) {
    let ctx = ab::context();
    let id = args["chat"].as_str().unwrap_or("").to_string();
    let Some(chat) = ctx["chats"].as_array().and_then(|cs| cs.iter().find(|c| c["id"].as_str() == Some(id.as_str()))) else {
        ab::notify("Couldn't find this conversation.");
        return;
    };
    let host = chat["host"].as_str().unwrap_or("mac").to_string();
    // What's typed in the message box rides through the switch (like T3 Code, whose draft is per
    // thread and independent of the model picked for it).
    let draft = draft_of(&id);
    let mut request = json!({"subtype": "select_model"});
    for key in ["agent", "model", "effort"] {
        if let Some(value) = args.get(key) { request[key] = value.clone(); }
    }
    let id2 = id.clone();
    ab::daemon_on(Some(&host), "chat_control", json!({"chat_id": id, "request": request}), move |r, err| {
        if let Some(err) = err {
            ab::notify(format!("Couldn't change model settings: {err}"));
        } else {
            let mut pick = r["selection"].clone();
            pick["levels"] = r["levels"].clone();
            selection(&id2, pick);
            keep_draft(id2, draft);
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
}
