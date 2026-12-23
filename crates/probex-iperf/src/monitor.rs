//! Side-channel sampling while a test runs: `top` on the device (over adb) or
//! on this machine, the processes the user watches (iperf3 itself, the wifi
//! daemons, ...) and an optional extra command whose output is kept verbatim.
//!
//! Throughput alone rarely explains a slow link; a pegged CPU or a busy
//! `wpa_supplicant` next to the number usually does.

use std::process::Stdio;
use std::time::Duration;

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Value};
use tokio::process::Command;

use crate::js::{self, get};
use crate::runner::{find_executable, hide_console};

const CUSTOM_MARKER: &str = "__PROBEX_MONITOR_CUSTOM__";
const SAMPLE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CUSTOM_OUTPUT: usize = 16 * 1024;
pub const DEFAULT_WATCH: &[&str] = &["iperf3", "wpa_supplicant", "hostapd"];

#[derive(Debug, Clone, PartialEq)]
pub enum MonitorSource {
    Adb { serial: String },
    Local,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MonitorSpec {
    pub source: MonitorSource,
    pub interval: Duration,
    pub processes: Vec<String>,
    pub top_rows: usize,
    pub command: String,
}

impl MonitorSpec {
    /// Reads `body.monitor`. `Ok(None)` when absent or not enabled.
    pub fn from_body(body: &Value) -> Result<Option<Self>, String> {
        let Some(monitor) = get(Some(body), "monitor").filter(|m| m.is_object()) else {
            return Ok(None);
        };
        if matches!(monitor.get("enabled"), Some(Value::Bool(false))) {
            return Ok(None);
        }
        Self::parse(monitor).map(Some)
    }

    pub fn parse(monitor: &Value) -> Result<Self, String> {
        let m = Some(monitor);
        let source = match js::string_or(get(m, "source"), "adb")
            .to_lowercase()
            .as_str()
        {
            "local" => MonitorSource::Local,
            "adb" => MonitorSource::Adb {
                serial: js::trim(&js::string_or(get(m, "serial"), "")),
            },
            other => return Err(format!("Unknown monitor source: {other}")),
        };
        let seconds = js::to_number(get(m, "intervalSec"));
        let seconds = if seconds.is_finite() && seconds > 0.0 {
            seconds.clamp(1.0, 600.0)
        } else {
            2.0
        };
        let processes: Vec<String> = match get(m, "processes") {
            Some(Value::Array(items)) => items
                .iter()
                .map(|v| js::trim(&js::to_js_string(Some(v))))
                .collect(),
            Some(Value::String(text)) => text.split([',', ';', '\n']).map(js::trim).collect(),
            _ => DEFAULT_WATCH.iter().map(|s| s.to_string()).collect(),
        };
        let processes: Vec<String> = processes
            .into_iter()
            .filter(|p: &String| !p.is_empty())
            .take(16)
            .collect();
        let rows = js::to_number(get(m, "topRows"));
        let top_rows = if rows.is_finite() && rows >= 0.0 {
            (rows as usize).min(50)
        } else {
            8
        };
        let command = js::trim(&js::string_or(get(m, "command"), ""));
        if command.len() > 500 {
            return Err("Monitor command is limited to 500 characters.".into());
        }
        if !command.is_empty() && source == MonitorSource::Local {
            // The extra command is a device-side probe; running user text in a
            // local shell through the loopback API is not something to offer.
            return Err("The extra command is only available for the adb source.".into());
        }
        Ok(Self {
            source,
            interval: Duration::from_millis((seconds * 1000.0) as u64),
            processes,
            top_rows,
            command,
        })
    }

    pub fn source_label(&self) -> String {
        match &self.source {
            MonitorSource::Adb { serial } if serial.is_empty() => "adb".into(),
            MonitorSource::Adb { serial } => format!("adb · {serial}"),
            MonitorSource::Local => "this machine".into(),
        }
    }

