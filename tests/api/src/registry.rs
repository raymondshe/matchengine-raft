//! Case registry supplied by `build.rs` from `cases/*/*/case.rs`.

use std::path::PathBuf;

use crate::assertions::TestResult;
use crate::stack::TestContext;

pub type CaseFunction = fn(&mut TestContext) -> TestResult<()>;

#[derive(Debug, Clone)]
pub struct CaseSpec {
    pub case_id: String,
    pub name: String,
    pub suite: String,
    pub description: String,
    pub func: CaseFunction,
    pub directory: PathBuf,
}

pub fn all_cases() -> Vec<CaseSpec> {
    crate::cases_generated::registered()
}

pub fn select_cases(
    cases: &[CaseSpec],
    suites: &[String],
    case_ids: &[String],
) -> Result<Vec<CaseSpec>, String> {
    let mut selected: Vec<CaseSpec> = cases.to_vec();
    if !suites.is_empty() {
        let wanted: std::collections::BTreeSet<String> = suites
            .iter()
            .map(|value| value.to_ascii_lowercase())
            .collect();
        selected.retain(|case| wanted.contains(&case.suite.to_ascii_lowercase()));
    }
    if !case_ids.is_empty() {
        let wanted: std::collections::BTreeSet<String> = case_ids.iter().cloned().collect();
        let known: std::collections::BTreeSet<String> =
            cases.iter().map(|case| case.case_id.clone()).collect();
        let missing: Vec<String> = wanted.difference(&known).cloned().collect();
        if !missing.is_empty() {
            return Err(format!("unknown case ids: {}", missing.join(", ")));
        }
        selected.retain(|case| wanted.contains(&case.case_id));
    }
    Ok(selected)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(case_id: &str, suite: &str) -> CaseSpec {
        CaseSpec {
            case_id: case_id.to_string(),
            name: case_id.to_string(),
            suite: suite.to_string(),
            description: String::new(),
            func: |_| Ok(()),
            directory: PathBuf::from(case_id),
        }
    }

    #[test]
    fn filters_by_suite_and_case_and_rejects_unknown() {
        let cases = vec![spec("API-CON-01", "foundation"), spec("API-SPT-01", "spot")];
        let by_suite = select_cases(&cases, &["foundation".to_string()], &[]).unwrap();
        assert_eq!(by_suite.len(), 1);
        assert_eq!(by_suite[0].case_id, "API-CON-01");
        let by_id = select_cases(&cases, &[], &["API-SPT-01".to_string()]).unwrap();
        assert_eq!(by_id.len(), 1);
        assert!(select_cases(&cases, &[], &["API-NO-99".to_string()]).is_err());
        let all = select_cases(&cases, &[], &[]).unwrap();
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn select_cases_does_not_report_known_but_suite_filtered_as_missing() {
        let cases = vec![spec("API-CON-01", "foundation"), spec("API-SPT-01", "spot")];
        // The id is known, so selection should succeed with an empty set rather than error.
        let selected = select_cases(
            &cases,
            &["foundation".to_string()],
            &["API-SPT-01".to_string()],
        )
        .unwrap();
        assert!(selected.is_empty());
    }
}
