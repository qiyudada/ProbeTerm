//! Release notices for the desktop shell.
//!
//! GitHub's Atom feed is used instead of the REST API because it is not subject
//! to the shared unauthenticated API quota. The feed is parsed in Rust, while
//! the page only receives the small, sanitized release summary it displays.

use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use serde::Serialize;
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tauri::ipc::Channel;
use tauri::AppHandle;
use tauri_plugin_updater::UpdaterExt;

const RELEASES_ATOM_URL: &str = "https://github.com/qiyudada/ProbeTerm/releases.atom";
const RELEASE_URL_PREFIX: &str = "https://github.com/qiyudada/ProbeTerm/releases/tag/";
const MAX_FEED_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReleaseSummary {
    version: String,
    title: String,
    release_url: String,
    published_at: String,
}

fn xml_text(event: Event<'_>) -> Result<String, String> {
    let raw = match event {
        Event::Text(text) => text.xml10_content().into_owned(),
        Event::CData(text) => text.into_inner().into_owned(),
        _ => return Ok(String::new()),
    };
    let decoded = quick_xml::escape::unescape(&raw)
        .map_err(|error| format!("could not decode the release feed: {error}"))?;
    Ok(decoded.trim().to_string())
}

fn release_version(title: &str) -> Option<String> {
    title
        .split_whitespace()
        .map(|part| {
            part.trim_matches(|ch: char| {
                !ch.is_ascii_alphanumeric() && ch != '.' && ch != '-' && ch != '+'
            })
        })
        .map(|part| part.trim_start_matches(['v', 'V']))
        .find_map(|part| semver::Version::parse(part).ok())
        .map(|version| version.to_string())
}

fn read_release_link(element: BytesStart<'_>, release_url: &mut String) -> Result<(), String> {
    let mut rel = String::new();
    let mut href = String::new();
    for attribute in element.attributes().flatten() {
        let value = attribute
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
            .map_err(|error| format!("could not decode the release link: {error}"))?;
        match attribute.key.local_name().as_ref() {
            "rel" => rel = value.into_owned(),
            "href" => href = value.into_owned(),
            _ => {}
        }
    }
    if rel == "alternate" && href.starts_with(RELEASE_URL_PREFIX) {
        *release_url = href;
    }
    Ok(())
}

/// Read the first `<entry>` from a GitHub releases Atom feed.
fn parse_latest_release(feed: &str) -> Result<ReleaseSummary, String> {
    let mut reader = Reader::from_str(feed);
    reader.config_mut().trim_text(true);

    let mut in_entry = false;
    let mut title = String::new();
    let mut published_at = String::new();
    let mut release_url = String::new();
    let mut text_field = String::new();
    let mut saw_entry = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) => {
                let name = element.local_name();
                match name.as_ref() {
                    "entry" if !saw_entry => {
                        saw_entry = true;
                        in_entry = true;
                    }
                    "title" if in_entry => text_field = "title".into(),
                    "updated" if in_entry => text_field = "updated".into(),
                    "link" if in_entry => read_release_link(element, &mut release_url)?,
                    _ => {}
                }
            }
            Ok(Event::Empty(element)) => {
                if in_entry && element.local_name().as_ref() == "link" {
                    read_release_link(element, &mut release_url)?;
                }
            }
            Ok(Event::Text(event)) => {
                if in_entry && !text_field.is_empty() {
                    let value = xml_text(Event::Text(event))?;
                    if text_field == "title" {
                        title.push_str(&value);
                    } else if text_field == "updated" {
                        published_at.push_str(&value);
                    }
                }
            }
            Ok(Event::CData(event)) => {
                if in_entry && !text_field.is_empty() {
                    let value = xml_text(Event::CData(event))?;
                    if text_field == "title" {
                        title.push_str(&value);
                    } else if text_field == "updated" {
                        published_at.push_str(&value);
                    }
                }
            }
            Ok(Event::End(element)) => {
                let name = element.local_name();
                match name.as_ref() {
                    "title" | "updated" => text_field.clear(),
                    "entry" if in_entry => break,
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => return Err(format!("could not parse the release feed: {error}")),
        }
    }

    let version = release_version(&title).ok_or_else(|| {
        "The latest GitHub release does not contain a semantic version.".to_string()
    })?;
    if !valid_release_url(&release_url) {
        return Err("The latest GitHub release has no valid release page link.".into());
    }
    Ok(ReleaseSummary {
        version,
        title,
        release_url,
        published_at,
    })
}

