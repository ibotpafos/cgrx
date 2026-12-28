use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

use cgrx_core::Hash32;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

pub(crate) const REQUIRED_SEGMENTS: [&str; 3] = ["nodes.seg", "edges.seg", "terms.fst"];

/// Minimum size (bytes) above which segments are zstd-compressed on write.
const COMPRESS_THRESHOLD: usize = 4096;

/// 4-byte magic header identifying zstd-compressed segments.
const COMPRESSED_MAGIC: &[u8; 4] = b"CZST";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct SegmentManifest {
    pub name: String,
    pub size: u64,
    pub hash: Hash32,
}

pub(crate) fn valid_name(name: &str) -> bool {
    REQUIRED_SEGMENTS.contains(&name)
}

/// Write bytes to disk, compressing with zstd if above threshold.
/// A 4-byte magic header identifies compressed segments.
pub(crate) fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<blake3::Hash> {
    let mut file = OpenOptions::new().create_new(true).write(true).open(path)?;
    let reserved = bytes.starts_with(COMPRESSED_MAGIC);
    if bytes.len() >= COMPRESS_THRESHOLD || reserved {
        // Standard zstd readers concatenate frames. Check each against its
        // input in parallel, then commit the frames in their original order.
        let frames = bytes
            .par_chunks(2 * 1024 * 1024)
            .map(|chunk| {
                let frame = zstd::bulk::compress(chunk, 1)?;
                if zstd::bulk::decompress(&frame, chunk.len())? != chunk {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "segment encoding mismatch",
                    ));
                }
                Ok(frame.into_boxed_slice())
            })
            .collect::<io::Result<Vec<_>>>()?;
        if reserved || frames.iter().map(|frame| frame.len()).sum::<usize>() < bytes.len() {
            let mut digest = blake3::Hasher::new();
            file.write_all(COMPRESSED_MAGIC)?;
            digest.update(COMPRESSED_MAGIC);
            for frame in frames {
                file.write_all(&frame)?;
                digest.update(&frame);
            }
            file.sync_all()?;
            return Ok(digest.finalize());
        }
    }
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(blake3::hash(bytes))
}

/// Bounded read: decompression never allocates past `max_len`. A crafted
/// segment must fail the manifest size check without expanding unboundedly
/// in memory first (zstd bombs expand ~1000x their on-disk size).
pub(crate) fn read_decompressed_limited(path: &Path, max_len: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    decode_into(path, max_len, &mut bytes)?;
    Ok(bytes)
}

fn decode_into(path: &Path, max_len: u64, out: &mut impl Write) -> io::Result<u64> {
    let mut file = File::open(path)?;
    let mut header = [0u8; 4];
    let header_read = file.read(&mut header)?;
    let limit = max_len.saturating_add(1);
    let size = if header_read == 4 && header == *COMPRESSED_MAGIC {
        let mut reader = zstd::Decoder::new(file)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
            .take(limit);
        io::copy(&mut reader, out).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
    } else {
        out.write_all(&header[..header_read])?;
        header_read as u64
            + io::copy(
                &mut file.take(limit.saturating_sub(header_read as u64)),
                out,
            )?
    };
    if size > max_len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "segment exceeds expected size",
        ));
    }
    Ok(size)
}

pub(crate) fn read_verified(path: &Path, expected: &SegmentManifest) -> io::Result<Vec<u8>> {
    let bytes = read_decompressed_limited(path, expected.size)?;
    if bytes.len() as u64 != expected.size || blake3::hash(&bytes).as_bytes() != &expected.hash.0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("segment validation failed: {}", expected.name),
        ));
    }
    Ok(bytes)
}

/// Validate without allocating another copy of a large uncompressed graph.
pub(crate) fn verify(path: &Path, expected: &SegmentManifest) -> io::Result<()> {
    let mut digest = blake3::Hasher::new();
    let size = decode_into(path, expected.size, &mut digest)?;
    if size != expected.size || digest.finalize().as_bytes() != &expected.hash.0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("segment validation failed: {}", expected.name),
        ));
    }
    Ok(())
}

pub(crate) fn sync_dir(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn segments_round_trip_across_frames_and_reserved_prefix() {
        let path = std::env::temp_dir().join(format!("cgrx-frames-{}", std::process::id()));
        let mut large = vec![b'x'; 5 * 1024 * 1024];
        large[3 * 1024 * 1024] = b'y';
        for bytes in [large, b"CZSTraw".to_vec()] {
            write_synced(&path, &bytes).unwrap();
            let result = read_decompressed_limited(&path, bytes.len() as u64);
            let limited = read_decompressed_limited(&path, bytes.len() as u64 - 1);
            fs::remove_file(&path).unwrap();
            assert!(result.unwrap() == bytes);
            assert_eq!(limited.unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
    }

    #[test]
    fn zstd_expansion_beyond_manifest_size_is_rejected_without_full_decode() {
        let dir = std::env::temp_dir().join(format!("cgrx-segment-bomb-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("nodes.seg");
        // 64 MiB of zeros compresses to a few KiB: a bomb relative to the
        // 1 KiB the manifest claims this segment holds.
        let compressed = zstd::encode_all(vec![0u8; 64 * 1024 * 1024].as_slice(), 3).unwrap();
        let mut on_disk = COMPRESSED_MAGIC.to_vec();
        on_disk.extend_from_slice(&compressed);
        fs::write(&path, &on_disk).unwrap();
        let expected = SegmentManifest {
            name: "nodes.seg".to_owned(),
            size: 1024,
            hash: Hash32([0; 32]),
        };
        let error = read_verified(&path, &expected).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(
            error.to_string().contains("exceeds expected size"),
            "bomb must be stopped by the size bound, got: {error}"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
