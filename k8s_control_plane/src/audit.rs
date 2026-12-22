//! Append-only durable audit log and catalog diff helpers.
//!
//! Audit rows are stored in a JSON-lines file independent of Kubernetes CRDs
//! and etcd. The manager appends every new audit row with fsync; startup replays
//! complete rows and drops a torn trailing line left by a crash.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{Map, Value, json};

use crate::error::ApiError;
use crate::store::{AuditEntry, Catalog};

/// Durable append-only JSONL audit sink.
#[derive(Debug)]
pub struct AuditLog {
    path: PathBuf,
    file: Mutex<File>,
}

impl AuditLog {
    /// Open (or create) the audit log and return all complete entries already
    /// present. A malformed trailing line is truncated so future appends stay
    /// valid JSONL.
    pub fn open(path: &Path) -> Result<(Self, Vec<AuditEntry>), ApiError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|error| {
                ApiError::internal(format!(
                    "create audit log dir {}: {error}",
                    parent.display()
                ))
            })?;
        }
        let existing = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => {
                return Err(ApiError::internal(format!(
                    "read audit log {}: {error}",
                    path.display()
                )));
            }
        };
        let mut entries = Vec::new();
        let mut valid_end = 0usize;
        let mut cursor = 0usize;
        while cursor < existing.len() {
            let line_end = existing[cursor..]
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(existing.len(), |offset| cursor + offset);
            let next = if line_end < existing.len() {
                line_end + 1
            } else {
                line_end
            };
            let line = &existing[cursor..line_end];
            if line.iter().all(u8::is_ascii_whitespace) {
                valid_end = next;
                cursor = next;
                continue;
            }
            let parsed = std::str::from_utf8(line)
                .ok()
                .and_then(|text| serde_json::from_str::<AuditEntry>(text).ok());
            match parsed {
                Some(entry) => {
                    entries.push(entry);
                    valid_end = next;
                    cursor = next;
                }
                None if line_end == existing.len() => {
                    tracing::warn!(
                        path = %path.display(),
                        offset = cursor,
                        "truncating torn trailing audit log line"
                    );
                    break;
                }
                None => {
                    return Err(ApiError::internal(format!(
                        "audit log {} is corrupt at byte {cursor}: malformed non-trailing JSONL row",
                        path.display()
                    )));
                }
            }
        }
        let needs_newline =
            valid_end > 0 && existing.get(valid_end.saturating_sub(1)) != Some(&b'\n');
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path)
            .map_err(|error| {
                ApiError::internal(format!("open audit log {}: {error}", path.display()))
            })?;
        if valid_end < existing.len() {
            file.set_len(valid_end as u64).map_err(|error| {
                ApiError::internal(format!(
                    "truncate audit log tail {}: {error}",
                    path.display()
                ))
            })?;
        }
        file.seek(SeekFrom::End(0)).map_err(|error| {
            ApiError::internal(format!("seek audit log {}: {error}", path.display()))
        })?;
        if needs_newline {
            file.write_all(b"\n").map_err(|error| {
                ApiError::internal(format!("finish audit log line {}: {error}", path.display()))
            })?;
        }
        file.flush().map_err(|error| {
            ApiError::internal(format!("flush audit log {}: {error}", path.display()))
        })?;
        Ok((
            Self {
                path: path.to_path_buf(),
                file: Mutex::new(file),
            },
            entries,
        ))
    }

    /// Append entries as JSON lines and fsync before returning.
    pub fn append(&self, entries: &[AuditEntry]) -> Result<(), ApiError> {
        if entries.is_empty() {
            return Ok(());
        }
        let mut bytes = Vec::new();
        for entry in entries {
            let line = serde_json::to_vec(entry).map_err(|error| {
                ApiError::internal(format!("encode audit entry {}: {error}", entry.id))
            })?;
            bytes.extend_from_slice(&line);
            bytes.push(b'\n');
        }
        let mut file = self
            .file
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        file.write_all(&bytes).map_err(|error| {
            ApiError::internal(format!("append audit log {}: {error}", self.path.display()))
        })?;
        file.sync_data().map_err(|error| {
            ApiError::internal(format!("fsync audit log {}: {error}", self.path.display()))
        })?;
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Snapshot of the changed entities and field-level before/after values for one mutation.
pub struct CatalogDiff {
    pub before: Value,
    pub after: Value,
    pub diff: Value,
}

impl CatalogDiff {
    /// True when no desired-state object changed (ignoring audit rows).
    pub fn is_empty(&self) -> bool {
        self.diff
            .get("added")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty)
            && self
                .diff
                .get("removed")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty)
            && self
                .diff
                .get("changed")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty)
    }

    /// Compact summary for the GUI/list views.
    pub fn summary(&self) -> String {
        let count = |key: &str| {
            self.diff
                .get(key)
                .and_then(Value::as_array)
                .map_or(0, Vec::len)
        };
        let mut parts = Vec::new();
        if count("added") > 0 {
            parts.push(format!("{} added", count("added")));
        }
        if count("removed") > 0 {
            parts.push(format!("{} removed", count("removed")));
        }
        if count("changed") > 0 {
            parts.push(format!("{} changed", count("changed")));
        }
        if parts.is_empty() {
            "no catalog change".to_string()
        } else {
            parts.join(", ")
        }
    }
}

