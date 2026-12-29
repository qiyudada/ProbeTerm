//! Desktop-only capabilities the page cannot do itself: native dialogs,
//! clipboard file lists, native drag-out, window control. Each is a narrow,
//! named command — there is no generic file or shell access from the page.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{json, Value};
use tauri::{AppHandle, State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;

use crate::Core;

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DialogFilter {
    pub name: Option<String>,
    pub extensions: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DialogOptions {
    pub title: Option<String>,
    pub default_path: Option<String>,
    pub properties: Option<Vec<String>>,
    pub filters: Option<Vec<DialogFilter>>,
}

fn apply_common<R: tauri::Runtime>(
    mut builder: tauri_plugin_dialog::FileDialogBuilder<R>,
    options: &DialogOptions,
    default_title: &str,
) -> tauri_plugin_dialog::FileDialogBuilder<R> {
    builder = builder.set_title(
        options
            .title
            .clone()
            .unwrap_or_else(|| default_title.to_string()),
    );
    if let Some(default) = options.default_path.as_deref().filter(|p| !p.is_empty()) {
        let path = std::path::Path::new(default);
        if path.is_dir() {
            builder = builder.set_directory(path);
        } else {
            if let Some(parent) = path.parent().filter(|p| p.is_dir()) {
                builder = builder.set_directory(parent);
            }
            if let Some(name) = path.file_name() {
                builder = builder.set_file_name(name.to_string_lossy());
            }
        }
    }
    for filter in options.filters.iter().flatten() {
        let exts: Vec<String> = filter.extensions.clone().unwrap_or_default();
        if exts.iter().any(|e| e == "*") {
            continue;
        }
        let refs: Vec<&str> = exts.iter().map(String::as_str).collect();
        builder = builder.add_filter(filter.name.clone().unwrap_or_default(), &refs);
    }
    builder
}

/// Electron's `showOpenDialog` result shape: `{ canceled, filePaths }`.
#[tauri::command]
pub async fn desktop_show_open_dialog(window: WebviewWindow, options: DialogOptions) -> Value {
    let properties = options
        .properties
        .clone()
        .unwrap_or_else(|| vec!["openFile".into()]);
    let directory = properties.iter().any(|p| p == "openDirectory");
    let multiple = properties.iter().any(|p| p == "multiSelections");
    let builder = apply_common(
        window.dialog().file().set_parent(&window),
        &options,
        "Open File",
    );
    let (tx, rx) = tokio::sync::oneshot::channel();
    match (directory, multiple) {
        (true, true) => builder.pick_folders(move |r| {
            let _ = tx.send(r.unwrap_or_default());
        }),
        (true, false) => builder.pick_folder(move |r| {
            let _ = tx.send(r.into_iter().collect());
        }),
        (false, true) => builder.pick_files(move |r| {
            let _ = tx.send(r.unwrap_or_default());
        }),
        (false, false) => builder.pick_file(move |r| {
            let _ = tx.send(r.into_iter().collect());
        }),
    }
    let picked = rx.await.unwrap_or_default();
    let paths: Vec<String> = picked
        .into_iter()
        .filter_map(|p| p.into_path().ok())
        .map(|p| p.display().to_string())
        .collect();
    json!({ "canceled": paths.is_empty(), "filePaths": paths })
}

/// Electron's `showSaveDialog` result shape: `{ canceled, filePath }`.
#[tauri::command]
pub async fn desktop_show_save_dialog(window: WebviewWindow, mut options: DialogOptions) -> Value {
    if options.default_path.as_deref().unwrap_or("").is_empty() {
        options.default_path = Some("export.log".into());
    }
    let builder = apply_common(
        window.dialog().file().set_parent(&window),
        &options,
        "Save File",
    );
    let (tx, rx) = tokio::sync::oneshot::channel();
    builder.save_file(move |r| {
        let _ = tx.send(r);
    });
    match rx.await.ok().flatten().and_then(|p| p.into_path().ok()) {
        Some(path) => json!({ "canceled": false, "filePath": path.display().to_string() }),
        None => json!({ "canceled": true, "filePath": "" }),
    }
}

fn uri_to_path(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("file://") {
        let decoded = percent_encoding::percent_decode_str(rest)
            .decode_utf8_lossy()
            .into_owned();
        // file:///C:/x on Windows.
        if cfg!(windows) {
            return Some(decoded.trim_start_matches('/').replace('/', "\\"));
        }
        return Some(decoded);
    }
    Some(trimmed.to_string())
}

/// Files copied in the OS file manager, as paths. Copied *text* yields none.
#[tauri::command]
pub fn desktop_read_clipboard_files() -> Vec<String> {
    use clipboard_rs::Clipboard;
    let Ok(ctx) = clipboard_rs::ClipboardContext::new() else {
        return Vec::new();
    };
    ctx.get_files()
        .unwrap_or_default()
        .iter()
        .filter_map(|v| uri_to_path(v))
        .collect()
}

#[tauri::command]
pub fn desktop_read_clipboard_text() -> String {
    use clipboard_rs::Clipboard;
    clipboard_rs::ClipboardContext::new()
        .and_then(|ctx| ctx.get_text())
        .unwrap_or_default()
}

/// Existence/kind of local paths, for overwrite prompts and dropped folders.
#[tauri::command]
pub fn desktop_stat_paths(paths: Vec<String>) -> Vec<Value> {
    paths
        .into_iter()
        .map(|path| match std::fs::metadata(&path) {
            Ok(meta) => json!({ "path": path, "exists": true, "isDir": meta.is_dir() }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                json!({ "path": path, "exists": false, "isDir": false })
            }
            Err(error) => {
                json!({ "path": path, "exists": false, "isDir": false, "error": error.to_string() })
            }
        })
        .collect()
}

/// Whether a string is shaped like a Windows PnP device instance ID.
///
/// The id is passed as one process argument, never through a shell, but keeping
/// this narrow avoids handing `rundll32` empty or synthetic tree ids when a
/// caller asks for properties on a host/port row that has no PnP record.
fn valid_device_instance_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 2048
        && value.contains('\\')
        && !value.chars().any(|ch| ch.is_control() || ch == '"')
}

/// Open the Windows Device Manager property sheet for one PnP device.
///
/// Device Manager exports the supported `DeviceProperties_RunDLL` entry point
/// from `devmgr.dll`; `rundll32` invokes it with the instance id already carried
/// by each Windows USB-tree node. This is deliberately a named command: the page
/// gets no general shell access.
#[tauri::command]
pub fn desktop_open_device_properties(device_id: String) -> Result<(), String> {
    if !valid_device_instance_id(&device_id) {
        return Err("A Windows PnP device instance ID is required.".into());
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::path::PathBuf;

        let windows_dir = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let rundll32 = windows_dir.join("System32").join("rundll32.exe");
        let mut command = std::process::Command::new(rundll32);
        command
            .arg("devmgr.dll,DeviceProperties_RunDLL")
            .arg("/DeviceID")
            // Device Manager requires an instance ID containing `&` to be
            // quoted. `raw_arg` preserves those quotes instead of letting the
            // standard argument encoder interpret them.
            .raw_arg(format!("\"{device_id}\""));
        command
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("Could not open Windows device properties: {error}"))
    }

    #[cfg(not(windows))]
    {
        let _ = device_id;
        Err("Windows device properties are only available on Windows.".into())
    }
}

