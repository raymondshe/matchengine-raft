//! Route manifest contract parity with `order_system/src` Actix attributes.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

use crate::assertions::{Failure, TestResult};

#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    pub schema_version: u32,
    pub source: ManifestSource,
    pub surfaces: BTreeMap<String, Value>,
    pub order_type_allowlist: OrderTypeAllowlist,
    pub known_gaps: Vec<KnownGap>,
    pub routes: Vec<RouteEntry>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ManifestSource {
    pub expected_public_route_count: usize,
    #[serde(default)]
    pub excluded_internal_prefixes: Vec<String>,
    #[serde(default)]
    pub excluded_internal_paths: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct OrderTypeAllowlist {
    pub native_ticket: Value,
    pub spot_compat: CompatAllowlist,
    pub perp_compat: CompatAllowlist,
    pub options_native: Value,
    pub options_compat: Value,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CompatAllowlist {
    pub advertised: Vec<String>,
    pub accepted: Vec<String>,
    #[serde(default)]
    pub rejected: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct KnownGap {
    pub id: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub pinned_status: Option<u16>,
    #[serde(default)]
    pub pinned_code: Option<i64>,
    #[serde(default)]
    pub pinned_error: Option<PinnedError>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PinnedError {
    pub status: u16,
    pub code: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RouteEntry {
    pub method: String,
    pub path: String,
    pub surface: String,
    #[serde(default)]
    pub case_ids: Vec<String>,
    #[serde(default)]
    pub exclusion: Option<Exclusion>,
    pub status: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub implemented_case_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Exclusion {
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SourceRoute {
    pub method: String,
    pub path: String,
    pub source: String,
}

pub fn default_repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn load_manifest(path: &Path) -> TestResult<Manifest> {
    let text = fs::read_to_string(path)
        .map_err(|error| Failure::new(format!("read manifest {}: {error}", path.display())))?;
    let manifest: Manifest = serde_json::from_str(&text)
        .map_err(|error| Failure::new(format!("parse manifest {}: {error}", path.display())))?;
    if manifest.schema_version != 1 {
        return Err(Failure::new(format!(
            "unsupported routes manifest schema_version {}",
            manifest.schema_version
        )));
    }
    Ok(manifest)
}

pub fn parse_route_attribute(line: &str) -> Option<(String, String)> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix("#[")?;
    let rest = rest.strip_prefix("actix_web::").unwrap_or(rest);
    let (method, after) = rest.split_once("(\"")?;
    let method_upper = method.to_ascii_uppercase();
    if !matches!(
        method_upper.as_str(),
        "GET" | "POST" | "PUT" | "DELETE" | "PATCH" | "HEAD"
    ) {
        return None;
    }
    if !trimmed.ends_with(")]") {
        return None;
    }
    let (path, tail) = after.split_once('"')?;
    if tail != ")]" {
        return None;
    }
    Some((method_upper, path.to_string()))
}

pub fn extract_source_routes(src_dir: &Path) -> TestResult<Vec<SourceRoute>> {
    let entries = fs::read_dir(src_dir)
        .map_err(|error| Failure::new(format!("read source dir {}: {error}", src_dir.display())))?;
    let mut files: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("rs"))
        .collect();
    files.sort();
    let mut routes = Vec::new();
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    for path in files {
        let text = fs::read_to_string(&path)
            .map_err(|error| Failure::new(format!("read {}: {error}", path.display())))?;
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("unknown.rs");
        for (index, line) in text.lines().enumerate() {
            if let Some((method, route_path)) = parse_route_attribute(line) {
                let key = (method.clone(), route_path.clone());
                if !seen.insert(key) {
                    return Err(Failure::new(format!(
                        "duplicate route attribute {method} {route_path} in {file_name}"
                    )));
                }
                routes.push(SourceRoute {
                    method,
                    path: route_path,
                    source: format!("{file_name}:{}", index + 1),
                });
            }
        }
    }
    Ok(routes)
}

pub fn is_public_source_route(route: &SourceRoute, source: &ManifestSource) -> bool {
    if source
        .excluded_internal_paths
        .iter()
        .any(|excluded| excluded == &route.path)
    {
        return false;
    }
    !source
        .excluded_internal_prefixes
        .iter()
        .any(|prefix| route.path.starts_with(prefix))
}

pub fn public_source_routes(manifest: &Manifest, repo_root: &Path) -> TestResult<Vec<SourceRoute>> {
    let src_dir = repo_root.join("order_system").join("src");
    let routes = extract_source_routes(&src_dir)?;
    Ok(routes
        .into_iter()
        .filter(|route| is_public_source_route(route, &manifest.source))
        .collect())
}

pub fn is_valid_case_id(case_id: &str) -> bool {
    let mut parts = case_id.split('-');
    let Some(prefix) = parts.next() else {
        return false;
    };
    let Some(name) = parts.next() else {
        return false;
    };
    let Some(number) = parts.next() else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    prefix == "API"
        && !name.is_empty()
        && name.chars().all(|ch| ch.is_ascii_uppercase())
        && number.len() == 2
        && number.chars().all(|ch| ch.is_ascii_digit())
}

pub fn validate_manifest(manifest: &Manifest, source_routes: &[SourceRoute]) -> Vec<String> {
    let mut errors = Vec::new();
    let mut source_map: BTreeMap<(String, String), &SourceRoute> = BTreeMap::new();
    for route in source_routes {
        let key = (route.method.clone(), route.path.clone());
        if source_map.insert(key.clone(), route).is_some() {
            errors.push(format!("duplicate source route {} {}", key.0, key.1));
        }
    }
    if source_map.len() != manifest.source.expected_public_route_count {
        errors.push(format!(
            "expected {} public source routes, found {}",
            manifest.source.expected_public_route_count,
            source_map.len()
        ));
    }

    let mut manifest_map: BTreeMap<(String, String), &RouteEntry> = BTreeMap::new();
    for entry in &manifest.routes {
        let method = entry.method.to_ascii_uppercase();
        let key = (method.clone(), entry.path.clone());
        if method.is_empty() || entry.path.is_empty() {
            errors.push("route entry is missing method/path".to_string());
            continue;
        }
        if manifest_map.insert(key.clone(), entry).is_some() {
            errors.push(format!("duplicate manifest route {} {}", key.0, key.1));
            continue;
        }
        if !manifest.surfaces.contains_key(&entry.surface) {
            errors.push(format!(
                "{} {}: unknown surface {:?}",
                method, entry.path, entry.surface
            ));
        }
        let mut seen_cases = BTreeSet::new();
        for case_id in &entry.case_ids {
            if !is_valid_case_id(case_id) {
                errors.push(format!(
                    "{} {}: invalid case id {:?}",
                    method, entry.path, case_id
                ));
            }
            if !seen_cases.insert(case_id) {
                errors.push(format!("{} {}: duplicate case_ids", method, entry.path));
            }
        }
        let has_exclusion = entry
            .exclusion
            .as_ref()
            .is_some_and(|exclusion| !exclusion.reason.trim().is_empty());
        if entry.case_ids.is_empty() && !has_exclusion {
            errors.push(format!(
                "{} {}: unowned (no case_ids and no exclusion reason)",
                method, entry.path
            ));
        }
        if !entry.case_ids.is_empty() && has_exclusion {
            errors.push(format!(
                "{} {}: has both case_ids and exclusion",
                method, entry.path
            ));
        }
        if has_exclusion && entry.status != "excluded" {
            errors.push(format!(
                "{} {}: exclusion status must be 'excluded'",
                method, entry.path
            ));
        }
        if !has_exclusion && entry.status != "implemented" && entry.status != "planned" {
            errors.push(format!(
                "{} {}: invalid status {:?}",
                method, entry.path, entry.status
            ));
        }
    }

    for key in source_map.keys() {
        if !manifest_map.contains_key(key) {
            errors.push(format!("unowned public source route {} {}", key.0, key.1));
        }
    }
    for key in manifest_map.keys() {
        if !source_map.contains_key(key) {
            errors.push(format!("stale manifest route {} {}", key.0, key.1));
        }
    }

    if manifest
        .order_type_allowlist
        .spot_compat
        .advertised
        .is_empty()
        || manifest
            .order_type_allowlist
            .spot_compat
            .accepted
            .is_empty()
        || manifest
            .order_type_allowlist
            .perp_compat
            .advertised
            .is_empty()
        || manifest
            .order_type_allowlist
            .perp_compat
            .accepted
            .is_empty()
    {
        errors.push(
            "order_type_allowlist compat advertised/accepted lists must be non-empty".to_string(),
        );
    }
    if !manifest.order_type_allowlist.native_ticket.is_object()
        || !manifest.order_type_allowlist.options_native.is_object()
        || !manifest.order_type_allowlist.options_compat.is_object()
    {
        errors.push("order_type_allowlist native/options sections must be objects".to_string());
    }
    if manifest.known_gaps.is_empty() {
        errors.push("known_gaps must not be empty".to_string());
    }
    errors
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverageSummary {
    pub total: usize,
    pub implemented: usize,
    pub planned: usize,
    pub excluded: usize,
    pub unowned: usize,
}

pub fn coverage_summary(manifest: &Manifest) -> CoverageSummary {
    let mut summary = CoverageSummary {
        total: 0,
        implemented: 0,
        planned: 0,
        excluded: 0,
        unowned: 0,
    };
    for entry in &manifest.routes {
        summary.total += 1;
        match entry.status.as_str() {
            "implemented" => summary.implemented += 1,
            "planned" => summary.planned += 1,
            "excluded" => summary.excluded += 1,
            _ => {}
        }
        let has_exclusion = entry
            .exclusion
            .as_ref()
            .is_some_and(|exclusion| !exclusion.reason.trim().is_empty());
        if entry.case_ids.is_empty() && !has_exclusion {
            summary.unowned += 1;
        }
    }
    summary
}

pub fn check_repo_contract(repo_root: &Path) -> TestResult<(Vec<String>, Manifest)> {
    let manifest_path = repo_root
        .join("tests")
        .join("api")
        .join("manifests")
        .join("routes.json");
    let manifest = load_manifest(&manifest_path)?;
    let routes = public_source_routes(&manifest, repo_root)?;
    let errors = validate_manifest(&manifest, &routes);
    Ok((errors, manifest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "matchengine-api-routes-{label}-{}-{stamp}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn route_attribute_parser_handles_plain_and_qualified_forms() {
        assert_eq!(
            parse_route_attribute("#[get(\"/api/v1/assets\")]"),
            Some(("GET".to_string(), "/api/v1/assets".to_string()))
        );
        assert_eq!(
            parse_route_attribute("  #[actix_web::delete(\"/options/v1/orders\")]  "),
            Some(("DELETE".to_string(), "/options/v1/orders".to_string()))
        );
        assert_eq!(
            parse_route_attribute("#[post(\"/eapi/v1/batchOrders\")]"),
            Some(("POST".to_string(), "/eapi/v1/batchOrders".to_string()))
        );
        assert_eq!(parse_route_attribute("#[routes]"), None);
        assert_eq!(parse_route_attribute("let x = 1;"), None);
        assert_eq!(parse_route_attribute("#[get(\"/x\")] trailing"), None);
        assert_eq!(parse_route_attribute("#[async_trait(\"/x\")]"), None);
    }

    #[test]
    fn source_extraction_detects_routes_and_duplicates() {
        let dir = temp_dir("extract");
        fs::write(
            dir.join("a.rs"),
            "#[get(\"/api/v1/a\")]\npub async fn a() {}\n#[actix_web::delete(\"/api/v1/a\")]\npub async fn d() {}\n",
        )
        .unwrap();
        fs::write(dir.join("ignore.txt"), "#[get(\"/ignored\")]\n").unwrap();
        let routes = extract_source_routes(&dir).unwrap();
        assert_eq!(routes.len(), 2);
        assert_eq!(routes[0].source, "a.rs:1");
        assert_eq!(routes[1].method, "DELETE");
        let source = ManifestSource {
            expected_public_route_count: 0,
            excluded_internal_prefixes: vec!["/internal".into()],
            excluded_internal_paths: vec!["/".into()],
        };
        assert!(is_public_source_route(&routes[0], &source));
        let excluded = SourceRoute {
            method: "GET".into(),
            path: "/internal/x".into(),
            source: "x:1".into(),
        };
        assert!(!is_public_source_route(&excluded, &source));
        let root = SourceRoute {
            method: "GET".into(),
            path: "/".into(),
            source: "x:1".into(),
        };
        assert!(!is_public_source_route(&root, &source));
        fs::write(dir.join("b.rs"), "#[get(\"/api/v1/a\")]\n").unwrap();
        assert!(extract_source_routes(&dir).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn case_id_validation() {
        assert!(is_valid_case_id("API-CON-01"));
        assert!(is_valid_case_id("API-SMOKE-01"));
        assert!(is_valid_case_id("API-X-04"));
        assert!(!is_valid_case_id("API-con-01"));
        assert!(!is_valid_case_id("API-CON-1"));
        assert!(!is_valid_case_id("API-CON-001"));
        assert!(!is_valid_case_id("CON-01"));
        assert!(!is_valid_case_id("API--01"));
        assert!(!is_valid_case_id("API-CON-01-extra"));
    }

    #[test]
    fn checked_in_manifest_matches_source_and_has_no_unowned_routes() {
        let root = default_repo_root();
        let (errors, manifest) = check_repo_contract(&root).unwrap();
        assert!(errors.is_empty(), "manifest errors: {errors:#?}");
        let summary = coverage_summary(&manifest);
        assert_eq!(summary.total, 142);
        assert_eq!(summary.unowned, 0);
        assert_eq!(
            summary.total,
            summary.implemented + summary.planned + summary.excluded
        );
        assert_eq!(summary.implemented, 125);
        assert_eq!(summary.planned, 11);
        assert_eq!(summary.excluded, 6);
        assert!(
            manifest
                .known_gaps
                .iter()
                .any(|gap| gap.id == "extractor-errors-plain-text")
        );
        assert!(!load_manifest(&root.join("no-such-manifest.json")).is_ok());
    }

    #[test]
    fn validation_reports_missing_stale_unowned_and_invalid_entries() {
        let root = default_repo_root();
        let (_, manifest) = check_repo_contract(&root).unwrap();
        let routes = public_source_routes(&manifest, &root).unwrap();
        assert!(validate_manifest(&manifest, &routes).is_empty());

        let mut mutated = manifest.clone();
        mutated.routes.remove(0);
        let errors = validate_manifest(&mutated, &routes);
        assert!(
            errors
                .iter()
                .any(|line| line.contains("unowned public source route"))
        );

        let mut stale = manifest.clone();
        stale.routes.push(RouteEntry {
            method: "GET".into(),
            path: "/api/v9/stale".into(),
            surface: "native".into(),
            case_ids: vec!["API-CON-01".into()],
            exclusion: None,
            status: "planned".into(),
            source: String::new(),
            implemented_case_ids: None,
        });
        assert!(
            validate_manifest(&stale, &routes)
                .iter()
                .any(|line| line.contains("stale manifest route"))
        );

        let mut invalid = manifest.clone();
        invalid.routes[0].case_ids.clear();
        invalid.routes[0].status = "planned".into();
        let errors = validate_manifest(&invalid, &routes);
        assert!(
            errors
                .iter()
                .any(|line| line.contains("unowned (no case_ids"))
        );

        let mut bad_surface = manifest.clone();
        bad_surface.routes[0].surface = "nope".into();
        assert!(
            validate_manifest(&bad_surface, &routes)
                .iter()
                .any(|line| line.contains("unknown surface"))
        );

        let mut bad_both = manifest.clone();
        bad_both.routes[0].exclusion = Some(Exclusion { reason: "x".into() });
        assert!(
            validate_manifest(&bad_both, &routes)
                .iter()
                .any(|line| line.contains("both case_ids and exclusion"))
        );

        let mut bad_exclusion_status = manifest.clone();
        bad_exclusion_status.routes[0].case_ids.clear();
        bad_exclusion_status.routes[0].exclusion = Some(Exclusion { reason: "x".into() });
        bad_exclusion_status.routes[0].status = "planned".into();
        assert!(
            validate_manifest(&bad_exclusion_status, &routes)
                .iter()
                .any(|line| line.contains("exclusion status must be 'excluded'"))
        );

        let mut bad_status = manifest.clone();
        bad_status.routes[0].status = "weird".into();
        assert!(
            validate_manifest(&bad_status, &routes)
                .iter()
                .any(|line| line.contains("invalid status"))
        );

        let mut missing_count = manifest.clone();
        missing_count.source.expected_public_route_count = 1;
        assert!(
            validate_manifest(&missing_count, &routes)
                .iter()
                .any(|line| line.contains("expected 1 public source routes"))
        );

        let mut bad_allowlist = manifest.clone();
        bad_allowlist
            .order_type_allowlist
            .spot_compat
            .accepted
            .clear();
        bad_allowlist.order_type_allowlist.native_ticket = Value::Null;
        bad_allowlist.known_gaps.clear();
        let errors = validate_manifest(&bad_allowlist, &routes);
        assert!(
            errors
                .iter()
                .any(|line| line.contains("advertised/accepted"))
        );
        assert!(errors.iter().any(|line| line.contains("must be objects")));
        assert!(errors.iter().any(|line| line.contains("known_gaps")));
    }

    #[test]
    fn duplicate_routes_and_bad_manifest_files_error() {
        let dir = temp_dir("manifest");
        let path = dir.join("routes.json");
        fs::write(&path, "{\"schema_version\":2}").unwrap();
        assert!(load_manifest(&path).is_err());
        fs::write(&path, "not json").unwrap();
        assert!(load_manifest(&path).is_err());

        let root = default_repo_root();
        let (_, manifest) = check_repo_contract(&root).unwrap();
        let routes = public_source_routes(&manifest, &root).unwrap();
        let mut duplicate_source = routes.clone();
        duplicate_source.push(routes[0].clone());
        let errors = validate_manifest(&manifest, &duplicate_source);
        assert!(
            errors
                .iter()
                .any(|line| line.contains("duplicate source route"))
        );

        let mut duplicate_manifest = manifest.clone();
        duplicate_manifest.routes.push(manifest.routes[0].clone());
        let errors = validate_manifest(&duplicate_manifest, &routes);
        assert!(
            errors
                .iter()
                .any(|line| line.contains("duplicate manifest route"))
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
