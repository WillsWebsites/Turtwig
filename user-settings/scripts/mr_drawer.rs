// The merge request drawer: a GitLab MR link clicked in a transcript (chat.link_routes → mr.open) opens a
// drawer over the tiles with the MR, like T3 Code's pull request panel: title, state, branches, change
// stats, reviewers and approvals, labels, the description, recent comments, and its pipeline as GitLab's
// stage graph (a circle per stage; click one for its jobs, run a manual job or retry a failed one).
//
// Data comes from `glab` (already signed in) through one GraphQL query; it refreshes every 15 s while the
// pipeline runs and the drawer is open.
//
//   state.mr_drawer  {project, iid, url} while open (null: closed)
//   state.mr_stage   the stage whose jobs show
//   data.mr          {loading, error, ...the MR, pipeline: {status, group, url, stages: [{name, group, label, jobs}]}}
//
// Actions: mr.open {url, project? | project_id?, iid}, mr.close, mr.refresh, mr.stage {name},
//          mr.job_play {id}, mr.job_retry {id}.

use std::cell::RefCell;
use std::collections::HashMap;

thread_local! {
    // GitLab numeric project ids (from LGTM links) to their paths.
    static PATHS: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
    // Bumped per load, so a slow answer for an MR you've since left doesn't land.
    static GEN: RefCell<u64> = RefCell::new(0);
}

// The drawer loads in four requests at once, each section filling in as its answer comes: the MR itself
// (about a second; the rest of the drawer waits only on this), its pipeline, its comments, and its change
// counts (GitLab can take 30 s on those). A slow one never holds up the others.
const CORE: &str = r#"query($path: ID!, $iid: String!) {
  project(fullPath: $path) {
    name fullPath webUrl
    mergeRequest(iid: $iid) {
      iid title state draft webUrl createdAt updatedAt mergedAt description
      sourceBranch targetBranch detailedMergeStatus
      author { name username }
      reviewers { nodes { name username } }
      approvedBy { nodes { name username } }
      labels { nodes { title color } }
    }
  }
}"#;

const PIPELINE: &str = r#"query($path: ID!, $iid: String!) {
  project(fullPath: $path) {
    mergeRequest(iid: $iid) {
      headPipeline {
        iid id status path duration createdAt finishedAt failureReason
        stages { nodes { name status detailedStatus { group label } jobs { nodes { id name status webPath allowFailure retryable playable detailedStatus { group label } } } } }
      }
      pipelines(first: 5) { nodes { iid id status path duration createdAt finishedAt failureReason } }
    }
  }
}"#;

const COMMENTS: &str = r#"query($path: ID!, $iid: String!) {
  project(fullPath: $path) {
    mergeRequest(iid: $iid) {
      userNotesCount
      notes(last: 25, filter: ONLY_COMMENTS) { nodes { body createdAt system author { name username } } }
    }
  }
}"#;


const GLAB: &str = "G=$(command -v glab || echo /opt/homebrew/bin/glab)";

fn now() -> f64 {
    ab::context()["now"].as_f64().unwrap_or(0.0)
}

// "4m ago", "3h ago", "2d ago".
fn ago(iso: &str) -> String {
    let Some(t) = parse_iso(iso) else { return String::new() };
    let d = (now() - t).max(0.0) as i64;
    match d {
        0..=59 => "just now".into(),
        60..=3599 => format!("{}m ago", d / 60),
        3600..=86399 => format!("{}h ago", d / 3600),
        _ => format!("{}d ago", d / 86400),
    }
}

// Seconds since 1970 for "2026-12-14T23:58:12Z" (or with fractions / +00:00).
fn parse_iso(s: &str) -> Option<f64> {
    let s = s.trim();
    if s.len() < 19 {
        return None;
    }
    let n = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, se) = (n(0, 4)?, n(5, 7)?, n(8, 10)?, n(11, 13)?, n(14, 16)?, n(17, 19)?);
    // Days from civil (Howard Hinnant).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some((days * 86400 + h * 3600 + mi * 60 + se) as f64)
}

