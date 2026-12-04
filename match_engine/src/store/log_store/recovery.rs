//! WAL record framing, segment recovery and state-file helpers.

use super::*;

// --- File format helpers

pub(super) fn segment_header() -> [u8; SEGMENT_HEADER_LEN as usize] {
    let mut header = [0u8; SEGMENT_HEADER_LEN as usize];
    header[0..4].copy_from_slice(SEGMENT_MAGIC);
    header[4..8].copy_from_slice(&SEGMENT_VERSION.to_le_bytes());
    header
}

pub(super) fn segment_path(dir: &Path, seq: u32) -> PathBuf {
    dir.join(format!("{seq:010}.wal"))
}

pub(super) fn write_segment_header(path: &Path) -> io::Result<()> {
    let mut file = OpenOptions::new().create_new(true).write(true).open(path)?;
    file.write_all(&segment_header())?;
    file.sync_all()
}

pub(super) fn decode_record<C: RaftTypeConfig>(payload: &[u8]) -> io::Result<WalRecord<C>> {
    postcard::from_bytes(payload).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Reads one WAL segment from memory, validating the header and every record
/// CRC.
///
/// This is the pure decoder behind [`read_wal_file`]; it is public so fuzz
/// targets and diagnostic tools can exercise the framing without touching the
/// filesystem. A truncated final frame is ignored, matching the recovery rule
/// that only the last segment may have a torn tail. A CRC mismatch or an
/// unsupported format returns an error.
pub fn read_wal_bytes<C: RaftTypeConfig>(bytes: &[u8]) -> io::Result<Vec<(u64, WalRecord<C>)>> {
    decode_wal_bytes::<C>(bytes, "WAL bytes")
}

fn decode_wal_bytes<C: RaftTypeConfig>(
    bytes: &[u8],
    source: &str,
) -> io::Result<Vec<(u64, WalRecord<C>)>> {
    let file_len = bytes.len() as u64;
    if file_len < SEGMENT_HEADER_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{source} has a truncated segment header"),
        ));
    }
    if &bytes[0..SEGMENT_MAGIC.len()] != SEGMENT_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{source} has a bad segment magic"),
        ));
    }
    let version = u32::from_le_bytes(
        bytes[SEGMENT_MAGIC.len()..SEGMENT_HEADER_LEN as usize]
            .try_into()
            .unwrap(),
    );
    if version != SEGMENT_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{source} has unsupported segment version {version}"),
        ));
    }

    let mut records = Vec::new();
    let mut pos = SEGMENT_HEADER_LEN;
    while pos < file_len {
        if pos + RECORD_HEADER_LEN > file_len {
            break;
        }
        let frame = &bytes[pos as usize..(pos + RECORD_HEADER_LEN) as usize];
        let len = u32::from_le_bytes(frame[0..4].try_into().unwrap());
        let crc = u32::from_le_bytes(frame[4..8].try_into().unwrap());
        if len > MAX_RECORD_LEN || pos + RECORD_HEADER_LEN + len as u64 > file_len {
            break;
        }
        let payload_start = (pos + RECORD_HEADER_LEN) as usize;
        let payload = &bytes[payload_start..payload_start + len as usize];
        if crc32fast::hash(payload) != crc {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{source} has a CRC mismatch at offset {pos}"),
            ));
        }
        records.push((pos, decode_record::<C>(payload)?));
        pos += RECORD_HEADER_LEN + len as u64;
    }
    Ok(records)
}

/// Reads one WAL segment without modifying it, validating the header and every
/// record CRC.
///
/// Returns `(offset, record)` pairs in file order. A truncated final frame is
/// ignored, matching the recovery rule that only the last segment may have a
/// torn tail. A CRC mismatch or an unsupported format returns an error.
pub fn read_wal_file<C: RaftTypeConfig>(path: &Path) -> io::Result<Vec<(u64, WalRecord<C>)>> {
    let bytes = std::fs::read(path)?;
    decode_wal_bytes::<C>(&bytes, &path.display().to_string())
}

/// One encoded WAL write, with the per-entry locations it will occupy once
/// written to a segment.
pub(super) struct EncodedChunk {
    pub(super) bytes: Vec<u8>,
    pub(super) first_index: Option<u64>,
    pub(super) last_index: Option<u64>,
    pub(super) entries: Vec<EncodedEntry>,
}

/// Location of one entry inside an [`EncodedChunk`].
pub(super) struct EncodedEntry {
    pub(super) index: u64,
    /// Filled in when the chunk is written to a segment.
    pub(super) seq: u32,
    /// Filled in when the chunk is written to a segment.
    pub(super) base: u64,
    /// Payload offset relative to `base`.
    pub(super) offset: u64,
    /// Payload length, excluding the frame header.
    pub(super) len: u32,
}

