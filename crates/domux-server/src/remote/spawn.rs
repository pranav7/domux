//! How the local server reaches a remote (decision 0069): the system `ssh`, or a fake that a
//! test routes to another server's socket. The core asks a `LinkSpawner` for a transport and
//! the link task in `remote` carries frames over it.

use domux_core::model::remote::Remote;
use domux_core::remote::wire::{encode, FromRemote, LinkHello};
use domux_core::remote::{ssh_args, BACKGROUND_ENV};
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Mutex;
use tokio::io::{AsyncRead, AsyncWrite};

/// Starts one attempt at a link. `background` is true for an attempt the server makes by
/// itself, which ssh's environment says with `BACKGROUND_ENV`.
pub trait LinkSpawner: Send + Sync {
    fn spawn(&self, remote: &Remote, background: bool) -> std::io::Result<LinkTransport>;
}

/// The two ends of one link and what ssh says beside it. `child` is the ssh process, which
/// the link task waits for at the end and kills when the core drops the link.
pub struct LinkTransport {
    pub reader: Pin<Box<dyn AsyncRead + Send>>,
    pub writer: Pin<Box<dyn AsyncWrite + Send>>,
    pub stderr: Option<Pin<Box<dyn AsyncRead + Send>>>,
    pub child: Option<tokio::process::Child>,
}

/// The system `ssh`, or the program `DOMUX_SSH` names, which the binary reads: this crate
/// reads no environment.
pub struct SshSpawner {
    pub program: PathBuf,
}

impl SshSpawner {
    /// The one ssh command for a remote: the link's own, and `remote add`'s check and install
    /// run with `background` false. A background attempt sets `BACKGROUND_ENV`, and any
    /// other removes it, so a variable left in the server's environment never reaches a
    /// foreground attempt.
    pub fn command(&self, remote: &Remote, background: bool) -> tokio::process::Command {
        let mut command = self.ssh(background);
        command
            .args(ssh_args(&remote.host, &remote.command))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command
    }

    /// The ssh command that runs `remote add`'s install line on `host`: `ssh -T -- <host>
    /// '<line>'`. Only `remote add` runs it, after the user says yes, and always in the
    /// foreground. Its output is the user's to read, so only stdin is set here.
    pub fn install_command(&self, host: &str, line: &str) -> tokio::process::Command {
        let mut command = self.ssh(false);
        command
            .args(["-T", "--", host, line])
            .stdin(Stdio::null())
            .kill_on_drop(true);
        command
    }

    /// The program, with `BACKGROUND_ENV` set for a background attempt and removed for any
    /// other.
    fn ssh(&self, background: bool) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(&self.program);
        if background {
            command.env(BACKGROUND_ENV, "1");
        } else {
            command.env_remove(BACKGROUND_ENV);
        }
        command
    }
}

impl LinkSpawner for SshSpawner {
    fn spawn(&self, remote: &Remote, background: bool) -> std::io::Result<LinkTransport> {
        let mut child = self.command(remote, background).spawn().map_err(|e| {
            std::io::Error::new(
                e.kind(),
                format!("{} could not be run: {e}", self.program.display()),
            )
        })?;
        let missing = || std::io::Error::other("ssh was started without its pipes");
        let writer = child.stdin.take().ok_or_else(missing)?;
        let reader = child.stdout.take().ok_or_else(missing)?;
        let stderr = child.stderr.take().ok_or_else(missing)?;
        Ok(LinkTransport {
            reader: Box::pin(reader),
            writer: Box::pin(writer),
            stderr: Some(Box::pin(stderr)),
            child: Some(child),
        })
    }
}

/// What the fake does for one host.
#[derive(Clone)]
enum Route {
    /// Connects to a server's socket and opens a link on it, as `domux link` does.
    Socket(PathBuf),
    /// Says these lines on stderr, and the link ends with nothing read.
    Refuse(Vec<String>),
    /// Says these lines on stderr, and the link stays open with nothing read, as an ssh that
    /// is still waiting for a machine to start does.
    Hang(Vec<String>),
    /// Answers with this hello, and the link ends after it.
    Hello(LinkHello),
    /// Sends these bytes, and the link stays open with nothing more read.
    Frames(Vec<u8>),
}

/// A spawner for tests: no ssh runs. Each host does what the test said, and every attempt is
/// recorded. A host the test said nothing about is refused with no line.
#[derive(Default)]
pub struct FakeLinkSpawner {
    routes: Mutex<HashMap<String, Route>>,
    attempts: Mutex<Vec<(String, bool)>>,
}

impl FakeLinkSpawner {
    /// `host` reaches the server listening on `socket`.
    pub fn route(&self, host: &str, socket: PathBuf) {
        self.set(host, Route::Socket(socket));
    }

    /// `host` cannot be reached, and ssh says `lines` on the way.
    pub fn refuse(&self, host: &str, lines: &[&str]) {
        self.set(
            host,
            Route::Refuse(lines.iter().map(|l| l.to_string()).collect()),
        );
    }

