//! The probeX-managed iperf3 lookup. Kept in its own test binary because it
//! changes process-wide lookup state that the runner tests rely on.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;

use probex_iperf::*;

/// Both tests change process-wide lookup state (env and managed folder).
static LOOKUP: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn managed_iperf_beats_path_but_not_the_explicit_override() {
    let _lookup = LOOKUP.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let make = |name: &str| {
        let folder = dir.path().join(name);
        std::fs::create_dir(&folder).unwrap();
        let binary = folder.join("iperf3");
        std::fs::write(&binary, "#!/bin/sh\necho 'iperf 3.22.1'\n").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        (folder, binary.to_string_lossy().into_owned())
    };
    let (managed_dir, managed) = make("managed");
    let (explicit_dir, explicit) = make("explicit");
    std::env::remove_var(IPERF_PATH_ENV);

    // A folder without iperf3 falls through to PATH.
    set_managed_iperf_dir(dir.path());
    assert_ne!(
        locate_iperf().map(|(_, source)| source),
        Some(IperfSource::Managed)
    );

    set_managed_iperf_dir(&managed_dir);
    assert_eq!(locate_iperf(), Some((managed, IperfSource::Managed)));

    std::env::set_var(IPERF_PATH_ENV, &explicit_dir);
    let found = locate_iperf();
    std::env::remove_var(IPERF_PATH_ENV);
    assert_eq!(found, Some((explicit, IperfSource::Env)));
}

#[test]
fn a_binary_whose_version_probe_fails_is_reported_and_skipped() {
    let _lookup = LOOKUP.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let binary = dir.path().join("iperf3");
    std::fs::write(
        &binary,
        "#!/bin/sh\necho 'cygwin1.dll missing' >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var(IPERF_PATH_ENV, dir.path());
    let status = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(status());
    std::env::remove_var(IPERF_PATH_ENV);
    // Whatever else is installed may still answer; the broken copy is named.
    assert_eq!(status["skipped"][0]["source"], "env");
    let message = status["skipped"][0]["message"].as_str().unwrap();
    assert!(
        message.contains("--version failed") && message.contains("cygwin1.dll missing"),
        "{message}"
    );
    assert_ne!(status["executable"], status["skipped"][0]["executable"]);
    assert_eq!(status["managed"]["version"], MANAGED_VERSION);
}

#[test]
fn an_unresponsive_managed_copy_falls_back_to_the_next_iperf3() {
    let _lookup = LOOKUP.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let write = |folder: &str, script: &str| {
        let folder = dir.path().join(folder);
        std::fs::create_dir(&folder).unwrap();
        let binary = folder.join("iperf3");
        std::fs::write(&binary, script).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        (folder, binary.to_string_lossy().into_owned())
    };
    let (managed_dir, managed) = write("managed", "#!/bin/sh\nexit 1\n");
    let (path_dir, on_path) = write("path", "#!/bin/sh\necho 'iperf 3.1.3'\n");
    std::env::remove_var(IPERF_PATH_ENV);
    set_managed_iperf_dir(&managed_dir);
    let old_path = std::env::var("PATH").unwrap_or_default();
    std::env::set_var("PATH", format!("{}:{old_path}", path_dir.display()));
    let status = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(status());
    let located = locate_iperf();
    std::env::set_var("PATH", old_path);
    set_managed_iperf_dir("");

    assert_eq!(status["available"], true);
    assert_eq!(status["executable"], on_path.as_str());
    assert_eq!(status["source"], "path");
    assert_eq!(status["skipped"][0]["executable"], managed.as_str());
    assert_eq!(status["skipped"][0]["source"], "managed");
    // Runs use the copy that answered, not the hanging preferred one.
    assert_eq!(located, Some((on_path, IperfSource::Path)));
}
