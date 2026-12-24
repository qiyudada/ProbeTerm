//! RDP: an in-process IronRDP client for embedded remote-desktop tabs, plus
//! the legacy command builder for launching mstsc / xfreerdp / remmina.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use ironrdp_client::config::{ConfigBuilder, Destination};
use ironrdp_client::output_channel::output_channel;
use ironrdp_client::rdp::{
    RdpClient, RdpInputEvent as IronRdpInputEvent, RdpInputSender, RdpOutputEvent,
};
use ironrdp_pdu::input::fast_path::{FastPathInputEvent, KeyboardFlags};
use ironrdp_pdu::input::mouse::PointerFlags;
use ironrdp_pdu::input::MousePdu;
use ironrdp_pdu::rdp::capability_sets::MajorPlatformType;
use probex_domain::{ProbeXError, Result};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use super::common::{body_number, body_truthy, optional_string, required_string};
use super::tools::{current_system, find_executable, require_tool};

/// Target of one RDP launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RdpTarget {
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    pub fullscreen: bool,
}

impl RdpTarget {
    /// Reads `{host, port?, username?, password?, fullscreen?}`.
    pub fn from_body(body: &Value) -> Result<Self> {
        let host = required_string(body, "host")?;
        let port = body_number(body, "port")
            .filter(|p| *p >= 1.0 && *p <= 65535.0)
            .map(|p| p as u16)
            .unwrap_or(3389);
        Ok(Self {
            host,
            port,
            username: optional_string(body, "username"),
            password: optional_string(body, "password"),
            fullscreen: body_truthy(body, "fullscreen"),
        })
    }
}

/// Which client family the binary is; the flags differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RdpClientKind {
    Mstsc,
    FreeRdp,
    Remmina,
}

impl RdpClientKind {
    pub fn detect(binary: &Path, system: &str) -> Self {
        let base = binary
            .file_stem()
            .map(|s| s.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if base.contains("remmina") {
            Self::Remmina
        } else if system == "windows" || base.contains("mstsc") {
            Self::Mstsc
        } else {
            Self::FreeRdp
        }
    }
}

/// `RdpEngine.build_command` as argv (never a shell string).
pub fn build_command(target: &RdpTarget, binary: &Path, system: &str) -> Vec<String> {
    let binary_text = binary.display().to_string();
    let server = format!("/v:{}:{}", target.host, target.port);
    match RdpClientKind::detect(binary, system) {
        RdpClientKind::Mstsc => {
            let mut argv = vec![binary_text, server];
            if target.fullscreen {
                argv.push("/f".into());
            }
            argv
        }
        RdpClientKind::FreeRdp => {
            let mut argv = vec![binary_text, server];
            if let Some(user) = &target.username {
                argv.push(format!("/u:{user}"));
            }
            if let Some(password) = &target.password {
                argv.push(format!("/p:{password}"));
            }
            argv.push("/cert:ignore".into());
            if target.fullscreen {
                argv.push("/f".into());
            }
            argv
        }
        RdpClientKind::Remmina => {
            let user = target
                .username
                .as_ref()
                .map(|u| format!("{u}@"))
                .unwrap_or_default();
            vec![
                binary_text,
                "-c".into(),
                format!("rdp://{user}{}:{}", target.host, target.port),
            ]
        }
    }
}

/// The manifest's `rdp.launch` program, falling back to other Linux clients.
pub fn resolve_client(workspace_dir: Option<&Path>) -> Result<PathBuf> {
    match require_tool("rdp.launch", workspace_dir) {
        Ok(path) => Ok(path),
        Err(err) => {
            if current_system() != "windows" {
                for name in ["xfreerdp3", "xfreerdp", "wlfreerdp", "remmina"] {
                    if let Some(path) = find_executable(name, &[]) {
                        return Ok(path);
                    }
                }
            }
            Err(err)
        }
    }
}

/// `_format_subprocess_command`: `list2cmdline` on Windows, space-join elsewhere.
pub fn format_command(argv: &[String], system: &str) -> String {
    if system != "windows" {
        return argv.join(" ");
    }
    argv.iter()
        .map(|arg| list2cmdline_arg(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

fn list2cmdline_arg(arg: &str) -> String {
    let needs_quote = arg.is_empty() || arg.contains(' ') || arg.contains('\t');
    let mut out = String::new();
    if needs_quote {
        out.push('"');
    }
    let mut backslashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(backslashes));
                backslashes = 0;
                out.push(c);
            }
        }
    }
    out.push_str(&"\\".repeat(if needs_quote {
        backslashes * 2
    } else {
        backslashes
    }));
    if needs_quote {
        out.push('"');
    }
    out
}