fn update_result(latest: ReleaseSummary, current_version: &str) -> Result<Value, String> {
    let current = semver::Version::parse(current_version)
        .map_err(|error| format!("The application version is invalid: {error}"))?;
    let latest_version = semver::Version::parse(&latest.version)
        .map_err(|error| format!("The release version is invalid: {error}"))?;
    Ok(serde_json::json!({
        "currentVersion": current_version,
        "latestVersion": latest.version,
        "available": latest_version > current,
        "title": latest.title,
        "releaseUrl": latest.release_url,
        "publishedAt": latest.published_at,
    }))
}

fn signed_update_result(update: &tauri_plugin_updater::Update) -> Value {
    let version = update.version.trim_start_matches(['v', 'V']);
    serde_json::json!({
        "currentVersion": update.current_version,
        "latestVersion": version,
        "available": true,
        "installable": true,
        "title": format!("ProbeTerm v{version}"),
        "releaseUrl": format!("{RELEASE_URL_PREFIX}v{version}"),
        "publishedAt": update.date.map(|date| date.to_string()).unwrap_or_default(),
        "notes": update.body.clone().unwrap_or_default(),
    })
}

fn app_updater(app: &AppHandle) -> Result<tauri_plugin_updater::Updater, String> {
    #[allow(unused_mut)]
    let mut builder = app.updater_builder();
    #[cfg(windows)]
    {
        // The updater's default pre-exit hook runs `cleanup_before_exit()`
        // before launching the installer. That hides the window and releases
        // the single-instance lock; if ShellExecuteW then fails, the process
        // stays alive invisibly and the next launch creates another copy.
        // On a successful launch the plugin exits the process immediately, so
        // the premature cleanup is never needed.
        builder = builder.on_before_exit(|| {});
    }
    builder
        .build()
        .map_err(|error| format!("Could not prepare the updater: {error}"))
}

/// Check the signed updater manifest used by the installer. This is separate
/// from the human-readable Atom feed so a missing or broken update manifest can
/// fall back to a release-page notification instead of failing the whole check.
#[tauri::command]
pub async fn desktop_check_for_app_update(app: AppHandle) -> Result<Value, String> {
    let updater = app_updater(&app)?;
    let update = updater
        .check()
        .await
        .map_err(|error| format!("Could not check the signed update manifest: {error}"))?;
    Ok(match update {
        Some(update) => signed_update_result(&update),
        None => serde_json::json!({
            "currentVersion": probex_domain::APP_VERSION,
            "latestVersion": probex_domain::APP_VERSION,
            "available": false,
            "installable": false,
            "releaseUrl": "",
            "publishedAt": "",
            "notes": "",
        }),
    })
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpdateProgress {
    phase: &'static str,
    downloaded: u64,
    content_length: Option<u64>,
}

#[tauri::command]
pub async fn desktop_install_app_update(
    app: AppHandle,
    on_event: Channel<UpdateProgress>,
) -> Result<Value, String> {
    let updater = app_updater(&app)?;
    let update = updater
        .check()
        .await
        .map_err(|error| format!("Could not check the signed update manifest: {error}"))?
        .ok_or_else(|| "No signed update package is available.".to_string())?;
    let version = update.version.clone();
    let downloaded = Arc::new(AtomicU64::new(0));
    let content_length = Arc::new(AtomicU64::new(0));
    let _ = on_event.send(UpdateProgress {
        phase: "starting",
        downloaded: 0,
        content_length: None,
    });
    let progress_downloaded = downloaded.clone();
    let progress_length = content_length.clone();
    let finish_downloaded = downloaded.clone();
    let finish_length = content_length.clone();
    let progress_channel = on_event.clone();
    update
        .download_and_install(
            move |chunk_length, total| {
                let downloaded = progress_downloaded
                    .fetch_add(chunk_length as u64, Ordering::Relaxed)
                    .saturating_add(chunk_length as u64);
                let total = total.unwrap_or_else(|| progress_length.load(Ordering::Relaxed));
                progress_length.store(total, Ordering::Relaxed);
                let _ = progress_channel.send(UpdateProgress {
                    phase: "downloading",
                    downloaded,
                    content_length: (total > 0).then_some(total),
                });
            },
            move || {
                let downloaded = finish_downloaded.load(Ordering::Relaxed);
                let total = finish_length.load(Ordering::Relaxed);
                let _ = on_event.send(UpdateProgress {
                    phase: "installing",
                    downloaded,
                    content_length: (total > 0).then_some(total),
                });
            },
        )
        .await
        .map_err(|error| format!("Could not install the update: {error}"))?;
    // Windows exits while the NSIS installer owns the update. On Linux the
    // installed AppImage has replaced the running file and needs a relaunch.
    #[cfg(windows)]
    {
        Ok(serde_json::json!({ "installed": true, "version": version }))
    }
    #[cfg(not(windows))]
    {
        let _ = version;
        app.restart();
    }
}

#[tauri::command]
pub async fn desktop_check_for_updates() -> Result<Value, String> {
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(10))
        .user_agent(format!("ProbeTerm/{}", probex_domain::APP_VERSION))
        .build()
        .map_err(|error| format!("Could not prepare the update check: {error}"))?;
    let response = client
        .get(RELEASES_ATOM_URL)
        .header(reqwest::header::ACCEPT, "application/atom+xml")
        .send()
        .await
        .map_err(|error| format!("Could not reach GitHub Releases: {error}"))?
        .error_for_status()
        .map_err(|error| format!("GitHub Releases returned an error: {error}"))?;
    if response.content_length().unwrap_or(0) > MAX_FEED_BYTES as u64 {
        return Err("The release feed is unexpectedly large.".into());
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| format!("Could not read the release feed: {error}"))?;
    if bytes.len() > MAX_FEED_BYTES {
        return Err("The release feed is unexpectedly large.".into());
    }
    let feed = std::str::from_utf8(&bytes)
        .map_err(|error| format!("The release feed is not valid UTF-8: {error}"))?;
    update_result(parse_latest_release(feed)?, probex_domain::APP_VERSION)
}

