//! Chunked container format for clean-room document serialization.
//!
//! Layout (all integers little-endian):
//! - header: magic (4) + version (2) + CRC32(magic || version) (4)
//! - chunk: kind (4) + payload length (4) + CRC32(kind || length || payload) (4) + payload
//!
//! Chunk kinds are opaque to this layer. Unknown kinds are returned as ordinary
//! chunks rather than rejected, so formats written by newer versions stay readable.

use crate::IoError;

pub const MAGIC: [u8; 4] = *b"MOCF";
pub const VERSION: u16 = 1;
pub const MAX_CHUNK_PAYLOAD: usize = 64 * 1024 * 1024;
pub const MAX_FILE_SIZE: usize = 1024 * 1024 * 1024;

const HEADER_LEN: usize = 10;
const CHUNK_HEADER_LEN: usize = 12;

const fn crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

static CRC_TABLE: [u32; 256] = crc_table();

fn crc32_update(mut crc: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        crc = CRC_TABLE[((crc ^ u32::from(byte)) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
}

fn crc32(bytes: &[u8]) -> u32 {
    crc32_update(u32::MAX, bytes) ^ u32::MAX
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    pub kind: [u8; 4],
    pub payload: Vec<u8>,
}

pub struct ContainerWriter {
    bytes: Vec<u8>,
}

impl ContainerWriter {
    pub fn new() -> Self {
        let mut prefix = [0u8; 6];
        prefix[..4].copy_from_slice(&MAGIC);
        prefix[4..].copy_from_slice(&VERSION.to_le_bytes());
        let mut bytes = Vec::with_capacity(HEADER_LEN);
        bytes.extend_from_slice(&prefix);
        bytes.extend_from_slice(&crc32(&prefix).to_le_bytes());
        Self { bytes }
    }

    pub fn push(&mut self, kind: [u8; 4], payload: &[u8]) -> Result<(), IoError> {
        if payload.len() > MAX_CHUNK_PAYLOAD {
            return Err(IoError::TooLarge {
                what: "chunk payload",
                limit: MAX_CHUNK_PAYLOAD,
            });
        }
        if self
            .bytes
            .len()
            .checked_add(CHUNK_HEADER_LEN)
            .and_then(|len| len.checked_add(payload.len()))
            .is_none_or(|len| len > MAX_FILE_SIZE)
        {
            return Err(IoError::TooLarge {
                what: "container file",
                limit: MAX_FILE_SIZE,
            });
        }

        // The payload bound above keeps this cast exact.
        let length = (payload.len() as u32).to_le_bytes();
        let mut crc = crc32_update(u32::MAX, &kind);
        crc = crc32_update(crc, &length);
        crc = crc32_update(crc, payload) ^ u32::MAX;

        self.bytes.extend_from_slice(&kind);
        self.bytes.extend_from_slice(&length);
        self.bytes.extend_from_slice(&crc.to_le_bytes());
        self.bytes.extend_from_slice(payload);
        Ok(())
    }

    pub fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

impl Default for ContainerWriter {
    fn default() -> Self {
        Self::new()
    }
}

pub struct ContainerReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> ContainerReader<'a> {
    pub fn new(bytes: &'a [u8]) -> Result<Self, IoError> {
        if bytes.len() < HEADER_LEN {
            return Err(IoError::Truncated);
        }
        if bytes.len() > MAX_FILE_SIZE {
            return Err(IoError::TooLarge {
                what: "container file",
                limit: MAX_FILE_SIZE,
            });
        }
        if bytes[..4] != MAGIC {
            return Err(IoError::BadHeader);
        }
        let mut version = [0u8; 2];
        version.copy_from_slice(&bytes[4..6]);
        if u16::from_le_bytes(version) != VERSION {
            return Err(IoError::BadHeader);
        }
        if crc32(&bytes[..6]) != u32::from_le_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]) {
            return Err(IoError::BadHeader);
        }
        Ok(Self {
            bytes,
            pos: HEADER_LEN,
        })
    }

    /// Returns the next chunk, or `None` at exactly the end of input. Chunk
    /// kinds are opaque: unknown kinds are returned, never rejected, so new
    /// kinds written by future versions remain readable today.
    pub fn next_chunk(&mut self) -> Result<Option<Chunk>, IoError> {
        let remaining = self.bytes.len() - self.pos;
        if remaining == 0 {
            return Ok(None);
        }
        if remaining < CHUNK_HEADER_LEN {
            return Err(IoError::Truncated);
        }

        let mut kind = [0u8; 4];
        kind.copy_from_slice(&self.bytes[self.pos..self.pos + 4]);
        let mut length = [0u8; 4];
        length.copy_from_slice(&self.bytes[self.pos + 4..self.pos + 8]);
        let payload_len = u32::from_le_bytes(length) as usize;
        if payload_len > MAX_CHUNK_PAYLOAD {
            return Err(IoError::TooLarge {
                what: "chunk payload",
                limit: MAX_CHUNK_PAYLOAD,
            });
        }
        let payload_start = self.pos + CHUNK_HEADER_LEN;
        let payload_end = payload_start + payload_len;
        if payload_end > self.bytes.len() {
            return Err(IoError::Truncated);
        }

        let mut crc = crc32_update(u32::MAX, &kind);
        crc = crc32_update(crc, &length);
        crc = crc32_update(crc, &self.bytes[payload_start..payload_end]) ^ u32::MAX;
        let mut stored = [0u8; 4];
        stored.copy_from_slice(&self.bytes[self.pos + 8..payload_start]);
        if crc != u32::from_le_bytes(stored) {
            return Err(IoError::BadChecksum);
        }

        let payload = self.bytes[payload_start..payload_end].to_vec();
        self.pos = payload_end;
        Ok(Some(Chunk { kind, payload }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header() -> [u8; HEADER_LEN] {
        let mut prefix = [0u8; 6];
        prefix[..4].copy_from_slice(&MAGIC);
        prefix[4..].copy_from_slice(&VERSION.to_le_bytes());
        let mut out = [0u8; HEADER_LEN];
        out[..6].copy_from_slice(&prefix);
        out[6..].copy_from_slice(&crc32(&prefix).to_le_bytes());
        out
    }

    fn chunk_bytes(kind: [u8; 4], payload: &[u8]) -> Vec<u8> {
        let length = (payload.len() as u32).to_le_bytes();
        let mut crc = crc32_update(u32::MAX, &kind);
        crc = crc32_update(crc, &length);
        crc = crc32_update(crc, payload) ^ u32::MAX;
        let mut out = Vec::new();
        out.extend_from_slice(&kind);
        out.extend_from_slice(&length);
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn with_chunks(chunks: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = header().to_vec();
        for chunk in chunks {
            bytes.extend_from_slice(chunk);
        }
        bytes
    }

    #[test]
    fn crc32_matches_known_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn round_trip_multiple_chunks_including_empty() {
        let mut writer = ContainerWriter::new();
        writer.push(*b"DATA", b"hello").unwrap();
        writer.push(*b"EMPTY", b"").unwrap();
        writer.push(*b"DATA", &[0, 1, 2, 255]).unwrap();
        let bytes = writer.finish();

        let mut reader = ContainerReader::new(&bytes).unwrap();
        assert_eq!(
            reader.next_chunk().unwrap(),
            Some(Chunk {
                kind: *b"DATA",
                payload: b"hello".to_vec(),
            })
        );
        assert_eq!(
            reader.next_chunk().unwrap(),
            Some(Chunk {
                kind: *b"EMPTY",
                payload: Vec::new(),
            })
        );
        assert_eq!(
            reader.next_chunk().unwrap(),
            Some(Chunk {
                kind: *b"DATA",
                payload: vec![0, 1, 2, 255],
            })
        );
        assert_eq!(reader.next_chunk().unwrap(), None);
    }

    #[test]
    fn corrupt_chunk_checksum_is_rejected() {
        let mut chunk = chunk_bytes(*b"DATA", b"hello");
        chunk[8] ^= 0x01;
        let bytes = with_chunks(&[chunk]);
        let mut reader = ContainerReader::new(&bytes).unwrap();
        assert_eq!(reader.next_chunk(), Err(IoError::BadChecksum));
    }

    #[test]
    fn corrupt_payload_is_rejected() {
        let mut chunk = chunk_bytes(*b"DATA", b"hello");
        let last = chunk.len() - 1;
        chunk[last] ^= 0x01;
        let bytes = with_chunks(&[chunk]);
        let mut reader = ContainerReader::new(&bytes).unwrap();
        assert_eq!(reader.next_chunk(), Err(IoError::BadChecksum));
    }

    #[test]
    fn truncated_header_is_rejected() {
        let full = header();
        for len in 0..HEADER_LEN {
            assert_eq!(
                ContainerReader::new(&full[..len]).err(),
                Some(IoError::Truncated)
            );
        }
    }

    #[test]
    fn truncated_chunk_payload_is_rejected() {
        let chunk = chunk_bytes(*b"DATA", b"hello");
        let mut bytes = header().to_vec();
        bytes.extend_from_slice(&chunk[..chunk.len() - 1]);
        let mut reader = ContainerReader::new(&bytes).unwrap();
        assert_eq!(reader.next_chunk(), Err(IoError::Truncated));
    }

    #[test]
    fn short_chunk_header_is_rejected() {
        let chunk = chunk_bytes(*b"DATA", b"hello");
        let mut bytes = header().to_vec();
        bytes.extend_from_slice(&chunk[..CHUNK_HEADER_LEN - 1]);
        let mut reader = ContainerReader::new(&bytes).unwrap();
        assert_eq!(reader.next_chunk(), Err(IoError::Truncated));
    }

    #[test]
    fn oversized_declared_length_is_rejected_before_allocation() {
        let mut bytes = header().to_vec();
        bytes.extend_from_slice(b"DATA");
        bytes.extend_from_slice(&(MAX_CHUNK_PAYLOAD as u32 + 1).to_le_bytes());
        bytes.extend_from_slice(&[0u8; 4]);
        let mut reader = ContainerReader::new(&bytes).unwrap();
        assert_eq!(
            reader.next_chunk(),
            Err(IoError::TooLarge {
                what: "chunk payload",
                limit: MAX_CHUNK_PAYLOAD,
            })
        );
    }

    #[test]
    fn bad_magic_version_and_header_crc_are_rejected() {
        let mut bad_magic = header();
        bad_magic[0] ^= 0x01;
        assert_eq!(
            ContainerReader::new(&bad_magic).err(),
            Some(IoError::BadHeader)
        );

        let mut bad_version = header();
        bad_version[5] ^= 0x01;
        assert_eq!(
            ContainerReader::new(&bad_version).err(),
            Some(IoError::BadHeader)
        );

        let mut bad_crc = header();
        bad_crc[9] ^= 0x01;
        assert_eq!(
            ContainerReader::new(&bad_crc).err(),
            Some(IoError::BadHeader)
        );
    }

    #[test]
    fn unknown_chunk_kind_is_returned_not_rejected() {
        let mut writer = ContainerWriter::new();
        writer.push(*b"FUTR", b"future payload").unwrap();
        let bytes = writer.finish();
        let mut reader = ContainerReader::new(&bytes).unwrap();
        assert_eq!(
            reader.next_chunk().unwrap(),
            Some(Chunk {
                kind: *b"FUTR",
                payload: b"future payload".to_vec(),
            })
        );
        assert_eq!(reader.next_chunk().unwrap(), None);
    }

    #[test]
    fn zero_chunks_is_valid() {
        let bytes = ContainerWriter::new().finish();
        assert_eq!(bytes.len(), HEADER_LEN);
        let mut reader = ContainerReader::new(&bytes).unwrap();
        assert_eq!(reader.next_chunk().unwrap(), None);
    }

    #[test]
    fn trailing_garbage_is_rejected() {
        let bytes = with_chunks(&[chunk_bytes(*b"DATA", b"hi")]);
        let mut with_tail = bytes.clone();
        with_tail.extend_from_slice(b"xyz");
        let mut reader = ContainerReader::new(&with_tail).unwrap();
        assert_eq!(
            reader.next_chunk().unwrap(),
            Some(Chunk {
                kind: *b"DATA",
                payload: b"hi".to_vec(),
            })
        );
        assert_eq!(reader.next_chunk(), Err(IoError::Truncated));

        let mut header_only = header().to_vec();
        header_only.push(0);
        let mut reader = ContainerReader::new(&header_only).unwrap();
        assert_eq!(reader.next_chunk(), Err(IoError::Truncated));
    }
}
