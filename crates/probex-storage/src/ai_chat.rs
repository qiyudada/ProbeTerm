//! Ask AI conversation history (`ai-chats.json`).
//!
//! Conversations live in one JSON document in the user data directory.
//! "New chat" starts a fresh thread while older ones stay in the list, and the
//! last viewed chat is reopened the next time the assistant panel is shown.

use std::path::{Path, PathBuf};

use probex_domain::{ProbeXError, Result};
use serde_json::{json, Value};

use crate::fsutil::write_atomic;

pub const AI_CHATS_FILE: &str = "ai-chats.json";
pub const MAX_CHATS: usize = 30;
pub const MAX_MESSAGES_PER_CHAT: usize = 40;
pub const MAX_MESSAGE_CHARS: usize = 12_000;
pub const MAX_TITLE_CHARS: usize = 80;
/// Upper bound for the serialized history; the oldest chats are dropped first.
pub const MAX_AI_CHATS_BYTES: usize = 4 * 1024 * 1024;

pub fn ai_chats_file_path(user_data_dir: &Path) -> PathBuf {
    user_data_dir.join(AI_CHATS_FILE)
}

/// Read the stored document. A missing or malformed file is an empty history.
pub fn read_ai_chats(user_data_dir: &Path) -> Value {
    let parsed = std::fs::read(ai_chats_file_path(user_data_dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    parsed
        .map(|doc| sanitize_document(&doc))
        .unwrap_or_else(|| json!({ "activeId": "", "chats": [] }))
}

/// Summaries for the history list, newest first.
pub fn list_ai_chats(user_data_dir: &Path) -> Value {
    let doc = read_ai_chats(user_data_dir);
    let mut chats: Vec<Value> = doc["chats"]
        .as_array()
        .map(|list| list.iter().map(chat_summary).collect())
        .unwrap_or_default();
    chats.sort_by(|a, b| {
        b["updatedAt"]
            .as_str()
            .unwrap_or("")
            .cmp(a["updatedAt"].as_str().unwrap_or(""))
    });
    json!({ "activeId": doc["activeId"], "chats": chats })
}

pub fn get_ai_chat(user_data_dir: &Path, id: &str) -> Option<Value> {
    let id = sanitize_chat_id(id)?;
    let doc = read_ai_chats(user_data_dir);
    doc["chats"]
        .as_array()?
        .iter()
        .find(|chat| chat["id"].as_str() == Some(id.as_str()))
        .cloned()
}

/// Insert or replace a chat, keep the newest [`MAX_CHATS`], and mark it active.
pub fn save_ai_chat(user_data_dir: &Path, id: &str, input: &Value) -> Result<Value> {
    let id = sanitize_chat_id(id)
        .ok_or_else(|| ProbeXError::bad_request("A valid chat id is required"))?;
    let mut doc = read_ai_chats(user_data_dir);
    let existing = doc["chats"]
        .as_array()
        .and_then(|list| {
            list.iter()
                .find(|chat| chat["id"].as_str() == Some(id.as_str()))
        })
        .cloned();
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let chat = sanitize_chat(&id, input, existing.as_ref(), &now);
    let mut chats: Vec<Value> = doc["chats"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|chat| chat["id"].as_str() != Some(id.as_str()))
        .collect();
    chats.insert(0, chat.clone());
    chats.truncate(MAX_CHATS);
    while chats.len() > 1
        && serde_json::to_string(&chats).map_or(0, |text| text.len()) > MAX_AI_CHATS_BYTES
    {
        chats.pop();
    }
    doc = json!({ "activeId": id, "chats": chats });
    write_document(user_data_dir, &doc)?;
    Ok(chat_summary(&chat))
}

pub fn set_active_ai_chat(user_data_dir: &Path, id: &str) -> Result<Value> {
    let mut doc = read_ai_chats(user_data_dir);
    let known = sanitize_chat_id(id).filter(|id| {
        doc["chats"].as_array().is_some_and(|list| {
            list.iter()
                .any(|chat| chat["id"].as_str() == Some(id.as_str()))
        })
    });
    doc["activeId"] = json!(known.unwrap_or_default());
    write_document(user_data_dir, &doc)?;
    Ok(doc["activeId"].clone())
}

pub fn delete_ai_chat(user_data_dir: &Path, id: &str) -> Result<Value> {
    let mut doc = read_ai_chats(user_data_dir);
    let chats: Vec<Value> = doc["chats"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|chat| chat["id"].as_str() != Some(id))
        .collect();
    let active = if doc["activeId"].as_str() == Some(id) {
        chats
            .iter()
            .max_by(|a, b| a["updatedAt"].as_str().cmp(&b["updatedAt"].as_str()))
            .and_then(|chat| chat["id"].as_str())
            .unwrap_or("")
            .to_string()
    } else {
        doc["activeId"].as_str().unwrap_or("").to_string()
    };
    doc = json!({ "activeId": active, "chats": chats });
    write_document(user_data_dir, &doc)?;
    Ok(json!({ "ok": true, "id": id, "activeId": doc["activeId"] }))
}

fn write_document(user_data_dir: &Path, doc: &Value) -> Result<()> {
    let text = serde_json::to_string_pretty(doc).unwrap_or_else(|_| "{}".into());
    write_atomic(&ai_chats_file_path(user_data_dir), text.as_bytes())
}

fn sanitize_document(doc: &Value) -> Value {
    let now = "";
    let chats: Vec<Value> = doc["chats"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|chat| {
                    let id = sanitize_chat_id(chat["id"].as_str()?)?;
                    Some(sanitize_chat(&id, chat, None, now))
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let active = doc["activeId"]
        .as_str()
        .filter(|id| chats.iter().any(|chat| chat["id"].as_str() == Some(*id)))
        .unwrap_or("")
        .to_string();
    json!({ "activeId": active, "chats": chats })
}

fn sanitize_chat(id: &str, input: &Value, existing: Option<&Value>, now: &str) -> Value {
    let messages: Vec<Value> = input["messages"]
        .as_array()
        .map(|list| list.iter().filter_map(sanitize_message).collect())
        .unwrap_or_default();
    let messages: Vec<Value> = messages
        .into_iter()
        .rev()
        .take(MAX_MESSAGES_PER_CHAT)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let title = {
        let supplied = input["title"].as_str().map(str::trim).unwrap_or("");
        let supplied = clip(supplied, MAX_TITLE_CHARS);
        if !supplied.is_empty() {
            supplied
        } else {
            let derived = title_from_messages(&messages);
            if !derived.is_empty() {
                derived
            } else {
                existing
                    .and_then(|chat| chat["title"].as_str())
                    .map(|title| clip(title.trim(), MAX_TITLE_CHARS))
                    .unwrap_or_default()
            }
        }
    };
    let created = input["createdAt"]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            existing
                .and_then(|chat| chat["createdAt"].as_str())
                .filter(|value| !value.trim().is_empty())
        })
        .map(str::to_string)
        .unwrap_or_else(|| {
            if now.is_empty() {
                chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
            } else {
                now.to_string()
            }
        });
    let updated = input["updatedAt"]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if now.is_empty() {
                created.clone()
            } else {
                now.to_string()
            }
        });
    let session_id = input["sessionId"]
        .as_str()
        .map(|value| clip(value.trim(), 120))
        .or_else(|| {
            existing
                .and_then(|chat| chat["sessionId"].as_str())
                .map(|value| clip(value.trim(), 120))
        })
        .unwrap_or_default();
    let target_session_id = input["targetSessionId"]
        .as_str()
        .map(|value| clip(value.trim(), 120))
        .or_else(|| {
            existing
                .and_then(|chat| chat["targetSessionId"].as_str())
                .map(|value| clip(value.trim(), 120))
        })
        .unwrap_or_default();
    json!({
        "id": id,
        "title": title,
        "sessionId": session_id,
        "targetSessionId": target_session_id,
        "createdAt": created,
        "updatedAt": updated,
        "messages": messages,
    })
}