/// Hand staged local copies to the window manager as a native drag.
#[tauri::command]
pub async fn desktop_start_drag(
    app: AppHandle,
    window: WebviewWindow,
    files: Vec<String>,
) -> Value {
    let files: Vec<std::path::PathBuf> = files
        .into_iter()
        .map(std::path::PathBuf::from)
        .filter(|p| p.exists())
        .filter_map(|p| std::fs::canonicalize(p).ok())
        .collect();
    if files.is_empty() {
        return json!({ "ok": false, "error": "No staged file to drag." });
    }
    let icon = include_bytes!("../icons/64x64.png").to_vec();
    let listed: Vec<String> = files.iter().map(|p| p.display().to_string()).collect();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let win = window.clone();
    let _ = app.run_on_main_thread(move || {
        let item = drag::DragItem::Files(files);
        let image = drag::Image::Raw(icon);
        #[cfg(target_os = "linux")]
        let result = match win.gtk_window() {
            Ok(gtk) => drag::start_drag(&gtk, item, image, |_, _| {}, drag::Options::default()),
            Err(err) => {
                let _ = tx.send(Err(err.to_string()));
                return;
            }
        };
        #[cfg(not(target_os = "linux"))]
        let result = drag::start_drag(&win, item, image, |_, _| {}, drag::Options::default());
        let _ = tx.send(result.map_err(|e| e.to_string()));
    });
    match rx.await {
        Ok(Ok(())) => json!({ "ok": true, "files": listed }),
        Ok(Err(err)) => json!({ "ok": false, "error": err }),
        Err(_) => json!({ "ok": false, "error": "Drag could not start." }),
    }
}

