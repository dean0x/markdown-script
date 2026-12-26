# Budgets, manifests, locks and diffs

These checks show what a build gives, and stop a build that differs from the record.
The complete rules are in the spec: [build manifest](../spec.md#712-build-manifest), [`mds.json`](../spec.md#78-mdsjson-project-config) and [`mds diff`](../spec.md#713-mds-diff).

- [Set up a project](#set-up-a-project)
- [Record and lock a build](#record-and-lock-a-build)
- [Token counts and budgets](#token-counts-and-budgets)
- [Build and compare named variants](#build-and-compare-named-variants)
- [Compare two Git revisions](#compare-two-git-revisions)

## Set up a project

Put an `mds.json` in the root of your project. This one sends the agents of a folder to `.claude/agents` and records each build in `ship.json`:

```json
{
  "build": {
    "output_dir": ".claude/agents",
    "manifest": { "path": "ship.json" },
    "token_budget": 2000
  }
}
```

1. Run `mds build agents`. It writes the outputs and the manifest.
2. Commit `ship.json` and the outputs.
3. Run `mds build agents --locked` in CI. It exits 0 if nothing differs, and 4 if an output or an input differs.
4. To accept a change, run `mds build agents` again and commit the result.

`--locked` needs a manifest path, from `--manifest` or from `build.manifest.path`. Without a path, it exits 2.
All outputs must be inside the manifest base. For a path from `mds.json`, the base is the folder of `mds.json`.

## Record and lock a build

```bash
mds build page.mds --manifest ship.json
```

The JSON manifest records hashes of the output bytes and eligible input files.
It also lists the ID, type and status of each read OKF page that has an input record.
Use the hashes to detect changes, not to prove origin. The output
hash identifies the bytes for any eval runner. See
`file_routes_record_exact_output_and_raw_entry_bytes` in
[`cli_manifest.rs`](../crates/mds-cli/tests/cli_manifest.rs).

```bash
mds build page.mds --manifest ship.json --locked
```

Use `--locked` to check the build and its outputs against the manifest without a file write.
A difference gives exit 4. See `directory_lock_lists_each_kind_of_drift_and_keeps_stale_files`
and `cached_lock_keeps_all_bytes_and_times` in [`cli_lock.rs`](../crates/mds-cli/tests/cli_lock.rs).

Set `build.manifest.path` in `mds.json` to select a default destination. See
`config_route_records_each_file_read_and_the_config`.
A stdin build does not read `mds.json`, so it ignores `build.manifest.path`.
Use `--manifest <PATH>` for stdin. See `stdin_without_a_manifest_flag_stays_plain`.
For a directory build, use `mds build . --out-dir dist --manifest ship.json`. See
`directory_records_exact_artifacts_and_each_sources_inputs`.

Add `*.mds text eol=lf` to `.gitattributes` for consistent Git checkouts. The
file input hash distinguishes CRLF from LF. See
`file_routes_record_exact_output_and_raw_entry_bytes` and the
[manifest format and limits](../spec.md#712-build-manifest).

## Token counts and budgets

```bash
mds build page.mds --tokens
```

`--tokens` prints an approximate count for each main output on stderr, even with `--quiet`.
See `quiet_stdout_prints_only_the_output_and_reports_utf8_bytes_on_stderr` and
`directory_reports_once_per_main_output_and_counts_serialized_messages` in
[`cli_tokens.rs`](../crates/mds-cli/tests/cli_tokens.rs).

To set a budget for each main output, add `{"build":{"token_budget":2000}}` to `mds.json`.
`mds watch` writes outputs over the budget and prints one warning after each such write.
`--quiet` suppresses these warnings. Use `mds build` to enforce the budget.
If an estimate exceeds the budget, `mds build` skips that output and its sidecar.
It writes no manifest and exits 5 unless a higher-ranked error applies.
See `budget_breach_keeps_old_output_and_does_not_write_a_sidecar_or_manifest`
and the [budget rules](../spec.md#78-mdsjson-project-config).

## Build and compare named variants

Add named sets of variables to `mds.json`:

```json
{
  "variants": {
    "baseline": {"vars": {"audience": "beginner"}},
    "candidate": {"vars": {"audience": "expert"}}
  }
}
```

```bash
mds build page.mds --variant baseline --out-dir dist
mds build page.mds --all-variants --out-dir dist --manifest ship.json
mds build page.mds --all-variants --out-dir dist --manifest ship.json --locked
mds diff page.mds --variant baseline --variant candidate
```

Each variant gives values to `audience`. If `page.mds` has no default for a variable that only the variants define, a build without `--variant` fails with `mds::undefined_var`.

The first build writes `dist/baseline/page.md`. The second puts both outputs under `dist`, one folder per variant.
Set `--out-dir <folder>` or `build.output_dir` for a variant build.
For a file input with one selected variant, you can use `-o <file>` or `-o -` instead.
Use `--all-variants`, not `--variant`, to record or check a variant manifest, even if the manifest path comes from config.
See `variant_values_override_the_file_and_each_flag_overrides_the_variant`,
`all_variants_record_each_output_and_refresh_the_configured_manifest`, and
`named_variants_refuse_manifest_and_lock_modes_before_any_compile` in
[`cli_variants.rs`](../crates/mds-cli/tests/cli_variants.rs).

`mds diff` writes a unified diff to stdout and exits 4 when the compiled outputs differ.
It exits 0 with no patch when they match. For URL data, `--from-cache <ORIGINS>` reads
fresh cache entries and sends no requests. A cache miss exits 2. See
`changed_outputs_print_a_labeled_diff_in_flag_order_without_writes`,
`equal_outputs_exit_zero_without_a_patch`, `a_cache_hit_supplies_both_variants_without_a_new_connection`,
and `a_cache_miss_refuses_the_url_without_a_connection` in [`cli_diff.rs`](../crates/mds-cli/tests/cli_diff.rs).

## Compare two Git revisions

```bash
mds diff page.mds --rev HEAD~1 --rev HEAD
```

Use Git 2.45 or later. This command compares two revisions, not the working tree.
It reads raw Git blobs and writes no build files. Use it to detect drift, not to prove origin.
Use `*.mds text eol=lf` in `.gitattributes` for consistent line endings in working tree builds.
Give your eval runner the compiled `.md` file, not the revision diff.
See `revision_diff_reads_tree_sources_without_writes` and
`revision_diff_uses_raw_blobs_with_different_eol_attributes` in
[`cli_diff_rev.rs`](../crates/mds-cli/tests/cli_diff_rev.rs).
See the [diff command rules](../spec.md#713-mds-diff) for options and exit codes.
