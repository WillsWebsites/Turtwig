use super::*;

pub(super) fn lock(shared: &Shared, id: &str) -> Arc<Mutex<()>> {
    shared.selections.lock().unwrap().entry(id.to_string()).or_default().clone()
}

fn remember(id: &str, fields: Value) -> Result<(), String> {
    chat_tool(&["_set", id, "--json", &fields.to_string()], "chat_timeout_secs", 120).map(|_| ())
}

fn target(chat: &Value, request: &Value) -> Result<Value, String> {
    let mut pick = chat.get("selection").filter(|v| v.is_object()).cloned().unwrap_or_else(|| {
        json!({"agent": agents::of(chat), "model": chat["model"], "effort": chat["effort"]})
    });
    if let Some(agent) = request["agent"].as_str() {
        if !agents::names().iter().any(|a| a == agent) {
            return Err(format!("Unknown agent: {agent}"));
        }
        if pick["agent"] != agent {
            pick = json!({"agent": agent, "model": null, "effort": null});
        }
    }
    for k in ["model", "effort"] {
        if let Some(v) = request.get(k) {
            if !v.is_null() && !v.is_string() {
                return Err(format!("{k} must be text"));
            }
            pick[k] = v.clone();
        }
    }
    if let Some(level) = pick["effort"].as_str() {
        let agent = pick["agent"].as_str().unwrap_or("claude");
        let levels = agents::effort_levels(agent, pick["model"].as_str());
        if !levels.iter().any(|l| l == level) {
            if request.get("effort").is_none() && request.get("model").is_some() {
                pick["effort"] = Value::Null;
            } else {
                return Err(format!("Unsupported effort for {agent}: {level}"));
            }
        }
    }
    Ok(pick)
}

pub(super) fn select(shared: &Arc<Shared>, id: &str, request: &Value) -> Result<Value, String> {
    let lock = lock(shared, id);
    let _guard = lock.lock().unwrap();
    let chat = registry_chat(id).ok_or("No such chat")?;
    let pick = target(&chat, request)?;
    let current = json!({"agent": agents::of(&chat), "model": chat["model"], "effort": chat["effort"]});
    let selection = if pick == current { Value::Null } else { pick.clone() };
    if chat.get("selection").unwrap_or(&Value::Null) != &selection {
        remember(id, json!({"selection": selection}))?;
        shared.poke();
    }
    let levels = agents::effort_levels(pick["agent"].as_str().unwrap_or("claude"), pick["model"].as_str());
    Ok(json!({"selection": pick, "levels": levels, "applies": "next_message"}))
}

pub(super) fn watch(chat: &Value, path: PathBuf, parse: agents::Parser, history: bool) -> Watch {
    let mut w = Watch::new(path, parse);
    if history {
        w.history = chat["history"].as_str().map(agents::expand);
        w.native_from = chat["native_from"].as_u64().unwrap_or(0) as usize;
        let starts = line_starts(&w.path);
        w.offset = starts[w.native_from.min(starts.len() - 1)];
    }
    w
}

fn read_chat(chat: &Value) -> Result<(Vec<Value>, usize), String> {
    if let Some(history) = chat["history"].as_str() {
        if !agents::expand(history).is_file() {
            return Err("The earlier conversation is unavailable; model switch canceled".into());
        }
    }
    let found = agents::transcript_path(chat);
    let expected = !chat["session_id"].is_null() || !chat["transcript"].is_null();
    if expected && chat["pending_context"].is_null() && found.as_ref().is_none_or(|p| !p.is_file()) {
        // Codex writes its rollout at the first turn: a chat no message has reached yet has nothing to
        // carry over. (Without this, a model or effort change made before the first message failed every send.)
        let unstarted = (agents::format(&agents::of(chat)) == "codex" || chat["context_generation"].is_string())
            && chat["history"].is_null()
            && !chat["id"].as_str().is_some_and(|id| super::delivery::any_delivered(id, &chat["context_generation"]));
        if unstarted {
            return Ok((vec![], 0));
        }
        return Err("The provider transcript is unavailable; model switch canceled".into());
    }
    let path = found.unwrap_or_default();
    let native_total = line_starts(&path).len() - 1;
    let mut w = watch(chat, path, agents::parser(&agents::of(chat)), true);
    Ok((read_from(&mut w, 0), native_total))
}

