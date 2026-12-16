//! Disposable binary cache. Only content digests and normalized E5 rows cross restarts.
use super::Vector;
use blake3::Hash;
use std::{
    collections::HashMap,
    fs,
    io::{self, BufReader, BufWriter, Read, Write},
    path::Path,
};
use tempfile::NamedTempFile;

const WIDTH: usize = 384;
const ROW: usize = 32 + WIDTH * 4;
pub(super) const MAX_ROWS: usize = 150_000;
const HEADER: usize = 32;
const CHECKSUM: usize = 32;
fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

pub(super) fn load(path: &Path, model: Hash) -> io::Result<HashMap<Hash, Vector>> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.len() > (HEADER + MAX_ROWS * ROW + CHECKSUM) as u64 {
        return Err(invalid());
    }
    let body = (meta.len() as usize)
        .checked_sub(HEADER + CHECKSUM)
        .ok_or_else(invalid)?;
    if !body.is_multiple_of(ROW) {
        return Err(invalid());
    }
    let mut input = BufReader::new(fs::File::open(path)?);
    let mut header = [0; HEADER];
    input.read_exact(&mut header)?;
    if &header != model.as_bytes() {
        return Err(invalid());
    }
    let mut digest = blake3::Hasher::new();
    digest.update(&header);
    let mut rows = HashMap::with_capacity(body / ROW);
    let mut row = [0; ROW];
    for _ in 0..body / ROW {
        input.read_exact(&mut row)?;
        digest.update(&row);
        let id = Hash::from_bytes(row[..32].try_into().unwrap());
        let mut vector = [0.0; WIDTH];
        for (v, bytes) in vector.iter_mut().zip(row[32..].chunks_exact(4)) {
            *v = f32::from_le_bytes(bytes.try_into().unwrap());
            if !v.is_finite() {
                return Err(invalid());
            }
        }
        if rows.insert(id, Vector::from(vector)).is_some() {
            return Err(invalid());
        }
    }
    let mut checksum = [0; CHECKSUM];
    input.read_exact(&mut checksum)?;
    if &checksum != digest.finalize().as_bytes() || input.read(&mut [0])? != 0 {
        return Err(invalid());
    }
    Ok(rows)
}

pub(super) fn stage(
    path: &Path,
    model: Hash,
    rows: &HashMap<Hash, Vector>,
) -> io::Result<NamedTempFile> {
    if rows.len() > MAX_ROWS {
        return Err(invalid());
    }
    let mut tmp = NamedTempFile::new_in(path.parent().ok_or_else(invalid)?)?;
    let mut output = BufWriter::new(tmp.as_file_mut());
    let mut digest = blake3::Hasher::new();
    digest.update(model.as_bytes());
    output.write_all(model.as_bytes())?;
    let mut row = [0; ROW];
    for (id, values) in rows {
        if values.len() != WIDTH {
            return Err(invalid());
        }
        row[..32].copy_from_slice(id.as_bytes());
        for (bytes, v) in row[32..].chunks_exact_mut(4).zip(values.iter()) {
            bytes.copy_from_slice(&v.to_le_bytes());
        }
        digest.update(&row);
        output.write_all(&row)?;
    }
    output.write_all(digest.finalize().as_bytes())?;
    output.flush()?;
    drop(output);
    tmp.as_file().sync_all()?;
    Ok(tmp)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_complete_matching_generations_are_readable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vectors");
        let model = blake3::hash(b"current");
        let rows = HashMap::from([(blake3::hash(b"document"), Vector::from([0.25; WIDTH]))]);
        stage(&path, model, &rows).unwrap().persist(&path).unwrap();
        let pending = stage(&path, model, &HashMap::new()).unwrap();
        assert_eq!(load(&path, model).unwrap(), rows);
        drop(pending);
        assert!(load(&path, blake3::hash(b"older")).is_err());
        let bytes = fs::read(&path).unwrap();
        for n in [0, HEADER, bytes.len() - 1] {
            fs::write(&path, &bytes[..n]).unwrap();
            assert!(load(&path, model).is_err());
        }
    }
}
