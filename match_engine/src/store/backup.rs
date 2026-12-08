//! Portable backup, verify and restore for one Raft node data directory.
//!
//! The engine, spot ledger and perp ledger all keep the same durable Raft
//! layout: a `log/` WAL directory and a `snapshot/` directory under the node
//! data directory. This module captures both into a self-describing bundle with
//! SHA-256 file checksums and an optional logical state digest, verifies every
//! byte, and restores the directory for a scratch node or drill.
//!
//! The logical digest is supplied by the service (`StateDigest`); the backup
//! layer never guesses what "state" means for a particular state machine.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::io::Read;
use std::path::Path;
use std::path::PathBuf;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use serde::Deserialize;
use serde::Serialize;
use sha2::Digest;
use sha2::Sha256;

/// Bundle format for a node data directory.
pub const DATA_BACKUP_FORMAT: &str = "matchengine-raft-data-backup/v1";
pub const DATA_MANIFEST_FILE: &str = "backup.json";
pub const DATA_CHECKSUMS_FILE: &str = "SHA256SUMS";
pub const DATA_DIR: &str = "data";

/// One file in a data bundle, relative to the bundle `data/` directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DataBackupFile {
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
}

/// Logical digest reported by a service at backup time.
///
/// `hash` is a service-specific canonical hash (the ledgers use Blake3 over
/// their canonical state); `seq` is the applied service sequence and `counts`
/// carries the service's durable object counts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateDigest {
    pub hash: String,
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub counts: BTreeMap<String, u64>,
}

/// Hash the engine's canonical `StateMachineData` plus its durable counts.
pub fn engine_state_digest(data: &super::StateMachineData) -> StateDigest {
    let bytes = postcard::to_allocvec(data).expect("engine state encodes");
    let counts = BTreeMap::from([
        ("openOrders".to_string(), data.orders.len() as u64),
        ("openStops".to_string(), data.stops.len() as u64),
        ("events".to_string(), data.events.len() as u64),
        ("submissions".to_string(), data.submissions.len() as u64),
        ("symbolLocked".to_string(), u64::from(data.symbol_locked)),
    ]);
    StateDigest {
        hash: blake3::hash(&bytes).to_hex().to_string(),
        seq: data.sequence,
        counts,
    }
}

impl StateDigest {
    pub fn new(hash: impl Into<String>) -> Self {
        Self {
            hash: hash.into(),
            ..Self::default()
        }
    }
}

/// `backup.json` in a data bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DataBackupManifest {
    pub format: String,
    /// `engine`, `ledger` or `perp-ledger`.
    pub service: String,
    pub created_at_unix: u64,
    /// Absolute source directory recorded for audit; the restored data is
    /// independent of it.
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<StateDigest>,
    pub files: Vec<DataBackupFile>,
}

