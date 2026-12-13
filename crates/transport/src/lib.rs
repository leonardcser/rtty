//! Single-use SSH bootstrap followed by an authenticated QUIC session.
mod framing;
mod roaming;
mod security;
use anyhow::{Context, Result, ensure};
use quinn::{Connection, Endpoint, SendStream, TransportConfig};
use rtty_protocol::{
    Event, Frame, Hello, MAX_CONTROL, MAX_PACKET, Options, Reply, Ticket, VERSION, decode, encode,
};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use subtle::ConstantTimeEq;
use tokio::{
    io::AsyncRead,
    sync::{mpsc, watch},
    time::timeout,
};

const TIMEOUT: Duration = Duration::from_secs(12);

fn settings() -> Arc<TransportConfig> {
    let mut cfg = TransportConfig::default();
    cfg.keep_alive_interval(Some(Duration::from_secs(2)))
        .max_idle_timeout(Some(
            Duration::from_secs(15 * 60)
                .try_into()
                .expect("valid QUIC timeout"),
        ))
        .max_concurrent_uni_streams(0u8.into())
        .max_concurrent_bidi_streams(1u8.into())
        .datagram_send_buffer_size(4096)
        .send_window(256 * 1024);
    Arc::new(cfg)
}

pub struct Listener {
    endpoint: Endpoint,
    ticket: Ticket,
}

impl Listener {
    pub fn bind(address: SocketAddr) -> Result<Self> {
        let (mut config, certificate) = security::server_config(security::provider(false))?;
        config.transport_config(settings());
        let endpoint = Endpoint::server(config, address)?;
        let mut token = [0; 32];
        getrandom::fill(&mut token)?;
        let ticket = Ticket {
            version: VERSION,
            address: endpoint.local_addr()?,
            certificate,
            token,
        };
        Ok(Self { endpoint, ticket })
    }

    /// Only write this to a private local pipe or authenticated SSH stdout.
    pub fn bootstrap(&self, out: impl std::io::Write) -> Result<()> {
        write_ticket(&self.ticket, out)
    }

    pub async fn accept(self) -> Result<(Server, Options)> {
        timeout(TIMEOUT, async {
            let conn = self
                .endpoint
                .accept()
                .await
                .context("listener closed")?
                .await?;
            let (mut send, mut recv) = conn.accept_bi().await?;
            let hello: Hello = framing::read(&mut recv, MAX_CONTROL).await?;
            let expected = security::proof(&conn, &self.ticket.token, b"client")?;
            ensure!(
                bool::from(hello.proof.ct_eq(&expected)),
                "client authentication failed"
            );
            ensure!(hello.version == VERSION, "incompatible protocol version");
            hello.options.validate()?;
            let proof = security::proof(&conn, &self.ticket.token, b"server")?;
            framing::write(&mut send, &proof).await?;
            let events = framing::incoming(recv, MAX_CONTROL);
            let server = Server {
                _endpoint: self.endpoint,
                conn,
                events,
                send,
            };
            Ok((server, hello.options))
        })
        .await
        .context("no authenticated client before timeout")?
    }
}

pub fn write_ticket(ticket: &Ticket, mut out: impl std::io::Write) -> Result<()> {
    let data = encode(ticket)?;
    out.write_all(&(data.len() as u32).to_be_bytes())?;
    out.write_all(&data)?;
    out.flush()?;
    Ok(())
}

pub async fn read_ticket(input: &mut (impl AsyncRead + Unpin)) -> Result<Ticket> {
    let ticket: Ticket = framing::read(input, MAX_CONTROL).await?;
    ensure!(ticket.version == VERSION, "incompatible rtty version");
    Ok(ticket)
}

pub struct Client {
    _endpoint: Endpoint,
    conn: Connection,
    send: SendStream,
    replies: mpsc::Receiver<Result<Reply>>,
}

/// Only an initial network timeout is safe to retry over another transport.
/// Once Hello is sent the remote command might already be running.
#[derive(Debug)]
pub struct QuicTimeout;
impl std::fmt::Display for QuicTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("QUIC handshake timed out; check UDP reachability")
    }
}
impl std::error::Error for QuicTimeout {}

impl Client {
    /// Pay the provider's one-time RNG initialization cost while the server starts.
    pub fn prepare_crypto() -> Result<()> {
        aws_lc_rs::rand::fill(&mut [0u8; 1])
            .map_err(|_| anyhow::anyhow!("TLS random source unavailable"))
    }

    pub async fn connect(ticket: Ticket, options: Options) -> Result<Self> {
        Self::connect_with_policy(ticket, options, false).await
    }

