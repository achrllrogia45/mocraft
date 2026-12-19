//! Corrupt and oversized container, PNG, and project inputs return typed errors.

use mocraft_core::{Color, Document, Size};
use mocraft_io::IoError;
use mocraft_io::container::{ContainerReader, ContainerWriter, MAX_CHUNK_PAYLOAD};
use mocraft_io::png_image::{MAX_PIXELS, decode_png, encode_png};
use mocraft_project::{Project, ProjectError, load_project, save_project};
use mocraft_raster::Surface;
use mocraft_render::LayerPixels;

const HEADER_LEN: usize = 10;

fn filled(width: u32, height: u32, color: Color) -> Surface {
    let mut surface = Surface::new(width, height);
    surface.clear(color);
    surface
}

fn one_layer_project() -> Project {
    let mut document = Document::new("x", Size::new(2, 1));
    let id = document.active_layer_id().expect("default layer");
    let mut pixels = LayerPixels::new();
    pixels.set(id, filled(2, 1, Color::rgba(10, 20, 30, 255)));
    Project {
        document,
        pixels,
        selection: None,
    }
}

fn saved_bytes() -> Vec<u8> {
    save_project(&one_layer_project()).expect("save")
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    crc ^ u32::MAX
}

// PNG signature plus one IHDR chunk carrying the requested dimensions. The
// other fields describe an RGBA8, non-interlaced image, so read_info succeeds.
fn png_with_dimensions(width: u32, height: u32) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&width.to_be_bytes());
    data.extend_from_slice(&height.to_be_bytes());
    data.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut crc_input = Vec::from(b"IHDR");
    crc_input.extend_from_slice(&data);
    let crc = crc32(&crc_input);

    let mut bytes = Vec::from(b"\x89PNG\r\n\x1a\n");
    bytes.extend_from_slice(&13u32.to_be_bytes());
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&data);
    bytes.extend_from_slice(&crc.to_be_bytes());
    bytes
}

#[test]
fn corrupt_chunk_payload_returns_bad_checksum() {
    let mut bytes = saved_bytes();
    // Flip a byte inside the first DOC payload, after its 12-byte chunk header.
    bytes[HEADER_LEN + 12] ^= 0x01;
    assert_eq!(
        load_project(&bytes).err(),
        Some(ProjectError::Io(IoError::BadChecksum))
    );
    let mut reader = ContainerReader::new(&bytes).expect("header");
    assert_eq!(reader.next_chunk(), Err(IoError::BadChecksum));
}

#[test]
fn corrupt_chunk_crc_returns_bad_checksum() {
    let mut bytes = saved_bytes();
    // Flip a byte in the stored CRC of the first chunk (chunk offsets 8..12).
    bytes[HEADER_LEN + 8] ^= 0x01;
    let mut reader = ContainerReader::new(&bytes).expect("header");
    assert_eq!(reader.next_chunk(), Err(IoError::BadChecksum));
    assert_eq!(
        load_project(&bytes).err(),
        Some(ProjectError::Io(IoError::BadChecksum))
    );
}

#[test]
fn corrupted_header_returns_bad_header() {
    let mut bytes = saved_bytes();
    bytes[0] ^= 0x01; // break the magic
    assert_eq!(ContainerReader::new(&bytes).err(), Some(IoError::BadHeader));
    assert_eq!(
        load_project(&bytes).err(),
        Some(ProjectError::Io(IoError::BadHeader))
    );

    let mut bytes = saved_bytes();
    bytes[4] ^= 0x01; // break the version
    assert_eq!(
        load_project(&bytes).err(),
        Some(ProjectError::Io(IoError::BadHeader))
    );

    let mut bytes = saved_bytes();
    bytes[9] ^= 0x01; // break the header CRC
    assert_eq!(ContainerReader::new(&bytes).err(), Some(IoError::BadHeader));
}

#[test]
fn truncated_header_and_payload_return_truncated() {
    let bytes = saved_bytes();
    for len in 0..HEADER_LEN {
        assert_eq!(
            ContainerReader::new(&bytes[..len]).err(),
            Some(IoError::Truncated),
            "header len {len}"
        );
        assert_eq!(
            load_project(&bytes[..len]).err(),
            Some(ProjectError::Io(IoError::Truncated)),
            "header len {len}"
        );
    }

    // Truncate inside the first chunk's payload, keeping a valid header.
    let mid_payload = &bytes[..HEADER_LEN + 12 + 10];
    let mut reader = ContainerReader::new(mid_payload).expect("header");
    assert_eq!(reader.next_chunk(), Err(IoError::Truncated));

    // Dropping the last byte of the final empty END chunk leaves a short tail.
    assert_eq!(
        load_project(&bytes[..bytes.len() - 1]).err(),
        Some(ProjectError::Io(IoError::Truncated))
    );
}

