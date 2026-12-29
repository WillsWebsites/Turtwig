// Scheduled jobs: work an agent asks Turtwig to repeat for its chat (watching a board, a queue, a build),
// with the result delivered into that chat, so the agent can tell you there. Before this an agent could
// only start its own cron or launchd task, which has no way to write in its tile.
//
// A job is `{id, chat, label, every (seconds), until (epoch seconds, or null: until stopped), command?,
// prompt?, cwd?}`:
//   - with a `command`: each time it is due, Turtwig runs it on this Mac (in `cwd`, default the chat's
//     folder). Printing nothing means "nothing new". When it prints something different from the last
//     time, the output is sent to the chat's agent as a turn it starts on its own (a small notice line in
//     the transcript, not a message from you), and the agent tells you what came in. Three failures in a
//     row are reported once.
//   - with only a `prompt`: the prompt is sent to the agent each time (skipped while it is working).
// The agent can end a reply with `chat.quiet_reply` ("(quiet)") when there is nothing worth your time.
//
// State `.state.jobs` (kept across restarts): { <id>: job + {created, next, last_run, last_news, runs,
// news, failures, last_error, last_result, history} }. `history` is the latest 30 runs, newest first:
// {at, result: "news" | "quiet" | "error" | "sent", text}. The tile header shows a clock for a chat that
// has jobs; a click opens their runs, with Run now and Stop (the TileJobs component).
// Jobs run only while Turtwig is open; a job that came due meanwhile runs once when it opens again.
// A job ends at `until`, when it is stopped (`job.cancel`), or when its chat is closed.
//
// Actions:
//   job.add    {id?, chat, label, every, until? | lasts? (seconds; default 24 h; until: "never"), command?, prompt?, cwd?}
//   job.cancel {id} | {chat}       stop one job, or every job of a chat
//   job.run    {id}                run it now
// Agents use the `turtwig_job` tool (bin/turtwig-mcp), which calls these for their own chat.

use std::cell::RefCell;
use std::collections::HashSet;

const MIN_EVERY: f64 = 60.0;
const DEFAULT_LASTS: f64 = 24.0 * 3600.0;
const OUTPUT_LIMIT: usize = 6000;

thread_local! {
    static RUNNING: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    /** Checks in a row a job's chat was nowhere to be found (its machine may only be reconnecting). */
    static MISSING: RefCell<std::collections::HashMap<String, u32>> = RefCell::new(Default::default());
    static SERIAL: RefCell<u64> = RefCell::new(0);
}

fn now() -> f64 {
    ab::context()["now"].as_f64().unwrap_or(0.0)
}

fn jobs() -> Value {
    let j = ab::state()["jobs"].clone();
    if j.is_object() { j } else { json!({}) }
}

fn save(all: Value) {
    if ab::state()["jobs"] != all {
        ab::set("jobs", all);
    }
}

fn update(id: &str, f: impl FnOnce(&mut Value)) {
    let mut all = jobs();
    if all[id].is_object() {
        f(&mut all[id]);
        save(all);
    }
}

fn fail(id: &str, error: &str) {
    ab::data("job_error", json!({ "id": id, "error": error }));
    ab::log(&format!("jobs: {id}: {error}"));
}

fn hash(text: &str) -> String {
    // FNV-1a: only to tell whether a command printed the same thing as last time.
    let mut h: u64 = 0xcbf29ce484222325;
    for b in text.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    format!("{h:x}")
}

fn clip(text: &str) -> String {
    if text.len() <= OUTPUT_LIMIT {
        return text.to_string();
    }
    let mut end = OUTPUT_LIMIT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n… ({} more bytes not shown)", &text[..end], text.len() - end)
}

/** Notes a run in the job's history (the latest 30, newest first), for the tile's popover. */
fn record(j: &mut Value, at: f64, result: &str, text: &str) {
    let mut line = text.lines().next().unwrap_or("").trim().to_string();
    if line.len() > 160 {
        let mut end = 160;
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        line.truncate(end);
        line.push('…');
    }
    let mut history = j["history"].as_array().cloned().unwrap_or_default();
    history.insert(0, json!({ "at": at, "result": result, "text": line }));
    history.truncate(30);
    j["history"] = Value::Array(history);
    j["last_result"] = json!(result);
}

fn quiet_mark() -> String {
    ab::context()["settings"]["chat"]["quiet_reply"].as_str().unwrap_or("(quiet)").to_string()
}

/** Sends the agent a turn it starts on its own: the transcript shows `summary` as a notice line, and the
agent gets `body`. */
fn deliver(chat: &str, summary: &str, body: &str) {
    let text = format!("<task-notification>\n<summary>{summary}</summary>\n</task-notification>\n{body}");
    ab::run(json!({ "do": "chat.send", "chat": chat, "text": text }));
}