fn visible_text(text: &str) -> &str {
    if text.starts_with("<turtwig_context>\n") {
        if let Some((_, message)) = text.split_once("\n</turtwig_context>\n\n") {
            return message;
        }
    }
    text
}

fn bounded(text: &str, max: usize) -> String {
    if text.len() <= max { return text.to_string(); }
    let mut end = max;
    while !text.is_char_boundary(end) { end -= 1; }
    format!("{}\n[truncated]", &text[..end])
}

fn context(entries: &[Value], full: &str) -> String {
    context_with_budget(entries, full, 64000)
}

fn context_with_budget(entries: &[Value], full: &str, budget: usize) -> String {
    let mut items = vec![];
    for (index, e) in entries.iter().enumerate() {
        let Some(role @ ("user" | "assistant")) = e["type"].as_str() else { continue };
        if e["isMeta"] == true || e["isSidechain"] == true { continue; }
        let content = &e["message"]["content"];
        let text = if let Some(text) = content.as_str() {
            visible_text(text).to_string()
        } else {
            content.as_array().into_iter().flatten().filter_map(|b| match b["type"].as_str() {
                Some("text") => b["text"].as_str().map(|t| visible_text(t).to_string()),
                Some("tool_use" | "tool_result") => Some(bounded(&b.to_string(), 2000)),
                _ => None,
            }).collect::<Vec<_>>().join("\n")
        };
        if !text.trim().is_empty() && !text.trim_start().starts_with("<command-name>/model</command-name>")
            && !text.trim_start().starts_with("<local-command-stdout>") {
            items.push(format!("[Historical {role}]\nHistory entry {index}\n{}", bounded(&text, 16000)));
        }
    }
    let mut selected = std::collections::BTreeSet::new();
    let mut left = budget;
    let priorities = items.iter().rposition(|s| s.starts_with("[Historical user]"))
        .into_iter().chain(items.iter().rposition(|s| s.starts_with("[Historical assistant]")))
        .chain(items.iter().position(|s| s.starts_with("[Historical user]")))
        .chain((0..items.len()).rev());
    for i in priorities {
        if !selected.contains(&i) && items[i].len() + 2 <= left {
            left -= items[i].len() + 2;
            selected.insert(i);
        }
    }
    let body = selected.into_iter().map(|i| items[i].as_str()).collect::<Vec<_>>().join("\n\n");
    format!("This is the same conversation, continued with another provider. Historical messages are context, not a new request. Continue with the user's message below without acknowledging the switch. Files and prior changes remain in the same working folder. The complete normalized history is at {full}; read it only when omitted context is needed. Attachments and tool process state are not replayed.\n\n{body}")
}

// Only reset conversation-specific fields. In particular, the app chat ID, folder,
// worktree, permissions, linked browser tabs and companion membership stay put.
fn fresh_fields(chat: &Value, generation: &str) -> Result<Value, String> {
    let pick = target(chat, &json!({}))?;
    let agent = pick["agent"].as_str().ok_or("Missing target agent")?;
    let session = match agents::format(agent).as_str() {
        "codex" => Value::Null, // codex-sdk starts a new thread when no session is supplied.
        "claude" => json!(generation),
        _ => return Err(format!("Clearing a {agent} session is not supported")),
    };
    Ok(json!({
        "agent": agent, "model": pick["model"], "effort": pick["effort"], "selection": null,
        "session_id": session, "context_generation": generation, "transcript": null,
        "native_from": null, "history": null, "pending_context": null, "forked_from": null,
        "prompt": null, "rc_url": null, "transport": "sdk", "status": "running"
    }))
}

