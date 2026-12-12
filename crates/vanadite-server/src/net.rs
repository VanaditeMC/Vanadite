//! Framed, optionally encrypted and compressed connections.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use vanadite_packets::Packet;
use vanadite_protocol::ProtocolError;
use vanadite_protocol::crypto::Cfb8;

use crate::key_exchange::SessionKeys;
use vanadite_protocol::frame::{CompressionSettings, FrameDecoder, write_frame};

#[derive(Debug, thiserror::Error)]
pub enum NetError {
    #[error("connection closed")]
    Closed,
    #[error("timed out")]
    Timeout,
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("protocol error: {0}")]
    Protocol(#[from] ProtocolError),
    #[error("{0}")]
    Rejected(String),
}

/// Reading half of a connection.
#[derive(Debug)]
pub struct ConnReader {
    stream: OwnedReadHalf,
    decoder: FrameDecoder,
    cipher: Option<Cfb8>,
    buf: Vec<u8>,
}

impl ConnReader {
    async fn fill(&mut self) -> Result<(), NetError> {
        let n = self.stream.read(&mut self.buf).await?;
        if n == 0 {
            return Err(NetError::Closed);
        }
        let data = &mut self.buf[..n];
        if let Some(c) = &mut self.cipher {
            c.apply(data);
        }
        self.decoder.push(data);
        Ok(())
    }

    /// Next packet (id + body).
    pub async fn recv(&mut self) -> Result<Vec<u8>, NetError> {
        loop {
            if let Some(p) = self.decoder.next_packet()? {
                return Ok(p);
            }
            self.fill().await?;
        }
    }

    /// Next frame without decompression.
    pub async fn recv_raw(&mut self) -> Result<Vec<u8>, NetError> {
        loop {
            if let Some(p) = self.decoder.next_raw()? {
                return Ok(p);
            }
            self.fill().await?;
        }
    }

    pub fn enable_compression(&mut self, threshold: usize) {
        self.decoder.enable_compression(threshold);
    }
}

/// Writing half of a connection.
#[derive(Debug)]
pub struct ConnWriter {
    stream: OwnedWriteHalf,
    cipher: Option<Cfb8>,
    compression: Option<CompressionSettings>,
    buf: Vec<u8>,
}

impl ConnWriter {
    /// Frames a payload into the pending buffer without writing it.
    pub fn queue(&mut self, payload: &[u8]) {
        let start = self.buf.len();
        write_frame(&mut self.buf, payload, self.compression);
        if let Some(c) = &mut self.cipher {
            c.apply(&mut self.buf[start..]);
        }
    }

    pub fn pending(&self) -> usize {
        self.buf.len()
    }

    /// Writes everything queued.
    pub async fn flush(&mut self) -> Result<(), NetError> {
        if !self.buf.is_empty() {
            self.stream.write_all(&self.buf).await?;
            self.buf.clear();
            if self.buf.capacity() > 1 << 20 {
                self.buf.shrink_to(64 * 1024);
            }
        }
        Ok(())
    }

    pub async fn send_payload(&mut self, payload: &[u8]) -> Result<(), NetError> {
        self.queue(payload);
        self.flush().await
    }

    pub async fn send<P: Packet>(&mut self, p: &P) -> Result<(), NetError> {
        self.send_payload(&p.to_payload()).await
    }

    pub fn enable_compression(&mut self, settings: CompressionSettings) {
        self.compression = Some(settings);
    }

    pub async fn shutdown(&mut self) {
        let _ = self.flush().await;
        let _ = self.stream.shutdown().await;
    }
}

/// A full connection during handshake, status, login and configuration.
#[derive(Debug)]
pub struct Conn {
    pub reader: ConnReader,
    pub writer: ConnWriter,
}

impl Conn {
    pub fn new(stream: TcpStream) -> Self {
        let _ = stream.set_nodelay(true);
        let (r, w) = stream.into_split();
        Self {
            reader: ConnReader {
                stream: r,
                decoder: FrameDecoder::new(),
                cipher: None,
                buf: vec![0; 16 * 1024],
            },
            writer: ConnWriter {
                stream: w,
                cipher: None,
                compression: None,
                buf: Vec::with_capacity(4096),
            },
        }
    }

    pub async fn recv(&mut self) -> Result<Vec<u8>, NetError> {
        self.reader.recv().await
    }

    /// Receives with a deadline (used before the player is in the game).
    pub async fn recv_timeout(&mut self, timeout: Duration) -> Result<Vec<u8>, NetError> {
        tokio::time::timeout(timeout, self.reader.recv())
            .await
            .map_err(|_| NetError::Timeout)?
    }

    pub async fn send<P: Packet>(&mut self, p: &P) -> Result<(), NetError> {
        self.writer.send(p).await
    }

    /// Enables AES/CFB8 in both directions. Bytes already buffered by the reader were received
    /// before the switch and stay plaintext.
    pub fn enable_encryption(&mut self, keys: &SessionKeys) {
        self.reader.cipher = Some(Cfb8::decryptor(&keys.inbound.key, &keys.inbound.iv));
        self.writer.cipher = Some(Cfb8::encryptor(&keys.outbound.key, &keys.outbound.iv));
    }

    pub fn into_split(self) -> (ConnReader, ConnWriter) {
        (self.reader, self.writer)
    }
}
