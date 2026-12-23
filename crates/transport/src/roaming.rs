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
    use crate::{Client, Listener, read_ticket};
    use rtty_protocol::{Event, Mode, Options, Reply, Size};
    use tokio::time::timeout;

    #[tokio::test]
    async fn blackholed_input_is_recovered_exactly_once() {
        relayed_session(crate::DEFAULT_IDLE, Outage::Brief).await;
    }

    #[tokio::test]
    async fn silent_path_reports_session_expiry() {
        relayed_session(Duration::from_secs(1), Outage::Permanent).await;
    }

    #[tokio::test]
    async fn returning_to_a_server_that_gave_up_reports_session_expiry() {
        relayed_session(crate::DEFAULT_IDLE, Outage::OutlastsServer).await;
    }

    enum Outage {
        Brief,
        Permanent,
        /// The server drops the session, but still answers on its port.
        OutlastsServer,
    }

    async fn relayed_session(idle: Duration, outage: Outage) {
        use tokio::{net::UdpSocket, sync::oneshot};
        let listener = Listener::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let mut buf = Vec::new();
        listener.bootstrap(&mut buf).unwrap();
        let mut ticket = read_ticket(&mut buf.as_slice()).await.unwrap();
        let server_addr = ticket.address;
        let relay = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        ticket.address = relay.local_addr().unwrap();
        let (pause, mut pause_rx) = oneshot::channel();
        let (paused, paused_rx) = oneshot::channel();
        let (dropped, dropped_rx) = oneshot::channel();
        let (resume, mut resume_rx) = oneshot::channel();
        let proxy = tokio::spawn(async move {
            let mut buf = [0; 65536];
            let mut peer = None;
            let mut blocked = false;
            let mut paused = Some(paused);
            let mut dropped = Some(dropped);
            loop {
                tokio::select! {
                    _=&mut pause_rx, if paused.is_some()=>{
                        blocked=true;
                        paused.take().unwrap().send(()).unwrap();
                    }
                    _=&mut resume_rx, if blocked=>blocked=false,
                    packet=relay.recv_from(&mut buf)=>{
                        let (n,source)=packet.unwrap();
                        if blocked {
                            if source!=server_addr && let Some(signal)=dropped.take(){signal.send(()).unwrap();}
                            continue;
                        }
                        let to=if source==server_addr {peer.unwrap()} else {peer=Some(source);server_addr};
                        relay.send_to(&buf[..n],to).await.unwrap();
                    }
                }
            }
        });
        let options = Options {
            size: Size::new(80, 24).unwrap(),
            mode: Mode::Screen { fps: 60 },
            command: vec![],
        };
        let (client, accepted) = tokio::join!(
            Client::connect_with_idle(ticket, options, false, idle),
            listener.accept()
        );
        let mut client = client.unwrap();
        let (mut server, _) = accepted.unwrap();
        timeout(Duration::from_secs(5), async {
            pause.send(()).unwrap();
            paused_rx.await.unwrap();
            if !matches!(outage, Outage::Brief) {
                if matches!(outage, Outage::OutlastsServer) {
                    server.output.conn.close(0u8.into(), b"");
                    server.output._endpoint.wait_idle().await;
                    resume.send(()).unwrap();
                    client.send(Event::Input(b"late".to_vec())).await.unwrap();
                }
                let err = client.recv().await.err().expect("session must expire");
                assert!(err.is::<crate::SessionExpired>(), "{err:#}");
                return;
            }
            client.send(Event::Input(b"first".to_vec())).await.unwrap();
            dropped_rx.await.unwrap();
            resume.send(()).unwrap();
            client.send(Event::Input(b"second".to_vec())).await.unwrap();
            assert_eq!(
                server.events.recv().await.unwrap(),
                Event::Input(b"first".to_vec())
            );
            assert_eq!(
                server.events.recv().await.unwrap(),
                Event::Input(b"second".to_vec())
            );
        })
        .await
        .unwrap();
        proxy.abort();
    }

    #[tokio::test]
    async fn migrated_path_keeps_the_authenticated_stream_and_input_order() {
        let listener = Listener::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let mut buf = Vec::new();
        listener.bootstrap(&mut buf).unwrap();
        let ticket = read_ticket(&mut buf.as_slice()).await.unwrap();
        let options = Options {
            size: Size::new(80, 24).unwrap(),
            mode: Mode::Native {
                term: "xterm".into(),
                colorterm: String::new(),
            },
            command: vec![],
        };
        let (client, session) = tokio::join!(Client::connect(ticket, options), listener.accept());
        let mut client = client.unwrap();
        let (mut server, _) = session.unwrap();
        let initial = server.output.conn.remote_address();
        timeout(Duration::from_secs(5), async {
            client.send(Event::Input(vec![1])).await.unwrap();
            assert_eq!(server.events.recv().await.unwrap(), Event::Input(vec![1]));
            rebind(&client.input._endpoint, "127.0.0.1:0".parse().unwrap()).unwrap();
            client.send(Event::Input(vec![2])).await.unwrap();
            assert_eq!(server.events.recv().await.unwrap(), Event::Input(vec![2]));
            assert_ne!(server.output.conn.remote_address(), initial);
            server.output.write(b"ok".to_vec()).await.unwrap();
            assert!(matches!(client.recv().await.unwrap(),Reply::Output(bytes) if bytes==b"ok"));
        })
        .await
        .unwrap();
    }
}
