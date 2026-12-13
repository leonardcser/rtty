//! Keep stream offsets and session keys intact while the client's path changes.
use quinn::{Connection, Endpoint};
use std::{
    io,
    net::{SocketAddr, UdpSocket},
    time::Duration,
};
use tokio::time::sleep;

const PROBE_INTERVAL: Duration = Duration::from_secs(6);

fn rebind(endpoint: &Endpoint, bind: SocketAddr) -> io::Result<()> {
    let socket = UdpSocket::bind(bind)?;
    socket.set_nonblocking(true)?;
    // Quinn probes the new route, retaining outstanding reliable stream data.
    endpoint.rebind(socket)
}

pub async fn monitor(endpoint: Endpoint, connection: Connection, bind: SocketAddr) {
    let mut received = connection.stats().udp_rx.datagrams;
    loop {
        tokio::select! {
            _=connection.closed()=>return,
            _=sleep(PROBE_INTERVAL)=>{
                let current=connection.stats().udp_rx.datagrams;
                if current==received {
                    // An interface may still be unavailable. Keep trying until
                    // the connection's negotiated idle timeout expires.
                    let _=rebind(&endpoint,bind);
                }
                received=current;
            }
        }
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
        let (client, accepted) = tokio::join!(Client::connect(ticket, options), listener.accept());
        let mut client = client.unwrap();
        let (mut server, _) = accepted.unwrap();
        timeout(Duration::from_secs(5), async {
            pause.send(()).unwrap();
            paused_rx.await.unwrap();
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