/// Encodes one append batch into byte-bounded chunks.
///
/// A chunk contains whole frames only. When `max_bytes` is zero, or one entry
/// alone is larger than the bound, the chunk may exceed `max_bytes`.
pub(super) fn encode_entries<C: RaftTypeConfig>(
    entries: &[C::Entry],
    max_bytes: usize,
) -> io::Result<Vec<EncodedChunk>>
where
    C::Entry: Clone,
{
    let mut chunks = Vec::new();
    let mut bytes = Vec::with_capacity(max_bytes.clamp(128, 64 * 1024));
    let mut locs = Vec::new();
    let mut first_index = None;
    let mut last_index = None;

    for entry in entries {
        let payload = postcard::to_allocvec(&WalRecordRef::<C>::Entry(entry))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let frame_len = RECORD_HEADER_LEN as usize + payload.len();

        if max_bytes > 0 && !bytes.is_empty() && bytes.len() + frame_len > max_bytes {
            chunks.push(EncodedChunk {
                bytes: std::mem::take(&mut bytes),
                first_index,
                last_index,
                entries: std::mem::take(&mut locs),
            });
            first_index = None;
        }

        let index = entry.log_id().index;
        let offset = bytes.len() as u64;
        bytes.extend_from_slice(&Disk::<C>::frame(&payload));
        bytes.extend_from_slice(&payload);
        locs.push(EncodedEntry {
            index,
            seq: 0,
            base: 0,
            offset,
            len: payload.len() as u32,
        });
        first_index.get_or_insert(index);
        last_index = Some(index);
    }

    if !bytes.is_empty() {
        chunks.push(EncodedChunk {
            bytes,
            first_index,
            last_index,
            entries: locs,
        });
    }

    Ok(chunks)
}

/// Rebuilds the index and hard state from every segment, truncating a torn tail in the last one.
struct RecoveredSegment {
    /// The segment metadata when the segment remains part of the log.
    meta: Option<SegmentMeta>,
    /// This segment is unusable; the caller must remove it and every later segment.
    stop: bool,
}

pub(super) fn recover_segments<C: RaftTypeConfig>(
    dir: &Path,
    index: &mut BTreeMap<u64, RecordLoc>,
    state: &mut RuntimeState<C>,
    recover_corrupt: bool,
) -> io::Result<Vec<SegmentMeta>> {
    let mut found: Vec<(u32, PathBuf)> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let seq = name.strip_suffix(".wal")?.parse::<u32>().ok()?;
            Some((seq, entry.path()))
        })
        .collect();
    found.sort_by_key(|(seq, _)| *seq);

    let mut segments = Vec::with_capacity(found.len());
    let mut expected_next = None;
    for position in 0..found.len() {
        let (seq, path) = &found[position];
        let is_last = position + 1 == found.len();
        let recovered = recover_segment::<C>(
            *seq,
            path,
            is_last,
            index,
            state,
            recover_corrupt,
            &mut expected_next,
        )?;
        let stop = recovered.stop;
        if let Some(meta) = recovered.meta {
            segments.push(meta);
        } else if stop {
            let _ = std::fs::remove_file(path);
        }
        if stop {
            for (_, later) in &found[position + 1..] {
                let _ = std::fs::remove_file(later);
            }
            break;
        }
    }

    Ok(segments)
}

