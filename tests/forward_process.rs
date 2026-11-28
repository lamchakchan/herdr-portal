//! A saved forward names the process listening on its remote port, and says whether anything was listening when the
//! portal last scanned that machine: `list --json` is local-only, so it can't ask the remote itself. The name is the
//! bare command name, never argv or a path, and `list --json` never carries a pid (ruling 958). A fake `ssh`, `herdr`
//! and `lsof` on PATH stand in for the real ones: no network, no real machine, no real state.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

const TARGET: &str = "someone@192.0.2.1";

struct Fake {
    dir: PathBuf,
    port: u16,
}

/// A port nothing on this machine listens on now; the forward's local port is checked for a holder.
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

impl Fake {
    fn new(name: &str) -> Fake {
        let dir = std::env::temp_dir().join(format!("hp-proc-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for sub in ["bin", "state", "cfg"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        // The master is up as pid 1, which owns no forward. A remote command whose script runs `ss` prints the file
        // `listeners`; any other (herdr's lists, ps) prints an empty herdr result.
        let port = free_port();
        let listeners = dir.join("listeners");
        write_exec(
            &dir.join("bin/ssh"),
            &format!(
                "#!/bin/sh\ncase \" $* \" in\n  *\" -O check \"*) echo 'Master running (pid=1)' >&2; exit 0 ;;\n  *\" -O \"*|*\" -N \"*) exit 0 ;;\nesac\nif grep -q 'ss -ltnpH'; then cat '{}' 2>/dev/null; else echo '{{\"result\":{{}}}}'; fi\nexit 0\n",
                listeners.display()
            ),
        );
        write_exec(
            &dir.join("bin/herdr"),
            &format!(
                "#!/bin/sh\ncase \" $* \" in\n  *\" machine list \"*) echo '[{{\"id\":\"5b4e\",\"label\":\"devbox\",\"target\":\"{TARGET}\",\"session\":\"\",\"enabled\":true}}]' ;;\n  *) echo '{{\"result\":{{}}}}' ;;\nesac\n"
            ),
        );
        // Like the real lsof: COMMAND is cut to 9 characters unless `+c 0` asks for all of it.
        write_exec(
            &dir.join("bin/lsof"),
            &format!(
                "#!/bin/sh\ncase \" $* \" in *\" -iTCP:\"*|*\" -p \"*) exit 1 ;; esac\nname=com.docke\ncase \" $* \" in *\" +c 0 \"*) name=com.docker.backend ;; esac\necho 'COMMAND PID USER FD TYPE DEVICE SIZE/OFF NODE NAME'\necho \"$name 2211 someone 23u IPv4 0x0 0t0 TCP 127.0.0.1:{port} (LISTEN)\"\n"
            ),
        );
        Fake { dir, port }
    }

    /// What the remote's `ss -ltnpH` prints: `Some(name)` for one listener on the forward's port, `None` for nothing listening.
    fn remote_listener(&self, name: Option<&str>) {
        let text = name.map_or(String::new(), |n| {
            format!(
                "LISTEN 0 4096 127.0.0.1:{} 0.0.0.0:* users:((\"{n}\",pid=2211,fd=23))\n",
                self.port
            )
        });
        fs::write(self.dir.join("listeners"), text).unwrap();
    }

    /// One saved forward to devbox on the fake's port, with `extra` JSON fields (empty for a state file from before this change).
    fn forward(&self, extra: &str) {
        let rows = format!(
            r#"[{{"machine_id":"5b4e","label":"devbox","target":"{TARGET}","remote_port":{port},"local_port":{port}{extra}}}]"#,
            port = self.port
        );
        fs::write(self.dir.join("state/forwards.json"), rows).unwrap();
    }

    fn saved(&self) -> Value {
        let text = fs::read_to_string(self.dir.join("state/forwards.json")).unwrap();
        let rows: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(rows.as_array().map(Vec::len), Some(1), "{text}");
        rows[0].clone()
    }

    fn auto_on(&self) {
        fs::write(self.dir.join("cfg/config.toml"), "[auto]\nenabled = true\n").unwrap();
    }

    fn run(&self, args: &[&str]) -> Value {
        let out = Command::new(env!("CARGO_BIN_EXE_herdr-portal"))
            .args(args)
            .env(
                "PATH",
                format!(
                    "{}:/usr/bin:/bin:/usr/sbin:/sbin",
                    self.dir.join("bin").display()
                ),
            )
            .env("HOME", &self.dir)
            .env("HERDR_BIN_PATH", self.dir.join("bin/herdr"))
            .env("HERDR_PLUGIN_STATE_DIR", self.dir.join("state"))
            .env("HERDR_PLUGIN_CONFIG_DIR", self.dir.join("cfg"))
            .env("HERDR_PANE_ID", "w1:p1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{args:?} failed: {stdout}{stderr}");
        serde_json::from_str(stdout.trim())
            .unwrap_or_else(|_| panic!("{args:?}: not JSON: {stdout}"))
    }

    fn listed(&self) -> Value {
        let doc = self.run(&["list", "--json"]);
        let ports = doc["ports"]
            .as_array()
            .unwrap_or_else(|| panic!("no ports: {doc}"));
        assert_eq!(ports.len(), 1, "{doc}");
        ports[0].clone()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn write_exec(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn a_state_file_from_before_loads_with_no_process_and_never_scanned() {
    let fake = Fake::new("old");
    fake.forward("");
    let port = fake.listed();
    assert_eq!(port["process"], Value::Null, "{port}");
    assert_eq!(port["listening"], Value::Null, "{port}");
}

#[test]
fn list_names_the_saved_process_and_listening_but_never_a_pid_or_argv() {
    let fake = Fake::new("list");
    fake.forward(r#","process":"node","listening":true"#);
    let port = fake.listed();
    assert_eq!(port["process"], "node", "{port}");
    assert_eq!(port["listening"], true, "{port}");
    assert_eq!(port["pid"], Value::Null, "{port}");
    for key in ["argv", "args", "cmdline", "command"] {
        assert!(port.get(key).is_none(), "{key} in {port}");
    }

    fake.forward(r#","listening":false"#);
    let port = fake.listed();
    assert_eq!(port["process"], Value::Null, "{port}");
    assert_eq!(port["listening"], false, "{port}");
}

#[test]
fn add_saves_the_process_listening_on_the_remote_port() {
    let fake = Fake::new("add");
    fake.remote_listener(Some("node"));
    let doc = fake.run(&["add", "devbox", &fake.port.to_string(), "--json"]);
    assert_eq!(doc["port"]["process"], "node", "{doc}");
    assert_eq!(doc["port"]["listening"], true, "{doc}");
    let saved = fake.saved();
    assert_eq!(saved["process"], "node", "{saved}");
    assert_eq!(saved["listening"], true, "{saved}");
}

#[test]
fn add_with_workspace_and_pane_given_still_saves_the_process() {
    let fake = Fake::new("add-flags");
    fake.remote_listener(Some("vite"));
    let doc = fake.run(&[
        "add",
        "devbox",
        &fake.port.to_string(),
        "--workspace",
        "shop",
        "--pane",
        "w1:p2",
        "--json",
    ]);
    assert_eq!(doc["port"]["process"], "vite", "{doc}");
    assert_eq!(fake.saved()["process"], "vite");
}

#[test]
fn add_when_nothing_listens_saves_not_listening() {
    let fake = Fake::new("add-none");
    fake.remote_listener(None);
    let doc = fake.run(&["add", "devbox", &fake.port.to_string(), "--json"]);
    assert_eq!(doc["port"]["process"], Value::Null, "{doc}");
    assert_eq!(doc["port"]["listening"], false, "{doc}");
    assert_eq!(fake.saved()["listening"], false);
}

#[test]
fn a_watch_pass_refreshes_the_process_then_clears_it_when_nothing_listens() {
    let fake = Fake::new("tick");
    fake.auto_on();
    fake.forward(r#","process":"node","listening":true"#);

    fake.remote_listener(Some("vite"));
    let pass = fake.run(&["watch", "--once", "--json"]);
    let saved = fake.saved();
    assert_eq!(saved["process"], "vite", "{saved} after {pass}");
    assert_eq!(saved["listening"], true, "{saved}");

    fake.remote_listener(None);
    fake.run(&["watch", "--once", "--json"]);
    let saved = fake.saved();
    assert!(saved.get("process").is_none_or(Value::is_null), "{saved}");
    assert_eq!(saved["listening"], false, "{saved}");
    let port = fake.listed();
    assert_eq!(port["process"], Value::Null, "{port}");
    assert_eq!(port["listening"], false, "{port}");
}

#[test]
fn a_command_name_longer_than_nine_characters_survives_on_this_mac() {
    let fake = Fake::new("long");
    let doc = fake.run(&["add", "Local", &fake.port.to_string(), "--json"]);
    assert_eq!(doc["port"]["process"], "com.docker.backend", "{doc}");
    assert_eq!(fake.saved()["process"], "com.docker.backend");
}