    /// The shell script run on the sampled host. Toybox/busybox/procps take
    /// `-b -n 1`; old toolbox only `-n 1`; macOS `-l 1`.
    pub fn script(&self) -> String {
        let mut script =
            "top -b -n 1 2>/dev/null || top -n 1 2>/dev/null || top -l 1 2>/dev/null".to_string();
        if !self.command.is_empty() {
            script.push_str(&format!("; echo {CUSTOM_MARKER}; {}", self.command));
        }
        script
    }
}

// ── top parsing ──────────────────────────────────────────────────────

static TOYBOX_CPU: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)(\d+(?:\.\d+)?)%cpu\b").unwrap());
static TOYBOX_IDLE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)(\d+(?:\.\d+)?)%idle\b").unwrap());
static IDLE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)(\d+(?:\.\d+)?)\s*%?\s*(?:id|idle)\b").unwrap());
static TOOLBOX_CPU: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)User\s+(\d+)%,\s*System\s+(\d+)%(?:,\s*IOW\s+(\d+)%)?(?:,\s*IRQ\s+(\d+)%)?")
        .unwrap()
});

fn number(text: &str) -> Option<f64> {
    text.trim_matches(|c: char| c == '%' || c == '[' || c == ']')
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
}

/// Total CPU in use, 0–100 %, from whichever `top` dialect printed the header.
pub fn parse_cpu_used(header: &str) -> Option<f64> {
    for line in header.lines() {
        if let (Some(total), Some(idle)) = (TOYBOX_CPU.captures(line), TOYBOX_IDLE.captures(line)) {
            let total = number(&total[1])?;
            let idle = number(&idle[1])?;
            if total > 0.0 {
                return Some(((total - idle) / total * 100.0).clamp(0.0, 100.0));
            }
        }
    }
    for line in header.lines() {
        if let Some(c) = TOOLBOX_CPU.captures(line) {
            let sum: f64 = (1..=4)
                .filter_map(|i| c.get(i).and_then(|m| number(m.as_str())))
                .sum();
            return Some(sum.clamp(0.0, 100.0));
        }
    }
    for line in header.lines() {
        let lower = line.to_lowercase();
        if !(lower.contains("cpu")) {
            continue;
        }
        if let Some(c) = IDLE.captures(line) {
            if let Some(idle) = number(&c[1]) {
                return Some((100.0 - idle).clamp(0.0, 100.0));
            }
        }
    }
    None
}

/// Splits a header token like toybox's `S[%CPU]` into `S` and `%CPU`.
fn header_columns(line: &str) -> Vec<String> {
    line.split_whitespace()
        .flat_map(|token| {
            token
                .split('[')
                .map(|part| part.trim_end_matches(']').to_string())
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
        })
        .collect()
}

fn find_column(columns: &[String], names: &[&str]) -> Option<usize> {
    names
        .iter()
        .find_map(|name| columns.iter().position(|c| c.eq_ignore_ascii_case(name)))
}

/// `top` output → `{ cpuUsed, cpuLine, memLine, rows }`; rows keep top's order.
pub fn parse_top(text: &str) -> Value {
    let lines: Vec<&str> = text.lines().map(|l| l.trim_end_matches('\r')).collect();
    let header_index = lines.iter().position(|line| {
        header_columns(line)
            .iter()
            .any(|c| c.eq_ignore_ascii_case("PID"))
    });
    let summary = match header_index {
        Some(i) => lines[..i].join("\n"),
        None => lines.join("\n"),
    };
    let cpu_line = summary
        .lines()
        .find(|l| l.to_lowercase().contains("cpu"))
        .map(js::trim)
        .unwrap_or_default();
    let mem_line = summary
        .lines()
        .map(js::trim)
        .find(|l| {
            let lower = l.to_lowercase();
            lower.starts_with("mem") || lower.contains(" mem") || lower.starts_with("physmem")
        })
        .unwrap_or_default();
    let mut rows = Vec::new();
    if let Some(index) = header_index {
        let columns = header_columns(lines[index]);
        let pid_col = find_column(&columns, &["PID"]).unwrap_or(0);
        let cpu_col = find_column(&columns, &["%CPU", "CPU%", "CPU"]);
        let mem_col = find_column(&columns, &["%MEM", "RES", "RSS", "VSZ", "MEM"]);
        let name_col = columns.len().saturating_sub(1);
        for line in &lines[index + 1..] {
            let tokens: Vec<&str> = line.split_whitespace().collect();
            if tokens.len() < columns.len() || tokens.len() <= pid_col {
                continue;
            }
            let Ok(pid) = tokens[pid_col].parse::<u32>() else {
                continue;
            };
            let name = tokens[name_col..].join(" ");
            rows.push(json!({
                "pid": pid,
                "cpu": cpu_col.and_then(|i| tokens.get(i)).and_then(|t| number(t)),
                "mem": mem_col.and_then(|i| tokens.get(i)).map(|t| t.to_string()).unwrap_or_default(),
                "name": name,
            }));
        }
    }
    json!({
        "cpuUsed": parse_cpu_used(&summary),
        "cpuLine": cpu_line,
        "memLine": mem_line,
        "rows": rows,
    })
}

