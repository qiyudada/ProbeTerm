//! Hardware/environment snapshot for AI debugging context (port of `src/hwinfo.py`).
//!
//! Collects system, CPU, memory, serial/USB devices, serial kernel modules and
//! recent kernel messages. The system-tool collectors (`uname`, `lsusb`, `dmesg`...)
//! run those tools exactly as the original did, with `LC_ALL=C` and a 5 s timeout;
//! a missing tool leaves its section empty.

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Value};

const CMD_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HwinfoReport {
    pub uname: String,
    pub os_release: String,
    pub hostname: String,
    pub cpu_model: String,
    pub memory_total: String,
    pub tty_devices: Vec<String>,
    pub usb_serial: Vec<String>,
    pub pci_serial: Vec<String>,
    pub kernel_modules: Vec<String>,
    pub dmesg_serial: String,
    pub disk_usage: String,
    pub dmidecode_system: String,
    pub collected_at: String,
    pub errors: Vec<String>,
}

/// Output of [`hwinfo_payload`]: parsed JSON for `json`, text for everything else.
#[derive(Debug, Clone, PartialEq)]
pub enum HwinfoOutput {
    Json(Value),
    Text(String),
}

// ── helpers ──────────────────────────────────────────────────────────────────

/// Run `cmd`, return `(stdout, stderr, exit_code)`, both trimmed. Never fails.
fn run(cmd: &[&str], timeout: Duration) -> (String, String, i32) {
    let mut command = Command::new(cmd[0]);
    command
        .args(&cmd[1..])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // A desktop GUI has no console to inherit, so Windows would open a new
    // console window for every probe unless the child is marked windowless.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let spawned = command.spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return (String::new(), format!("command not found: {}", cmd[0]), 127)
        }
        Err(err) => return (String::new(), err.to_string(), 1),
    };
    // Drain the pipes on threads so a chatty command cannot block on a full pipe.
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let out_reader = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        if let Some(pipe) = stdout.as_mut() {
            let _ = pipe.read_to_end(&mut buffer);
        }
        buffer
    });
    let err_reader = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        if let Some(pipe) = stderr.as_mut() {
            let _ = pipe.read_to_end(&mut buffer);
        }
        buffer
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => break None,
        }
    };
    let out = out_reader.join().unwrap_or_default();
    let err = err_reader.join().unwrap_or_default();
    match status {
        None => (
            String::new(),
            format!("timeout after {:.1}s", timeout.as_secs_f64()),
            124,
        ),
        Some(status) => (
            String::from_utf8_lossy(&out).trim().to_string(),
            String::from_utf8_lossy(&err).trim().to_string(),
            status.code().unwrap_or(1),
        ),
    }
}

fn read_file(path: &str) -> String {
    std::fs::read(path)
        .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_string())
        .unwrap_or_default()
}

fn lines(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(str::to_string)
        .collect()
}

fn strip_quotes(value: &str) -> String {
    value.trim().trim_matches('"').to_string()
}

// ── collectors ───────────────────────────────────────────────────────────────

fn collect_uname(report: &mut HwinfoReport) {
    let (stdout, _, code) = run(&["uname", "-a"], CMD_TIMEOUT);
    if code == 0 {
        report.uname = stdout;
    }
}

/// `PRETTY_NAME` (+ `VERSION_ID`) from an os-release file, else its first 200 chars.
pub fn parse_os_release(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut pretty = String::new();
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("PRETTY_NAME=") {
            pretty = strip_quotes(value);
        } else if let Some(value) = line.strip_prefix("VERSION_ID=") {
            if !pretty.is_empty() {
                pretty.push(' ');
                pretty.push_str(&strip_quotes(value));
            }
        }
    }
    if pretty.is_empty() {
        text.chars().take(200).collect()
    } else {
        pretty
    }
}

fn collect_os_release(report: &mut HwinfoReport) {
    report.os_release = parse_os_release(&read_file("/etc/os-release"));
}

fn collect_hostname(report: &mut HwinfoReport) {
    let (stdout, _, code) = run(&["hostname"], CMD_TIMEOUT);
    if code == 0 {
        report.hostname = stdout;
    }
}

