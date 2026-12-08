//! A machine reached over ssh joins the Navigator (decision 0069). This module holds the pure
//! half of the link: the ssh arguments, the retry schedule, the version check and the wire
//! format. The server owns the process, the socket and the copy of the remote's tree.

pub mod tree;
pub mod wire;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use wire::{LinkHello, LINK_VERSION};

/// Where a link stands. `Connecting` is an attempt in progress, `Live` is a link that said
/// hello and sends trees, and `Down` is no link, between attempts or before the first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LinkState {
    Connecting,
    Live,
    Down,
}

/// What follows a remote project's name, before the host, wherever the project is named: the
/// globe, U+1F310, two cells wide, which the terminal draws in its own colours (decision 0069).
pub const REMOTE_MARK: &str = "\u{1f310}";

/// `🌐 devbox`: the mark and the host as plain text, for `peek` and `agent list`. The host is
/// written as given, because an ssh name is case sensitive.
pub fn remote_mark(host: &str) -> String {
    format!("{REMOTE_MARK} {host}")
}

/// ` devbox `: the host as the Navigator's header and the top bar draw it after the mark, a
/// pill with one blank on each side.
pub fn host_pill(host: &str) -> String {
    format!(" {host} ")
}

/// The command ssh runs on the remote when the remote has not recorded another one.
pub const DEFAULT_COMMAND: &str = "domux";

/// What `remote add` falls back to when a non-interactive ssh shell does not find `domux` on
/// its `PATH`: where `install.sh` puts the binary.
pub const FALLBACK_COMMAND: &str = "~/.local/bin/domux";

/// Set to `1` in ssh's environment for an attempt the server makes by itself, so a program
/// that answers ssh's prompts can tell it from one the user started.
pub const BACKGROUND_ENV: &str = "DOMUX_BACKGROUND_RECONNECT";

/// The longest wait between two attempts.
pub const RETRY_CEILING: Duration = Duration::from_secs(120);

/// A host as ssh would read it as its first operand. A name that starts with `-` would be an
/// option, and whitespace or a control character is never part of a host name. The host is
/// quoted in the refusal, so a control character in it does not reach a terminal.
pub fn validate_host(host: &str) -> Result<(), String> {
    if host.is_empty()
        || host.starts_with('-')
        || host.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!(
            "{host:?} is not an ssh host name; write the name you give ssh, such as devbox"
        ));
    }
    Ok(())
}

/// A remote's recorded command as ssh passes it to the remote's shell. ssh reads no option
/// after the host, but the remote's shell would read a leading `-` as an option of its own,
/// and a control character in the command would reach a terminal in every sentence that names
/// it.
pub fn validate_command(command: &str) -> Result<(), String> {
    if command.trim().is_empty()
        || command.starts_with('-')
        || command.chars().any(char::is_control)
    {
        return Err(format!(
            "{command:?} is not a command to run on a remote; write a path such as {FALLBACK_COMMAND}"
        ));
    }
    Ok(())
}

/// The arguments of the one ssh command that runs a link. `--` ends ssh's options, so nothing
/// after it is read as one. `command` is the remote's recorded command, and `link` is the
/// subcommand it runs there.
pub fn ssh_args(host: &str, command: &str) -> Vec<String> {
    [
        "-T",
        "-C",
        "-o",
        "ControlPath=none",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=3",
        "--",
        host,
        command,
        "link",
    ]
    .map(String::from)
    .to_vec()
}

/// How long to wait before the next attempt. `failures` counts the consecutive failed
/// attempts, from 1: 2 s, 4 s, 8 s and so on, never more than `RETRY_CEILING`.
pub fn retry_delay(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(16);
    Duration::from_secs(2u64 << doublings).min(RETRY_CEILING)
}

/// The install line for this build, exactly as `install.sh` documents it. It runs over ssh
/// only after the user says yes.
pub fn install_line(version: &str) -> String {
    format!("curl -fsSL https://domux.dev/install.sh | DOMUX_VERSION=v{version} sh")
}

/// The sentence that ends a link whose first bytes are text rather than a frame. The likely
/// cause is a shell startup file on the remote that prints even for a non-interactive shell,
/// so the sentence names it, with the start of what was printed.
pub fn printed_before_link(host: &str, bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let first: String = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(60)
        .collect();
    format!(
        "{host} printed {first:?} where the link should start; a shell startup file there that prints for a non-interactive shell, such as ~/.bashrc, is the likely cause"
    )
}

