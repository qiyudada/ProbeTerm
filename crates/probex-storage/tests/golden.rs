//! Rust vs. the original app-server.js on tricky inputs.
//!
//! `fixtures/golden.json` is produced by `fixtures/gen_golden.js`, which runs
//! the real JS functions. Every comparison is on the exact `JSON.stringify(x,
//! null, 2)` text the Electron app wrote to disk.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use probex_storage::js::stringify_pretty;
use probex_storage::{capture, profile, recent};
use serde_json::{json, Value};

fn golden() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/golden.json");
    let mut fixture: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    fixture["defaultProfileText"] = json!(with_timestamp_setting(
        fixture["defaultProfileText"].as_str().unwrap(),
        None,
        true,
    ));
    for case in fixture["profiles"].as_array_mut().unwrap() {
        if let Some(text) = case["text"].as_str() {
            case["text"] = json!(with_timestamp_setting(
                text,
                Some(case["inputText"].as_str().unwrap()),
                true,
            ));
        }
    }
    for case in fixture["applies"].as_array_mut().unwrap() {
        if let Some(text) = case["text"].as_str() {
            case["text"] = json!(with_timestamp_setting(text, None, false));
        }
    }
    fixture
}

// The golden files predate several desktop settings and the 30,000-line
// scrollback default. Keep comparing every legacy field while projecting those
// intentional changes onto the expected profile. A supplied input lets us tell
// an omitted/invalid scrollback from a user who explicitly saved 10,000.
fn with_timestamp_setting(
    text: &str,
    input_text: Option<&str>,
    project_scrollback_default: bool,
) -> String {
    let mut value: Value = serde_json::from_str(text).unwrap();
    let profile = if value.get("profile").is_some() {
        &mut value["profile"]
    } else {
        &mut value
    };
    let settings = profile["settings"].as_object_mut().unwrap();
    assert!(settings.contains_key("atPanelVisible"));
    let legacy_settings = std::mem::take(settings);
    // The background preference was added after the JS snapshot. Existing
    // profiles choose dark, so project that default ahead of the legacy theme.
    settings.insert("appearance".into(), json!("dark"));
    for (key, entry) in legacy_settings {
        let is_anchor = key == "atPanelVisible";
        if key == "localModelBaseUrl" {
            // The runtime provider was added after the JS snapshot. Existing
            // profiles used Ollama, so project that default before the URL.
            settings.insert("localModelProvider".into(), json!("ollama"));
        }
        settings.insert(key, entry);
        if is_anchor {
            settings.insert("autoOpenQuickCommandsAtPort".into(), json!(true));
            settings.insert("terminalTimestamps".into(), json!(false));
            settings.insert(
                "recordingMaxMb".into(),
                json!(profile::DEFAULT_RECORDING_MAX_MB),
            );
        }
    }
    if project_scrollback_default && input_text.is_none_or(uses_default_scrollback) {
        profile["settings"]["scrollback"] = json!(profile::DEFAULT_WEBVIEW_SCROLLBACK);
    }
    stringify_pretty(&value)
}

fn uses_default_scrollback(input_text: &str) -> bool {
    let input: Value = serde_json::from_str(input_text).unwrap();
    match input
        .get("settings")
        .and_then(|settings| settings.get("scrollback"))
    {
        Some(value) => {
            profile::clamp_scrollback(Some(value)) == profile::DEFAULT_WEBVIEW_SCROLLBACK
        }
        None => true,
    }
}

fn parse(text: &Value) -> Value {
    serde_json::from_str(text.as_str().unwrap()).unwrap()
}

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("probex-storage-golden")
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn check(label: &str, case: &Value, result: probex_domain::Result<Value>) {
    match result {
        Ok(value) => {
            assert!(
                case["ok"].as_bool().unwrap(),
                "{label}: JS threw {} but Rust succeeded",
                case["error"]
            );
            assert_eq!(
                stringify_pretty(&value),
                case["text"].as_str().unwrap(),
                "{label}"
            );
        }
        Err(err) => {
            assert!(
                !case["ok"].as_bool().unwrap(),
                "{label}: Rust failed ({err}) but JS succeeded"
            );
        }
    }
}

#[test]
fn default_profile_matches() {
    let g = golden();
    assert_eq!(
        stringify_pretty(&profile::default_profile()),
        g["defaultProfileText"].as_str().unwrap()
    );
}