fn recover_segment<C: RaftTypeConfig>(
    seq: u32,
    path: &Path,
    is_last: bool,
    index: &mut BTreeMap<u64, RecordLoc>,
    state: &mut RuntimeState<C>,
    recover_corrupt: bool,
    expected_next: &mut Option<u64>,
) -> io::Result<RecoveredSegment> {
    let file = OpenOptions::new().read(true).write(true).open(path)?;
    let bytes = std::fs::read(path)?;
    let file_len = bytes.len() as u64;
    let mut meta = SegmentMeta::new(seq, path.to_path_buf());

    if file_len < SEGMENT_HEADER_LEN {
        // A crash while creating a segment: only the last one may be repaired.
        if !is_last {
            if recover_corrupt {
                tracing::warn!(
                    path = %path.display(),
                    "discarding a non-last WAL segment with a truncated header"
                );
                return Ok(RecoveredSegment {
                    meta: None,
                    stop: true,
                });
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("segment {} has a truncated header", path.display()),
            ));
        }
        file.set_len(0)?;
        let mut file = OpenOptions::new().write(true).open(path)?;
        file.write_all(&segment_header())?;
        file.sync_all()?;
        return Ok(RecoveredSegment {
            meta: Some(meta),
            stop: false,
        });
    }

    let header = &bytes[..SEGMENT_HEADER_LEN as usize];
    if &header[0..4] != SEGMENT_MAGIC {
        if recover_corrupt {
            tracing::warn!(
                path = %path.display(),
                "discarding a WAL segment with a bad magic"
            );
            return Ok(RecoveredSegment {
                meta: None,
                stop: true,
            });
        }
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("segment {} has a bad magic", path.display()),
        ));
    }
    let version = u32::from_le_bytes(header[4..8].try_into().unwrap());
    if version != SEGMENT_VERSION {
        if recover_corrupt {
            tracing::warn!(
                path = %path.display(),
                version,
                "discarding a WAL segment with an unsupported version"
            );
            return Ok(RecoveredSegment {
                meta: None,
                stop: true,
            });
        }
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "segment {} has unsupported version {version}",
                path.display()
            ),
        ));
    }

    let mut pos = SEGMENT_HEADER_LEN;
    let mut valid_tail = pos;
    let mut torn = false;

    while pos < file_len {
        if pos + RECORD_HEADER_LEN > file_len {
            torn = true;
            break;
        }

        let frame = &bytes[pos as usize..(pos + RECORD_HEADER_LEN) as usize];
        let len = u32::from_le_bytes(frame[0..4].try_into().unwrap());
        let crc = u32::from_le_bytes(frame[4..8].try_into().unwrap());

        if len > MAX_RECORD_LEN || pos + RECORD_HEADER_LEN + len as u64 > file_len {
            torn = true;
            break;
        }

        let payload_start = (pos + RECORD_HEADER_LEN) as usize;
        let payload_end = payload_start + len as usize;
        let payload = &bytes[payload_start..payload_end];
        if crc32fast::hash(payload) != crc {
            torn = true;
            break;
        }

        let record = match decode_record::<C>(payload) {
            Ok(record) => record,
            Err(_) => {
                torn = true;
                break;
            }
        };

        match record {
            WalRecord::Entry(entry) => {
                let log_id = entry.log_id();
                let index_value = log_id.index;
                if let Some(expected) = *expected_next
                    && index_value != expected
                {
                    // A gap violates openraft's no-hole contract. Treat it like
                    // a torn record: keep the prefix before it.
                    torn = true;
                    break;
                }
                *expected_next = Some(index_value + 1);
                index.insert(
                    index_value,
                    RecordLoc {
                        seq,
                        offset: pos,
                        len,
                    },
                );
                if meta.first_index.is_none() {
                    meta.first_index = Some(index_value);
                }
                meta.last_index = Some(index_value);
                state.last_log_id = Some(log_id.clone());
            }
            WalRecord::Committed(committed) => {
                state.committed = committed;
            }
        }

        pos += RECORD_HEADER_LEN + len as u64;
        valid_tail = pos;
    }

    if torn {
        if !is_last && !recover_corrupt {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "segment {} has a torn record at offset {pos}; only the last segment may be truncated",
                    path.display()
                ),
            ));
        }
        tracing::warn!(
            path = %path.display(),
            offset = valid_tail,
            "discarding a torn WAL tail"
        );
        file.set_len(valid_tail)?;
        file.sync_all()?;
        return Ok(RecoveredSegment {
            meta: Some(meta),
            stop: !is_last,
        });
    }

    Ok(RecoveredSegment {
        meta: Some(meta),
        stop: false,
    })
}

pub(super) fn read_state_file(dir: &Path) -> io::Result<Option<Vec<u8>>> {
    match std::fs::read(dir.join(STATE_FILE)) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Rewrites the state file atomically: temp file, fsync, rename, fsync directory.
pub(super) fn write_state_file<C: RaftTypeConfig>(
    dir: &Path,
    state: &PersistedState<C>,
) -> io::Result<()> {
    let tmp = dir.join(format!("{STATE_FILE}.tmp"));
    let path = dir.join(STATE_FILE);
    let bytes =
        postcard::to_allocvec(state).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    let mut file = File::create(&tmp)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);

    std::fs::rename(&tmp, &path)?;
    sync_dir(dir)
}

#[cfg(unix)]
pub(super) fn read_exact_at(file: &File, mut offset: u64, mut buf: &mut [u8]) -> io::Result<()> {
    use std::os::unix::fs::FileExt;

    while !buf.is_empty() {
        let read = file.read_at(buf, offset)?;
        if read == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "short read"));
        }
        buf = &mut buf[read..];
        offset += read as u64;
    }
    Ok(())
}