/// `/api/rdp/preview`: `{ clientCommand, host, port }`. The password is never
/// included in the preview, as before.
pub fn rdp_preview(body: &Value, workspace_dir: Option<&Path>) -> Result<Value> {
    let mut target = RdpTarget::from_body(body)?;
    target.password = None;
    let binary = resolve_client(workspace_dir)?;
    let system = current_system();
    let argv = build_command(&target, &binary, system);
    Ok(json!({
        "clientCommand": format_command(&argv, system),
        "host": target.host,
        "port": target.port,
    }))
}

fn spawn_client(argv: &[String]) -> Result<u32> {
    super::editor::spawn_detached(&argv[0], &argv[1..]).map_err(|err| {
        ProbeXError::app(format!(
            "No native RDP client could be launched: {}",
            err.message
        ))
    })
}

/// Launches the client detached and returns its PID.
pub fn launch(target: &RdpTarget, workspace_dir: Option<&Path>) -> Result<u32> {
    let binary = resolve_client(workspace_dir)?;
    let argv = build_command(target, &binary, current_system());
    spawn_client(&argv)
}

/// `/api/rdp/launch`: starts the native client and returns `{pid, host, port}`
/// plus the password-free command that was launched.
pub fn rdp_launch(body: &Value, workspace_dir: Option<&Path>) -> Result<Value> {
    let target = RdpTarget::from_body(body)?;
    let binary = resolve_client(workspace_dir)?;
    let system = current_system();
    let argv = build_command(&target, &binary, system);
    let pid = spawn_client(&argv)?;
    let preview_target = RdpTarget {
        password: None,
        ..target.clone()
    };
    let preview_argv = build_command(&preview_target, &binary, system);
    Ok(json!({
        "pid": pid,
        "clientCommand": format_command(&preview_argv, system),
        "host": target.host,
        "port": target.port,
    }))
}

const EMBEDDED_DEFAULT_WIDTH: u16 = 1280;
const EMBEDDED_DEFAULT_HEIGHT: u16 = 800;
const EMBEDDED_MIN_WIDTH: u16 = 640;
const EMBEDDED_MIN_HEIGHT: u16 = 480;
const EMBEDDED_MAX_WIDTH: u16 = 3840;
const EMBEDDED_MAX_HEIGHT: u16 = 2160;

/// Options for the in-process RDP session used by the desktop workbench.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RdpEmbeddedOptions {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub width: u16,
    pub height: u16,
}

impl RdpEmbeddedOptions {
    pub fn from_body(body: &Value) -> Result<Self> {
        let target = RdpTarget::from_body(body)?;
        let username = target
            .username
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| ProbeXError::bad_request("RDP username is required"))?;
        let width = body_number(body, "width")
            .map(|value| value.round() as u16)
            .unwrap_or(EMBEDDED_DEFAULT_WIDTH)
            .clamp(EMBEDDED_MIN_WIDTH, EMBEDDED_MAX_WIDTH);
        let height = body_number(body, "height")
            .map(|value| value.round() as u16)
            .unwrap_or(EMBEDDED_DEFAULT_HEIGHT)
            .clamp(EMBEDDED_MIN_HEIGHT, EMBEDDED_MAX_HEIGHT);
        Ok(Self {
            host: target.host,
            port: target.port,
            username,
            password: target.password.unwrap_or_default(),
            width,
            height,
        })
    }
}

/// One frame patch emitted by the embedded RDP client. Pixels are RGBA bytes
/// for the inclusive `x..x+patch_width`, `y..y+patch_height` region.
#[derive(Debug)]
pub enum RdpEvent {
    Connected,
    Frame {
        sequence: u64,
        width: u16,
        height: u16,
        x: u16,
        y: u16,
        patch_width: u16,
        patch_height: u16,
        rgba: Vec<u8>,
    },
    Failed(String),
    Closed(String),
}