/// Stage the bytes of a file dropped onto the page (the webview does not
/// reveal its OS path) and return the local copy's path.
///
/// A dropped folder is rebuilt entry by entry: every call of one drop names
/// the same `x-probex-stage-root` and its own `x-probex-relative-path`, and
/// `x-probex-stage-kind: dir` creates a (possibly empty) directory.
#[tauri::command]
pub fn desktop_stage_file(
    core: State<'_, Arc<Core>>,
    request: tauri::ipc::Request<'_>,
) -> Result<String, String> {
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else {
        return Err("expected raw file bytes".into());
    };
    let header = |name: &str| {
        request
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(|v| {
                percent_encoding::percent_decode_str(v)
                    .decode_utf8_lossy()
                    .into_owned()
            })
    };
    if let Some(root) = header("x-probex-stage-root") {
        let relative = header("x-probex-relative-path").unwrap_or_default();
        let is_dir = header("x-probex-stage-kind").as_deref() == Some("dir");
        let path = staged_tree_path(&core.staging_dir, &root, &relative)?;
        if is_dir {
            std::fs::create_dir_all(&path).map_err(|e| e.to_string())?;
        } else {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
        }
        return Ok(path.display().to_string());
    }
    let name = header("x-probex-file-name").unwrap_or_else(|| "dropped-file".into());
    let safe: String = std::path::Path::new(&name)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "dropped-file".into());
    let dir = core.staging_dir.join(format!("{}", chrono_like_stamp()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(safe);
    std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
    Ok(path.display().to_string())
}

/// Where one entry of a dropped folder tree is staged. The page names the
/// paths, so anything that could climb out of the staging root is refused.
fn staged_tree_path(
    staging_dir: &std::path::Path,
    root: &str,
    relative: &str,
) -> Result<std::path::PathBuf, String> {
    if root.is_empty()
        || root.len() > 64
        || !root
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("invalid stage root".into());
    }
    let mut path = staging_dir.join(format!("drop-{root}"));
    let mut parts = 0;
    for part in relative.split(['/', '\\']) {
        match part {
            "" | "." => continue,
            ".." => return Err("invalid relative path".into()),
            _ if part.contains(':') || part.contains('\0') => {
                return Err("invalid relative path".into())
            }
            _ => {
                path.push(part);
                parts += 1;
            }
        }
    }
    if parts == 0 {
        return Err("relative path is required".into());
    }
    Ok(path)
}

fn chrono_like_stamp() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

#[tauri::command]
pub fn desktop_window(window: WebviewWindow, app: AppHandle, op: String) -> Result<Value, String> {
    let e = |err: tauri::Error| err.to_string();
    match op.as_str() {
        "minimize" => window.minimize().map_err(e)?,
        "toggleMaximize" => {
            // The new state is reported asynchronously through `window:state`.
            if window.is_maximized().map_err(e)? {
                window.unmaximize().map_err(e)?
            } else {
                window.maximize().map_err(e)?
            }
        }
        "close" => {
            crate::arm_exit_watchdog();
            if let Err(error) = window.close() {
                tracing::warn!("window close request failed: {error}");
                app.exit(0);
            }
        }
        "isMaximized" => return Ok(json!(window.is_maximized().unwrap_or(false))),
        "toggleFullScreen" => {
            let full = window.is_fullscreen().unwrap_or(false);
            window.set_fullscreen(!full).map_err(e)?
        }
        "toggleDevTools" => {
            if window.is_devtools_open() {
                window.close_devtools();
            } else {
                window.open_devtools();
            }
        }
        "startDragging" => window.start_dragging().map_err(e)?,
        other => return Err(format!("unknown window op: {other}")),
    }
    Ok(Value::Null)
}