// GitLab's status groups as the drawer draws them: a color, an icon, a word.
fn look(group: &str) -> Value {
    let (color, icon, word) = match group {
        "success" => ("#5de4c7", "check", "Passed"),
        "success-with-warnings" | "warning" => ("#e6b587", "triangle-alert", "Passed with warnings"),
        "failed" => ("#e97b99", "x", "Failed"),
        "running" => ("#89ddff", "loader", "Running"),
        "pending" | "waiting-for-resource" | "preparing" | "waiting-for-callback" => ("#e6b587", "clock", "Pending"),
        "manual" => ("#e6b587", "pause", "Manual"),
        "scheduled" => ("#a6accd", "clock", "Scheduled"),
        "canceled" | "canceling" => ("#a6accd", "ban", "Canceled"),
        "skipped" => ("#767c9d", "chevrons-right", "Skipped"),
        "created" => ("#767c9d", "circle", "Created"),
        _ => ("#767c9d", "circle", "Unknown"),
    };
    json!({ "color": color, "icon": icon, "word": word })
}

fn names(v: &Value) -> Vec<Value> {
    v["nodes"].as_array().map(|a| a.iter().map(|n| json!(n["name"].as_str().unwrap_or(n["username"].as_str().unwrap_or("")))).collect()).unwrap_or_default()
}

fn shape_pipeline(m: &Value) -> Value {
    let host = "https://gitlab.com";
    // No head pipeline (one that failed before it was created, e.g. a CI config error): the newest one.
    let newest = m["pipelines"]["nodes"].as_array().and_then(|a| a.iter().max_by_key(|p| p["createdAt"].as_str().unwrap_or("").to_string()).cloned()).unwrap_or(Value::Null);
    let pipe = if m["headPipeline"].is_null() { &newest } else { &m["headPipeline"] };
    if pipe.is_null() {
        return Value::Null;
    }
    let stages: Vec<Value> = pipe["stages"]["nodes"].as_array().cloned().unwrap_or_default().iter().map(|s| {
        let group = s["detailedStatus"]["group"].as_str().unwrap_or("created");
        let jobs: Vec<Value> = s["jobs"]["nodes"].as_array().cloned().unwrap_or_default().iter().map(|j| {
            let g = j["detailedStatus"]["group"].as_str().unwrap_or("created");
            let id = j["id"].as_str().unwrap_or("").rsplit('/').next().unwrap_or("").to_string();
            json!({
                "id": id, "name": j["name"], "group": g, "label": j["detailedStatus"]["label"], "look": look(g),
                "url": format!("{host}{}", j["webPath"].as_str().unwrap_or("")),
                "allow_failure": j["allowFailure"], "playable": j["playable"], "retryable": j["retryable"],
            })
        }).collect();
        json!({ "name": s["name"], "group": group, "label": s["detailedStatus"]["label"], "look": look(group), "jobs": jobs })
    }).collect();
    let status = pipe["status"].as_str().unwrap_or("").to_lowercase();
    let group = match status.as_str() {
        "success" => "success", "failed" => "failed", "running" => "running", "canceled" => "canceled", "skipped" => "skipped",
        "manual" => "manual", "scheduled" => "scheduled", "created" => "created", _ => "pending",
    };
    let dur = pipe["duration"].as_i64().map(|s| if s >= 60 { format!("{}m {}s", s / 60, s % 60) } else { format!("{s}s") });
    json!({
        "iid": pipe["iid"], "status": status, "group": group, "look": look(group), "stages": stages,
        "url": format!("{host}{}", pipe["path"].as_str().unwrap_or("")),
        "when": ago(pipe["createdAt"].as_str().unwrap_or("")), "duration": dur,
        "live": matches!(group, "running" | "pending" | "created"),
        "failure": pipe["failureReason"].as_str().filter(|r| !r.is_empty()),
    })
}