fn catalog_entities(catalog: &Catalog) -> BTreeMap<String, Value> {
    let mut entities = BTreeMap::new();
    macro_rules! collect_map {
        ($kind:literal, $field:ident) => {
            for (name, value) in &catalog.$field {
                if let Ok(value) = serde_json::to_value(value) {
                    entities.insert(format!("{}/{}", $kind, name), value);
                }
            }
        };
    }
    collect_map!("cells", cells);
    collect_map!("shards", shards);
    collect_map!("symbols", symbols);
    collect_map!("deployments", deployments);
    collect_map!("routes", routes);
    collect_map!("marketDataServices", market_data_services);
    collect_map!("orderSystems", order_systems);
    collect_map!("ledgerServices", ledger_services);
    collect_map!("perpLedgerServices", perp_ledger_services);
    collect_map!("deliveryLedgerServices", delivery_ledger_services);
    collect_map!("optionUnderlyings", option_underlyings);
    collect_map!("optionExpiries", option_expiries);
    collect_map!("optionSeries", option_series);
    collect_map!("optionsRiskPolicies", options_risk_policies);
    collect_map!("optionLedgerServices", option_ledger_services);
    collect_map!("tradingTerminals", trading_terminals);
    entities
}

pub fn value_diff(path: &str, before: &Value, after: &Value, changes: &mut Vec<Value>) {
    if before == after {
        return;
    }
    match (before, after) {
        (Value::Object(left), Value::Object(right)) => {
            let mut keys: Vec<&String> = left.keys().chain(right.keys()).collect();
            keys.sort();
            keys.dedup();
            for key in keys {
                let child = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                match (left.get(key), right.get(key)) {
                    (Some(left), Some(right)) => value_diff(&child, left, right, changes),
                    (Some(left), None) => changes.push(json!({
                        "path": child,
                        "before": left,
                        "after": Value::Null,
                    })),
                    (None, Some(right)) => changes.push(json!({
                        "path": child,
                        "before": Value::Null,
                        "after": right,
                    })),
                    (None, None) => {}
                }
            }
        }
        (Value::Array(left), Value::Array(right)) if left.len() == right.len() => {
            for (index, (left, right)) in left.iter().zip(right.iter()).enumerate() {
                if left == right {
                    continue;
                }
                let child = format!("{path}[{index}]");
                value_diff(&child, left, right, changes);
            }
        }
        _ => changes.push(json!({
            "path": path,
            "before": before,
            "after": after,
        })),
    }
}

/// Compute the compact before/after entity snapshots and field-level diff
/// between two catalogs (ignoring audit entries themselves).
pub fn catalog_diff(before: &Catalog, after: &Catalog) -> CatalogDiff {
    let left = catalog_entities(before);
    let right = catalog_entities(after);
    let mut before_changed = Map::new();
    let mut after_changed = Map::new();
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut changed = Vec::new();
    let mut keys: Vec<&String> = left.keys().chain(right.keys()).collect();
    keys.sort();
    keys.dedup();
    for key in keys {
        match (left.get(key), right.get(key)) {
            (None, Some(value)) => {
                added.push(json!({ "entity": key, "after": value }));
                after_changed.insert(key.clone(), value.clone());
            }
            (Some(value), None) => {
                removed.push(json!({ "entity": key, "before": value }));
                before_changed.insert(key.clone(), value.clone());
            }
            (Some(old), Some(new)) if old != new => {
                let mut changes = Vec::new();
                value_diff("", old, new, &mut changes);
                changed.push(json!({
                    "entity": key,
                    "changes": changes,
                }));
                before_changed.insert(key.clone(), old.clone());
                after_changed.insert(key.clone(), new.clone());
            }
            _ => {}
        }
    }
    CatalogDiff {
        before: Value::Object(before_changed),
        after: Value::Object(after_changed),
        diff: json!({
            "added": added,
            "removed": removed,
            "changed": changed,
        }),
    }
}

