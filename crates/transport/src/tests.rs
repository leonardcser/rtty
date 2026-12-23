use super::*;
use rtty_protocol::{Mode, Size};
fn options() -> Options {
    Options {
        size: Size::new(80, 24).unwrap(),
        mode: Mode::Screen { fps: 60 },
        command: vec![],
    }
}

pub async fn listener() -> (Listener, Ticket) {
    let listener = Listener::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let mut bytes = vec![];
    listener.bootstrap(&mut bytes).unwrap();
    let ticket = read_ticket(&mut bytes.as_slice()).await.unwrap();
    (listener, ticket)
}

#[tokio::test]
async fn automatic_ports_share_the_mosh_range_but_explicit_ports_are_exact() {
    let (_first, a) = listener().await;
    let (_second, b) = listener().await;
    assert!((60000..=61000).contains(&a.address.port()));
    assert!((60000..=61000).contains(&b.address.port()));
    assert_ne!(a.address.port(), b.address.port());
    assert!(Listener::bind(a.address).is_err());
}

pub fn native_options() -> Options {
    Options {
        mode: Mode::Native {
            term: "xterm".into(),
            colorterm: "truecolor".into(),
        },
        ..options()
    }
}

#[tokio::test]
async fn legacy_servers_use_their_negotiated_codec_without_recovery() {
    use rtty_protocol::Codec;
    let raw = b"rtty/1".to_vec();
    for (protocols, codec) in [
        (vec![b"rtty/1-zstd".to_vec(), raw.clone()], Codec::Zstd),
        (vec![b"rtty/1-lz4".to_vec(), raw.clone()], Codec::Lz4),
        (vec![raw], Codec::Raw),
    ] {
        let (server, mut ticket) = listener().await;
        let (cfg, cert) =
            security::server_with_protocols(security::provider(false), protocols).unwrap();
        server.endpoint.set_server_config(Some(cfg));
        ticket.certificate = cert;
        let (client, accepted) =
            tokio::join!(Client::connect(ticket, native_options()), server.accept());
        let (_input, mut replies) = client.unwrap().split();
        let (mut server, _) = accepted.unwrap();
        assert_eq!(
            security::negotiated(&server.output.link.conn, true),
            security::Features {
                codec,
                input_copies: false,
                output_copies: false,
                probes: false,
            }
        );
        server.output.write(vec![42; 192]).await.unwrap();
        server.output.finish(7).await.unwrap();
        let output = replies.recv().await.unwrap();
        assert!(matches!(output, Reply::Output(data) if data == [42; 192]));
        assert!(matches!(replies.recv().await.unwrap(), Reply::Exit(7)));
    }
}

#[tokio::test]
async fn recovery_peers_without_screen_zstd_use_lz4_for_frames() {
    let (server, mut ticket) = listener().await;
    let (cfg, cert) = security::server_with_protocols(
        security::provider(false),
        vec![b"rtty/1-zstd-recovery".to_vec()],
    )
    .unwrap();
    server.endpoint.set_server_config(Some(cfg));
    ticket.certificate = cert;
    let (client, accepted) = tokio::join!(Client::connect(ticket, options()), server.accept());
    let mut client = client.unwrap();
    let (server, opts) = accepted.unwrap();
    assert!(matches!(server.output.encoder, Encoder::Lz4));
    let (mut session, _writer) = server.start();
    let text = "color".repeat(1000);
    let frame = Frame::new(2, 1, opts.size, text.clone()).unwrap();
    assert!(session.publish(frame, None).unwrap());
    let Reply::Frame(delta) = timeout(Duration::from_secs(2), client.recv())
        .await
        .unwrap()
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(delta.bytes().unwrap(), text.as_bytes());
}

