//! Versioned bootstrap, ordered client events and independently decodable updates.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{net::SocketAddr, num::NonZeroU16};

pub const VERSION: u16 = 1;
pub const MAX_INPUT: usize = 8192;
pub const MAX_CONTROL: usize = 16 * 1024;
pub const MAX_PACKET: usize = 4 * 1024 * 1024;
const MAX_TEXT: usize = 3 * 1024 * 1024;

// Never derive Debug for either message carrying the one-use credential.
#[derive(Serialize, Deserialize)]
pub struct Ticket {
    pub version: u16,
    pub address: SocketAddr,
    pub certificate: Vec<u8>,
    pub token: [u8; 32],
}

#[derive(Serialize, Deserialize)]
pub struct Hello {
    pub version: u16,
    pub proof: [u8; 32],
    pub options: Options,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    pub size: Size,
    pub mode: Mode,
    pub command: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Mode {
    Native { term: String, colorterm: String },
    Screen { fps: u16 },
}

impl Options {
    pub fn validate(&self) -> Result<()> {
        self.size.validate()?;
        ensure!(
            self.command.len() <= 256
                && self.command.iter().map(|s| s.len() + 1).sum::<usize>() <= 8192,
            "command exceeds bootstrap limit"
        );
        match &self.mode {
            Mode::Native { term, colorterm } => {
                ensure!(!term.is_empty(), "missing TERM");
                for value in [term, colorterm] {
                    ensure!(
                        value.len() <= 80
                            && value
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"+._-".contains(&b)),
                        "invalid terminal capability"
                    );
                }
            }
            Mode::Screen { fps } => ensure!((1..=120).contains(fps), "invalid frame rate"),
        }
        Ok(())
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Size {
    pub cols: NonZeroU16,
    pub rows: NonZeroU16,
    pub pixel_width: u16,
    pub pixel_height: u16,
}

impl Size {
    pub fn new(cols: u16, rows: u16) -> Result<Self> {
        let size = Self {
            cols: cols.try_into()?,
            rows: rows.try_into()?,
            pixel_width: 0,
            pixel_height: 0,
        };
        size.validate()?;
        Ok(size)
    }

    pub fn validate(self) -> Result<()> {
        let (w, h) = (self.cols.get(), self.rows.get());
        ensure!(
            w <= 512 && h <= 256 && u32::from(w) * u32::from(h) <= 65536,
            "terminal too large: {w}x{h}"
        );
        Ok(())
    }
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub enum Event {
    Input(Vec<u8>),
    Resize(Size),
    Ack(u64),
    Resync,
    Disconnect,
}

#[derive(Serialize, Deserialize)]
pub enum Reply {
    Output(#[serde(with = "serde_bytes")] Vec<u8>),
    Frame(Frame),
    Exit(u32),
    Compressed {
        raw_len: u32,
        #[serde(with = "serde_bytes")]
        payload: Vec<u8>,
    },
}

// Each block is one PTY read. Never wait for more output or retain a dictionary.
pub const MAX_BLOCK: usize = 16 * 1024;

impl Reply {
    pub fn output(bytes: Vec<u8>, compress: bool) -> Self {
        if compress && (1024..=MAX_BLOCK).contains(&bytes.len()) {
            let payload = lz4_flex::compress(&bytes);
            if payload.len() + 4 < bytes.len() {
                return Self::Compressed {
                    raw_len: bytes.len() as u32,
                    payload,
                };
            }
        }
        Self::Output(bytes)
    }

    pub fn into_output(self) -> Result<Vec<u8>> {
        match self {
            Self::Output(bytes) => Ok(bytes),
            Self::Compressed { raw_len, payload } => decompress(payload, raw_len, MAX_BLOCK),
            _ => anyhow::bail!("expected native output"),
        }
    }
}

fn decompress(payload: Vec<u8>, raw_len: u32, limit: usize) -> Result<Vec<u8>> {
    let len = raw_len as usize;
    ensure!(
        payload.len() < len && len <= limit,
        "invalid compressed size"
    );
    let bytes = lz4_flex::decompress(&payload, len)?;
    ensure!(bytes.len() == len, "incomplete compressed block");
    Ok(bytes)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Frame {
    pub id: u64,
    /// Zero identifies a full snapshot; otherwise this names a retained screen.
    pub base: u64,
    pub size: Size,
    raw_len: u32,
    #[serde(with = "serde_bytes")]
    payload: Vec<u8>,
}

impl Frame {
    pub fn new(id: u64, base: u64, size: Size, text: String) -> Result<Self> {
        ensure!(text.len() <= MAX_TEXT, "screen exceeds protocol limit");
        let mut raw_len = 0;
        let mut payload = text.into_bytes();
        if payload.len() >= 128 {
            let compressed = lz4_flex::compress(&payload);
            if compressed.len() < payload.len() {
                raw_len = payload.len() as u32;
                payload = compressed;
            }
        }
        Ok(Self {
            id,
            base,
            size,
            raw_len,
            payload,
        })
    }

    pub fn unpack(self) -> Result<Vec<u8>> {
        if self.raw_len == 0 {
            ensure!(self.payload.len() <= MAX_TEXT, "oversize screen");
            return Ok(self.payload);
        }
        decompress(self.payload, self.raw_len, MAX_TEXT)
    }
}

pub fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    Ok(postcard::to_stdvec(value)?)
}

pub fn encode_framed(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut buf = postcard::to_extend(value, vec![0; 4])?;
    let len = u32::try_from(buf.len() - 4)?;
    buf[..4].copy_from_slice(&len.to_be_bytes());
    Ok(buf)
}

pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    let (value, trailing) = postcard::take_from_bytes(bytes)?;
    ensure!(trailing.is_empty(), "trailing message data");
    Ok(value)
}

#[cfg(test)]
mod tests;