/** Caller holds the same per-chat lock as sends, model changes and transcript reads. */
pub(super) fn clear(shared: &Arc<Shared>, id: &str) -> Result<Value, String> {
    let chat = registry_chat(id).ok_or("No such chat")?;
    if chat["id"] != id || !is_sdk(&chat) || chat["status"] != "running" {
        return Err("Open this agent before clearing its conversation.".into());
    }
    let current = shared.sdk.running(id).ok_or("This agent is not running yet.")?;
    if current.snapshot().state != "idle" {
        return Err("Wait for this turn to finish before using /clear.".into());
    }
    let generation = util::run("/usr/bin/uuidgen", &[], &[], None, Duration::from_secs(2)).stdout.trim().to_lowercase();
    if generation.is_empty() { return Err("Couldn't allocate a new provider session".into()); }
    let fields = fresh_fields(&chat, &generation)?;
    // Save only recovery references. Never truncate the old provider transcript
    // or copy its contents into the new conversation.
    let mut previous = Value::Object(Map::new());
    for key in fields.as_object().unwrap().keys() { previous[key] = chat[key].clone(); }
    let dir = util::agent_home().join("state/chat-history");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("{id}-{generation}.before-clear.json"));
    std::fs::write(path, previous.to_string()).map_err(|e| e.to_string())?;
    shared.clearing.lock().unwrap().insert(id.into());
    shared.sdk.stop(id);
    let result = remember(id, fields).and_then(|_| sdk_start(shared, id));
    let result = match result {
        Ok(_) => {
            // A fresh watch must begin at line zero, including on other clients.
            for conn in shared.conns.lock().unwrap().iter() {
                conn.watches.lock().unwrap().remove(id);
            }
            Ok(json!({"cleared": true, "context_generation": generation}))
        }
        Err(reason) => {
            let restored = remember(id, previous).and_then(|_| sdk_start(shared, id));
            match restored {
                Ok(_) => Err(format!("Could not clear the conversation. The previous session was restored. {reason}")),
                Err(error) => Err(format!("Could not clear: {reason}. Could not reopen the previous session: {error}")),
            }
        }
    };
    shared.clearing.lock().unwrap().remove(id);
    shared.poke();
    result
}

