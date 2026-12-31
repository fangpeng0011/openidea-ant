//! Minimal read-only ZIP archive reader for Antlib jars.
//!
//! Supports stored (0) and deflated (8) entries. The central directory is
//! authoritative for sizes and offsets, so archives written with data
//! descriptors (flag bit 3) work as well.

use flate2::read::DeflateDecoder;
use std::io::Read;

const EOCD_SIG: u32 = 0x0605_4b50;
const CENTRAL_SIG: u32 = 0x0201_4b50;
const LOCAL_SIG: u32 = 0x0403_4b50;
const MAX_ENTRIES: usize = 20_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ZipEntry {
    pub name: String,
    pub method: u16,
    pub compressed_size: u32,
    pub uncompressed_size: u32,
    pub local_offset: u32,
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    let slice = bytes.get(at..at + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Lists the entries of a ZIP archive from its central directory.
pub fn entries(bytes: &[u8]) -> Result<Vec<ZipEntry>, String> {
    if bytes.len() < 22 {
        return Err("ZIP archive is too short".into());
    }
    let scan_start = bytes.len().saturating_sub(22 + 65_535);
    let mut eocd = None;
    for pos in (scan_start..=bytes.len() - 22).rev() {
        if u32_at(bytes, pos) == Some(EOCD_SIG) {
            let comment_len = u16_at(bytes, pos + 20).unwrap_or(0) as usize;
            if pos + 22 + comment_len <= bytes.len() {
                eocd = Some(pos);
                break;
            }
        }
    }
    let eocd = eocd.ok_or_else(|| "not a ZIP archive (no end of central directory)".to_owned())?;
    let count = u16_at(bytes, eocd + 10).ok_or_else(|| "truncated ZIP end record".to_owned())? as usize;
    if count == 0xffff {
        return Err("ZIP64 archives are not supported".into());
    }
    if count > MAX_ENTRIES {
        return Err("ZIP archive has too many entries".into());
    }
    let mut offset = u32_at(bytes, eocd + 16).ok_or_else(|| "truncated ZIP end record".to_owned())? as usize;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        if u32_at(bytes, offset) != Some(CENTRAL_SIG) {
            return Err("invalid ZIP central directory".into());
        }
        let method = u16_at(bytes, offset + 10).ok_or_else(|| "truncated ZIP entry".to_owned())?;
        let compressed_size = u32_at(bytes, offset + 20).ok_or_else(|| "truncated ZIP entry".to_owned())?;
        let uncompressed_size = u32_at(bytes, offset + 24).ok_or_else(|| "truncated ZIP entry".to_owned())?;
        let name_len = u16_at(bytes, offset + 28).ok_or_else(|| "truncated ZIP entry".to_owned())? as usize;
        let extra_len = u16_at(bytes, offset + 30).ok_or_else(|| "truncated ZIP entry".to_owned())? as usize;
        let comment_len = u16_at(bytes, offset + 32).ok_or_else(|| "truncated ZIP entry".to_owned())? as usize;
        let local_offset = u32_at(bytes, offset + 42).ok_or_else(|| "truncated ZIP entry".to_owned())?;
        let name_start = offset + 46;
        let name_end = name_start
            .checked_add(name_len)
            .filter(|end| *end <= bytes.len())
            .ok_or_else(|| "truncated ZIP entry name".to_owned())?;
        let name = String::from_utf8_lossy(&bytes[name_start..name_end])
            .replace('\\', "/")
            .trim_start_matches('/')
            .to_owned();
        out.push(ZipEntry { name, method, compressed_size, uncompressed_size, local_offset });
        offset = name_end
            .checked_add(extra_len)
            .and_then(|value| value.checked_add(comment_len))
            .ok_or_else(|| "truncated ZIP central directory".to_owned())?;
    }
    Ok(out)
}

/// Decompresses one entry, refusing outputs larger than `max_bytes`.
pub fn read_entry(archive: &[u8], entry: &ZipEntry, max_bytes: usize) -> Result<Vec<u8>, String> {
    if entry.uncompressed_size as usize > max_bytes {
        return Err(format!("ZIP entry '{}' is too large", entry.name));
    }
    let offset = entry.local_offset as usize;
    if u32_at(archive, offset) != Some(LOCAL_SIG) {
        return Err(format!("invalid local header for '{}'", entry.name));
    }
    let name_len = u16_at(archive, offset + 26).ok_or_else(|| "truncated ZIP local header".to_owned())? as usize;
    let extra_len = u16_at(archive, offset + 28).ok_or_else(|| "truncated ZIP local header".to_owned())? as usize;
    let data_start = offset
        .checked_add(30)
        .and_then(|value| value.checked_add(name_len))
        .and_then(|value| value.checked_add(extra_len))
        .ok_or_else(|| "invalid ZIP local header offset".to_owned())?;
    let data_end = data_start
        .checked_add(entry.compressed_size as usize)
        .filter(|end| *end <= archive.len())
        .ok_or_else(|| format!("truncated ZIP entry data for '{}'", entry.name))?;
    let compressed = &archive[data_start..data_end];
    match entry.method {
        0 => Ok(compressed.to_vec()),
        8 => {
            let mut out = Vec::new();
            DeflateDecoder::new(compressed)
                .take(max_bytes as u64 + 1)
                .read_to_end(&mut out)
                .map_err(|error| format!("cannot decompress '{}': {error}", entry.name))?;
            if out.len() > max_bytes {
                return Err(format!("ZIP entry '{}' exceeds the size limit", entry.name));
            }
            Ok(out)
        }
        other => Err(format!("unsupported ZIP compression method {other} for '{}'", entry.name)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_stored_and_deflated_entries() {
        let archive = include_bytes!("../tests/fixtures/sample.zip");
        let entries = entries(archive).unwrap();
        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert!(names.contains(&"antlib.xml"));
        assert!(names.contains(&"stored.txt"));
        let antlib = entries.iter().find(|entry| entry.name == "antlib.xml").unwrap();
        let data = read_entry(archive, antlib, 4096).unwrap();
        let text = String::from_utf8(data).unwrap();
        assert!(text.contains("<antlib"));
        assert!(text.contains("hello"));
        let stored = entries.iter().find(|entry| entry.name == "stored.txt").unwrap();
        assert_eq!(read_entry(archive, stored, 4096).unwrap(), b"stored content\n");
        assert!(read_entry(archive, antlib, 4).is_err());
    }

    #[test]
    fn rejects_garbage() {
        assert!(entries(b"not a zip").is_err());
        assert!(entries(&[0u8; 64]).is_err());
    }
}
