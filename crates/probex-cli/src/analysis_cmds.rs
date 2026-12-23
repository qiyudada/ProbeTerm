//! Offline log/text commands: `scan`, `pack-context`, `export-to-ai`,
//! `skill-search`, `sms pdu encode|decode`.

use std::io::Read;
use std::path::{Path, PathBuf};

use probex_analysis::context::ContextPacker;
use probex_analysis::export::{build_ai_prompt_from_log, PromptOptions};
use probex_analysis::patterns::FailureMatcher;
use probex_analysis::skill_kb::SkillKnowledgeBase;
use probex_analysis::sms::{decode_pdu, encode_pdu, parse_int_base0};
use probex_analysis::SessionMetadata;
use probex_storage::AppPaths;
use serde_json::{json, Value};

use crate::args::{
    ContextArgs, PduCommand, PduDecodeArgs, PduEncodeArgs, ScanArgs, SkillSearchArgs, SmsArgs,
    SmsCommand,
};
use crate::output::{render_table, write_json, CliError, CmdResult, Io};

fn read_error(path: &Path, error: std::io::Error) -> CliError {
    CliError::failed(format!("Cannot read {}: {error}", path.display()))
}

pub fn scan(args: ScanArgs, io: &mut Io<'_>) -> CmdResult {
    let events = FailureMatcher::default()
        .scan_file(&args.log_file)
        .map_err(|e| read_error(&args.log_file, e))?;
    if args.json {
        let items: Vec<Value> = events
            .iter()
            .map(|event| {
                json!({
                    "pattern_id": event.pattern_id,
                    "name": event.name,
                    "severity": event.severity,
                    "line_number": event.line_number,
                    "line": event.line,
                    "hint": event.hint,
                    "timestamp": event.timestamp,
                })
            })
            .collect();
        write_json(io, &Value::Array(items))?;
        return Ok(0);
    }
    if events.is_empty() {
        writeln!(io.out, "No known failure pattern matched.")?;
        return Ok(0);
    }
    let rows: Vec<Vec<String>> = events
        .iter()
        .map(|e| {
            vec![
                e.severity.clone(),
                e.name.clone(),
                e.line_number.to_string(),
                e.hint.clone(),
            ]
        })
        .collect();
    write!(
        io.out,
        "{}",
        render_table(
            "Failure Events",
            &["Severity", "Name", "Line", "Hint"],
            &rows
        )
    )?;
    Ok(0)
}

fn metadata(args: &ContextArgs) -> SessionMetadata {
    SessionMetadata {
        module: args.module.clone(),
        sdk_version: args.sdk_version.clone(),
        firmware: args.firmware.clone(),
        port: args.port.clone(),
        baudrate: args.baudrate,
        ..SessionMetadata::default()
    }
}

fn write_text_file(path: &Path, text: &str) -> Result<(), CliError> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, text)
        .map_err(|e| CliError::failed(format!("Cannot write {}: {e}", path.display())))
}

pub fn pack_context(args: ContextArgs, io: &mut Io<'_>) -> CmdResult {
    let packer = ContextPacker::default();
    let package = packer
        .build_from_log(&args.log_file, Some(metadata(&args)))
        .map_err(|e| read_error(&args.log_file, e))?;
    let markdown = packer.to_markdown(&package);
    match &args.output {
        Some(output) => {
            write_text_file(output, &markdown)?;
            writeln!(io.out, "Context written to {}", output.display())?;
        }
        None => write!(io.out, "{markdown}")?,
    }
    Ok(0)
}