enum RdpControl {
    Redraw,
}

/// Handle stored on a live RDP session. Dropping it does not close the
/// connection; `close` is called by the session teardown path.
#[derive(Clone)]
pub struct RdpClientHandle {
    input: RdpInputSender,
    control: mpsc::UnboundedSender<RdpControl>,
    done: Arc<(Mutex<bool>, Condvar)>,
}

impl RdpClientHandle {
    pub fn close(&self) {
        self.input.request_close();
    }

    /// Signals the client to stop and waits until its worker has dropped the
    /// session and closed the underlying socket. Returns whether shutdown was
    /// confirmed before `timeout`.
    pub fn close_and_wait(&self, timeout: Duration) -> bool {
        self.close();
        let (lock, ready) = &*self.done;
        let guard = lock.lock().unwrap_or_else(|error| error.into_inner());
        let (guard, _) = ready
            .wait_timeout_while(guard, timeout, |closed| !*closed)
            .unwrap_or_else(|error| error.into_inner());
        *guard
    }

    pub fn redraw(&self) -> Result<()> {
        self.control
            .send(RdpControl::Redraw)
            .map_err(|_| ProbeXError::app("RDP session is no longer running"))
    }

    pub fn send_input(&self, body: &Value) -> Result<()> {
        let kind = required_string(body, "type")?;
        match kind.as_str() {
            "key" => self.send_key(body),
            "mouse" => self.send_mouse(body),
            "resize" => self.send_resize(body),
            other => Err(ProbeXError::bad_request(format!(
                "Unknown RDP input type: {other}"
            ))),
        }
    }

    fn send_fast_path(&self, event: FastPathInputEvent) -> Result<()> {
        self.input
            .try_send(IronRdpInputEvent::FastPath(vec![event].into()))
            .map_err(|err| ProbeXError::app(format!("RDP input queue is unavailable: {err}")))
    }

    fn send_key(&self, body: &Value) -> Result<()> {
        let key = parse_key_input(body)?;
        let mut flags = KeyboardFlags::empty();
        if key.extended {
            flags |= KeyboardFlags::EXTENDED;
        }
        if key.released {
            flags |= KeyboardFlags::RELEASE;
        }
        self.send_fast_path(FastPathInputEvent::KeyboardEvent(flags, key.scancode))
    }

    fn send_mouse(&self, body: &Value) -> Result<()> {
        let mouse = parse_mouse_input(body)?;
        self.send_fast_path(FastPathInputEvent::MouseEvent(MousePdu {
            flags: mouse.flags,
            number_of_wheel_rotation_units: mouse.wheel,
            x_position: mouse.x,
            y_position: mouse.y,
        }))
    }

    fn send_resize(&self, body: &Value) -> Result<()> {
        let width = body_number(body, "width")
            .map(|value| value.round() as u16)
            .filter(|value| *value >= EMBEDDED_MIN_WIDTH)
            .ok_or_else(|| ProbeXError::bad_request("RDP resize width is invalid"))?;
        let height = body_number(body, "height")
            .map(|value| value.round() as u16)
            .filter(|value| *value >= EMBEDDED_MIN_HEIGHT)
            .ok_or_else(|| ProbeXError::bad_request("RDP resize height is invalid"))?;
        self.input
            .try_send(IronRdpInputEvent::Resize {
                width: width.min(EMBEDDED_MAX_WIDTH),
                height: height.min(EMBEDDED_MAX_HEIGHT),
                scale_factor: 100,
                physical_size: None,
            })
            .map_err(|err| ProbeXError::app(format!("RDP input queue is unavailable: {err}")))
    }
}

