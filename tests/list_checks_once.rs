//! `list` asks each machine's SSH master once, however many forwards go to it, and reads that master's listeners once.
//! It used to run `ssh -O check` and `lsof` for every forward, so 17 forwards to one machine took 12–16 s and a caller
//! with a 5 s limit (Headway) never got an answer. A fake `ssh` and `lsof` on PATH log every call: no network, no real
//! machine, no real state.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

/// A machine whose master is up as pid 4242.
const UP: &str = "someone@192.0.2.1";
/// A second machine whose master is up as pid 5353.
const UP2: &str = "someone@192.0.2.2";
/// A machine with no master.
const DOWN: &str = "someone@192.0.2.3";

struct Fake {
    dir: PathBuf,
}

impl Fake {
    fn new(name: &str) -> Fake {
        let dir = std::env::temp_dir().join(format!("hp-once-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for sub in ["bin", "state", "cfg"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let calls = dir.join("calls").display().to_string();
        write_exec(
            &dir.join("bin/ssh"),
            &format!(
                "#!/bin/sh\necho \"ssh $*\" >> '{calls}'\ncase \" $* \" in\n  *\" -O check {UP}\"*) echo 'Master running (pid=4242)' >&2; exit 0 ;;\n  *\" -O check {UP2}\"*) echo 'Master running (pid=5353)' >&2; exit 0 ;;\n  *\" -O check \"*) echo 'Control socket connect: No such file or directory' >&2; exit 255 ;;\nesac\nexit 0\n"
            ),
        );
        // Master 4242 holds 127.0.0.1:41001 and :41002; master 5353 holds :42001. Some other process holds :41003.
        // Asked with `-p`, it prints only that pid's listeners, as the real one does; with `-iTCP:<port>`, only that
        // port's.
        write_exec(
            &dir.join("bin/lsof"),
            &format!(
                "#!/bin/sh\necho \"lsof $*\" >> '{calls}'\nprintf '%s\\n' 'COMMAND PID USER FD TYPE DEVICE SIZE/OFF NODE NAME' \\\n  'ssh 4242 someone 5u IPv4 0x0 0t0 TCP 127.0.0.1:41001 (LISTEN)' \\\n  'ssh 4242 someone 6u IPv4 0x0 0t0 TCP 127.0.0.1:41002 (LISTEN)' \\\n  'ssh 5353 someone 5u IPv4 0x0 0t0 TCP 127.0.0.1:42001 (LISTEN)' \\\n  'node 777 someone 9u IPv4 0x0 0t0 TCP 127.0.0.1:41003 (LISTEN)' > '{dir}/all'\npid=$(echo \" $* \" | sed -n 's/.* -p \\([0-9]*\\) .*/\\1/p')\nport=$(echo \" $* \" | sed -n 's/.* -iTCP:\\([0-9]*\\) .*/\\1/p')\nhead -1 '{dir}/all' > '{dir}/out'\ntail -n +2 '{dir}/all' | while read -r c p rest; do\n  [ -n \"$pid\" ] && [ \"$p\" != \"$pid\" ] && continue\n  [ -n \"$port\" ] && case \"$rest\" in *\":$port \"*) ;; *) continue ;; esac\n  echo \"$c $p $rest\"\ndone > '{dir}/rows'\n[ -s '{dir}/rows' ] || exit 1\ncat '{dir}/out' '{dir}/rows'\n",
                dir = dir.display()
            ),
        );
        Fake { dir }
    }

    /// Saved forwards, each `(target, local_port)`.
    fn forwards(&self, rows: &[(&str, u16)]) {
        let rows: Vec<String> = rows
            .iter()
            .map(|(target, port)| {
                format!(
                    r#"{{"machine_id":"5b4e","label":"devbox","target":"{target}","remote_port":{port},"local_port":{port}}}"#
                )
            })
            .collect();
        fs::write(
            self.dir.join("state/forwards.json"),
            format!("[{}]", rows.join(",")),
        )
        .unwrap();
    }

    /// `list --json`'s states, by local port, in the saved order.
    fn listed(&self, args: &[&str]) -> Vec<(u64, String)> {
        let out = Command::new(env!("CARGO_BIN_EXE_herdr-portal"))
            .args(args)
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.dir.join("bin").display()),
            )
            .env("HOME", &self.dir)
            .env("HERDR_PLUGIN_STATE_DIR", self.dir.join("state"))
            .env("HERDR_PLUGIN_CONFIG_DIR", self.dir.join("cfg"))
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{args:?} failed: {stdout}{stderr}");
        let doc: Value = serde_json::from_str(stdout.trim())
            .unwrap_or_else(|_| panic!("{args:?}: not JSON: {stdout}"));
        doc["ports"]
            .as_array()
            .unwrap_or_else(|| panic!("no ports: {doc}"))
            .iter()
            .map(|p| {
                (
                    p["local_port"].as_u64().unwrap(),
                    p["state"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.dir.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// How many `ssh -O check` calls named `target`.
    fn checks(&self, target: &str) -> usize {
        self.calls()
            .iter()
            .filter(|c| c.starts_with("ssh ") && c.ends_with(&format!(" -O check {target}")))
            .count()
    }

    fn lsof_runs(&self) -> usize {
        self.calls()
            .iter()
            .filter(|c| c.starts_with("lsof "))
            .count()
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

fn states(rows: &[(u64, &str)]) -> Vec<(u64, String)> {
    rows.iter().map(|(p, s)| (*p, s.to_string())).collect()
}

#[test]
fn many_forwards_to_one_machine_check_its_master_once_and_read_its_listeners_once() {
    let fake = Fake::new("one");
    // Two the master holds, one another process holds, and two nobody holds.
    fake.forwards(&[
        (UP, 41001),
        (UP, 41002),
        (UP, 41003),
        (UP, 41004),
        (UP, 41005),
    ]);
    assert_eq!(
        fake.listed(&["list", "--json"]),
        states(&[
            (41001, "active"),
            (41002, "active"),
            (41003, "inactive"),
            (41004, "inactive"),
            (41005, "inactive"),
        ])
    );
    assert_eq!(fake.checks(UP), 1, "{:#?}", fake.calls());
    assert_eq!(fake.lsof_runs(), 1, "{:#?}", fake.calls());
}

#[test]
fn each_machine_is_checked_once_and_a_machine_with_no_master_needs_no_listener_read() {
    let fake = Fake::new("three");
    fake.forwards(&[
        (UP, 41001),
        (DOWN, 43001),
        (UP2, 42001),
        (UP, 41002),
        (DOWN, 43002),
        (UP2, 41001),
        ("", 44001),
    ]);
    assert_eq!(
        fake.listed(&["list", "--json"]),
        states(&[
            (41001, "active"),
            (43001, "inactive"),
            (42001, "active"),
            (41002, "active"),
            (43002, "inactive"),
            // Held, but by the other machine's master.
            (41001, "inactive"),
            // No target: never asked.
            (44001, "inactive"),
        ])
    );
    assert_eq!(fake.checks(UP), 1, "{:#?}", fake.calls());
    assert_eq!(fake.checks(UP2), 1, "{:#?}", fake.calls());
    assert_eq!(fake.checks(DOWN), 1, "{:#?}", fake.calls());
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|c| c.starts_with("ssh "))
            .count(),
        3,
        "{:#?}",
        fake.calls()
    );
    // One read per live master.
    assert_eq!(fake.lsof_runs(), 2, "{:#?}", fake.calls());
}

#[test]
fn a_state_filter_still_checks_once_and_keeps_only_that_state() {
    let fake = Fake::new("filter");
    fake.forwards(&[(UP, 41001), (UP, 41004), (UP, 41002)]);
    assert_eq!(
        fake.listed(&["list", "--state", "active", "--json"]),
        states(&[(41001, "active"), (41002, "active")])
    );
    assert_eq!(fake.checks(UP), 1, "{:#?}", fake.calls());
    assert_eq!(fake.lsof_runs(), 1, "{:#?}", fake.calls());
}
