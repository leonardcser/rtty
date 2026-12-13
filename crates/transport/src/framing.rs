use anyhow::{Result, ensure};
use rtty_protocol::{decode, encode};
use serde::{Serialize, de::DeserializeOwned};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::mpsc,
};

pub async fn read<T: DeserializeOwned>(r: &mut (impl AsyncRead + Unpin), max: usize) -> Result<T> {
    let len = r.read_u32().await? as usize;
    ensure!(len > 0 && len <= max, "invalid message length: {len}");
    let mut buf = vec![0; len];
    r.read_exact(&mut buf).await?;
    decode(&buf)
}

pub async fn write(w: &mut (impl AsyncWrite + Unpin), message: &impl Serialize) -> Result<()> {
    let buf = encode(message)?;
    w.write_u32(buf.len().try_into()?).await?;
    w.write_all(&buf).await?;
    Ok(())
}

// read_exact isn't cancellation safe. Finish each message even when a timer
// or a datagram wins a select on the caller's side.
pub fn incoming<T: DeserializeOwned + Send + 'static>(
    mut stream: quinn::RecvStream,
    max: usize,
) -> mpsc::Receiver<Result<T>> {
    let (tx, rx) = mpsc::channel(8);
    tokio::spawn(async move {
        loop {
            let msg = read(&mut stream, max).await;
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
        let mut data = vec![];
        write(&mut data, &42u8).await.unwrap();
        write(&mut data, &43u8).await.unwrap();
        let mut src = data.as_slice();
        assert_eq!(read::<u8>(&mut src, 10).await.unwrap(), 42);
        assert_eq!(read::<u8>(&mut src, 10).await.unwrap(), 43);
    }
}
