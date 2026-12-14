//! Reloadable options worker target projection.
//!
//! The operator renders one `targets.json` per options cell with the resolved
//! contract set. The dispatcher and ingestor mount it and reload on a content
//! hash, so a new daily date does not roll either Deployment (#56/D2).

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Context;
use anyhow::Result;
use serde::Deserialize;

use crate::dispatch::EngineTarget;

/// One resolved contract target.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionTargetEntry {
    /// Replicated contract target id.
    pub target: u64,
    /// Replicated contract id.
    pub contract: u32,
    /// Engine HTTP address (the gRPC port is derived as port + 1000).
    pub engine: String,
    /// Raft node id of the engine at `engine`.
    #[serde(default = "default_engine_id")]
    pub engine_id: u64,
    /// LiveContract phase at projection time (`trading`, `close_only`, ...).
    #[serde(default)]
    pub phase: String,
    /// LiveContract chain revision at projection time.
    #[serde(default)]
    pub chain_revision: u64,
    /// LiveContract per-contract revision at projection time.
    #[serde(default)]
    pub live_revision: u64,
    /// LiveContract family group (`QQQ-261225`); empty on older files.
    #[serde(default)]
    pub group: String,
}

/// One option family's chain/phase projection (#53c).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionTargetGroup {
    /// Family name (`QQQ-261225`).
    #[serde(default)]
    pub family: String,
    #[serde(default)]
    pub underlying: String,
    #[serde(default)]
    pub expiry_ts: u64,
    #[serde(default)]
    pub phase: String,
    /// Monotonic per-family chain revision.
    #[serde(default)]
    pub chain_revision: u64,
    #[serde(default)]
    pub contracts: u32,
    #[serde(default)]
    pub ready_contracts: u32,
}

fn default_engine_id() -> u64 {
    1
}

/// A reverted target file must not move the applied catalog backwards on a
/// watch/re-list recovery. `0` marks an older/unversioned file and is accepted.
pub fn revision_is_stale(previous: u64, next: u64) -> bool {
    previous > 0 && next > 0 && next < previous
}

/// JSON document mounted as `/etc/options/targets.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionTargetsFile {
    /// Monotonic catalog revision from the LiveContract projection (0 on
    /// older files). The content hash still decides whether to reload.
    #[serde(default)]
    pub catalog_revision: u64,
    /// Per-family projection. A target's `chainRevision` matches its group
    /// entry; workers refresh a lane only when the engine mapping changes and
    /// log the group revision when the family changes.
    #[serde(default)]
    pub groups: Vec<OptionTargetGroup>,
    #[serde(default)]
    pub targets: Vec<OptionTargetEntry>,
}

