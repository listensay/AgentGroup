use std::io::{Read, Write};

use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use rusqlite::{OptionalExtension, Transaction, params, types::Value};

use crate::{
    database::DbResult,
    terminal::{TerminalFrame, TerminalSnapshot, compact_frames},
};

const MAGIC: &[u8; 4] = b"AGTS";
const VERSION_V1: u8 = 1;
const FLAG_CLOSED: u8 = 1 << 0;
const FLAG_HAS_COLS: u8 = 1 << 1;
const FLAG_HAS_ROWS: u8 = 1 << 2;
const MAX_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;

pub(crate) const DEFAULT_MAX_SNAPSHOT_BYTES: usize = 256 * 1024 * 1024;
pub(crate) const DEFAULT_MAX_SNAPSHOT_COUNT: usize = 500;

#[derive(Clone, Debug)]
pub(crate) struct EncodedTerminalSnapshot {
    bytes: Vec<u8>,
}

impl EncodedTerminalSnapshot {
    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub(crate) fn byte_size(&self) -> DbResult<i64> {
        Ok(i64::try_from(self.bytes.len())?)
    }
}

pub(crate) fn encode_snapshot(snapshot: &TerminalSnapshot) -> DbResult<EncodedTerminalSnapshot> {
    let frames = compact_frames(snapshot.frames.clone());
    let estimated_data: usize = frames.iter().map(|frame| frame.data.len() + 17).sum();
    let mut payload = Vec::with_capacity(13 + estimated_data);
    payload.extend_from_slice(&u64::try_from(snapshot.sequence)?.to_le_bytes());
    payload.push(u8::from(snapshot.closed));
    payload.extend_from_slice(&u32::try_from(frames.len())?.to_le_bytes());
    for frame in &frames {
        payload.extend_from_slice(&u64::try_from(frame.sequence)?.to_le_bytes());
        let mut flags = 0u8;
        if frame.closed {
            flags |= FLAG_CLOSED;
        }
        if frame.cols.is_some() {
            flags |= FLAG_HAS_COLS;
        }
        if frame.rows.is_some() {
            flags |= FLAG_HAS_ROWS;
        }
        payload.push(flags);
        if let Some(cols) = frame.cols {
            payload.extend_from_slice(&cols.to_le_bytes());
        }
        if let Some(rows) = frame.rows {
            payload.extend_from_slice(&rows.to_le_bytes());
        }
        payload.extend_from_slice(&u32::try_from(frame.data.len())?.to_le_bytes());
        payload.extend_from_slice(&frame.data);
    }

    let mut out = Vec::with_capacity(MAGIC.len() + 1 + payload.len().min(64 * 1024));
    out.extend_from_slice(MAGIC);
    out.push(VERSION_V1);
    let mut encoder = ZlibEncoder::new(out, Compression::default());
    encoder.write_all(&payload)?;
    let bytes = encoder.finish()?;
    Ok(EncodedTerminalSnapshot { bytes })
}

fn read_exact<'a>(cursor: &mut &'a [u8], count: usize) -> DbResult<&'a [u8]> {
    if cursor.len() < count {
        return Err("终端快照数据不完整".into());
    }
    let (head, tail) = cursor.split_at(count);
    *cursor = tail;
    Ok(head)
}

fn read_u8(cursor: &mut &[u8]) -> DbResult<u8> {
    Ok(read_exact(cursor, 1)?[0])
}

fn read_u16(cursor: &mut &[u8]) -> DbResult<u16> {
    let bytes: [u8; 2] = read_exact(cursor, 2)?.try_into()?;
    Ok(u16::from_le_bytes(bytes))
}

fn read_u32(cursor: &mut &[u8]) -> DbResult<u32> {
    let bytes: [u8; 4] = read_exact(cursor, 4)?.try_into()?;
    Ok(u32::from_le_bytes(bytes))
}

fn read_u64(cursor: &mut &[u8]) -> DbResult<u64> {
    let bytes: [u8; 8] = read_exact(cursor, 8)?.try_into()?;
    Ok(u64::from_le_bytes(bytes))
}

