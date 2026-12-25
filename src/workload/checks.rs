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

#[derive(Default)]
pub(super) struct ReportChecks {
    // Sorted by actor then operation, with one counter pair per explicit selection.
    selected: BTreeMap<String, BTreeMap<String, Evaluations>>,
    // Set by --require-checks: the run passes only if every selected check does.
    required: bool,
}

// The highest measured severity wins across selected checks.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
enum Verdict {
    Preview,
    Pass,
    Unmeasured,
    Fail,
}

impl Evaluations {
    fn verdict(&self) -> Verdict {
        if self.mismatched > 0 {
            Verdict::Fail
        } else if self.matched == 0 {
            Verdict::Unmeasured
        } else {
            Verdict::Pass
        }
    }
}

impl ReportChecks {
    pub(super) fn select(
        plan: &Plan,
        selectors: &[String],
        required: bool,
    ) -> Result<Self, String> {
        let invalid = "workload_report_check_selection_invalid";
        if selectors.len() > MAX_PREPARED_PAIRS {
            return Err(invalid.into());
        }
        let mut checks = Self {
            required,
            ..Self::default()
        };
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
            let operations = checks.selected.entry(actor.to_owned()).or_default();
            let Entry::Vacant(entry) = operations.entry(operation.to_owned()) else {
                return Err(invalid.into());
            };
            entry.insert(Evaluations::default());
        }
        Ok(checks)
    }

    pub(super) fn record(&mut self, actor: &str, operation: &str, outcome: &Outcome) {
        if let Some(check) = self
            .selected
            .get_mut(actor)
            .and_then(|ops| ops.get_mut(operation))
        {
            if outcome.passed {
                check.matched += 1;
            } else if outcome.reason == FIELD_MISMATCH {
                check.mismatched += 1;
            }
        }
    }

    /// Whether an executed run meets its required checks. An unmeasured check
    /// meets them only if `excused` accepts its actor and operation. Checks that
    /// are not required never hold a run back.
    pub(super) fn met(&self, excused: impl Fn(&str, &str) -> bool) -> bool {
        !self.required
            || self.selected.iter().all(|(actor, operations)| {
                operations
                    .iter()
                    .all(|(operation, counts)| match counts.verdict() {
                        Verdict::Unmeasured => excused(actor, operation),
                        verdict => verdict == Verdict::Pass,
                    })
            })
    }

    pub(super) fn attach(&self, mut report: Value, executed: bool) -> Value {
        if self.selected.is_empty() {
            return report;
        }
        let mut overall = Verdict::Preview;
        let mut checks = Vec::new();
        for (actor, operations) in &self.selected {
            for (operation, counts) in operations {
                let verdict = if executed {
                    counts.verdict()
                } else {
                    Verdict::Preview
                };
                overall = overall.max(verdict);
                checks.push(json!({
                    "actor":actor, "operation":operation, "verdict":verdict,
                    "matched":counts.matched, "mismatched":counts.mismatched,
                }));
            }
        }
        report["check_verdict"] = json!({"verdict":overall, "checks":checks});
        if self.required {
            report["check_verdict"]["required"] = json!(true);
        }
        report
    }
}
