//! Single-use SSH bootstrap followed by an authenticated QUIC session.
mod delivery;
mod framing;
mod outage;
mod roaming;
mod security;
use anyhow::{Context, Result, ensure};
use delivery::{Copy, Sender};
use outage::{Link, Outage};
use quinn::{Connection, ConnectionError, Endpoint, TransportConfig};
use rtty_protocol::{
    Decoder, Encoder, Event, Frame, Hello, MAX_CONTROL, MAX_PACKET, Mode, Options, Reply, Ticket,
    VERSION, decode, encode,
};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use subtle::ConstantTimeEq;
use tokio::{
    io::AsyncRead,
    sync::{mpsc, watch},
    time::timeout,
};

const TIMEOUT: Duration = Duration::from_secs(12);

const DEFAULT_IDLE: Duration = Duration::from_secs(15 * 60);

fn settings(idle: Duration, outage: &Outage) -> Arc<TransportConfig> {
    let mut cfg = TransportConfig::default();
    cfg.keep_alive_interval(Some(Duration::from_secs(2)))
        .max_idle_timeout(Some(idle.try_into().expect("valid QUIC timeout")))
        .max_concurrent_uni_streams(0u8.into())
        .max_concurrent_bidi_streams(1u8.into())
        .datagram_send_buffer_size(4096)
        .send_window(256 * 1024)
        .congestion_controller_factory(Arc::new(outage.clone()));
    Arc::new(cfg)
}

pub struct Listener {
    endpoint: Endpoint,
    ticket: Ticket,
    outage: Outage,
}

impl Listener {
    /// Port zero selects a free port in the standard Mosh UDP range.
    pub fn bind(mut address: SocketAddr) -> Result<Self> {
        let (mut config, certificate) = security::server_config(security::provider(false))?;
        let outage = Outage::default();
        config.transport_config(settings(DEFAULT_IDLE, &outage));
        let automatic = address.port() == 0;
        let mut ports = 60000..=61000;
        // Bind directly so concurrent sessions cannot claim the same free port.
        let endpoint = loop {
            if automatic {
                address.set_port(ports.next().context("no free UDP port in 60000-61000")?);
            }
            match Endpoint::server(config.clone(), address) {
                Ok(endpoint) => break endpoint,
                Err(e) if automatic && e.kind() == std::io::ErrorKind::AddrInUse => continue,
                Err(e) => return Err(e).with_context(|| format!("binding UDP {address}")),
            }
        };
        let mut token = [0; 32];
        getrandom::fill(&mut token)?;
        let ticket = Ticket {
            version: VERSION,
            address: endpoint.local_addr()?,
            certificate,
            token,
        };
        Ok(Self {
            endpoint,
            ticket,
            outage,
        })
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
            let native = matches!(hello.options.mode, Mode::Native { .. });
            let features = security::negotiated(&conn, native);
            let link = Link::new(conn, self.outage, features.probes);
            let events = delivery::receive(recv, MAX_CONTROL, link.clone(), features.input_copies);
            let server = Server {
                events: Events(events),
                output: Output {
                    _endpoint: self.endpoint,
                    encoder: features.codec.encoder()?,
                    send: Sender::new(send, link.clone(), features.output_copies),
                    link,
                    next_window_check: std::time::Instant::now(),
                },
            };
            Ok((server, hello.options))
        })
        .await
        .context("no authenticated client before timeout")?
    }
}

pub fn write_ticket(ticket: &Ticket, mut out: impl std::io::Write) -> Result<()> {
    out.write_all(&rtty_protocol::encode_framed(ticket)?)?;
    out.flush()?;
    Ok(())
}

pub async fn read_ticket(input: &mut (impl AsyncRead + Unpin)) -> Result<Ticket> {
    let ticket: Ticket = framing::read(input, MAX_CONTROL).await?;
    ensure!(ticket.version == VERSION, "incompatible rtty version");
    Ok(ticket)
}