/// Matches `top` rows against the watch list (case-insensitive substring).
pub fn watch_processes(rows: &[Value], watch: &[String]) -> Value {
    let watched: Vec<Value> = watch
        .iter()
        .map(|name| {
            let needle = name.to_lowercase();
            let matched: Vec<&Value> = rows
                .iter()
                .filter(|row| {
                    row["name"]
                        .as_str()
                        .is_some_and(|n| n.to_lowercase().contains(&needle))
                })
                .collect();
            let cpu: f64 = matched.iter().filter_map(|r| r["cpu"].as_f64()).sum();
            json!({
                "name": name,
                "found": !matched.is_empty(),
                "cpu": if matched.is_empty() { Value::Null } else { json!(round1(cpu)) },
                "pids": matched.iter().map(|r| r["pid"].clone()).collect::<Vec<_>>(),
                "mem": matched.first().map(|r| r["mem"].clone()).unwrap_or(Value::Null),
                "rows": matched,
            })
        })
        .collect();
    Value::Array(watched)
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

/// Script output → one sample (without timing fields).
pub fn build_sample(spec: &MonitorSpec, output: &str) -> Value {
    let (top_text, custom) = match output.find(CUSTOM_MARKER) {
        Some(at) => (
            &output[..at],
            Some(output[at + CUSTOM_MARKER.len()..].trim_matches(['\r', '\n'])),
        ),
        None => (output, None),
    };
    let top = parse_top(top_text);
    let rows = top["rows"].as_array().cloned().unwrap_or_default();
    let watched = watch_processes(&rows, &spec.processes);
    let custom = custom.map(|text| {
        let mut text = text.replace("\r\n", "\n");
        if text.len() > MAX_CUSTOM_OUTPUT {
            let mut cut = MAX_CUSTOM_OUTPUT;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text.truncate(cut);
            text.push_str("\n…");
        }
        text
    });
    let ok = !rows.is_empty() || top["cpuUsed"].is_number();
    json!({
        "ok": ok,
        "message": if ok { Value::Null } else { json!(first_line(output, "top printed nothing usable.")) },
        "source": spec.source_label(),
        "cpuUsed": top["cpuUsed"].as_f64().map(round1),
        "cpuLine": top["cpuLine"],
        "memLine": top["memLine"],
        "watched": watched,
        "top": rows.into_iter().take(spec.top_rows).collect::<Vec<_>>(),
        "custom": custom,
    })
}

fn first_line(text: &str, fallback: &str) -> String {
    text.lines()
        .map(js::trim)
        .find(|l| !l.is_empty())
        .map(|l| l.chars().take(200).collect())
        .unwrap_or_else(|| fallback.to_string())
}

fn error_sample(spec: &MonitorSpec, message: impl Into<String>) -> Value {
    json!({
        "ok": false,
        "message": message.into(),
        "source": spec.source_label(),
        "cpuUsed": null, "cpuLine": "", "memLine": "",
        "watched": [], "top": [], "custom": null,
    })
}

async fn run_hidden(program: &str, args: &[String]) -> Result<(bool, String, String), String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    hide_console(&mut command);
    let child = command
        .spawn()
        .map_err(|e| format!("Could not start {program}: {e}"))?;
    match tokio::time::timeout(SAMPLE_TIMEOUT, child.wait_with_output()).await {
        Ok(Ok(output)) => Ok((
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )),
        Ok(Err(e)) => Err(format!("{program} failed: {e}")),
        Err(_) => Err(format!(
            "{program} did not answer within {}s.",
            SAMPLE_TIMEOUT.as_secs()
        )),
    }
}