fn decode_v1(compressed: &[u8]) -> DbResult<TerminalSnapshot> {
    let mut decoder = ZlibDecoder::new(compressed);
    let mut payload = Vec::new();
    decoder
        .by_ref()
        .take((MAX_DECOMPRESSED_BYTES + 1) as u64)
        .read_to_end(&mut payload)?;
    if payload.len() > MAX_DECOMPRESSED_BYTES {
        return Err("终端快照解压后体积超出限制".into());
    }

    let mut cursor = payload.as_slice();
    let sequence = usize::try_from(read_u64(&mut cursor)?)?;
    let closed_flag = read_u8(&mut cursor)?;
    let closed = match closed_flag {
        0 => false,
        1 => true,
        _ => return Err("终端快照状态字段无效".into()),
    };
    let frame_count = usize::try_from(read_u32(&mut cursor)?)?;
    let mut frames = Vec::with_capacity(frame_count.min(1024));
    for _ in 0..frame_count {
        let frame_sequence = usize::try_from(read_u64(&mut cursor)?)?;
        let flags = read_u8(&mut cursor)?;
        let frame_closed = (flags & FLAG_CLOSED) != 0;
        let cols = if (flags & FLAG_HAS_COLS) != 0 {
            Some(read_u16(&mut cursor)?)
        } else {
            None
        };
        let rows = if (flags & FLAG_HAS_ROWS) != 0 {
            Some(read_u16(&mut cursor)?)
        } else {
            None
        };
        let data_len = usize::try_from(read_u32(&mut cursor)?)?;
        let data = read_exact(&mut cursor, data_len)?.to_vec();
        frames.push(TerminalFrame {
            sequence: frame_sequence,
            data,
            cols,
            rows,
            closed: frame_closed,
        });
    }
    if !cursor.is_empty() {
        return Err("终端快照包含多余字节".into());
    }
    Ok(TerminalSnapshot {
        frames: compact_frames(frames),
        sequence,
        closed,
    })
}

pub(crate) fn decode_snapshot(raw: Value) -> DbResult<TerminalSnapshot> {
    match raw {
        Value::Blob(bytes) if bytes.starts_with(MAGIC) => {
            let Some(&version) = bytes.get(MAGIC.len()) else {
                return Err("终端快照头不完整".into());
            };
            match version {
                VERSION_V1 => decode_v1(&bytes[MAGIC.len() + 1..]),
                other => Err(format!("不支持的终端快照版本：{other}").into()),
            }
        }
        Value::Text(text) => {
            let mut snapshot: TerminalSnapshot = serde_json::from_str(&text)?;
            snapshot.frames = compact_frames(snapshot.frames);
            Ok(snapshot)
        }
        Value::Blob(bytes) => {
            let mut snapshot: TerminalSnapshot = serde_json::from_slice(&bytes)?;
            snapshot.frames = compact_frames(snapshot.frames);
            Ok(snapshot)
        }
        _ => Err("终端快照格式无效".into()),
    }
}

pub(crate) fn load_raw_snapshot(tx: &Transaction<'_>, id: i64) -> DbResult<Option<Value>> {
    Ok(tx
        .query_row(
            "SELECT snapshot FROM reply_terminals WHERE id=?",
            [id],
            |row| row.get(0),
        )
        .optional()?)
}

pub(crate) fn enforce_retention(
    tx: &Transaction<'_>,
    max_bytes: usize,
    max_count: usize,
) -> DbResult<usize> {
    let rows: Vec<(i64, u128)> = {
        let mut stmt = tx.prepare("SELECT id, byte_size FROM reply_terminals ORDER BY id ASC")?;
        stmt.query_map([], |row| {
            let id: i64 = row.get(0)?;
            let size: i64 = row.get(1)?;
            Ok((id, u128::try_from(size.max(0)).unwrap_or(0)))
        })?
        .collect::<Result<_, _>>()?
    };

    let max_bytes = u128::try_from(max_bytes).unwrap_or(u128::MAX);
    let mut remaining_count = rows.len();
    let mut remaining_bytes: u128 = rows.iter().map(|(_, size)| *size).sum();
    if remaining_count <= max_count && remaining_bytes <= max_bytes {
        return Ok(0);
    }

    let mut evict_ids = Vec::new();
    for (id, size) in rows {
        if remaining_count <= max_count && remaining_bytes <= max_bytes {
            break;
        }
        evict_ids.push(id);
        remaining_count -= 1;
        remaining_bytes = remaining_bytes.saturating_sub(size);
    }

    let mut delete_stmt = tx.prepare("DELETE FROM reply_terminals WHERE id=?")?;
    for id in &evict_ids {
        delete_stmt.execute([id])?;
    }
    Ok(evict_ids.len())
}

