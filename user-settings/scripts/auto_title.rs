// Titles new chats from your first message, as T3 Code does: a chat still called "New chat" gets a short
// title from Claude Haiku (a plain `claude -p` with no tools, no MCP servers and no saved session) the
// moment your first message arrives. The agents' own titles (Claude Code's ai-title, Codex's thread names)
// never come for chats run over the SDK transport, so they stayed "New chat".
//
// The rename goes through `bin/chat rename --auto`, which re-checks that the name may follow a title (not one
// you chose, not an orchestrator), and leaves later agent titles free to replace it. A model switch keeps the
// chat and its name, so a title survives it.
//
// Settings: `auto_title.model` (default claude-haiku-5-5), `auto_title.enabled` (default true).

use std::cell::RefCell;
use std::collections::HashSet;

thread_local! {
    // Chats asked for a title this session, so each is asked once.
    static ASKED: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    // A first message too vague to name the chat ("fix this", "ok"): held until the agent's first reply.
    static WAITING: RefCell<std::collections::HashMap<String, String>> = RefCell::new(std::collections::HashMap::new());
}

// Like T3 Code's `needsRefinement`: a first message that doesn't say what the chat is about yet.
fn vague(text: &str) -> bool {
    let words = text.split_whitespace().count();
    text.chars().count() < 24 || words < 4
}

fn untitled(chat: &Value) -> bool {
    chat["name"].as_str() == Some("New chat") && chat["name_source"].as_str() != Some("user") && !chat["host"].as_str().is_some_and(|h| h != "mac")
}

// A message you sent: title from it now, or (if it's vague) once the agent answers.
fn on_sent(chat: &Value, text: &str) {
    if ab::context()["settings"]["auto_title"]["enabled"].as_bool() == Some(false) {
        return;
    }
    let id = chat["id"].as_str().unwrap_or("").to_string();
    if id.is_empty() || text.trim().is_empty() || !untitled(chat) || ASKED.with(|a| a.borrow().contains(&id)) {
        return;
    }
    if vague(text.trim()) {
        WAITING.with(|w| {
            w.borrow_mut().entry(id).or_insert_with(|| text.trim().to_string());
        });
        return;
    }
    ASKED.with(|a| a.borrow_mut().insert(id.clone()));
    title_chat(chat, text.trim());
}

const PROMPT: &str = "Generate a title that will help the user recognize this coding-agent thread weeks later.
Reply with only the title: no quotes, no label, no trailing punctuation.

Before answering, silently reduce the request to:
- Subject: What system, feature, or problem is this really about?
- Outcome: What does the user ultimately want to understand or change?
- Incidental instructions: What only describes how the agent should do the work?

Title the subject and outcome. Discard incidental instructions.

Editorial rules:
- Write a natural, specific sidebar label in the user's language, in sentence case. Aim for 24 characters and 2-4 words.
- Keep what would make a similar title wrong: the affected platform, an exact code name, or both sides of a comparison. Use \"vs\" for a true comparison.
- Cut generic verbs, process words, and redundant modifiers first. Go longer to keep meaning. Never clip a word or use ellipses.
- Capture the umbrella goal when the request lists several symptoms or steps.
- Name the product change, not the mock, plan, report, branch, or PR used to produce it.
- Models, subagents, tools, output formats, and monitoring instructions do not belong in the title unless they are themselves the topic.
- Do not claim the work is complete.
- Do not copy and truncate the user's message.
- Never include the project name ({project}); the UI already shows it next to the title.";

fn clean(raw: &str) -> Option<String> {
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty())?;
    let t = line
        .trim_start_matches("Title:")
        .trim()
        .trim_matches(|c: char| c == '"' || c == '\'' || c == '“' || c == '”' || c == '`' || c == '*')
        .trim_end_matches(|c: char| c == '.' || c == '!' || c == ':' || c == ';')
        .trim()
        .to_string();
    let t: String = t.chars().take(60).collect();
    (!t.is_empty()).then_some(t)
}

