//! A read-only LevelDB reader, ported from leveldbReader.js. It reads the
//! table (`.ldb`) and log (`.log`) files directly and never opens the
//! database, so it takes no lock and writes nothing: safe to point at
//! another app's data, even while that app is running.
//!
//! Only what imports need: the latest live value of every key.

use std::collections::HashMap;
use std::io;
use std::path::Path;

const TABLE_MAGIC: [u8; 8] = [0x57, 0xfb, 0x80, 0x8b, 0x24, 0x75, 0x47, 0xdb];
const FOOTER_SIZE: usize = 48;
const LOG_BLOCK_SIZE: usize = 32768;
const LOG_HEADER_SIZE: usize = 7;
const WRITE_BATCH_HEADER: usize = 12;
const VALUE_TYPE_DELETION: u8 = 0;
const VALUE_TYPE_VALUE: u8 = 1;
const COMPRESSION_NONE: u8 = 0;
const COMPRESSION_SNAPPY: u8 = 1;
const MAX_VARINT_BYTES: usize = 10;

/// One write found in a file: a key, its value (empty for a deletion), and
/// its sequence number, which orders writes across files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub key: Vec<u8>,
    pub value: Vec<u8>,
    pub sequence: u64,
    pub value_type: u8,
}

fn read_varint(buf: &[u8], pos: usize) -> Option<(u64, usize)> {
    let mut result = 0u64;
    for i in 0..MAX_VARINT_BYTES {
        let byte = *buf.get(pos + i)?;
        result |= u64::from(byte & 0x7f).checked_shl(7 * i as u32)?;
        if byte & 0x80 == 0 {
            return Some((result, pos + i + 1));
        }
    }
    None
}

fn read_len(buf: &[u8], pos: usize) -> Option<(usize, usize)> {
    let (value, next) = read_varint(buf, pos)?;
    Some((usize::try_from(value).ok()?, next))
}

struct BlockHandle {
    offset: usize,
    size: usize,
    end: usize,
}

fn read_block_handle(buf: &[u8], pos: usize) -> Option<BlockHandle> {
    let (offset, next) = read_len(buf, pos)?;
    let (size, end) = read_len(buf, next)?;
    Some(BlockHandle { offset, size, end })
}

fn read_block(file: &[u8], handle: &BlockHandle) -> Option<Vec<u8>> {
    let end = handle.offset.checked_add(handle.size)?;
    let raw = file.get(handle.offset..end)?;
    match *file.get(end)? {
        COMPRESSION_NONE => Some(raw.to_vec()),
        COMPRESSION_SNAPPY => snap::raw::Decoder::new().decompress_vec(raw).ok(),
        _ => None,
    }
}

fn block_entries(block: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut entries = Vec::new();
    let mut pos = 0;
    let mut last_key: Vec<u8> = Vec::new();
    while pos < block.len() {
        let Some((shared, p)) = read_len(block, pos) else {
            break;
        };
        let Some((unshared, p)) = read_len(block, p) else {
            break;
        };
        let Some((value_len, p)) = read_len(block, p) else {
            break;
        };
        let key_end = p.saturating_add(unshared);
        let value_end = key_end.saturating_add(value_len);
        if shared > last_key.len() || value_end > block.len() {
            break;
        }
        let mut key = last_key[..shared].to_vec();
        key.extend_from_slice(&block[p..key_end]);
        entries.push((key.clone(), block[key_end..value_end].to_vec()));
        last_key = key;
        pos = value_end;
    }
    entries
}

fn split_internal_key(internal: &[u8], value: Vec<u8>) -> Option<Record> {
    let split = internal.len().checked_sub(8)?;
    let tag = u64::from_le_bytes(internal[split..].try_into().ok()?);
    Some(Record {
        key: internal[..split].to_vec(),
        value,
        sequence: tag >> 8,
        value_type: (tag & 0xff) as u8,
    })
}

