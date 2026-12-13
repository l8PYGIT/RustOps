use std::io;

use serde::Serialize;
use serde::de::DeserializeOwned;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[derive(Debug, Error)]
pub enum FramingError {
    #[error("empty frame (length 0)")]
    EmptyFrame,

    #[error("frame length {len} exceeds maximum allowed {max_bytes} bytes")]
    TooLarge { len: usize, max_bytes: usize },

    #[error("clean EOF while reading frame header")]
    Eof,

    #[error("unexpected EOF while reading frame")]
    UnexpectedEof,

    #[error("I/O error: {0}")]
    Io(#[from] io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

pub async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    msg: &impl Serialize,
    max_bytes: usize,
) -> Result<(), FramingError> {
    let payload = serde_json::to_vec(msg)?;
    let len = payload.len();
    if len == 0 {
        return Err(FramingError::EmptyFrame);
    }
    if len > max_bytes || len > u32::MAX as usize {
        return Err(FramingError::TooLarge { len, max_bytes });
    }

    let header = (len as u32).to_be_bytes();
    writer.write_all(&header).await?;
    writer.write_all(&payload).await?;
    writer.flush().await?;
    Ok(())
}

pub async fn read_frame<R: AsyncRead + Unpin, T: DeserializeOwned>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<T, FramingError> {
    let mut header = [0u8; 4];
    let mut read_so_far = 0;
    while read_so_far < header.len() {
        match reader.read(&mut header[read_so_far..]).await? {
            0 if read_so_far == 0 => return Err(FramingError::Eof),
            0 => return Err(FramingError::UnexpectedEof),
            n => read_so_far += n,
        }
    }

    let len = u32::from_be_bytes(header) as usize;
    if len == 0 {
        return Err(FramingError::EmptyFrame);
    }
    if len > max_bytes {
        return Err(FramingError::TooLarge { len, max_bytes });
    }

    let mut buf = vec![0u8; len];
    if let Err(err) = reader.read_exact(&mut buf).await {
        return match err.kind() {
            io::ErrorKind::UnexpectedEof => Err(FramingError::UnexpectedEof),
            _ => Err(FramingError::Io(err)),
        };
    }

    let value = serde_json::from_slice(&buf)?;
    Ok(value)
}