/// Captures `source/log` and `source/snapshot` into `out/data`.
///
/// `out` must not already exist. The returned manifest is the same one written
/// to `out/backup.json`.
pub fn create_data_backup(
    service: &str,
    source: &Path,
    out: &Path,
    state: Option<StateDigest>,
) -> io::Result<DataBackupManifest> {
    if out.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", out.display()),
        ));
    }
    let log = source.join("log");
    if !log.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} has no log directory", source.display()),
        ));
    }
    let snapshot = source.join("snapshot");
    let parent = out.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let name = out
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("backup");
    let temp = parent.join(format!(
        ".{name}.tmp-{}-{}",
        std::process::id(),
        now_nanos()
    ));
    if temp.exists() {
        fs::remove_dir_all(&temp)?;
    }
    fs::create_dir_all(temp.join(DATA_DIR))?;

    let result = (|| -> io::Result<DataBackupManifest> {
        let data = temp.join(DATA_DIR);
        copy_dir(&log, &data.join("log"))?;
        if snapshot.is_dir() {
            copy_dir(&snapshot, &data.join("snapshot"))?;
        }
        let mut files = Vec::new();
        collect_files(&data, &data, &mut files)?;
        files.sort_by(|left, right| left.path.cmp(&right.path));

        let manifest = DataBackupManifest {
            format: DATA_BACKUP_FORMAT.to_string(),
            service: service.to_string(),
            created_at_unix: now_secs(),
            source: source.display().to_string(),
            state,
            files,
        };
        let manifest_path = temp.join(DATA_MANIFEST_FILE);
        fs::write(
            &manifest_path,
            format!("{}\n", serde_json::to_string_pretty(&manifest)?),
        )?;

        let mut sums = Vec::with_capacity(manifest.files.len() + 1);
        sums.push((DATA_MANIFEST_FILE.to_string(), sha256_file(&manifest_path)?));
        for file in &manifest.files {
            sums.push((file.path.clone(), file.sha256.clone()));
        }
        sums.sort();
        let text = sums
            .into_iter()
            .map(|(path, sha)| format!("{sha}  {path}\n"))
            .collect::<String>();
        fs::write(temp.join(DATA_CHECKSUMS_FILE), text)?;
        Ok(manifest)
    })();

    match result {
        Ok(manifest) => {
            fs::rename(&temp, out)?;
            Ok(manifest)
        }
        Err(error) => {
            let _ = fs::remove_dir_all(&temp);
            Err(error)
        }
    }
}

/// Verifies the manifest and every file checksum in a data bundle.
pub fn verify_data_backup(bundle: &Path) -> io::Result<DataBackupManifest> {
    let manifest_path = bundle.join(DATA_MANIFEST_FILE);
    let manifest: DataBackupManifest =
        serde_json::from_slice(&fs::read(&manifest_path)?).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: {error}", manifest_path.display()),
            )
        })?;
    if manifest.format != DATA_BACKUP_FORMAT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported data backup format {}", manifest.format),
        ));
    }
    let checksums_text = fs::read_to_string(bundle.join(DATA_CHECKSUMS_FILE))?;
    let mut checksums = BTreeMap::new();
    for (line, raw) in checksums_text.lines().enumerate() {
        if raw.is_empty() {
            continue;
        }
        let Some((sha, path)) = raw.split_once("  ") else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: malformed line {}", DATA_CHECKSUMS_FILE, line + 1),
            ));
        };
        if checksums
            .insert(path.to_string(), sha.to_string())
            .is_some()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: duplicate entry {path}", DATA_CHECKSUMS_FILE),
            ));
        }
    }
    let actual_manifest = sha256_file(&manifest_path)?;
    match checksums.get(DATA_MANIFEST_FILE) {
        Some(expected) if expected == &actual_manifest => {}
        Some(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "backup.json checksum mismatch",
            ));
        }
        None => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "SHA256SUMS does not cover backup.json",
            ));
        }
    }
    for file in &manifest.files {
        let path = bundle.join(DATA_DIR).join(&file.path);
        let actual = sha256_file(&path)?;
        if actual != file.sha256 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} checksum mismatch", path.display()),
            ));
        }
        if checksums.get(&file.path) != Some(&actual) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} SHA256SUMS mismatch", file.path),
            ));
        }
    }
    // Restore copies the whole `data/` tree, so reject any unlisted or missing
    // file instead of restoring bytes the manifest never vouched for.
    let data_root = bundle.join(DATA_DIR);
    let mut on_disk = Vec::new();
    collect_files(&data_root, &data_root, &mut on_disk)?;
    let listed: BTreeSet<&str> = manifest
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    let actual: BTreeSet<&str> = on_disk.iter().map(|file| file.path.as_str()).collect();
    if listed != actual {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "data directory contents do not match the manifest",
        ));
    }
    if checksums.len() != manifest.files.len() + 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "SHA256SUMS does not cover exactly the manifest and data files",
        ));
    }
    Ok(manifest)
}

