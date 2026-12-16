//! Bounded `Content-Length` framing for stdio LSP JSON-RPC streams.

use std::io;

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

/// Maximum accepted single frame payload in bytes (16 MiB).
pub const MAX_FRAME_BYTES: usize = 16_777_216;
/// Maximum advertised oversized frame we will drain to resynchronise (64 MiB).
const MAX_DISCARD_BYTES: usize = 67_108_864;
/// Cap on header lines per frame.
const MAX_HEADER_LINES: usize = 64;
/// Cap on a single header line in bytes (8 KiB).
const MAX_HEADER_LINE_BYTES: u64 = 8_192;

/// Configurable framing limits (defaults match the LSP safety constants).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameLimits {
    pub max_frame_bytes: usize,
    pub max_discard_bytes: usize,
    pub max_header_lines: usize,
    pub max_header_line_bytes: u64,
}

impl Default for FrameLimits {
    fn default() -> Self {
        Self {
            max_frame_bytes: MAX_FRAME_BYTES,
            max_discard_bytes: MAX_DISCARD_BYTES,
            max_header_lines: MAX_HEADER_LINES,
            max_header_line_bytes: MAX_HEADER_LINE_BYTES,
        }
    }
}

/// Outcome of reading one `Content-Length` framed message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// Complete raw UTF-8 JSON body.
    Body(Vec<u8>),
    /// Malformed header or drained oversized body; caller may resynchronise.
    Malformed(String),
    /// Unrecoverable framing violation; stream position is lost and must close.
    Unrecoverable(String),
    /// Clean EOF on boundary or mid-frame.
    Eof,
}

enum HeaderOutcome {
    Length(usize),
    Malformed(String),
    MalformedWithBody { reason: String, len: usize },
    Unrecoverable(String),
    Eof,
}

/// Buffered reader for LSP `Content-Length` framed byte streams.
pub struct FrameReader<R> {
    inner: BufReader<R>,
    limits: FrameLimits,
}

impl<R: AsyncRead + Unpin> FrameReader<R> {
    /// Wrap an async byte reader with default framing limits.
    pub fn new(reader: R) -> Self {
        Self::with_limits(reader, FrameLimits::default())
    }

    /// Wrap an async byte reader with custom framing limits.
    pub fn with_limits(reader: R, limits: FrameLimits) -> Self {
        Self {
            inner: BufReader::with_capacity(16 * 1024, reader),
            limits,
        }
    }

    /// Read one frame from the stream without panicking on malformed input.
    pub async fn read_frame(&mut self) -> io::Result<Frame> {
        let len = match self.read_headers().await? {
            HeaderOutcome::Length(len) => len,
            HeaderOutcome::Malformed(reason) => return Ok(Frame::Malformed(reason)),
            HeaderOutcome::MalformedWithBody { reason, len } => {
                return self.drain_bytes(len, reason).await;
            }
            HeaderOutcome::Unrecoverable(reason) => return Ok(Frame::Unrecoverable(reason)),
            HeaderOutcome::Eof => return Ok(Frame::Eof),
        };
        if len > self.limits.max_frame_bytes {
            return self
                .drain_bytes(
                    len,
                    format!(
                        "oversized frame ({len} bytes, max {})",
                        self.limits.max_frame_bytes
                    ),
                )
                .await;
        }
        let mut body = vec![0u8; len];
        match self.inner.read_exact(&mut body).await {
            Ok(_) => Ok(Frame::Body(body)),
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(Frame::Eof),
            Err(e) => Err(e),
        }
    }

    async fn read_headers(&mut self) -> io::Result<HeaderOutcome> {
        let mut content_length: Option<usize> = None;
        let mut len_corrupt = false;
        let mut malformed: Option<String> = None;
        let mut header_lines = 0usize;

        loop {
            let mut line = String::new();
            let n = (&mut self.inner)
                .take(self.limits.max_header_line_bytes.saturating_add(1))
                .read_line(&mut line)
                .await?;
            if n == 0 {
                return Ok(HeaderOutcome::Eof);
            }
            if n as u64 > self.limits.max_header_line_bytes {
                return Ok(HeaderOutcome::Unrecoverable(
                    "header line too long".to_string(),
                ));
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                break;
            }
            header_lines += 1;
            if header_lines > self.limits.max_header_lines {
                return Ok(HeaderOutcome::Unrecoverable(
                    "too many header lines".to_string(),
                ));
            }
            parse_header_line(
                trimmed,
                &mut content_length,
                &mut len_corrupt,
                &mut malformed,
            );
        }

        match (content_length, len_corrupt, malformed) {
            (Some(len), false, None) => Ok(HeaderOutcome::Length(len)),
            (_, true, Some(reason)) => Ok(HeaderOutcome::Unrecoverable(reason)),
            (Some(len), false, Some(reason)) => {
                Ok(HeaderOutcome::MalformedWithBody { reason, len })
            }
            (None, false, Some(reason)) => Ok(HeaderOutcome::Malformed(reason)),
            (_, _, None) => Ok(HeaderOutcome::Malformed(
                "missing Content-Length header".to_string(),
            )),
        }
    }

    async fn drain_bytes(&mut self, len: usize, reason: String) -> io::Result<Frame> {
        if len > self.limits.max_discard_bytes {
            return Ok(Frame::Unrecoverable(format!(
                "oversized frame ({len} bytes); stream unrecoverable"
            )));
        }
        let mut remaining = len as u64;
        let mut sink = [0u8; 4096];
        while remaining > 0 {
            let want = remaining.min(sink.len() as u64) as usize;
            match self.inner.read(&mut sink[..want]).await? {
                0 => return Ok(Frame::Eof),
                got => remaining -= got as u64,
            }
        }
        Ok(Frame::Malformed(reason))
    }
}

fn parse_header_line(
    trimmed: &str,
    content_length: &mut Option<usize>,
    len_corrupt: &mut bool,
    malformed: &mut Option<String>,
) {
    let Some((name, value)) = trimmed.split_once(':') else {
        malformed.get_or_insert_with(|| format!("malformed header line: {trimmed:?}"));
        return;
    };
    if !name.trim().eq_ignore_ascii_case("Content-Length") {
        return;
    }
    match value.trim().parse::<usize>() {
        Ok(parsed) => match *content_length {
            Some(prev) if prev != parsed => {
                *len_corrupt = true;
                malformed.get_or_insert_with(|| "conflicting Content-Length headers".to_string());
            }
            _ => *content_length = Some(parsed),
        },
        Err(_) => {
            *len_corrupt = true;
            malformed.get_or_insert_with(|| format!("invalid Content-Length: {:?}", value.trim()));
        }
    }
}

/// Write one `Content-Length` framed body and flush.
pub async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, body: &[u8]) -> io::Result<()> {
    write_frame_with_limit(writer, body, MAX_FRAME_BYTES).await
}

pub(super) async fn write_frame_with_limit<W: AsyncWrite + Unpin>(
    writer: &mut W,
    body: &[u8],
    max_frame_bytes: usize,
) -> io::Result<()> {
    if body.len() > max_frame_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("frame body {} exceeds max {max_frame_bytes}", body.len()),
        ));
    }
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    writer.write_all(header.as_bytes()).await?;
    writer.write_all(body).await?;
    writer.flush().await
}