fn shape_core(d: &Value) -> Value {
    let p = &d["data"]["project"];
    let m = &p["mergeRequest"];
    if m.is_null() {
        return json!({ "error": "Couldn't find this merge request (or you don't have access to it)." });
    }
    let state = if m["draft"].as_bool() == Some(true) && m["state"] == "opened" { "draft" } else { m["state"].as_str().unwrap_or("opened") };
    let (state_word, state_color) = match state {
        "draft" => ("Draft", "#a6accd"),
        "merged" => ("Merged", "#d0679d"),
        "closed" => ("Closed", "#e97b99"),
        _ => ("Open", "#5de4c7"),
    };
    let merge_status = match m["detailedMergeStatus"].as_str().unwrap_or("") {
        "MERGEABLE" => "Ready to merge",
        "NOT_APPROVED" => "Needs approval",
        "DISCUSSIONS_NOT_RESOLVED" => "Unresolved threads",
        "CI_MUST_PASS" | "CI_STILL_RUNNING" => "Waiting on CI",
        "DRAFT_STATUS" => "Draft",
        "UNCHECKED" | "CHECKING" | "PREPARING" => "Checking mergeability",
        "JIRA_ASSOCIATION_MISSING" => "Needs a ticket",
        "BLOCKED_STATUS" => "Blocked",
        "CONFLICT" | "NEED_REBASE" => "Needs rebase",
        "" => "",
        other => other,
    };
    json!({
        "loading": false, "error": null,
        "project": p["name"], "path": p["fullPath"], "project_url": p["webUrl"],
        "iid": m["iid"], "title": m["title"], "url": m["webUrl"], "state": state, "state_word": state_word, "state_color": state_color,
        "merge_status": merge_status,
        "author": m["author"]["name"].as_str().or(m["author"]["username"].as_str()).unwrap_or(""),
        "opened": ago(m["createdAt"].as_str().unwrap_or("")), "updated": ago(m["updatedAt"].as_str().unwrap_or("")),
        "source": m["sourceBranch"], "target": m["targetBranch"],
        "description": m["description"].as_str().filter(|d| !d.trim().is_empty()).unwrap_or("_No description provided._"),
        "reviewers": names(&m["reviewers"]), "approved_by": names(&m["approvedBy"]),
        "labels": m["labels"]["nodes"].as_array().cloned().unwrap_or_default(),
        "loaded_at": now(),
    })
}

fn shape_comments(m: &Value) -> Value {
    let notes: Vec<Value> = m["notes"]["nodes"].as_array().cloned().unwrap_or_default().into_iter().rev()
        .filter(|n| n["system"].as_bool() != Some(true))
        .map(|n| json!({ "author": n["author"]["name"].as_str().or(n["author"]["username"].as_str()).unwrap_or(""), "body": n["body"], "when": ago(n["createdAt"].as_str().unwrap_or("")) }))
        .collect();
    Value::Array(notes)
}

// Changes data.mr in place, if this load (`gen`) is still the current one.
fn patch(gen: u64, f: impl FnOnce(&mut Value)) {
    if GEN.with(|g| *g.borrow()) != gen {
        return;
    }
    let mut d = ab::context()["data"]["mr"].clone();
    if !d.is_object() {
        d = json!({});
    }
    f(&mut d);
    ab::data("mr", d);
}

// One query for the open MR; `done` gets the answer's mergeRequest (and the whole answer), or why it failed.
fn ask(query: &'static str, timeout: u64, gen: u64, done: impl FnOnce(Result<Value, String>) + 'static) {
    let Some((path, iid)) = current() else { return };
    let cmd = format!("{GLAB}; \"$G\" api graphql -f query=\"$Q\" -f path=\"$P\" -f iid=\"$I\"");
    ab::shell(&cmd, json!({ "env": { "Q": query, "P": path, "I": iid }, "timeout": timeout }), move |r, err| {
        if GEN.with(|g| *g.borrow()) != gen {
            return;
        }
        let parsed: Value = ab::serde_json::from_str(r["stdout"].as_str().unwrap_or("")).unwrap_or(Value::Null);
        if parsed["data"].is_object() {
            done(Ok(parsed));
            return;
        }
        let why = parsed["errors"][0]["message"].as_str().map(str::to_string)
            .or_else(|| err.map(|e| e.to_string()))
            .unwrap_or_else(|| r["stderr"].as_str().unwrap_or("").trim().to_string());
        let why = if why.is_empty() || why.to_lowercase().contains("timed out") || why.to_lowercase().contains("timeout") {
            format!("GitLab didn't answer in {timeout} seconds")
        } else {
            why
        };
        done(Err(why));
    });
}

fn load_pipeline(gen: u64) {
    ask(PIPELINE, 30, gen, move |r| patch(gen, |d| {
        d["pipeline_loading"] = json!(false);
        match r {
            Ok(v) => {
                d["pipeline"] = shape_pipeline(&v["data"]["project"]["mergeRequest"]);
                d["pipeline_error"] = Value::Null;
            }
            Err(why) => d["pipeline_error"] = json!(format!("Couldn't load the pipeline: {why}.")),
        }
    }));
}

fn load_comments(gen: u64) {
    ask(COMMENTS, 30, gen, move |r| patch(gen, |d| {
        d["comments_loading"] = json!(false);
        match r {
            Ok(v) => {
                let m = &v["data"]["project"]["mergeRequest"];
                d["comments"] = shape_comments(m);
                d["comment_count"] = m["userNotesCount"].clone();
                d["comments_error"] = Value::Null;
            }
            Err(why) => d["comments_error"] = json!(format!("Couldn't load the comments: {why}.")),
        }
    }));
}