/// The first `model name` from cpuinfo, with the core count appended.
pub fn parse_cpuinfo(text: &str) -> String {
    let mut model = text
        .lines()
        .find(|line| line.starts_with("model name"))
        .and_then(|line| line.split_once(':'))
        .map(|(_, value)| value.trim().to_string())
        .unwrap_or_default();
    let cores = text.matches("processor\t:").count();
    if cores > 0 && !model.is_empty() {
        model = format!("{model} ({cores} cores)");
    }
    model
}

fn collect_cpu(report: &mut HwinfoReport) {
    report.cpu_model = parse_cpuinfo(&read_file("/proc/cpuinfo"));
}

fn collect_memory(report: &mut HwinfoReport) {
    for line in read_file("/proc/meminfo").lines() {
        if let Some(value) = line.strip_prefix("MemTotal:") {
            report.memory_total = value.trim().to_string();
        }
    }
}

fn collect_tty_devices(report: &mut HwinfoReport) {
    let mut devices = Vec::new();
    for pattern in ["/dev/ttyUSB*", "/dev/ttyACM*"] {
        let (stdout, _, code) = run(
            &["sh", "-c", &format!("ls -la {pattern} 2>/dev/null")],
            CMD_TIMEOUT,
        );
        if code == 0 && !stdout.trim().is_empty() {
            devices.extend(stdout.lines().map(|line| line.trim().to_string()));
        }
    }
    let (stdout, _, code) = run(
        &["sh", "-c", "ls -la /dev/serial/by-id/ 2>/dev/null"],
        CMD_TIMEOUT,
    );
    if code == 0 && !stdout.trim().is_empty() {
        devices.push("--- by-id ---".to_string());
        devices.extend(stdout.lines().map(|line| line.trim().to_string()));
    }
    report.tty_devices = devices;
}

static USB_KEYWORDS: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)serial|modem|quectel|sierra|telit|fibocom|simcom|u-blox|ftdi|cp210|ch341|pl2303|cdc.?acm").expect("regex")
});
static PCI_KEYWORDS: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)serial|uart|modem").expect("regex"));
static MODULE_KEYWORDS: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)usb_serial|cp210x|ch341|pl2303|option|qcserial|cdc_acm|ftdi_sio|usbserial")
        .expect("regex")
});

/// `lsusb` lines that look serial-related, else the first 30 lines.
pub fn filter_usb_serial(stdout: &str) -> Vec<String> {
    let all = lines(stdout);
    let matched: Vec<String> = all
        .iter()
        .filter(|line| USB_KEYWORDS.is_match(line))
        .cloned()
        .collect();
    if matched.is_empty() {
        all.into_iter().take(30).collect()
    } else {
        matched
    }
}

fn collect_usb_serial(report: &mut HwinfoReport) {
    let (stdout, _, code) = run(&["lsusb"], CMD_TIMEOUT);
    if code == 0 {
        report.usb_serial = filter_usb_serial(&stdout);
    }
}

fn collect_pci_serial(report: &mut HwinfoReport) {
    let (stdout, _, code) = run(&["lspci"], CMD_TIMEOUT);
    if code == 0 {
        report.pci_serial = lines(&stdout)
            .into_iter()
            .filter(|line| PCI_KEYWORDS.is_match(line))
            .collect();
    }
}

fn collect_kernel_modules(report: &mut HwinfoReport) {
    let (stdout, _, code) = run(&["lsmod"], CMD_TIMEOUT);
    if code == 0 {
        report.kernel_modules = lines(&stdout)
            .into_iter()
            .filter(|line| MODULE_KEYWORDS.is_match(line))
            .collect();
    }
}

fn collect_dmesg(report: &mut HwinfoReport) {
    let script = "dmesg 2>/dev/null | grep -iE 'tty|usb|serial|modem|cp210|ch341|pl2303|ftdi|qcserial|cdc.acm|option' | tail -50";
    let (stdout, _, code) = run(&["sh", "-c", script], CMD_TIMEOUT);
    if code == 0 && !stdout.trim().is_empty() {
        report.dmesg_serial = stdout;
    }
}

