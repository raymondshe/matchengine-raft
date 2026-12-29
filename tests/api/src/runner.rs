//! CLI runner, case execution loop and JSON/JUnit report writers.

use std::fs;
use std::path::Path;
use std::time::Instant;

use serde_json::{Value, json};

use crate::assertions::{Failure, TestResult};
use crate::client::HistoryEntry;
use crate::registry::{CaseSpec, all_cases, select_cases};
use crate::routes::{check_repo_contract, coverage_summary};
use crate::stack::{Settings, TestContext, bootstrap_context, resolve_settings};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cli {
    pub case_ids: Vec<String>,
    pub suites: Vec<String>,
    pub list: bool,
    pub check_contract: bool,
    pub json_report: Option<String>,
    pub junit_report: Option<String>,
}

pub fn parse_cli(args: &[String]) -> Result<Cli, String> {
    let mut cli = Cli::default();
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].as_str();
        match arg {
            "--case" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "--case requires a value".to_string())?;
                cli.case_ids.push(value.clone());
            }
            "--suite" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "--suite requires a value".to_string())?;
                cli.suites.push(value.clone());
            }
            "--list" => cli.list = true,
            "--check-contract" => cli.check_contract = true,
            "--json-report" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "--json-report requires a value".to_string())?;
                cli.json_report = Some(value.clone());
            }
            "--junit-report" => {
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "--junit-report requires a value".to_string())?;
                cli.junit_report = Some(value.clone());
            }
            "--help" | "-h" => {
                return Err(
                    "usage: api-tests [--case ID]... [--suite SUITE]... [--list] [--check-contract] [--json-report PATH] [--junit-report PATH]"
                        .to_string(),
                );
            }
            other => return Err(format!("unknown argument {other:?}")),
        }
        index += 1;
    }
    Ok(cli)
}

pub fn format_request_history(history: &[HistoryEntry], limit: usize) -> String {
    let start = history.len().saturating_sub(limit);
    history[start..]
        .iter()
        .map(|entry| {
            let status = entry
                .status
                .map(|value| value.to_string())
                .unwrap_or_else(|| "-".to_string());
            let suffix = entry
                .error
                .as_ref()
                .map(|error| format!(" error={error}"))
                .unwrap_or_default();
            format!("  {} {} -> {}{}", entry.method, entry.path, status, suffix)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn write_json_report(path: &Path, report: &Value) -> TestResult<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|error| {
            Failure::new(format!("create report dir {}: {error}", parent.display()))
        })?;
    }
    let text = serde_json::to_string_pretty(report)
        .map_err(|error| Failure::new(format!("serialize JSON report: {error}")))?;
    fs::write(path, format!("{text}\n"))
        .map_err(|error| Failure::new(format!("write JSON report {}: {error}", path.display())))
}

pub fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

pub fn build_junit_xml(report: &Value) -> String {
    let summary = &report["summary"];
    let total = summary["total"].as_u64().unwrap_or(0);
    let failed = summary["failed"].as_u64().unwrap_or(0);
    let duration = summary["duration_ms"].as_u64().unwrap_or(0) as f64 / 1000.0;
    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str(&format!(
        "<testsuite name=\"public-rest-functional\" tests=\"{total}\" failures=\"{failed}\" errors=\"0\" time=\"{duration:.3}\">\n"
    ));
    out.push_str("  <properties>\n");
    for key in ["run_id", "base_url", "profile"] {
        let value = report.get(key).map(|value| match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        });
        out.push_str(&format!(
            "    <property name=\"{}\" value=\"{}\"/>\n",
            xml_escape(key),
            xml_escape(&value.unwrap_or_default())
        ));
    }
    out.push_str("  </properties>\n");
    if let Some(cases) = report.get("cases").and_then(Value::as_array) {
        for item in cases {
            let id = item["id"].as_str().unwrap_or("");
            let suite = item["suite"].as_str().unwrap_or("");
            let case_duration = item["duration_ms"].as_u64().unwrap_or(0) as f64 / 1000.0;
            let status = item["status"].as_str().unwrap_or("");
            out.push_str(&format!(
                "  <testcase name=\"{}\" classname=\"public_rest.{}\" time=\"{case_duration:.3}\">",
                xml_escape(id),
                xml_escape(suite)
            ));
            if status != "passed" {
                let message = item["error"].as_str().unwrap_or("case failed");
                let details = item["details"].as_str().unwrap_or("");
                out.push_str(&format!(
                    "<failure message=\"{}\" type=\"AssertionFailure\">{}</failure>",
                    xml_escape(message),
                    xml_escape(details)
                ));
            }
            out.push_str("</testcase>\n");
        }
    }
    out.push_str("</testsuite>\n");
    out
}

