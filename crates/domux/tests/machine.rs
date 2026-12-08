//! `domux link` and `domux machine` end to end (decision 0069). `domux link` is the command ssh
//! runs on a machine: it starts the server when none is running and then carries the link between
//! its stdio and the socket. `domux machine` runs on the local machine and reaches the machine
//! through a fake ssh, a shell script that runs `domux link` against a second scratch server.
//! Nothing here runs ssh or touches a real server's state directory.

use domux_core::machine::wire::{encode, Decoded, FromLocal, FromMachine, LinkDecoder, LinkHello};
use domux_core::machine::{install_line, ssh_args};
use domux_core::text::projects_phrase;
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use serde_json::Value;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

struct Scratch {
    _dir: tempfile::TempDir,
    root: PathBuf,
    socket: PathBuf,
    state: PathBuf,
    config: PathBuf,
}

impl Scratch {
    fn new() -> Scratch {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let config = root.join("domux.toml");
        // A shell with no rc files, so the test does not wait on the machine's own.
        std::fs::write(&config, "[terminal]\nshell = \"/bin/sh\"\n").unwrap();
        std::fs::create_dir_all(root.join("proj")).unwrap();
        Scratch {
            socket: root.join("domux.sock"),
            state: root.join("state"),
            config,
            root,
            _dir: dir,
        }
    }

    fn cli(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_domux"));
        c.env("DOMUX_SOCKET", &self.socket)
            .env("DOMUX_STATE_DIR", &self.state)
            .env("DOMUX_CONFIG_FILE", &self.config)
            .env_remove("DOMUX_TAB")
            .env_remove("DOMUX_PANE")
            .env_remove("DOMUX_WORKSPACE")
            .env_remove("TMUX")
            .current_dir(self.root.join("proj"));
        c
    }

    async fn run(&self, args: &[&str]) -> std::process::Output {
        self.run_with(args, &[]).await
    }

    /// Runs one command with `env` added to its environment.
    async fn run_with(&self, args: &[&str], env: &[(&str, &str)]) -> std::process::Output {
        let mut command = self.cli();
        command.args(args).envs(env.iter().copied());
        tokio::time::timeout(Duration::from_secs(90), command.output())
            .await
            .unwrap_or_else(|_| panic!("domux {args:?} did not finish"))
            .unwrap()
    }
}

impl Drop for Scratch {
    /// Stops the server whatever the test did, so no failure leaves one running on a socket in
    /// a deleted directory.
    fn drop(&mut self) {
        let _ = std::process::Command::new(env!("CARGO_BIN_EXE_domux"))
            .env("DOMUX_SOCKET", &self.socket)
            .env("DOMUX_STATE_DIR", &self.state)
            .env("DOMUX_CONFIG_FILE", &self.config)
            .args(["server", "stop"])
            .output();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn domux_link_starts_a_server_that_registers_nothing_and_answers_with_a_hello() {
    let s = Scratch::new();
    let mut child = s
        .cli()
        .arg("link")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    stdin
        .write_all(&encode(&FromLocal::Hello(LinkHello::ours())).unwrap())
        .await
        .unwrap();

    let mut decoder = LinkDecoder::default();
    let mut buf = vec![0u8; 64 * 1024];
    let first = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let Some(frame) = decoder.next::<FromMachine>().unwrap() {
                return frame;
            }
            let n = stdout.read(&mut buf).await.unwrap();
            assert!(n > 0, "domux link ended before it sent a frame");
            decoder.push(&buf[..n]);
        }
    })
    .await
    .expect("domux link sent a frame within 30 s");

    let Decoded::Message(FromMachine::Hello(hello)) = first else {
        panic!("the first frame was not a hello: {first:?}");
    };
    assert_eq!(hello, LinkHello::ours());
    let status = s.run(&["server", "status"]).await;
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    // ssh runs `link` in a home directory nobody chose, so the server it starts seeds nothing
    // there (decision 0072).
    let listed = s.run(&["project", "list"]).await;
    assert!(listed.status.success(), "{}", text(&listed.stderr));
    let projects: Vec<Value> = serde_json::from_slice(&listed.stdout).unwrap();
    assert!(
        projects.is_empty(),
        "the link's server registered {projects:?}"
    );

    // The end of stdin is the end of the link.
    drop(stdin);
    let out = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .expect("domux link ended after its stdin did")
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The host every `machine` test adds.
const HOST: &str = "devbox";

