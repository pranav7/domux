//! The PTY of a machine's pane (decision 0069). The pane's program runs on the machine, so a write
//! is input sent over the link, a resize is the size the link is told, and there is no process
//! here to signal, wait for or hand over.

use crate::pane::{HandedPty, PtyHandle};
use domux_core::machine::wire::{FromLocal, PaneSize};
use domux_term::Size;
use std::io;
use std::os::unix::io::RawFd;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::mpsc::WeakSender;

/// What a machine's pane's runtime holds in place of a PTY.
///
/// It holds the link's queue weakly. `LinkRuntime::tx` is the one sender that keeps a link's
/// attempt going, and dropping it ends the attempt; a pane on screen must not keep ssh running
/// after the core has let the link go.
pub struct MachinePty {
    host: String,
    /// The machine's id of the pane.
    pane: String,
    tx: WeakSender<FromLocal>,
}

impl MachinePty {
    pub fn new(host: String, pane: String, tx: WeakSender<FromLocal>) -> MachinePty {
        MachinePty { host, pane, tx }
    }

    /// Queues `msg` for the link. A full queue is `WouldBlock`, and a link that has ended is
    /// `NotConnected`.
    fn send(&self, msg: FromLocal) -> io::Result<()> {
        let not_connected = || {
            io::Error::new(
                io::ErrorKind::NotConnected,
                format!("{} is not connected", self.host),
            )
        };
        let tx = self.tx.upgrade().ok_or_else(not_connected)?;
        tx.try_send(msg).map_err(|e| match e {
            TrySendError::Full(_) => io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("the link to {} is full", self.host),
            ),
            TrySendError::Closed(_) => not_connected(),
        })
    }
}

impl PtyHandle for MachinePty {
    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        self.send(FromLocal::Input {
            pane: self.pane.clone(),
            bytes: bytes.to_vec(),
        })
    }

    fn resize(&mut self, size: Size) -> io::Result<()> {
        self.send(FromLocal::Resize(PaneSize {
            pane: self.pane.clone(),
            cols: size.cols,
            rows: size.rows,
        }))
    }

    fn kill(&mut self) {}

    fn pid(&self) -> Option<u32> {
        None
    }

    fn raw_fd(&self) -> Option<RawFd> {
        None
    }

    fn exit_status(&mut self) -> Option<i32> {
        None
    }

    fn pause_reader(&mut self) {}

    fn resume_reader(&mut self) {}

    fn hand_over(self: Box<Self>) -> Option<HandedPty> {
        None
    }

    /// The machine's emulator is the one the program talks to, so it answers the program's
    /// queries, and this server's answers are dropped.
    fn answers_queries(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    fn pty(tx: &mpsc::Sender<FromLocal>) -> MachinePty {
        MachinePty::new("devbox".to_string(), "p_0001".to_string(), tx.downgrade())
    }

    #[test]
    fn a_write_is_input_for_the_machine_s_pane() {
        let (tx, mut rx) = mpsc::channel(4);
        let mut pty = pty(&tx);
        pty.write(b"ls\r").unwrap();
        pty.write(b"").unwrap();
        assert_eq!(
            rx.try_recv().unwrap(),
            FromLocal::Input {
                pane: "p_0001".to_string(),
                bytes: b"ls\r".to_vec(),
            }
        );
        assert!(rx.try_recv().is_err(), "an empty write sent something");
    }

    #[test]
    fn a_resize_tells_the_machine_the_pane_s_size() {
        let (tx, mut rx) = mpsc::channel(4);
        pty(&tx).resize(Size { cols: 90, rows: 30 }).unwrap();
        assert_eq!(
            rx.try_recv().unwrap(),
            FromLocal::Resize(PaneSize {
                pane: "p_0001".to_string(),
                cols: 90,
                rows: 30,
            })
        );
    }

    #[test]
    fn a_full_link_would_block_and_an_ended_one_is_not_connected() {
        let (tx, _rx) = mpsc::channel(1);
        let mut pty = pty(&tx);
        pty.write(b"a").unwrap();
        assert_eq!(
            pty.write(b"b").unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(tx);
        let err = pty.write(b"c").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotConnected);
        assert_eq!(err.to_string(), "devbox is not connected");
    }

    #[test]
    fn a_machine_pane_answers_no_query_and_has_no_process() {
        let (tx, _rx) = mpsc::channel(1);
        let pty = Box::new(pty(&tx));
        assert!(!pty.answers_queries());
        assert_eq!(pty.pid(), None);
        assert_eq!(pty.raw_fd(), None);
        assert!(pty.hand_over().is_none());
    }
}