#[tokio::test]
async fn native_recv_fills_gaps_before_the_stream_and_ignores_duplicates() {
    let (server, ticket) = listener().await;
    let (client, accepted) =
        tokio::join!(Client::connect(ticket, native_options()), server.accept());
    let mut client = client.unwrap();
    let (mut server, _) = accepted.unwrap();
    // The copies arrive out of order before any reliable output. The stream
    // then catches up and delivers one message that has no copy.
    for (id, byte) in [(1u64, b'b'), (0, b'a'), (1, b'b')] {
        let packet = encode(&(id, Reply::Output(vec![byte]))).unwrap();
        server
            .output
            .link
            .conn
            .send_datagram(packet.into())
            .unwrap();
    }
    timeout(Duration::from_secs(2), async {
        for byte in b"ab" {
            assert!(matches!(client.recv().await.unwrap(), Reply::Output(data) if data == [*byte]));
        }
        for byte in b"abc" {
            server.output.write(vec![*byte]).await.unwrap();
        }
        server.output.finish(9).await.unwrap();
        assert!(matches!(client.recv().await.unwrap(), Reply::Output(data) if data == b"c"));
        assert!(matches!(client.recv().await.unwrap(), Reply::Exit(9)));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn full_color_burst_larger_than_the_send_window_arrives_intact() {
    let (server, ticket) = listener().await;
    let (client, accepted) =
        tokio::join!(Client::connect(ticket, native_options()), server.accept());
    let mut client = client.unwrap();
    let (mut server, _) = accepted.unwrap();
    assert!(matches!(server.output.encoder, Encoder::ZstdHistory(_)));
    let bytes = b"\x1b[38;2;127;1;255mA".repeat(6000);
    let color = b"\x1b[38;2;127;1;255mA".repeat(500);
    let send = async {
        server.output.write(color.clone()).await.unwrap();
        for _ in 0..12 {
            server.output.write(bytes.clone()).await.unwrap();
        }
        server.output.finish(0).await.unwrap();
    };
    let receive = async {
        assert!(matches!(client.recv().await.unwrap(), Reply::Output(data) if data == color));
        for _ in 0..12 {
            assert!(matches!(client.recv().await.unwrap(), Reply::Output(data) if data == bytes));
        }
        assert!(matches!(client.recv().await.unwrap(), Reply::Exit(0)));
    };
    timeout(Duration::from_secs(5), async {
        tokio::join!(send, receive)
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn hybrid_session_authenticates_and_delivers_input() {
    let (server, ticket) = listener().await;
    let size = Size::new(80, 24).unwrap();
    let (client, accepted) = tokio::join!(Client::connect(ticket, options()), server.accept());
    let mut client = client.unwrap();
    let (server, negotiated) = accepted.unwrap();
    assert_eq!(negotiated.size, size);
    assert!(matches!(negotiated.mode, Mode::Screen { fps: 60 }));
    assert!(matches!(server.output.encoder, Encoder::Zstd(_)));
    let (mut session, writer) = server.start();
    let task = tokio::spawn(writer);
    // A probe is not a screen update.
    session.link.conn.send_datagram(Vec::new().into()).unwrap();
    client.send(Event::Input(vec![0, 1, 255])).await.unwrap();
    assert_eq!(
        session.events.recv().await.unwrap(),
        Event::Input(vec![0, 1, 255])
    );
    assert!(
        session
            .publish(Frame::new(2, 1, size, "hello".repeat(1000)).unwrap(), None)
            .unwrap()
    );
    assert!(
        matches!(client.recv().await.unwrap(),Reply::Frame(f) if f.id==2 && f.bytes().unwrap()==b"hello".repeat(1000))
    );
    assert!(
        !session
            .publish(
                Frame::new(3, 0, size, "final".repeat(1000)).unwrap(),
                Some(42)
            )
            .unwrap()
    );
    assert!(
        matches!(client.recv().await.unwrap(),Reply::Frame(f) if f.id==3 && f.bytes().unwrap()==b"final".repeat(1000))
    );
    assert!(matches!(client.recv().await.unwrap(), Reply::Exit(42)));
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn classical_only_server_is_accepted_unless_pq_is_required() {
    for strict in [false, true] {
        let (server, mut ticket) = listener().await;
        let mut provider = rustls::crypto::aws_lc_rs::default_provider();
        provider.kx_groups = vec![rustls::crypto::aws_lc_rs::kx_group::X25519];
        let (cfg, cert) = security::server_config(Arc::new(provider)).unwrap();
        server.endpoint.set_server_config(Some(cfg));
        ticket.certificate = cert;
        let (client, accepted) = tokio::join!(
            Client::connect_with_policy(ticket, options(), strict),
            server.accept()
        );
        assert_eq!(accepted.is_ok(), !strict);
        assert_eq!(client.is_ok(), !strict);
        if let Err(err) = client {
            assert!(!err.is::<QuicTimeout>());
        }
    }
}

#[tokio::test]
async fn strict_client_connects_to_default_server() {
    let (server, ticket) = listener().await;
    let (client, accepted) = tokio::join!(
        Client::connect_with_policy(ticket, options(), true),
        server.accept()
    );
    assert!(client.is_ok() && accepted.is_ok());
}

#[tokio::test]
async fn wrong_ticket_secret_is_rejected() {
    let (server, mut ticket) = listener().await;
    ticket.token[0] ^= 1;
    let (client, accepted) = tokio::join!(Client::connect(ticket, options()), server.accept());
    assert!(client.is_err());
    assert!(matches!(accepted,Err(e) if e.to_string().contains("authentication failed")));
}

#[tokio::test]
async fn untrusted_server_certificate_is_rejected() {
    let (server, mut ticket) = listener().await;
    ticket.certificate = security::server_config(security::provider(false))
        .unwrap()
        .1;
    let (client, accepted) = tokio::join!(Client::connect(ticket, options()), server.accept());
    assert!(client.is_err());
    assert!(accepted.is_err());
}