fn run_job(id: &str) {
    let job = jobs()[id].clone();
    if !job.is_object() || RUNNING.with(|r| r.borrow().contains(id)) {
        return;
    }
    let chat = job["chat"].as_str().unwrap_or("").to_string();
    let label = job["label"].as_str().unwrap_or("job").to_string();
    let prompt = job["prompt"].as_str().unwrap_or("").trim().to_string();
    let every = job["every"].as_f64().unwrap_or(300.0).max(MIN_EVERY);
    let ctx = ab::context();
    let c = ctx["chats"].as_array().and_then(|a| a.iter().find(|c| c["id"].as_str() == Some(chat.as_str()))).cloned().unwrap_or(Value::Null);
    let started = now();
    let Some(command) = job["command"].as_str().filter(|c| !c.trim().is_empty()).map(str::to_string) else {
        // A prompt on a schedule: not on top of a turn already under way.
        if c["state"].as_str() == Some("working") {
            update(id, |j| j["next"] = json!(started + 30.0));
            return;
        }
        update(id, |j| {
            j["last_run"] = json!(started);
            j["last_news"] = json!(started);
            j["next"] = json!(started + every);
            j["runs"] = json!(j["runs"].as_u64().unwrap_or(0) + 1);
            record(j, started, "sent", "");
        });
        deliver(&chat, &format!("Scheduled: {label}"), &format!(
            "Turtwig is running your scheduled job \"{label}\" (id {id}) for this chat. Do what it asks, then tell the user here what you found. If there is nothing worth their attention, end your reply with {}.\n\n{prompt}", quiet_mark()));
        return;
    };
    RUNNING.with(|r| r.borrow_mut().insert(id.to_string()));
    let cwd = job["cwd"].as_str().or(c["dir"].as_str()).unwrap_or("").to_string();
    let mut opts = json!({ "timeout": 120, "env": { "TURTWIG_JOB": id, "TURTWIG_CHAT": chat.clone() } });
    if !cwd.is_empty() {
        opts["cwd"] = json!(cwd);
    }
    let id = id.to_string();
    ab::shell(&command, opts, move |r, err| {
        RUNNING.with(|r| r.borrow_mut().remove(&id));
        let at = now();
        let out = r["stdout"].as_str().unwrap_or("").trim().to_string();
        let ok = err.is_none() && r["code"].as_i64().unwrap_or(1) == 0;
        let job = jobs()[id.as_str()].clone();
        if !job.is_object() {
            return; // stopped while it ran
        }
        if !ok {
            let why = err.unwrap_or_else(|| {
                let e = r["stderr"].as_str().unwrap_or("").trim();
                format!("exit {}{}", r["code"].as_i64().unwrap_or(-1), if e.is_empty() { String::new() } else { format!(": {}", clip(e)) })
            });
            let failures = job["failures"].as_u64().unwrap_or(0) + 1;
            update(&id, |j| {
                j["last_run"] = json!(at);
                j["next"] = json!(at + every);
                j["runs"] = json!(j["runs"].as_u64().unwrap_or(0) + 1);
                j["failures"] = json!(failures);
                j["last_error"] = json!(why.clone());
                record(j, at, "error", &why);
            });
            if failures == 3 {
                deliver(&chat, &format!("Scheduled job \"{label}\" is failing"), &format!(
                    "Your scheduled job \"{label}\" (id {id}) has failed three times in a row. It keeps running every {} s. Fix or stop it (turtwig_job), and tell the user if it matters.\n\nLast error:\n{why}", every as u64));
            }
            return;
        }
        let digest = hash(&out);
        let news = !out.is_empty() && job["last_output"].as_str() != Some(digest.as_str());
        update(&id, |j| {
            j["last_run"] = json!(at);
            j["next"] = json!(at + every);
            j["runs"] = json!(j["runs"].as_u64().unwrap_or(0) + 1);
            j["failures"] = json!(0);
            j["last_error"] = Value::Null;
            if news {
                j["last_news"] = json!(at);
                j["news"] = json!(j["news"].as_u64().unwrap_or(0) + 1);
                j["last_output"] = json!(digest);
                record(j, at, "news", &out);
            } else {
                record(j, at, "quiet", if out.is_empty() { "" } else { "Same output as the last report" });
            }
        });
        if news {
            let extra = if prompt.is_empty() { String::new() } else { format!("\n\n{prompt}") };
            deliver(&chat, &format!("Scheduled job \"{label}\" has news"), &format!(
                "Turtwig ran your scheduled job \"{label}\" (id {id}) for this chat and it printed the output below. The user has not seen it: tell them here, briefly, what came in and what it means. If it is not worth their attention after all, end your reply with {}.{extra}\n\n<job-output>\n{}\n</job-output>", quiet_mark(), clip(&out)));
        }
    });
}

