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

use crate::error::SerializedSpan;
use crate::lint::config::LintConfig;
use crate::lint::diagnostic::{LintDiagnostic, LintResultBuilder, Severity};
use crate::names::NameConflict;
use crate::resolver::line_len_at;

pub(crate) const RULE: &str = "import-name-conflict";

pub(crate) fn check(
    conflicts: &[NameConflict],
    source: &str,
    filename: &str,
    config: &LintConfig,
    builder: &mut LintResultBuilder,
) {
    let severity = config.severity_for(RULE).copied().unwrap_or(Severity::Warn);
    if severity == Severity::Off {
        return;
    }
    for conflict in conflicts.iter().filter(|conflict| conflict.lint) {
        if !builder.push(LintDiagnostic {
            rule: RULE.to_string(),
            severity,
            message: format!("{}.", conflict.message),
            help: Some(conflict.help.to_string()),
            span: Some(SerializedSpan {
                offset: conflict.offset,
                length: line_len_at(source, conflict.offset),
                line: None,
                column: None,
            }),
            file: Some(filename.to_string()),
            fix_removals: None,
            fix_edits: None,
        }) {
            return;
        }
    }
}