/// A live embedded RDP client and its translated event stream.
pub struct RdpConnection {
    pub handle: Arc<RdpClientHandle>,
    pub events: mpsc::Receiver<RdpEvent>,
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedKey {
    scancode: u8,
    extended: bool,
    released: bool,
}

fn parse_key_input(body: &Value) -> Result<ParsedKey> {
    let scancode = body
        .get("scancode")
        .and_then(Value::as_u64)
        .filter(|value| *value <= 0xFF)
        .ok_or_else(|| ProbeXError::bad_request("RDP scancode must be between 0 and 255"))?
        as u8;
    Ok(ParsedKey {
        scancode,
        extended: body_truthy(body, "extended"),
        released: !body_truthy(body, "down"),
    })
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedMouse {
    flags: PointerFlags,
    wheel: i16,
    x: u16,
    y: u16,
}

fn button_flag(button: u64) -> Option<PointerFlags> {
    match button {
        0 => Some(PointerFlags::LEFT_BUTTON),
        1 => Some(PointerFlags::MIDDLE_BUTTON_OR_WHEEL),
        2 => Some(PointerFlags::RIGHT_BUTTON),
        _ => None,
    }
}

fn parse_mouse_input(body: &Value) -> Result<ParsedMouse> {
    let action = required_string(body, "action")?;
    let x = body_number(body, "x")
        .map(|value| value.round())
        .filter(|value| (0.0..=65535.0).contains(value))
        .ok_or_else(|| ProbeXError::bad_request("RDP mouse x is invalid"))? as u16;
    let y = body_number(body, "y")
        .map(|value| value.round())
        .filter(|value| (0.0..=65535.0).contains(value))
        .ok_or_else(|| ProbeXError::bad_request("RDP mouse y is invalid"))? as u16;
    let mut wheel = 0i16;
    let flags = match action.as_str() {
        // MS-RDPBCGR keeps PTRFLAGS_MOVE for motion and button events separate.
        // Including MOVE on a click makes servers ignore the button transition.
        "move" => PointerFlags::MOVE,
        "down" => {
            let button = body
                .get("button")
                .and_then(Value::as_u64)
                .ok_or_else(|| ProbeXError::bad_request("RDP mouse down requires a button"))?;
            PointerFlags::DOWN
                | button_flag(button)
                    .ok_or_else(|| ProbeXError::bad_request("RDP mouse button is invalid"))?
        }
        "up" => {
            let button = body
                .get("button")
                .and_then(Value::as_u64)
                .ok_or_else(|| ProbeXError::bad_request("RDP mouse up requires a button"))?;
            button_flag(button)
                .ok_or_else(|| ProbeXError::bad_request("RDP mouse button is invalid"))?
        }
        "wheel" => {
            wheel = body_number(body, "wheel")
                .unwrap_or(0.0)
                .round()
                .clamp(-256.0, 255.0) as i16;
            PointerFlags::VERTICAL_WHEEL
        }
        other => {
            return Err(ProbeXError::bad_request(format!(
                "Unknown RDP mouse action: {other}"
            )))
        }
    };
    Ok(ParsedMouse { flags, wheel, x, y })
}

fn embedded_config(options: &RdpEmbeddedOptions) -> Result<ironrdp_client::config::Config> {
    ConfigBuilder::new()
        .with_destination(Destination::from_parts(options.host.clone(), options.port))
        .with_username(options.username.clone())
        .with_password(options.password.clone())
        .with_client_build(0x000A_0000)
        .with_client_dir(r"C:\Windows\System32")
        .with_client_name("ProbeTerm")
        .with_platform(MajorPlatformType::WINDOWS)
        .with_desktop_width(options.width)
        .with_desktop_height(options.height)
        .with_desktop_scale_factor(100)
        .with_connection_timeout(Duration::from_secs(20))
        .build()
        .map_err(|err| ProbeXError::app(format!("Invalid RDP client configuration: {err}")))
}

struct Framebuffer {
    width: u16,
    height: u16,
    rgba: Vec<u8>,
}

impl Framebuffer {
    fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            rgba: Vec::new(),
        }
    }

    fn valid(&self) -> bool {
        self.width > 0
            && self.height > 0
            && self.rgba.len() == usize::from(self.width) * usize::from(self.height) * 4
    }