fn title_chat(chat: &Value, text: &str) {
    let id = chat["id"].as_str().unwrap_or("").to_string();
    let c = ab::context();
    let model = c["settings"]["auto_title"]["model"].as_str().unwrap_or("claude-haiku-5-5").to_string();
    let dir = chat["dir"].as_str().unwrap_or("");
    let project = dir.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_string();
    let message: String = text.chars().take(8000).collect();
    let stdin = format!("{}\n\nUser message:\n{}", PROMPT.replace("{project}", &project), message);
    let source = c["settings"]["app"]["source_dir"].as_str().unwrap_or("~/dev/turtwig").to_string();
    let source = if let Some(rest) = source.strip_prefix("~/") {
        let home = ab::call_sync("env", json!({"name": "HOME"})).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
        format!("{home}/{rest}")
    } else {
        source
    };
    let out = std::rc::Rc::new(RefCell::new(String::new()));
    let out2 = out.clone();
    // The prompt goes in through a pipe that closes (claude -p reads stdin to its end; a spawn's stdin stays
    // open, so it waited forever), and the run gives up after 45 s.
    let cmd = "cd /tmp && printf '%s' \"$PROMPT\" | perl -e 'alarm 45; exec @ARGV' \"$HOME/.local/bin/claude\" -p --model \"$MODEL\" --tools '' --strict-mcp-config --no-session-persistence --output-format text";
    ab::spawn(json!(cmd), json!({ "shell": true, "env": { "MODEL": model, "PROMPT": stdin } }), move |what: ab::Proc, data: Value| match what {
        ab::Proc::Stdout => {
            let mut o = out2.borrow_mut();
            o.push_str(data.as_str().unwrap_or(""));
            o.push('\n');
        }
        ab::Proc::Exit => {
            let Some(title) = clean(&out.borrow()) else {
                ab::log(&format!("auto_title: no title for {id}"));
                return;
            };
            // Still unnamed? (You may have renamed it while the title was on its way.)
            let now = ab::context()["chats"].as_array().and_then(|cs| cs.iter().find(|x| x["id"].as_str() == Some(id.as_str())).cloned());
            if now.as_ref().and_then(|x| x["name"].as_str()) != Some("New chat") {
                return;
            }
            let tool = format!("{source}/bin/chat");
            ab::shell(
                "\"$TOOL\" rename --auto \"$ID\" \"$TITLE\"",
                json!({ "env": { "TOOL": tool, "ID": id.clone(), "TITLE": title.clone() }, "timeout": 60 }),
                move |r, err| {
                    if err.is_some() || r["code"].as_i64().unwrap_or(1) != 0 {
                        ab::log(&format!("auto_title: rename failed: {:?} {}", err, r["stderr"].as_str().unwrap_or("")));
                    }
                },
            );
        }
        _ => {}
    });
}

fn init() {
    ab::on("chat.sent", |p, _| {
        let text = p["text"].as_str().unwrap_or("").to_string();
        on_sent(&p["chat"], &text);
    });
    // A user message that came in another way (sent from elsewhere, or an app without chat.sent).
    ab::on("chat.message", |p, _| {
        if p["message"]["kind"].as_str() == Some("user") {
            let text = p["message"]["text"].as_str().unwrap_or("").to_string();
            on_sent(&p["chat"], &text);
        }
    });
    // The agent's first turn finished: a chat still untitled is titled from your message and its reply.
    ab::on("chat.finished", |p, _| {
        let chat = &p["chat"];
        let id = chat["id"].as_str().unwrap_or("").to_string();
        if id.is_empty() || !untitled(chat) || ASKED.with(|a| a.borrow().contains(&id)) {
            return;
        }
        let asked = WAITING.with(|w| w.borrow_mut().remove(&id)).unwrap_or_default();
        let reply = chat["last_message"].as_str().unwrap_or("").chars().take(3000).collect::<String>();
        if asked.is_empty() && reply.trim().is_empty() {
            return;
        }
        ASKED.with(|a| a.borrow_mut().insert(id.clone()));
        let text = if reply.trim().is_empty() { asked } else { format!("{asked}\n\nThe agent's first reply (context only; title the user's request):\n{reply}") };
        title_chat(chat, &text);
    });
}