/// Every entry in one table file.
pub fn parse_table(file: &[u8]) -> Result<Vec<Record>, String> {
    if file.len() < FOOTER_SIZE {
        return Ok(Vec::new());
    }
    let footer = &file[file.len() - FOOTER_SIZE..];
    if footer[40..] != TABLE_MAGIC {
        return Err("Not a valid SSTable (bad magic number)".into());
    }
    let meta = read_block_handle(footer, 0).ok_or("Failed to read metaindex handle")?;
    let index = read_block_handle(footer, meta.end).ok_or("Failed to read index handle")?;
    let index_block = read_block(file, &index).ok_or("Failed to read index block")?;

    let mut out = Vec::new();
    for (_, handle) in block_entries(&index_block) {
        let Some(handle) = read_block_handle(&handle, 0) else {
            continue;
        };
        // A damaged block costs its own entries, not the file's.
        let Some(data) = read_block(file, &handle) else {
            continue;
        };
        out.extend(
            block_entries(&data)
                .into_iter()
                .filter_map(|(key, value)| split_internal_key(&key, value)),
        );
    }
    Ok(out)
}

fn log_records(file: &[u8]) -> Vec<Vec<u8>> {
    let mut records = Vec::new();
    let mut pending: Option<Vec<u8>> = None;
    for block in file.chunks(LOG_BLOCK_SIZE) {
        let mut pos = 0;
        while pos + LOG_HEADER_SIZE <= block.len() {
            let length = usize::from(u16::from_le_bytes([block[pos + 4], block[pos + 5]]));
            let kind = block[pos + 6];
            let start = pos + LOG_HEADER_SIZE;
            let end = start + length;
            if end > block.len() || kind == 0 {
                break;
            }
            let chunk = &block[start..end];
            match kind {
                1 => {
                    records.push(chunk.to_vec());
                    pending = None;
                }
                2 => pending = Some(chunk.to_vec()),
                3 => {
                    if let Some(p) = pending.as_mut() {
                        p.extend_from_slice(chunk);
                    }
                }
                4 => {
                    if let Some(mut p) = pending.take() {
                        p.extend_from_slice(chunk);
                        records.push(p);
                    }
                }
                _ => {}
            }
            pos = end;
        }
    }
    records
}

fn parse_write_batch(batch: &[u8]) -> Vec<Record> {
    let mut out = Vec::new();
    if batch.len() < WRITE_BATCH_HEADER {
        return out;
    }
    let base = u64::from_le_bytes(batch[0..8].try_into().unwrap_or_default());
    let count = u32::from_le_bytes(batch[8..12].try_into().unwrap_or_default());
    let mut pos = WRITE_BATCH_HEADER;
    for offset in 0..u64::from(count) {
        let Some(&tag) = batch.get(pos) else {
            break;
        };
        let Some((key_len, p)) = read_len(batch, pos + 1) else {
            break;
        };
        let Some(key) = batch.get(p..p.saturating_add(key_len)) else {
            break;
        };
        pos = p + key_len;
        let value = match tag {
            VALUE_TYPE_VALUE => {
                let Some((value_len, p)) = read_len(batch, pos) else {
                    break;
                };
                let Some(value) = batch.get(p..p.saturating_add(value_len)) else {
                    break;
                };
                pos = p + value_len;
                value.to_vec()
            }
            VALUE_TYPE_DELETION => Vec::new(),
            _ => break,
        };
        out.push(Record {
            key: key.to_vec(),
            value,
            sequence: base.wrapping_add(offset),
            value_type: tag,
        });
    }
    out
}

/// Every write in one log file.
pub fn parse_log(file: &[u8]) -> Vec<Record> {
    log_records(file)
        .iter()
        .flat_map(|batch| parse_write_batch(batch))
        .collect()
}

/// The latest live value of every key across `files` (`(name, bytes)`).
/// Files that fail to parse are skipped.
pub fn latest_entries(files: &[(String, Vec<u8>)]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut latest: HashMap<Vec<u8>, Record> = HashMap::new();
    for (name, bytes) in files {
        let records = if name.ends_with(".ldb") || name.ends_with(".sst") {
            parse_table(bytes).unwrap_or_default()
        } else if name.ends_with(".log") {
            parse_log(bytes)
        } else {
            continue;
        };
        for record in records {
            let newer = latest
                .get(&record.key)
                .is_none_or(|seen| record.sequence > seen.sequence);
            if newer {
                latest.insert(record.key.clone(), record);
            }
        }
    }
    latest
        .into_values()
        .filter(|r| r.value_type != VALUE_TYPE_DELETION)
        .map(|r| (r.key, r.value))
        .collect()
}