fn collect_disk(report: &mut HwinfoReport) {
    let (stdout, _, code) = run(&["df", "-h", "/"], CMD_TIMEOUT);
    if code == 0 {
        report.disk_usage = stdout;
    }
}

/// Best-effort: needs root, so failure is expected and only noted.
fn collect_dmidecode(report: &mut HwinfoReport) {
    let (stdout, stderr, code) = run(&["dmidecode", "-t", "system"], CMD_TIMEOUT);
    let lowered = stderr.to_lowercase();
    if code == 0 {
        report.dmidecode_system = stdout;
    } else if lowered.contains("permission denied") || lowered.contains("root") {
        report
            .errors
            .push("dmidecode requires root privileges — skipped".to_string());
    } else if !stderr.is_empty() {
        report.errors.push(format!(
            "dmidecode: {}",
            stderr.chars().take(120).collect::<String>()
        ));
    }
}

// ── public API ───────────────────────────────────────────────────────────────

/// Collect a fresh report (every collector, in the reference order).
pub fn collect_hwinfo() -> HwinfoReport {
    let mut report = HwinfoReport {
        collected_at: chrono::Local::now()
            .format("%Y-%m-%dT%H:%M:%S%z")
            .to_string(),
        ..HwinfoReport::default()
    };
    let collectors: [fn(&mut HwinfoReport); 12] = [
        collect_uname,
        collect_os_release,
        collect_hostname,
        collect_cpu,
        collect_memory,
        collect_tty_devices,
        collect_usb_serial,
        collect_pci_serial,
        collect_kernel_modules,
        collect_dmesg,
        collect_disk,
        collect_dmidecode,
    ];
    for collector in collectors {
        collector(&mut report);
    }
    report
}

static CACHE: Lazy<Mutex<Option<(Instant, HwinfoReport)>>> = Lazy::new(|| Mutex::new(None));

/// As [`collect_hwinfo`], reusing a report younger than `max_age` (the original
/// cached for 120 s in-process).
pub fn collect_hwinfo_cached(max_age: Duration) -> HwinfoReport {
    let mut guard = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((at, report)) = guard.as_ref() {
        if at.elapsed() < max_age {
            return report.clone();
        }
    }
    let report = collect_hwinfo();
    *guard = Some((Instant::now(), report.clone()));
    report
}

pub fn report_json(report: &HwinfoReport) -> Value {
    json!({
        "system": {
            "uname": report.uname,
            "os_release": report.os_release,
            "hostname": report.hostname,
        },
        "cpu": report.cpu_model,
        "memory": report.memory_total,
        "tty_devices": report.tty_devices,
        "usb_serial_devices": report.usb_serial,
        "pci_serial_devices": report.pci_serial,
        "kernel_modules": report.kernel_modules,
        "dmesg_serial": report.dmesg_serial,
        "disk_usage": report.disk_usage,
        "dmidecode_system": report.dmidecode_system,
        "collected_at": report.collected_at,
        "errors": report.errors,
    })
}

fn or_na(value: &str) -> &str {
    if value.is_empty() {
        "N/A"
    } else {
        value
    }
}

/// Format as `json` (2-space indent, like `json.dumps(..., indent=2)`), `markdown`
/// or (anything else) `text`.
pub fn format_hwinfo(report: &HwinfoReport, fmt: &str) -> String {
    match fmt {
        "json" => super::json_dumps_indent2(&report_json(report)),
        "markdown" => format_markdown(report),
        _ => format_text(report),
    }
}

