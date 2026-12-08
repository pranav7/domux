//! `machine ...`: the machines this domux reaches over ssh (decision 0069). `add` checks the
//! machine from here before it records anything: it runs the link's own ssh command, so what ssh
//! prints reaches the terminal as it happens, and reads the machine's hello. When the machine has
//! no domux this build can link to, it prints the install line and runs it only after a yes.
//! The rest is one `machine.*` call each.

use super::server::ssh_program;
use super::{call, call_as, print_line};
use anyhow::Context;
use clap::{Args, Subcommand};
use domux_core::api::MachineInfo;
use domux_core::machine::wire::{
    encode, frame_head, json_error_head, Frame, FromLocal, FromMachine, LinkDecoder,
};
use domux_core::machine::wire::{LinkHello, LINK_VERSION};
use domux_core::machine::{
    install_line, printed_before_link, validate_host, version_mismatch, LinkState, DEFAULT_COMMAND,
    FALLBACK_COMMAND,
};
use domux_core::model::machine::Machine;
use domux_core::names::{BIN_NAME, PRODUCT_NAME};
use domux_core::text::projects_phrase;
use domux_server::machine::spawn::SshSpawner;
use serde_json::json;
use std::io::{IsTerminal, Write};
use std::process::Stdio;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

#[derive(Args)]
pub struct MachineCmd {
    #[command(subcommand)]
    pub action: MachineAction,
}

#[derive(Subcommand)]
pub enum MachineAction {
    /// Check a machine over ssh, offer to install domux there when it has none this build can
    /// link to, and record it
    Add {
        /// The ssh host, as you give it to ssh
        host: String,
    },
    /// List the machines: host, state, projects
    List {
        /// Print the API result rather than the rows
        #[arg(long)]
        json: bool,
    },
    /// Connect to a machine now rather than at the next retry
    Connect {
        /// The ssh host the machine was added with
        host: String,
    },
    /// Forget a machine and its projects. Nothing on the machine changes
    Remove {
        /// The ssh host the machine was added with
        host: String,
    },
}

pub async fn run(cmd: MachineCmd) -> anyhow::Result<()> {
    match cmd.action {
        MachineAction::Add { host } => add(&host).await,
        MachineAction::List { json } => list(json).await,
        MachineAction::Connect { host } => {
            call("machine.connect", json!({ "host": host })).await?;
            eprintln!("{host} is live");
            Ok(())
        }
        MachineAction::Remove { host } => {
            call("machine.remove", json!({ "host": host })).await?;
            eprintln!("Removed {host}");
            Ok(())
        }
    }
}

/// What one check found on the machine.
#[derive(Debug, PartialEq)]
pub enum Diagnosis {
    /// A domux that speaks this build's link version.
    Linked(LinkHello),
    /// ssh itself failed, and has said why on stderr.
    SshFailed,
    /// The command ran nothing that answers a link: no domux, or one from before the link.
    NoDomux,
    /// A domux with a lower link version, which an install of this build replaces.
    TooOld(LinkHello),
    /// A domux with a higher link version, which this machine has to catch up with.
    TooNew(LinkHello),
}

/// What a check's ssh ended with. A hello decides by its link version. With no hello, 255 is
/// ssh's own failure, and any other exit is no domux this build can link to: a shell that did
/// not find the command exits 127, and a domux from before the link exits 2 on `link`.
pub fn diagnose(exit: Option<i32>, hello: Option<LinkHello>) -> Diagnosis {
    match hello {
        Some(h) if h.link == LINK_VERSION => Diagnosis::Linked(h),
        Some(h) if h.link < LINK_VERSION => Diagnosis::TooOld(h),
        Some(h) => Diagnosis::TooNew(h),
        None if exit == Some(255) => Diagnosis::SshFailed,
        None => Diagnosis::NoDomux,
    }
}

