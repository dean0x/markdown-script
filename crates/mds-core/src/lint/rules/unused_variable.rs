//! Rule: `unused-variable`
//!
//! **Severity**: Warn (default) | **Tier**: C (never auto-fixed)
//!
//! A frontmatter variable key or a data entry that is never referenced in the
//! template body contributes nothing to the compiled output. It may be a
//! leftover from template refactoring or an accidental typo.
//!
//! ## What counts as a "use"
//!
//! A frontmatter key or data entry is "used" when it appears as any of:
//! - `Expr::Var(key)` — `{key}` interpolation
//! - `Expr::MemberAccess { object: key, .. }` — `{key.field}`
//! - `Arg::Var(key)` — `func(key)` argument
//! - `Arg::MemberAccess { object: key, .. }` — `func(key.field)` argument
//! - a reference in a data declaration — `{{key}}` in a URL, header or body
//!
//! This covers ALL recursive bodies including `@if` conditions, `@for` iterables,
//! and nested `@define`/`@message` bodies.
//!
//! ## Reserved skip-set
//!
//! The following keys are NEVER flagged: `imports`, `type`, `extends`, `prompt`,
//! `data`. These are either structural keys consumed by the resolver/compiler or
//! automatically injected by merge imports. The entries of the `data` mapping
//! are checked one by one, with "data entry" text.
//!
//! ## Agent, command and skill files
//!
//! In the frontmatter of a coding-agent file, a documented field with its documented
//! type is not flagged: the agent tool reads it. All other keys are checked as usual.
//! `lint/agent_fields.rs` has the fields and tells which frontmatter is that of such
//! a file.
//!
//! ## Tier C: report-only
//!
//! Frontmatter keys may affect YAML output (when compiled with `---` pass-through)
//! and removing them could change non-body behaviour. Tier C means the user must
//! remove the variable manually — no auto-fix is generated.
//!
//! ## Suppression on partials/@extends
//!
//! Unused-* rules are suppressed when `ctx.is_partial_or_extends` is true:
//! a partial library file's variables may be consumed by its importers; an
//! `@extends` child template's variables may satisfy its parent's expectations.

use crate::ast::Module;
use crate::error::SerializedSpan;
use crate::lint::config::LintConfig;
use crate::lint::diagnostic::{LintDiagnostic, LintResultBuilder, Severity};
use crate::lint::facts::{AnalysisContext, FmVarKind};

pub(crate) const RULE: &str = "unused-variable";

/// Check the module for unused frontmatter variables.
pub(crate) fn check(
    _module: &Module,
    ctx: &AnalysisContext,
    filename: &str,
    config: &LintConfig,
    builder: &mut LintResultBuilder,
) {
    let severity = resolve_severity(config);
    if severity == Severity::Off {
        return;
    }

    // Suppressed on partials / @extends children.
    if ctx.is_partial_or_extends {
        return;
    }

    for fv in &ctx.frontmatter_vars {
        // A key is "used" if it appears in any body expression as a variable or member
        // object, or if an agent tool reads it.
        let is_used = fv.agent_field || ctx.used_vars.contains(&fv.name);
        let (message, help) = match fv.kind {
            FmVarKind::Key => (
                format!(
                    "Variable '{}' is defined in frontmatter but never referenced in the body.",
                    fv.name
                ),
                "Remove the frontmatter key or reference it in the template body.",
            ),
            FmVarKind::DataEntry => (
                format!(
                    "Data entry '{}' is declared in frontmatter but never referenced in the body.",
                    fv.name
                ),
                "Remove the data entry or reference it in the template body.",
            ),
        };

        if !is_used
            && !builder.push(LintDiagnostic {
                rule: RULE.to_string(),
                severity,
                message,
                help: Some(help.to_string()),
                span: fv.approx_offset.map(|off| SerializedSpan {
                    offset: off,
                    length: fv.name.len(),
                    line: None,
                    column: None,
                }),
                file: Some(filename.to_string()),
                fix_removals: None,
                fix_edits: None,
            })
        {
            return;
        }
    }
}

fn resolve_severity(config: &LintConfig) -> Severity {
    config.severity_for(RULE).copied().unwrap_or(Severity::Warn)
}

