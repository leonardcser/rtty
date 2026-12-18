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

/// Negotiated once by TLS, not repeated in each compressed reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    Raw,
    Lz4,
    Zstd,
}

// One bulk context per direction. Blocks share scratch space, not history.
pub enum Encoder {
    Raw,
    Lz4,
    Zstd(zstd::bulk::Compressor<'static>),
}

pub enum Decoder {
    Raw,
    Lz4,
    Zstd(zstd::bulk::Decompressor<'static>),
}

impl Codec {
    pub fn encoder(self) -> Result<Encoder> {
        Ok(match self {
            Self::Raw => Encoder::Raw,
            Self::Lz4 => Encoder::Lz4,
            Self::Zstd => Encoder::Zstd(zstd::bulk::Compressor::new(1)?),
        })
    }

    pub fn decoder(self) -> Result<Decoder> {
        Ok(match self {
            Self::Raw => Decoder::Raw,
            Self::Lz4 => Decoder::Lz4,
            Self::Zstd => Decoder::Zstd(zstd::bulk::Decompressor::new()?),
        })
    }
}

impl Encoder {
    fn compress(&mut self, bytes: &[u8]) -> Option<Vec<u8>> {
        match self {
            Self::Raw => None,
            Self::Lz4 => Some(lz4_flex::compress(bytes)),
            Self::Zstd(encoder) => encoder.compress(bytes).ok(),
        }
    }

    pub fn output(&mut self, bytes: Vec<u8>) -> Reply {
        if !(192..=MAX_BLOCK).contains(&bytes.len()) {
            return Reply::Output(bytes);
        }
        match self.compress(&bytes) {
            Some(payload) if payload.len() + 4 < bytes.len() => Reply::Compressed {
                raw_len: bytes.len() as u32,
                payload,
            },
            _ => Reply::Output(bytes),
        }
    }
}

impl Decoder {
    pub fn decode(&mut self, reply: Reply) -> Result<Reply> {
        match reply {
            Reply::Compressed { raw_len, payload } => {
                Ok(Reply::Output(self.unpack(&payload, raw_len, MAX_BLOCK)?))
            }
            Reply::Frame(mut frame) => {
                if frame.raw_len != 0 {
                    frame.payload = self.unpack(&frame.payload, frame.raw_len, MAX_TEXT)?;
                    frame.raw_len = 0;
                }
                ensure!(frame.payload.len() <= MAX_TEXT, "oversize screen");
                Ok(Reply::Frame(frame))
            }
            other => Ok(other),
        }
    }

    fn unpack(&mut self, payload: &[u8], raw_len: u32, limit: usize) -> Result<Vec<u8>> {
        let len = raw_len as usize;
        ensure!(
            payload.len() < len && len <= limit,
            "invalid compressed size"
        );
        let bytes = match self {
            Self::Raw => anyhow::bail!("compression not negotiated"),
            Self::Lz4 => lz4_flex::decompress(payload, len)?,
            Self::Zstd(decoder) => {
                ensure!(
                    zstd::zstd_safe::find_frame_compressed_size(payload) == Ok(payload.len()),
                    "invalid Zstd frame"
                );
                decoder.decompress(payload, len)?
            }
        };
        ensure!(bytes.len() == len, "incomplete compressed block");
        Ok(bytes)
    }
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
        Ok(Self {
            id,
            base,
            size,
            raw_len: 0,
            payload: text.into_bytes(),
        })
    }

    pub fn compress(&mut self, encoder: &mut Encoder) {
        if self.raw_len == 0
            && self.payload.len() >= 128
            && let Some(bytes) = encoder.compress(&self.payload)
            && bytes.len() < self.payload.len()
        {
            self.raw_len = self.payload.len() as u32;
            self.payload = bytes;
        }
    }

    pub fn bytes(&self) -> Result<&[u8]> {
        ensure!(
            self.raw_len == 0 && self.payload.len() <= MAX_TEXT,
            "invalid decoded frame"
        );
        Ok(&self.payload)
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
