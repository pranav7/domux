//! `link`: the machine's half of a link (decision 0069). ssh runs it on the machine, so its stdio
//! is the link: it starts the server when none is running, with `--no-seed` so the home directory
//! ssh runs it in is not registered (decision 0072), turns a connection to the socket into
//! a link with `link.open`, and copies bytes both ways until either side ends. It writes nothing
//! of its own to stdout.

use super::socket;
use anyhow::Context;
use domux_client::control;
use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;

/// The one request a link sends as JSON.
const OPEN: &[u8] = b"{\"id\":1,\"method\":\"link.open\",\"params\":{}}\n";

pub async fn run() -> anyhow::Result<()> {
    let socket = socket();
    if !control::is_live(&socket).await {
        super::server::start(super::server::Announce::No, super::server::Seed::Nothing).await?;
    }
    tokio::task::spawn_blocking(move || carry(&socket)).await?
}

/// Copies stdin to the socket on a thread of its own, and the socket to stdout here. The end
/// of stdin shuts the socket's write half, so the server ends the link and the copy here ends
/// with it. The server ending the link ends the copy here, and the process ends with the stdin
/// thread still waiting.
fn carry(socket: &Path) -> anyhow::Result<()> {
    let mut stream =
        UnixStream::connect(socket).with_context(|| format!("connect to {}", socket.display()))?;
    stream
        .write_all(OPEN)
        .context("open a link on the server")?;
    let mut to_server = stream.try_clone().context("share the server connection")?;
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if to_server.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let _ = to_server.shutdown(Shutdown::Write);
    });
    // Stdout is line buffered and a frame is not a line, so every chunk is flushed as it comes.
    let mut stdout = std::io::stdout().lock();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match stream.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e).context("read the link from the server"),
        };
        stdout
            .write_all(&buf[..n])
            .and_then(|()| stdout.flush())
            .context("write the link to stdout")?;
    }
}