#[test]
fn oversized_declared_chunk_length_returns_too_large() {
    let mut bytes = ContainerWriter::new().finish();
    bytes.extend_from_slice(b"DATA");
    bytes.extend_from_slice(&((MAX_CHUNK_PAYLOAD as u32) + 1).to_le_bytes());
    bytes.extend_from_slice(&[0u8; 4]);

    let mut reader = ContainerReader::new(&bytes).expect("header");
    assert_eq!(
        reader.next_chunk(),
        Err(IoError::TooLarge {
            what: "chunk payload",
            limit: MAX_CHUNK_PAYLOAD,
        })
    );
    assert_eq!(
        load_project(&bytes).err(),
        Some(ProjectError::Io(IoError::TooLarge {
            what: "chunk payload",
            limit: MAX_CHUNK_PAYLOAD,
        }))
    );
}

#[test]
fn truncated_and_garbage_png_return_invalid_image() {
    let valid = encode_png(&filled(1, 1, Color::WHITE)).expect("encode");
    assert!(matches!(
        decode_png(&valid[..valid.len() / 2]),
        Err(IoError::InvalidImage(_))
    ));
    assert!(matches!(
        decode_png(b"not a png"),
        Err(IoError::InvalidImage(_))
    ));
    assert!(matches!(decode_png(&[]), Err(IoError::InvalidImage(_))));
}

#[test]
fn oversized_png_dimensions_return_typed_error() {
    let bytes = png_with_dimensions(u32::MAX, u32::MAX);
    // The png crate may reject the header itself (InvalidImage) before our
    // checked_pixels guard runs (InvalidDimensions); both are typed, checked errors.
    match decode_png(&bytes) {
        Err(IoError::InvalidDimensions(w, h)) => assert_eq!((w, h), (u32::MAX, u32::MAX)),
        Err(IoError::InvalidImage(_)) => {}
        other => panic!("expected a typed dimension/image error, got {other:?}"),
    }
    assert!(u64::from(u32::MAX).saturating_mul(u64::from(u32::MAX)) > MAX_PIXELS as u64);
}

#[test]
fn valid_png_round_trips_exactly() {
    let mut surface = Surface::new(2, 2);
    surface.set(0, 0, Color::rgba(1, 2, 3, 0));
    surface.set(1, 0, Color::rgba(200, 100, 50, 1));
    surface.set(0, 1, Color::rgba(12, 34, 56, 127));
    surface.set(1, 1, Color::rgba(240, 240, 240, 254));
    let decoded = decode_png(&encode_png(&surface).expect("encode")).expect("decode");
    assert_eq!(decoded, surface);
}

#[test]
fn crc_valid_unknown_chunk_returns_unknown_chunk() {
    let mut writer = ContainerWriter::new();
    writer.push(*b"DOC ", &[1, 0]).expect("push DOC");
    writer.push(*b"FUTR", b"future").expect("push FUTR");
    assert_eq!(
        load_project(&writer.finish()).err(),
        Some(ProjectError::UnknownChunk(*b"FUTR"))
    );
}

#[test]
fn crc_valid_duplicate_doc_returns_duplicate_document() {
    let mut writer = ContainerWriter::new();
    writer.push(*b"DOC ", &[1, 0]).expect("push DOC");
    writer.push(*b"DOC ", &[1, 0]).expect("push DOC again");
    assert_eq!(
        load_project(&writer.finish()).err(),
        Some(ProjectError::DuplicateDocument)
    );
}

#[test]
fn crc_valid_duplicate_sel_returns_malformed() {
    let mut writer = ContainerWriter::new();
    writer.push(*b"SEL ", &[]).expect("push SEL");
    writer.push(*b"SEL ", &[]).expect("push SEL again");
    assert_eq!(
        load_project(&writer.finish()).err(),
        Some(ProjectError::Malformed("duplicate SEL chunk"))
    );
}

#[test]
fn crc_valid_chunk_after_end_returns_malformed() {
    let mut writer = ContainerWriter::new();
    writer.push(*b"END ", &[]).expect("push END");
    writer.push(*b"DOC ", &[1, 0]).expect("push DOC after END");
    assert_eq!(
        load_project(&writer.finish()).err(),
        Some(ProjectError::Malformed("chunk after END"))
    );
}

#[test]
fn crc_valid_truncated_doc_payload_returns_malformed() {
    // Version u16 followed by only one byte of the four-byte name length.
    let mut writer = ContainerWriter::new();
    writer.push(*b"DOC ", &[1, 0, 1]).expect("push DOC");
    assert_eq!(
        load_project(&writer.finish()).err(),
        Some(ProjectError::Malformed("truncated payload"))
    );
}
