//! Packet framing: VarInt length prefixes and optional zlib compression.
//!
//! Uncompressed frame: `len, id + body`. Compressed frame: `len, data_len, payload`, where
//! `data_len == 0` means the payload is uncompressed and otherwise it is the inflated size.

use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;

use crate::codec::{Reader, var_int_len, write_var_int};
use crate::{ProtocolError, Result};

/// Largest frame the protocol can express (a 3-byte VarInt).
pub const MAX_FRAME_LEN: usize = 2_097_151;
/// Largest inflated packet accepted, matching the vanilla limit.
pub const MAX_DECOMPRESSED_LEN: usize = 8_388_608;

/// Compression settings of a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompressionSettings {
    /// Packets of at least this many bytes are compressed.
    pub threshold: usize,
    /// zlib level 0-9.
    pub level: u32,
}

/// Appends one framed packet (`payload` = packet id + body) to `out`.
pub fn write_frame(out: &mut Vec<u8>, payload: &[u8], compression: Option<CompressionSettings>) {
    match compression {
        None => {
            write_var_int(out, payload.len() as i32);
            out.extend_from_slice(payload);
        }
        Some(c) if payload.len() < c.threshold => {
            write_var_int(out, (payload.len() + 1) as i32);
            out.push(0);
            out.extend_from_slice(payload);
        }
        Some(c) => {
            let mut enc = ZlibEncoder::new(
                Vec::with_capacity(payload.len() / 2),
                Compression::new(c.level),
            );
            // Writing into a Vec cannot fail.
            let compressed = enc
                .write_all(payload)
                .and_then(|()| enc.finish())
                .unwrap_or_default();
            let data_len = payload.len() as i32;
            write_var_int(out, (var_int_len(data_len) + compressed.len()) as i32);
            write_var_int(out, data_len);
            out.extend_from_slice(&compressed);
        }
    }
}

/// Incremental frame decoder for one direction of a connection.
#[derive(Debug, Default)]
pub struct FrameDecoder {
    buf: Vec<u8>,
    start: usize,
    compression: Option<usize>,
    max_decompressed: usize,
}

impl FrameDecoder {
    pub fn new() -> Self {
        Self {
            max_decompressed: MAX_DECOMPRESSED_LEN,
            ..Self::default()
        }
    }

    /// Enables compressed framing for all frames that have not been decoded yet.
    pub fn enable_compression(&mut self, threshold: usize) {
        self.compression = Some(threshold);
    }

    pub fn compression_enabled(&self) -> bool {
        self.compression.is_some()
    }

    pub fn set_max_decompressed(&mut self, max: usize) {
        self.max_decompressed = max;
    }

    /// Adds received (already decrypted) bytes.
    pub fn push(&mut self, data: &[u8]) {
        if self.start > 0 && self.start == self.buf.len() {
            self.buf.clear();
            self.start = 0;
        }
        self.buf.extend_from_slice(data);
    }

    /// Bytes received but not yet consumed as frames.
    pub fn buffered(&self) -> &[u8] {
        &self.buf[self.start..]
    }

    /// Returns the raw content of the next complete frame without decompressing it.
    pub fn next_raw(&mut self) -> Result<Option<Vec<u8>>> {
        let avail = &self.buf[self.start..];
        let mut r = Reader::new(avail);
        let len = match r.var_int() {
            Ok(l) => l,
            Err(ProtocolError::UnexpectedEof) => {
                return if avail.len() >= 3 {
                    Err(ProtocolError::VarIntTooLong)
                } else {
                    Ok(None)
                };
            }
            Err(e) => return Err(e),
        };
        if len < 0 {
            return Err(ProtocolError::NegativeLength(len.into()));
        }
        let len = len as usize;
        if len > MAX_FRAME_LEN {
            return Err(ProtocolError::TooLong(len, MAX_FRAME_LEN));
        }
        let header = avail.len() - r.remaining();
        if r.remaining() < len {
            return Ok(None);
        }
        let frame = avail[header..header + len].to_vec();
        self.start += header + len;
        if self.start > 1 << 16 && self.start * 2 > self.buf.len() {
            self.buf.drain(..self.start);
            self.start = 0;
        }
        Ok(Some(frame))
    }