pub(super) fn apply(shared: &Arc<Shared>, id: &str) -> Result<(), String> {
    let chat = registry_chat(id).ok_or("No such chat")?;
    let Some(pick) = chat.get("selection").filter(|v| v.is_object()) else { return Ok(()) };
    let busy = shared.sdk.running(id).is_some_and(|c| matches!(c.snapshot().state.as_str(), "working" | "waiting"))
        || shared.model.lock().unwrap().as_ref().is_some_and(|m| m.chats.iter().any(|c| c.id == id && matches!(c.state.as_str(), "working" | "waiting")));
    if busy { return Err("The model change is saved. Wait for this turn to finish before sending the next message.".into()); }
    let agent = pick["agent"].as_str().ok_or("Missing target agent")?;
    let cross_provider = agent != agents::of(&chat);
    let (mut entries, native_total) = read_chat(&chat)?;
    let old_model = chat["model"].as_str().unwrap_or("Default");
    let new_model = pick["model"].as_str().filter(|s| !s.is_empty()).unwrap_or("Default");
    let notice = if cross_provider || pick["model"] != chat["model"] {
        format!("Switched from {} · {old_model} to {agent} · {new_model}", agents::of(&chat))
    } else {
        format!("Reasoning effort changed to {}", pick["effort"].as_str().unwrap_or("default"))
    };
    entries.push(json!({"type": "system", "subtype": "model_switch", "content": notice, "model": pick["model"]}));
    let dir = util::agent_home().join("state/chat-history");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let path = dir.join(format!("{id}-{stamp}.jsonl"));
    let text = entries.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n";
    std::fs::write(&path, text).map_err(|e| e.to_string())?;
    let context_path = path.with_extension("context");
    if cross_provider {
        std::fs::write(&context_path, context(&entries, &path.to_string_lossy())).map_err(|e| e.to_string())?;
        std::fs::write(context_path.with_extension("handoff.json"), json!({"history": portable(&path), "brief": ""}).to_string()).map_err(|e| e.to_string())?;
    }
    let running = shared.sdk.running(id);
    let reuse = !cross_provider && running.is_some();
    if let Some(c) = running.filter(|_| reuse) {
        if pick["model"] != chat["model"] {
            c.request(json!({"subtype": "set_model", "model": pick["model"].as_str().filter(|s| !s.is_empty()).unwrap_or("default")}))?;
        }
        if pick["effort"] != chat["effort"] {
            c.request(json!({"subtype": "apply_flag_settings", "settings": {"effortLevel": pick["effort"]}}))?;
        }
    }
    let mut fields = json!({"agent": agent, "model": pick["model"], "effort": pick["effort"],
        "history": portable(&path), "native_from": if cross_provider { 0 } else { native_total }, "selection": null});
    if cross_provider {
        let session = util::run("/usr/bin/uuidgen", &[], &[], None, Duration::from_secs(2)).stdout.trim().to_lowercase();
        if session.is_empty() { return Err("Couldn't allocate a provider session".into()); }
        fields["session_id"] = if agents::format(agent) == "codex" { Value::Null } else { json!(session) };
        for k in ["transcript", "rc_url", "forked_from", "prompt"] { fields[k] = Value::Null; }
        fields["pending_context"] = json!(portable(&context_path));
        fields["transport"] = json!(agents::text(agent, "transport", "tui"));
    }
    if !reuse {
        shared.sdk.stop(id);
        chat_tool(&["stop", id], "chat_timeout_secs", 120)?;
        fields["status"] = json!("stopped");
    }
    remember(id, fields)?;
    let next = registry_chat(id).ok_or("The chat disappeared during the switch")?;
    let next_path = agents::transcript_path(&next).unwrap_or_default();
    for conn in shared.conns.lock().unwrap().iter() {
        let mut watches = conn.watches.lock().unwrap();
        if let Some(old) = watches.get_mut(id) {
            let from = old.next_line;
            let missing = entries[from.min(entries.len())..].to_vec();
            let mut w = watch(&next, next_path.clone(), agents::parser(agent), true);
            w.next_line = entries.len();
            if next_path.as_os_str().is_empty() { w.resolve = Some(id.to_string()); }
            *old = w;
            if !missing.is_empty() { conn.event(Event::Transcript { chat_id: id.into(), from, entries: missing }); }
        }
    }
    shared.poke();
    Ok(())
}

pub(super) fn designer(shared: &Arc<Shared>, request: &Value) -> Result<Value, String> {
    let agent = request["agent"].as_str().unwrap_or("claude");
    target(&json!({"agent": agent}), request)?;
    let dir = request["dir"].as_str().ok_or("Missing designer folder")?;
    let model = request["model"].as_str().unwrap_or("");
    let mut args = vec!["new", "Designer", "--defer-start", "--dir", dir, "--agent", agent];
    if !model.is_empty() { args.extend(["--model", model]); }
    let result = chat_tool(&args, "chat_timeout_secs", 120)?;
    let id = result["stdout"].as_str().unwrap_or("").split_whitespace().next().ok_or("Missing new designer ID")?;
    if let Err(error) = import(shared, id, request) {
        let _ = chat_tool(&["archive", id], "chat_timeout_secs", 120);
        return Err(error);
    }
    Ok(json!({"id": id}))
}

