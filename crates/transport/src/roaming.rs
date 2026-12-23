//! Keep stream offsets and session keys intact while the client's path changes.
use quinn::{Connection, Endpoint};
use std::{
    io,
    net::{SocketAddr, UdpSocket},
    time::{Duration, SystemTime},
};
use tokio::time::sleep;

const PROBE_INTERVAL: Duration = Duration::from_secs(6);

fn rebind(endpoint: &Endpoint, bind: SocketAddr) -> io::Result<()> {
    let socket = UdpSocket::bind(bind)?;
    socket.set_nonblocking(true)?;
    // Quinn probes the new route, retaining outstanding reliable stream data.
    endpoint.rebind(socket)
}

pub async fn monitor(endpoint: Endpoint, connection: Connection, bind: SocketAddr, idle: Duration) {
    let mut received = connection.stats().udp_rx.datagrams;
    let mut last_active = SystemTime::now();
    loop {
        tokio::select! {
            _ = connection.closed() => return,
            _ = sleep(PROBE_INTERVAL.min(idle / 2)) => {}
        }
        let current = connection.stats().udp_rx.datagrams;
        // macOS monotonic time excludes sleep. A wall-clock jump alone isn't
        // proof of expiry: give the peer a chance to answer on the new path.
        if last_active.elapsed().is_ok_and(|elapsed| elapsed >= idle) {
            let _ = rebind(&endpoint, bind);
            // Quinn still reads the previous socket. Drain queued pre-wake
            // packets before measuring a full keepalive interval.
            sleep(Duration::from_secs(1)).await;
            let baseline = connection.stats().udp_rx.datagrams;
            tokio::select! {
                _ = connection.closed() => return,
                _ = sleep(Duration::from_secs(3)) => {}
            }
            if connection.stats().udp_rx.datagrams == baseline {
                connection.close(0u8.into(), b"idle timeout");
                return;
            }
        } else if current == received {
            let _ = rebind(&endpoint, bind);
            continue;
        }
        received = current;
        last_active = SystemTime::now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Client, Server,
        tests::{listener, native_options},
    };
    use rtty_protocol::{Event, Reply};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    };
    use tokio::{
        net::UdpSocket,
        sync::Notify,
        time::{Instant, timeout},
    };

    /// Forwards packets between one client and the server, unless blocked.
    struct Relay {
        address: SocketAddr,
        blocked: Arc<AtomicBool>,
        /// Notified when a packet from the client is dropped
        dropped: Arc<Notify>,
    }

    impl Relay {
        async fn start(server: SocketAddr) -> Self {
            let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let address = socket.local_addr().unwrap();
            let blocked = Arc::new(AtomicBool::new(false));
            let dropped = Arc::new(Notify::new());
            let (block, notify) = (blocked.clone(), dropped.clone());
            tokio::spawn(async move {
                let mut buf = [0; 65536];
                let mut client = None;
                loop {
                    let (n, source) = socket.recv_from(&mut buf).await.unwrap();
                    let from_server = source == server;
                    if block.load(Relaxed) {
                        if !from_server {
                            notify.notify_one();
                        }
                        continue;
                    }
                    let to = if from_server {
                        client.unwrap()
                    } else {
                        client = Some(source);
                        server
                    };
                    socket.send_to(&buf[..n], to).await.unwrap();
                }
            });
            Self {
                address,
                blocked,
                dropped,
            }
        }

        fn block(&self, blocked: bool) {
            self.blocked.store(blocked, Relaxed);
        }
    }

    async fn relayed_session(idle: Duration) -> (Relay, Client, Server) {
        let (listener, mut ticket) = listener().await;
        let relay = Relay::start(ticket.address).await;
        ticket.address = relay.address;
        let (client, accepted) = tokio::join!(
            Client::connect_with_idle(ticket, native_options(), false, idle),
            listener.accept()
        );
        (relay, client.unwrap(), accepted.unwrap().0)
    }

    async fn assert_expired(client: &mut Client) {
        let reply = timeout(Duration::from_secs(5), client.recv()).await;
        let error = reply.unwrap().err().expect("session must expire");
        assert!(error.is::<crate::SessionExpired>(), "{error:#}");
    }

    #[tokio::test]
    async fn blackholed_input_is_recovered_exactly_once() {
        let (relay, mut client, mut server) = relayed_session(crate::DEFAULT_IDLE).await;
        let key = |text: &[u8]| Event::Input(text.to_vec());
        timeout(Duration::from_secs(5), async {
            relay.block(true);
            client.send(key(b"first")).await.unwrap();
            relay.dropped.notified().await;
            relay.block(false);
            client.send(key(b"second")).await.unwrap();
            assert_eq!(server.events.recv().await.unwrap(), key(b"first"));
            assert_eq!(server.events.recv().await.unwrap(), key(b"second"));
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn streaming_output_resumes_soon_after_an_outage() {
        let (relay, mut client, mut server) = relayed_session(crate::DEFAULT_IDLE).await;
        tokio::spawn(async move {
            // Incompressible, so that the congestion window fills up.
            let mut noise = vec![0; 8192];
            loop {
                ::aws_lc_rs::rand::fill(&mut noise).unwrap();
                if server.output.write(noise.clone()).await.is_err() {
                    break;
                }
                sleep(Duration::from_millis(5)).await;
            }
        });
        for _ in 0..20 {
            client.recv().await.unwrap();
        }
        relay.block(true);
        // Output that had already arrived ends well before the outage does.
        let outage = async { while client.recv().await.is_ok() {} };
        timeout(Duration::from_millis(2500), outage)
            .await
            .unwrap_err();
        relay.block(false);
        let restored = Instant::now();
        client.recv().await.unwrap();
        let freeze = restored.elapsed();
        assert!(freeze < Duration::from_millis(700), "froze for {freeze:?}");
    }

    #[tokio::test]
    async fn silent_path_reports_session_expiry() {
        let (relay, mut client, _server) = relayed_session(Duration::from_secs(1)).await;
        relay.block(true);
        assert_expired(&mut client).await;
    }

    #[tokio::test]
    async fn returning_to_a_server_that_gave_up_reports_session_expiry() {
        let (relay, mut client, server) = relayed_session(crate::DEFAULT_IDLE).await;
        relay.block(true);
        // The server drops the session, but still answers on its port.
        server.output.link.conn.close(0u8.into(), b"");
        server.output._endpoint.wait_idle().await;
        relay.block(false);
        client.send(Event::Input(b"late".to_vec())).await.unwrap();
        assert_expired(&mut client).await;
    }

    #[tokio::test]
    async fn migrated_path_keeps_the_authenticated_stream_and_input_order() {
        let (listener, ticket) = listener().await;
        let (client, session) =
            tokio::join!(Client::connect(ticket, native_options()), listener.accept());
        let mut client = client.unwrap();
        let (mut server, _) = session.unwrap();
        let initial = server.output.link.conn.remote_address();
        timeout(Duration::from_secs(5), async {
            client.send(Event::Input(vec![1])).await.unwrap();
            assert_eq!(server.events.recv().await.unwrap(), Event::Input(vec![1]));
            rebind(&client.input._endpoint, "127.0.0.1:0".parse().unwrap()).unwrap();
            client.send(Event::Input(vec![2])).await.unwrap();
            assert_eq!(server.events.recv().await.unwrap(), Event::Input(vec![2]));
            assert_ne!(server.output.link.conn.remote_address(), initial);
            server.output.write(b"ok".to_vec()).await.unwrap();
            assert!(matches!(client.recv().await.unwrap(),Reply::Output(bytes) if bytes==b"ok"));
        })
        .await
        .unwrap();
    }
}
