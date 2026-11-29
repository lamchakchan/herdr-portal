//! A saved forward names the process listening on its remote port, and says whether anything was listening when the
//! portal last scanned that machine: `list --json` is local-only, so it can't ask the remote itself. The name is the
//! bare command name, never argv or a path, and `list --json` never carries a pid (ruling 958). It also keeps that
//! process's working directory, the full path (ruling 1284, which amends 958 for this one field). A fake `ssh`, `herdr`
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
        // The master is up as pid 1, which owns no forward. The remote listener scan runs for real, under bash, with
        // PATH = `rbin` only: the remote's own `ss` and `lsof`, which `remote_listener` and `remote_lsof_only` write,
        // the plain tools the script needs, and a `ps` that knows no process. The script's `/proc/` reads `rproc/`,
        // which `remote_process` fills. Everything the script prints, which is all that crosses from the remote, is
        // kept in `crossed`. Any other remote command (herdr's lists, ps) prints an empty herdr result. The remote's
        // `readlink` prints a `rproc/<pid>/cwd` file, which `remote_cwd` writes, and fails when there is none, as the
        // real one does for another user's process.
        let port = free_port();
        fs::create_dir_all(dir.join("rbin")).unwrap();
        fs::create_dir_all(dir.join("rproc")).unwrap();
        for tool in ["awk", "cat", "cut", "grep", "sort", "tr"] {
            let found = ["/usr/bin", "/bin"]
                .iter()
                .map(|d| Path::new(d).join(tool))
                .find(|p| p.exists())
                .unwrap_or_else(|| panic!("no {tool}"));
            std::os::unix::fs::symlink(found, dir.join("rbin").join(tool)).unwrap();
        }
        write_exec(&dir.join("rbin/ps"), "#!/bin/sh\nexit 1\n");
        write_exec(
            &dir.join("rbin/readlink"),
            "#!/bin/sh\n[ -f \"$1\" ] || exit 1\nexec /bin/cat \"$1\"\n",
        );
        write_exec(
            &dir.join("bin/ssh"),
            &format!(
                "#!/bin/sh\ncase \" $* \" in\n  *\" -O check \"*) echo 'Master running (pid=1)' >&2; exit 0 ;;\n  *\" -O \"*|*\" -N \"*) exit 0 ;;\nesac\nscript=$(cat)\ncase \"$script\" in\n  *'ss -ltnpH'*) printf '%s\\n' \"$script\" | /usr/bin/sed 's#/proc/#{rproc}/#g' | PATH='{rbin}' /bin/bash -s | /usr/bin/tee '{crossed}' ;;\n  *) echo '{{\"result\":{{}}}}' ;;\nesac\n",
                rproc = dir.join("rproc").display(),
                rbin = dir.join("rbin").display(),
                crossed = dir.join("crossed").display(),
            ),
        );
        write_exec(
            &dir.join("bin/herdr"),
            &format!(
                "#!/bin/sh\ncase \" $* \" in\n  *\" machine list \"*) echo '[{{\"id\":\"5b4e\",\"label\":\"devbox\",\"target\":\"{TARGET}\",\"session\":\"\",\"enabled\":true}}]' ;;\n  *) echo '{{\"result\":{{}}}}' ;;\nesac\n"
            ),
        );
        // Like the real lsof: COMMAND is cut to 9 characters unless `+c 0` asks for all of it. Its pid is in `lpid`,
        // which `local_pid` writes, or else one no process has, so the name rule keeps COMMAND. Asked for a cwd, it
        // prints `lcwd` as lsof's NAME field when that file exists, and otherwise runs the real lsof.
        fs::write(dir.join("lpid"), "2147483646").unwrap();
        write_exec(
            &dir.join("bin/lsof"),
            &format!(
                "#!/bin/sh\ncase \" $* \" in *\" -d cwd \"*)\n  [ -f '{lcwd}' ] || exec /usr/sbin/lsof \"$@\"\n  printf 'p%s\\nfcwd\\nn%s\\n' \"$(/bin/cat '{lpid}')\" \"$(/bin/cat '{lcwd}')\"; exit 0 ;;\nesac\ncase \" $* \" in *\" -iTCP:\"*|*\" -p \"*) exit 1 ;; esac\nname=com.docke\ncase \" $* \" in *\" +c 0 \"*) name=com.docker.backend ;; esac\necho 'COMMAND PID USER FD TYPE DEVICE SIZE/OFF NODE NAME'\necho \"$name $(/bin/cat '{lpid}') someone 23u IPv4 0x0 0t0 TCP 127.0.0.1:{port} (LISTEN)\"\n",
                lpid = dir.join("lpid").display(),
                lcwd = dir.join("lcwd").display()
            ),
        );
        Fake { dir, port }
    }

    /// The remote's `ss -ltnpH`: `Some(name)` for one listener on the forward's remote port, `None` for nothing
    /// listening.
    fn remote_listener(&self, name: Option<&str>) {
        self.remote_ss(&name.map_or(String::new(), |n| {
            format!(
                "LISTEN 0 4096 127.0.0.1:{} 0.0.0.0:* users:((\"{n}\",pid=2211,fd=23))\n",
                self.port
            )
        }));
    }

    /// The remote's process 2211, the listener's pid: its kernel comm and its argv.
    fn remote_process(&self, comm: &str, argv: &[&str]) {
        let dir = self.dir.join("rproc/2211");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("comm"), format!("{comm}\n")).unwrap();
        let mut cmdline = argv.join("\0");
        cmdline.push('\0');
        fs::write(dir.join("cmdline"), cmdline).unwrap();
    }

    /// The remote's process 2211 runs in `path`, as `readlink /proc/2211/cwd` prints it; `None` when it may not be
    /// read (another user's process).
    fn remote_cwd(&self, path: Option<&str>) {
        let dir = self.dir.join("rproc/2211");
        fs::create_dir_all(&dir).unwrap();
        match path {
            Some(path) => fs::write(dir.join("cwd"), format!("{path}\n")).unwrap(),
            None => {
                let _ = fs::remove_file(dir.join("cwd"));
            }
        }
    }

    /// A remote without /proc: its `lsof -d cwd` prints `name` as its NAME field, escaped as lsof escapes it.
    fn remote_lsof_cwd(&self, name: &str) {
        fs::write(self.dir.join("rcwd"), name).unwrap();
    }

    /// This Mac's `lsof -d cwd` prints `name` as its NAME field instead of asking the real lsof.
    fn local_lsof_cwd(&self, name: &str) {
        fs::write(self.dir.join("lcwd"), name).unwrap();
    }

    /// What the remote script printed: all that left the remote host.
    fn crossed(&self) -> String {
        fs::read_to_string(self.dir.join("crossed")).unwrap_or_default()
    }

    /// This Mac's listener belongs to `pid`.
    fn local_pid(&self, pid: u32) {
        fs::write(self.dir.join("lpid"), pid.to_string()).unwrap();
    }

    /// The remote's `ss -ltnpH` prints `lines`.
    fn remote_ss(&self, lines: &str) {
        fs::write(self.dir.join("listeners"), lines).unwrap();
        write_exec(
            &self.dir.join("rbin/ss"),
            &format!(
                "#!/bin/sh\nexec /bin/cat '{}'\n",
                self.dir.join("listeners").display()
            ),
        );
    }

    /// A remote with no `ss`, whose `lsof` cuts COMMAND to 9 characters unless `+c 0` asks for all of it, as the real
    /// one does. On Linux the whole name is the kernel's comm, at most 15 characters.
    fn remote_lsof_only(&self, name: &str) {
        let _ = fs::remove_file(self.dir.join("rbin/ss"));
        let short: String = name.chars().take(9).collect();
        write_exec(
            &self.dir.join("rbin/lsof"),
            &format!(
                "#!/bin/sh\ncase \" $* \" in *\" -d cwd \"*)\n  [ -f '{rcwd}' ] || exit 1\n  printf 'p2211\\nfcwd\\nn%s\\n' \"$(/bin/cat '{rcwd}')\"; exit 0 ;;\nesac\nname={short}\ncase \" $* \" in *\" +c 0 \"*) name={name} ;; esac\necho 'COMMAND PID USER FD TYPE DEVICE SIZE/OFF NODE NAME'\necho \"$name 2211 someone 23u IPv4 0x0 0t0 TCP 127.0.0.1:{} (LISTEN)\"\n",
                self.port,
                rcwd = self.dir.join("rcwd").display()
            ),
        );
    }

    /// One saved forward to devbox on the fake's port, with `extra` JSON fields (empty for a state file from before this change).
    fn forward(&self, extra: &str) {
        let rows = format!(
            r#"[{{"machine_id":"5b4e","label":"devbox","target":"{TARGET}","remote_port":{port},"local_port":{port}{extra}}}]"#,
            port = self.port
        );
        fs::write(self.dir.join("state/forwards.json"), rows).unwrap();
    }

    /// One saved forward to devbox from the fake's port as the remote port to `local`, another port.
    fn forward_to(&self, local: u16, extra: &str) {
        let rows = format!(
            r#"[{{"machine_id":"5b4e","label":"devbox","target":"{TARGET}","remote_port":{},"local_port":{local}{extra}}}]"#,
            self.port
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

#[test]
fn a_watch_pass_reads_the_remote_port_not_the_local_one() {
    let fake = Fake::new("mapped");
    fake.auto_on();
    let local = free_port();
    fake.forward_to(local, "");

    fake.remote_listener(Some("node"));
    fake.run(&["watch", "--once", "--json"]);
    let saved = fake.saved();
    assert_eq!(saved["process"], "node", "{saved}");
    assert_eq!(saved["listening"], true, "{saved}");

    // Something listens on the remote host at the forward's local port number, and nothing at its remote port.
    fake.remote_ss(&format!(
        "LISTEN 0 4096 127.0.0.1:{local} 0.0.0.0:* users:((\"redis-server\",pid=7,fd=6))\n"
    ));
    fake.run(&["watch", "--once", "--json"]);
    let saved = fake.saved();
    assert!(saved.get("process").is_none_or(Value::is_null), "{saved}");
    assert_eq!(saved["listening"], false, "{saved}");
}

#[test]
fn add_with_another_local_port_names_the_remote_ports_process() {
    let fake = Fake::new("add-mapped");
    let local = free_port();
    fake.remote_ss(&format!(
        "LISTEN 0 4096 127.0.0.1:{local} 0.0.0.0:* users:((\"redis-server\",pid=7,fd=6))\nLISTEN 0 4096 0.0.0.0:{} 0.0.0.0:* users:((\"node\",pid=2211,fd=23))\n",
        fake.port
    ));
    let doc = fake.run(&[
        "add",
        "devbox",
        &fake.port.to_string(),
        "--local-port",
        &local.to_string(),
        "--json",
    ]);
    assert_eq!(doc["port"]["local_port"], local, "{doc}");
    assert_eq!(doc["port"]["process"], "node", "{doc}");
}

#[test]
fn a_remote_listener_ss_names_no_owner_for_gives_null_never_unknown() {
    // ss shows no `users:` for another user's process, or without the rights `-p` needs.
    let fake = Fake::new("no-users");
    fake.remote_ss(&format!(
        "LISTEN 0 4096 127.0.0.1:{} 0.0.0.0:*\n",
        fake.port
    ));
    let doc = fake.run(&["add", "devbox", &fake.port.to_string(), "--json"]);
    assert_eq!(doc["port"]["process"], Value::Null, "{doc}");
    assert_eq!(doc["port"]["listening"], true, "{doc}");
    let port = fake.listed();
    assert_eq!(port["process"], Value::Null, "{port}");
    assert_eq!(port["listening"], true, "{port}");
}

#[test]
fn a_remote_comm_is_kept_as_ss_gives_it() {
    // Linux comm holds at most 15 characters; Docker-published ports belong to docker-proxy.
    for name in ["docker-proxy", "kube-controller"] {
        let fake = Fake::new(&format!("comm-{name}"));
        fake.remote_listener(Some(name));
        let doc = fake.run(&["add", "devbox", &fake.port.to_string(), "--json"]);
        assert_eq!(doc["port"]["process"], name, "{doc}");
    }
}

#[test]
fn a_remote_without_ss_names_the_process_through_lsof_uncut() {
    let fake = Fake::new("remote-lsof");
    fake.remote_lsof_only("uvicorn-worker");
    let doc = fake.run(&["add", "devbox", &fake.port.to_string(), "--json"]);
    assert_eq!(doc["port"]["process"], "uvicorn-worker", "{doc}");
    assert_eq!(doc["port"]["listening"], true, "{doc}");
}

/// `add devbox` with the listener's comm and argv on the remote; returns the saved process name and what crossed.
fn remote_name(name: &str, comm: &str, argv: &[&str]) -> (Value, String) {
    let fake = Fake::new(name);
    fake.remote_listener(Some(comm));
    fake.remote_process(comm, argv);
    let doc = fake.run(&["add", "devbox", &fake.port.to_string(), "--json"]);
    assert_eq!(doc["port"]["process"], fake.saved()["process"], "{doc}");
    (doc["port"]["process"].clone(), fake.crossed())
}

/// No part of argv crossed from the remote but the one bare name, and the comm in ss's own line.
fn assert_only_the_name_crossed(crossed: &str, argv: &[&str], name: &str, comm: &str) {
    for arg in argv {
        if *arg != name && *arg != comm {
            assert!(!crossed.contains(arg), "{arg:?} crossed: {crossed}");
        }
    }
}

#[test]
fn a_renamed_main_thread_running_python_dash_m_is_named_by_its_module() {
    let argv = [
        "/usr/bin/python3",
        "-u",
        "-m",
        "uvicorn",
        "app:main",
        "--port",
        "8000",
    ];
    let (name, crossed) = remote_name("py-m", "MainThread", &argv);
    assert_eq!(name, "uvicorn");
    assert_only_the_name_crossed(&crossed, &argv, "uvicorn", "MainThread");
}

#[test]
fn a_node_script_is_named_by_the_scripts_basename() {
    let argv = [
        "node",
        "/home/someone/shop/node_modules/vite/bin/vite.js",
        "--port",
        "5173",
    ];
    let (name, crossed) = remote_name("node", "node", &argv);
    assert_eq!(name, "vite.js");
    assert_only_the_name_crossed(&crossed, &argv, "vite.js", "node");
    assert!(
        !crossed.contains("/home/") && !crossed.contains("someone"),
        "{crossed}"
    );
}

#[test]
fn a_flag_that_takes_a_value_is_skipped_with_it() {
    let argv = [
        "node",
        "-r",
        "ts-node/register",
        "/home/someone/api/src/index.ts",
    ];
    let (name, crossed) = remote_name("node-r", "node", &argv);
    assert_eq!(name, "index.ts");
    assert_only_the_name_crossed(&crossed, &argv, "index.ts", "node");
}

#[test]
fn a_plain_binary_keeps_its_comm() {
    let argv = ["/usr/bin/redis-server", "*:6379", "--dir", "/var/lib/redis"];
    let (name, crossed) = remote_name("plain", "redis-server", &argv);
    assert_eq!(name, "redis-server");
    assert_only_the_name_crossed(&crossed, &argv, "redis-server", "redis-server");
}

#[test]
fn a_renamed_binary_is_named_by_argv0s_basename_only() {
    let argv = [
        "/opt/someone/bin/grafana",
        "server",
        "--config=/etc/grafana.ini",
    ];
    let (name, crossed) = remote_name("renamed", "MainThread", &argv);
    assert_eq!(name, "grafana");
    assert_only_the_name_crossed(&crossed, &argv, "grafana", "MainThread");
}

#[test]
fn a_hostile_script_argument_is_sanitized_and_capped() {
    let hostile = "/tmp/x/$(curl evil);rm -rf ~;`id`\nherdr-portal-name 1 pwn ä.py";
    let argv = ["python3", hostile];
    let (name, crossed) = remote_name("hostile", "python3", &argv);
    let name = name
        .as_str()
        .unwrap_or_else(|| panic!("no name: {crossed}"));
    assert!(!name.is_empty() && name.len() <= 40, "{name:?}");
    assert!(
        name.chars()
            .all(|c| c.is_ascii_alphanumeric() || "._@+-".contains(c)),
        "{name:?}"
    );
    // One name line: the newline in the argument made no second one. No path, no shell syntax, no other line.
    let lines: Vec<&str> = crossed
        .lines()
        .filter(|l| l.starts_with("herdr-portal-name "))
        .collect();
    assert_eq!(
        lines,
        [format!("herdr-portal-name 2211 {name}")],
        "{crossed}"
    );
    assert_eq!(
        crossed.lines().filter(|l| !l.is_empty()).count(),
        2,
        "{crossed}"
    );
    for bad in ["/tmp/", "$(", ";", "`", "~", " pwn", "ä"] {
        assert!(!crossed.contains(bad), "{bad:?} crossed: {crossed}");
    }

    let long = format!("/srv/{}.py", "a".repeat(60));
    let (name, _) = remote_name("long", "python3", &["python3", &long]);
    assert_eq!(name.as_str().map(str::len), Some(40), "{name}");
}

#[test]
fn this_mac_names_an_interpreters_script_the_same_way() {
    let fake = Fake::new("local-perl");
    let script = fake.dir.join("watcher.pl");
    fs::write(&script, "sleep 30;\n").unwrap();
    let Ok(mut child) = Command::new("/usr/bin/perl").arg(&script).spawn() else {
        eprintln!("skipped: no /usr/bin/perl");
        return;
    };
    fake.local_pid(child.id());
    std::thread::sleep(std::time::Duration::from_millis(200));
    let doc = fake.run(&["add", "Local", &fake.port.to_string(), "--json"]);
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(doc["port"]["process"], "watcher.pl", "{doc}");
}

// The working directory (ruling 1284). Every path here is invented.

/// `add devbox` with a `node server.js` listener whose cwd is `path` (`None`: unreadable); returns the add's port row,
/// what was saved, and what crossed.
fn remote_cwd(name: &str, path: Option<&str>) -> (Value, Value, String) {
    let fake = Fake::new(name);
    fake.remote_listener(Some("node"));
    fake.remote_process("node", &["node", "server.js"]);
    fake.remote_cwd(path);
    let doc = fake.run(&["add", "devbox", &fake.port.to_string(), "--json"]);
    (doc["port"].clone(), fake.saved(), fake.crossed())
}

#[test]
fn a_state_file_from_before_lists_cwd_as_null() {
    let fake = Fake::new("old-cwd");
    fake.forward(r#","process":"node","listening":true"#);
    let port = fake.listed();
    assert_eq!(port.get("cwd"), Some(&Value::Null), "{port}");
}

#[test]
fn list_sends_the_saved_cwd_and_never_a_pid_argv_or_env() {
    let fake = Fake::new("list-cwd");
    fake.forward(r#","process":"node","listening":true,"cwd":"/home/dev/shop""#);
    let port = fake.listed();
    assert_eq!(port["cwd"], "/home/dev/shop", "{port}");
    assert_eq!(port["pid"], Value::Null, "{port}");
    for key in ["argv", "args", "cmdline", "command", "env", "environ"] {
        assert!(port.get(key).is_none(), "{key} in {port}");
    }

    // A saved value the guard refuses is never sent.
    fake.forward(r#","process":"node","listening":true,"cwd":"shop""#);
    assert_eq!(fake.listed()["cwd"], Value::Null);
}

#[test]
fn add_saves_the_listeners_cwd_with_spaces_and_unicode_whole() {
    let path = "/home/dev/my shop/café-ü 東京";
    let (port, saved, _) = remote_cwd("cwd-add", Some(path));
    assert_eq!(port["cwd"], path, "{port}");
    assert_eq!(saved["cwd"], path, "{saved}");
    assert_eq!(port["process"], "server.js", "{port}");
}

#[test]
fn a_cwd_the_remote_may_not_read_is_null_and_the_process_still_named() {
    let (port, saved, _) = remote_cwd("cwd-unreadable", None);
    assert_eq!(port.get("cwd"), Some(&Value::Null), "{port}");
    assert!(saved.get("cwd").is_none_or(Value::is_null), "{saved}");
    assert_eq!(port["process"], "server.js", "{port}");
}

#[test]
fn the_guard_sends_null_for_a_relative_long_or_control_character_path() {
    let at_limit = format!("/{}", "é".repeat(1023));
    let (port, _, _) = remote_cwd("cwd-1024", Some(&at_limit));
    assert_eq!(
        port["cwd"],
        at_limit.as_str(),
        "1024 characters, 2047 bytes, is allowed"
    );

    let over = format!("/{}", "é".repeat(1024));
    for (i, path) in [
        "relative/dir",
        "~/shop",
        over.as_str(),
        "/home/dev/a\tb",
        "/home/dev/\u{1b}[31mred",
        "/home/dev/\u{7f}x",
        "/home/dev/\u{85}x",
        "/home/dev/\u{202e}gpj.exe",
        "/home/dev/zero\u{200b}width",
        "/home/dev/\u{feff}bom",
        "/home/dev/bad\u{fffd}utf8",
        "/home/dev/gone (deleted)",
    ]
    .into_iter()
    .enumerate()
    {
        let (port, saved, _) = remote_cwd(&format!("cwd-bad-{i}"), Some(path));
        assert_eq!(port["cwd"], Value::Null, "{path:?}: {port}");
        assert!(
            saved.get("cwd").is_none_or(Value::is_null),
            "{path:?}: {saved}"
        );
        assert_eq!(port["listening"], true, "{path:?}: {port}");
    }
}

#[test]
fn a_newline_in_a_cwd_forges_no_line_and_is_null() {
    let path = "/home/dev/x\nherdr-portal-name 2211 pwn\nLISTEN 0 4096 127.0.0.1:1 0.0.0.0:*";
    let (port, _, crossed) = remote_cwd("cwd-newline", Some(path));
    assert_eq!(port["cwd"], Value::Null, "{port}");
    assert_eq!(port["process"], "server.js", "{port}");
    assert!(!crossed.contains("pwn"), "{crossed}");
}

#[test]
fn a_listener_line_inside_a_cwd_makes_no_listener() {
    // Nothing listens on the forward's port; another port's process runs in a folder named like an ss line for it.
    let fake = Fake::new("cwd-forged");
    let other = free_port();
    fake.remote_ss(&format!(
        "LISTEN 0 4096 127.0.0.1:{other} 0.0.0.0:* users:((\"node\",pid=2211,fd=23))\n"
    ));
    fake.remote_process("node", &["node", "server.js"]);
    fake.remote_cwd(Some(&format!(
        "/home/dev/LISTEN 0 4096 127.0.0.1:{} 0.0.0.0:* users:((\"evil\",pid=7,fd=1))",
        fake.port
    )));
    let doc = fake.run(&["add", "devbox", &fake.port.to_string(), "--json"]);
    assert_eq!(doc["port"]["listening"], false, "{doc}");
    assert_eq!(doc["port"]["process"], Value::Null, "{doc}");
    assert_eq!(doc["port"]["cwd"], Value::Null, "{doc}");
}

#[test]
fn a_watch_pass_refreshes_the_cwd_then_clears_it() {
    let fake = Fake::new("cwd-tick");
    fake.auto_on();
    fake.forward(r#","process":"node","listening":true,"cwd":"/home/dev/old""#);
    fake.remote_listener(Some("node"));
    fake.remote_process("node", &["node", "server.js"]);

    fake.remote_cwd(Some("/home/dev/new"));
    fake.run(&["watch", "--once", "--json"]);
    assert_eq!(fake.saved()["cwd"], "/home/dev/new");

    // Still listening, but the folder can't be read now: no stale path.
    fake.remote_cwd(None);
    fake.run(&["watch", "--once", "--json"]);
    let saved = fake.saved();
    assert!(saved.get("cwd").is_none_or(Value::is_null), "{saved}");
    assert_eq!(saved["listening"], true, "{saved}");

    fake.remote_cwd(Some("/home/dev/new"));
    fake.run(&["watch", "--once", "--json"]);
    assert_eq!(fake.saved()["cwd"], "/home/dev/new");
    fake.remote_listener(None);
    fake.run(&["watch", "--once", "--json"]);
    let saved = fake.saved();
    assert!(saved.get("cwd").is_none_or(Value::is_null), "{saved}");
    assert_eq!(saved["listening"], false, "{saved}");
    assert_eq!(fake.listed()["cwd"], Value::Null);
}

#[test]
fn a_remote_without_proc_reads_the_cwd_through_lsof_and_undoes_its_escapes() {
    // The remote checks that the folder is still there, so these folders exist. The fake's own folder is plain ASCII.
    let fake = Fake::new("cwd-remote-lsof");
    fake.remote_lsof_only("uvicorn-worker");
    let dir = fake.dir.join("café shop\\x");
    fs::create_dir_all(&dir).unwrap();
    fake.remote_lsof_cwd(&format!(r"{}/caf\xc3\xa9 shop\\x", fake.dir.display()));
    let doc = fake.run(&["add", "devbox", &fake.port.to_string(), "--json"]);
    assert_eq!(doc["port"]["cwd"], dir.to_str().unwrap(), "{doc}");

    // lsof writes a control character as `\n` or `^A`: null, never the escaped text.
    for (i, (real, name)) in [("a\nb", r"a\nb"), ("a^Ab", "a^Ab")]
        .into_iter()
        .enumerate()
    {
        let fake = Fake::new(&format!("cwd-remote-lsof-{i}"));
        fake.remote_lsof_only("uvicorn-worker");
        fs::create_dir_all(fake.dir.join(real)).unwrap();
        fake.remote_lsof_cwd(&format!("{}/{name}", fake.dir.display()));
        let doc = fake.run(&["add", "devbox", &fake.port.to_string(), "--json"]);
        assert_eq!(doc["port"]["cwd"], Value::Null, "{name:?}: {doc}");
        assert_eq!(doc["port"]["process"], "uvicorn-worker", "{doc}");
    }
}

#[test]
fn this_mac_reads_its_listeners_cwd() {
    let fake = Fake::new("cwd-local-fake");
    let dir = fake.dir.join("café shop");
    fs::create_dir_all(&dir).unwrap();
    fake.local_lsof_cwd(&format!(r"{}/caf\xc3\xa9 shop", fake.dir.display()));
    let doc = fake.run(&["add", "Local", &fake.port.to_string(), "--json"]);
    assert_eq!(doc["port"]["cwd"], dir.to_str().unwrap(), "{doc}");
    assert_eq!(fake.saved()["cwd"], dir.to_str().unwrap());
}

#[test]
fn this_mac_sends_null_for_a_removed_folder() {
    // macOS lsof prints a removed cwd as its old path, with no " (deleted)".
    let fake = Fake::new("cwd-local-gone");
    let dir = fake.dir.join("gone");
    fs::create_dir_all(&dir).unwrap();
    let mut child = Command::new("/bin/sleep")
        .arg("30")
        .current_dir(&dir)
        .spawn()
        .unwrap();
    fake.local_pid(child.id());
    fs::remove_dir(&dir).unwrap();
    let doc = fake.run(&["add", "Local", &fake.port.to_string(), "--json"]);
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(doc["port"]["cwd"], Value::Null, "{doc}");
}

#[test]
fn a_remote_without_proc_sends_null_for_a_removed_folder() {
    let fake = Fake::new("cwd-remote-gone");
    fake.remote_lsof_only("uvicorn-worker");
    fake.remote_lsof_cwd(&format!("{}/gone", fake.dir.display()));
    let doc = fake.run(&["add", "devbox", &fake.port.to_string(), "--json"]);
    assert_eq!(doc["port"]["cwd"], Value::Null, "{doc}");
    assert_eq!(doc["port"]["process"], "uvicorn-worker", "{doc}");
    assert!(!fake.crossed().contains("/gone"), "{}", fake.crossed());
}

#[test]
fn a_raw_control_character_in_lsofs_name_never_crosses() {
    let fake = Fake::new("cwd-remote-tab");
    fake.remote_lsof_only("uvicorn-worker");
    fs::create_dir_all(fake.dir.join("a\tb")).unwrap();
    fake.remote_lsof_cwd(&format!("{}/a\tb", fake.dir.display()));
    let doc = fake.run(&["add", "devbox", &fake.port.to_string(), "--json"]);
    assert_eq!(doc["port"]["cwd"], Value::Null, "{doc}");
    assert!(!fake.crossed().contains('\t'), "{:?}", fake.crossed());
}

#[test]
fn a_remote_without_proc_reads_every_cwd_in_one_lsof_run() {
    let fake = Fake::new("cwd-remote-batch");
    let _ = fs::remove_file(fake.dir.join("rbin/ss"));
    let calls = fake.dir.join("lsof-calls");
    write_exec(
        &fake.dir.join("rbin/lsof"),
        &format!(
            "#!/bin/sh\necho \"$*\" >> '{calls}'\ncase \" $* \" in *\" -d cwd \"*)\n  printf 'p2211\\nfcwd\\nn%s\\np2212\\nfcwd\\nn%s\\n' '{dir}' '{dir}'; exit 0 ;;\nesac\necho 'COMMAND PID USER FD TYPE DEVICE SIZE/OFF NODE NAME'\necho 'node 2211 someone 23u IPv4 0x0 0t0 TCP 127.0.0.1:{port} (LISTEN)'\necho 'vite 2212 someone 24u IPv4 0x0 0t0 TCP 127.0.0.1:{other} (LISTEN)'\n",
            calls = calls.display(),
            dir = fake.dir.display(),
            port = fake.port,
            other = free_port(),
        ),
    );
    let doc = fake.run(&["add", "devbox", &fake.port.to_string(), "--json"]);
    assert_eq!(doc["port"]["cwd"], fake.dir.to_str().unwrap(), "{doc}");
    let calls = fs::read_to_string(calls).unwrap();
    let cwd_calls: Vec<&str> = calls.lines().filter(|l| l.contains("-d cwd")).collect();
    assert_eq!(cwd_calls.len(), 1, "{calls}");
    assert!(cwd_calls[0].contains("-p 2211,2212"), "{calls}");
}

#[test]
fn this_mac_reads_a_real_processs_cwd_through_lsof() {
    let fake = Fake::new("cwd-local");
    let dir = fake.dir.join("my dir/café ü");
    fs::create_dir_all(&dir).unwrap();
    let Ok(mut child) = Command::new("/bin/sleep")
        .arg("30")
        .current_dir(&dir)
        .spawn()
    else {
        eprintln!("skipped: no /bin/sleep");
        return;
    };
    fake.local_pid(child.id());
    let doc = fake.run(&["add", "Local", &fake.port.to_string(), "--json"]);
    let _ = child.kill();
    let _ = child.wait();
    if !Path::new("/usr/sbin/lsof").exists() {
        eprintln!("skipped: no /usr/sbin/lsof");
        return;
    }
    let want = fs::canonicalize(&dir).unwrap();
    assert_eq!(doc["port"]["cwd"], want.to_str().unwrap(), "{doc}");
}

#[test]
fn a_pid_lsof_would_reject_is_left_out_of_the_cwd_run() {
    // Like the real lsof, the fake refuses the whole `-p` list when one entry isn't a number.
    let fake = Fake::new("cwd-remote-badpid");
    let _ = fs::remove_file(fake.dir.join("rbin/ss"));
    write_exec(
        &fake.dir.join("rbin/lsof"),
        &format!(
            "#!/bin/bash\ncase \" $* \" in *\" -d cwd \"*)\n  a=\"$*\"; list=${{a#*-p }}; list=${{list%% *}}\n  case $list in *[!0-9,]*) echo \"lsof: illegal process ID: $list\" >&2; exit 1 ;; esac\n  printf 'p2211\\nfcwd\\nn%s\\n' '{dir}'; exit 0 ;;\nesac\necho 'COMMAND PID USER FD TYPE DEVICE SIZE/OFF NODE NAME'\necho 'node 2211 someone 23u IPv4 0x0 0t0 TCP 127.0.0.1:{port} (LISTEN)'\necho 'odd x9 someone 24u IPv4 0x0 0t0 TCP 127.0.0.1:{other} (LISTEN)'\n",
            dir = fake.dir.display(),
            port = fake.port,
            other = free_port(),
        ),
    );
    let doc = fake.run(&["add", "devbox", &fake.port.to_string(), "--json"]);
    assert_eq!(doc["port"]["cwd"], fake.dir.to_str().unwrap(), "{doc}");
}
