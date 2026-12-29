// The model and effort popover by keyboard. ⌥⇧M opens it for the selected tile's chat (or the
// full-screen chat); while it's open (state.agent_model_menu):
//   ↑ ↓       highlight a model (state.model_menu_hi {chat, i}, an index into the popover's order)
//   ↩         switch to the highlighted model
//   1 … 9     switch straight to that model
//   ← →       reasoning effort down / up
//   Esc, ⌥⇧M  close
// Actions: model_menu.toggle, model_menu.move {by}, model_menu.pick {i?}, model_menu.effort {by}, model_menu.close.

fn ctx() -> Value {
    ab::context()
}

// The chat the popover is for: the open one, else the selected tile's, else the full-screen chat.
fn target() -> Option<String> {
    let c = ctx();
    if let Some(open) = c["state"]["agent_model_menu"].as_str() {
        return Some(open.to_string());
    }
    let tab = c["state"]["tab_cur"].as_str().unwrap_or("work").to_string();
    match c["state"]["tab_sel"][tab.as_str()].as_str() {
        Some("term:designer") => Some("designer".into()),
        Some(id) if !id.starts_with("term:") && !id.starts_with("cell:") => Some(id.to_string()),
        _ => c["selected"]["chat"]["id"].as_str().map(|s| s.to_string()),
    }
}

// The popover's models in the order it lists them: grouped by agent (sorted), settings order within.
fn models() -> Vec<Value> {
    let list = ctx()["settings"]["composer_models"].as_array().cloned().unwrap_or_default();
    let agent = |m: &Value| m["agent"].as_str().unwrap_or("claude").to_string();
    let mut agents: Vec<String> = list.iter().map(agent).collect();
    agents.sort();
    agents.dedup();
    agents.iter().flat_map(|a| list.iter().filter(|m| agent(m) == *a).cloned().collect::<Vec<_>>()).collect()
}

fn chat_of(id: &str) -> Value {
    ctx()["chats"].as_array().and_then(|cs| cs.iter().find(|c| c["id"].as_str() == Some(id)).cloned()).unwrap_or(Value::Null)
}

// What the chat is on now (a pending pick first): agent, model, effort.
fn current(id: &str) -> (String, String, String) {
    let c = ctx();
    let pick = &c["data"]["model_selection"][id];
    let chat = chat_of(id);
    let get = |k: &str| pick[k].as_str().or(chat[k].as_str()).unwrap_or("").to_string();
    let mut model = get("model");
    if model.is_empty() {
        model = chat["model_used"].as_str().unwrap_or("").to_string();
    }
    if id == "designer" {
        model = c["designer"]["model"].as_str().unwrap_or(&model).to_string();
    }
    let agent = if get("agent").is_empty() { "claude".into() } else { get("agent") };
    let mut effort = get("effort");
    if id == "designer" && effort.is_empty() {
        effort = c["data"]["effort"].as_str().unwrap_or("").to_string();
    }
    if effort.is_empty() {
        effort = "medium".into();
    }
    (agent, model, effort)
}

fn current_index(id: &str) -> usize {
    let (agent, model, _) = current(id);
    let model = model.to_lowercase();
    models()
        .iter()
        .position(|m| {
            m["agent"].as_str().unwrap_or("claude") == agent
                && (m["model"].as_str().or(m["id"].as_str()) == Some(model.as_str())
                    || m["match"].as_str().is_some_and(|x| !x.is_empty() && model.contains(x)))
        })
        .unwrap_or(0)
}

fn set_hi(id: &str, i: usize) {
    ab::set("model_menu_hi", json!({ "chat": id, "i": i }));
}

fn close() {
    ab::set("agent_model_menu", Value::Null);
    ab::set("model_menu_hi", Value::Null);
}

fn pick(id: &str, i: usize) {
    let list = models();
    let Some(m) = list.get(i) else { return };
    let agent = m["agent"].as_str().unwrap_or("claude");
    let model = if m.get("model").is_some() { m["model"].as_str().unwrap_or("").to_string() } else { m["id"].as_str().unwrap_or("").to_string() };
    close();
    if id == "designer" {
        ab::run(json!({ "do": "designer.handoff", "agent": agent, "model": model }));
    } else {
        ab::run(json!({ "do": "model.select", "chat": id, "agent": agent, "model": model }));
    }
}