#[test]
fn multi_reply_rules_and_choice_memory_round_trip() {
    let input = json!({
        "settings": {
            "autoReplyRules": [{
                "id": "ar_password",
                "pattern": "Password:",
                "response": "one\\n",
                "replies": [
                    { "id": "reply_one", "response": "one\\n" },
                    { "id": "reply_two", "response": "two\\n" },
                    { "response": "" }
                ],
                "autoSend": true
            }],
            "autoReplyMemory": {
                "serial-usb:2c7c:6005:ABC:2": {
                    "ar_password": { "replyId": "reply_two", "updatedAt": 1234 }
                },
                "bad": { "rule": { "replyId": "" } }
            }
        }
    });
    let sanitized = profile::sanitize_profile(&input).unwrap();
    let rule = &sanitized["settings"]["autoReplyRules"][0];
    assert_eq!(rule["id"], "ar_password");
    assert_eq!(rule["replies"].as_array().unwrap().len(), 2);
    assert_eq!(rule["replies"][1]["id"], "reply_two");
    assert_eq!(
        sanitized["settings"]["autoReplyMemory"]["serial-usb:2c7c:6005:ABC:2"]["ar_password"],
        json!({ "replyId": "reply_two", "updatedAt": 1234 })
    );
    assert!(sanitized["settings"]["autoReplyMemory"]
        .get("bad")
        .is_none());

    let dir = scratch("multi-reply-memory");
    profile::write_profile(&dir, &sanitized).unwrap();
    assert_eq!(profile::read_profile(&dir), sanitized);
}

#[test]
fn quick_command_group_order_is_normalized_and_round_trips() {
    let input = json!({
        "settings": {
            "quickCommandGroupOrder": [" Linux ", "bogus", "linux", "custom"]
        }
    });
    let sanitized = profile::sanitize_profile(&input).unwrap();
    assert_eq!(
        sanitized["settings"]["quickCommandGroupOrder"],
        json!(["linux", "custom", "at"])
    );

    let dir = scratch("quick-command-group-order");
    std::fs::write(
        dir.join(profile::PROFILE_FILE),
        stringify_pretty(&sanitized),
    )
    .unwrap();
    assert_eq!(profile::read_profile(&dir), sanitized);
}

#[test]
fn sanitize_profile_matches_js() {
    let g = golden();
    let cases = g["profiles"].as_array().unwrap();
    assert!(cases.len() > 80);
    for case in cases {
        let input = parse(&case["inputText"]);
        check(
            case["inputText"].as_str().unwrap(),
            case,
            profile::sanitize_profile(&input),
        );
    }
}

#[test]
fn sanitized_profiles_are_stable_and_read_back() {
    let g = golden();
    let dir = scratch("profiles");
    for case in g["profiles"].as_array().unwrap() {
        let label = case["inputText"].as_str().unwrap();
        std::fs::write(dir.join(profile::PROFILE_FILE), label).unwrap();
        let read = profile::read_profile(&dir);
        if case["ok"].as_bool().unwrap() {
            assert_eq!(
                stringify_pretty(&read),
                case["text"].as_str().unwrap(),
                "{label}"
            );
            profile::write_profile(&dir, &read).unwrap();
            let written = std::fs::read_to_string(dir.join(profile::PROFILE_FILE)).unwrap();
            assert_eq!(
                profile::read_profile(&dir),
                serde_json::from_str::<Value>(&written).unwrap(),
                "{label}"
            );
        } else {
            // readProfile falls back to the defaults when sanitising throws.
            assert_eq!(read, profile::default_profile(), "{label}");
        }
    }
}

#[test]
fn export_config_bundle_matches_js() {
    let g = golden();
    for case in g["exports"].as_array().unwrap() {
        let input = parse(&case["inputText"]);
        check(
            case["inputText"].as_str().unwrap(),
            case,
            Ok(profile::export_config_bundle_at(&input, "EXPORTED_AT")),
        );
    }
}