/// Runs the link's ssh command once in the foreground, with `command` as the machine's
/// command, writes this build's hello, reads the machine's, and ends ssh. ssh's stderr is the
/// terminal's, so its lines and any prompt reach the user as they happen.
pub async fn check(host: &str, command: &str) -> anyhow::Result<Diagnosis> {
    let machine = Machine {
        host: host.to_string(),
        command: command.to_string(),
        ids: Default::default(),
    };
    let ssh = SshSpawner {
        program: ssh_program(),
    };
    let mut child = ssh
        .command(&machine, false)
        .stderr(Stdio::inherit())
        .spawn()
        .with_context(|| format!("{} could not be run", ssh.program.display()))?;
    let missing = || anyhow::anyhow!("ssh was started without its pipes");
    let mut stdin = child.stdin.take().ok_or_else(missing)?;
    let mut stdout = child.stdout.take().ok_or_else(missing)?;
    // A machine with no domux can end before it reads anything, so a hello it never read is
    // not a failure here: the exit says what happened.
    let hello = encode(&FromLocal::Hello(LinkHello::ours()))?;
    let _ = stdin.write_all(&hello).await;
    let _ = stdin.flush().await;
    let read = read_hello(host, &mut stdout).await;
    // A hello, or something that is no link, ends ssh here. With neither, ssh is ending on its
    // own, and its exit is the answer, so it is not killed.
    if !matches!(read, Ok(None)) {
        let _ = child.start_kill();
    }
    drop(stdin);
    let status = child
        .wait()
        .await
        .with_context(|| format!("wait for {}", ssh.program.display()))?;
    let hello = read?;
    Ok(diagnose(status.code(), hello))
}

/// The first frame from the machine, which has to be its hello, or `None` when ssh's stdout
/// ended before a whole frame came.
async fn read_hello(
    host: &str,
    stdout: &mut (impl AsyncRead + Unpin),
) -> anyhow::Result<Option<LinkHello>> {
    let mut decoder = LinkDecoder::default();
    let mut buf = vec![0u8; 64 * 1024];
    let mut first = true;
    loop {
        let not_a_link = |e: &dyn std::fmt::Display| {
            anyhow::anyhow!("{host} answered with something that is not a link: {e}")
        };
        match decoder.next_frame() {
            Ok(Some((kind, body))) => {
                return match FromMachine::from_frame(kind, &body) {
                    Ok(Some(FromMachine::Hello(hello))) => Ok(Some(hello)),
                    Ok(_) => Err(not_a_link(&"it did not start with a hello")),
                    Err(e) => Err(not_a_link(&e)),
                };
            }
            Ok(None) => {}
            Err(e) => return Err(not_a_link(&e)),
        }
        let n = stdout
            .read(&mut buf)
            .await
            .with_context(|| format!("read the link from {host}"))?;
        if n == 0 {
            return Ok(None);
        }
        // `domux link` from a build that knows the link, against a server there from before it.
        if first && json_error_head(buf[0]) {
            anyhow::bail!(
                "{host} runs a {PRODUCT_NAME} server from before the link; run {BIN_NAME} server upgrade on {host}"
            );
        }
        if first && !frame_head(buf[0]) {
            anyhow::bail!(printed_before_link(host, &buf[..n]));
        }
        first = false;
        decoder.push(&buf[..n]);
    }
}

/// The commands a check tries, in order: the one the machine is recorded with, when it is, then
/// `domux`, then the install directory's binary, which is what a non-interactive ssh shell
/// without it on its `PATH` needs. Each is tried once.
fn commands_to_check(recorded: Option<&str>) -> Vec<String> {
    let mut commands: Vec<String> = Vec::new();
    for command in recorded
        .into_iter()
        .chain([DEFAULT_COMMAND, FALLBACK_COMMAND])
    {
        if !commands.iter().any(|c| c == command) {
            commands.push(command.to_string());
        }
    }
    commands
}

/// Checks the machine with each of `commands_to_check` until one finds a domux this build can
/// link to, or one this build has to catch up with, or ssh fails. The recorded command goes
/// first, so a machine's recorded with the install directory's binary is not told to add itself
/// again once `domux` is on its `PATH` too. Answers the command that decided and what it
/// found, or the first command's answer when none found anything better.
async fn check_both(host: &str, recorded: Option<&str>) -> anyhow::Result<(String, Diagnosis)> {
    let mut first = None;
    for command in commands_to_check(recorded) {
        let found = check(host, &command).await?;
        if !matches!(found, Diagnosis::NoDomux | Diagnosis::TooOld(_)) {
            return Ok((command, found));
        }
        first.get_or_insert((command, found));
    }
    first.ok_or_else(|| anyhow::anyhow!("no command to check {host} with"))
}