// Change counts from the MR's diffs (REST, about a second), counting the +/- lines: GitLab's GraphQL summary
// (diffStatsSummary, what T3 Code asks for too) times out on GitLab's side after 30 s and answers 0.
fn load_stats(gen: u64) {
    let Some((path, iid)) = current() else { return };
    let cmd = format!("{GLAB}; \"$G\" api \"projects/$P/merge_requests/$I/diffs?per_page=100\"");
    ab::shell(&cmd, json!({ "env": { "P": path.replace('/', "%2F"), "I": iid }, "timeout": 20 }), move |r, _| {
        let files: Value = ab::serde_json::from_str(r["stdout"].as_str().unwrap_or("")).unwrap_or(Value::Null);
        patch(gen, |d| {
            d["stats_loading"] = json!(false);
            let Some(list) = files.as_array() else {
                d["stats_failed"] = json!(true);
                return;
            };
            let (mut add, mut del) = (0u64, 0u64);
            for f in list {
                for line in f["diff"].as_str().unwrap_or("").lines() {
                    if line.starts_with('+') && !line.starts_with("+++") {
                        add += 1;
                    } else if line.starts_with('-') && !line.starts_with("---") {
                        del += 1;
                    }
                }
            }
            d["additions"] = json!(add);
            d["deletions"] = json!(del);
            d["files"] = json!(list.len());
            // A page of 100 means there may be more files than counted.
            d["files_more"] = json!(list.len() >= 100);
            d["stats_failed"] = json!(false);
        });
    });
}

// Loads the open MR: every section at once. `quiet` (a refresh) keeps what's shown until new answers come.
fn load(path: String, iid: String, quiet: bool) {
    let gen = GEN.with(|g| { *g.borrow_mut() += 1; *g.borrow() });
    if !quiet {
        ab::data("mr", json!({ "loading": true, "iid": iid, "path": path,
            "pipeline_loading": true, "comments_loading": true, "stats_loading": true }));
        // The MR itself still not here after 6 s: say so, rather than a spinner that looks stuck.
        ab::after(6000, move || patch(gen, |d| {
            if d["loading"].as_bool() == Some(true) {
                d["slow"] = json!(true);
            }
        }));
    }
    ask(CORE, 20, gen, move |r| patch(gen, |d| match r {
        Ok(v) => {
            let core = shape_core(&v);
            if let Some(o) = core.as_object() {
                for (k, val) in o {
                    d[k.as_str()] = val.clone();
                }
            }
            d["slow"] = json!(false);
        }
        Err(why) => {
            d["loading"] = json!(false);
            d["error"] = json!(format!("Couldn't load the merge request: {why}."));
        }
    }));
    load_pipeline(gen);
    load_comments(gen);
    load_stats(gen);
}

fn open_path(project: String, iid: String) {
    ab::set("mr_stage", Value::Null);
    load(project, iid, false);
}

fn current() -> Option<(String, String)> {
    let d = &ab::context()["state"]["mr_drawer"];
    Some((d["project"].as_str()?.to_string(), d["iid"].as_str()?.to_string()))
}

fn job_action(id: &str, what: &str) {
    let Some((path, iid)) = current() else { return };
    let enc = path.replace('/', "%2F");
    let cmd = format!("{GLAB}; \"$G\" api -X POST \"projects/$P/jobs/$J/{what}\"");
    let word = if what == "play" { "Started" } else { "Retrying" };
    let what = what.to_string();
    ab::shell(&cmd, json!({ "env": { "P": enc, "J": id }, "timeout": 45 }), move |r, err| {
        if err.is_some() || r["code"].as_i64().unwrap_or(1) != 0 {
            ab::notify(format!("Couldn't {what} the job: {}", r["stderr"].as_str().unwrap_or("").trim()));
        } else {
            ab::notify(format!("{word} the job."));
            let _ = (&path, &iid);
            ab::after(1500, move || load_pipeline(GEN.with(|g| *g.borrow())));
        }
    });
}