fn adb_executable() -> Result<String, String> {
    let adb = find_executable("adb", &[]);
    if adb.is_empty() {
        Err("adb was not found on PATH. Install Android platform-tools.".into())
    } else {
        Ok(adb)
    }
}

/// One sample, never an `Err`: failures are samples with `ok: false`, so a
/// flaky link shows up as gaps in the timeline instead of ending the run.
pub async fn sample(spec: &MonitorSpec) -> Value {
    let started = std::time::Instant::now();
    let script = spec.script();
    let outcome = match &spec.source {
        MonitorSource::Adb { serial } => match adb_executable() {
            Err(e) => Err(e),
            Ok(adb) => {
                let mut args: Vec<String> = Vec::new();
                if !serial.is_empty() {
                    args.extend(["-s".into(), serial.clone()]);
                }
                args.extend(["shell".into(), script]);
                run_hidden(&adb, &args).await
            }
        },
        MonitorSource::Local => {
            if cfg!(windows) {
                Err("Sampling this machine needs top; on Windows use the adb source.".into())
            } else {
                run_hidden("sh", &["-c".into(), script]).await
            }
        }
    };
    let mut value = match outcome {
        Err(message) => error_sample(spec, message),
        Ok((_, stdout, stderr)) if js::trim(&stdout).is_empty() => {
            error_sample(spec, first_line(&stderr, "No output from top."))
        }
        Ok((_, stdout, _)) => build_sample(spec, &stdout),
    };
    value["latencyMs"] = json!(started.elapsed().as_millis() as u64);
    value["at"] = json!(chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string());
    value
}

/// `POST /api/iperf/monitor/sample`.
pub async fn sample_request(body: &Value) -> probex_domain::Result<Value> {
    let spec = MonitorSpec::parse(body).map_err(probex_domain::ProbeXError::bad_request)?;
    Ok(sample(&spec).await)
}

/// `adb devices -l` output → `[{ serial, state, model }]`.
pub fn parse_adb_devices(text: &str) -> Vec<Value> {
    text.lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty() && !l.starts_with("List of devices") && !l.starts_with('*'))
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let serial = parts.next()?;
            let state = parts.next().unwrap_or("");
            let model = parts
                .clone()
                .find_map(|p| p.strip_prefix("model:"))
                .unwrap_or("")
                .replace('_', " ");
            Some(json!({ "serial": serial, "state": state, "model": model }))
        })
        .collect()
}

/// `GET /api/iperf/adb-devices`.
pub async fn adb_devices() -> Value {
    let adb = match adb_executable() {
        Ok(adb) => adb,
        Err(message) => return json!({ "available": false, "devices": [], "message": message }),
    };
    match run_hidden(&adb, &["devices".into(), "-l".into()]).await {
        Ok((_, stdout, _)) => {
            json!({ "available": true, "devices": parse_adb_devices(&stdout), "message": "" })
        }
        Err(message) => json!({ "available": true, "devices": [], "message": message }),
    }
}

// ── report ───────────────────────────────────────────────────────────

fn stats(values: &[f64]) -> Option<(f64, f64)> {
    if values.is_empty() {
        return None;
    }
    let max = values.iter().cloned().fold(f64::MIN, f64::max);
    let avg = values.iter().sum::<f64>() / values.len() as f64;
    Some((round1(avg), round1(max)))
}