pub fn export_to_ai(args: ContextArgs, io: &mut Io<'_>) -> CmdResult {
    let options = PromptOptions {
        metadata: metadata(&args),
        workspace_paths: vec![std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))],
        ..PromptOptions::default()
    };
    let package = build_ai_prompt_from_log(&args.log_file, &options)
        .map_err(|e| read_error(&args.log_file, e))?;
    let output = args.output.clone().unwrap_or_else(|| {
        let stamp = chrono::Local::now().timestamp();
        AppPaths::resolve()
            .sessions_dir()
            .join(format!("ai_prompt_{stamp}.md"))
    });
    write_text_file(&output, &package.prompt)?;
    writeln!(io.out, "AI prompt written to {}", output.display())?;
    writeln!(
        io.out,
        "Scanned {} log lines; matched {} failure event(s).",
        package.line_count,
        package.events.len()
    )?;
    if package.truncated {
        writeln!(io.out, "Log content was truncated to fit AI chat context.")?;
    }
    for warning in &package.warnings {
        writeln!(io.out, "{warning}")?;
    }
    Ok(0)
}

pub fn skill_search(args: SkillSearchArgs, io: &mut Io<'_>) -> CmdResult {
    let kb = match &args.root {
        Some(root) => SkillKnowledgeBase::for_dir(root.clone()),
        None => SkillKnowledgeBase::for_workspace(&AppPaths::resolve().workspace_dir),
    };
    let results = kb.search(&args.query, args.limit);
    if args.json {
        let items: Vec<Value> = results
            .iter()
            .map(|r| json!({"score": r.score, "title": r.title, "path": r.path.display().to_string(), "snippet": r.snippet}))
            .collect();
        write_json(io, &Value::Array(items))?;
        return Ok(0);
    }
    if results.is_empty() {
        writeln!(io.out, "No local knowledge result found.")?;
        return Ok(0);
    }
    let rows: Vec<Vec<String>> = results
        .iter()
        .map(|r| {
            vec![
                r.score.to_string(),
                r.title.clone(),
                r.path.display().to_string(),
                r.snippet.clone(),
            ]
        })
        .collect();
    write!(
        io.out,
        "{}",
        render_table(
            "Skill Search Results",
            &["Score", "Title", "Path", "Snippet"],
            &rows
        )
    )?;
    Ok(0)
}

pub fn sms(args: SmsArgs, io: &mut Io<'_>) -> CmdResult {
    let SmsCommand::Pdu(pdu) = args.command;
    match pdu.command {
        PduCommand::Encode(a) => sms_encode(a, io),
        PduCommand::Decode(a) => sms_decode(a, io),
    }
}

fn sms_encode(args: PduEncodeArgs, io: &mut Io<'_>) -> CmdResult {
    let dcs = match args.dcs.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(text) => Some(
            parse_int_base0(text)
                .ok_or_else(|| CliError::failed(format!("Invalid integer value: {text}")))?,
        ),
    };
    let result = encode_pdu(&args.da, &args.text, &args.smsc, 0, dcs)
        .map_err(|e| CliError::failed(e.message))?;
    if args.json {
        write_json(io, &result.to_json())?;
    } else {
        writeln!(io.out, "{}", result.pdu)?;
    }
    Ok(0)
}

fn sms_decode(args: PduDecodeArgs, io: &mut Io<'_>) -> CmdResult {
    let source = match args.pdu_hex {
        Some(text) => text,
        None => {
            let mut text = String::new();
            std::io::stdin().read_to_string(&mut text)?;
            text
        }
    };
    let result = decode_pdu(&source).map_err(|e| CliError::failed(e.message))?;
    let payload = result.to_json();
    if !args.text {
        write_json(io, &payload)?;
        return Ok(0);
    }
    let rows: Vec<Vec<String>> = ["smsc", "sender", "scts", "tp_dcs", "tp_dcs_label", "text"]
        .iter()
        .map(|key| {
            let value = match payload.get(*key) {
                Some(Value::String(text)) => text.clone(),
                Some(other) => other.to_string(),
                None => String::new(),
            };
            vec![key.to_string(), value]
        })
        .collect();
    write!(
        io.out,
        "{}",
        render_table("SMS PDU", &["Field", "Value"], &rows)
    )?;
    Ok(0)
}