fn init() {
    ab::action("mr.open", |args, _| {
        let iid = args["iid"].as_str().map(str::to_string).or_else(|| args["iid"].as_i64().map(|n| n.to_string())).unwrap_or_default();
        if iid.is_empty() {
            if let Some(u) = args["url"].as_str() {
                ab::run(json!({ "do": "open", "url": u }));
            }
            return;
        }
        let url = args["url"].as_str().unwrap_or("").to_string();
        if let Some(project) = args["project"].as_str().filter(|p| !p.is_empty()) {
            let project = project.trim_end_matches('/').to_string();
            ab::set("mr_drawer", json!({ "project": project, "iid": iid, "url": url }));
            open_path(project, iid);
            return;
        }
        // An LGTM link names the project by its number: look its path up once (GraphQL; GitLab's REST
        // project endpoint can take 30 s and fail), and keep it in state.mr_project_paths.
        let Some(pid) = args["project_id"].as_str().map(str::to_string) else { return };
        let known = PATHS.with(|p| p.borrow().get(&pid).cloned())
            .or_else(|| ab::context()["state"]["mr_project_paths"][pid.as_str()].as_str().map(str::to_string));
        if let Some(path) = known {
            ab::set("mr_drawer", json!({ "project": path, "iid": iid, "url": url }));
            open_path(path, iid);
            return;
        }
        ab::set("mr_drawer", json!({ "project": null, "project_id": pid, "iid": iid, "url": url }));
        ab::data("mr", json!({ "loading": true, "iid": iid }));
        let q = format!("query {{ projects(ids: [\"gid://gitlab/Project/{pid}\"]) {{ nodes {{ fullPath }} }} }}");
        let cmd = format!("{GLAB}; \"$G\" api graphql -f query=\"$Q\"");
        ab::shell(&cmd, json!({ "env": { "Q": q }, "timeout": 20 }), move |r, _| {
            let v: Value = ab::serde_json::from_str(r["stdout"].as_str().unwrap_or("")).unwrap_or(Value::Null);
            match v["data"]["projects"]["nodes"][0]["fullPath"].as_str() {
                Some(path) => {
                    let path = path.to_string();
                    PATHS.with(|p| p.borrow_mut().insert(pid.clone(), path.clone()));
                    let mut saved = ab::context()["state"]["mr_project_paths"].as_object().cloned().unwrap_or_default();
                    saved.insert(pid.clone(), json!(path));
                    ab::set("mr_project_paths", Value::Object(saved));
                    ab::set("mr_drawer", json!({ "project": path, "iid": iid, "url": url }));
                    open_path(path, iid);
                }
                None => ab::data("mr", json!({ "loading": false, "error": "Couldn't find that GitLab project (GitLab didn't answer, or you don't have access)." })),
            }
        });
    });
    ab::action("mr.close", |_, _| {
        GEN.with(|g| *g.borrow_mut() += 1);
        ab::set("mr_drawer", Value::Null);
        ab::set("mr_stage", Value::Null);
    });
    // Refresh, or retry after an error (a failed project lookup opens the link again).
    ab::action("mr.refresh", |_, _| {
        let d = ab::context()["state"]["mr_drawer"].clone();
        if let Some((p, i)) = current() {
            let failed = !ab::context()["data"]["mr"]["error"].is_null();
            load(p, i, !failed);
        } else if d.is_object() {
            ab::run(json!({ "do": "mr.open", "url": d["url"], "project_id": d["project_id"], "iid": d["iid"] }));
        }
    });
    ab::action("mr.stage", |args, _| {
        let name = args["name"].as_str().unwrap_or("").to_string();
        let open = ab::context()["state"]["mr_stage"].as_str() == Some(name.as_str());
        ab::set("mr_stage", if open { Value::Null } else { json!(name) });
    });
    ab::action("mr.job_play", |args, _| {
        if let Some(id) = args["id"].as_str() {
            job_action(id, "play");
        }
    });
    ab::action("mr.job_retry", |args, _| {
        if let Some(id) = args["id"].as_str() {
            job_action(id, "retry");
        }
    });
    // A drawer left open across a restart: its data didn't survive, so load it again.
    ab::on("start", |_, _| {
        if let Some((p, i)) = current() {
            load(p, i, false);
        }
    });
    // A running pipeline: refresh every 15 s while the drawer shows it.
    ab::every(15_000, || {
        let c = ab::context();
        if c["state"]["mr_drawer"].is_null() || c["data"]["mr"]["pipeline"]["live"].as_bool() != Some(true) {
            return;
        }
        if current().is_some() {
            load_pipeline(GEN.with(|g| *g.borrow()));
        }
    });
}