fn sanitize_message(input: &Value) -> Option<Value> {
    match input["role"].as_str()? {
        "user" => Some(json!({
            "role": "user",
            "text": clip(input["text"].as_str().unwrap_or(""), MAX_MESSAGE_CHARS),
        })),
        "assistant" => {
            let commands: Vec<Value> = input["commands"]
                .as_array()
                .map(|list| {
                    list.iter()
                        .take(16)
                        .filter_map(|command| {
                            let cmd = clip(command["cmd"].as_str()?.trim(), 2000);
                            if cmd.is_empty() {
                                return None;
                            }
                            let risk = match command["risk"].as_str() {
                                Some("safe") => "safe",
                                Some("dangerous") => "dangerous",
                                _ => "caution",
                            };
                            Some(json!({
                                "cmd": cmd,
                                "desc": clip(command["desc"].as_str().unwrap_or(""), 500),
                                "risk": risk,
                                "sentAt": clip(command["sentAt"].as_str().unwrap_or(""), 64),
                                "sentLines": command["sentLines"].as_u64().unwrap_or(0).min(10_000),
                            }))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let sources: Vec<Value> = input["sources"]
                .as_array()
                .map(|list| {
                    list.iter()
                        .take(16)
                        .map(|source| {
                            json!({
                                "source": clip(source["source"].as_str().unwrap_or(""), 400),
                                "title": clip(source["title"].as_str().unwrap_or(""), 400),
                                "line": source["line"].as_u64().unwrap_or(0),
                                "score": source["score"].as_u64().unwrap_or(0),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(json!({
                "role": "assistant",
                "tool": clip(input["tool"].as_str().unwrap_or("local"), 40),
                "sessionId": clip(input["sessionId"].as_str().unwrap_or(""), 120),
                "targetLabel": clip(input["targetLabel"].as_str().unwrap_or(""), 200),
                "text": clip(input["text"].as_str().unwrap_or(""), MAX_MESSAGE_CHARS),
                "thinking": clip(input["thinking"].as_str().unwrap_or(""), MAX_MESSAGE_CHARS),
                "commands": commands,
                "sources": sources,
                "notes": clip(input["notes"].as_str().unwrap_or(""), 4000),
                "error": input["error"] == json!(true),
            }))
        }
        _ => None,
    }
}

fn title_from_messages(messages: &[Value]) -> String {
    let raw = messages
        .iter()
        .find(|message| message["role"] == "user")
        .and_then(|message| message["text"].as_str())
        .unwrap_or("");
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    clip(&collapsed, MAX_TITLE_CHARS)
}

fn chat_summary(chat: &Value) -> Value {
    json!({
        "id": chat["id"],
        "title": chat["title"],
        "sessionId": chat["sessionId"],
        "createdAt": chat["createdAt"],
        "updatedAt": chat["updatedAt"],
        "messageCount": chat["messages"].as_array().map_or(0, Vec::len),
    })
}

fn sanitize_chat_id(value: &str) -> Option<String> {
    let id = value.trim();
    if id.is_empty()
        || id.len() > 80
        || !id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
    {
        return None;
    }
    Some(id.to_string())
}

/// Truncate by characters so multi-byte text stays valid.
fn clip(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    let mut out: String = value.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::test_dir;

    fn chat(id: &str, question: &str, answer: &str) -> Value {
        json!({
            "id": id,
            "sessionId": "sess_1",
            "messages": [
                { "role": "user", "text": question },
                { "role": "assistant", "tool": "local", "text": answer, "thinking": "思考过程" },
            ],
        })
    }

    #[test]
    fn saves_lists_reopens_and_deletes_chats() {
        let dir = test_dir();
        let root = dir.path();
        assert_eq!(list_ai_chats(root)["chats"], json!([]));

        let saved = save_ai_chat(
            root,
            "chat_a",
            &chat("chat_a", "at+csq是什么意思", "查询信号质量"),
        )
        .unwrap();
        assert_eq!(saved["id"], "chat_a");
        assert_eq!(saved["title"], "at+csq是什么意思");
        assert_eq!(saved["messageCount"], 2);

        save_ai_chat(
            root,
            "chat_b",
            &chat("chat_b", "Summarize the boot log", "Watchdog reset"),
        )
        .unwrap();
        let list = list_ai_chats(root);
        assert_eq!(list["activeId"], "chat_b");
        assert_eq!(list["chats"].as_array().unwrap().len(), 2);

        let loaded = get_ai_chat(root, "chat_a").unwrap();
        assert_eq!(loaded["messages"][1]["text"], "查询信号质量");
        assert_eq!(loaded["messages"][1]["thinking"], "思考过程");

        set_active_ai_chat(root, "chat_a").unwrap();
        assert_eq!(list_ai_chats(root)["activeId"], "chat_a");

        let deleted = delete_ai_chat(root, "chat_a").unwrap();
        assert_eq!(deleted["activeId"], "chat_b");
        assert!(get_ai_chat(root, "chat_a").is_none());
        assert_eq!(list_ai_chats(root)["chats"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn rejects_bad_ids_and_clips_huge_messages() {
        let dir = test_dir();
        assert!(save_ai_chat(dir.path(), "../escape", &chat("x", "q", "a")).is_err());
        let long = "中".repeat(MAX_MESSAGE_CHARS + 500);
        let input = json!({
            "messages": [
                { "role": "user", "text": long },
                { "role": "assistant", "text": long },
                { "role": "system", "text": "dropped" },
            ],
        });
        save_ai_chat(dir.path(), "chat_long", &input).unwrap();
        let loaded = get_ai_chat(dir.path(), "chat_long").unwrap();
        let messages = loaded["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2, "unknown roles are dropped");
        assert!(messages[0]["text"].as_str().unwrap().chars().count() <= MAX_MESSAGE_CHARS);
    }

    #[test]
    fn preserves_port_target_and_command_send_state() {
        let dir = test_dir();
        let input = json!({
            "sessionId": "ser_6",
            "targetSessionId": "ser_6",
            "messages": [
                { "role": "user", "text": "Check the signal." },
                {
                    "role": "assistant",
                    "tool": "local",
                    "sessionId": "ser_6",
                    "targetLabel": "COM6 @ 921600",
                    "text": "Run AT+CSQ.",
                    "commands": [
                        {
                            "cmd": "AT+CSQ",
                            "desc": "query signal quality",
                            "risk": "safe",
                            "sentAt": "2026-12-23T10:00:00.000Z",
                            "sentLines": 1
                        }
                    ],
                    "sources": [],
                    "notes": ""
                }
            ]
        });
        save_ai_chat(dir.path(), "chat_port", &input).unwrap();
        let loaded = get_ai_chat(dir.path(), "chat_port").unwrap();
        assert_eq!(loaded["targetSessionId"], "ser_6");
        assert_eq!(loaded["messages"][1]["sessionId"], "ser_6");
        assert_eq!(loaded["messages"][1]["targetLabel"], "COM6 @ 921600");
        assert_eq!(
            loaded["messages"][1]["commands"][0]["sentAt"],
            "2026-12-23T10:00:00.000Z"
        );
        assert_eq!(loaded["messages"][1]["commands"][0]["sentLines"], 1);
    }

    #[test]
    fn malformed_file_reads_as_empty_history() {
        let dir = test_dir();
        std::fs::write(ai_chats_file_path(dir.path()), b"{not json").unwrap();
        let list = list_ai_chats(dir.path());
        assert_eq!(list["activeId"], "");
        assert_eq!(list["chats"], json!([]));
    }
}
