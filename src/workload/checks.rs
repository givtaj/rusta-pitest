use std::collections::{BTreeMap, btree_map::Entry};

use serde::Serialize;
use serde_json::{Value, json};

use super::{MAX_PREPARED_PAIRS, Plan};
use crate::workload_http::{FIELD_MISMATCH, Outcome};

#[derive(Default)]
struct Evaluations {
    matched: u64,
    mismatched: u64,
}

// Sorted by actor then operation, with one counter pair per explicit selection.
#[derive(Default)]
pub(super) struct ReportChecks(BTreeMap<String, BTreeMap<String, Evaluations>>);

// The highest measured severity wins across selected checks.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
enum Verdict {
    Preview,
    Pass,
    Unmeasured,
    Fail,
}

impl ReportChecks {
    pub(super) fn select(plan: &Plan, selectors: &[String]) -> Result<Self, String> {
        let invalid = "workload_report_check_selection_invalid";
        if selectors.len() > MAX_PREPARED_PAIRS {
            return Err(invalid.into());
        }
        let mut checks = Self::default();
        for selector in selectors {
            let (actor, operation) = selector.split_once('/').ok_or(invalid)?;
            let request = plan.requests.get(operation).ok_or(invalid)?;
            let in_group = plan.groups.values().any(|group| {
                group.actors.iter().any(|id| id == actor)
                    && group.operations().any(|id| id == operation)
            });
            if !request.has_field_assertions() || !in_group {
                return Err(invalid.into());
            }
            let operations = checks.0.entry(actor.to_owned()).or_default();
            let Entry::Vacant(entry) = operations.entry(operation.to_owned()) else {
                return Err(invalid.into());
            };
            entry.insert(Evaluations::default());
        }
        Ok(checks)
    }

    pub(super) fn record(&mut self, actor: &str, operation: &str, outcome: &Outcome) {
        if let Some(check) = self.0.get_mut(actor).and_then(|ops| ops.get_mut(operation)) {
            if outcome.passed {
                check.matched += 1;
            } else if outcome.reason == FIELD_MISMATCH {
                check.mismatched += 1;
            }
        }
    }

    pub(super) fn attach(&self, mut report: Value, executed: bool) -> Value {
        if self.0.is_empty() {
            return report;
        }
        let mut overall = Verdict::Preview;
        let mut checks = Vec::new();
        for (actor, operations) in &self.0 {
            for (operation, counts) in operations {
                let verdict = if !executed {
                    Verdict::Preview
                } else if counts.mismatched > 0 {
                    Verdict::Fail
                } else if counts.matched == 0 {
                    Verdict::Unmeasured
                } else {
                    Verdict::Pass
                };
                overall = overall.max(verdict);
                checks.push(json!({
                    "actor":actor, "operation":operation, "verdict":verdict,
                    "matched":counts.matched, "mismatched":counts.mismatched,
                }));
            }
        }
        report["check_verdict"] = json!({"verdict":overall, "checks":checks});
        report
    }
}