#[test]
fn apply_config_bundle_matches_js_including_legacy_kind() {
    let g = golden();
    let cases = g["applies"].as_array().unwrap();
    // The first case is a legacy `ai-serial-config` (extension-style) bundle.
    assert_eq!(parse(&cases[0]["bundleText"])["kind"], "ai-serial-config");
    for case in cases {
        let current_text = case["currentText"].as_str().unwrap();
        let current = if current_text == "{}" {
            profile::sanitize_profile(&json!({})).unwrap()
        } else {
            parse(&case["currentText"])
        };
        let bundle = parse(&case["bundleText"]);
        let result =
            profile::apply_config_bundle_with(&current, &bundle, &mut || "imported-ID".into())
                .map(|r| json!({ "profile": r.profile, "summary": r.summary }));
        check(case["bundleText"].as_str().unwrap(), case, result);
    }
}

#[test]
fn config_bundle_round_trip() {
    let g = golden();
    let rich = parse(&g["applies"][1]["currentText"]);
    let current = profile::sanitize_profile(&rich).unwrap();
    let bundle = profile::export_config_bundle(&current);
    assert!(profile::is_config_bundle(&bundle));
    let applied =
        profile::apply_config_bundle(&profile::sanitize_profile(&json!({})).unwrap(), &bundle)
            .unwrap();
    // Everything but transient recent ports and the layout-only keys survives.
    let mut expected = current.clone();
    expected["serial"]["recentPorts"] = json!([]);
    for key in ["sidebarCollapsedBlocks", "sessionOrder"] {
        expected["settings"][key] = json!([]);
    }
    expected["settings"]["highlightRulesCollapsed"] = json!(true);
    // Quick commands travel in the extension shape (name/command/group).
    expected["quickCommands"] = applied.profile["quickCommands"].clone();
    expected["editor"] = applied.profile["editor"].clone();
    assert_eq!(applied.profile, expected);
    assert_eq!(applied.summary["quickCommands"], 2);
}

#[test]
fn import_config_bundle_route() {
    let dir = scratch("import");
    let err = profile::import_config_bundle(&dir, &json!({ "kind": "other" })).unwrap_err();
    assert_eq!(err.code, probex_domain::ErrorCode::BadConfig);
    let legacy = json!({
        "kind": "ai-serial-config",
        "settings": { "defaultBaudrate": 921600 },
        "quickCommands": [{ "name": "CSQ", "command": "AT+CSQ", "group": "at" }],
    });
    let out = profile::import_config_bundle(&dir, &legacy).unwrap();
    assert_eq!(out["ok"], true);
    assert_eq!(out["imported"]["settings"], json!(["defaultBaudrate"]));
    let backup = PathBuf::from(out["backupPath"].as_str().unwrap());
    assert!(backup.starts_with(dir.join("backups")));
    assert_eq!(
        std::fs::read_to_string(&backup).unwrap(),
        stringify_pretty(&profile::default_profile())
    );
    let saved = profile::read_profile(&dir);
    assert_eq!(saved["serial"]["baudrate"], 921600);
    assert_eq!(saved["quickCommands"][0]["category"], "at");
    assert!(saved["quickCommands"][0]["id"]
        .as_str()
        .unwrap()
        .starts_with("imported-"));
    assert_eq!(saved, out["profile"]);
}

#[test]
fn bundle_kind_check_matches_js() {
    let g = golden();
    for case in g["kinds"].as_array().unwrap() {
        let body = parse(&case["inputText"]);
        assert_eq!(
            json!(profile::is_config_bundle(&body)),
            case["value"],
            "{}",
            case["inputText"]
        );
    }
}

#[test]
fn recent_session_keys_and_dedupe_match_js() {
    let g = golden();
    for case in g["keys"].as_array().unwrap() {
        let entry = parse(&case["inputText"]);
        assert_eq!(
            json!(recent::recent_session_key(&entry)),
            case["value"],
            "{}",
            case["inputText"]
        );
    }
    for case in g["endpoints"].as_array().unwrap() {
        let value = parse(&case["inputText"]);
        assert_eq!(
            json!(recent::is_likely_remote_endpoint(Some(&value))),
            case["value"],
            "{}",
            case["inputText"]
        );
    }
    let lists = &g["recentLists"];
    let input = parse(&lists["inputText"]);
    let sanitized = recent::sanitize_recent_sessions(input.as_array().unwrap());
    assert_eq!(json!(sanitized), lists["sanitized"]);
    assert_eq!(
        json!(recent::deduplicate_recent_sessions(&sanitized)),
        lists["deduped"]
    );
}