fn tick() {
    let all = jobs();
    let Some(map) = all.as_object().filter(|m| !m.is_empty()) else { return };
    let ctx = ab::context();
    let at = ctx["now"].as_f64().unwrap_or(0.0);
    let chats = ctx["chats"].as_array().cloned().unwrap_or_default();
    let mut keep = all.clone();
    let mut due = vec![];
    for (id, job) in map {
        let chat = job["chat"].as_str().unwrap_or("");
        let found = chats.iter().find(|c| c["id"].as_str() == Some(chat));
        let open = found.is_some_and(|c| c["open"].as_bool() == Some(true));
        let over = job["until"].as_f64().is_some_and(|u| at >= u);
        // Its chat was closed: the job goes with it. A chat that is simply not listed may be on a machine
        // that is reconnecting, so that takes ten minutes of checks before the job is dropped.
        let closed = found.is_some() && !open;
        let missing = MISSING.with(|m| {
            let mut m = m.borrow_mut();
            if found.is_some() { m.remove(id); 0 } else { let n = m.entry(id.clone()).or_insert(0); *n += 1; *n }
        });
        if over || closed || missing > 60 {
            keep.as_object_mut().map(|m| m.remove(id));
            MISSING.with(|m| m.borrow_mut().remove(id));
            continue;
        }
        if open && job["next"].as_f64().unwrap_or(0.0) <= at {
            due.push(id.clone());
        }
    }
    save(keep);
    for id in due {
        run_job(&id);
    }
}

fn init() {
    ab::action("job.add", |a, ctx| {
        let at = ctx["now"].as_f64().unwrap_or(0.0);
        let serial = SERIAL.with(|s| { *s.borrow_mut() += 1; *s.borrow() });
        let id = a["id"].as_str().filter(|s| !s.is_empty()).map(str::to_string).unwrap_or_else(|| format!("job-{}-{serial}", at as u64));
        let chat = a["chat"].as_str().unwrap_or("").to_string();
        let label = a["label"].as_str().unwrap_or("").trim().to_string();
        let command = a["command"].as_str().unwrap_or("").trim().to_string();
        let prompt = a["prompt"].as_str().unwrap_or("").trim().to_string();
        let every = a["every"].as_f64().or_else(|| a["every"].as_str().and_then(|s| s.parse().ok())).unwrap_or(0.0);
        if !ctx["chats"].as_array().is_some_and(|l| l.iter().any(|c| c["id"].as_str() == Some(chat.as_str()))) {
            return fail(&id, "no such chat");
        }
        if label.is_empty() || (command.is_empty() && prompt.is_empty()) {
            return fail(&id, "a job needs a label and a command or a prompt");
        }
        if every < MIN_EVERY {
            return fail(&id, "every must be at least 60 seconds");
        }
        let until = if a["until"].as_str() == Some("never") {
            Value::Null
        } else if let Some(u) = a["until"].as_f64() {
            json!(u)
        } else {
            json!(at + a["lasts"].as_f64().filter(|l| *l > 0.0).unwrap_or(DEFAULT_LASTS))
        };
        let mut all = jobs();
        all[id.as_str()] = json!({
            "id": id, "chat": chat, "label": label, "every": every, "until": until,
            "command": if command.is_empty() { Value::Null } else { json!(command) },
            "prompt": if prompt.is_empty() { Value::Null } else { json!(prompt) },
            "cwd": a["cwd"].as_str(),
            // A command runs right away (the first look); a prompt waits one interval, since the agent
            // that set it up has just looked.
            "created": at, "next": if command.is_empty() { at + every } else { at }, "runs": 0, "news": 0, "failures": 0,
        });
        save(all);
        ab::data("job_error", Value::Null);
    });
    ab::action("job.cancel", |a, _| {
        let mut all = jobs();
        if let Some(m) = all.as_object_mut() {
            match (a["id"].as_str(), a["chat"].as_str()) {
                (Some(id), _) => { m.remove(id); }
                (None, Some(chat)) => m.retain(|_, j| j["chat"].as_str() != Some(chat)),
                _ => {}
            }
        }
        save(all);
    });
    ab::action("job.run", |a, _| {
        if let Some(id) = a["id"].as_str() {
            run_job(id);
        }
    });
    ab::on("start", |_, _| {
        ab::after(4000, tick);
        ab::every(10_000, tick);
    });
}