/// Aggregates of the samples taken during the run.
pub fn monitor_summary(spec: &MonitorSpec, samples: &[Value]) -> Value {
    let good: Vec<&Value> = samples.iter().filter(|s| s["ok"] == true).collect();
    let cpu: Vec<f64> = good.iter().filter_map(|s| s["cpuUsed"].as_f64()).collect();
    let processes: Vec<Value> = spec
        .processes
        .iter()
        .map(|name| {
            let values: Vec<f64> = good
                .iter()
                .filter_map(|s| {
                    s["watched"]
                        .as_array()?
                        .iter()
                        .find(|w| w["name"] == name.as_str())?["cpu"]
                        .as_f64()
                })
                .collect();
            let (avg, max) =
                stats(&values).map_or((Value::Null, Value::Null), |(a, m)| (json!(a), json!(m)));
            json!({ "name": name, "seen": values.len(), "cpuAvg": avg, "cpuMax": max })
        })
        .collect();
    let (cpu_avg, cpu_max) =
        stats(&cpu).map_or((Value::Null, Value::Null), |(a, m)| (json!(a), json!(m)));
    json!({
        "source": spec.source_label(),
        "intervalSec": spec.interval.as_secs_f64(),
        "samples": samples.len(),
        "failed": samples.len() - good.len(),
        "cpuAvg": cpu_avg,
        "cpuMax": cpu_max,
        "processes": processes,
    })
}

fn pct(value: &Value) -> String {
    value
        .as_f64()
        .map_or_else(|| "—".to_string(), |v| format!("{v:.1} %"))
}