#[test]
fn recent_session_operations_match_js() {
    let g = golden();
    let dir = scratch("recent");
    for (i, case) in g["recentOps"].as_array().unwrap().iter().enumerate() {
        let args = parse(&case["argsText"]);
        let label = format!("#{i} {} {}", case["op"], case["argsText"]);
        let returned = match case["op"].as_str().unwrap() {
            "write" => {
                recent::write_recent_sessions(&dir, args[0].as_array().unwrap()).unwrap();
                Value::Null
            }
            "add" => {
                recent::add_recent_session_at(&dir, &args[0], "NOW").unwrap();
                Value::Null
            }
            "update" => recent::update_recent_session(&dir, args[0].as_str().unwrap(), &args[1])
                .unwrap()
                .map(|u| json!({ "entry": u.entry, "key": u.key }))
                .unwrap_or(Value::Null),
            "remove" => {
                recent::remove_recent_session(&dir, &args[0]).unwrap();
                Value::Null
            }
            other => panic!("unknown op {other}"),
        };
        assert_eq!(returned, case["returned"], "{label}");
        let file = std::fs::read_to_string(dir.join(recent::RECENT_SESSIONS_FILE)).ok();
        assert_eq!(json!(file), case["file"], "{label}");
    }
}

#[test]
fn recent_session_routes() {
    let dir = scratch("recent-routes");
    recent::add_recent_session_at(
        &dir,
        &json!({ "type": "serial", "port": "COM1", "lastSessionId": "s1" }),
        "T",
    )
    .unwrap();
    recent::add_recent_session_at(&dir, &json!({ "type": "ssh", "host": "h" }), "T").unwrap();
    let active: HashSet<String> = ["s1".to_string()].into();
    let listed = recent::list_recent_sessions(&dir, &active);
    assert_eq!(listed["recentSessions"][0]["isActive"], false);
    assert_eq!(listed["recentSessions"][1]["isActive"], true);

    let put = recent::put_recent_session(&dir, "serial:COM1:115200", &json!({ "baudrate": 9600 }))
        .unwrap();
    assert_eq!(put["key"], "serial:COM1:9600");
    assert_eq!(
        recent::put_recent_session(&dir, "missing", &json!({}))
            .unwrap_err()
            .code
            .http_status(),
        404
    );
    let deleted = recent::delete_recent_session_by_key(&dir, "ssh:h:22:").unwrap();
    assert_eq!(deleted, json!({ "ok": true, "removed": true }));
    let deleted = recent::delete_recent_session_by_key(&dir, "ssh:h:22:").unwrap();
    assert_eq!(deleted["removed"], false);
    recent::clear_recent_sessions(&dir).unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join(recent::RECENT_SESSIONS_FILE)).unwrap(),
        "[]"
    );
}

#[test]
fn file_and_path_helpers_match_js() {
    let g = golden();
    for case in g["tokens"].as_array().unwrap() {
        assert_eq!(
            capture::sanitize_file_token(case["input"].as_str().unwrap()),
            case["value"].as_str().unwrap()
        );
    }
    for case in g["logNames"].as_array().unwrap() {
        assert_eq!(
            capture::ensure_log_file_name(case["input"].as_str().unwrap()),
            case["value"].as_str().unwrap()
        );
    }
    for case in g["contextKinds"].as_array().unwrap() {
        assert_eq!(
            capture::sanitize_context_kind(case["input"].as_str().unwrap()),
            case["value"].as_str().unwrap()
        );
    }
    let home = PathBuf::from(g["home"].as_str().unwrap());
    for case in g["expand"].as_array().unwrap() {
        assert_eq!(
            profile::expand_home_dir_in(case["input"].as_str().unwrap(), &home),
            case["value"].as_str().unwrap(),
            "{}",
            case["input"]
        );
    }
    if dirs::home_dir().as_deref() == Some(home.as_path()) {
        let repo_root = PathBuf::from(g["repoRoot"].as_str().unwrap());
        for case in g["reportPaths"].as_array().unwrap() {
            let path = profile::resolve_tracker_report_path(
                case["dir"].as_str().unwrap(),
                Some(&case["file"]),
                &repo_root,
            );
            assert_eq!(
                path,
                PathBuf::from(case["value"].as_str().unwrap()),
                "{case}"
            );
        }
    }
}