    /// Returns the next complete packet (id + body), decompressing it if needed.
    pub fn next_packet(&mut self) -> Result<Option<Vec<u8>>> {
        let Some(frame) = self.next_raw()? else {
            return Ok(None);
        };
        match self.compression {
            None => Ok(Some(frame)),
            Some(threshold) => decompress_frame(&frame, threshold, self.max_decompressed).map(Some),
        }
    }
}

/// Decodes the content of a compressed-format frame.
pub fn decompress_frame(frame: &[u8], threshold: usize, max: usize) -> Result<Vec<u8>> {
    let mut r = Reader::new(frame);
    let data_len = r.length(max)?;
    let rest = r.take_rest();
    if data_len == 0 {
        if rest.len() > max {
            return Err(ProtocolError::TooLong(rest.len(), max));
        }
        return Ok(rest.to_vec());
    }
    if data_len < threshold {
        return Err(ProtocolError::Compression(format!(
            "compressed packet of {data_len} bytes is below the threshold of {threshold}"
        )));
    }
    let mut out = Vec::with_capacity(data_len);
    ZlibDecoder::new(rest)
        .take(data_len as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|e| ProtocolError::Compression(e.to_string()))?;
    if out.len() != data_len {
        return Err(ProtocolError::Compression(format!(
            "declared {data_len} bytes, inflated {}",
            out.len()
        )));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uncompressed_round_trip_with_fragmentation() {
        let mut wire = Vec::new();
        write_frame(&mut wire, &[0x00, 1, 2, 3], None);
        write_frame(&mut wire, &vec![7u8; 300], None);
        let mut dec = FrameDecoder::new();
        let mut packets = Vec::new();
        for byte in wire {
            dec.push(&[byte]);
            while let Some(p) = dec.next_packet().expect("valid") {
                packets.push(p);
            }
        }
        assert_eq!(packets, vec![vec![0x00, 1, 2, 3], vec![7u8; 300]]);
    }

    #[test]
    fn compressed_round_trip() {
        let c = CompressionSettings {
            threshold: 64,
            level: 6,
        };
        let small = vec![1u8; 10];
        let large: Vec<u8> = (0..10_000u32).map(|i| (i % 7) as u8).collect();
        let mut wire = Vec::new();
        write_frame(&mut wire, &small, Some(c));
        write_frame(&mut wire, &large, Some(c));
        assert!(wire.len() < 2_000, "large packet should compress");
        let mut dec = FrameDecoder::new();
        dec.enable_compression(64);
        dec.push(&wire);
        assert_eq!(dec.next_packet().ok().flatten(), Some(small));
        assert_eq!(dec.next_packet().ok().flatten(), Some(large));
        assert_eq!(dec.next_packet().ok().flatten(), None);
    }

    #[test]
    fn rejects_oversized_and_bogus_frames() {
        let mut dec = FrameDecoder::new();
        dec.push(&[0xff, 0xff, 0xff, 0x7f]);
        assert!(dec.next_packet().is_err());

        // Declared inflated size lies about the content.
        let mut frame = Vec::new();
        write_var_int(&mut frame, 500);
        frame.extend_from_slice(&[0x78, 0x9c, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01]);
        assert!(decompress_frame(&frame, 64, MAX_DECOMPRESSED_LEN).is_err());

        // Decompression bomb guard.
        let mut big = Vec::new();
        write_var_int(&mut big, (MAX_DECOMPRESSED_LEN + 1) as i32);
        assert!(decompress_frame(&big, 64, MAX_DECOMPRESSED_LEN).is_err());
    }
}
