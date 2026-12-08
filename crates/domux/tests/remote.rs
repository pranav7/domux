//! `domux link` end to end: the command ssh runs on a remote (decision 0069). It starts the
//! server when none is running and then carries the link between its stdio and the socket.
//! Nothing here runs ssh or touches a real server's state directory.

use domux_core::remote::wire::{encode, Decoded, FromLocal, FromRemote, LinkDecoder, LinkHello};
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
        tokio::time::timeout(Duration::from_secs(90), self.cli().args(args).output())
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
async fn domux_link_starts_the_server_and_answers_with_a_hello() {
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
            if let Some(frame) = decoder.next::<FromRemote>().unwrap() {
                return frame;
            }
            let n = stdout.read(&mut buf).await.unwrap();
            assert!(n > 0, "domux link ended before it sent a frame");
            decoder.push(&buf[..n]);
        }
    })
    .await
    .expect("domux link sent a frame within 30 s");

    let Decoded::Message(FromRemote::Hello(hello)) = first else {
        panic!("the first frame was not a hello: {first:?}");
    };
    assert_eq!(hello, LinkHello::ours());
    let status = s.run(&["server", "status"]).await;
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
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