    /// `host` says `lines` and then nothing more, and the link is still connecting.
    pub fn hang(&self, host: &str, lines: &[&str]) {
        self.set(
            host,
            Route::Hang(lines.iter().map(|l| l.to_string()).collect()),
        );
    }

    /// `host` answers with `hello` and ends the link.
    pub fn answer_hello(&self, host: &str, hello: LinkHello) {
        self.set(host, Route::Hello(hello));
    }

    /// `host` sends `bytes` and then nothing more, and the link stays open.
    pub fn answer_frames(&self, host: &str, bytes: Vec<u8>) {
        self.set(host, Route::Frames(bytes));
    }

    /// Every attempt, in order: the host and whether the attempt was in the background.
    pub fn attempts(&self) -> Vec<(String, bool)> {
        self.attempts.lock().unwrap().clone()
    }

    fn set(&self, host: &str, route: Route) {
        self.routes.lock().unwrap().insert(host.to_string(), route);
    }
}

/// A reader that never reads anything and never ends.
struct Silent;

impl AsyncRead for Silent {
    fn poll_read(
        self: Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        _: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Pending
    }
}

/// Stderr that says `lines`, one to a line.
fn said(lines: &[String]) -> Option<Pin<Box<dyn AsyncRead + Send>>> {
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    Some(Box::pin(std::io::Cursor::new(text.into_bytes())))
}

impl LinkSpawner for FakeLinkSpawner {
    fn spawn(&self, remote: &Remote, background: bool) -> std::io::Result<LinkTransport> {
        self.attempts
            .lock()
            .unwrap()
            .push((remote.host.clone(), background));
        let route = self.routes.lock().unwrap().get(&remote.host).cloned();
        let ends = |reader: Pin<Box<dyn AsyncRead + Send>>, stderr| LinkTransport {
            reader,
            writer: Box::pin(tokio::io::sink()),
            stderr,
            child: None,
        };
        match route {
            Some(Route::Socket(socket)) => {
                let mut stream = std::os::unix::net::UnixStream::connect(&socket)?;
                stream.write_all(b"{\"id\":1,\"method\":\"link.open\",\"params\":{}}\n")?;
                stream.set_nonblocking(true)?;
                let (reader, writer) = tokio::net::UnixStream::from_std(stream)?.into_split();
                Ok(LinkTransport {
                    reader: Box::pin(reader),
                    writer: Box::pin(writer),
                    stderr: None,
                    child: None,
                })
            }
            Some(Route::Refuse(lines)) => Ok(ends(Box::pin(tokio::io::empty()), said(&lines))),
            Some(Route::Hang(lines)) => Ok(ends(Box::pin(Silent), said(&lines))),
            Some(Route::Hello(hello)) => {
                let frame = encode(&FromRemote::Hello(hello)).map_err(std::io::Error::other)?;
                Ok(ends(Box::pin(std::io::Cursor::new(frame)), None))
            }
            Some(Route::Frames(bytes)) => {
                let reader = tokio::io::AsyncReadExt::chain(std::io::Cursor::new(bytes), Silent);
                Ok(ends(Box::pin(reader), None))
            }
            None => Ok(ends(Box::pin(tokio::io::empty()), None)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::ffi::OsStr;

    fn remote() -> Remote {
        Remote {
            host: "devbox".to_string(),
            command: "domux".to_string(),
            ids: BTreeMap::new(),
        }
    }

    fn variable(command: &tokio::process::Command) -> Option<Option<String>> {
        command
            .as_std()
            .get_envs()
            .find(|(name, _)| *name == OsStr::new(BACKGROUND_ENV))
            .map(|(_, value)| value.map(|v| v.to_string_lossy().into_owned()))
    }

    #[test]
    fn the_ssh_command_sets_the_background_variable_only_in_the_background() {
        let ssh = SshSpawner {
            program: PathBuf::from("ssh"),
        };
        let background = ssh.command(&remote(), true);
        let args: Vec<String> = background
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, ssh_args("devbox", "domux"));
        assert_eq!(background.as_std().get_program(), OsStr::new("ssh"));
        assert_eq!(variable(&background), Some(Some("1".to_string())));

        // Removed, not just left unset, so a variable in the server's own environment does not
        // reach ssh.
        let foreground = ssh.command(&remote(), false);
        assert_eq!(variable(&foreground), Some(None));
    }

    #[test]
    fn the_install_command_runs_the_line_in_the_foreground() {
        let ssh = SshSpawner {
            program: PathBuf::from("ssh"),
        };
        let line = domux_core::remote::install_line("0.1.4");
        let install = ssh.install_command("devbox", &line);
        let args: Vec<String> = install
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, ["-T", "--", "devbox", line.as_str()]);
        assert_eq!(install.as_std().get_program(), OsStr::new("ssh"));
        assert_eq!(variable(&install), Some(None));
    }
}