fn effort(id: &str, by: i64) {
    let c = ctx();
    let (agent, _, cur) = current(id);
    let chat = chat_of(id);
    let levels: Vec<String> = c["data"]["model_selection"][id]["levels"]
        .as_array()
        .or(chat["effort_levels"].as_array())
        .or(c["agents"][agent.as_str()]["effort_levels"].as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
        .filter(|l: &Vec<String>| !l.is_empty())
        .unwrap_or_else(|| {
            let base = ["low", "medium", "high", "xhigh"];
            let mut l: Vec<String> = base.iter().map(|s| s.to_string()).collect();
            if agent != "codex" {
                l.push("max".into());
            }
            l
        });
    let at = levels.iter().position(|l| *l == cur).unwrap_or(1) as i64;
    let next = (at + by).clamp(0, levels.len() as i64 - 1) as usize;
    if next as i64 == at {
        return;
    }
    let level = levels[next].clone();
    if id == "designer" {
        let model = c["designer"]["model"].as_str().unwrap_or("").to_string();
        ab::run(json!({ "do": "designer.handoff", "agent": "claude", "model": model, "effort": level }));
    } else {
        // Publish before queuing the action so the very next keypress starts from this value.
        let mut picks = c["data"]["model_selection"].as_object().cloned().unwrap_or_default();
        let mut picked = picks.get(id).cloned().filter(Value::is_object).unwrap_or_else(|| json!({"agent": agent, "model": current(id).1, "levels": levels}));
        picked["effort"] = json!(level);
        picks.insert(id.to_string(), picked);
        ab::data("model_selection", picks);
        let mut seqs = c["data"]["model_key_seq"].as_object().cloned().unwrap_or_default();
        let seq = seqs.get(id).and_then(Value::as_u64).unwrap_or(0) + 1;
        seqs.insert(id.to_string(), json!(seq));
        ab::data("model_key_seq", seqs);
        ab::run(json!({ "do": "model.select", "chat": id, "effort": level, "key_seq": seq }));
    }
}

fn init() {
    ab::action("model_menu.toggle", |_, _| {
        if !ctx()["state"]["agent_model_menu"].is_null() {
            close();
            return;
        }
        let Some(id) = target() else {
            ab::notify("Select an agent tile first.");
            return;
        };
        ab::set("agent_model_menu", json!(id));
        set_hi(&id, current_index(&id));
    });
    ab::action("model_menu.close", |_, _| close());
    ab::action("model_menu.move", |args, _| {
        let Some(id) = target() else { return };
        let n = models().len() as i64;
        if n == 0 {
            return;
        }
        let st = &ctx()["state"]["model_menu_hi"];
        let at = if st["chat"].as_str() == Some(id.as_str()) { st["i"].as_i64().unwrap_or(0) } else { current_index(&id) as i64 };
        let by = args["by"].as_i64().unwrap_or(1);
        set_hi(&id, (at + by).rem_euclid(n) as usize);
    });
    ab::action("model_menu.pick", |args, _| {
        let Some(id) = target() else { return };
        let i = match args["i"].as_i64().or(args["i"].as_str().and_then(|s| s.parse().ok())) {
            Some(i) => i as usize,
            None => {
                let st = &ctx()["state"]["model_menu_hi"];
                if st["chat"].as_str() == Some(id.as_str()) { st["i"].as_u64().unwrap_or(0) as usize } else { current_index(&id) }
            }
        };
        pick(&id, i);
    });
    ab::action("model_menu.effort", |args, _| {
        let Some(id) = target() else { return };
        effort(&id, args["by"].as_i64().unwrap_or(1));
    });
    // A popover closed by a click drops its keyboard highlight, so the next open starts fresh.
    ab::every(500, || {
        let c = ab::call_sync("context.fields", json!([
            "state.agent_model_menu", "state.model_menu_hi"
        ])).unwrap_or_else(|_| ctx());
        if c["state"]["agent_model_menu"].is_null() && !c["state"]["model_menu_hi"].is_null() {
            ab::set("model_menu_hi", Value::Null);
        }
    });
}