/// A local scratch server whose ssh is a fake that reaches `machine`, a second scratch server.
struct Machines {
    local: Scratch,
    machine: Scratch,
    /// Every ssh the fake ran: its arguments, then `|` and `DOMUX_BACKGROUND_RECONNECT`.
    log: PathBuf,
    /// Present while the fake fails as an ssh that cannot reach the host.
    down: PathBuf,
    ssh: PathBuf,
    /// The fake's settings, given to the local server and to every command.
    env: Vec<(String, String)>,
}

/// What the fake says when it cannot reach the host.
const SSH_REFUSED: &str = "ssh: connect to host devbox port 22: Connection refused";

impl Machines {
    /// Writes the fake ssh. It logs its arguments, says `$FAKE_SSH_SAY` on stderr, skips the
    /// options up to the host, and exits 127 for a command `$FAKE_SSH_MISSING` names, until an
    /// install has run. It runs the real binary as `link` against the machine scratch, and
    /// anything else is the install line, which it records as having run.
    fn new(env: &[(&str, &str)]) -> Machines {
        let local = Scratch::new();
        let machine = Scratch::new();
        let log = local.root.join("ssh.log");
        let down = local.root.join("down");
        let installed = local.root.join("installed");
        let ssh = local.root.join("fake-ssh");
        let script = format!(
            r#"#!/bin/sh
set -f
printf '%s | %s\n' "$*" "${{DOMUX_BACKGROUND_RECONNECT-}}" >> '{log}'
if [ -n "${{FAKE_SSH_SAY-}}" ]; then printf '%s\n' "$FAKE_SSH_SAY" >&2; fi
if [ -e '{down}' ]; then echo '{refused}' >&2; exit 255; fi
while [ $# -gt 0 ]; do
  case "$1" in
    -o) shift 2 ;;
    -*) shift ;;
    *) break ;;
  esac
done
shift
command=$1
shift
missing=${{FAKE_SSH_MISSING-}}
if [ -e '{installed}' ]; then missing=; fi
for m in $missing; do
  if [ "$m" = "$command" ]; then echo "sh: $command: command not found" >&2; exit 127; fi
done
if [ "$#" -eq 1 ] && [ "$1" = link ]; then
  cd '{proj}' || exit 1
  DOMUX_SOCKET='{socket}' DOMUX_STATE_DIR='{state}' DOMUX_CONFIG_FILE='{config}' exec '{bin}' link
fi
touch '{installed}'
echo "domux installed"
"#,
            log = log.display(),
            down = down.display(),
            refused = SSH_REFUSED,
            installed = installed.display(),
            proj = machine.root.join("proj").display(),
            socket = machine.socket.display(),
            state = machine.state.display(),
            config = machine.config.display(),
            bin = env!("CARGO_BIN_EXE_domux"),
        );
        std::fs::write(&ssh, script).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut all = vec![("DOMUX_SSH".to_string(), ssh.display().to_string())];
        all.extend(env.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        Machines {
            local,
            machine,
            log,
            down,
            ssh,
            env: all,
        }
    }

    /// Starts both servers. The local one reads the fake's settings now, as a real server
    /// reads its environment once.
    async fn start(env: &[(&str, &str)]) -> Machines {
        let r = Machines::new(env);
        let started = r.domux(&["server", "start"]).await;
        assert!(started.status.success(), "{}", text(&started.stderr));
        let started = r.machine.run(&["server", "start"]).await;
        assert!(started.status.success(), "{}", text(&started.stderr));
        r
    }

    /// Runs `domux` on the local machine with the fake's settings.
    async fn domux(&self, args: &[&str]) -> std::process::Output {
        self.domux_with(args, &[]).await
    }

    /// `domux` on the local machine with `extra` added to the fake's settings, which the
    /// local server does not see.
    async fn domux_with(&self, args: &[&str], extra: &[(&str, &str)]) -> std::process::Output {
        let mut env: Vec<(&str, &str)> = self
            .env
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        env.extend_from_slice(extra);
        self.local.run_with(args, &env).await
    }

    /// `machine list --json` on the local machine.
    async fn list(&self) -> Vec<Value> {
        let out = self.domux(&["machine", "list", "--json"]).await;
        assert!(out.status.success(), "{}", text(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap()
    }

    /// How many projects the machine server itself holds.
    async fn machine_projects(&self) -> usize {
        let out = self.machine.run(&["project", "list"]).await;
        assert!(out.status.success(), "{}", text(&out.stderr));
        let projects: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
        projects.len()
    }

    fn ssh_log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    /// One control API call on the local machine, which has to succeed.
    async fn api(&self, method: &str, params: Value) -> Value {
        let out = self.domux(&["api", method, &params.to_string()]).await;
        assert!(out.status.success(), "{method}: {}", text(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap()
    }

    /// The machine as `machine list --json` gives it, once it is `state`.
    async fn wait_for_state(&self, state: &str, within: Duration) -> Value {
        self.wait_for_machine(|r| r["state"] == state, within).await
    }

    /// The machine as `machine list --json` gives it, once `done` holds for it.
    async fn wait_for_machine(&self, done: impl Fn(&Value) -> bool, within: Duration) -> Value {
        let deadline = std::time::Instant::now() + within;
        loop {
            let listed = self.list().await;
            if listed.first().is_some_and(&done) {
                return listed[0].clone();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the machine never got there: {listed:?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// The machine's first workspace and the focused pane of its first tab, in the local ids the
    /// laptop gives them.
    async fn machine_place(&self) -> (String, String) {
        let projects = self.api("project.list", serde_json::json!({})).await;
        let project = projects
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["machine"] == HOST)
            .unwrap_or_else(|| panic!("no project of the machine on the laptop: {projects}"))["id"]
            .clone();
        let workspaces = self.api("workspace.list", serde_json::json!({})).await;
        let workspace = workspaces
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["project"] == project)
            .unwrap_or_else(|| panic!("no workspace of the machine on the laptop: {workspaces}"))
            ["id"]
            .as_str()
            .unwrap()
            .to_string();
        let tabs = self
            .api("tab.list", serde_json::json!({ "workspace": workspace }))
            .await;
        let pane = tabs[0]["focused"].as_str().unwrap().to_string();
        (workspace, pane)
    }

    /// The text of `pane` as the laptop reads it, once `done` holds for it.
    async fn read_until(&self, pane: &str, done: impl Fn(&str) -> bool) -> String {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let read = self
                .api("pane.read", serde_json::json!({ "pane": pane }))
                .await;
            let screen = read["text"].as_str().unwrap().to_string();
            if done(&screen) {
                return screen;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "pane {pane} never showed what the test waits for:\n{screen}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// `machine add`, which has to succeed.
    async fn add(&self) {
        let added = self.domux(&["machine", "add", HOST]).await;
        assert!(added.status.success(), "{}", text(&added.stderr));
    }
}

/// Whether `screen` has a line that is `line` and nothing else: what a command printed, as
/// against the command line that asked for it.
fn has_line(screen: &str, line: &str) -> bool {
    screen.lines().any(|l| l.trim_end() == line)
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn machine_add_records_a_machine_and_lists_it_live() {
    let r = Machines::start(&[]).await;

    let added = r.domux(&["machine", "add", HOST]).await;

    assert!(added.status.success(), "{}", text(&added.stderr));
    let n = r.machine_projects().await;
    assert!(n > 0, "the machine server holds its own project");
    assert!(
        text(&added.stderr).contains(&format!("Added devbox: {}", projects_phrase(n))),
        "{}",
        text(&added.stderr)
    );
    let rows = r.domux(&["machine", "list"]).await;
    assert_eq!(
        text(&rows.stdout),
        format!("devbox  live  {}\n", projects_phrase(n))
    );
    let listed = r.list().await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["host"], HOST);
    assert_eq!(listed[0]["command"], "domux");
    assert_eq!(listed[0]["state"], "live");
    assert_eq!(listed[0]["projects"], n);
}

#[tokio::test(flavor = "multi_thread")]
async fn machine_add_prints_what_ssh_prints() {
    let r = Machines::start(&[("FAKE_SSH_SAY", "Starting devbox...")]).await;

    let added = r.domux(&["machine", "add", HOST]).await;

    assert!(added.status.success(), "{}", text(&added.stderr));
    assert!(
        text(&added.stderr).contains("Starting devbox...\n"),
        "{}",
        text(&added.stderr)
    );
}

/// `machine add` is a foreground attempt, so a variable left in the shell that runs it does
/// not reach ssh, and a ProxyCommand that honours it still wakes the machine.
#[tokio::test(flavor = "multi_thread")]
async fn machine_add_runs_ssh_without_the_background_variable() {
    let r = Machines::start(&[("DOMUX_BACKGROUND_RECONNECT", "1")]).await;

    let added = r.domux(&["machine", "add", HOST]).await;

    assert!(added.status.success(), "{}", text(&added.stderr));
    let log = r.ssh_log();
    let lines: Vec<&str> = log.lines().collect();
    assert!(lines.len() >= 2, "the check and the server's link: {log}");
    for line in lines {
        assert!(
            line.ends_with("devbox domux link | "),
            "every ssh ran in the foreground: {log}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn machine_add_falls_back_to_the_install_directory() {
    let r = Machines::start(&[("FAKE_SSH_MISSING", "domux")]).await;

    let added = r.domux(&["machine", "add", HOST]).await;

    assert!(added.status.success(), "{}", text(&added.stderr));
    let listed = r.list().await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["command"], "~/.local/bin/domux");
    assert_eq!(listed[0]["state"], "live");
    assert!(
        r.ssh_log().contains("devbox ~/.local/bin/domux link"),
        "{}",
        r.ssh_log()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn machine_add_against_a_machine_without_domux_prints_the_pinned_install_line() {
    let r = Machines::start(&[("FAKE_SSH_MISSING", "domux ~/.local/bin/domux")]).await;

    let added = r.domux(&["machine", "add", HOST]).await;

    assert_eq!(added.status.code(), Some(1), "{}", text(&added.stderr));
    let ours = domux_core::VERSION;
    assert_eq!(
        text(&added.stdout),
        format!(
            "devbox has no domux this build can link to. This installs domux {ours} there:\n{}\n",
            install_line(ours)
        )
    );
    assert!(
        !r.ssh_log().contains("install.sh"),
        "nothing was installed without a yes: {}",
        r.ssh_log()
    );
    assert!(r.list().await.is_empty(), "nothing was recorded");
}

#[tokio::test(flavor = "multi_thread")]
async fn machine_add_installs_on_yes_and_then_adds_the_machine() {
    let r = Machines::start(&[("FAKE_SSH_MISSING", "domux ~/.local/bin/domux")]).await;
    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_domux"));
    cmd.args(["machine", "add", HOST]);
    cmd.cwd(r.local.root.join("proj"));
    cmd.env("DOMUX_SOCKET", &r.local.socket);
    cmd.env("DOMUX_STATE_DIR", &r.local.state);
    cmd.env("DOMUX_CONFIG_FILE", &r.local.config);
    cmd.env("DOMUX_SSH", &r.ssh);
    cmd.env("FAKE_SSH_MISSING", "domux ~/.local/bin/domux");
    for name in [
        "DOMUX_TAB",
        "DOMUX_PANE",
        "DOMUX_WORKSPACE",
        "TMUX",
        "DOMUX_BACKGROUND_RECONNECT",
    ] {
        cmd.env_remove(name);
    }

    let (output, status) = answer_in_a_pty(cmd, "Install it now? [y/N] ", b"y\r").await;

    assert!(status.success(), "{output}");
    assert!(output.contains("domux installed"), "{output}");
    let installs: Vec<String> = r
        .ssh_log()
        .lines()
        .filter(|l| l.contains("install.sh"))
        .map(str::to_string)
        .collect();
    assert_eq!(
        installs,
        [format!(
            "-T -- devbox {} | ",
            install_line(domux_core::VERSION)
        )],
        "the install ran once, in the foreground"
    );
    let listed = r.list().await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0]["state"], "live");
    assert!(output.contains("Added devbox:"), "{output}");
}

#[tokio::test(flavor = "multi_thread")]
async fn machine_add_against_an_unreachable_host_records_nothing() {
    let r = Machines::start(&[]).await;
    std::fs::write(&r.down, "").unwrap();

    let added = r.domux(&["machine", "add", HOST]).await;

    assert_eq!(added.status.code(), Some(1));
    assert!(
        text(&added.stderr).contains(SSH_REFUSED),
        "{}",
        text(&added.stderr)
    );
    assert!(r.list().await.is_empty(), "nothing was recorded");
}

/// Pre-flight ruling 6: the version sentence tells the user to run `machine add` on a host
/// already recorded, so that runs the checks again and connects rather than failing.
#[tokio::test(flavor = "multi_thread")]
async fn machine_add_on_a_recorded_host_connects_to_it() {
    let r = Machines::start(&[]).await;
    let first = r.domux(&["machine", "add", HOST]).await;
    assert!(first.status.success(), "{}", text(&first.stderr));

    let again = r.domux(&["machine", "add", HOST]).await;

    assert!(again.status.success(), "{}", text(&again.stderr));
    assert_eq!(text(&again.stderr), "devbox is live\n");
    assert_eq!(r.list().await.len(), 1);
}

/// The link runs the recorded command and nothing changes it, so a recorded host that now
/// answers only to the other command is not connected with a command that no longer works.
#[tokio::test(flavor = "multi_thread")]
async fn machine_add_on_a_recorded_host_that_answers_to_another_command_says_to_add_it_again() {
    let r = Machines::start(&[]).await;
    let first = r.domux(&["machine", "add", HOST]).await;
    assert!(first.status.success(), "{}", text(&first.stderr));

    let again = r
        .domux_with(&["machine", "add", HOST], &[("FAKE_SSH_MISSING", "domux")])
        .await;

    assert_eq!(again.status.code(), Some(1), "{}", text(&again.stderr));
    assert_eq!(
        text(&again.stderr),
        "sh: domux: command not found\n\
         devbox is recorded with domux, and ~/.local/bin/domux is the one that answers there now; \
         run domux machine remove devbox and then domux machine add devbox\n"
    );
    let listed = r.list().await;
    assert_eq!(listed[0]["command"], "domux", "the record is unchanged");
}

/// A machine's recorded with the install directory's binary still answers to it once `domux` is
/// on its `PATH` too: the recorded command is checked first, so `machine add` connects rather
/// than telling the user to add the machine again.
#[tokio::test(flavor = "multi_thread")]
async fn machine_add_on_a_host_recorded_with_the_fallback_connects_once_domux_is_on_path() {
    let r = Machines::start(&[]).await;
    let first = r
        .domux_with(&["machine", "add", HOST], &[("FAKE_SSH_MISSING", "domux")])
        .await;
    assert!(first.status.success(), "{}", text(&first.stderr));
    assert_eq!(r.list().await[0]["command"], "~/.local/bin/domux");

    let again = r.domux(&["machine", "add", HOST]).await;

    assert!(again.status.success(), "{}", text(&again.stderr));
    assert_eq!(text(&again.stderr), "devbox is live\n");
    assert_eq!(r.list().await[0]["command"], "~/.local/bin/domux");
}

#[tokio::test(flavor = "multi_thread")]
async fn machine_connect_says_the_machine_is_live() {
    let r = Machines::start(&[]).await;
    let added = r.domux(&["machine", "add", HOST]).await;
    assert!(added.status.success(), "{}", text(&added.stderr));

    let connected = r.domux(&["machine", "connect", HOST]).await;

    assert!(connected.status.success(), "{}", text(&connected.stderr));
    assert_eq!(text(&connected.stderr), "devbox is live\n");
    let unknown = r.domux(&["machine", "connect", "elsewhere"]).await;
    assert_eq!(unknown.status.code(), Some(1));
    assert_eq!(
        text(&unknown.stderr),
        "not_found: elsewhere is not a machine; add it with domux machine add elsewhere\n"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn machine_list_shows_the_last_line_under_a_down_machine() {
    let r = Machines::start(&[]).await;
    let added = r.domux(&["machine", "add", HOST]).await;
    assert!(added.status.success(), "{}", text(&added.stderr));
    let n = r.machine_projects().await;

    // The link ends with the machine server, and every attempt after it fails.
    std::fs::write(&r.down, "").unwrap();
    let stopped = r.machine.run(&["server", "stop"]).await;
    assert!(stopped.status.success(), "{}", text(&stopped.stderr));

    let want = format!("devbox  down  {}\n  {SSH_REFUSED}\n", projects_phrase(n));
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let rows = r.domux(&["machine", "list"]).await;
        if text(&rows.stdout) == want {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "machine list never showed the down machine: {:?}",
            text(&rows.stdout)
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn machine_remove_takes_the_machine_away() {
    let r = Machines::start(&[]).await;
    let added = r.domux(&["machine", "add", HOST]).await;
    assert!(added.status.success(), "{}", text(&added.stderr));

    let removed = r.domux(&["machine", "remove", HOST]).await;

    assert!(removed.status.success(), "{}", text(&removed.stderr));
    assert_eq!(text(&removed.stderr), "Removed devbox\n");
    assert!(r.list().await.is_empty());
    let rows = r.domux(&["machine", "list"]).await;
    assert!(rows.stdout.is_empty(), "{}", text(&rows.stdout));
}

/// Runs `cmd` on a real pty, types `answer` once `question` shows, and waits for it to exit.
/// Hands back everything it wrote and how it ended.
async fn answer_in_a_pty(
    cmd: CommandBuilder,
    question: &str,
    answer: &[u8],
) -> (String, portable_pty::ExitStatus) {
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 200,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut child = pair.slave.spawn_command(cmd).unwrap();
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().unwrap();
    let mut writer = pair.master.take_writer().unwrap();
    // The pty only reads on a blocking thread, so the test itself never blocks.
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut output = Vec::new();
    let mut answered = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let status = loop {
        while let Ok(chunk) = rx.try_recv() {
            output.extend(chunk);
        }
        if !answered && text(&output).contains(question) {
            writer.write_all(answer).unwrap();
            writer.flush().unwrap();
            answered = true;
        }
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the command did not finish:\n{}",
            text(&output)
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    // What it wrote last reaches the pty after it exits.
    let drain = std::time::Instant::now() + Duration::from_secs(1);
    while std::time::Instant::now() < drain {
        while let Ok(chunk) = rx.try_recv() {
            output.extend(chunk);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    (text(&output), status)
}

/// The id of the first pane on the machine scratch server.
async fn machine_pane(r: &Machines) -> String {
    let out = r.machine.run(&["api", "workspace.list"]).await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let workspaces: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let workspace = workspaces[0]["id"].as_str().unwrap().to_string();
    let params = serde_json::json!({ "workspace": workspace }).to_string();
    let out = r.machine.run(&["api", "tab.list", &params]).await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let tabs: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    tabs[0]["focused"].as_str().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn peek_on_the_laptop_shows_a_machine_agent_with_its_mark() {
    let r = Machines::start(&[]).await;
    let added = r.domux(&["machine", "add", HOST]).await;
    assert!(added.status.success(), "{}", text(&added.stderr));
    let pane = machine_pane(&r).await;
    let report = serde_json::json!({
        "pane": pane,
        "kind": "claude",
        "payload": {"hook_event_name": "SessionStart", "session_id": "r1"},
    })
    .to_string();
    let reported = r.machine.run(&["api", "agent.report", &report]).await;
    assert!(reported.status.success(), "{}", text(&reported.stderr));

    // The record reaches the laptop with the next tree.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let listed = loop {
        let out = r.domux(&["peek", "--json"]).await;
        assert!(out.status.success(), "{}", text(&out.stderr));
        let listed: Value = serde_json::from_slice(&out.stdout).unwrap();
        if listed["agents"].as_array().is_some_and(|a| !a.is_empty()) {
            break listed;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the machine's agent never reached the laptop"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(listed["agents"][0]["machine"], HOST, "{listed}");

    let out = r.domux(&["peek"]).await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let printed = text(&out.stdout);
    let lines: Vec<&str> = printed.lines().collect();
    assert!(lines[0].starts_with("• claude  "), "{printed}");
    assert!(lines[1].starts_with("  claude · "), "{printed}");
    assert!(lines[1].ends_with(")  \u{f0ac} devbox"), "{printed}");
    let there = r.machine.run(&["peek"]).await;
    assert!(
        !text(&there.stdout).contains('\u{f0ac}'),
        "the machine's own record takes no mark: {}",
        text(&there.stdout)
    );
}

/// Every ssh the link runs is the record's command line: the options, the host, the recorded
/// command and `link`. The first attempt is the user's and runs without
/// `DOMUX_BACKGROUND_RECONNECT`; the one the server makes by itself after the machine stops runs
/// with it set to 1.
#[tokio::test(flavor = "multi_thread")]
async fn the_link_runs_ssh_with_the_records_arguments() {
    let r = Machines::start(&[]).await;
    r.add().await;
    let args = ssh_args(HOST, "domux").join(" ");
    let foreground = format!("{args} | ");
    let log = r.ssh_log();
    let first: Vec<&str> = log.lines().collect();
    assert!(first.len() >= 2, "the check and the server's link: {log}");
    assert!(first.iter().all(|l| *l == foreground), "{log}");

    // The link ends with the machine server, and the server tries again by itself.
    let stopped = r.machine.run(&["server", "stop"]).await;
    assert!(stopped.status.success(), "{}", text(&stopped.stderr));

    let background = format!("{args} | 1");
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let log = loop {
        let log = r.ssh_log();
        if log.lines().count() > first.len() {
            break log;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the server never tried again: {log}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let retries: Vec<&str> = log.lines().skip(first.len()).collect();
    assert!(retries.iter().all(|l| *l == background), "{log}");
}

#[tokio::test(flavor = "multi_thread")]
async fn text_sent_to_a_machine_pane_comes_back_in_its_screen() {
    let r = Machines::start(&[]).await;
    r.add().await;
    let (_, pane) = r.machine_place().await;

    r.api(
        "pane.send_text",
        serde_json::json!({ "pane": pane, "text": "echo machine-ok\n" }),
    )
    .await;

    r.read_until(&pane, |screen| has_line(screen, "machine-ok"))
        .await;
    // The shell that printed it is the machine's.
    let theirs = machine_pane(&r).await;
    let params = serde_json::json!({ "pane": theirs }).to_string();
    let read = r.machine.run(&["api", "pane.read", &params]).await;
    assert!(read.status.success(), "{}", text(&read.stderr));
    let read: Value = serde_json::from_slice(&read.stdout).unwrap();
    assert!(
        has_line(read["text"].as_str().unwrap(), "machine-ok"),
        "{read}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tab_made_on_the_laptop_appears_on_the_machine() {
    let r = Machines::start(&[]).await;
    r.add().await;
    let (workspace, _) = r.machine_place().await;

    r.api(
        "tab.create",
        serde_json::json!({ "workspace": workspace, "name": "made-here" }),
    )
    .await;

    let out = r.machine.run(&["api", "workspace.list"]).await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let theirs: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let params = serde_json::json!({ "workspace": theirs[0]["id"] }).to_string();
    let out = r.machine.run(&["api", "tab.list", &params]).await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let tabs: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(tabs.len(), 2, "{tabs:?}");
    assert_eq!(tabs[1]["name"], "made-here", "{tabs:?}");
    // The reply follows the tree that holds the change, so the copy has it already.
    let ours = r
        .api("tab.list", serde_json::json!({ "workspace": workspace }))
        .await;
    assert_eq!(ours.as_array().unwrap().len(), 2, "{ours}");
    assert_eq!(ours[1]["name"], "made-here", "{ours}");
}

/// `project add host:path` on the laptop registers the folder on the machine, which reads a
/// relative path against its own home, as scp does (decision 0072).
#[tokio::test(flavor = "multi_thread")]
async fn project_add_with_a_host_registers_the_folder_on_the_machine() {
    let r = Machines::new(&[]);
    let home = r.machine.root.join("home");
    std::fs::create_dir_all(home.join("code/app")).unwrap();
    let started = r.domux(&["server", "start"]).await;
    assert!(started.status.success(), "{}", text(&started.stderr));
    let started = r
        .machine
        .run_with(&["server", "start"], &[("HOME", home.to_str().unwrap())])
        .await;
    assert!(started.status.success(), "{}", text(&started.stderr));
    r.add().await;
    let before = r.machine_projects().await;

    let out = r
        .domux(&["project", "add", &format!("{HOST}:code/app")])
        .await;

    assert!(out.status.success(), "{}", text(&out.stderr));
    let added: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        added["root"],
        home.join("code/app").display().to_string(),
        "{added}"
    );
    assert_eq!(r.machine_projects().await, before + 1);
    let ours = r.api("project.list", serde_json::json!({})).await;
    assert!(
        ours.as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == added["project"] && p["machine"] == HOST),
        "{ours}"
    );
}

/// `domux link` starts a machine server that is not running, so the fake ssh is what keeps the
/// machine down here: while the flag file is there it fails as an ssh that cannot reach the host.
#[tokio::test(flavor = "multi_thread")]
async fn a_machine_server_that_stops_is_down_and_comes_back_live() {
    let r = Machines::start(&[]).await;
    r.add().await;
    std::fs::write(&r.down, "").unwrap();
    let stopped = r.machine.run(&["server", "stop"]).await;
    assert!(stopped.status.success(), "{}", text(&stopped.stderr));

    // Down at once, and the reason once the first attempt after it has failed.
    r.wait_for_machine(
        |r| r["state"] == "down" && r["last_line"] == SSH_REFUSED,
        Duration::from_secs(20),
    )
    .await;

    std::fs::remove_file(&r.down).unwrap();
    // The retries run 2 s, 4 s, 8 s and on, so the next one comes within this.
    let live = r.wait_for_state("live", Duration::from_secs(30)).await;
    assert_eq!(live["projects"], 1, "{live}");
    let (_, pane) = r.machine_place().await;
    r.api(
        "pane.send_text",
        serde_json::json!({ "pane": pane, "text": "echo back-again\n" }),
    )
    .await;
    r.read_until(&pane, |screen| has_line(screen, "back-again"))
        .await;
}

/// `domux server upgrade` drops the link with the old process, and the new one connects it
/// again by itself.
#[tokio::test(flavor = "multi_thread")]
async fn a_local_upgrade_connects_the_link_again() {
    let r = Machines::start(&[]).await;
    r.add().await;
    let before = r.ssh_log().lines().count();

    let upgraded = r.domux(&["server", "upgrade"]).await;

    assert!(upgraded.status.success(), "{}", text(&upgraded.stderr));
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while r.ssh_log().lines().count() == before {
        assert!(
            std::time::Instant::now() < deadline,
            "the upgraded server never ran ssh: {}",
            r.ssh_log()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    r.wait_for_state("live", Duration::from_secs(20)).await;
    let (_, pane) = r.machine_place().await;
    r.api(
        "pane.send_text",
        serde_json::json!({ "pane": pane, "text": "echo after-upgrade\n" }),
    )
    .await;
    r.read_until(&pane, |screen| has_line(screen, "after-upgrade"))
        .await;
}

/// A key typed into a machine's pane on the laptop is input on the machine, so the machine's
/// `last_input_at` moves from null to a time. `pane.send_text` is not input, so the test types
/// through an attached client on a real pty.
#[tokio::test(flavor = "multi_thread")]
async fn server_status_json_on_the_machine_reports_input_from_the_link() {
    let r = Machines::start(&[]).await;
    r.add().await;
    let (workspace, _) = r.machine_place().await;
    let theirs = machine_pane(&r).await;
    let params = serde_json::json!({ "pane": theirs, "text": "echo ready-$((2+3))\n" });
    let sent = r
        .machine
        .run(&["api", "pane.send_text", &params.to_string()])
        .await;
    assert!(sent.status.success(), "{}", text(&sent.stderr));
    assert!(
        machine_status(&r).await["last_input_at"].is_null(),
        "nobody has typed on the machine yet"
    );

    let home = tempfile::tempdir().unwrap();
    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_domux"));
    cmd.arg("attach");
    cmd.cwd(r.local.root.join("proj"));
    cmd.env("HOME", home.path());
    cmd.env("TERM", "xterm-256color");
    cmd.env("DOMUX_SOCKET", &r.local.socket);
    cmd.env("DOMUX_STATE_DIR", &r.local.state);
    cmd.env("DOMUX_CONFIG_FILE", &r.local.config);
    for name in [
        "DOMUX_TAB",
        "DOMUX_PANE",
        "DOMUX_WORKSPACE",
        "TMUX",
        "OMARCHY_PATH",
        "SSH_TTY",
        "SSH_CONNECTION",
    ] {
        cmd.env_remove(name);
    }
    let mut pty = Pty::spawn(cmd);
    pty.wait_for("\u{250c}").await;
    // The client is the most recent one, so the focus moves its view onto the machine's pane.
    r.api(
        "workspace.focus",
        serde_json::json!({ "workspace": workspace }),
    )
    .await;
    pty.wait_for("ready-5").await;

    pty.type_bytes(b"echo typed-$((3+4))\r");

    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let params = serde_json::json!({ "pane": theirs }).to_string();
        let read = r.machine.run(&["api", "pane.read", &params]).await;
        let read: Value = serde_json::from_slice(&read.stdout).unwrap();
        if has_line(read["text"].as_str().unwrap(), "typed-7") {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the keys never reached the machine's pane: {read}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let at = machine_status(&r).await["last_input_at"].clone();
    let at = at
        .as_str()
        .unwrap_or_else(|| panic!("last_input_at is still {at}"));
    assert_eq!(at.len(), "2026-12-08T09:14:03Z".len(), "{at}");
    assert!(at.ends_with('Z'), "RFC 3339 in UTC: {at}");
    pty.detach().await;
}

/// `domux server status --json` on the machine.
async fn machine_status(r: &Machines) -> Value {
    let out = r.machine.run(&["server", "status", "--json"]).await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

/// An attached client on a real pty, read on a thread of its own so the test never blocks.
struct Pty {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    writer: Box<dyn Write + Send>,
    rx: std::sync::mpsc::Receiver<Vec<u8>>,
    output: Vec<u8>,
    _master: Box<dyn portable_pty::MasterPty + Send>,
}

impl Pty {
    fn spawn(cmd: CommandBuilder) -> Pty {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 100,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let child = pair.slave.spawn_command(cmd).unwrap();
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().unwrap();
        let writer = pair.master.take_writer().unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        Pty {
            child,
            writer,
            rx,
            output: Vec::new(),
            _master: pair.master,
        }
    }

    /// Waits up to 20 s for `wants` in what the client has written.
    async fn wait_for(&mut self, wants: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            while let Ok(chunk) = self.rx.try_recv() {
                self.output.extend(chunk);
            }
            if text(&self.output).contains(wants) {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the client never drew {wants:?}:\n{}",
                text(&self.output)
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn type_bytes(&mut self, bytes: &[u8]) {
        self.writer.write_all(bytes).unwrap();
        self.writer.flush().unwrap();
    }

    /// Leader d, and the client's exit.
    async fn detach(mut self) {
        self.type_bytes(b"\x13d");
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success(), "{status:?}");
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the client did not exit after the detach"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}
