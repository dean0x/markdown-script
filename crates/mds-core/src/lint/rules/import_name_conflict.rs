//! Rule: `import-name-conflict`
//!
//! **Severity**: Warn (default) | **Tier**: C (report-only)
//!
//! Flags an import, a re-export or a definition that replaces a name from an earlier import
//! or re-export. The last one wins, so the module can use text from another file than its
//! author expects. An alias (`@import "./a.mds" as a`) keeps both names.
//!
//! The rule needs the exports of the imported files, so the check gate finds the pairs
//! (`crate::names`). `duplicate-export` reports two `@export name from` of one name.

use crate::lint::config::LintConfig;
use crate::lint::diagnostic::{LintDiagnostic, Severity};

pub(crate) const RULE: &str = "import-name-conflict";

/// Give the findings of the check gate the file name and the severity from `config`.
pub(crate) fn check(
    mut conflicts: Vec<LintDiagnostic>,
    filename: &str,
    config: &LintConfig,
) -> Vec<LintDiagnostic> {
    let severity = config.severity_for(RULE).copied().unwrap_or(Severity::Warn);
    if severity == Severity::Off {
        conflicts.clear();
    }
    for conflict in &mut conflicts {
        conflict.severity = severity;
        conflict.file = Some(filename.to_string());
    }
    conflicts
}