/// Verifies a bundle and copies `bundle/data/*` into `target`.
///
/// `target` must not exist or be an empty directory; restore into a fresh
/// scratch directory so a partial copy cannot be mistaken for a valid node.
pub fn restore_data_backup(bundle: &Path, target: &Path) -> io::Result<DataBackupManifest> {
    let manifest = verify_data_backup(bundle)?;
    if target.exists() {
        let mut entries = fs::read_dir(target)?;
        if entries.next().is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{} is not empty", target.display()),
            ));
        }
    }
    fs::create_dir_all(target)?;
    copy_dir(&bundle.join(DATA_DIR), target)?;
    Ok(manifest)
}

fn collect_files(root: &Path, current: &Path, out: &mut Vec<DataBackupFile>) -> io::Result<()> {
    for entry in fs::read_dir(current)? {
        let entry = entry?;
        let path = entry.path();
        let metadata = entry.metadata()?;
        if metadata.is_dir() {
            collect_files(root, &path, out)?;
        } else if metadata.is_file() {
            let relative = path
                .strip_prefix(root)
                .map_err(io::Error::other)?
                .to_string_lossy()
                .replace('\\', "/");
            out.push(DataBackupFile {
                path: relative,
                sha256: sha256_file(&path)?,
                bytes: metadata.len(),
            });
        }
    }
    Ok(())
}

fn copy_dir(source: &Path, target: &Path) -> io::Result<()> {
    fs::create_dir_all(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let from = entry.path();
        let to = target.join(entry.file_name());
        if entry.metadata()?.is_dir() {
            copy_dir(&from, &to)?;
        } else {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

fn hex_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex_bytes(&hasher.finalize()))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos())
}

/// One temporary directory helper used by tests and drills.
pub fn unique_backup_dir(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "matchengine-raft-backup-{label}-{}-{}",
        std::process::id(),
        now_nanos()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_verify_and_restore_preserve_the_data_directory() {
        let source = unique_backup_dir("source");
        let bundle = unique_backup_dir("bundle");
        let restored = unique_backup_dir("restored");
        fs::create_dir_all(source.join("log")).unwrap();
        fs::create_dir_all(source.join("snapshot")).unwrap();
        fs::write(source.join("log/0000000000.wal"), b"wal-data").unwrap();
        fs::write(source.join("snapshot/current.snap"), b"snapshot-data").unwrap();

        let manifest = create_data_backup(
            "ledger",
            &source,
            &bundle,
            Some(StateDigest {
                hash: "abc".to_string(),
                seq: 7,
                counts: BTreeMap::from([("orders".to_string(), 3)]),
            }),
        )
        .unwrap();
        assert_eq!(manifest.service, "ledger");
        assert_eq!(manifest.files.len(), 2);
        assert_eq!(verify_data_backup(&bundle).unwrap(), manifest);
        restore_data_backup(&bundle, &restored).unwrap();
        assert_eq!(
            fs::read(restored.join("log/0000000000.wal")).unwrap(),
            b"wal-data"
        );
        assert_eq!(
            fs::read(restored.join("snapshot/current.snap")).unwrap(),
            b"snapshot-data"
        );

        fs::write(bundle.join("data/log/0000000000.wal"), b"tampered").unwrap();
        assert!(verify_data_backup(&bundle).is_err());
        fs::write(bundle.join("data/log/0000000000.wal"), b"wal-data").unwrap();
        assert!(verify_data_backup(&bundle).is_ok());

        fs::write(bundle.join("data/log/extra.wal"), b"extra").unwrap();
        assert!(verify_data_backup(&bundle).is_err());
        fs::remove_file(bundle.join("data/log/extra.wal")).unwrap();

        let sums = bundle.join(DATA_CHECKSUMS_FILE);
        let original = fs::read_to_string(&sums).unwrap();
        fs::remove_file(&sums).unwrap();
        assert!(verify_data_backup(&bundle).is_err());
        fs::write(&sums, &original).unwrap();
        assert!(verify_data_backup(&bundle).is_ok());

        let _ = fs::remove_dir_all(source);
        let _ = fs::remove_dir_all(bundle);
        let _ = fs::remove_dir_all(restored);
    }
}
