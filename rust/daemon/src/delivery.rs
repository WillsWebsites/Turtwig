use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};

pub(super) struct Receipt {
    path: PathBuf,
    value: Value,
}

fn valid(value: &str) -> bool {
    !value.is_empty() && value.len() <= 160 && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn path(chat: &str, delivery: &str) -> Result<PathBuf, String> {
    if !valid(chat) || !valid(delivery) { return Err("Invalid message delivery ID".into()); }
    Ok(crate::util::agent_home().join("state/deliveries").join(chat).join(format!("{delivery}.json")))
}

fn write(path: &Path, value: &Value) -> Result<(), String> {
    let parent = path.parent().ok_or("Missing delivery directory")?;
    std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let temporary = path.with_extension("json.tmp");
    let mut file = std::fs::File::create(&temporary).map_err(|error| error.to_string())?;
    file.write_all(value.to_string().as_bytes()).and_then(|_| file.sync_all()).map_err(|error| error.to_string())?;
    std::fs::rename(temporary, path).map_err(|error| error.to_string())?;
    std::fs::File::open(parent).and_then(|directory| directory.sync_all()).map_err(|error| error.to_string())
}

fn replay(existing: &Value, digest: &str) -> Result<bool, String> {
    if existing["digest"].as_str() != Some(digest) {
        return Err("This delivery ID belongs to a different message".into());
    }
    match existing["status"].as_str() {
        Some("accepted" | "submitted") => Ok(true),
        Some("failed") => Ok(false),
        _ => Err("DELIVERY_UNCERTAIN: This message may already have reached the provider. Inspect the conversation before resending.".into()),
    }
}

pub(super) fn begin(chat: &str, delivery: &str, text: &str) -> Result<(Receipt, bool), String> {
    let path = path(chat, delivery)?;
    let digest = format!("{:x}", Sha256::digest(text.as_bytes()));
    if path.exists() {
        let existing = std::fs::read_to_string(&path).map_err(|error| error.to_string())?;
        let existing: Value = serde_json::from_str(&existing).map_err(|error| error.to_string())?;
        if replay(&existing, &digest)? { return Ok((Receipt { path, value: existing }, true)); }
    }
    let value = json!({"id": delivery, "chat_id": chat, "digest": digest, "status": "preparing"});
    write(&path, &value)?;
    Ok((Receipt { path, value }, false))
}

/** Whether any message has reached this chat's provider (a receipt marked accepted or submitted). */
pub(super) fn any_delivered(chat: &str, generation: &Value) -> bool {
    if !valid(chat) { return false; }
    let dir = crate::util::agent_home().join("state/deliveries").join(chat);
    std::fs::read_dir(dir).into_iter().flatten().flatten().any(|entry| {
        std::fs::read_to_string(entry.path()).ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .is_some_and(|v| delivered_in(&v, generation))
    })
}

fn delivered_in(receipt: &Value, generation: &Value) -> bool {
    receipt["context_generation"] == *generation && matches!(receipt["status"].as_str(), Some("accepted" | "submitted"))
}

pub(super) fn read(chat: &str, delivery: &str) -> Result<Value, String> {
    let text = std::fs::read_to_string(path(chat, delivery)?).map_err(|error| error.to_string())?;
    serde_json::from_str(&text).map_err(|error| error.to_string())
}

impl Receipt {
    pub(super) fn set_generation(&mut self, generation: &Value) {
        if generation.is_string() { self.value["context_generation"] = generation.clone(); }
    }

    pub(super) fn status(&self) -> Value { self.value.clone() }

    pub(super) fn finish(&mut self, status: &str, error: Option<&str>) -> Result<(), String> {
        self.value["status"] = json!(status);
        self.value["error"] = json!(error);
        write(&self.path, &self.value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previous_turns_do_not_count_as_first_message_after_clear() {
        let mut receipt = json!({"status":"accepted"});
        assert!(delivered_in(&receipt, &Value::Null));
        assert!(!delivered_in(&receipt, &json!("new")));
        receipt["context_generation"] = json!("new");
        assert!(delivered_in(&receipt, &json!("new")));
    }

    #[test]
    fn accepted_messages_deduplicate_but_uncertain_messages_cannot_replay() {
        let mut record = json!({"digest": "same", "status": "accepted"});
        assert!(replay(&record, "same").unwrap());
        assert!(replay(&record, "changed").is_err());
        record["status"] = json!("preparing");
        assert!(replay(&record, "same").unwrap_err().starts_with("DELIVERY_UNCERTAIN"));
        record["status"] = json!("failed");
        assert!(!replay(&record, "same").unwrap());
        assert!(!valid("../other-conversation"));
    }
}