// ── Unit tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::tokenize;
    use crate::lint::facts::collect_facts;
    use crate::parser::parse_with_ctx;

    fn lint_src(src: &str) -> Vec<LintDiagnostic> {
        let tokens = tokenize(src, "test.mds").unwrap();
        let module = parse_with_ctx(&tokens, "test.mds", src).unwrap();
        let ctx = collect_facts(&module, false, src).unwrap();
        let mut builder = LintResultBuilder::new();
        check(
            &module,
            &ctx,
            "test.mds",
            &LintConfig::default(),
            &mut builder,
        );
        builder.build(false).diagnostics
    }

    fn lint_src_partial(src: &str) -> Vec<LintDiagnostic> {
        let tokens = tokenize(src, "_partial.mds").unwrap();
        let module = parse_with_ctx(&tokens, "_partial.mds", src).unwrap();
        let ctx = collect_facts(&module, true, src).unwrap(); // is_partial=true
        let mut builder = LintResultBuilder::new();
        check(
            &module,
            &ctx,
            "_partial.mds",
            &LintConfig::default(),
            &mut builder,
        );
        builder.build(false).diagnostics
    }

    /// L-U-UV1: Unused FM key fires.
    #[test]
    fn unused_fm_key_fires() {
        let src = "---\nname: World\n---\nHello!\n";
        let diags = lint_src(src);
        assert!(
            diags.iter().any(|d| d.rule == RULE),
            "should fire for unused FM key 'name'; got: {:?}",
            diags
        );
    }

    /// L-U-UV2: Used FM key does not fire.
    #[test]
    fn used_fm_key_does_not_fire() {
        let src = "---\nname: World\n---\nHello {{name}}!\n";
        let diags = lint_src(src);
        assert!(
            !diags.iter().any(|d| d.rule == RULE),
            "should not fire when 'name' is used; got: {:?}",
            diags
        );
    }

    /// Reserved keys (imports, type, extends, prompt) are never flagged.
    #[test]
    fn reserved_keys_not_flagged() {
        // `type` and `imports` are reserved and excluded from frontmatter_vars.
        let src = "---\ntype: mds\nimports: []\nprompt: hi\n---\nHello!\n";
        let diags = lint_src(src);
        assert!(
            !diags.iter().any(|d| d.rule == RULE),
            "reserved keys must not be flagged; got: {:?}",
            diags
        );
    }

    /// The names that the rule reports for a file with this frontmatter.
    fn reported(frontmatter: &str) -> Vec<String> {
        lint_src(&format!("---\n{frontmatter}---\nHello!\n"))
            .iter()
            .filter(|d| d.rule == RULE)
            .map(|d| d.message.split('\'').nth(1).unwrap().to_owned())
            .collect()
    }

    /// The documented fields of agent, command and skill files are not flagged.
    #[test]
    fn agent_file_fields_not_flagged() {
        for (label, frontmatter) in [
            (
                "agent",
                "name: helper\ndescription: Reviews changes.\ntools: Read, Grep\nmodel: sonnet\n",
            ),
            (
                "agent with all fields",
                "name: helper\ndescription: Reviews changes.\ntools: [Read, Grep]\n\
                 disallowedTools: Write\nmodel: inherit\npermissionMode: plan\nmaxTurns: 5\n\
                 autoCompactWindow: 100000\nskills:\n  - notes\nmcpServers:\n  - docs\n\
                 hooks:\n  Stop: []\nmemory: project\nbackground: true\nomitClaudeMd: false\n\
                 effort: low\nisolation: worktree\ncolor: blue\ninitialPrompt: Start.\n\
                 experimental:\n  cacheTtl: 1h\n",
            ),
            (
                "command",
                "description: Makes a note.\nallowed-tools: Bash(git status:*), Read\n\
                 argument-hint: [topic]\nmodel: haiku\n",
            ),
            (
                "command with no description",
                "allowed-tools: Read\nmodel: haiku\n",
            ),
            ("command with a model only", "model: haiku\n"),
            (
                "command with a model and the MDS marker",
                "type: mds\nmodel: haiku\n",
            ),
            (
                "command with a description only",
                "description: Makes a note.\n",
            ),
            (
                "skill with no description",
                "name: notes\nwhen_to_use: For notes.\ncontext: fork\nagent: helper\n",
            ),
            (
                "skill",
                "name: notes\ndescription: Use for notes.\nwhen_to_use: For notes.\n\
                 arguments: [topic]\ndisable-model-invocation: true\nuser-invocable: no\n\
                 disallowed-tools: Write\ncontext: fork\nagent: helper\npaths: src/**\n\
                 shell: bash\nlicense: MIT\ncompatibility: Needs git\nmetadata:\n  owner: docs\n",
            ),
        ] {
            assert_eq!(reported(frontmatter), Vec::<String>::new(), "{label}");
        }
    }

    /// A key that is not a documented field is still flagged in an agent file.
    #[test]
    fn unknown_key_in_agent_file_flagged() {
        let agent = "name: helper\ndescription: Reviews changes.\n";
        for key in ["import", "extend", "tool", "allowed_tools", "greeting"] {
            assert_eq!(reported(&format!("{agent}{key}: Read\n")), [key]);
        }
    }

    /// A documented field with a wrong type is still flagged in an agent file.
    #[test]
    fn agent_field_with_wrong_type_flagged() {
        let agent = "description: Reviews changes.\n";
        for (key, value) in [
            ("name", "5"),
            ("model", "[sonnet]"),
            ("tools", "true"),
            ("tools", "[{name: Read}]"),
            ("maxTurns", "many"),
            ("background", "later"),
            ("background", "2"),
            ("hooks", "[]"),
            ("mcpServers", "docs"),
        ] {
            assert_eq!(
                reported(&format!("{agent}{key}: {value}\n")),
                [key],
                "{key}: {value}"
            );
        }
    }

    /// The field names stay variables in a file that is not an agent file. A
    /// `description` of a wrong type does not identify an agent file.
    #[test]
    fn agent_field_names_flagged_in_other_files() {
        assert_eq!(
            reported("name: World\nmodel: sonnet\ntools: Read\n"),
            ["name", "model", "tools"]
        );
        assert_eq!(reported("model: haiku\ntopic: notes\n"), ["model", "topic"]);
        assert_eq!(reported("model: 5\n"), ["model"]);
        assert_eq!(reported("name: World\n"), ["name"]);
        assert_eq!(
            reported("name: World\ndescription: 5\n"),
            ["name", "description"]
        );
        assert_eq!(
            reported("name: World\nmy-key: text\nallowed-tools: 5\n"),
            ["name", "my-key", "allowed-tools"]
        );
    }

    /// The limit of the file test: a `description` makes the documented fields quiet in
    /// a general template too, but no other key.
    #[test]
    fn description_in_a_general_file_hides_documented_fields_only() {
        assert_eq!(
            reported("title: X\nmodel: sonnet\ndescription: A summary prompt.\naudience: all\n"),
            ["title", "audience"]
        );
    }

    /// FM var used in @if condition is not flagged.
    #[test]
    fn fm_var_used_in_condition_not_flagged() {
        let src = "---\nrole: admin\n---\n@if role == \"admin\":\nhello\n@end\n";
        let diags = lint_src(src);
        assert!(
            !diags.iter().any(|d| d.rule == RULE),
            "FM var used in condition should not be flagged; got: {:?}",
            diags
        );
    }

    /// FM var used as @for iterable is not flagged.
    #[test]
    fn fm_var_used_as_for_iterable_not_flagged() {
        let src = "---\nitems: []\n---\n@for item in items:\n{item}\n@end\n";
        let diags = lint_src(src);
        assert!(
            !diags.iter().any(|d| d.rule == RULE),
            "FM var used as @for iterable should not be flagged; got: {:?}",
            diags
        );
    }

    /// Partial file suppresses unused-variable.
    #[test]
    fn partial_suppresses_unused_variable() {
        let src = "---\nname: World\n---\nHello!\n";
        let diags = lint_src_partial(src);
        assert!(
            !diags.iter().any(|d| d.rule == RULE),
            "partial file should suppress unused-variable; got: {:?}",
            diags
        );
    }

    /// Rule=off suppresses.
    #[test]
    fn rule_off_suppresses() {
        let src = "---\nname: World\n---\nHello!\n";
        let tokens = tokenize(src, "test.mds").unwrap();
        let module = parse_with_ctx(&tokens, "test.mds", src).unwrap();
        let ctx = collect_facts(&module, false, src).unwrap();
        let mut builder = LintResultBuilder::new();
        let config = LintConfig {
            rules: [(RULE.to_string(), Severity::Off)].into_iter().collect(),
        };
        check(&module, &ctx, "test.mds", &config, &mut builder);
        assert!(builder.build(false).diagnostics.is_empty());
    }
}
