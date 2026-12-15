use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

use cgrx_core::Hash32;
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
pub(crate) fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().create_new(true).write(true).open(path)?;
    if bytes.len() >= COMPRESS_THRESHOLD {
        let compressed = zstd::encode_all(bytes, 3).map_err(io::Error::other)?;
        if compressed.len() < bytes.len() {
            file.write_all(COMPRESSED_MAGIC)?;
            file.write_all(&compressed)?;
            file.sync_all()?;
            return Ok(());
        }
    }
    file.write_all(bytes)?;
    file.sync_all()
}

/// Read bytes from disk, decompressing if the file starts with the magic header.
pub(crate) fn read_decompressed(path: &Path) -> io::Result<Vec<u8>> {
    read_decompressed_limited(path, u64::MAX)
}

/// Bounded read: decompression never allocates past `max_len`. A crafted
/// segment must fail the manifest size check without expanding unboundedly
/// in memory first (zstd bombs expand ~1000x their on-disk size).
pub(crate) fn read_decompressed_limited(path: &Path, max_len: u64) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let mut header = [0u8; 4];
    let header_read = file.read(&mut header)?;
    let limit = max_len.saturating_add(1);
    let mut bytes = Vec::new();
    if header_read == 4 && header == *COMPRESSED_MAGIC {
        zstd::Decoder::new(file)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
            .take(limit)
            .read_to_end(&mut bytes)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    } else {
        bytes.extend_from_slice(&header[..header_read]);
        file.take(limit.saturating_sub(header_read as u64))
            .read_to_end(&mut bytes)?;
    }
    if bytes.len() as u64 > max_len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "segment exceeds expected size",
        ));
    }
    Ok(bytes)
}

/// Inspect a segment file: read it, decompress if needed, and return manifest.
pub(crate) fn inspect(path: &Path, name: &str) -> io::Result<SegmentManifest> {
    let bytes = read_decompressed(path)?;
    Ok(SegmentManifest {
        name: name.to_owned(),
        size: bytes.len() as u64,
        hash: Hash32(*blake3::hash(&bytes).as_bytes()),
    })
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

pub(crate) fn sync_dir(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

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