/// A machine whose hello names this build's version and an older link version: the binary there
/// is this build already, and the server running there predates it. An install changes nothing
/// for it; an upgrade of that server does.
fn stale_server(theirs: &LinkHello) -> bool {
    theirs.version == domux_core::VERSION && theirs.link < LINK_VERSION
}

/// The sentence for `stale_server`.
fn upgrade_the_server(host: &str) -> String {
    format!(
        "{host} has {PRODUCT_NAME} {} installed, but the server running there is older; run {BIN_NAME} server upgrade on {host}",
        domux_core::VERSION
    )
}

/// `machine add <host>`: checks the machine, offers the install when it needs one, and records
/// it. A host already recorded is connected instead, so the version sentence's advice to run
/// `machine add` works for a machine that is too old.
async fn add(host: &str) -> anyhow::Result<()> {
    validate_host(host).map_err(|e| anyhow::anyhow!(e))?;
    // Asked first, so a server that is not running is said before ssh runs.
    let machines: Vec<MachineInfo> = call_as("machine.list", json!({})).await?;
    let recorded = machines
        .iter()
        .find(|r| r.host == host)
        .map(|r| r.command.clone());

    let (command, found) = match check_both(host, recorded.as_deref()).await? {
        (_, Diagnosis::TooOld(theirs)) if stale_server(&theirs) => {
            anyhow::bail!(upgrade_the_server(host))
        }
        (_, Diagnosis::NoDomux | Diagnosis::TooOld(_)) => {
            offer_install(host).await?;
            check_both(host, recorded.as_deref()).await?
        }
        checked => checked,
    };
    match found {
        Diagnosis::Linked(_) => {}
        Diagnosis::SshFailed => {
            anyhow::bail!("ssh could not reach {host}; its own lines above say why")
        }
        Diagnosis::TooNew(theirs) => anyhow::bail!(version_mismatch(host, &theirs)
            .unwrap_or_else(|| format!(
                "{host} runs a newer {PRODUCT_NAME} than this one; upgrade {PRODUCT_NAME} on this machine"
            ))),
        Diagnosis::TooOld(theirs) if stale_server(&theirs) => {
            anyhow::bail!(upgrade_the_server(host))
        }
        Diagnosis::NoDomux | Diagnosis::TooOld(_) => anyhow::bail!(
            "{host} still has no {PRODUCT_NAME} this build can link to after the install"
        ),
    }

    if let Some(recorded) = recorded {
        // The link runs the recorded command, and nothing changes it but adding the machine
        // again.
        if recorded != command {
            anyhow::bail!(
                "{host} is recorded with {recorded}, and {command} is the one that answers there now; run {BIN_NAME} machine remove {host} and then {BIN_NAME} machine add {host}"
            );
        }
        call("machine.connect", json!({ "host": host })).await?;
        eprintln!("{host} is live");
        return Ok(());
    }
    let params = if command == DEFAULT_COMMAND {
        json!({ "host": host })
    } else {
        json!({ "host": host, "command": command })
    };
    let added: MachineInfo = call_as("machine.add", params).await?;
    eprintln!("Added {host}: {}", projects_phrase(added.projects));
    Ok(())
}