pub fn write_junit_report(path: &Path, report: &Value) -> TestResult<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|error| {
            Failure::new(format!("create report dir {}: {error}", parent.display()))
        })?;
    }
    fs::write(path, build_junit_xml(report))
        .map_err(|error| Failure::new(format!("write JUnit report {}: {error}", path.display())))
}

pub fn run_selected(settings: Settings, cases: &[CaseSpec]) -> TestResult<Value> {
    let (contract_errors, _) = check_repo_contract(&settings.repo_root)?;
    if !contract_errors.is_empty() {
        return Err(Failure::new(format!(
            "contract check failed:\n  {}",
            contract_errors.join("\n  ")
        )));
    }
    let mut ctx = bootstrap_context(settings)?;
    match ctx.settings.fixed_user {
        Some(user) => println!(
            "api tests: base={} profile={} run_id={} fixed_user={} seeded={}",
            ctx.settings.base_url, ctx.profile.name, ctx.settings.run_id, user, ctx.seeded
        ),
        None => println!(
            "api tests: base={} profile={} run_id={} user_base={} seeded={}",
            ctx.settings.base_url,
            ctx.profile.name,
            ctx.settings.run_id,
            ctx.settings.user_base,
            ctx.seeded
        ),
    }
    for note in &ctx.notes {
        println!("note: {note}");
    }
    let mut results = Vec::new();
    let suite_started = Instant::now();
    for case in cases {
        ctx.client.clear_history();
        let started = Instant::now();
        println!("==> {} {} ({})", case.case_id, case.name, case.suite);
        let result = (case.func)(&mut ctx);
        let duration_ms = started.elapsed().as_millis() as u64;
        match result {
            Ok(()) => {
                println!("PASS {} ({duration_ms} ms)", case.case_id);
                results.push(case_report(case, "passed", duration_ms, None, None, &ctx));
            }
            Err(error) => {
                eprintln!("FAIL {}: {error}", case.case_id);
                let history = format_request_history(ctx.client.history(), 8);
                if !history.is_empty() {
                    eprintln!("last requests:\n{history}");
                }
                results.push(case_report(
                    case,
                    "failed",
                    duration_ms,
                    Some(error.to_string()),
                    Some(error.to_string()),
                    &ctx,
                ));
            }
        }
    }
    let total_duration_ms = suite_started.elapsed().as_millis() as u64;
    let total = results.len();
    let passed = results
        .iter()
        .filter(|item| item["status"] == "passed")
        .count();
    let failed = total - passed;
    println!("summary: {passed} passed, {failed} failed, {total} total ({total_duration_ms} ms)");
    Ok(json!({
        "schema_version": 1,
        "base_url": ctx.settings.base_url,
        "profile": ctx.profile.name,
        "run_id": ctx.settings.run_id,
        "user_base": ctx.settings.user_base,
        "fixed_user": ctx.settings.fixed_user,
        "seeded": ctx.seeded,
        "seed_result": ctx.seed_result,
        "summary": {
            "total": total,
            "passed": passed,
            "failed": failed,
            "duration_ms": total_duration_ms,
        },
        "cases": results,
    }))
}

fn case_report(
    case: &CaseSpec,
    status: &str,
    duration_ms: u64,
    error: Option<String>,
    details: Option<String>,
    ctx: &TestContext,
) -> Value {
    let history = ctx.client.history();
    let start = history.len().saturating_sub(12);
    let last_requests: Vec<Value> = history[start..].iter().map(HistoryEntry::to_json).collect();
    json!({
        "id": case.case_id,
        "name": case.name,
        "suite": case.suite,
        "directory": case.directory.to_string_lossy(),
        "status": status,
        "duration_ms": duration_ms,
        "error": error,
        "details": details,
        "last_requests": last_requests,
    })
}