impl OptionTargetsFile {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = std::fs::read(path)
            .with_context(|| format!("read options targets {}", path.display()))?;
        let file = serde_json::from_slice::<Self>(&raw)
            .with_context(|| format!("parse options targets {}", path.display()))?;
        file.validate()?;
        Ok(file)
    }

    pub fn validate(&self) -> Result<()> {
        let mut groups = BTreeMap::new();
        for group in &self.groups {
            if group.family.trim().is_empty() {
                anyhow::bail!("option target group has an empty family");
            }
            if groups
                .insert(group.family.as_str(), group.chain_revision)
                .is_some()
            {
                anyhow::bail!("duplicate option target group {}", group.family);
            }
        }
        let mut targets = BTreeMap::new();
        let mut contracts = BTreeMap::new();
        for entry in &self.targets {
            if entry.target == 0 || entry.contract == 0 {
                anyhow::bail!("options target and contract must be non-zero");
            }
            if entry.engine.trim().is_empty() {
                anyhow::bail!(
                    "options target {} has an empty engine address",
                    entry.target
                );
            }
            if targets
                .insert(entry.target, entry.contract)
                .is_some_and(|existing| existing != entry.contract)
            {
                anyhow::bail!("duplicate options target {}", entry.target);
            }
            if contracts
                .insert(entry.contract, entry.target)
                .is_some_and(|existing| existing != entry.target)
            {
                anyhow::bail!(
                    "contract {} is bound to more than one target",
                    entry.contract
                );
            }
            if !entry.group.is_empty() {
                let Some(revision) = groups.get(entry.group.as_str()) else {
                    anyhow::bail!(
                        "target {} references unknown group {}",
                        entry.target,
                        entry.group
                    );
                };
                if entry.chain_revision > 0 && *revision > 0 && entry.chain_revision != *revision {
                    anyhow::bail!(
                        "target {} is at group revision {} but {} is at {}",
                        entry.target,
                        entry.chain_revision,
                        entry.group,
                        revision
                    );
                }
            }
        }
        Ok(())
    }

    /// Dispatcher map: `target -> engine client config`.
    pub fn engines(&self) -> BTreeMap<u64, EngineTarget> {
        self.targets
            .iter()
            .map(|entry| {
                (
                    entry.target,
                    EngineTarget {
                        http_addr: entry.engine.clone(),
                        engine_id: entry.engine_id,
                    },
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_file_validates_and_builds_the_dispatcher_map() {
        let file: OptionTargetsFile = serde_json::from_str(
            r#"{
                "catalogRevision": 9,
                "groups": [
                    {"family": "QQQ-261225", "underlying": "QQQ", "chainRevision": 9, "phase": "trading", "contracts": 2, "readyContracts": 2}
                ],
                "targets": [
                    {"target": 31, "contract": 300000000, "engine": "engine:21201", "engineId": 4, "phase": "trading", "chainRevision": 9, "group": "QQQ-261225"},
                    {"target": 32, "contract": 300000001, "engine": "engine:21202", "chainRevision": 9, "group": "QQQ-261225"}
                ]
            }"#,
        )
        .unwrap();
        file.validate().unwrap();
        let engines = file.engines();
        assert_eq!(engines.len(), 2);
        let revised: OptionTargetsFile = serde_json::from_str(
            r#"{"catalogRevision": 7, "targets": [
                {"target": 1, "contract": 2, "engine": "engine:1", "phase": "close_only", "chainRevision": 7}
            ]}"#,
        )
        .unwrap();
        assert_eq!(revised.catalog_revision, 7);
        assert_eq!(revised.targets[0].phase, "close_only");
        assert_eq!(revised.targets[0].chain_revision, 7);
        assert_eq!(engines[&31].http_addr, "engine:21201");
        assert_eq!(engines[&31].engine_id, 4);
        assert_eq!(engines[&32].engine_id, 1);
        assert_eq!(file.groups[0].family, "QQQ-261225");
        assert_eq!(file.groups[0].chain_revision, 9);
    }

    #[test]
    fn reverted_catalog_revisions_are_stale() {
        assert!(revision_is_stale(9, 8));
        assert!(!revision_is_stale(9, 9));
        assert!(!revision_is_stale(9, 10));
        assert!(!revision_is_stale(0, 8));
        assert!(!revision_is_stale(9, 0));
    }

    #[test]
    fn target_file_rejects_duplicates_and_empty_addresses() {
        let duplicate: OptionTargetsFile = serde_json::from_str(
            r#"{"targets": [
                {"target": 31, "contract": 1, "engine": "a:1"},
                {"target": 31, "contract": 2, "engine": "b:1"}
            ]}"#,
        )
        .unwrap();
        assert!(duplicate.validate().is_err());
        let bound: OptionTargetsFile = serde_json::from_str(
            r#"{"targets": [
                {"target": 31, "contract": 1, "engine": "a:1"},
                {"target": 32, "contract": 1, "engine": "b:1"}
            ]}"#,
        )
        .unwrap();
        assert!(bound.validate().is_err());
        let empty: OptionTargetsFile =
            serde_json::from_str(r#"{"targets": [{"target": 31, "contract": 1, "engine": ""}]}"#)
                .unwrap();
        assert!(empty.validate().is_err());
        let unknown_group: OptionTargetsFile = serde_json::from_str(
            r#"{"targets": [
                {"target": 31, "contract": 1, "engine": "a:1", "group": "QQQ-261225", "chainRevision": 3}
            ]}"#,
        )
        .unwrap();
        assert!(unknown_group.validate().is_err());
        let stale_group: OptionTargetsFile = serde_json::from_str(
            r#"{"groups": [{"family": "QQQ-261225", "chainRevision": 3}],
                "targets": [
                {"target": 31, "contract": 1, "engine": "a:1", "group": "QQQ-261225", "chainRevision": 2}
            ]}"#,
        )
        .unwrap();
        assert!(stale_group.validate().is_err());
    }
}