/// Prints the install line and, when a person can answer, asks before it runs the line over
/// ssh. It returns only after an install that ended well.
async fn offer_install(host: &str) -> anyhow::Result<()> {
    let ours = domux_core::VERSION;
    let line = install_line(ours);
    print_line(&format!(
        "{host} has no {PRODUCT_NAME} this build can link to. This installs {PRODUCT_NAME} {ours} there:"
    ))?;
    print_line(&line)?;
    if !std::io::stdin().is_terminal() {
        anyhow::bail!("Run it on {host}, then run {BIN_NAME} machine add {host} again.");
    }
    eprint!("Install it now? [y/N] ");
    std::io::stderr().flush().context("write to stderr")?;
    let answer = tokio::task::spawn_blocking(|| {
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer).map(|_| answer)
    })
    .await?
    .context("read the answer")?;
    if !matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
        anyhow::bail!("Nothing was installed on {host}.");
    }
    let ssh = SshSpawner {
        program: ssh_program(),
    };
    let status = ssh
        .install_command(host, &line)
        .status()
        .await
        .with_context(|| format!("{} could not be run", ssh.program.display()))?;
    if !status.success() {
        anyhow::bail!("The install on {host} failed ({status}); its output above says why.");
    }
    Ok(())
}

/// `machine list`: one row per machine, and under a machine that is down the last line ssh
/// printed, or the reason the link ended. Under a live machine, the reason its copy stopped
/// following it, when a tree could not be read.
async fn list(as_json: bool) -> anyhow::Result<()> {
    if as_json {
        let machines = call("machine.list", json!({})).await?;
        return print_line(&serde_json::to_string_pretty(&machines)?);
    }
    let machines: Vec<MachineInfo> = call_as("machine.list", json!({})).await?;
    for line in rows(&machines) {
        print_line(&line)?;
    }
    Ok(())
}

/// The rows of `machine list`, with the host and state columns as wide as their widest entry.
fn rows(machines: &[MachineInfo]) -> Vec<String> {
    let host_width = machines.iter().map(|r| r.host.len()).max().unwrap_or(0);
    let state_width = machines
        .iter()
        .map(|r| state_word(r.state).len())
        .max()
        .unwrap_or(0);
    let mut lines = Vec::new();
    for r in machines {
        let row = format!(
            "{:<host_width$}  {:<state_width$}  {}",
            r.host,
            state_word(r.state),
            projects_phrase(r.projects)
        );
        lines.push(row);
        // A connecting machine's line is ssh's progress, which the next state replaces.
        if let (LinkState::Down | LinkState::Live, Some(last)) = (r.state, &r.last_line) {
            lines.push(format!("  {last}"));
        }
    }
    lines
}