#[tauri::command]
pub fn desktop_quit(app: AppHandle) {
    crate::arm_exit_watchdog();
    app.exit(0);
}

#[cfg(test)]
mod tests {
    use super::{desktop_stat_paths, staged_tree_path, valid_device_instance_id};

    #[test]
    fn device_properties_require_a_pnp_instance_id() {
        assert!(valid_device_instance_id(
            r"USB\VID_2C7C&PID_6005&MI_02\6&1b2c3d4&0&0002"
        ));
        assert!(!valid_device_instance_id(""));
        assert!(!valid_device_instance_id("host:usb1"));
        assert!(!valid_device_instance_id("USB\\VID_2C7C\0PID_6005"));
        assert!(!valid_device_instance_id("USB\\VID_2C7C&PID_6005\\bad\nid"));
    }

    #[test]
    fn desktop_stat_paths_reports_invalid_paths_as_errors() {
        let stats = desktop_stat_paths(vec!["\0".into()]);
        assert!(stats[0]["error"].as_str().is_some());
    }

    #[test]
    fn staged_tree_path_keeps_dropped_folders_inside_the_staging_root() {
        let root = std::path::Path::new("/stage");
        let path = staged_tree_path(root, "abc", "logs/2024/a.txt").unwrap();
        assert_eq!(
            path,
            root.join("drop-abc")
                .join("logs")
                .join("2024")
                .join("a.txt")
        );
        assert!(staged_tree_path(root, "abc", "logs/../../etc").is_err());
        assert!(staged_tree_path(root, "../x", "a.txt").is_err());
        assert!(staged_tree_path(root, "abc", "").is_err());
    }
}

/// Trusted documentation and installer pages that the renderer may hand to
/// the system browser. This is not a generic URL launcher: page or terminal
/// content cannot turn it into an arbitrary site opener.
const EXTERNAL_URLS: &[&str] = &[
    "https://ollama.com/download",
    "https://ollama.com/download/OllamaSetup.exe",
    "https://hyperos.mi.com/font/zh/download",
    "https://github.com/JetBrains/JetBrainsMono/blob/master/OFL.txt",
];

fn valid_external_url(url: &str) -> bool {
    EXTERNAL_URLS.contains(&url)
}

fn spawn_external_browser(url: &str) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = std::process::Command::new("rundll32.exe");
        command.arg("url.dll,FileProtocolHandler").arg(url);
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = std::process::Command::new("open");
        command.arg(url);
        command
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = {
        let mut command = std::process::Command::new("xdg-open");
        command.arg(url);
        command
    };
    command
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Could not open the system browser: {error}"))
}

/// Open one of the allow-listed documentation or installer pages in the
/// user's default browser. WebView2 cannot reliably handle target="_blank"
/// anchors, especially inside a frameless Tauri window.
#[tauri::command]
pub fn desktop_open_external(url: String) -> Result<(), String> {
    if !valid_external_url(&url) {
        return Err("This external URL is not allow-listed by ProbeTerm.".into());
    }
    spawn_external_browser(&url)
}

#[cfg(test)]
mod external_url_tests {
    use super::valid_external_url;

    #[test]
    fn only_allow_listed_https_pages_can_open() {
        assert!(valid_external_url("https://ollama.com/download"));
        assert!(valid_external_url(
            "https://ollama.com/download/OllamaSetup.exe"
        ));
        assert!(!valid_external_url("https://ollama.com/arbitrary"));
        assert!(!valid_external_url("http://ollama.com/download"));
        assert!(!valid_external_url("https://example.com/"));
        assert!(!valid_external_url("javascript:alert(1)"));
    }
}
