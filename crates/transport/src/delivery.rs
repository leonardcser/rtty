//! Ordered messages over one reliable stream. On lossy paths a datagram can
//! deliver a small message before QUIC notices the loss and retransmits.
//! The stream always carries every message, and each is delivered once.
use crate::{framing, outage::Link, stream_error};
use anyhow::Result;
use quinn::{Connection, RecvStream, SendStream};
use rtty_protocol::{decode, encode, encode_framed};
use serde::{Serialize, de::DeserializeOwned};
use std::{collections::BTreeMap, time::Duration};
use tokio::{
    sync::mpsc,
    time::{Instant, sleep_until},
};

// Long enough to leave in a later packet, which a short burst of loss may spare.
const COPY_DELAY: Duration = Duration::from_millis(2);
// Limit duplication to keystrokes and small updates, not bulk redraws.
const COPY_LIMIT: usize = 256;
const RECOVERY_PACKETS: u64 = 128;
// Copies waiting to be sent. Beyond this, output is too busy to need them.
const PENDING: usize = 8;
// Messages that may overtake a missing one.
const LOOKAHEAD: u64 = 64;

/// When to send a second copy of a small message.
#[derive(Clone, Copy, PartialEq)]
pub enum Copy {
    AfterLoss,
    Always,
}

pub struct Sender {
    stream: SendStream,
    next: u64,
    copies: Option<Copies>,
    link: Link,
}

struct Copies {
    conn: Connection,
    tx: mpsc::Sender<(Instant, Vec<u8>)>,
    lost: u64,
    until: u64,
}

impl Copies {
    fn active(&mut self) -> bool {
        let path = self.conn.stats().path;
        if path.lost_packets != self.lost {
            self.lost = path.lost_packets;
            self.until = path.sent_packets + RECOVERY_PACKETS;
        }
        path.sent_packets < self.until
    }
}

impl Sender {
    pub fn new(stream: SendStream, link: Link, copies: bool) -> Self {
        let copies = copies.then(|| {
            let conn = link.conn.clone();
            let (tx, mut rx) = mpsc::channel::<(Instant, Vec<u8>)>(PENDING);
            let copies = Copies {
                conn: conn.clone(),
                tx,
                lost: 0,
                until: 0,
            };
            tokio::spawn(async move {
                while let Some((due, copy)) = rx.recv().await {
                    sleep_until(due).await;
                    // Too large for this path, or closed: the stream has it.
                    let _ = conn.send_datagram(copy.into());
                }
            });
            copies
        });
        Self {
            stream,
            next: 0,
            copies,
            link,
        }
    }

    pub async fn send(&mut self, message: &impl Serialize, copy: Copy) -> Result<()> {
        let framed = encode_framed(message)?;
        let id = self.next;
        self.next += 1;
        if framed.len() <= COPY_LIMIT
            && let Some(copies) = &mut self.copies
            && (copies.active() || copy == Copy::Always)
            && let Ok(slot) = copies.tx.try_reserve()
        {
            let mut copy = encode(&id)?;
            copy.extend_from_slice(&framed[4..]);
            self.stream.write_chunk(framed.into()).await?;
            slot.send((Instant::now() + COPY_DELAY, copy));
        } else {
            self.stream.write_chunk(framed.into()).await?;
        }
        self.link.sent();
        Ok(())
    }

    /// Wait until the peer has every message, or has gone.
    pub async fn finish(mut self) -> Result<()> {
        self.stream.finish()?;
        let _ = self.stream.stopped().await;
        Ok(())
    }
}

/// Restores order across both paths and drops whatever arrives second.
struct Order<T> {
    next: u64,
    early: BTreeMap<u64, T>,
}

impl<T> Order<T> {
    fn new() -> Self {
        Self {
            next: 0,
            early: BTreeMap::new(),
        }
    }
    fn insert(&mut self, id: u64, message: T) {
        if (self.next..self.next + LOOKAHEAD).contains(&id) {
            self.early.insert(id, message);
        }
    }
    fn pop(&mut self) -> Option<T> {
        let message = self.early.remove(&self.next)?;
        self.next += 1;
        Some(message)
    }
}

/// Receive messages from the stream, and from copies if the peer sends them.
pub fn receive<T: DeserializeOwned + Send + 'static>(
    mut stream: RecvStream,
    max: usize,
    link: Link,
    copies: bool,
) -> mpsc::Receiver<Result<T>> {
    let (tx, rx) = mpsc::channel(8);
    tokio::spawn(async move {
        let mut order = Order::new();
        for index in 0u64.. {
            // read_exact can consume a partial frame. Keep this same read alive
            // across datagrams rather than cancelling it or buffering a second queue.
            let read = framing::read(&mut stream, max);
            tokio::pin!(read);
            loop {
                let reliable = tokio::select! {
                    biased;
                    _ = tx.closed() => return,
                    message = &mut read => {
                        match message {
                            Ok(message) => order.insert(index, message),
                            Err(error) => {
                                let _ = tx.send(Err(stream_error(&link.conn, error))).await;
                                return;
                            }
                        }
                        true
                    }
                    Ok(packet) = link.read_datagram(), if copies => {
                        if let Ok((id, message)) = decode(&packet) {
                            order.insert(id, message);
                        }
                        false
                    }
                };
                while let Some(message) = order.pop() {
                    if tx.send(Ok(message)).await.is_err() {
                        return;
                    }
                }
                if reliable {
                    break;
                }
            }
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_message_is_delivered_once_and_in_order() {
        let mut order = Order::new();
        let mut delivered = Vec::new();
        // The stream is stuck on 1 while copies of 1 and 2 arrive.
        for id in [0, 2, 1, 1, 2, 3] {
            order.insert(id, id);
            delivered.extend(std::iter::from_fn(|| order.pop()));
        }
        assert_eq!(delivered, [0, 1, 2, 3]);
        assert!(order.early.is_empty());
    }

    #[test]
    fn copies_far_ahead_are_not_kept() {
        let mut order = Order::new();
        order.insert(LOOKAHEAD, ());
        assert!(order.early.is_empty());
    }
}