fn state_word(state: LinkState) -> &'static str {
    match state {
        LinkState::Connecting => "connecting",
        LinkState::Live => "live",
        LinkState::Down => "down",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello(link: u32) -> LinkHello {
        LinkHello {
            version: "0.1.9".to_string(),
            link,
            capabilities: Vec::new(),
        }
    }

    /// `domux link` from a build that knows the link, against a server there from before it,
    /// which answers `link.open` with a control API error line.
    #[tokio::test]
    async fn a_json_error_line_is_a_server_from_before_the_link() {
        let line =
            br#"{"id":1,"error":{"code":"invalid_params","message":"unknown method link.open"}}"#;
        let mut stdout = std::io::Cursor::new(line.to_vec());
        let err = read_hello("devbox", &mut stdout).await.unwrap_err();
        assert_eq!(
            err.to_string(),
            "devbox runs a domux server from before the link; run domux server upgrade on devbox"
        );
    }

    #[tokio::test]
    async fn text_where_the_hello_belongs_names_a_shell_startup_file() {
        let mut stdout = std::io::Cursor::new(b"Welcome to devbox\n".to_vec());
        let err = read_hello("devbox", &mut stdout).await.unwrap_err();
        assert_eq!(
            err.to_string(),
            printed_before_link("devbox", b"Welcome to devbox\n")
        );
    }

    #[test]
    fn the_recorded_command_is_checked_first_and_each_command_once() {
        assert_eq!(commands_to_check(None), [DEFAULT_COMMAND, FALLBACK_COMMAND]);
        assert_eq!(
            commands_to_check(Some(FALLBACK_COMMAND)),
            [FALLBACK_COMMAND, DEFAULT_COMMAND]
        );
        assert_eq!(
            commands_to_check(Some("/opt/domux/bin/domux")),
            ["/opt/domux/bin/domux", DEFAULT_COMMAND, FALLBACK_COMMAND]
        );
    }

    /// The binary on the machine is this build, so the install would change nothing: the
    /// server running there is older, and an upgrade is the advice.
    #[test]
    fn a_too_old_link_from_this_build_s_version_is_a_stale_server() {
        let stale = LinkHello {
            version: domux_core::VERSION.to_string(),
            ..hello(LINK_VERSION - 1)
        };
        assert!(stale_server(&stale));
        assert!(!stale_server(&hello(LINK_VERSION - 1)), "another version");
        assert!(
            !stale_server(&LinkHello {
                version: domux_core::VERSION.to_string(),
                ..hello(LINK_VERSION)
            }),
            "this link version"
        );
        assert_eq!(
            upgrade_the_server("devbox"),
            format!(
                "devbox has domux {} installed, but the server running there is older; run domux server upgrade on devbox",
                domux_core::VERSION
            )
        );
    }

    #[tokio::test]
    async fn a_stdout_that_ends_before_a_frame_is_no_hello() {
        let mut stdout = std::io::Cursor::new(Vec::new());
        assert_eq!(read_hello("devbox", &mut stdout).await.unwrap(), None);
    }

    #[test]
    fn exit_255_with_no_hello_is_ssh_failing() {
        assert_eq!(diagnose(Some(255), None), Diagnosis::SshFailed);
    }

    #[test]
    fn another_exit_with_no_hello_is_no_domux() {
        for exit in [Some(127), Some(2), Some(0), Some(1), None] {
            assert_eq!(diagnose(exit, None), Diagnosis::NoDomux, "{exit:?}");
        }
    }

    #[test]
    fn a_hello_with_a_lower_link_version_is_too_old() {
        let older = hello(LINK_VERSION - 1);
        assert_eq!(
            diagnose(Some(0), Some(older.clone())),
            Diagnosis::TooOld(older)
        );
    }

    #[test]
    fn a_hello_with_a_higher_link_version_is_too_new() {
        let newer = hello(LINK_VERSION + 1);
        assert_eq!(
            diagnose(None, Some(newer.clone())),
            Diagnosis::TooNew(newer)
        );
    }

    /// A hello decides whatever ssh ended with, because the check ends ssh itself once the
    /// hello is read.
    #[test]
    fn a_hello_with_this_link_version_is_linked_whatever_the_exit() {
        for exit in [None, Some(255), Some(0)] {
            assert_eq!(
                diagnose(exit, Some(hello(LINK_VERSION))),
                Diagnosis::Linked(hello(LINK_VERSION))
            );
        }
    }

    fn info(host: &str, state: LinkState, last_line: Option<&str>, projects: usize) -> MachineInfo {
        MachineInfo {
            host: host.to_string(),
            command: DEFAULT_COMMAND.to_string(),
            state,
            last_line: last_line.map(str::to_string),
            projects,
        }
    }

    #[test]
    fn rows_line_up_and_a_down_machine_says_why_under_its_row() {
        let machines = [
            info("devbox", LinkState::Live, None, 3),
            info(
                "gpu",
                LinkState::Down,
                Some("ssh: connect to host gpu port 22: timed out"),
                1,
            ),
            info(
                "build-01",
                LinkState::Connecting,
                Some("Starting build-01..."),
                0,
            ),
        ];
        assert_eq!(
            rows(&machines),
            [
                "devbox    live        3 projects",
                "gpu       down        1 project",
                "  ssh: connect to host gpu port 22: timed out",
                "build-01  connecting  0 projects",
            ]
        );
    }

    #[test]
    fn a_live_machine_whose_tree_could_not_be_read_says_so_under_its_row() {
        let sentence = "devbox sent its projects in a form this domux cannot read; run the same domux version on both machines";
        assert_eq!(
            rows(&[info("devbox", LinkState::Live, Some(sentence), 2)]),
            [
                "devbox  live  2 projects".to_string(),
                format!("  {sentence}")
            ]
        );
    }

    #[test]
    fn a_down_machine_with_no_line_has_no_line_under_it() {
        assert_eq!(
            rows(&[info("devbox", LinkState::Down, None, 2)]),
            ["devbox  down  2 projects"]
        );
    }
}