fn valid_release_url(url: &str) -> bool {
    url.starts_with(RELEASE_URL_PREFIX)
        && url.len() <= 512
        && !url.chars().any(|ch| ch.is_control() || ch.is_whitespace())
        && url[RELEASE_URL_PREFIX.len()..]
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '+' | '/'))
        && !url[RELEASE_URL_PREFIX.len()..]
            .split('/')
            .any(|segment| matches!(segment, "." | ".."))
}

/// Open a release page in the user's browser. Only this repository's release
/// tag URLs are accepted, so the narrow command cannot become an arbitrary URL
/// launcher for page content.
#[tauri::command]
pub fn desktop_open_release(url: String) -> Result<(), String> {
    if !valid_release_url(&url) {
        return Err("Only ProbeTerm GitHub release pages can be opened here.".into());
    }

    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = std::process::Command::new("rundll32.exe");
        command.arg("url.dll,FileProtocolHandler").arg(&url);
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = std::process::Command::new("open");
        command.arg(&url);
        command
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = {
        let mut command = std::process::Command::new("xdg-open");
        command.arg(&url);
        command
    };

    command
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Could not open the release page: {error}"))
}

#[cfg(test)]
mod tests {
    use super::{parse_latest_release, release_version, update_result, valid_release_url};

    const FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>Release notes from ProbeX</title>
  <entry>
    <id>tag:github.com,2008:Repository/1/v0.6.0</id>
    <updated>2026-12-18T01:02:03Z</updated>
    <link rel="alternate" type="text/html" href="https://github.com/qiyudada/ProbeTerm/releases/tag/v0.6.0"/>
    <title>ProbeTerm v0.6.0</title>
  </entry>
  <entry>
    <updated>2026-12-17T01:02:03Z</updated>
    <link rel="alternate" href="https://github.com/qiyudada/ProbeTerm/releases/tag/v0.5.3"/>
    <title>ProbeTerm v0.5.3</title>
  </entry>
</feed>"#;

    #[test]
    fn reads_the_first_release_without_treating_the_feed_title_as_a_version() {
        let release = parse_latest_release(FEED).unwrap();
        assert_eq!(release.version, "0.6.0");
        assert_eq!(release.title, "ProbeTerm v0.6.0");
        assert_eq!(release.published_at, "2026-12-18T01:02:03Z");
        assert_eq!(
            release.release_url,
            "https://github.com/qiyudada/ProbeTerm/releases/tag/v0.6.0"
        );
    }

    #[test]
    fn compares_semantic_versions_including_prereleases() {
        assert_eq!(
            release_version("ProbeTerm v1.2.3-beta.2").as_deref(),
            Some("1.2.3-beta.2")
        );
        let latest = parse_latest_release(FEED).unwrap();
        assert!(update_result(latest, "0.5.3").unwrap()["available"]
            .as_bool()
            .unwrap());
        let same = parse_latest_release(FEED).unwrap();
        assert!(!update_result(same, "0.6.0").unwrap()["available"]
            .as_bool()
            .unwrap());
    }

    #[test]
    fn release_links_are_restricted_to_this_repositorys_tag_pages() {
        assert!(valid_release_url(
            "https://github.com/qiyudada/ProbeTerm/releases/tag/v0.6.0"
        ));
        assert!(!valid_release_url("https://example.com/ProbeX"));
        assert!(!valid_release_url(
            "https://github.com/qiyudada/ProbeTerm/releases/tag/v0.6.0\n--help"
        ));
        assert!(!valid_release_url(
            "https://github.com/qiyudada/ProbeTerm/releases/tag/../../elsewhere"
        ));
    }
}