    #[allow(clippy::too_many_arguments)]
    fn apply(
        &mut self,
        width: u16,
        height: u16,
        x: u16,
        y: u16,
        patch_width: u16,
        patch_height: u16,
        rgb: &[u32],
    ) -> Option<Vec<u8>> {
        let expected = usize::from(patch_width).checked_mul(usize::from(patch_height))?;
        if width == 0
            || height == 0
            || patch_width == 0
            || patch_height == 0
            || x.checked_add(patch_width)? > width
            || y.checked_add(patch_height)? > height
            || rgb.len() != expected
        {
            return None;
        }
        let full_len = usize::from(width)
            .checked_mul(usize::from(height))?
            .checked_mul(4)?;
        if self.width != width || self.height != height || self.rgba.len() != full_len {
            self.width = width;
            self.height = height;
            self.rgba = vec![0; full_len];
        }
        let mut patch = Vec::with_capacity(expected * 4);
        for row in 0..usize::from(patch_height) {
            for col in 0..usize::from(patch_width) {
                let rgb = rgb[row * usize::from(patch_width) + col];
                let rgba = [
                    ((rgb >> 16) & 0xFF) as u8,
                    ((rgb >> 8) & 0xFF) as u8,
                    (rgb & 0xFF) as u8,
                    0xFF,
                ];
                patch.extend_from_slice(&rgba);
                let dx = usize::from(x) + col;
                let dy = usize::from(y) + row;
                let offset = (dy * usize::from(width) + dx) * 4;
                self.rgba[offset..offset + 4].copy_from_slice(&rgba);
            }
        }
        Some(patch)
    }

    fn full_rgba(&self) -> Option<Vec<u8>> {
        self.valid().then(|| self.rgba.clone())
    }
}