/// Reads every table and log file in a LevelDB directory.
pub fn read_dir(dir: &Path) -> io::Result<Vec<(Vec<u8>, Vec<u8>)>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
            continue;
        };
        if name.ends_with(".ldb") || name.ends_with(".sst") || name.ends_with(".log") {
            files.push((name, std::fs::read(&path)?));
        }
    }
    Ok(latest_entries(&files))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn varint(mut value: usize, out: &mut Vec<u8>) {
        while value >= 0x80 {
            out.push((value as u8) | 0x80);
            value >>= 7;
        }
        out.push(value as u8);
    }

    fn batch(sequence: u64, writes: &[(&[u8], Option<&[u8]>)]) -> Vec<u8> {
        let mut out = sequence.to_le_bytes().to_vec();
        out.extend_from_slice(&(writes.len() as u32).to_le_bytes());
        for (key, value) in writes {
            out.push(if value.is_some() {
                VALUE_TYPE_VALUE
            } else {
                VALUE_TYPE_DELETION
            });
            varint(key.len(), &mut out);
            out.extend_from_slice(key);
            if let Some(value) = value {
                varint(value.len(), &mut out);
                out.extend_from_slice(value);
            }
        }
        out
    }

    /// A log file with each batch as one full record (checksums are not
    /// verified, so zeros do).
    fn log(batches: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        for batch in batches {
            out.extend_from_slice(&[0, 0, 0, 0]);
            out.extend_from_slice(&(batch.len() as u16).to_le_bytes());
            out.push(1);
            out.extend_from_slice(batch);
        }
        out
    }

    fn table_block(entries: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (key, value) in entries {
            varint(0, &mut out);
            varint(key.len(), &mut out);
            varint(value.len(), &mut out);
            out.extend_from_slice(key);
            out.extend_from_slice(value);
        }
        out
    }

    fn internal(key: &[u8], sequence: u64, kind: u8) -> Vec<u8> {
        let mut out = key.to_vec();
        out.extend_from_slice(&((sequence << 8) | u64::from(kind)).to_le_bytes());
        out
    }

    fn handle(offset: usize, size: usize) -> Vec<u8> {
        let mut out = Vec::new();
        varint(offset, &mut out);
        varint(size, &mut out);
        out
    }

    /// A table with one snappy-compressed data block.
    fn table(entries: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
        let data = snap::raw::Encoder::new()
            .compress_vec(&table_block(entries))
            .unwrap();
        let mut file = data.clone();
        file.extend_from_slice(&[COMPRESSION_SNAPPY, 0, 0, 0, 0]);
        let index = table_block(&[(b"k".to_vec(), handle(0, data.len()))]);
        let index_at = file.len();
        file.extend_from_slice(&index);
        file.extend_from_slice(&[COMPRESSION_NONE, 0, 0, 0, 0]);
        let mut footer = handle(0, 0);
        footer.extend(handle(index_at, index.len()));
        footer.resize(40, 0);
        footer.extend_from_slice(&TABLE_MAGIC);
        file.extend(footer);
        file
    }

    #[test]
    fn logs_and_tables_merge_by_sequence() {
        let ldb = table(&[
            (internal(b"a", 1, VALUE_TYPE_VALUE), b"old".to_vec()),
            (internal(b"b", 2, VALUE_TYPE_VALUE), b"kept".to_vec()),
            (internal(b"c", 3, VALUE_TYPE_VALUE), b"gone".to_vec()),
        ]);
        let log = log(&[batch(10, &[(b"a", Some(b"new")), (b"c", None)])]);
        let mut entries = latest_entries(&[
            ("000005.ldb".into(), ldb),
            ("000006.log".into(), log),
            ("LOG".into(), b"text".to_vec()),
        ]);
        entries.sort();
        assert_eq!(
            entries,
            [
                (b"a".to_vec(), b"new".to_vec()),
                (b"b".to_vec(), b"kept".to_vec())
            ]
        );
    }

    #[test]
    fn damaged_files_are_skipped() {
        assert!(parse_table(&[0u8; 60]).is_err());
        assert!(parse_log(&[1, 2, 3]).is_empty());
        let whole = log(&[batch(1, &[(b"a", Some(b"1"))])]);
        let torn = &whole[..whole.len() - 1];
        assert!(parse_log(torn).is_empty());
    }
}