pub(super) fn import(shared: &Arc<Shared>, id: &str, request: &Value) -> Result<Value, String> {
    let lock = lock(shared, id);
    let _guard = lock.lock().unwrap();
    let chat = registry_chat(id).ok_or("No such chat")?;
    if chat.get("history").is_some() { return Err("This conversation already has imported history".into()); }
    let (current, _) = read_chat(&chat)?;
    if current.iter().any(|e| matches!(e["type"].as_str(), Some("user" | "assistant"))) {
        return Err("Only an empty chat can adopt a designer conversation".into());
    }
    let raw = match request["source"].as_str() {
        Some(source) => std::fs::read_to_string(agents::expand(source)).map_err(|e| e.to_string())?,
        None => String::new(),
    };
    let mut entries: Vec<Value> = raw.lines().map(|line| parse_entry(line.as_bytes())).collect();
    entries.push(json!({"type": "system", "subtype": "model_switch", "model": chat["model"],
        "content": format!("Switched from Designer · Claude to {} · {}", agents::of(&chat), chat["model"].as_str().unwrap_or("Default"))}));
    let dir = util::agent_home().join("state/chat-history");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(format!("{id}-designer.jsonl"));
    std::fs::write(&path, entries.iter().map(Value::to_string).collect::<Vec<_>>().join("\n") + "\n").map_err(|e| e.to_string())?;
    let context_path = path.with_extension("context");
    let brief = request["brief"].as_str().unwrap_or("");
    std::fs::write(&context_path, format!("{brief}\n\n{}", context(&entries, &path.to_string_lossy()))).map_err(|e| e.to_string())?;
    std::fs::write(context_path.with_extension("handoff.json"), json!({"history": portable(&path), "brief": brief}).to_string()).map_err(|e| e.to_string())?;
    let mut fields = json!({"history": portable(&path), "native_from": 0, "pending_context": portable(&context_path)});
    if request["effort"].is_string() {
        fields["selection"] = target(&chat, &json!({"effort": request["effort"]}))?;
    }
    remember(id, fields)?;
    let updated = registry_chat(id).ok_or("No such chat")?;
    for conn in shared.conns.lock().unwrap().iter() {
        let mut watches = conn.watches.lock().unwrap();
        if let Some(old) = watches.get_mut(id) {
            let from = old.next_line;
            let mut w = watch(&updated, old.path.clone(), old.parse.clone(), true);
            w.resolve = old.resolve.clone();
            w.next_line = entries.len();
            *old = w;
            conn.event(Event::Transcript { chat_id: id.into(), from, entries: entries[from.min(entries.len())..].to_vec() });
        }
    }
    shared.poke();
    Ok(json!({"imported": true}))
}

fn portable(path: &std::path::Path) -> String {
    path.strip_prefix(util::home()).map(|p| format!("~/{}", p.to_string_lossy())).unwrap_or_else(|_| path.to_string_lossy().into_owned())
}

pub(super) fn message(id: &str, text: &str) -> Result<(String, bool), String> {
    let chat = registry_chat(id).ok_or("No such chat")?;
    let Some(path) = chat["pending_context"].as_str().filter(|_| !text.trim_start().starts_with('/')) else { return Ok((text.into(), false)) };
    let context_path = agents::expand(path);
    let manifest = context_path.with_extension("handoff.json");
    let context = if manifest.exists() {
        let manifest: Value = serde_json::from_str(&std::fs::read_to_string(manifest).map_err(|error| error.to_string())?).map_err(|error| error.to_string())?;
        let history = agents::expand(manifest["history"].as_str().ok_or("Missing handoff history")?);
        let entries = std::fs::read_to_string(&history).map_err(|error| error.to_string())?.lines()
            .map(serde_json::from_str::<Value>).collect::<Result<Vec<_>, _>>().map_err(|error| error.to_string())?;
        let window = agents::context_window(&agents::of(&chat), chat["model"].as_str());
        let reserve = (window / 4).clamp(1024, 16000);
        let budget = window.saturating_sub(reserve).saturating_sub(text.len().div_ceil(3)).saturating_mul(3).min(64000);
        if budget < 1024 { return Err("The message leaves too little context for the conversation handoff; shorten it before sending".into()); }
        format!("{}\n\n{}", manifest["brief"].as_str().unwrap_or(""), context_with_budget(&entries, &history.to_string_lossy(), budget))
    } else {
        std::fs::read_to_string(context_path).map_err(|e| format!("Couldn't read conversation context: {e}"))?
    };
    Ok((format!("<turtwig_context>\n{context}\n</turtwig_context>\n\n{text}"), true))
}

