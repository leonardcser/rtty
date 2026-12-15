use super::*;
use rtty_protocol::{Reply, Size};
use rtty_screen::{Replica, Update};
use rtty_transport::{Client, Listener, read_ticket};
use std::time::Duration;

async fn session(mode: Mode, script: &str) -> (Client, impl Future<Output = Result<()>> + use<>) {
    let listener = Listener::bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let mut bytes = Vec::new();
    listener.bootstrap(&mut bytes).unwrap();
    let ticket = read_ticket(&mut bytes.as_slice()).await.unwrap();
    let options = Options {
        size: Size::new(80, 24).unwrap(),
        mode,
        command: vec!["/bin/sh".into(), "-c".into(), script.into()],
    };
    let (client, server) = tokio::join!(Client::connect(ticket, options), listener.accept());
    let (server, options) = server.unwrap();
    (client.unwrap(), serve(server, options))
}

fn native_mode() -> Mode {
    Mode::Native {
        term: "xterm-kitty".into(),
        colorterm: "truecolor".into(),
    }
}
async fn collect(client: &mut Client) -> (Vec<u8>, u32) {
    let mut data = vec![];
    loop {
        match client.recv().await.unwrap() {
            Reply::Exit(code) => return (data, code),
            Reply::Output(bytes) => data.extend(bytes),
            _ => panic!("expected native output"),
        }
    }
}

#[tokio::test]
async fn native_preserves_rgb_dim_italics_osc8_and_kitty_apc() {
    let (mut client,server)=session(native_mode(),r#"printf '%s:%s' "$TERM" "$COLORTERM"; printf '\033[2;3;38;2;9;8;7mtext\033[0m\033]8;;https://example.org\007link\033]8;;\007\033_Ga=T,f=24,s=1,v=1;/wAA\033\\'; exit 7"#).await;
    let (res, (data, code)) = tokio::join!(server, collect(&mut client));
    res.unwrap();
    assert_eq!(code, 7);
    assert_eq!(data,b"xterm-kitty:truecolor\x1b[2;3;38;2;9;8;7mtext\x1b[0m\x1b]8;;https://example.org\x07link\x1b]8;;\x07\x1b_Ga=T,f=24,s=1,v=1;/wAA\x1b\\");
}

#[tokio::test]
async fn native_disconnect_does_not_require_draining_output() {
    let (mut client, server) = session(native_mode(), "exec yes").await;
    let disconnect = async {
        let first = client.recv().await.unwrap();
        assert!(matches!(first, Reply::Output(data) if !data.is_empty()));
        // Leave the receive queue unread while the child writes indefinitely.
        tokio::time::sleep(Duration::from_millis(200)).await;
        client.send(Event::Disconnect).await.unwrap();
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        let (result, ()) = tokio::join!(server, disconnect);
        result.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn native_delivers_resize_before_following_input() {
    let (mut client, server) =
        session(native_mode(), "read word; stty size; printf '%s' \"$word\"").await;
    let (res, (data, code)) = tokio::join!(server, async {
        client
            .send(Event::Resize(Size::new(115, 42).unwrap()))
            .await
            .unwrap();
        client
            .send(Event::Input(b"hello\r".to_vec()))
            .await
            .unwrap();
        collect(&mut client).await
    });
    res.unwrap();
    assert_eq!(code, 0);
    assert!(data.ends_with(b"42 115\r\nhello"));
}

#[tokio::test]
async fn screen_sends_final_state_before_exit() {
    let (mut client, server) = session(Mode::Screen { fps: 60 }, "printf 'final'; exit 13").await;
    let scenario = async {
        let mut replica = Replica::default();
        let mut rendered = String::new();
        loop {
            match client.recv().await.unwrap() {
                Reply::Frame(frame) => {
                    if let Update::Render(text) = replica.apply(frame).unwrap() {
                        rendered.push_str(&text);
                    }
                }
                Reply::Exit(code) => {
                    assert_eq!(code, 13);
                    break;
                }
                _ => panic!("screen mode emitted native bytes"),
            }
        }
        assert!(rendered.contains("final"));
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        let (res, _) = tokio::join!(server, scenario);
        res.unwrap();
    })
    .await
    .unwrap();
}
