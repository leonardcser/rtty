use anyhow::{Result, ensure};
use rtty_protocol::{decode, encode_framed};
use serde::{Serialize, de::DeserializeOwned};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    sync::mpsc,
};

pub async fn read<T: DeserializeOwned>(r: &mut (impl AsyncRead + Unpin), max: usize) -> Result<T> {
    let len = r.read_u32().await? as usize;
    ensure!(len > 0 && len <= max, "invalid message length: {len}");
    let mut buf = vec![0; len];
    r.read_exact(&mut buf).await?;
    decode(&buf)
}

pub async fn write(w: &mut quinn::SendStream, message: &impl Serialize) -> Result<()> {
    // One wakeup for the prefix and body. Quinn takes ownership of the bytes.
    w.write_chunk(encode_framed(message)?.into()).await?;
    Ok(())
}

// read_exact isn't cancellation safe. Finish each message even when a timer
// or a datagram wins a select on the caller's side.
pub fn incoming<T: DeserializeOwned + Send + 'static>(
    mut stream: quinn::RecvStream,
    max: usize,
    conn: quinn::Connection,
) -> mpsc::Receiver<Result<T>> {
    let (tx, rx) = mpsc::channel(8);
    tokio::spawn(async move {
        loop {
            let msg = read(&mut stream, max)
                .await
                .map_err(|e| super::stream_error(&conn, e));
            let failed = msg.is_err();
            if tx.send(msg).await.is_err() || failed {
                break;
            }
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn rejects_invalid_prefix_before_reading_body() {
        for n in [0u32, 11, u32::MAX] {
            assert!(
                read::<u8>(&mut &n.to_be_bytes()[..], 10)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("length")
            );
        }
    }
    #[tokio::test]
    async fn messages_have_distinct_boundaries() {
        let mut data = encode_framed(&42u8).unwrap();
        data.extend(encode_framed(&43u8).unwrap());
        let mut src = data.as_slice();
        assert_eq!(read::<u8>(&mut src, 10).await.unwrap(), 42);
        assert_eq!(read::<u8>(&mut src, 10).await.unwrap(), 43);
    }
}