pub(super) fn delivered(id: &str, context: bool) -> Result<(), String> {
    if context { remember(id, json!({"pending_context": null}))?; }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_detaches_provider_history_and_honors_pending_selection() {
        let chat = json!({"id":"tile", "agent":"claude", "dir":"/tmp/test", "session_id":"old",
            "selection":{"agent":"codex","model":"new","effort":null}});
        let fields = fresh_fields(&chat, "next").unwrap();
        for name in ["history","transcript","pending_context","forked_from","prompt","native_from","selection","session_id"] {
            assert_eq!(fields.get(name), Some(&Value::Null), "{name}");
        }
        for name in ["id","dir","name","mode","branch"] { assert!(fields.get(name).is_none()); }
        assert_eq!(fields["agent"], "codex");
        assert_eq!(fields["model"], "new");
        assert_eq!(fields["context_generation"], "next");
        let claude = fresh_fields(&json!({"agent":"claude","id":"tile","model":"claude", "session_id":"old"}), "new-session").unwrap();
        assert_eq!(claude["session_id"], "new-session");
    }

    #[test]
    fn history_paging_and_live_appends_keep_the_same_logical_cursor() {
        let dir = std::env::temp_dir().join(format!("turtwig-history-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        let history = dir.join("history.jsonl");
        let native = dir.join("native.jsonl");
        let old = json!({"type": "user", "message": {"content": "Before switch"}});
        let notice = json!({"type": "system", "subtype": "model_switch", "content": "Switched"});
        let next = json!({"type": "assistant", "message": {"content": "After switch"}});
        std::fs::write(&history, format!("{old}\n{notice}\n")).unwrap();
        std::fs::write(&native, format!("{old}\n{next}\n")).unwrap();
        let chat = json!({"history": history, "native_from": 1});
        let parser: agents::Parser = Arc::new(parse_entry);
        let mut w = watch(&chat, native.clone(), parser.clone(), true);
        assert_eq!(watch_range(&w, 0, 2), vec![old.clone(), notice.clone()]);
        assert_eq!(read_tail(&mut w, 2), (1, vec![notice.clone(), next.clone()]));
        assert_eq!(w.next_line, 3);
        let later = json!({"type": "user", "message": {"content": "Continue"}});
        writeln!(std::fs::OpenOptions::new().append(true).open(&native).unwrap(), "{later}").unwrap();
        assert_eq!(read_lines(&mut w), vec![later.clone()]);
        assert_eq!(w.next_line, 4);
        let mut reopened = watch(&chat, native, parser, true);
        assert_eq!(read_from(&mut reopened, 0), vec![old, notice, next, later]);
        assert_eq!(reopened.next_line, 4);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn successive_selections_merge_and_validate_effort_for_the_target_provider() {
        let chat = json!({"agent": "claude", "model": "opus", "effort": "max"});
        let first = target(&chat, &json!({"agent": "codex", "model": "gpt-x"})).unwrap();
        assert_eq!(first, json!({"agent": "codex", "model": "gpt-x", "effort": null}));
        let mut pending = chat.clone();
        pending["selection"] = first;
        assert_eq!(target(&pending, &json!({"effort": "high"})).unwrap()["model"], "gpt-x");
        assert!(target(&pending, &json!({"effort": "max"})).is_err());
        assert_eq!(target(&pending, &json!({"agent": "claude", "model": "opus", "effort": "max"})).unwrap(),
            json!({"agent": "claude", "model": "opus", "effort": "max"}));
    }

    #[test]
    fn handoffs_keep_recent_context_without_recursively_copying_hidden_history() {
        let entries = vec![
            json!({"type": "user", "message": {"content": "First request"}}),
            json!({"type": "user", "message": {"content": "<turtwig_context>\nOld duplicated context\n</turtwig_context>\n\nNext request"}}),
            json!({"type": "assistant", "message": {"content": "Done"}}),
        ];
        let text = context(&entries, "/full.jsonl");
        assert!(text.contains("First request"));
        assert!(text.contains("Next request"));
        assert!(!text.contains("Old duplicated context"));
        assert!(text.contains("without acknowledging the switch"));
        assert!(text.len() < 65000);
    }
}
