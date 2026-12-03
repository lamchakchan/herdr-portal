//! A Mac where nothing listens on TCP: lsof finds nothing, prints nothing and exits 1. That is no listeners, not a
//! failed scan. A fresh macOS CI runner is such a Mac. A fake `lsof` on PATH stands in for the real one: no real state.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

fn write_exec(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// `scan Local --json` with an lsof that exits `code`, printing `stderr`; its success and stdout.
fn scan_local(name: &str, code: i32, stderr: &str) -> (bool, String) {
    scan_local_printing(name, code, "", stderr)
}

/// `scan Local --json` with an lsof that exits `code`, printing `stdout` and `stderr`; its success and stdout.
fn scan_local_printing(name: &str, code: i32, stdout: &str, stderr: &str) -> (bool, String) {
    let dir = std::env::temp_dir().join(format!("hp-empty-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    for sub in ["bin", "state", "cfg"] {
        fs::create_dir_all(dir.join(sub)).unwrap();
    }
    write_exec(
        &dir.join("bin/lsof"),
        &format!("#!/bin/sh\nprintf '%s' '{stdout}'\nprintf '%s' '{stderr}' >&2\nexit {code}\n"),
    );
    write_exec(
        &dir.join("bin/herdr"),
        "#!/bin/sh\ncase \" $* \" in *\" machine list \"*) echo '[]' ;; *) echo '{\"result\":{}}' ;; esac\n",
    );
    let out = Command::new(env!("CARGO_BIN_EXE_herdr-portal"))
        .args(["scan", "Local", "--json"])
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", dir.join("bin").display()),
        )
        .env("HOME", &dir)
        .env("HERDR_BIN_PATH", dir.join("bin/herdr"))
        .env("HERDR_PLUGIN_STATE_DIR", dir.join("state"))
        .env("HERDR_PLUGIN_CONFIG_DIR", dir.join("cfg"))
        .env("HERDR_PANE_ID", "w1:p1")
        .output()
        .unwrap();
    let _ = fs::remove_dir_all(&dir);
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
    )
}

#[test]
fn a_mac_with_no_tcp_listener_scans_as_no_ports() {
    let (ok, out) = scan_local("none", 1, "");
    assert!(ok, "scan Local failed with no listeners: {out}");
    let doc: Value = serde_json::from_str(out.trim()).unwrap_or_else(|_| panic!("not JSON: {out}"));
    assert_eq!(doc["ok"], true, "{out}");
    assert_eq!(doc["ports"], serde_json::json!([]), "{out}");
}

#[test]
fn an_lsof_that_exits_1_saying_why_is_still_a_failed_scan() {
    let (ok, out) = scan_local("err", 1, "lsof: status error");
    assert!(!ok, "{out}");
    let doc: Value = serde_json::from_str(out.trim()).unwrap_or_else(|_| panic!("not JSON: {out}"));
    assert_eq!(
        doc["error"]["message"], "Could not list the listening ports.",
        "{out}"
    );
}

#[test]
fn an_lsof_that_exits_1_printing_listings_is_still_a_failed_scan() {
    let (ok, out) = scan_local_printing(
        "out",
        1,
        "COMMAND PID USER FD TYPE DEVICE SIZE/OFF NODE NAME\nnode 777 someone 9u IPv4 0x0 0t0 TCP 127.0.0.1:3000 (LISTEN)\n",
        "",
    );
    assert!(!ok, "{out}");
    let doc: Value = serde_json::from_str(out.trim()).unwrap_or_else(|_| panic!("not JSON: {out}"));
    assert_eq!(
        doc["error"]["message"], "Could not list the listening ports.",
        "{out}"
    );
}

#[test]
fn an_lsof_that_exits_2_silently_is_still_a_failed_scan() {
    let (ok, out) = scan_local("two", 2, "");
    assert!(!ok, "{out}");
    let doc: Value = serde_json::from_str(out.trim()).unwrap_or_else(|_| panic!("not JSON: {out}"));
    assert_eq!(
        doc["error"]["message"], "Could not list the listening ports.",
        "{out}"
    );
}