pub struct Client {
    input: ClientInput,
    replies: Replies,
}

pub struct Replies {
    rx: mpsc::Receiver<Result<Reply>>,
    decoder: Decoder,
    // In native mode delivery owns the datagram queue.
    screen: Option<Link>,
}

impl Replies {
    /// Safe to cancel: a reply is either returned or left in the queue.
    pub async fn recv(&mut self) -> Result<Reply> {
        let reliable = async { self.rx.recv().await.context("reply stream closed")? };
        let reply = if let Some(link) = &self.screen {
            tokio::select! {
                message = reliable => message?,
                // Drain buffered reliable output, including Exit, after QUIC closes.
                Ok(packet) = link.read_datagram() => Reply::Frame(decode(&packet)?),
            }
        } else {
            reliable.await?
        };
        self.decoder.decode(reply)
    }
}

pub struct ClientInput {
    _endpoint: Endpoint,
    conn: Connection,
    send: Sender,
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

#[derive(Debug)]
pub struct SessionExpired;
impl std::fmt::Display for SessionExpired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RTTY session timed out")
    }
}

fn stream_error(conn: &Connection, error: anyhow::Error) -> anyhow::Error {
    // The roaming monitor closes locally on expiry during suspend. On an
    // intentional disconnect the caller discards the reader's final error.
    // A server that expired first no longer knows the session and resets it.
    match conn.close_reason() {
        Some(
            ConnectionError::TimedOut | ConnectionError::LocallyClosed | ConnectionError::Reset,
        ) => error.context(SessionExpired),
        _ => error,
    }
}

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
        Self::connect_with_idle(ticket, options, require_pq, DEFAULT_IDLE).await
    }

    pub async fn connect_with_idle(
        ticket: Ticket,
        options: Options,
        require_pq: bool,
        idle: Duration,
    ) -> Result<Self> {
        ensure!(
            !idle.is_zero() && idle <= DEFAULT_IDLE,
            "invalid idle timeout"
        );
        timeout(TIMEOUT, async {
            let bind = if ticket.address.is_ipv4() {
                "0.0.0.0:0"
            } else {
                "[::]:0"
            };
            let endpoint = Endpoint::client(bind.parse()?)?;
            let mut config =
                security::client_config(ticket.certificate, security::provider(require_pq))?;
            let outage = Outage::default();
            config.transport_config(settings(idle, &outage));
            let connecting = endpoint.connect_with(config, ticket.address, security::NAME)?;
            let conn = timeout(Duration::from_secs(5), connecting)
                .await
                .map_err(|_| QuicTimeout)??;
            let native = matches!(options.mode, Mode::Native { .. });
            let features = security::negotiated(&conn, native);
            let decoder = features.codec.decoder()?;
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
            let link = Link::new(conn.clone(), outage, features.probes);
            let replies = delivery::receive(recv, MAX_PACKET, link.clone(), features.output_copies);
            tokio::spawn(roaming::monitor(
                endpoint.clone(),
                conn.clone(),
                bind.parse()?,
                idle,
            ));
            Ok(Self {
                replies: Replies {
                    rx: replies,
                    decoder,
                    screen: (!native).then(|| link.clone()),
                },
                input: ClientInput {
                    _endpoint: endpoint,
                    send: Sender::new(send, link, features.input_copies),
                    conn,
                },
            })
        })
        .await
        .context("QUIC session authentication timed out")?
    }

    /// Separate terminal output from the keyboard so they cannot block each other.
    pub fn split(self) -> (ClientInput, Replies) {
        (self.input, self.replies)
    }

    pub async fn send(&mut self, event: Event) -> Result<()> {
        self.input.send(event).await
    }

    pub async fn recv(&mut self) -> Result<Reply> {
        self.replies.recv().await
    }
}