pub fn main_with_args(args: &[String]) -> i32 {
    let cli = match parse_cli(args) {
        Ok(cli) => cli,
        Err(message) => {
            eprintln!("{message}");
            return 2;
        }
    };
    let settings = match resolve_settings() {
        Ok(settings) => settings,
        Err(error) => {
            eprintln!("settings error: {error}");
            return 2;
        }
    };
    let cases = all_cases();
    if cli.list {
        for case in &cases {
            println!("{}\t{}\t{}", case.case_id, case.suite, case.name);
        }
        return 0;
    }
    if cli.check_contract {
        match check_repo_contract(&settings.repo_root) {
            Ok((errors, manifest)) => {
                if errors.is_empty() {
                    let summary = coverage_summary(&manifest);
                    println!(
                        "contract check OK: {} routes, {} implemented, {} planned, {} excluded, {} unowned",
                        summary.total,
                        summary.implemented,
                        summary.planned,
                        summary.excluded,
                        summary.unowned
                    );
                    return 0;
                }
                eprintln!("contract check failed:");
                for error in errors {
                    eprintln!("  {error}");
                }
                return 1;
            }
            Err(error) => {
                eprintln!("contract check failed: {error}");
                return 1;
            }
        }
    }
    let selected = match select_cases(&cases, &cli.suites, &cli.case_ids) {
        Ok(selected) => selected,
        Err(error) => {
            eprintln!("case selection failed: {error}");
            return 2;
        }
    };
    if selected.is_empty() {
        eprintln!("no cases selected");
        return 2;
    }
    let report = match run_selected(settings, &selected) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("fixture setup failed: {error}");
            return 1;
        }
    };
    if let Some(path) = &cli.json_report
        && let Err(error) = write_json_report(Path::new(path), &report)
    {
        eprintln!("json report failed: {error}");
        return 1;
    }
    if let Some(path) = &cli.junit_report
        && let Err(error) = write_junit_report(Path::new(path), &report)
    {
        eprintln!("junit report failed: {error}");
        return 1;
    }
    if report["summary"]["failed"].as_u64().unwrap_or(1) == 0 {
        0
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    fn temp_file(label: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("api-runner-{label}-{}-{stamp}", std::process::id()))
    }

    #[test]
    fn cli_parser_supports_filters_and_reports() {
        let cli = parse_cli(&[
            "--case".into(),
            "API-CON-01".into(),
            "--case".into(),
            "API-CON-02".into(),
            "--suite".into(),
            "foundation".into(),
            "--list".into(),
            "--check-contract".into(),
            "--json-report".into(),
            "out.json".into(),
            "--junit-report".into(),
            "out.xml".into(),
        ])
        .unwrap();
        assert_eq!(cli.case_ids, vec!["API-CON-01", "API-CON-02"]);
        assert_eq!(cli.suites, vec!["foundation"]);
        assert!(cli.list && cli.check_contract);
        assert_eq!(cli.json_report.as_deref(), Some("out.json"));
        assert_eq!(cli.junit_report.as_deref(), Some("out.xml"));
        assert!(parse_cli(&["--case".into()]).is_err());
        assert!(parse_cli(&["--suite".into()]).is_err());
        assert!(parse_cli(&["--json-report".into()]).is_err());
        assert!(parse_cli(&["--junit-report".into()]).is_err());
        assert!(parse_cli(&["--nope".into()]).is_err());
        assert!(parse_cli(&["--help".into()]).is_err());
        assert_eq!(parse_cli(&[]).unwrap(), Cli::default());
    }

    #[test]
    fn history_formatter_prints_tail_and_errors() {
        let entries = vec![
            HistoryEntry {
                method: "GET".into(),
                path: "/a".into(),
                headers: BTreeMap::new(),
                status: Some(200),
                elapsed_ms: Some(1),
                content_type: None,
                body: None,
                error: None,
            },
            HistoryEntry {
                method: "POST".into(),
                path: "/b".into(),
                headers: BTreeMap::new(),
                status: None,
                elapsed_ms: Some(2),
                content_type: None,
                body: None,
                error: Some("refused".into()),
            },
        ];
        let tail = format_request_history(&entries, 1);
        assert!(!tail.contains("/a"));
        assert!(tail.contains("POST /b -> - error=refused"));
        assert_eq!(format_request_history(&[], 8), "");
    }

    #[test]
    fn xml_escape_and_junit_report_include_failure() {
        assert_eq!(xml_escape("a&b<c>\"'"), "a&amp;b&lt;c&gt;&quot;&apos;");
        let report = json!({
            "run_id": "r1",
            "base_url": "http://127.0.0.1:1",
            "profile": "p",
            "summary": {"total": 2, "passed": 1, "failed": 1, "duration_ms": 1500},
            "cases": [
                {"id": "API-CON-01", "suite": "foundation", "status": "passed", "duration_ms": 500},
                {"id": "API-CON-02", "suite": "foundation", "status": "failed", "duration_ms": 1000, "error": "bad <x>", "details": "stack & trace"}
            ]
        });
        let xml = build_junit_xml(&report);
        assert!(xml.contains("tests=\"2\" failures=\"1\""));
        assert!(xml.contains("name=\"API-CON-01\""));
        assert!(xml.contains("bad &lt;x&gt;"));
        assert!(xml.contains("stack &amp; trace"));
        let path = temp_file("junit.xml");
        write_junit_report(&path, &report).unwrap();
        assert!(fs::read_to_string(&path).unwrap().contains("testsuite"));
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn json_report_writer_creates_parent_directories() {
        let dir = temp_file("report-dir");
        let path = dir.join("nested").join("report.json");
        write_json_report(&path, &json!({"ok": true})).unwrap();
        let parsed: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(parsed["ok"], true);
        fs::remove_dir_all(&dir).unwrap();
    }
}
