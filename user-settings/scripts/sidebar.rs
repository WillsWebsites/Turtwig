// The sidebar's agent list, organised like T3 Code's thread list: Pinned on top, Active under it
// (finished or waiting on you), then the Working, Snoozed and Settled shelves. This script only keeps the
// lists; which section an agent shows in is worked out by the settings' expressions from:
//   state.sb_pinned   [chat id, ..]        in pin order
//   state.sb_settled  {chat id: time}      settled then; any later activity brings the agent back
//   state.sb_snoozed  {chat id: wake time} hidden until then, or until it needs you
//   state.sb_seen     {chat id: time}      last looked at (a run finished since then reads "Completed")
//
// actions: sidebar.pin / unpin / settle / unsettle / wake / seen / unread {id},
//          sidebar.snooze {id, minutes | when: "tomorrow" | "next_week"}, sidebar.move {id, to: section}.

fn obj(v: &ab::Value) -> ab::Value {
    if v.is_object() { v.clone() } else { json!({}) }
}

fn now() -> f64 {
    ab::context()["now"].as_f64().unwrap_or(0.0)
}

fn id_of(args: &ab::Value) -> Option<String> {
    args["id"].as_str().filter(|s| !s.is_empty()).map(|s| s.to_string())
}

fn pinned() -> Vec<String> {
    ab::context()["state"]["sb_pinned"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default()
}

fn set_pinned(id: &str, on: bool) {
    let mut p = pinned();
    p.retain(|x| x != id);
    if on {
        p.push(id.to_string());
    }
    ab::set("sb_pinned", json!(p));
}

fn map_set(key: &str, id: &str, value: Option<f64>) {
    let mut m = obj(&ab::context()["state"][key]);
    if let Some(o) = m.as_object_mut() {
        match value {
            Some(v) => {
                o.insert(id.to_string(), json!(v));
            }
            None => {
                o.remove(id);
            }
        }
    }
    ab::set(key, m);
}

fn settle(id: &str) {
    set_pinned(id, false);
    map_set("sb_snoozed", id, None);
    // A second past now, so the turn that just ended doesn't count as new activity.
    map_set("sb_settled", id, Some(now() + 1.0));
}

fn activate(id: &str) {
    set_pinned(id, false);
    map_set("sb_snoozed", id, None);
    map_set("sb_settled", id, None);
}

// Ids of chats that are gone leave the lists, so they don't grow forever.
fn prune() {
    let ctx = ab::context();
    let Some(chats) = ctx["chats"].as_array() else { return };
    if chats.is_empty() {
        return;
    }
    let live: Vec<&str> = chats.iter().filter_map(|c| c["id"].as_str()).collect();
    let p = pinned();
    let kept: Vec<String> = p.iter().filter(|x| live.contains(&x.as_str())).cloned().collect();
    if kept.len() != p.len() {
        ab::set("sb_pinned", json!(kept));
    }
    for key in ["sb_settled", "sb_snoozed", "sb_seen"] {
        let m = obj(&ctx["state"][key]);
        let Some(o) = m.as_object() else { continue };
        let kept: ab::serde_json::Map<String, ab::Value> = o.iter().filter(|(k, _)| live.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
        if kept.len() != o.len() {
            ab::set(key, ab::Value::Object(kept));
        }
    }
}

fn init() {
    ab::action("sidebar.pin", |args, _| {
        if let Some(id) = id_of(&args) {
            map_set("sb_settled", &id, None);
            map_set("sb_snoozed", &id, None);
            set_pinned(&id, true);
        }
    });
    ab::action("sidebar.unpin", |args, _| {
        if let Some(id) = id_of(&args) {
            set_pinned(&id, false);
        }
    });
    ab::action("sidebar.settle", |args, _| {
        if let Some(id) = id_of(&args) {
            settle(&id);
        }
    });
    ab::action("sidebar.unsettle", |args, _| {
        if let Some(id) = id_of(&args) {
            map_set("sb_settled", &id, None);
        }
    });
    ab::action("sidebar.wake", |args, _| {
        if let Some(id) = id_of(&args) {
            map_set("sb_snoozed", &id, None);
        }
    });
    ab::action("sidebar.seen", |args, _| {
        if let Some(id) = id_of(&args) {
            map_set("sb_seen", &id, Some(now()));
        }
    });
    ab::action("sidebar.unread", |args, _| {
        if let Some(id) = id_of(&args) {
            map_set("sb_seen", &id, None);
        }
    });
    // minutes from now, or a clock time worked out by `date` (the script has no time zone of its own).
    ab::action("sidebar.snooze", |args, _| {
        let Some(id) = id_of(&args) else { return };
        let minutes = args["minutes"].as_f64().or(args["minutes"].as_str().and_then(|s| s.parse().ok()));
        if let Some(m) = minutes {
            set_pinned(&id, false);
            map_set("sb_settled", &id, None);
            map_set("sb_snoozed", &id, Some(now() + m * 60.0));
            return;
        }
        let cmd = match args["when"].as_str().unwrap_or("") {
            "tomorrow" => "date -v+1d -v9H -v0M -v0S +%s",
            "next_week" => "date -v+1d -v+mon -v9H -v0M -v0S +%s",
            _ => return,
        };
        ab::shell(cmd, json!({ "timeout": 5 }), move |r, _| {
            if let Ok(t) = r["stdout"].as_str().unwrap_or("").trim().parse::<f64>() {
                set_pinned(&id, false);
                map_set("sb_settled", &id, None);
                map_set("sb_snoozed", &id, Some(t));
            }
        });
    });
    // A row dropped on a section.
    ab::action("sidebar.move", |args, _| {
        let Some(id) = id_of(&args) else { return };
        match args["to"].as_str().unwrap_or("") {
            "pinned" => {
                map_set("sb_settled", &id, None);
                map_set("sb_snoozed", &id, None);
                set_pinned(&id, true);
            }
            "settled" => settle(&id),
            "active" => activate(&id),
            _ => {}
        }
    });
    ab::on("start", |_, _| {
        ab::after(5_000, prune);
        ab::every(600_000, prune);
    });
}