pub fn format_markdown(report: &HwinfoReport) -> String {
    let mut out: Vec<String> = vec![
        "### Hardware / Environment".into(),
        String::new(),
        format!("- **System**: {}", or_na(&report.uname)),
        format!("- **OS**: {}", or_na(&report.os_release)),
        format!("- **Hostname**: {}", or_na(&report.hostname)),
        format!("- **CPU**: {}", or_na(&report.cpu_model)),
        format!("- **Memory**: {}", or_na(&report.memory_total)),
    ];
    let mut block = |title: &str, present: bool, body: Vec<String>| {
        if !present {
            return;
        }
        out.extend([String::new(), format!("#### {title}"), "```text".into()]);
        out.extend(body);
        out.push("```".into());
    };
    block(
        "TTY / Serial Devices",
        !report.tty_devices.is_empty(),
        report.tty_devices.clone(),
    );
    block(
        "USB Serial / Modem Devices",
        !report.usb_serial.is_empty(),
        report.usb_serial.clone(),
    );
    block(
        "PCI Serial / UART Devices",
        !report.pci_serial.is_empty(),
        report.pci_serial.clone(),
    );
    block(
        "Kernel Modules (serial-related)",
        !report.kernel_modules.is_empty(),
        report.kernel_modules.clone(),
    );
    block(
        "Recent Kernel Messages (serial/USB)",
        !report.dmesg_serial.is_empty(),
        vec![report.dmesg_serial.clone()],
    );
    block(
        "Disk Usage",
        !report.disk_usage.is_empty(),
        vec![report.disk_usage.clone()],
    );
    block(
        "DMI / System Info",
        !report.dmidecode_system.is_empty(),
        vec![report.dmidecode_system.clone()],
    );
    if !report.errors.is_empty() {
        out.extend([String::new(), "#### Collection Warnings".into()]);
        out.extend(report.errors.iter().map(|err| format!("- ⚠ {err}")));
    }
    out.join("\n")
}

pub fn format_text(report: &HwinfoReport) -> String {
    let rule = "══════════════════════════════════════════════════════";
    let mut out: Vec<String> = vec![
        rule.into(),
        "  Hardware / Environment Snapshot".into(),
        format!("  Collected: {}", or_na(&report.collected_at)),
        rule.into(),
        String::new(),
        format!("  System    : {}", or_na(&report.uname)),
        format!("  OS        : {}", or_na(&report.os_release)),
        format!("  Hostname  : {}", or_na(&report.hostname)),
        format!("  CPU       : {}", or_na(&report.cpu_model)),
        format!("  Memory    : {}", or_na(&report.memory_total)),
    ];
    for (title, items) in [
        ("TTY / Serial Devices", &report.tty_devices),
        ("USB Serial / Modem Devices", &report.usb_serial),
        ("PCI Serial / UART Devices", &report.pci_serial),
        ("Kernel Modules (serial)", &report.kernel_modules),
    ] {
        if !items.is_empty() {
            out.extend([String::new(), format!("  ── {title} ──")]);
            out.extend(items.iter().map(|item| format!("  {item}")));
        }
    }
    if !report.dmesg_serial.is_empty() {
        out.extend([
            String::new(),
            "  ── Recent dmesg (serial/USB) ──".into(),
            report.dmesg_serial.clone(),
        ]);
    }
    if !report.disk_usage.is_empty() {
        out.extend([
            String::new(),
            "  ── Disk Usage ──".into(),
            report.disk_usage.clone(),
        ]);
    }
    if !report.errors.is_empty() {
        out.extend([String::new(), "  ⚠ Warnings:".into()]);
        out.extend(report.errors.iter().map(|err| format!("    - {err}")));
    }
    out.join("\n")
}

/// Fresh snapshots are reused for this long, matching the original CLI's
/// in-process cache and keeping repeated AI prompts from respawning probes.
const HWINFO_CACHE_TTL: Duration = Duration::from_secs(120);

/// What `GET /api/hwinfo?format=...` served: parsed JSON for `json`, otherwise the
/// CLI's stdout text (markdown or the plain text report) including its newline.
pub fn hwinfo_payload(format: &str) -> HwinfoOutput {
    hwinfo_payload_for(&collect_hwinfo_cached(HWINFO_CACHE_TTL), format)
}

pub fn hwinfo_payload_for(report: &HwinfoReport, format: &str) -> HwinfoOutput {
    match format {
        "json" => HwinfoOutput::Json(report_json(report)),
        "markdown" => HwinfoOutput::Text(format!("{}\n", format_markdown(report))),
        _ => HwinfoOutput::Text(format!("{}\n", format_text(report))),
    }
}