/// The sentence that ends a link whose other end speaks another link version, or `None` when
/// the two agree.
pub fn version_mismatch(host: &str, theirs: &LinkHello) -> Option<String> {
    if theirs.link == LINK_VERSION {
        return None;
    }
    let ours = crate::VERSION;
    let advice = if theirs.link < LINK_VERSION {
        format!("run domux remote add {host} to install domux {ours} there")
    } else {
        "upgrade domux on this machine".to_string()
    };
    Some(format!(
        "{host} runs domux {} with link version {}, and this domux {ours} reads link version {LINK_VERSION}; {advice}",
        theirs.version, theirs.link
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_remote_mark_keeps_the_host_s_own_spelling() {
        assert_eq!(remote_mark("DevBox-2"), "\u{1f310} DevBox-2");
        assert_eq!(host_pill("DevBox-2"), " DevBox-2 ");
    }

    /// The globe takes two cells, so every width the header and the bar measure counts two.
    #[test]
    fn the_remote_mark_is_two_cells_wide() {
        assert_eq!(crate::text::display_width(REMOTE_MARK), 2);
        assert_eq!(crate::text::display_width(&remote_mark("devbox")), 9);
    }

    fn hello(link: u32) -> LinkHello {
        LinkHello {
            version: "0.1.9".to_string(),
            link,
            capabilities: Vec::new(),
        }
    }

    #[test]
    fn ssh_args_are_the_records_arguments_in_order() {
        assert_eq!(
            ssh_args("devbox", DEFAULT_COMMAND),
            [
                "-T",
                "-C",
                "-o",
                "ControlPath=none",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=3",
                "--",
                "devbox",
                "domux",
                "link"
            ]
        );
    }

    #[test]
    fn ssh_args_end_with_the_recorded_command_and_link() {
        let args = ssh_args("devbox", FALLBACK_COMMAND);
        assert_eq!(
            args[args.len() - 4..],
            ["--", "devbox", FALLBACK_COMMAND, "link"]
        );
    }

    #[test]
    fn retry_delay_doubles_from_two_seconds_and_stops_at_two_minutes() {
        let s: Vec<u64> = (1..=9).map(|n| retry_delay(n).as_secs()).collect();
        assert_eq!(s, [2, 4, 8, 16, 32, 64, 120, 120, 120]);
    }

    #[test]
    fn retry_delay_stays_at_the_ceiling_for_any_failure_count() {
        assert_eq!(retry_delay(u32::MAX), RETRY_CEILING);
        assert_eq!(retry_delay(0), Duration::from_secs(2));
    }

    #[test]
    fn a_host_that_could_be_read_as_an_ssh_option_is_refused() {
        for bad in ["", "-oProxyCommand=x", "dev box", "dev\nbox", "dev\u{7}box"] {
            assert!(validate_host(bad).is_err(), "{bad:?}");
        }
        assert!(validate_host("devbox").is_ok());
        assert!(validate_host("me@devbox.example.com").is_ok());
    }

    #[test]
    fn a_refused_host_gets_the_sentence_that_says_what_to_write() {
        assert_eq!(
            validate_host("-x").unwrap_err(),
            "\"-x\" is not an ssh host name; write the name you give ssh, such as devbox"
        );
        assert!(
            !validate_host("dev\u{1b}[2Jbox")
                .unwrap_err()
                .contains('\u{1b}'),
            "a control character in the host is quoted, not printed"
        );
    }

    #[test]
    fn a_command_that_could_be_read_as_an_option_or_holds_a_control_character_is_refused() {
        for bad in ["", "  ", "-c", "--help", "domux\nrm", "dom\u{1b}ux"] {
            assert!(validate_command(bad).is_err(), "{bad:?}");
        }
        assert!(validate_command(DEFAULT_COMMAND).is_ok());
        assert!(validate_command(FALLBACK_COMMAND).is_ok());
        assert!(validate_command("/opt/domux/bin/domux").is_ok());
    }

    #[test]
    fn text_where_the_link_belongs_names_a_shell_startup_file() {
        assert_eq!(
            printed_before_link("devbox", b"\n  Welcome to devbox\x1b[0m\nmore\n\x00\x00"),
            "devbox printed \"Welcome to devbox[0m\" where the link should start; a shell startup file there that prints for a non-interactive shell, such as ~/.bashrc, is the likely cause"
        );
    }

    #[test]
    fn the_install_line_pins_this_build() {
        assert_eq!(
            install_line("0.1.4"),
            "curl -fsSL https://domux.dev/install.sh | DOMUX_VERSION=v0.1.4 sh"
        );
    }

    #[test]
    fn a_version_mismatch_names_both_versions_and_what_to_run() {
        let ours = crate::VERSION;
        let theirs = LINK_VERSION + 1;
        assert_eq!(
            version_mismatch("devbox", &hello(theirs)).unwrap(),
            format!(
                "devbox runs domux 0.1.9 with link version {theirs}, and this domux {ours} reads link version {LINK_VERSION}; upgrade domux on this machine"
            )
        );
        // Link version 0 is lower than ours, so the remote is the side to install onto.
        assert_eq!(
            version_mismatch("devbox", &hello(0)).unwrap(),
            format!(
                "devbox runs domux 0.1.9 with link version 0, and this domux {ours} reads link version {LINK_VERSION}; run domux remote add devbox to install domux {ours} there"
            )
        );
    }

    #[test]
    fn a_matching_link_version_is_no_mismatch() {
        assert_eq!(version_mismatch("devbox", &hello(LINK_VERSION)), None);
    }

    #[test]
    fn a_link_state_is_written_in_snake_case() {
        let json =
            serde_json::to_string(&[LinkState::Connecting, LinkState::Live, LinkState::Down])
                .unwrap();
        assert_eq!(json, r#"["connecting","live","down"]"#);
    }
}
