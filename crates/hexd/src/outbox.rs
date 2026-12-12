//! A client's outgoing queue, with a limit.
//!
//! Everything hexd says to a client goes through an unbounded channel to a
//! task that writes it to the socket. If the client stops reading (a hung
//! window, a debugger, or a program that connected and never reads), the
//! socket's buffer fills, the writing task blocks, and the channel grows
//! without end while PTY output keeps arriving: hexd's memory is the limit.
//!
//! [`Outbox`] keeps the same `send` as the channel and counts the bytes that
//! are waiting. Past [`MAX_QUEUED_BYTES`] it refuses messages and wakes the
//! connection's loop, which drops the client; one that is that far behind is
//! not coming back, and a client that reconnects gets a fresh snapshot of
//! every session anyway.

use hex_protocol::DaemonMsg;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::{Notify, mpsc};

/// How much may wait for one client. Terminal output is the bulk of it, and
/// a client that is 64 MiB behind is not slow, it is gone.
pub const MAX_QUEUED_BYTES: usize = 64 * 1024 * 1024;

/// What a message adds to the queue: exact for terminal output, which is the
/// only message that can be large and frequent, a rough figure for the rest.
fn weight(msg: &DaemonMsg) -> usize {
    match msg {
        DaemonMsg::Output { data, .. } => data.len() + 64,
        _ => 1024,
    }
}

/// Why a message wasn't queued: the client is gone, or too far behind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gone;

#[derive(Clone)]
pub struct Outbox {
    tx: mpsc::UnboundedSender<DaemonMsg>,
    queued: Arc<AtomicUsize>,
    limit: usize,
    overflow: Arc<Notify>,
}

/// The receiving end, for the task that writes to the socket.
pub struct Writer {
    rx: mpsc::UnboundedReceiver<DaemonMsg>,
    queued: Arc<AtomicUsize>,
}

/// A queue holding at most `limit` bytes, and the notice that it overflowed.
pub fn channel(limit: usize) -> (Outbox, Writer, Arc<Notify>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let queued = Arc::new(AtomicUsize::new(0));
    let overflow = Arc::new(Notify::new());
    (
        Outbox {
            tx,
            queued: queued.clone(),
            limit,
            overflow: overflow.clone(),
        },
        Writer { rx, queued },
        overflow,
    )
}

impl Outbox {
    /// Queue `msg`. An error means the client is gone or too far behind:
    /// senders stop, as they did when the channel closed.
    pub fn send(&self, msg: DaemonMsg) -> Result<(), Gone> {
        let w = weight(&msg);
        if self.queued.fetch_add(w, Ordering::SeqCst) + w > self.limit {
            self.queued.fetch_sub(w, Ordering::SeqCst);
            self.overflow.notify_one();
            return Err(Gone);
        }
        self.tx.send(msg).map_err(|_| {
            self.queued.fetch_sub(w, Ordering::SeqCst);
            Gone
        })
    }
}

impl Writer {
    pub async fn recv(&mut self) -> Option<DaemonMsg> {
        let msg = self.rx.recv().await?;
        self.queued.fetch_sub(weight(&msg), Ordering::SeqCst);
        Some(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_protocol::SessionId;

    fn output(len: usize) -> DaemonMsg {
        DaemonMsg::Output {
            session: SessionId::new(),
            data: vec![0; len],
        }
    }

    #[tokio::test]
    async fn a_client_that_never_reads_is_cut_off_instead_of_growing_forever() {
        let (tx, mut rx, overflow) = channel(10_000);
        // Output the writer never takes: the queue fills at the limit.
        let mut sent = 0;
        while tx.send(output(1_000)).is_ok() {
            sent += 1;
            assert!(sent < 100, "never stopped");
        }
        assert_eq!(sent, 9, "(1000 + 64 bytes each) fits nine under 10000");
        // The connection's loop is woken to drop it.
        tokio::time::timeout(std::time::Duration::from_secs(1), overflow.notified())
            .await
            .expect("overflow wasn't signalled");
        // What was queued is still delivered, and room comes back as it is.
        for _ in 0..9 {
            assert!(rx.recv().await.is_some());
        }
        assert!(tx.send(output(1_000)).is_ok());
    }

    #[tokio::test]
    async fn a_client_that_keeps_up_never_overflows() {
        let (tx, mut rx, overflow) = channel(10_000);
        for _ in 0..1_000 {
            tx.send(output(4_000)).unwrap();
            assert!(rx.recv().await.is_some());
        }
        // Not signalled: nothing is waiting for it.
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), overflow.notified())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_closed_queue_is_an_error_and_leaves_no_count_behind() {
        let (tx, rx, _) = channel(10_000);
        drop(rx);
        assert!(tx.send(output(100)).is_err());
        assert_eq!(tx.queued.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn only_output_is_weighed_by_its_size() {
        assert_eq!(weight(&output(5_000)), 5_064);
        assert_eq!(
            weight(&DaemonMsg::Error {
                req: None,
                message: "x".into()
            }),
            1024
        );
    }
}
