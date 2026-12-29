//! Provider widgets in assistant prose. Keep the original messages intact on disk
//! and for matching streamed replies to their final copies.
use serde_json::Value;
use std::collections::HashMap;

const START: &str = "\u{e200}genui\u{e202}";
const END: char = '\u{e201}';

fn label(payload: &str, titles: &HashMap<String, String>) -> String {
    let Ok(widget) = serde_json::from_str::<Value>(payload) else {
        return "Preview unavailable".into();
    };
    let Some(id) = widget.pointer("/display_automation/automation_id").and_then(Value::as_str) else {
        return "Preview unavailable".into();
    };
    let Some(title) = titles.get(id) else {
        // A short reference still distinguishes tasks on older hosts or partial history.
        let short: String = id
            .trim_start_matches("Automation_")
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(8)
            .collect();
        return if short.is_empty() {
            "Automation".into()
        } else {
            format!("Automation `{short}`")
        };
    };
    // Render tool-supplied titles as plain text, never links or images.
    let mut out = String::new();
    for c in title.split_whitespace().collect::<Vec<_>>().join(" ").chars() {
        if c.is_ascii_punctuation() {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

pub(super) fn render(text: &str, titles: &HashMap<String, String>) -> String {
    if !text.contains('\u{e200}') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut fence = None;
    let mut group = false;
    for line in text.split_inclusive('\n') {
        let body = line.trim();
        if let Some((mark, len)) = fence {
            if body.len() >= len && body.trim_matches(mark).is_empty() {
                fence = None;
            }
        } else if body.starts_with("~~~") || body.starts_with("```") {
            let mark = body.chars().next().unwrap();
            fence = Some((mark, body.chars().take_while(|&c| c == mark).count()));
        } else if let Some(payload) = body
            .strip_prefix(START)
            .and_then(|s| s.strip_suffix(END))
            .filter(|s| !s.contains(END) && s.contains("\"display_automation\""))
        {
            if !group {
                if !out.is_empty() && !out.ends_with("\n\n") {
                    out.push('\n');
                }
                out.push_str("**Automations**\n\n");
            }
            out.push_str("- ");
            out.push_str(&label(payload, titles));
            if line.ends_with('\n') {
                out.push('\n');
            }
            group = true;
            continue;
        } else {
            if group && !body.is_empty() {
                out.push('\n');
            }
            group = false;
            let mut rest = line;
            while let Some((before, tail)) = rest.split_once(START) {
                out.push_str(before);
                let Some((payload, after)) = tail.split_once(END) else {
                    // While streaming, the closing marker may still be in flight.
                    rest = if tail.ends_with('\n') { "\n" } else { "" };
                    break;
                };
                out.push_str(&label(payload, titles));
                rest = after;
            }
            if let Some((before, last)) = rest.rsplit_once('\u{e200}') {
                if "genui".starts_with(last) {
                    rest = before;
                }
            }
            out.push_str(rest);
            continue;
        }
        group = false;
        out.push_str(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::{Item, Transcript};
    use serde_json::json;

    fn card(id: &str) -> String {
        format!("{START}{}{END}", json!({"display_automation":{"automation_id":id}}))
    }

    #[test]
    fn ordered_titles_in_stream_and_history_with_no_duplicate_reply() {
        let mut t = Transcript::default();
        t.append(
            0,
            &[json!({"type":"assistant","automation_titles":{"b":"Evening","a":"Morning"},"message":{"content":[]}})],
        );
        let raw = format!("Tonight.\n\n{}\n{}\nMore.", card("a"), card("b"));
        let mut msg = json!({"type":"assistant","live":true,"message":{"id":"msg_1","content":[{"type":"text","text":raw}]}});
        let expected = "Tonight.\n\n**Automations**\n\n- Morning\n- Evening\n\nMore.";
        t.set_live(Some(&msg));
        assert!(matches!(&t.items[..], [Item::Assistant{text}] if text == expected));
        msg["live"] = Value::Null;
        t.append(1, &[msg]);
        assert!(matches!(&t.items[..], [Item::Assistant{text}] if text == expected));
    }

    #[test]
    fn older_pages_resolve_names_without_overwriting_other_replies() {
        let mut t = Transcript::default();
        let reply = |s: String| json!({"type":"assistant","message":{"content":[{"type":"text","text":s}]}});
        let titles = json!({"type":"assistant","automation_titles":{"a":"Morning","b":"Evening"},"message":{"content":[]}});
        t.append(2, &[reply(card("a"))]);
        t.set_live(Some(&reply(card("b"))));
        t.set_live(None);
        t.append(3, &[reply("Later.".into())]);
        t.prepend(1, &[reply("Earlier.".into())]);
        t.prepend(0, &[titles]);
        let texts: Vec<_> = t.items.iter().filter_map(|item| match item {
            Item::Assistant { text } => Some(text.as_str()),
            _ => None,
        }).collect();
        assert_eq!(texts, ["Earlier.", "**Automations**\n\n- Morning", "Later."]);
    }

    #[test]
    fn partial_and_unknown_widgets_do_not_leak_markup_or_swallow_following_prose() {
        let empty = HashMap::new();
        let widget = card("Automation_1234567890");
        for (i, _) in widget.char_indices() {
            assert_eq!(render(&widget[..i], &empty), "");
        }
        assert_eq!(render(&format!("See {widget}."), &empty), "See Automation `12345678`.");
        assert_eq!(render(&format!("{START}{{bad\nAfter"), &empty), "\nAfter");
        assert_eq!(render(&format!("A {START}{{}}{END} B"), &empty), "A Preview unavailable B");
        let code = format!("~~~\n{widget}\n~~~");
        assert_eq!(render(&code, &empty), code);
    }

    #[test]
    fn titles_are_plain_text_and_user_input_stays_literal() {
        let raw = card("id");
        let titles = HashMap::from([("id".into(), "[x](url)\n# heading".into())]);
        assert_eq!(render(&raw, &titles), "**Automations**\n\n- \\[x\\]\\(url\\) \\# heading");
        let mut t = Transcript::default();
        t.append(0, &[json!({"type":"user","message":{"content":raw}})]);
        assert!(matches!(&t.items[..], [Item::User{text}] if text == &raw));
    }
}