/// Start an in-process RDP connection. The returned event channel carries
/// connection state plus tightly packed dirty regions for the canvas view.
pub fn start_embedded(options: RdpEmbeddedOptions) -> Result<RdpConnection> {
    let config = embedded_config(&options)?;
    let (output_tx, output_rx) = output_channel(64);
    let client = RdpClient::new(config, output_tx).with_desktop_updates();
    let input = client.input_sender();
    let task_input = input.clone();
    let (control_tx, mut control_rx) = mpsc::unbounded_channel();
    let (event_tx, event_rx) = mpsc::channel(64);
    let done = Arc::new((Mutex::new(false), Condvar::new()));
    let task_done = done.clone();
    let handle = Arc::new(RdpClientHandle {
        input,
        control: control_tx,
        done,
    });
    std::thread::Builder::new()
        .name("probex-rdp".into())
        .spawn(move || {
            match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => {
                    let local = tokio::task::LocalSet::new();
                    runtime.block_on(local.run_until(async move {
                        let client_task = tokio::task::spawn_local(client.run());
                        let mut output_rx = output_rx;
                        let mut frame = Framebuffer::new();
                        let mut sequence = 0u64;
                        loop {
                            tokio::select! {
                event = output_rx.recv() => {
                    let Some(event) = event else { break; };
                    match event {
                        RdpOutputEvent::Connected => {
                            if event_tx.send(RdpEvent::Connected).await.is_err() {
                                break;
                            }
                        }
                        RdpOutputEvent::Image { buffer, width, height } => {
                            if let Some(rgba) = frame.apply(
                                width.get(),
                                height.get(),
                                0,
                                0,
                                width.get(),
                                height.get(),
                                &buffer,
                            ) {
                                sequence += 1;
                                if event_tx.send(RdpEvent::Frame {
                                    sequence,
                                    width: width.get(),
                                    height: height.get(),
                                    x: 0,
                                    y: 0,
                                    patch_width: width.get(),
                                    patch_height: height.get(),
                                    rgba,
                                }).await.is_err() {
                                    break;
                                }
                            }
                        }
                        RdpOutputEvent::DesktopUpdate(update) => {
                            let (buffer, width, height, region) = update.into_parts();
                            let patch_width = region.right.saturating_sub(region.left).saturating_add(1);
                            let patch_height = region.bottom.saturating_sub(region.top).saturating_add(1);
                            if let Some(rgba) = frame.apply(
                                width.get(),
                                height.get(),
                                region.left,
                                region.top,
                                patch_width,
                                patch_height,
                                &buffer,
                            ) {
                                sequence += 1;
                                if event_tx.send(RdpEvent::Frame {
                                    sequence,
                                    width: width.get(),
                                    height: height.get(),
                                    x: region.left,
                                    y: region.top,
                                    patch_width,
                                    patch_height,
                                    rgba,
                                }).await.is_err() {
                                    break;
                                }
                            }
                        }
                        RdpOutputEvent::ConnectionFailure(error) => {
                            let _ = event_tx.send(RdpEvent::Failed(format!("{error}"))).await;
                            break;
                        }
                        RdpOutputEvent::Terminated(Ok(reason)) => {
                            let _ = event_tx
                                .send(RdpEvent::Closed(format!("{reason}")))
                                .await;
                            break;
                        }
                        RdpOutputEvent::Terminated(Err(error)) => {
                            let _ = event_tx.send(RdpEvent::Failed(format!("{error}"))).await;
                            break;
                        }
                        _ => {}
                    }
                }
                control = control_rx.recv() => {
                    match control {
                        Some(RdpControl::Redraw) => {
                            if let Some(rgba) = frame.full_rgba() {
                                sequence += 1;
                                if event_tx.send(RdpEvent::Frame {
                                    sequence,
                                    width: frame.width,
                                    height: frame.height,
                                    x: 0,
                                    y: 0,
                                    patch_width: frame.width,
                                    patch_height: frame.height,
                                    rgba,
                                }).await.is_err() {
                                    break;
                                }
                            }
                        }
                        None => break,
                    }
                }
            }
                }
                task_input.request_close();
                let _ = client_task.await;
                    }));
                }
                Err(err) => tracing::error!("RDP worker runtime failed: {err}"),
            }
            let (lock, ready) = &*task_done;
            let mut finished = lock.lock().unwrap_or_else(|error| error.into_inner());
            *finished = true;
            ready.notify_all();
        })
        .map_err(|err| ProbeXError::app(format!("Could not start RDP worker: {err}")))?;
    Ok(RdpConnection {
        handle,
        events: event_rx,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> RdpTarget {
        RdpTarget {
            host: "10.0.0.5".into(),
            port: 3390,
            username: Some("admin".into()),
            password: Some("pw".into()),
            fullscreen: true,
        }
    }

    #[test]
    fn windows_command_uses_mstsc_flags_only() {
        let argv = build_command(&target(), Path::new("mstsc"), "windows");
        assert_eq!(argv, ["mstsc", "/v:10.0.0.5:3390", "/f"]);
    }

    #[test]
    fn freerdp_command_carries_credentials() {
        let argv = build_command(&target(), Path::new("/usr/bin/xfreerdp"), "linux");
        assert_eq!(
            argv,
            [
                "/usr/bin/xfreerdp",
                "/v:10.0.0.5:3390",
                "/u:admin",
                "/p:pw",
                "/cert:ignore",
                "/f"
            ]
        );
        let remmina = build_command(&target(), Path::new("/usr/bin/remmina"), "linux");
        assert_eq!(
            remmina,
            ["/usr/bin/remmina", "-c", "rdp://admin@10.0.0.5:3390"]
        );
    }

    #[test]
    fn format_command_quotes_on_windows() {
        let argv = vec!["C:\\Program Files\\x.exe".to_string(), "/v:h:1".to_string()];
        assert_eq!(
            format_command(&argv, "windows"),
            "\"C:\\Program Files\\x.exe\" /v:h:1"
        );
        assert_eq!(
            format_command(&argv, "linux"),
            "C:\\Program Files\\x.exe /v:h:1"
        );
    }

    #[test]
    fn target_from_body_defaults_port() {
        let t = RdpTarget::from_body(&json!({"host": "h"})).unwrap();
        assert_eq!(t.port, 3389);
        assert!(!t.fullscreen);
        assert!(RdpTarget::from_body(&json!({})).is_err());
    }

    #[test]
    fn embedded_options_require_a_username_and_bound_the_desktop() {
        let options = RdpEmbeddedOptions::from_body(&json!({
            "host": "10.0.0.8",
            "username": "admin",
            "password": "secret",
            "width": 20,
            "height": 9000
        }))
        .unwrap();
        assert_eq!(options.port, 3389);
        assert_eq!(options.width, EMBEDDED_MIN_WIDTH);
        assert_eq!(options.height, EMBEDDED_MAX_HEIGHT);
        assert!(RdpEmbeddedOptions::from_body(&json!({"host": "h"})).is_err());
    }

    #[test]
    fn key_and_mouse_input_map_to_rdp_fast_path_fields() {
        let key = parse_key_input(&json!({
            "type": "key",
            "scancode": 0x1D,
            "extended": true,
            "down": false
        }))
        .unwrap();
        assert_eq!(
            key,
            ParsedKey {
                scancode: 0x1D,
                extended: true,
                released: true,
            }
        );
        let down = parse_mouse_input(&json!({
            "type": "mouse",
            "action": "down",
            "x": 100,
            "y": 50,
            "buttons": 2,
            "button": 2
        }))
        .unwrap();
        assert_eq!(down.x, 100);
        assert_eq!(down.y, 50);
        assert_eq!(down.wheel, 0);
        assert_eq!(down.flags, PointerFlags::RIGHT_BUTTON | PointerFlags::DOWN);

        let up = parse_mouse_input(&json!({
            "type": "mouse",
            "action": "up",
            "x": 100,
            "y": 50,
            "buttons": 0,
            "button": 0
        }))
        .unwrap();
        assert_eq!(up.flags, PointerFlags::LEFT_BUTTON);

        let moved = parse_mouse_input(&json!({
            "type": "mouse",
            "action": "move",
            "x": 101,
            "y": 51,
            "buttons": 1
        }))
        .unwrap();
        assert_eq!(moved.flags, PointerFlags::MOVE);

        let wheel = parse_mouse_input(&json!({
            "type": "mouse",
            "action": "wheel",
            "x": 1,
            "y": 2,
            "wheel": -120
        }))
        .unwrap();
        assert_eq!(wheel.wheel, -120);
        assert_eq!(wheel.flags, PointerFlags::VERTICAL_WHEEL);
    }

    #[test]
    fn framebuffer_tracks_dirty_region_and_returns_a_full_snapshot() {
        let mut frame = Framebuffer::new();
        let patch = frame.apply(2, 2, 1, 1, 1, 1, &[0x0012_3456]).unwrap();
        assert_eq!(patch, [0x12, 0x34, 0x56, 0xFF]);
        assert_eq!(
            frame.full_rgba().unwrap(),
            [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x12, 0x34, 0x56, 0xFF]
        );
        assert!(frame.apply(2, 2, 2, 0, 1, 1, &[0]).is_none());
    }

    #[tokio::test]
    async fn embedded_connect_reports_a_refused_server() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let mut connection = start_embedded(RdpEmbeddedOptions {
            host: "127.0.0.1".into(),
            port,
            username: "admin".into(),
            password: "secret".into(),
            width: 640,
            height: 480,
        })
        .unwrap();
        let error = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(event) = connection.events.recv().await {
                if let RdpEvent::Failed(message) = event {
                    return message;
                }
            }
            panic!("RDP event stream closed without reporting the failed connection");
        })
        .await
        .expect("connection failure was not reported in time");
        assert!(!error.trim().is_empty());
        assert!(
            connection.handle.close_and_wait(Duration::from_secs(1)),
            "a failed client must still confirm worker shutdown"
        );
    }

    #[tokio::test]
    async fn embedded_close_cancels_the_connection_and_closes_the_socket() {
        use tokio::io::AsyncReadExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (accepted_tx, accepted_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = accepted_tx.send(());
            let mut buffer = [0u8; 512];
            loop {
                match tokio::time::timeout(Duration::from_secs(3), socket.read(&mut buffer)).await {
                    Ok(Ok(0)) | Ok(Err(_)) => break true,
                    Ok(Ok(_)) => continue,
                    Err(_) => break false,
                }
            }
        });

        let connection = start_embedded(RdpEmbeddedOptions {
            host: "127.0.0.1".into(),
            port,
            username: "admin".into(),
            password: "secret".into(),
            width: 640,
            height: 480,
        })
        .unwrap();
        tokio::time::timeout(Duration::from_secs(3), accepted_rx)
            .await
            .expect("RDP client did not open the TCP connection")
            .unwrap();

        let handle = connection.handle.clone();
        let closed =
            tokio::task::spawn_blocking(move || handle.close_and_wait(Duration::from_secs(3)))
                .await
                .unwrap();
        assert!(closed, "RDP worker must confirm shutdown");
        let socket_closed = tokio::time::timeout(Duration::from_secs(3), server)
            .await
            .expect("server did not observe socket close")
            .unwrap();
        assert!(
            socket_closed,
            "closing the RDP session must close the TCP socket"
        );
    }
}