    pub async fn connect_with_policy(
        ticket: Ticket,
        options: Options,
        require_pq: bool,
    ) -> Result<Self> {
        timeout(TIMEOUT, async {
            let bind = if ticket.address.is_ipv4() {
                "0.0.0.0:0"
            } else {
                "[::]:0"
            };
            let endpoint = Endpoint::client(bind.parse()?)?;
            let mut config =
                security::client_config(ticket.certificate, security::provider(require_pq))?;
            config.transport_config(settings());
            let connecting = endpoint.connect_with(config, ticket.address, security::NAME)?;
            let conn = timeout(Duration::from_secs(5), connecting)
                .await
                .map_err(|_| QuicTimeout)??;
            let (mut send, mut recv) = conn.open_bi().await?;
            let proof = security::proof(&conn, &ticket.token, b"client")?;
            framing::write(
                &mut send,
                &Hello {
                    version: VERSION,
                    proof,
                    options,
                },
            )
            .await?;
            let reply: [u8; 32] = framing::read(&mut recv, MAX_CONTROL).await?;
            let expected = security::proof(&conn, &ticket.token, b"server")?;
            ensure!(
                bool::from(reply.ct_eq(&expected)),
                "server authentication failed"
            );
            let replies = framing::incoming(recv, MAX_PACKET);
            tokio::spawn(roaming::monitor(
                endpoint.clone(),
                conn.clone(),
                bind.parse()?,
            ));
            Ok(Self {
                _endpoint: endpoint,
                conn,
                send,
                replies,
            })
        })
        .await
        .context("QUIC session authentication timed out")?
    }

    pub async fn send(&mut self, event: Event) -> Result<()> {
        framing::write(&mut self.send, &event).await
    }

    pub async fn recv(&mut self) -> Result<Reply> {
        tokio::select! {
            reply=self.replies.recv()=>reply.context("reply stream closed")?,
            // A closed connection may still have reliable output, including
            // Exit, buffered in the reader. Drain it before reporting EOF.
            Ok(packet)=self.conn.read_datagram()=>Ok(Reply::Frame(decode(&packet)?)),
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.conn.close(0u8.into(), b"done");
    }
}

pub struct Server {
    _endpoint: Endpoint,
    conn: Connection,
    events: mpsc::Receiver<Result<Event>>,
    send: SendStream,
}

struct Reliable {
    frame: Frame,
    exit: Option<u32>,
}

pub struct Session {
    conn: Connection,
    events: mpsc::Receiver<Result<Event>>,
    latest: watch::Sender<Option<Arc<Reliable>>>,
}

impl Server {
    pub async fn event(&mut self) -> Result<Event> {
        self.events.recv().await.context("input closed")?
    }
    pub async fn output(&mut self, bytes: Vec<u8>) -> Result<()> {
        framing::write(&mut self.send, &Reply::Output(bytes)).await
    }
    pub async fn finish(mut self, code: u32) -> Result<()> {
        framing::write(&mut self.send, &Reply::Exit(code)).await?;
        self.send.finish()?;
        let _ = timeout(Duration::from_secs(2), self.send.stopped()).await;
        Ok(())
    }
    /// Reliable output has a single replaceable pending slot, independent of
    /// input processing. A final snapshot and exit status travel together.
    pub fn start(self) -> (Session, impl Future<Output = Result<()>>) {
        let (latest, mut rx) = watch::channel(None::<Arc<Reliable>>);
        let session = Session {
            conn: self.conn,
            events: self.events,
            latest,
        };
        let writer = async move {
            let _endpoint = self._endpoint;
            let mut send = self.send;
            loop {
                rx.changed().await?;
                let current = rx.borrow_and_update().clone().context("missing frame")?;
                framing::write(&mut send, &Reply::Frame(current.frame.clone())).await?;
                if let Some(code) = current.exit {
                    framing::write(&mut send, &Reply::Exit(code)).await?;
                    send.finish()?;
                    let _ = timeout(Duration::from_secs(2), send.stopped()).await;
                    return Ok(());
                }
            }
        };
        (session, writer)
    }
}

impl Session {
    pub async fn event(&mut self) -> Result<Event> {
        self.events.recv().await.context("input closed")?
    }
    pub fn retry_delay(&self) -> Duration {
        (self.conn.rtt() * 2).clamp(Duration::from_millis(80), Duration::from_secs(1))
    }
    /// True when the update may be lost and needs an idle repair timer.
    pub fn publish(&self, frame: Frame, exit: Option<u32>) -> Result<bool> {
        if frame.base != 0 && exit.is_none() {
            let bytes = encode(&frame)?;
            if bytes.len() <= self.conn.max_datagram_size().unwrap_or(0) {
                self.conn.send_datagram(bytes.into())?;
                return Ok(true);
            }
        }
        self.latest
            .send_replace(Some(Arc::new(Reliable { frame, exit })));
        Ok(false)
    }
}

#[cfg(test)]
mod tests;