/// A Markdown section appended to the run report.
pub fn monitor_report_section(summary: &Value) -> String {
    let mut out = String::new();
    out.push_str("\n## Monitor during the run\n\n");
    out.push_str(&format!(
        "Source: {} · {} sample(s) every {} s{}\n\n",
        js::to_js_string(summary.get("source")),
        summary["samples"],
        js::num_to_string(summary["intervalSec"].as_f64().unwrap_or(0.0)),
        match summary["failed"].as_u64() {
            Some(n) if n > 0 => format!(" · {n} failed"),
            _ => String::new(),
        }
    ));
    out.push_str("| Metric | Avg | Max | Samples |\n|---|---|---|---|\n");
    out.push_str(&format!(
        "| Total CPU used | {} | {} | {} |\n",
        pct(&summary["cpuAvg"]),
        pct(&summary["cpuMax"]),
        summary["samples"].as_u64().unwrap_or(0) - summary["failed"].as_u64().unwrap_or(0)
    ));
    for process in summary["processes"].as_array().into_iter().flatten() {
        let seen = process["seen"].as_u64().unwrap_or(0);
        out.push_str(&format!(
            "| `{}` CPU | {} | {} | {} |\n",
            js::to_js_string(process.get("name")).replace('|', "\\|"),
            pct(&process["cpuAvg"]),
            pct(&process["cpuMax"]),
            if seen == 0 {
                "not running".to_string()
            } else {
                seen.to_string()
            }
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOYBOX: &str = "Tasks: 412 total,   1 running, 411 sleeping\n\
  Mem:  3.6G total,  3.4G used,  205M free,  4.0M buffers\n\
800%cpu  40%user   0%nice  40%sys 720%idle   0%iow   0%irq   0%sirq   0%host\n\
  PID USER         PR  NI VIRT  RES  SHR S[%CPU] %MEM     TIME+ ARGS\n\
 1234 root         20   0  12M 3.1M 2.0M S 25.0   0.1   0:01.20 iperf3 -s -p 5201\n\
  987 wifi         20   0  30M 5.5M 4.0M S  4.5   0.2   0:10.00 wpa_supplicant -iwlan0\n\
  100 root         20   0    0    0    0 S  0.0   0.0   0:00.00 [kworker/0:1]\n";

    const BUSYBOX: &str = "Mem: 51236K used, 12000K free, 0K shrd, 1024K buff, 9000K cached\n\
CPU:  12.0% usr   8.0% sys   0.0% nic  78.5% idle   0.0% io   0.0% irq   1.5% sirq\n\
Load average: 0.50 0.40 0.30 2/80 1500\n\
  PID  PPID USER     STAT   VSZ %VSZ %CPU COMMAND\n\
 1500     1 root     S     2048   3%  15% iperf3 -s\n\
  321     1 root     S     4096   6%   2% hostapd /etc/hostapd.conf\n";

    fn spec() -> MonitorSpec {
        MonitorSpec::parse(&json!({ "source": "adb", "processes": "iperf3, wpa_supplicant, hostapd", "command": "cat /proc/net/wireless" })).unwrap()
    }

    #[test]
    fn toybox_top_gives_cpu_and_watched_processes() {
        let top = parse_top(TOYBOX);
        assert_eq!(top["cpuUsed"], 10.0);
        assert!(top["memLine"].as_str().unwrap().starts_with("Mem:"));
        assert_eq!(top["rows"][0]["pid"], 1234);
        assert_eq!(top["rows"][0]["cpu"], 25.0);
        assert_eq!(top["rows"][0]["name"], "iperf3 -s -p 5201");
        let sample = build_sample(
            &spec(),
            &format!("{TOYBOX}{CUSTOM_MARKER}\nwlan0: 0000 60. -50.\n"),
        );
        assert_eq!(sample["ok"], true);
        assert_eq!(sample["watched"][0]["cpu"], 25.0);
        assert_eq!(sample["watched"][1]["cpu"], 4.5);
        assert_eq!(sample["watched"][2]["found"], false);
        assert_eq!(sample["custom"], "wlan0: 0000 60. -50.");
    }

    #[test]
    fn busybox_top_is_parsed_too() {
        let top = parse_top(BUSYBOX);
        assert_eq!(top["cpuUsed"], 21.5);
        assert_eq!(top["rows"][1]["name"], "hostapd /etc/hostapd.conf");
        assert_eq!(top["rows"][0]["cpu"], 15.0);
    }

    #[test]
    fn garbage_output_is_a_failed_sample_not_a_panic() {
        let sample = build_sample(&spec(), "error: no devices/emulators found\n");
        assert_eq!(sample["ok"], false);
        assert_eq!(sample["message"], "error: no devices/emulators found");
    }

    #[test]
    fn spec_rejects_local_custom_commands_and_clamps_interval() {
        assert!(MonitorSpec::parse(&json!({ "source": "local", "command": "rm -rf /" })).is_err());
        let s = MonitorSpec::parse(&json!({ "source": "adb", "intervalSec": 0.1 })).unwrap();
        assert_eq!(s.interval, Duration::from_secs(1));
        assert_eq!(s.processes, DEFAULT_WATCH);
        assert_eq!(
            MonitorSpec::from_body(&json!({ "monitor": { "enabled": false } })),
            Ok(None)
        );
    }

    #[test]
    fn summary_and_report_section() {
        let s = spec();
        let a = build_sample(&s, TOYBOX);
        let failed = error_sample(&s, "offline");
        let summary = monitor_summary(&s, &[a.clone(), a, failed]);
        assert_eq!(summary["samples"], 3);
        assert_eq!(summary["failed"], 1);
        assert_eq!(summary["cpuAvg"], 10.0);
        assert_eq!(summary["processes"][0]["cpuMax"], 25.0);
        let section = monitor_report_section(&summary);
        assert!(section.contains("| `iperf3` CPU | 25.0 % | 25.0 % | 2 |"));
        assert!(section.contains("| `hostapd` CPU | — | — | not running |"));
    }

    #[test]
    fn adb_device_list() {
        let devices = parse_adb_devices("List of devices attached\nabc123 device usb:1-1 product:x model:Pixel_7 device:y\nemulator-5554 offline\n\n");
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0]["model"], "Pixel 7");
        assert_eq!(devices[1]["state"], "offline");
    }
}