impl ClientInput {
    pub fn rtt(&self) -> Duration {
        self.conn.rtt()
    }
    pub async fn send(&mut self, event: Event) -> Result<()> {
        // Keys are rare and tiny. Copying each one hides even the first loss.
        let copy = match &event {
            Event::Input(bytes) if bytes.len() <= 32 => Copy::Always,
            _ => Copy::AfterLoss,
        };
        self.send
            .send(&event, copy)
            .await
            .map_err(|e| stream_error(&self.conn, e))
    }
}

impl Drop for ClientInput {
    fn drop(&mut self) {
        // Explicit close replaces Quinn's original failure with LocallyClosed.
        if self.conn.close_reason().is_none() {
            self.conn.close(0u8.into(), b"done");
        }
    }
}

pub struct Server {
    pub events: Events,
    pub output: Output,
}

pub struct Events(mpsc::Receiver<Result<Event>>);

impl Events {
    pub async fn recv(&mut self) -> Result<Event> {
        self.0.recv().await.context("input closed")?
    }
}

pub struct Output {
    _endpoint: Endpoint,
    link: Link,
    send: Sender,
    encoder: Encoder,
    next_window_check: std::time::Instant,
}

#[derive(Clone)]
struct Reliable {
    frame: Frame,
    exit: Option<u32>,
}

pub struct Session {
    link: Link,
    pub events: Events,
    latest: watch::Sender<Option<Reliable>>,
    encoder: Encoder,
}

impl Output {
    async fn send(&mut self, reply: Reply) -> Result<()> {
        // Keep one congestion window in flight with a little headroom for
        // the next write. Excess backlog delays echoes behind stale redraws.
        let now = std::time::Instant::now();
        if now >= self.next_window_check {
            let window = self.link.conn.stats().path.cwnd;
            self.link
                .conn
                .set_send_window((window + 4096).clamp(12 * 1024, 1024 * 1024));
            self.next_window_check = now + Duration::from_millis(25);
        }
        self.send.send(&reply, Copy::AfterLoss).await
    }
    pub async fn write(&mut self, bytes: Vec<u8>) -> Result<()> {
        let reply = self.encoder.output(bytes)?;
        self.send(reply).await
    }
    pub async fn finish(mut self, code: u32) -> Result<()> {
        self.send.send(&Reply::Exit(code), Copy::AfterLoss).await?;
        let _ = timeout(Duration::from_secs(2), self.send.finish()).await;
        Ok(())
    }
}

impl Server {
    /// Screen updates have one replaceable pending slot. The last snapshot
    /// must be delivered before the exit status.
    pub fn start(mut self) -> (Session, impl Future<Output = Result<()>>) {
        let (latest, mut rx) = watch::channel(None::<Reliable>);
        let session = Session {
            link: self.output.link.clone(),
            events: self.events,
            encoder: std::mem::replace(&mut self.output.encoder, Encoder::Raw),
            latest,
        };
        let writer = async move {
            let mut output = self.output;
            loop {
                rx.changed().await?;
                let current = rx.borrow_and_update().clone().context("missing frame")?;
                output.send(Reply::Frame(current.frame)).await?;
                if let Some(code) = current.exit {
                    return output.finish(code).await;
                }
            }
        };
        (session, writer)
    }
}

impl Session {
    pub fn retry_delay(&self) -> Duration {
        (self.link.conn.rtt() * 2).clamp(Duration::from_millis(80), Duration::from_secs(1))
    }
    /// True when the update may be lost and needs an idle repair timer.
    pub fn publish(&mut self, mut frame: Frame, exit: Option<u32>) -> Result<bool> {
        frame.compress(&mut self.encoder);
        if frame.base != 0 && exit.is_none() {
            let bytes = encode(&frame)?;
            if bytes.len() <= self.link.conn.max_datagram_size().unwrap_or(0) {
                self.link.send_datagram(bytes)?;
                return Ok(true);
            }
        }
        self.latest.send_replace(Some(Reliable { frame, exit }));
        Ok(false)
    }
}

#[cfg(test)]
mod tests;