pub(crate) fn save_encoded_snapshot(
    tx: &Transaction<'_>,
    id: i64,
    message_id: &str,
    encoded: &EncodedTerminalSnapshot,
) -> DbResult<usize> {
    tx.execute(
        "INSERT INTO reply_terminals(id,message_id,snapshot,byte_size) VALUES (?,?,?,?)",
        params![id, message_id, encoded.as_bytes(), encoded.byte_size()?],
    )?;
    enforce_retention(tx, DEFAULT_MAX_SNAPSHOT_BYTES, DEFAULT_MAX_SNAPSHOT_COUNT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compressed_blob_round_trips_ansi_resize_sequence_and_closed_state() {
        let snapshot = TerminalSnapshot {
            frames: vec![
                TerminalFrame {
                    sequence: 1,
                    data: Vec::new(),
                    cols: Some(120),
                    rows: Some(40),
                    closed: false,
                },
                TerminalFrame {
                    sequence: 2,
                    data: b"\x1b[32mhello\x1b[0m ".to_vec(),
                    cols: None,
                    rows: None,
                    closed: false,
                },
                TerminalFrame {
                    sequence: 3,
                    data: "中文输出\r\n".as_bytes().to_vec(),
                    cols: None,
                    rows: None,
                    closed: false,
                },
                TerminalFrame {
                    sequence: 4,
                    data: Vec::new(),
                    cols: None,
                    rows: None,
                    closed: true,
                },
            ],
            sequence: 4,
            closed: true,
        };

        let encoded = encode_snapshot(&snapshot).unwrap();
        assert!(encoded.as_bytes().starts_with(MAGIC));
        assert_eq!(encoded.as_bytes()[MAGIC.len()], VERSION_V1);

        let decoded = decode_snapshot(Value::Blob(encoded.as_bytes().to_vec())).unwrap();
        assert_eq!(decoded.sequence, 4);
        assert!(decoded.closed);
        assert_eq!(decoded.frames.len(), 3);
        assert_eq!(decoded.frames[0].cols, Some(120));
        assert_eq!(decoded.frames[0].rows, Some(40));
        assert_eq!(
            String::from_utf8(decoded.frames[1].data.clone()).unwrap(),
            "\x1b[32mhello\x1b[0m 中文输出\r\n"
        );
        assert_eq!(decoded.frames[1].sequence, 3);
        assert!(decoded.frames[2].closed);
    }

    #[test]
    fn decodes_legacy_json_text_and_rejects_unknown_version() {
        let legacy_json = serde_json::json!({
            "frames": [
                { "sequence": 1, "data": [104, 105], "cols": 80, "rows": 24, "closed": false },
                { "sequence": 2, "data": [], "cols": null, "rows": null, "closed": true }
            ],
            "sequence": 2,
            "closed": true
        })
        .to_string();
        let decoded = decode_snapshot(Value::Text(legacy_json)).unwrap();
        assert_eq!(decoded.sequence, 2);
        assert!(decoded.closed);
        assert_eq!(decoded.frames[0].data, b"hi");
        assert_eq!(decoded.frames[0].cols, Some(80));
        assert_eq!(decoded.frames[0].rows, Some(24));

        let err = decode_snapshot(Value::Blob(b"AGTS\x02rest".to_vec())).unwrap_err();
        assert!(err.to_string().contains("不支持的终端快照版本"));
    }
}
