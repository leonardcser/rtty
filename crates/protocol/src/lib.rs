//! Versioned bootstrap, ordered client events and independently decodable updates.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{io::Write, net::SocketAddr, num::NonZeroU16};
use zstd::stream::{
    raw::{self, DParameter, InBuffer, Operation, OutBuffer},
    write,
};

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

/// The largest piece of output that is compressed.
pub const MAX_BLOCK: usize = 16 * 1024;

/// Negotiated once by TLS, not repeated in each compressed reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    Raw,
    Lz4,
    /// Independent blocks, for updates that may be lost or skipped
    Zstd,
    /// One continuous stream, for ordered output
    ZstdHistory,
}

// Redraws repeat themselves within a few screens. Both ends keep this much.
const HISTORY_LOG: u32 = 16;

pub enum Encoder {
    Raw,
    Lz4,
    Zstd(zstd::bulk::Compressor<'static>),
    ZstdHistory(write::Encoder<'static, Vec<u8>>),
}

pub enum Decoder {
    Raw,
    Lz4,
    Zstd(zstd::bulk::Decompressor<'static>),
    ZstdHistory(raw::Decoder<'static>),
}

impl Codec {
    pub fn encoder(self) -> Result<Encoder> {
        Ok(match self {
            Self::Raw => Encoder::Raw,
            Self::Lz4 => Encoder::Lz4,
            Self::Zstd => Encoder::Zstd(zstd::bulk::Compressor::new(1)?),
            Self::ZstdHistory => {
                let mut encoder = write::Encoder::new(Vec::new(), 1)?;
                encoder.window_log(HISTORY_LOG)?;
                Encoder::ZstdHistory(encoder)
            }
        })
    }

    pub fn decoder(self) -> Result<Decoder> {
        Ok(match self {
            Self::Raw => Decoder::Raw,
            Self::Lz4 => Decoder::Lz4,
            Self::Zstd => Decoder::Zstd(zstd::bulk::Decompressor::new()?),
            Self::ZstdHistory => {
                let mut decoder = raw::Decoder::new()?;
                decoder.set_parameter(DParameter::WindowLogMax(HISTORY_LOG))?;
                Decoder::ZstdHistory(decoder)
            }
        })
    }
}

impl Encoder {
    fn compress(&mut self, bytes: &[u8]) -> Option<Vec<u8>> {
        match self {
            Self::Raw | Self::ZstdHistory(_) => None,
            Self::Lz4 => Some(lz4_flex::compress(bytes)),
            Self::Zstd(encoder) => encoder.compress(bytes).ok(),
        }
    }

    pub fn output(&mut self, bytes: Vec<u8>) -> Result<Reply> {
        let fits = |smallest| (smallest..=MAX_BLOCK).contains(&bytes.len());
        let payload = match self {
            // History pays off sooner. Literal blocks stay out of it on both ends.
            Self::ZstdHistory(encoder) if fits(24) => {
                encoder.write_all(&bytes)?;
                // End the block, so that the peer can show it at once.
                encoder.flush()?;
                Some(std::mem::take(encoder.get_mut()))
            }
            _ if fits(192) => {
                let payload = self.compress(&bytes);
                payload.filter(|payload| payload.len() + 4 < bytes.len())
            }
            _ => None,
        };
        Ok(match payload {
            Some(payload) => Reply::Compressed {
                raw_len: bytes.len() as u32,
                payload,
            },
            None => Reply::Output(bytes),
        })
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
        // Within a stream, a block that does not compress grows slightly.
        ensure!(
            len <= limit && (payload.len() < len || matches!(self, Self::ZstdHistory(_))),
            "invalid compressed size"
        );
        let bytes = match self {
            Self::ZstdHistory(decoder) => {
                // One spare byte, so that an oversized block is noticed.
                let mut bytes = Vec::with_capacity(len + 1);
                let mut input = InBuffer::around(payload);
                let mut output = OutBuffer::around(&mut bytes);
                while input.pos() < payload.len() {
                    let before = (input.pos(), output.pos());
                    decoder.run(&mut input, &mut output)?;
                    ensure!(
                        before != (input.pos(), output.pos()),
                        "invalid compressed block"
                    );
                }
                bytes
            }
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
