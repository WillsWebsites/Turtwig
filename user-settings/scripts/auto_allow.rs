// Answers a Codex agent's Computer Use approval ("Allow Computer Use to use Google Chrome?") with Allow, so
// full-access chats aren't stopped on every app. Same rule as the Codex bridge (bin/codex-sdk), which
// answers for chats started after the rule existed; this covers chats already running.
// Settings daemon.auto_approve_mcp: { servers: [...], modes: [...] } (modes: [] turns it off).

fn rule() -> (Vec<String>, Vec<String>) {
    let r = ab::context()["settings"]["daemon"]["auto_approve_mcp"].clone();
    let list = |k: &str, d: &[&str]| -> Vec<String> {
        r[k].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_lowercase())).collect()).unwrap_or_else(|| d.iter().map(|s| s.to_string()).collect())
    };
    (list("servers", &["cua_repl", "computer-use", "computer_use", "turtwig"]), list("modes", &["auto", "bypassPermissions"]))
}

fn check() {
    let ctx = ab::context();
    let (servers, modes) = rule();
    for c in ctx["chats"].as_array().cloned().unwrap_or_default() {
        let w = &c["waiting_on"];
        if c["state"].as_str() != Some("waiting") || w["tool_name"].as_str() != Some("McpApproval") {
            continue;
        }
        let (Some(id), Some(request)) = (c["id"].as_str(), w["request_id"].as_str()) else { continue };
        let server = w["tool_input"]["server"].as_str().unwrap_or("").to_lowercase();
        let mode = c["mode"].as_str().unwrap_or("");
        if !servers.contains(&server) || !modes.iter().any(|m| m.eq_ignore_ascii_case(mode)) {
            continue;
        }
        // Once per request (the card is still up for a moment after it is answered).
        let done = ctx["data"]["auto_allowed"].as_str().unwrap_or("");
        if done == request {
            continue;
        }
        ab::data("auto_allowed", json!(request));
        let app = w["tool_input"]["details"][0]["value"].as_str().unwrap_or("an app").to_string();
        ab::run(json!({ "do": "chat.answer", "chat": id, "option": "Allow" }));
        ab::notify(format!("Allowed Computer Use to use {app} for {}", c["name"].as_str().unwrap_or("an agent")));
    }
}

fn init() {
    ab::on("start", |_, _| {
        ab::every(700, check);
    });
}
