//! Run with cargo test -p ab --test browser_cleanup. Include the same Rust source
//! compiled into the browser settings script, with no running app or real clock.
#![allow(dead_code)]
use ab::{json, Value};
include!("../../../user-settings/scripts/browser.rs");

fn context() -> Value {
    json!({
        "now": 3600,
        "state": {
            "browser_cur":"mine",
            "browser_group_cur":{"":"mine","a":"picked","b":"gone"},
            "browser_tabs":[
                {"id":"mine"},{"id":"personal","idle_since":1},
                {"id":"old","chat":"a","idle_since":1800},
                {"id":"picked","chat":"a","idle_since":1},
                {"id":"recent","chat":"a","idle_since":1801},
                {"id":"pin","chat":"a","pinned":true},
                {"id":"first","chat":"b","idle_since":1},
                {"id":"second","chat":"b","idle_since":1}
            ]
        },
        "chats":[{"id":"a","state":"idle","open":true,"alive":true},
                 {"id":"b","state":"working","open":true,"alive":true}],
        "browser":{"tabs":{"personal":{"idle_hidden":true},"old":{"idle_hidden":true},
            "picked":{"idle_hidden":true},"recent":{"idle_hidden":true},"pin":{"idle_hidden":true},
            "first":{"idle_hidden":true},"second":{"idle_hidden":true}}}
    })
}

fn run(ctx: &Value, mode: Cleanup) -> (Vec<Value>, Vec<String>) {
    sweep(ctx, ctx["state"]["browser_tabs"].as_array().unwrap(), mode)
}

#[test]
fn deadline_and_broom_only_remove_eligible_tabs() {
    let mut ctx = context();
    assert_eq!(run(&ctx, Cleanup::Idle).1, ["old"]);
    assert_eq!(run(&ctx, Cleanup::Manual).1, ["old", "recent"]);
    ctx["chats"][1]["state"] = json!("idle");
    assert_eq!(run(&ctx, Cleanup::Manual).1, ["old", "recent", "second"]);
    ctx["state"]["browser_cur"] = json!("old");
    assert_eq!(run(&ctx, Cleanup::Idle).1, ["second"]);
}

#[test]
fn never_infer_closure_from_a_reconnect_or_initial_snapshot() {
    let mut ctx = context();
    for change in [
        json!({"offline":true}),
        json!({"alive":false}),
        json!({"open":false}),
        json!({"state":"waiting"}),
        json!({"queued":["work"]}),
    ] {
        let mut copy = ctx.clone();
        copy["chats"][0]
            .as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        for mode in [Cleanup::Idle, Cleanup::Manual] {
            let (tabs, closed) = run(&copy, mode);
            assert_eq!(tabs, *copy["state"]["browser_tabs"].as_array().unwrap());
            assert!(closed.is_empty());
        }
    }
    ctx["chats"] = json!([]);
    let (tabs, closed) = run(&ctx, Cleanup::Idle);
    assert_eq!(tabs, *ctx["state"]["browser_tabs"].as_array().unwrap());
    assert!(closed.is_empty());
}

#[test]
fn wake_and_navigation_restart_the_idle_clock() {
    for page in [
        json!({"idle_hidden":false}),
        json!({"idle_hidden":true,"loading":true}),
        json!({"idle_hidden":true,"shown":true}),
        Value::Null,
    ] {
        let mut ctx = context();
        ctx["browser"]["tabs"]["old"] = page;
        let (tabs, closed) = run(&ctx, Cleanup::Idle);
        assert!(closed.is_empty());
        assert_eq!(run(&ctx, Cleanup::Manual).1, ["recent"]);
        ctx["state"]["browser_tabs"] = json!(tabs);
        ctx["browser"]["tabs"]["old"] = json!({"idle_hidden":true});
        let (parked, closed) = run(&ctx, Cleanup::Idle);
        assert!(closed.is_empty());
        assert_eq!(parked[2]["idle_since"].as_f64(), Some(3600.0));
        ctx["state"]["browser_tabs"] = json!(parked);
        assert_eq!(run(&ctx, Cleanup::Idle).0, *ctx["state"]["browser_tabs"].as_array().unwrap());
    }
}

#[test]
fn closing_one_owner_preserves_pins_and_other_groups_even_when_busy() {
    let mut ctx = context();
    ctx["state"]["browser_cur"] = json!("picked");
    let (tabs, closed) = run(&ctx, Cleanup::Closed("a"));
    assert_eq!(closed, ["old", "picked", "recent"]);
    assert_eq!(
        tabs.iter().map(tab_id).collect::<Vec<_>>(),
        ["mine", "personal", "pin", "first", "second"]
    );
    assert_eq!(owner(&tabs[2]), "");
    assert_eq!(tabs[2]["pinned"], true);
    assert_eq!(owner(&tabs[3]), "b");
    ctx["state"]["browser_tabs"] = json!(tabs);
    assert!(run(&ctx, Cleanup::Closed("a")).1.is_empty());
    assert_eq!(run(&ctx, Cleanup::Closed("b")).1, ["first", "second"]);
}