/// Merge previously persisted audit rows into a freshly loaded catalog. The
/// durable log is authoritative for IDs it contains; in-memory/legacy JSON rows
/// with other IDs are retained so upgrading an existing JSON catalog does not
/// discard its earlier history.
pub fn merge_loaded_audit(catalog: &mut Catalog, loaded: Vec<AuditEntry>) {
    if loaded.is_empty() {
        return;
    }
    let mut entries: BTreeMap<u64, AuditEntry> = catalog
        .audit
        .drain(..)
        .map(|entry| (entry.id, entry))
        .collect();
    for entry in loaded {
        entries.insert(entry.id, entry);
    }
    let mut ordered: Vec<AuditEntry> = entries.into_values().collect();
    ordered.sort_by_key(|entry| entry.id);
    if let Some(max_id) = ordered.iter().map(|entry| entry.id).max() {
        catalog.next_audit_id = catalog.next_audit_id.max(max_id);
    }
    catalog.audit = ordered;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    fn entry(id: u64, action: &str) -> AuditEntry {
        serde_json::from_value(json!({
            "id": id,
            "at": 1_800_000_000u64 + id,
            "atMs": 1_800_000_000_000u64 + id,
            "actor": "alice",
            "action": action,
            "target": "fx-eu-01",
            "detail": format!("entry {id}"),
            "requestId": format!("req-{id}"),
            "reason": "test reason",
            "operationId": "op-1",
            "approvalId": "CHG-1",
            "source": "manager",
            "before": null,
            "after": {"ok": true},
            "diff": {"added": [], "removed": [], "changed": []}
        }))
        .unwrap()
    }

    fn temp_path(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir()
            .join(format!(
                "k8s-control-plane-audit-test-{}-{nanos}-{sequence}",
                std::process::id()
            ))
            .join(name)
    }

    #[test]
    fn opens_appends_and_truncates_a_torn_trailing_line() {
        let path = temp_path("audit.jsonl");
        let (log, loaded) = AuditLog::open(&path).unwrap();
        assert!(loaded.is_empty());
        log.append(&[entry(1, "create-symbol"), entry(2, "upgrade-shard")])
            .unwrap();
        drop(log);

        // Simulate a crash halfway through writing the next JSON line.
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.extend_from_slice(br#"{"id":999,"at":1800000000,"actor":"alice""#);
        std::fs::write(&path, bytes).unwrap();

        let (log, loaded) = AuditLog::open(&path).unwrap();
        assert_eq!(
            loaded.iter().map(|entry| entry.id).collect::<Vec<_>>(),
            vec![1, 2]
        );
        log.append(&[entry(3, "drop-shard")]).unwrap();
        drop(log);

        let (_, loaded) = AuditLog::open(&path).unwrap();
        assert_eq!(
            loaded.iter().map(|entry| entry.id).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().filter(|line| !line.is_empty()).count(), 3);
        assert!(text.ends_with('\n'));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn rejects_corruption_before_the_trailing_line() {
        let path = temp_path("audit.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "not-json\n{\"id\":2,\"at\":1800000000,\"actor\":\"a\",\"action\":\"b\",\"target\":\"c\"}\n",
        )
        .unwrap();
        let error = AuditLog::open(&path).unwrap_err();
        assert!(error.message.contains("corrupt at byte 0"), "{error:?}");
        // The error must not truncate away valid later rows.
        assert!(std::fs::read_to_string(&path).unwrap().contains("\"id\":2"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn catalog_diff_tracks_added_removed_and_changed_entities() {
        let mut before = Catalog::default();
        let mut after = Catalog::default();
        before.audit.push(entry(1, "old"));
        after.audit.push(entry(1, "old"));
        after.audit.push(entry(2, "new"));

        let mut cell = crate::store::demo_catalog().cells.remove("eu-1").unwrap();
        before.cells.insert(cell.name.clone(), cell.clone());
        cell.spec.namespaces = vec!["changed".to_string()];
        after.cells.insert(cell.name.clone(), cell);
        let mut removed = crate::store::demo_catalog().cells.remove("eu-1").unwrap();
        removed.name = "removed-cell".to_string();
        before.cells.insert(removed.name.clone(), removed);
        let mut added = crate::store::demo_catalog().cells.remove("eu-1").unwrap();
        added.name = "added-cell".to_string();
        after.cells.insert(added.name.clone(), added);

        let diff = catalog_diff(&before, &after);
        assert!(!diff.is_empty());
        assert_eq!(diff.diff["added"].as_array().unwrap().len(), 1);
        assert_eq!(diff.diff["removed"].as_array().unwrap().len(), 1);
        assert_eq!(diff.diff["changed"].as_array().unwrap().len(), 1);
        assert!(diff.summary().contains("changed"));
        assert!(diff.before.get("cells/eu-1").is_some());
        assert!(diff.after.get("cells/eu-1").is_some());
    }
}
