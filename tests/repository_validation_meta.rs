mod common;

use common::{CmdOutput, TempDir};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::thread;

fn sh_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn find_real_tool(name: &str) -> String {
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(name);
        if let Ok(meta) = fs::metadata(&cand)
            && meta.is_file()
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o111 != 0 {
                return cand.to_string_lossy().into_owned();
            }
        }
    }
    panic!("required host tool `{name}` not found in PATH");
}

fn populate_metadata_root(root: &Path) {
    let repo = common::repo_root();
    fs::create_dir_all(root.join(".claude-plugin")).expect("mkdir .claude-plugin");
    fs::create_dir_all(root.join(".agents/plugins")).expect("mkdir .agents/plugins");
    fs::create_dir_all(root.join("plugins")).expect("mkdir plugins");
    fs::create_dir_all(root.join("scripts/validation")).expect("mkdir scripts/validation");

    common::copy_dir_all(&repo.join("plugins/loom"), &root.join("plugins/loom"));
    fs::copy(
        repo.join(".claude-plugin/marketplace.json"),
        root.join(".claude-plugin/marketplace.json"),
    )
    .expect("copy claude marketplace");
    fs::copy(
        repo.join(".agents/plugins/marketplace.json"),
        root.join(".agents/plugins/marketplace.json"),
    )
    .expect("copy codex marketplace");
    fs::copy(repo.join("README.md"), root.join("README.md")).expect("copy README.md");
    fs::copy(repo.join("LICENSE"), root.join("LICENSE")).expect("copy LICENSE");
    common::write_file(
        &root.join("CHANGELOG.md"),
        "# Changelog\n\n## [0.2.0]\n\n- Fixture change.\n",
    );
    common::copy_dir_all(&repo.join("scripts/schemas"), &root.join("scripts/schemas"));
    fs::copy(
        repo.join("scripts/validation/relative-link-allowlist.txt"),
        root.join("scripts/validation/relative-link-allowlist.txt"),
    )
    .expect("copy allowlist");
}

fn make_metadata_root() -> TempDir {
    let dir = TempDir::new("metadata");
    populate_metadata_root(dir.path());
    dir
}

fn make_link_root() -> TempDir {
    let dir = TempDir::new("links");
    fs::create_dir_all(dir.path().join("scripts/validation")).expect("mkdir scripts/validation");
    fs::create_dir_all(dir.path().join("docs")).expect("mkdir docs");
    common::write_file(
        &dir.path()
            .join("scripts/validation/relative-link-allowlist.txt"),
        "",
    );
    dir
}

fn make_outside_root() -> TempDir {
    TempDir::new("outside")
}

fn collect_files_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read_dir {} failed: {e}", dir.display()))
        .map(|res| res.expect("dir entry"))
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let p = entry.path();
        if p.is_dir() {
            collect_files_recursive(&p, out);
        } else if p.is_file() {
            out.push(p);
        }
    }
}

fn apply_overlay(root: &Path, overlay: &str) {
    let overlay_root = common::repo_root()
        .join("scripts/tests/fixtures/overlays")
        .join(overlay);
    let mut sources = Vec::new();
    collect_files_recursive(&overlay_root, &mut sources);
    for src in sources {
        let rel = src
            .strip_prefix(&overlay_root)
            .expect("strip overlay prefix")
            .to_string_lossy()
            .replace('\\', "/");
        let dest_rel = if let Some(stripped) = rel.strip_suffix(".allowlist.in") {
            format!("{stripped}/relative-link-allowlist.txt")
        } else if let Some(stripped) = rel.strip_suffix(".json.in") {
            format!("{stripped}.json")
        } else if let Some(stripped) = rel.strip_suffix(".md.in") {
            format!("{stripped}.md")
        } else {
            panic!("unexpected overlay fixture extension: {rel}");
        };
        let dst = root.join(dest_rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).expect("create overlay parent");
        }
        fs::copy(&src, &dst).unwrap_or_else(|e| {
            panic!(
                "failed to copy overlay {} -> {}: {e}",
                src.display(),
                dst.display()
            )
        });
    }
}

fn run_validate(root: &Path, mode_flag: &str) -> CmdOutput {
    let root_s = root.to_string_lossy().into_owned();
    common::run_loom(&["validate", "--root", &root_s, mode_flag], None, &[], None)
}

fn metadata(root: &Path) -> CmdOutput {
    run_validate(root, "--metadata")
}

fn links(root: &Path) -> CmdOutput {
    run_validate(root, "--links")
}

fn all(root: &Path) -> CmdOutput {
    run_validate(root, "--all")
}

fn mutate_json(root: &Path, rel: &str, mutator: impl FnOnce(&mut Value)) {
    let path = root.join(rel);
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    let mut val: Value = serde_json::from_str(&raw)
        .unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()));
    mutator(&mut val);
    let serialized = serde_json::to_string_pretty(&val).expect("serialize JSON") + "\n";
    common::write_file(&path, &serialized);
}

fn edit_file(root: &Path, rel: &str, editor: impl FnOnce(String) -> String) {
    let path = root.join(rel);
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    let updated = editor(raw);
    common::write_file(&path, &updated);
}

fn put(root: &Path, rel: &str, content: &str) {
    common::write_file(&root.join(rel), content);
}

fn fixture_git(root: &Path, args: &[&str]) -> CmdOutput {
    common::git_env(
        root,
        args,
        &[
            ("GIT_AUTHOR_NAME", Some("Fixture")),
            ("GIT_AUTHOR_EMAIL", Some("fixture@example.invalid")),
            ("GIT_COMMITTER_NAME", Some("Fixture")),
            ("GIT_COMMITTER_EMAIL", Some("fixture@example.invalid")),
        ],
    )
}

fn fixture_commit(root: &Path, msg: &str) {
    let add = fixture_git(root, &["add", "-A"]);
    assert_eq!(add.status, 0, "fixture git add failed: {}", add.combined);
    let commit = fixture_git(root, &["commit", "-q", "-m", msg]);
    assert_eq!(
        commit.status, 0,
        "fixture git commit failed: {}",
        commit.combined
    );
}

fn inventory_plugin_links(root: &Path) {
    static LINK_DIAG_RE: OnceLock<Regex> = OnceLock::new();
    let re = LINK_DIAG_RE.get_or_init(|| {
        Regex::new(
            r"^([^:]+): (missing or unsafe relative-link target|missing Markdown fragment): (.*)$",
        )
        .unwrap()
    });
    let allowlist_path = root.join("scripts/validation/relative-link-allowlist.txt");
    common::write_file(&allowlist_path, "");
    let out = links(root);
    let mut entries = BTreeSet::new();
    for line in out.combined.lines() {
        if let Some(caps) = re.captures(line) {
            entries.insert(format!("{}\t{}\tfixture", &caps[1], &caps[3]));
        }
    }
    let mut text = entries.into_iter().collect::<Vec<_>>().join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    common::write_file(&allowlist_path, &text);
}

fn make_docs_root() -> TempDir {
    let dir = make_metadata_root();
    let root = dir.path();

    static MILESTONE_RE: OnceLock<Regex> = OnceLock::new();
    let milestone_re =
        MILESTONE_RE.get_or_init(|| Regex::new(r"(?m)^Current milestone: M[0-9]*$").unwrap());
    edit_file(root, "README.md", |text| {
        milestone_re
            .replace_all(&text, "Current milestone: M6")
            .into_owned()
    });

    put(
        root,
        ".docs/status/handoff.md",
        "\
# Session Handoff
Status: Living

Current milestone: M6

## Start here each session
Read.

## Where things stand
Fine.
",
    );
    put(
        root,
        ".docs/status/progress.md",
        "\
# Progress
Status: Living

Current milestone: M6

## Action history

- 2026-10-31 — Did a thing.
",
    );
    put(
        root,
        ".docs/status/roadmap.md",
        "\
# Roadmap
Status: Living

Current milestone: M6

## Repository improvement program (2026)

- [x] **M5 — Done** (complete):
- [ ] **M6 — Current** (in progress):
- [ ] **M7 — Later**:
",
    );

    inventory_plugin_links(root);

    let init = fixture_git(root, &["init", "-q"]);
    assert_eq!(init.status, 0, "git init failed: {}", init.combined);
    for args in [
        &["config", "user.name", "Fixture"][..],
        &["config", "user.email", "fixture@example.invalid"][..],
        &["config", "commit.gpgsign", "false"][..],
        &["config", "core.hooksPath", "/dev/null"][..],
    ] {
        let cfg = fixture_git(root, args);
        assert_eq!(cfg.status, 0, "git config failed: {}", cfg.combined);
    }

    put(
        root,
        ".docs/research/r.md",
        "# Research\nStatus: Approved\n",
    );
    put(
        root,
        ".docs/ADR/0001-a.md",
        "\
# ADR 0001: A
Status: Accepted

## Context
Grounded in [research](../research/r.md); prior authority [spec](../spec/00-a.md).

## Decision
Decide.

## Consequences
Consequences.
",
    );
    put(
        root,
        ".docs/spec/00-a.md",
        "\
# Spec A
Status: Approved

## Authority
Derived from [ADR 0001](../ADR/0001-a.md).
",
    );
    put(
        root,
        ".docs/slice-plans/p.md",
        "\
# Plan P
Status: Approved
Target specs: 00-a.md

## Context
## Out of Scope & Threat-Model Boundary
## Steps
## Verification
## Revision Log
",
    );
    put(
        root,
        ".docs/evaluations/p-plan-eval.md",
        "\
# Evaluation: P
Verdict: PASS
Round: 0
Reviewed against: [spec](../spec/00-a.md)

## Summary
Fine.

## Findings
None.
",
    );

    fixture_commit(root, "initial");
    dir
}

fn docs_all(root: &Path) -> CmdOutput {
    let add = fixture_git(root, &["add", "-A"]);
    assert_eq!(add.status, 0, "docs_all git add failed: {}", add.combined);
    all(root)
}

fn packaging_all(root: &Path) -> CmdOutput {
    docs_all(root)
}

fn instruction_hash(root: &Path) -> String {
    common::sha256_file(&root.join(".docs/status/project-instructions.md"))
}

fn put_instruction_block(root: &Path, rel: &str, label: &str) {
    let hash = instruction_hash(root);
    put(
        root,
        rel,
        &format!(
            "\
# {rel}
<!-- loom:project-instructions begin schema=loom-project-instructions/v1 sha256={hash} -->
- Shared one.
- Shared two.
- {label} final bullet.
<!-- loom:project-instructions end -->
"
        ),
    );
}

fn put_instruction_fixture(root: &Path) {
    put(
        root,
        ".docs/status/project-instructions.md",
        "\
# Project Instructions
Status: Living
Schema: loom-project-instructions/v1

- One bullet.
",
    );
    put_instruction_block(root, "CLAUDE.md", "Claude");
    put_instruction_block(root, "AGENTS.md", "Codex");
}

// ---- CLI root resolution, modes, discovery, thin adapters, claims (lines 111-291) ----

#[test]
fn default_root_resolution_is_stable_from_nested_working_directory() {
    let nested = common::repo_root().join("plugins/loom/skills");
    let direct = common::run_loom(&["validate", "--metadata"], Some(&nested), &[], None);
    assert_eq!(direct.status, 0, "direct failed: {}", direct.combined);
    assert!(
        direct
            .stdout
            .contains("Repository metadata validation passed"),
        "unexpected direct output: {}",
        direct.combined
    );

    let shim = common::run_shim(
        "scripts/validate-repository",
        &["--metadata"],
        Some(&nested),
        &[],
        None,
    );
    assert_eq!(shim.status, 0, "shim failed: {}", shim.combined);
    assert!(
        shim.stdout
            .contains("Repository metadata validation passed"),
        "unexpected shim output: {}",
        shim.combined
    );
}

#[test]
fn all_mode_passes_for_the_valid_repository() {
    let repo_s = common::repo_root().to_string_lossy().into_owned();
    let direct = common::run_loom(&["validate", "--root", &repo_s, "--all"], None, &[], None);
    assert_eq!(direct.status, 0, "direct failed: {}", direct.combined);
    assert!(
        direct.stdout.contains("Repository all validation passed"),
        "unexpected direct output: {}",
        direct.combined
    );

    let shim = common::run_shim(
        "scripts/validate-repository",
        &["--root", &repo_s, "--all"],
        None,
        &[],
        None,
    );
    assert_eq!(shim.status, 0, "shim failed: {}", shim.combined);
    assert!(
        shim.stdout.contains("Repository all validation passed"),
        "unexpected shim output: {}",
        shim.combined
    );
}

#[test]
fn all_mode_reports_a_failing_metadata_root() {
    let dir = make_metadata_root();
    put(
        dir.path(),
        "plugins/loom/.claude-plugin/plugin.json",
        "{ invalid all-mode JSON\n",
    );
    let out = all(dir.path());
    assert_eq!(out.status, 1, "expected exit 1: {}", out.combined);
    assert!(
        out.combined
            .contains("plugins/loom/.claude-plugin/plugin.json: invalid JSON"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn missing_validation_mode_exits_2_with_deterministic_usage() {
    let repo_s = common::repo_root().to_string_lossy().into_owned();
    for out in [
        common::run_loom(&["validate", "--root", &repo_s], None, &[], None),
        common::run_shim(
            "scripts/validate-repository",
            &["--root", &repo_s],
            None,
            &[],
            None,
        ),
    ] {
        assert_eq!(out.status, 2, "expected exit 2: {}", out.combined);
        assert!(
            out.combined.contains(
                "validate-repository: exactly one of --metadata, --links, or --all is required"
            ),
            "missing mode message in: {}",
            out.combined
        );
        assert!(
            out.combined
                .contains("usage: validate-repository [--root PATH] (--metadata|--links|--all)"),
            "missing usage flags in: {}",
            out.combined
        );
    }
}

#[test]
fn repeated_validation_mode_exits_2_with_deterministic_usage() {
    let repo_s = common::repo_root().to_string_lossy().into_owned();
    for out in [
        common::run_loom(
            &["validate", "--root", &repo_s, "--metadata", "--metadata"],
            None,
            &[],
            None,
        ),
        common::run_shim(
            "scripts/validate-repository",
            &["--root", &repo_s, "--metadata", "--metadata"],
            None,
            &[],
            None,
        ),
    ] {
        assert_eq!(out.status, 2, "expected exit 2: {}", out.combined);
        assert!(
            out.combined
                .contains("validate-repository: unknown or repeated argument: --metadata"),
            "unexpected output: {}",
            out.combined
        );
        assert!(
            out.combined
                .contains("usage: validate-repository [--root PATH] (--metadata|--links|--all)"),
            "missing usage flags in: {}",
            out.combined
        );
    }
}

#[test]
fn mixed_validation_modes_exit_2_with_deterministic_usage() {
    let repo_s = common::repo_root().to_string_lossy().into_owned();
    for out in [
        common::run_loom(
            &["validate", "--root", &repo_s, "--metadata", "--links"],
            None,
            &[],
            None,
        ),
        common::run_shim(
            "scripts/validate-repository",
            &["--root", &repo_s, "--metadata", "--links"],
            None,
            &[],
            None,
        ),
    ] {
        assert_eq!(out.status, 2, "expected exit 2: {}", out.combined);
        assert!(
            out.combined
                .contains("validate-repository: unknown or repeated argument: --links"),
            "unexpected output: {}",
            out.combined
        );
        assert!(
            out.combined
                .contains("usage: validate-repository [--root PATH] (--metadata|--links|--all)"),
            "missing usage flags in: {}",
            out.combined
        );
    }
}

#[test]
fn negative_seeds_are_inert_and_cannot_match_production_scans() {
    let fixtures_dir = common::repo_root().join("scripts/tests/fixtures");
    let mut files = Vec::new();
    collect_files_recursive(&fixtures_dir, &mut files);
    let active_exts: Vec<_> = files
        .into_iter()
        .filter(|p| matches!(p.extension().and_then(|s| s.to_str()), Some("json" | "md")))
        .collect();
    assert!(
        active_exts.is_empty(),
        "found non-inert .json/.md seed files: {active_exts:?}"
    );
}

#[test]
fn valid_dual_client_metadata_compatibility_bindings_and_fixtures_pass() {
    let dir = make_metadata_root();
    let out = metadata(dir.path());
    assert_eq!(out.status, 0, "expected pass: {}", out.combined);
}

#[test]
fn explicit_non_git_root_nested_in_parent_worktree_uses_safe_filesystem_walk() {
    let parent = TempDir::new("parent-worktree");
    let init = common::git(parent.path(), &["init", "-q"]);
    assert_eq!(init.status, 0, "git init failed: {}", init.combined);
    let test_root = parent.path().join("untracked-validation-root");
    populate_metadata_root(&test_root);
    put(
        &test_root,
        "plugins/loom/.claude-plugin/plugin.json",
        "{ invalid nested root JSON\n",
    );
    let out = metadata(&test_root);
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("plugins/loom/.claude-plugin/plugin.json: invalid JSON"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn tracked_discovery_failure_in_real_git_root_fails_closed_without_reading_untracked_canary() {
    let dir = make_metadata_root();
    let root = dir.path();
    let init = common::git(root, &["init", "-q"]);
    assert_eq!(init.status, 0, "git init failed: {}", init.combined);
    let add = common::git(root, &["add", "README.md"]);
    assert_eq!(add.status, 0, "git add failed: {}", add.combined);
    put(
        root,
        "untracked-canary.json",
        "{ UNTRACKED_CANARY_MUST_NOT_BE_READ\n",
    );

    let real_git = find_real_tool("git");
    let fake_bin = root.join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("mkdir fake-bin");
    common::write_executable(
        &fake_bin.join("git"),
        &format!(
            "#!/bin/sh\nif [ \"$3\" = ls-files ]; then exit 73; fi\nexec {} \"$@\"\n",
            sh_single_quote(&real_git)
        ),
    );
    let cur_path = std::env::var("PATH").unwrap_or_default();
    let new_path = format!("{}:{cur_path}", fake_bin.display());
    let root_s = root.to_string_lossy().into_owned();
    let out = common::run_loom(
        &["validate", "--root", &root_s, "--metadata"],
        None,
        &[("PATH", Some(&new_path))],
        None,
    );
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("tracked Git discovery failed closed (73)"),
        "unexpected output: {}",
        out.combined
    );
    assert!(
        !out.combined.contains("untracked-canary.json")
            && !out.combined.contains("UNTRACKED_CANARY_MUST_NOT_BE_READ"),
        "canary leaked into output: {}",
        out.combined
    );
}

#[test]
fn readme_states_exact_client_floors() {
    let dir = make_metadata_root();
    let out = metadata(dir.path());
    assert_eq!(out.status, 0, "expected pass: {}", out.combined);
    let readme = fs::read_to_string(dir.path().join("README.md")).expect("read README.md");
    assert!(
        readme.contains("Claude Code 2.1.216"),
        "missing Claude floor"
    );
    assert!(readme.contains("Codex CLI 0.144.6"), "missing Codex floor");
}

#[test]
fn thin_adapters_pass_for_the_real_repository_tree() {
    let dir = make_metadata_root();
    let out = metadata(dir.path());
    assert_eq!(out.status, 0, "expected pass: {}", out.combined);
}

#[test]
fn command_adapter_missing_shared_skill_pointer_fails_closed() {
    let dir = make_metadata_root();
    edit_file(dir.path(), "plugins/loom/commands/run.md", |t| {
        t.replace("skills/loom-run/SKILL.md", "skills/nowhere/SKILL.md")
    });
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined.contains(
            "plugins/loom/commands/run.md: thin adapter does not route to its shared canonical body: missing reference to skills/loom-run/SKILL.md"
        ),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn command_adapter_copying_shared_workflow_body_fails_closed_on_line_count() {
    let dir = make_metadata_root();
    edit_file(dir.path(), "plugins/loom/commands/run.md", |mut t| {
        for _ in 0..20 {
            t.push_str("copied workflow body line\n");
        }
        t
    });
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("plugins/loom/commands/run.md: thin adapter exceeds 20 lines"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn agent_adapter_missing_shared_role_pointer_fails_closed() {
    let dir = make_metadata_root();
    edit_file(dir.path(), "plugins/loom/agents/researcher.md", |t| {
        t.replace("roles/researcher.md", "roles/nowhere.md")
    });
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined.contains(
            "plugins/loom/agents/researcher.md: thin adapter does not route to its shared canonical body: missing reference to roles/researcher.md"
        ),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn agent_adapter_copying_shared_role_body_fails_closed_on_line_count() {
    let dir = make_metadata_root();
    edit_file(dir.path(), "plugins/loom/agents/researcher.md", |mut t| {
        for _ in 0..20 {
            t.push_str("copied role body line\n");
        }
        t
    });
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("plugins/loom/agents/researcher.md: thin adapter exceeds 20 lines"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn each_readme_client_floor_fails_metadata_validation_directly_when_drifted() {
    for (from, to) in [
        (
            "Claude Code 2.1.216 and Codex CLI",
            "Claude Code 2.1.215 and Codex CLI",
        ),
        ("Codex CLI 0.144.6.", "Codex CLI 0.144.5."),
    ] {
        let dir = make_metadata_root();
        edit_file(dir.path(), "README.md", |t| t.replace(from, to));
        let out = metadata(dir.path());
        assert_ne!(
            out.status, 0,
            "expected failure for {from}: {}",
            out.combined
        );
        assert!(
            out.combined.contains(
                "README.md: missing exact supported client-floor statement: Claude Code 2.1.216 and Codex CLI 0.144.6"
            ),
            "unexpected output for {from}: {}",
            out.combined
        );
    }
}

#[test]
fn every_client_visible_claim_surface_rejects_prohibited_unqualified_wording() {
    let cases = [
        ("README.md", "blind evaluation"),
        (".claude-plugin/marketplace.json", "blind-reviewed"),
        (".agents/plugins/marketplace.json", "blind"),
        (
            "plugins/loom/.claude-plugin/plugin.json",
            "impartial by construction",
        ),
        (
            "plugins/loom/.codex-plugin/plugin.json",
            "anonymous evaluator",
        ),
        (
            "plugins/loom/adapters/fixtures/v0.2.0/metadata/claude-manifest.json",
            "self-favoring is impossible",
        ),
        (
            "plugins/loom/adapters/fixtures/v0.2.0/metadata/claude-marketplace.json",
            "impartial",
        ),
        (
            "plugins/loom/adapters/fixtures/v0.2.0/metadata/claude-root.json",
            "anonymous",
        ),
        (
            "plugins/loom/adapters/fixtures/v0.2.0/metadata/codex-manifest.json",
            "blind evaluation",
        ),
        (
            "plugins/loom/adapters/fixtures/v0.2.0/metadata/codex-marketplace.json",
            "blind-reviewed",
        ),
        (
            "plugins/loom/adapters/fixtures/v0.2.0/metadata/codex-root.json",
            "anonymously",
        ),
        (
            "plugins/loom/adapters/fixtures/v0.2.0/metadata/compatibility.json",
            "impossible",
        ),
    ];
    for (relative, claim) in cases {
        let dir = make_metadata_root();
        if relative == "README.md" {
            edit_file(dir.path(), relative, |mut t| {
                t.push('\n');
                t.push_str(claim);
                t.push('\n');
                t
            });
        } else {
            mutate_json(dir.path(), relative, |v| {
                let obj = v.as_object_mut().expect("JSON object");
                if obj.contains_key("description") {
                    obj.insert("description".to_string(), json!(claim));
                } else {
                    obj.insert("schema".to_string(), json!(claim));
                }
            });
        }
        let out = metadata(dir.path());
        assert_ne!(
            out.status, 0,
            "expected failure for {relative}: {}",
            out.combined
        );
        let expected = format!(
            "{relative}: prohibited unqualified evaluation claim; use 'independent cold-agent evaluation with controlled inputs'"
        );
        assert!(
            out.combined.contains(&expected),
            "missing '{expected}' for {relative}:\n{}",
            out.combined
        );
    }
}

#[test]
fn narrow_evaluation_term_passes_only_with_immediate_required_qualification() {
    let dir1 = make_metadata_root();
    edit_file(dir1.path(), "README.md", |mut t| {
        t.push_str(
            "\nblind evaluation — independent cold-agent evaluation with controlled inputs\n",
        );
        t
    });
    let out1 = metadata(dir1.path());
    assert_eq!(
        out1.status, 0,
        "expected qualified claim to pass: {}",
        out1.combined
    );

    let dir2 = make_metadata_root();
    edit_file(dir2.path(), "README.md", |mut t| {
        t.push_str(
            "\nblind evaluation\nindependent cold-agent evaluation with controlled inputs\n",
        );
        t
    });
    let out2 = metadata(dir2.path());
    assert_ne!(
        out2.status, 0,
        "expected newline-separated claim to fail: {}",
        out2.combined
    );
    assert!(
        out2.combined
            .contains("README.md: prohibited unqualified evaluation claim"),
        "unexpected output: {}",
        out2.combined
    );
}

// ---- Overlays, frontmatter, schemas, catalogs, fixtures, symlinks (lines 292-852) ----

#[test]
fn malformed_json_names_the_materialized_file() {
    let dir = make_metadata_root();
    apply_overlay(dir.path(), "malformed-json");
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("plugins/loom/.claude-plugin/plugin.json: invalid JSON"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn malformed_json_schema_names_the_materialized_file() {
    let dir = make_metadata_root();
    apply_overlay(dir.path(), "malformed-schema");
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("scripts/schemas/command-frontmatter-v1.schema.json: invalid JSON Schema"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn missing_unterminated_and_invalid_yaml_frontmatter_fail_with_filenames() {
    let dir = make_metadata_root();
    put(
        dir.path(),
        "plugins/loom/commands/develop.md",
        "# missing\n",
    );
    put(
        dir.path(),
        "plugins/loom/commands/plan.md",
        "---\ndescription: never ends\n",
    );
    apply_overlay(dir.path(), "invalid-frontmatter");
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    for needle in [
        "commands/develop.md: missing YAML frontmatter",
        "commands/plan.md: unterminated YAML frontmatter",
        "commands/run.md: invalid YAML frontmatter",
    ] {
        assert!(
            out.combined.contains(needle),
            "missing '{needle}' in:\n{}",
            out.combined
        );
    }
}

#[test]
fn unknown_command_frontmatter_key_fails_closed() {
    let dir = make_metadata_root();
    put(
        dir.path(),
        "plugins/loom/commands/develop.md",
        "---\ndescription: x\nunknown: true\n---\n",
    );
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined.contains(
            "plugins/loom/commands/develop.md: schema / must NOT have additional properties"
        ),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn unknown_agent_frontmatter_key_fails_closed_independently() {
    let dir = make_metadata_root();
    put(
        dir.path(),
        "plugins/loom/agents/code-evaluator.md",
        "---\nname: code-evaluator\ndescription: x\nmodel: opus\ncolor: red\ntools: Read\nunknown: true\n---\n",
    );
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined.contains(
            "plugins/loom/agents/code-evaluator.md: schema / must NOT have additional properties"
        ),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn unknown_skill_frontmatter_key_fails_closed_independently() {
    let dir = make_metadata_root();
    let mut all_files = Vec::new();
    collect_files_recursive(&dir.path().join("plugins/loom/skills"), &mut all_files);
    let skill_path = all_files
        .into_iter()
        .find(|p| p.file_name().and_then(|s| s.to_str()) == Some("SKILL.md"))
        .expect("at least one SKILL.md");
    let skill_dir = skill_path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .expect("skill directory name")
        .to_string();
    common::write_file(
        &skill_path,
        &format!("---\nname: {skill_dir}\ndescription: x\nunknown: true\n---\n"),
    );
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    let expected = format!(
        "plugins/loom/skills/{skill_dir}/SKILL.md: schema / must NOT have additional properties"
    );
    assert!(
        out.combined.contains(&expected),
        "missing '{expected}' in:\n{}",
        out.combined
    );
}

#[test]
fn command_missing_description_fails_independently() {
    let dir = make_metadata_root();
    put(
        dir.path(),
        "plugins/loom/commands/develop.md",
        "---\nargument-hint: x\n---\n",
    );
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("commands/develop.md: schema / must have required property 'description'"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn agent_missing_name_fails_independently() {
    let dir = make_metadata_root();
    put(
        dir.path(),
        "plugins/loom/agents/code-evaluator.md",
        "---\ndescription: x\nmodel: opus\ncolor: red\ntools: Read\n---\n",
    );
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined.contains("must have required property 'name'"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn claude_manifest_rejects_top_level_unknown_field() {
    let dir = make_metadata_root();
    mutate_json(dir.path(), "plugins/loom/.claude-plugin/plugin.json", |v| {
        v.as_object_mut()
            .unwrap()
            .insert("unknown".into(), json!(true));
    });
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined.contains(
            "plugins/loom/.claude-plugin/plugin.json: schema / must NOT have additional properties"
        ),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn claude_manifest_rejects_unknown_nested_author_field() {
    let dir = make_metadata_root();
    mutate_json(dir.path(), "plugins/loom/.claude-plugin/plugin.json", |v| {
        v["author"]
            .as_object_mut()
            .unwrap()
            .insert("unknown".into(), json!(true));
    });
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("plugin.json: schema /author must NOT have additional properties"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn claude_catalog_rejects_unknown_top_level_owner_and_plugin_fields_independently() {
    let mutators: Vec<fn(&mut Value)> = vec![
        |v| {
            v.as_object_mut()
                .unwrap()
                .insert("unknown".into(), json!(true));
        },
        |v| {
            v["owner"]
                .as_object_mut()
                .unwrap()
                .insert("unknown".into(), json!(true));
        },
        |v| {
            v["plugins"][0]
                .as_object_mut()
                .unwrap()
                .insert("unknown".into(), json!(true));
        },
    ];
    for mutator in mutators {
        let dir = make_metadata_root();
        mutate_json(dir.path(), ".claude-plugin/marketplace.json", mutator);
        let out = metadata(dir.path());
        assert_ne!(out.status, 0, "expected failure: {}", out.combined);
        assert!(
            out.combined
                .contains(".claude-plugin/marketplace.json: schema ")
                && out.combined.contains("must NOT have additional properties"),
            "unexpected output: {}",
            out.combined
        );
    }
}

#[test]
fn codex_manifest_rejects_top_level_and_nested_author_unknown_fields_independently() {
    let mutators: Vec<fn(&mut Value)> = vec![
        |v| {
            v.as_object_mut()
                .unwrap()
                .insert("unknown".into(), json!(true));
        },
        |v| {
            v["author"]
                .as_object_mut()
                .unwrap()
                .insert("unknown".into(), json!(true));
        },
    ];
    for mutator in mutators {
        let dir = make_metadata_root();
        mutate_json(
            dir.path(),
            "plugins/loom/.codex-plugin/plugin.json",
            mutator,
        );
        let out = metadata(dir.path());
        assert_ne!(out.status, 0, "expected failure: {}", out.combined);
        assert!(
            out.combined
                .contains("plugins/loom/.codex-plugin/plugin.json: schema ")
                && out.combined.contains("must NOT have additional properties"),
            "unexpected output: {}",
            out.combined
        );
    }
}

#[test]
fn codex_catalog_rejects_unknown_top_level_owner_and_plugin_fields_independently() {
    let mutators: Vec<fn(&mut Value)> = vec![
        |v| {
            v.as_object_mut()
                .unwrap()
                .insert("unknown".into(), json!(true));
        },
        |v| {
            v["owner"]
                .as_object_mut()
                .unwrap()
                .insert("unknown".into(), json!(true));
        },
        |v| {
            v["plugins"][0]
                .as_object_mut()
                .unwrap()
                .insert("unknown".into(), json!(true));
        },
    ];
    for mutator in mutators {
        let dir = make_metadata_root();
        mutate_json(dir.path(), ".agents/plugins/marketplace.json", mutator);
        let out = metadata(dir.path());
        assert_ne!(out.status, 0, "expected failure: {}", out.combined);
        assert!(
            out.combined
                .contains(".agents/plugins/marketplace.json: schema ")
                && out.combined.contains("must NOT have additional properties"),
            "unexpected output: {}",
            out.combined
        );
    }
}

#[test]
fn compatibility_matrix_closes_every_nested_object_boundary() {
    let mutators: Vec<fn(&mut Value)> = vec![
        |v| {
            v.as_object_mut()
                .unwrap()
                .insert("unknown".into(), json!(true));
        },
        |v| {
            v["clientFloors"]
                .as_object_mut()
                .unwrap()
                .insert("unknown".into(), json!(true));
        },
        |v| {
            v["rootBindings"][0]
                .as_object_mut()
                .unwrap()
                .insert("unknown".into(), json!(true));
        },
        |v| {
            v["profiles"][0]
                .as_object_mut()
                .unwrap()
                .insert("unknown".into(), json!(true));
        },
        |v| {
            v["profiles"][0]["claude"]
                .as_object_mut()
                .unwrap()
                .insert("unknown".into(), json!(true));
        },
        |v| {
            v["profiles"][0]["codex"]
                .as_object_mut()
                .unwrap()
                .insert("unknown".into(), json!(true));
        },
    ];
    for mutator in mutators {
        let dir = make_metadata_root();
        mutate_json(
            dir.path(),
            "plugins/loom/adapters/compatibility/v0.2.0.json",
            mutator,
        );
        let out = metadata(dir.path());
        assert_ne!(out.status, 0, "expected failure: {}", out.combined);
        assert!(
            out.combined.contains("compatibility/v0.2.0.json: schema ")
                && out.combined.contains("must NOT have additional properties"),
            "unexpected output: {}",
            out.combined
        );
    }
}

#[test]
fn claude_root_binding_rejects_an_unknown_field() {
    let dir = make_metadata_root();
    mutate_json(
        dir.path(),
        "plugins/loom/adapters/roots/claude-plugin-root-v1.json",
        |v| {
            v.as_object_mut()
                .unwrap()
                .insert("unknown".into(), json!(true));
        },
    );
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("claude-plugin-root-v1.json: schema / must NOT have additional properties"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn codex_root_binding_rejects_an_unknown_field() {
    let dir = make_metadata_root();
    mutate_json(
        dir.path(),
        "plugins/loom/adapters/roots/codex-skill-source-v1.json",
        |v| {
            v.as_object_mut()
                .unwrap()
                .insert("unknown".into(), json!(true));
        },
    );
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("codex-skill-source-v1.json: schema / must NOT have additional properties"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn each_claude_installed_root_requirement_fails_independently_when_omitted() {
    let fields = [
        "binding",
        "inputMustBeAbsolute",
        "invocationMustBeAbsolute",
        "canonicalizeInput",
        "canonicalRootRequired",
        "manifest",
        "manifestMustBeCanonical",
        "manifestMustBeRegularFile",
        "expectedName",
        "expectedVersion",
        "helperDirectory",
        "helperDirectoryMustBeDirectChild",
        "allowedHelpers",
        "helperMustBeRegularFile",
        "helperMustBeExecutable",
    ];
    let rel = "plugins/loom/adapters/roots/claude-plugin-root-v1.json";
    for field in fields {
        let dir = make_metadata_root();
        mutate_json(dir.path(), rel, |v| {
            v.as_object_mut().unwrap().remove(field);
        });
        let out = metadata(dir.path());
        assert_ne!(
            out.status, 0,
            "expected failure omitting {field}: {}",
            out.combined
        );
        assert!(
            out.combined.contains(&format!("{rel}: schema ")),
            "unexpected output omitting {field}:\n{}",
            out.combined
        );
    }
}

#[test]
fn each_codex_installed_root_requirement_fails_independently_when_omitted() {
    let fields = [
        "inputMustBeAbsolute",
        "invocationMustBeAbsolute",
        "skillSuffix",
        "skillMustBeCanonical",
        "skillMustBeRegularFile",
        "skillIdentitySource",
        "skillIdentityMustMatchDirectory",
        "pluginRootAscent",
        "pluginRootMustBeCanonical",
        "ascendToManifest",
        "manifestMustBeCanonical",
        "manifestMustBeRegularFile",
        "expectedName",
        "expectedVersion",
        "helperDirectory",
        "helperDirectoryMustBeDirectChild",
        "allowedHelpers",
        "helperMustBeRegularFile",
        "helperMustBeExecutable",
        "forbiddenWorkflowRootGuesses",
        "hookBinding",
        "hookManifest",
    ];
    let rel = "plugins/loom/adapters/roots/codex-skill-source-v1.json";
    for field in fields {
        let dir = make_metadata_root();
        mutate_json(dir.path(), rel, |v| {
            v.as_object_mut().unwrap().remove(field);
        });
        let out = metadata(dir.path());
        assert_ne!(
            out.status, 0,
            "expected failure omitting {field}: {}",
            out.combined
        );
        assert!(
            out.combined.contains(&format!("{rel}: schema ")),
            "unexpected output omitting {field}:\n{}",
            out.combined
        );
    }
}

#[test]
fn installed_root_constants_reject_false_or_substituted_declarations_independently() {
    let claude = "plugins/loom/adapters/roots/claude-plugin-root-v1.json";
    let codex = "plugins/loom/adapters/roots/codex-skill-source-v1.json";
    type JsonMutator = fn(&mut Value);
    let cases: &[(&str, JsonMutator)] = &[
        (claude, |v| v["inputMustBeAbsolute"] = json!(false)),
        (claude, |v| v["manifest"] = json!("other.json")),
        (claude, |v| v["allowedHelpers"] = json!(["other"])),
        (claude, |v| v["allowedHelpers"] = json!(["loom-coord"])),
        (codex, |v| {
            v["allowedHelpers"] = json!([
                "loom-doctor",
                "loom-eval-workspace",
                "loom-review",
                "loom-verify-identity",
                "loom-coord"
            ])
        }),
        (codex, |v| v["skillSuffix"] = json!("SKILL.md")),
        (codex, |v| v["pluginRootAscent"] = json!("..")),
        (codex, |v| v["skillIdentitySource"] = json!("directory")),
        (codex, |v| v["helperDirectory"] = json!("../bin")),
    ];
    for (relative, mutator) in cases {
        let dir = make_metadata_root();
        mutate_json(dir.path(), relative, *mutator);
        let out = metadata(dir.path());
        assert_ne!(
            out.status, 0,
            "expected failure for {relative}: {}",
            out.combined
        );
        assert!(
            out.combined.contains(&format!("{relative}: schema ")),
            "unexpected output for {relative}:\n{}",
            out.combined
        );
    }
}

#[test]
fn catalog_shaped_tracked_json_is_rejected_outside_exact_live_and_release_fixture_paths() {
    let cases = [
        (
            ".claude-plugin/marketplace.json",
            "plugins/loom/catalog-copy.json",
        ),
        (
            ".agents/plugins/marketplace.json",
            "plugins/loom/adapters/fixtures/v0.2.0/metadata/codex-marketplace-copy.json",
        ),
    ];
    for (source, destination) in cases {
        let dir = make_metadata_root();
        fs::copy(dir.path().join(source), dir.path().join(destination)).expect("copy catalog");
        let out = metadata(dir.path());
        assert_ne!(
            out.status, 0,
            "expected failure for {destination}: {}",
            out.combined
        );
        let expected = format!(
            "{destination}: catalog-shaped JSON is not at an authorized live or release-fixture path"
        );
        assert!(
            out.combined.contains(&expected),
            "missing '{expected}' in:\n{}",
            out.combined
        );
    }
}

#[test]
fn null_false_zero_and_empty_string_receive_schema_diagnostics_as_metadata_values() {
    let cases = [
        ("plugins/loom/.claude-plugin/plugin.json", "null"),
        (".claude-plugin/marketplace.json", "false"),
        ("plugins/loom/.codex-plugin/plugin.json", "0"),
        (".agents/plugins/marketplace.json", "\"\""),
        ("plugins/loom/adapters/compatibility/v0.2.0.json", "null"),
        (
            "plugins/loom/adapters/roots/claude-plugin-root-v1.json",
            "false",
        ),
        (
            "plugins/loom/adapters/roots/codex-skill-source-v1.json",
            "0",
        ),
        (
            "plugins/loom/adapters/fixtures/v0.2.0/metadata/compatibility.json",
            "\"\"",
        ),
    ];
    for (relative, value) in cases {
        let dir = make_metadata_root();
        put(dir.path(), relative, &format!("{value}\n"));
        let out = metadata(dir.path());
        assert_ne!(
            out.status, 0,
            "expected failure for {relative}: {}",
            out.combined
        );
        let expected = format!("{relative}: schema / must be object");
        assert!(
            out.combined.contains(&expected),
            "missing '{expected}' in:\n{}",
            out.combined
        );
    }
}

#[test]
fn null_false_zero_and_empty_string_receive_deterministic_referenced_schema_diagnostics() {
    for (value, expected_type) in [
        ("null", "null"),
        ("false", "boolean"),
        ("0", "number"),
        ("\"\"", "string"),
    ] {
        let dir = make_metadata_root();
        put(
            dir.path(),
            "scripts/schemas/codex-plugin-0.144.6.schema.json",
            &format!("{value}\n"),
        );
        let out = metadata(dir.path());
        assert_ne!(
            out.status, 0,
            "expected failure for {value}: {}",
            out.combined
        );
        let expected = format!(
            "scripts/schemas/codex-plugin-0.144.6.schema.json: invalid JSON Schema: expected object, got {expected_type}"
        );
        assert!(
            out.combined.contains(&expected),
            "missing '{expected}' in:\n{}",
            out.combined
        );
        assert!(
            !out.combined.contains("product name, exact SemVer"),
            "semantic check should not run on invalid schema:\n{}",
            out.combined
        );
    }
}

#[test]
fn catalog_source_escape_fails() {
    let dir = make_metadata_root();
    mutate_json(dir.path(), ".agents/plugins/marketplace.json", |v| {
        v["plugins"][0]["source"] = json!("../outside");
    });
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined.contains(
            ".agents/plugins/marketplace.json: schema /plugins/0/source must be equal to constant"
        ),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn catalog_symlink_and_different_physical_root_fail() {
    let dir = make_metadata_root();
    fs::rename(
        dir.path().join("plugins/loom"),
        dir.path().join("plugins/real-loom"),
    )
    .expect("rename plugins/loom");
    symlink("/tmp", dir.path().join("plugins/loom")).expect("symlink plugins/loom");
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("unsafe path contains symlink: plugins/loom"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn catalog_source_resolving_to_different_physical_plugin_root_fails() {
    let dir = make_metadata_root();
    common::copy_dir_all(
        &dir.path().join("plugins/loom"),
        &dir.path().join("plugins/other"),
    );
    mutate_json(dir.path(), ".agents/plugins/marketplace.json", |v| {
        v["plugins"][0]["source"] = json!("./plugins/other");
    });
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined.contains(
            ".agents/plugins/marketplace.json: schema /plugins/0/source must be equal to constant"
        ),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn duplicate_catalog_names_fail_independently() {
    let dir = make_metadata_root();
    mutate_json(dir.path(), ".agents/plugins/marketplace.json", |v| {
        let first = v["plugins"][0].clone();
        v["plugins"].as_array_mut().unwrap().push(first);
    });
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined.contains(
            ".agents/plugins/marketplace.json: schema /plugins must NOT have more than 1 items"
        ),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn duplicate_component_names_fail_independently() {
    let dir = make_metadata_root();
    fs::copy(
        dir.path().join("plugins/loom/agents/developer.md"),
        dir.path().join("plugins/loom/agents/developer-copy.md"),
    )
    .expect("copy developer agent");
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined.contains("duplicate agent name"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn manifest_product_name_drift_fails_independently() {
    let dir = make_metadata_root();
    mutate_json(dir.path(), "plugins/loom/.codex-plugin/plugin.json", |v| {
        v["name"] = json!("other");
    });
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined.contains(
            "plugins/loom/.codex-plugin/plugin.json: schema /name must be equal to constant"
        ),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn manifest_exact_semver_drift_fails_independently() {
    let dir = make_metadata_root();
    mutate_json(dir.path(), "plugins/loom/.codex-plugin/plugin.json", |v| {
        v["version"] = json!("0.2.1");
    });
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("plugin.json: schema /version must be equal to one of the allowed values"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn manifest_shared_identity_drift_fails_independently() {
    let dir = make_metadata_root();
    mutate_json(dir.path(), "plugins/loom/.codex-plugin/plugin.json", |v| {
        v["description"] = json!("different but schema-valid");
    });
    fs::copy(
        dir.path().join("plugins/loom/.codex-plugin/plugin.json"),
        dir.path()
            .join("plugins/loom/adapters/fixtures/v0.2.0/metadata/codex-manifest.json"),
    )
    .expect("sync v0.2.0 fixture");
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("manifest identity differs from Claude manifest"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn catalog_product_name_drift_fails_independently() {
    let dir = make_metadata_root();
    mutate_json(dir.path(), ".agents/plugins/marketplace.json", |v| {
        v["name"] = json!("other");
    });
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains(".agents/plugins/marketplace.json: schema /name must be equal to constant"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn catalog_source_identity_drift_fails_independently() {
    let dir = make_metadata_root();
    mutate_json(dir.path(), ".agents/plugins/marketplace.json", |v| {
        v["plugins"][0]["source"] = json!("./plugins/other");
    });
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined.contains(
            ".agents/plugins/marketplace.json: schema /plugins/0/source must be equal to constant"
        ),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn catalog_release_provenance_drift_fails_independently() {
    let dir = make_metadata_root();
    mutate_json(dir.path(), ".claude-plugin/marketplace.json", |v| {
        v["plugins"][0]["version"] = json!("0.2.1");
    });
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains(".claude-plugin/marketplace.json: schema /plugins/0/version must be equal to one of the allowed values"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn client_floor_drift_fails_independently() {
    let dir = make_metadata_root();
    mutate_json(
        dir.path(),
        "plugins/loom/adapters/compatibility/v0.2.0.json",
        |v| {
            v["clientFloors"]["codex"] = json!("0.144.7");
        },
    );
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined.contains(
            "compatibility/v0.2.0.json: schema /clientFloors/codex must be equal to constant"
        ),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn profile_mapping_drift_fails_independently() {
    let dir = make_metadata_root();
    mutate_json(
        dir.path(),
        "plugins/loom/adapters/compatibility/v0.2.0.json",
        |v| {
            v["profiles"][0]["claude"]["selector"] = json!("opus");
        },
    );
    fs::copy(
        dir.path()
            .join("plugins/loom/adapters/compatibility/v0.2.0.json"),
        dir.path()
            .join("plugins/loom/adapters/fixtures/v0.2.0/metadata/compatibility.json"),
    )
    .expect("sync v0.2.0 compatibility fixture");
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined.contains("profile mapping drift"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn matrix_schema_version_drift_fails_independently() {
    let dir = make_metadata_root();
    mutate_json(
        dir.path(),
        "plugins/loom/adapters/compatibility/v0.2.0.json",
        |v| {
            v["schema"] = json!("loom-compatibility-matrix/v2");
        },
    );
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("compatibility/v0.2.0.json: schema /schema must be equal to constant"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn duplicate_root_binding_id_fails_exact_pair_enforcement() {
    let dir = make_metadata_root();
    mutate_json(
        dir.path(),
        "plugins/loom/adapters/compatibility/v0.2.0.json",
        |v| {
            v["rootBindings"][1]["id"] = json!("claude-plugin-root/v1");
        },
    );
    fs::copy(
        dir.path()
            .join("plugins/loom/adapters/compatibility/v0.2.0.json"),
        dir.path()
            .join("plugins/loom/adapters/fixtures/v0.2.0/metadata/compatibility.json"),
    )
    .expect("sync v0.2.0 compatibility fixture");
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined.contains("root binding ID/path pair drift"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn swapped_root_binding_id_and_path_fails_exact_pair_enforcement() {
    let dir = make_metadata_root();
    mutate_json(
        dir.path(),
        "plugins/loom/adapters/compatibility/v0.2.0.json",
        |v| {
            let p0 = v["rootBindings"][0]["path"].clone();
            let p1 = v["rootBindings"][1]["path"].clone();
            v["rootBindings"] = json!([
                { "id": "codex-skill-source/v1", "path": p0 },
                { "id": "claude-plugin-root/v1", "path": p1 },
            ]);
        },
    );
    fs::copy(
        dir.path()
            .join("plugins/loom/adapters/compatibility/v0.2.0.json"),
        dir.path()
            .join("plugins/loom/adapters/fixtures/v0.2.0/metadata/compatibility.json"),
    )
    .expect("sync v0.2.0 compatibility fixture");
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined.contains("root binding ID/path pair drift"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn alternate_same_schema_root_binding_path_fails_exact_pair_enforcement() {
    let dir = make_metadata_root();
    fs::copy(
        dir.path()
            .join("plugins/loom/adapters/roots/claude-plugin-root-v1.json"),
        dir.path()
            .join("plugins/loom/adapters/roots/alternate.json"),
    )
    .expect("copy alternate root binding");
    mutate_json(
        dir.path(),
        "plugins/loom/adapters/compatibility/v0.2.0.json",
        |v| {
            v["rootBindings"][0]["path"] = json!("plugins/loom/adapters/roots/alternate.json");
        },
    );
    fs::copy(
        dir.path()
            .join("plugins/loom/adapters/compatibility/v0.2.0.json"),
        dir.path()
            .join("plugins/loom/adapters/fixtures/v0.2.0/metadata/compatibility.json"),
    )
    .expect("sync v0.2.0 compatibility fixture");
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined.contains("root binding ID/path pair drift"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn root_binding_identity_drift_fails_independently() {
    let dir = make_metadata_root();
    mutate_json(
        dir.path(),
        "plugins/loom/adapters/roots/codex-skill-source-v1.json",
        |v| {
            v["expectedVersion"] = json!("0.2.1");
        },
    );
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined.contains(
            "codex-skill-source-v1.json: schema /expectedVersion must be equal to constant"
        ),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn command_adapter_pointing_at_deleted_shared_workflow_skill_fails_closed() {
    let dir = make_metadata_root();
    fs::remove_dir_all(dir.path().join("plugins/loom/skills/loom-run"))
        .expect("remove skills/loom-run");
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined.contains(
            "plugins/loom/commands/run.md: thin adapter routes to a shared canonical body that does not exist: skills/loom-run/SKILL.md"
        ),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn agent_adapter_pointing_at_deleted_shared_role_contract_fails_closed() {
    let dir = make_metadata_root();
    fs::remove_file(dir.path().join("plugins/loom/roles/researcher.md"))
        .expect("remove roles/researcher.md");
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined.contains(
            "plugins/loom/agents/researcher.md: thin adapter routes to a shared canonical body that does not exist: roles/researcher.md"
        ),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn second_client_specific_hook_manifest_fails_closed() {
    let dir = make_metadata_root();
    put(dir.path(), "plugins/loom/hooks/codex-hooks.json", "{}");
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined.contains(
            "plugins/loom/hooks/hooks.json: expected exactly one shared hook manifest, found: plugins/loom/hooks/codex-hooks.json, plugins/loom/hooks/hooks.json"
        ),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn missing_client_manifest_reference_fails_independently() {
    let dir = make_metadata_root();
    fs::remove_file(dir.path().join("plugins/loom/.codex-plugin/plugin.json"))
        .expect("remove codex plugin.json");
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("plugins/loom/.codex-plugin/plugin.json: required file is missing"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn missing_matrix_root_reference_fails_independently() {
    let dir = make_metadata_root();
    fs::remove_file(
        dir.path()
            .join("plugins/loom/adapters/roots/claude-plugin-root-v1.json"),
    )
    .expect("remove claude root binding");
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("claude-plugin-root-v1.json: required file is missing"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn missing_referenced_schema_fails_independently() {
    let dir = make_metadata_root();
    fs::remove_file(
        dir.path()
            .join("scripts/schemas/codex-plugin-0.144.6.schema.json"),
    )
    .expect("remove codex plugin schema");
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("schema reference is missing or unsafe: scripts/schemas/codex-plugin-0.144.6.schema.json"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn release_fixture_drift_fails_independently() {
    let dir = make_metadata_root();
    mutate_json(
        dir.path(),
        "plugins/loom/adapters/fixtures/v0.4.0/metadata/claude-manifest.json",
        |v| {
            v["description"] = json!("fixture drift");
        },
    );
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("claude-manifest.json: release fixture differs"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn release_fixture_equality_ignores_object_member_order() {
    let dir = make_metadata_root();
    let target = dir.path().join("plugins/loom/.codex-plugin/plugin.json");
    let raw = fs::read_to_string(&target).expect("read codex plugin.json");
    let val: Value = serde_json::from_str(&raw).expect("parse codex plugin.json");
    let obj = val.as_object().expect("JSON object");
    let entries: Vec<String> = obj
        .iter()
        .rev()
        .map(|(k, v)| {
            format!(
                "{}:{}",
                serde_json::to_string(k).expect("key"),
                serde_json::to_string(v).expect("val")
            )
        })
        .collect();
    common::write_file(&target, &format!("{{{}}}\n", entries.join(",")));
    let out = metadata(dir.path());
    assert_eq!(out.status, 0, "expected pass: {}", out.combined);
}

#[test]
fn release_fixture_equality_preserves_array_order() {
    let dir = make_metadata_root();
    mutate_json(
        dir.path(),
        "plugins/loom/adapters/fixtures/v0.4.0/metadata/compatibility.json",
        |v| {
            v["workflows"].as_array_mut().unwrap().reverse();
        },
    );
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("compatibility.json: release fixture differs"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn schema_valid_manifest_homepage_drift_fails_shared_identity() {
    let dir = make_metadata_root();
    mutate_json(dir.path(), "plugins/loom/.codex-plugin/plugin.json", |v| {
        v["homepage"] = json!("https://example.com/loom");
    });
    fs::copy(
        dir.path().join("plugins/loom/.codex-plugin/plugin.json"),
        dir.path()
            .join("plugins/loom/adapters/fixtures/v0.2.0/metadata/codex-manifest.json"),
    )
    .expect("sync v0.2.0 codex-manifest fixture");
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined.contains(
            "plugins/loom/.codex-plugin/plugin.json: manifest identity differs from Claude manifest"
        ),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn schema_invalid_metadata_path_stops_before_outside_semantic_reads() {
    let dir = make_metadata_root();
    let outside = make_outside_root();
    let sentinel = outside.path().join("outside-sentinel.json");
    common::write_file(&sentinel, "DO_NOT_DISCLOSE\n");
    mutate_json(
        dir.path(),
        "plugins/loom/adapters/compatibility/v0.2.0.json",
        |v| {
            v["rootBindings"][0]["path"] = json!("../../outside-sentinel.json");
        },
    );
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("compatibility/v0.2.0.json: schema /rootBindings/0/path must match pattern"),
        "unexpected output: {}",
        out.combined
    );
    assert!(
        !out.combined.contains("DO_NOT_DISCLOSE"),
        "outside sentinel leaked:\n{}",
        out.combined
    );
}

#[test]
fn outside_root_sentinels_use_unique_cleanup_owned_directories() {
    let first = make_outside_root();
    let second = make_outside_root();
    assert_ne!(first.path(), second.path());
    let first_sentinel = first.path().join("sentinel");
    let second_sentinel = second.path().join("sentinel");
    thread::scope(|s| {
        s.spawn(|| common::write_file(&first_sentinel, "first\n"));
        s.spawn(|| common::write_file(&second_sentinel, "second\n"));
    });
    assert_eq!(fs::read_to_string(&first_sentinel).unwrap(), "first\n");
    assert_eq!(fs::read_to_string(&second_sentinel).unwrap(), "second\n");
}

#[test]
fn json_symlink_is_rejected_before_parsing_outside_content() {
    let dir = make_metadata_root();
    let outside = make_outside_root();
    let sentinel = outside.path().join("json-sentinel");
    common::write_file(&sentinel, "DO_NOT_DISCLOSE\n");
    let target = dir.path().join("plugins/loom/.claude-plugin/plugin.json");
    fs::remove_file(&target).expect("remove plugin.json");
    symlink(&sentinel, &target).expect("symlink plugin.json");
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("plugin.json: unsafe path contains symlink"),
        "unexpected output: {}",
        out.combined
    );
    assert!(!out.combined.contains("DO_NOT_DISCLOSE"));
}

#[test]
fn frontmatter_symlink_is_rejected_before_reading_outside_content() {
    let dir = make_metadata_root();
    let outside = make_outside_root();
    let sentinel = outside.path().join("frontmatter-sentinel");
    common::write_file(&sentinel, "DO_NOT_DISCLOSE\n");
    let target = dir.path().join("plugins/loom/commands/run.md");
    fs::remove_file(&target).expect("remove commands/run.md");
    symlink(&sentinel, &target).expect("symlink commands/run.md");
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("commands/run.md: unsafe path contains symlink"),
        "unexpected output: {}",
        out.combined
    );
    assert!(!out.combined.contains("DO_NOT_DISCLOSE"));
}

#[test]
fn schema_symlink_is_rejected_before_reading_outside_content() {
    let dir = make_metadata_root();
    let outside = make_outside_root();
    let sentinel = outside.path().join("schema-sentinel");
    common::write_file(&sentinel, "DO_NOT_DISCLOSE\n");
    let target = dir
        .path()
        .join("scripts/schemas/command-frontmatter-v1.schema.json");
    fs::remove_file(&target).expect("remove schema");
    symlink(&sentinel, &target).expect("symlink schema");
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("command-frontmatter-v1.schema.json: unsafe path contains symlink"),
        "unexpected output: {}",
        out.combined
    );
    assert!(!out.combined.contains("DO_NOT_DISCLOSE"));
}

#[test]
fn release_fixture_symlink_is_rejected_before_reading_outside_content() {
    let dir = make_metadata_root();
    let outside = make_outside_root();
    let sentinel = outside.path().join("fixture-sentinel");
    common::write_file(&sentinel, "DO_NOT_DISCLOSE\n");
    let fixture = dir
        .path()
        .join("plugins/loom/adapters/fixtures/v0.2.0/metadata/claude-manifest.json");
    fs::remove_file(&fixture).expect("remove fixture");
    symlink(&sentinel, &fixture).expect("symlink fixture");
    let out = metadata(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("claude-manifest.json: unsafe path contains symlink"),
        "unexpected output: {}",
        out.combined
    );
    assert!(!out.combined.contains("DO_NOT_DISCLOSE"));
}

#[test]
fn real_tree_metadata_passes_while_inert_seeds_remain_tracked() {
    let repo_s = common::repo_root().to_string_lossy().into_owned();
    let out = common::run_loom(
        &["validate", "--root", &repo_s, "--metadata"],
        None,
        &[],
        None,
    );
    assert_eq!(out.status, 0, "expected pass: {}", out.combined);
}

#[test]
fn forced_real_tree_validator_failure_leaves_checkout_intact() {
    let dir = TempDir::new("forced-validator");
    let fake_validator = dir.path().join("fail-validator");
    common::write_executable(&fake_validator, "#!/bin/sh\nexit 19\n");

    let repo = common::repo_root();
    let repo_s = repo.to_string_lossy().into_owned();
    let before = common::sha256_file(&repo.join("CLAUDE.md"));
    let out = common::run_cmd(
        &fake_validator,
        &["--root", &repo_s, "--metadata"],
        None,
        &[],
        None,
    );
    assert_eq!(out.status, 19);
    assert!(
        repo.join(".git").exists() || common::git(&repo, &["rev-parse", "--git-dir"]).status == 0
    );
    let after = common::sha256_file(&repo.join("CLAUDE.md"));
    assert_eq!(after, before);
}

// ---- Relative-link & allowlist validation (lines 853-995) ----

#[test]
fn valid_relative_targets_and_local_and_cross_file_fragments_pass() {
    let dir = make_link_root();
    put(
        dir.path(),
        "docs/main.md",
        "# Alpha\n[local](#alpha)\n[cross](other.md#beta)\n",
    );
    put(dir.path(), "docs/other.md", "# Beta\n");
    let out = links(dir.path());
    assert_eq!(out.status, 0, "expected pass: {}", out.combined);
}

#[test]
fn rendered_inline_heading_text_and_duplicate_github_suffixes_pass() {
    let dir = make_link_root();
    put(
        dir.path(),
        "docs/main.md",
        "# [Foo](target.md) and *Bar* `Baz`\n# Repeat\n# Repeat\n[inline](#foo-and-bar-baz)\n[duplicate](#repeat-1)\n",
    );
    put(dir.path(), "docs/target.md", "# Target\n");
    let out = links(dir.path());
    assert_eq!(out.status, 0, "expected pass: {}", out.combined);
}

#[test]
fn encoded_spaces_unicode_paths_and_unicode_fragments_pass() {
    let dir = make_link_root();
    put(
        dir.path(),
        "docs/main.md",
        "[encoded](caf%C3%A9%20file.md#%C3%BCber-caf%C3%A9)\n",
    );
    put(dir.path(), "docs/café file.md", "# Über Café\n");
    let out = links(dir.path());
    assert_eq!(out.status, 0, "expected pass: {}", out.combined);
}

#[test]
fn malformed_percent_encoding_fails_with_source_and_exact_target() {
    let dir = make_link_root();
    put(dir.path(), "docs/main.md", "[bad](other%ZZ.md#x)\n");
    let out = links(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("docs/main.md: malformed percent encoding in link: other%ZZ.md#x"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn encoded_traversal_cannot_escape_the_repository() {
    let dir = make_link_root();
    put(
        dir.path(),
        "docs/main.md",
        "[bad](%2e%2e/%2e%2e/outside.md)\n",
    );
    let out = links(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("missing or unsafe relative-link target"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn markdown_source_symlink_is_rejected_before_reading_outside_content() {
    let dir = make_link_root();
    let outside = make_outside_root();
    let sentinel = outside.path().join("markdown-source-sentinel");
    common::write_file(&sentinel, "DO_NOT_DISCLOSE\n");
    symlink(&sentinel, dir.path().join("docs/source.md")).expect("symlink source.md");
    let out = links(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("docs/source.md: unsafe path contains symlink"),
        "unexpected output: {}",
        out.combined
    );
    assert!(!out.combined.contains("DO_NOT_DISCLOSE"));
}

#[test]
fn markdown_target_symlink_is_rejected_before_reading_outside_content() {
    let dir = make_link_root();
    let outside = make_outside_root();
    let sentinel = outside.path().join("markdown-target-sentinel");
    common::write_file(&sentinel, "DO_NOT_DISCLOSE\n");
    put(dir.path(), "docs/source.md", "[target](target.md#secret)\n");
    symlink(&sentinel, dir.path().join("docs/target.md")).expect("symlink target.md");
    let out = links(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("docs/target.md: unsafe path contains symlink"),
        "missing target symlink diagnostic: {}",
        out.combined
    );
    assert!(
        out.combined
            .contains("docs/source.md: missing or unsafe relative-link target: target.md#secret"),
        "missing source link diagnostic: {}",
        out.combined
    );
    assert!(!out.combined.contains("DO_NOT_DISCLOSE"));
}

#[test]
fn allowlist_symlink_is_rejected_before_reading_outside_content() {
    let dir = make_link_root();
    let outside = make_outside_root();
    let sentinel = outside.path().join("allowlist-sentinel");
    common::write_file(&sentinel, "DO_NOT_DISCLOSE\n");
    let allowlist = dir
        .path()
        .join("scripts/validation/relative-link-allowlist.txt");
    fs::remove_file(&allowlist).expect("remove allowlist");
    symlink(&sentinel, &allowlist).expect("symlink allowlist");
    let out = links(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("relative-link-allowlist.txt: unsafe path contains symlink"),
        "unexpected output: {}",
        out.combined
    );
    assert!(!out.combined.contains("DO_NOT_DISCLOSE"));
}

#[test]
fn missing_targets_and_fragments_name_source_and_target() {
    let dir = make_link_root();
    put(
        dir.path(),
        "docs/main.md",
        "# Alpha\n[missing](nope.md)\n[fragment](#nope)\n",
    );
    let out = links(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined.contains("docs/main.md: missing") && out.combined.contains("nope.md"),
        "missing target diagnostic: {}",
        out.combined
    );
    assert!(
        out.combined
            .contains("docs/main.md: missing Markdown fragment: #nope"),
        "missing fragment diagnostic: {}",
        out.combined
    );
}

#[test]
fn only_exact_historical_trees_are_excluded() {
    let dir = make_link_root();
    put(dir.path(), ".docs/evaluations/old.md", "[x](missing.md)\n");
    put(
        dir.path(),
        ".docs/slice-plans/archive/old.md",
        "[x](missing.md)\n",
    );
    put(
        dir.path(),
        ".docs/evaluations-copy/live.md",
        "[x](missing.md)\n",
    );
    let out = links(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(out.combined.contains("evaluations-copy/live.md"));
    assert!(!out.combined.contains("evaluations/old.md"));
    assert!(!out.combined.contains("archive/old.md"));
}

#[test]
fn malformed_duplicate_and_stale_allowlist_records_fail() {
    let dir = make_link_root();
    put(dir.path(), "docs/main.md", "[x](missing.md)\n");
    put(
        dir.path(),
        "scripts/validation/relative-link-allowlist.txt",
        "bad\ndocs/main.md\tmissing.md\treason\ndocs/main.md\tmissing.md\tagain\ndocs/main.md\tother.md\tstale\n",
    );
    let out = links(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(out.combined.contains("malformed allowlist"));
    assert!(out.combined.contains("duplicate allowlist"));
    assert!(out.combined.contains("stale allowlist"));
}

#[test]
fn live_allowlist_entry_with_empty_reason_is_rejected_and_does_not_suppress_link() {
    let dir = make_link_root();
    put(dir.path(), "docs/main.md", "[live](missing.md)\n");
    put(
        dir.path(),
        "scripts/validation/relative-link-allowlist.txt",
        "docs/main.md\tmissing.md\t\n",
    );
    let out = links(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(out.combined.contains("malformed allowlist record"));
    assert!(
        out.combined
            .contains("docs/main.md: missing or unsafe relative-link target: missing.md"),
        "unexpected output: {}",
        out.combined
    );
}

#[test]
fn one_exact_live_broken_link_is_allowlisted_but_code_block_pseudo_link_is_stale() {
    let dir = make_link_root();
    put(
        dir.path(),
        "docs/main.md",
        "[live](missing.md)\n```\n[pseudo](fake.md)\n```\n",
    );
    put(
        dir.path(),
        "scripts/validation/relative-link-allowlist.txt",
        "docs/main.md\tmissing.md\tupstream historical pointer\ndocs/main.md\tfake.md\tcode is not a link\n",
    );
    let out = links(dir.path());
    assert_ne!(out.status, 0, "expected failure: {}", out.combined);
    assert!(
        out.combined
            .contains("stale allowlist record: docs/main.md\tfake.md"),
        "unexpected output: {}",
        out.combined
    );
    assert!(
        !out.combined
            .contains("stale allowlist record: docs/main.md\tmissing.md")
    );
}

#[test]
fn one_exact_live_allowlist_entry_passes_and_suppresses_broken_link_diagnostic() {
    let dir = make_link_root();
    put(dir.path(), "docs/main.md", "[live](missing.md)\n");
    put(
        dir.path(),
        "scripts/validation/relative-link-allowlist.txt",
        "docs/main.md\tmissing.md\tupstream historical pointer\n",
    );
    let out = links(dir.path());
    assert_eq!(out.status, 0, "expected pass: {}", out.combined);
    assert!(out.stdout.contains("Repository links validation passed"));
    assert!(
        !out.combined
            .contains("missing or unsafe relative-link target")
    );
    assert!(!out.combined.contains("stale allowlist record"));
}

// ---- Packaging validation (--all) (lines 1607-1724) ----

#[test]
fn packaging_conforming_license_and_changelog_pass() {
    let dir = make_docs_root();
    let out = packaging_all(dir.path());
    assert_eq!(out.status, 0, "expected pass: {}", out.combined);
}

#[test]
fn packaging_missing_license_and_changelog_are_reported() {
    let dir = make_docs_root();
    fs::remove_file(dir.path().join("LICENSE")).expect("remove LICENSE");
    let out1 = packaging_all(dir.path());
    assert_eq!(out1.status, 1, "expected exit 1: {}", out1.combined);
    assert!(out1.combined.contains("LICENSE:"), "{}", out1.combined);

    fs::copy(
        common::repo_root().join("LICENSE"),
        dir.path().join("LICENSE"),
    )
    .expect("restore LICENSE");
    put(
        dir.path(),
        "CHANGELOG.md",
        "# Changelog\n\n## [0.2.0]\n\n- Fixture change.\n",
    );
    fs::remove_file(dir.path().join("CHANGELOG.md")).expect("remove CHANGELOG.md");
    let out2 = packaging_all(dir.path());
    assert_eq!(out2.status, 1, "expected exit 1: {}", out2.combined);
    assert!(out2.combined.contains("CHANGELOG.md:"), "{}", out2.combined);
}

#[test]
fn packaging_altered_mit_text_or_copyright_is_reported() {
    let dir = make_docs_root();
    edit_file(dir.path(), "LICENSE", |t| {
        t.replace("Craig Pfeiffer", "Someone Else")
    });
    let out1 = packaging_all(dir.path());
    assert_eq!(out1.status, 1, "expected exit 1: {}", out1.combined);
    assert!(
        out1.combined.contains("LICENSE: must exactly match"),
        "{}",
        out1.combined
    );

    fs::copy(
        common::repo_root().join("LICENSE"),
        dir.path().join("LICENSE"),
    )
    .expect("restore LICENSE");
    put(
        dir.path(),
        "CHANGELOG.md",
        "# Changelog\n\n## [0.2.0]\n\n- Fixture change.\n",
    );
    edit_file(dir.path(), "LICENSE", |t| {
        t.replace("WITHOUT WARRANTY", "WITH WARRANTY")
    });
    let out2 = packaging_all(dir.path());
    assert_eq!(out2.status, 1, "expected exit 1: {}", out2.combined);
    assert!(
        out2.combined.contains("LICENSE: must exactly match"),
        "{}",
        out2.combined
    );
}

#[test]
fn packaging_absent_or_duplicate_version_heading_is_reported() {
    let dir = make_docs_root();
    put(
        dir.path(),
        "CHANGELOG.md",
        "# Changelog\n\n## [0.1.0]\n\n- Old.\n",
    );
    let out1 = packaging_all(dir.path());
    assert_eq!(out1.status, 1, "expected exit 1: {}", out1.combined);
    assert!(
        out1.combined
            .contains("CHANGELOG.md: must contain exactly one '## [0.2.0]' heading (found 0)"),
        "{}",
        out1.combined
    );

    put(
        dir.path(),
        "CHANGELOG.md",
        "## [0.2.0]\n\n- A.\n\n## [0.2.0]\n\n- B.\n",
    );
    let out2 = packaging_all(dir.path());
    assert_eq!(out2.status, 1, "expected exit 1: {}", out2.combined);
    assert!(out2.combined.contains("(found 2)"), "{}", out2.combined);
}

#[test]
fn packaging_empty_or_whitespace_only_version_section_is_reported() {
    let dir = make_docs_root();
    put(
        dir.path(),
        "CHANGELOG.md",
        "## [0.2.0]\n\nProse only.\n\n## [0.1.0]\n\n- Old item.\n",
    );
    let out1 = packaging_all(dir.path());
    assert_eq!(out1.status, 1, "expected exit 1: {}", out1.combined);
    assert!(
        out1.combined
            .contains("at least one nonblank Markdown list item"),
        "{}",
        out1.combined
    );

    put(dir.path(), "CHANGELOG.md", "## [0.2.0]\n\n-   \n");
    let out2 = packaging_all(dir.path());
    assert_eq!(out2.status, 1, "expected exit 1: {}", out2.combined);
    assert!(
        out2.combined
            .contains("at least one nonblank Markdown list item"),
        "{}",
        out2.combined
    );
}

#[test]
fn packaging_fenced_list_markers_do_not_satisfy_the_release_list_requirement() {
    let dir = make_docs_root();
    put(
        dir.path(),
        "CHANGELOG.md",
        "## [0.2.0]\n\n```\n- example\n```\n\n## [0.1.0]\n\n- Old.\n",
    );
    let out = packaging_all(dir.path());
    assert_eq!(out.status, 1, "expected exit 1: {}", out.combined);
    assert!(
        out.combined
            .contains("at least one nonblank Markdown list item"),
        "{}",
        out.combined
    );
}

#[test]
fn packaging_fenced_level_two_heading_does_not_end_the_version_section() {
    let dir = make_docs_root();
    put(
        dir.path(),
        "CHANGELOG.md",
        "## [0.2.0]\n\n~~~\n## Example\n~~~\n\n- Real item.\n\n## [0.1.0]\n\n- Old.\n",
    );
    let out = packaging_all(dir.path());
    assert_eq!(out.status, 0, "expected pass: {}", out.combined);
}

#[test]
fn packaging_mismatched_fence_characters_stay_fenced_content() {
    let dir = make_docs_root();
    put(
        dir.path(),
        "CHANGELOG.md",
        "## [0.2.0]\n\n```\n~~~\n- example\n```\n\n## [0.1.0]\n\n- Old.\n",
    );
    let out1 = packaging_all(dir.path());
    assert_eq!(out1.status, 1, "expected exit 1: {}", out1.combined);
    assert!(
        out1.combined
            .contains("at least one nonblank Markdown list item"),
        "{}",
        out1.combined
    );

    put(
        dir.path(),
        "CHANGELOG.md",
        "## [0.2.0]\n\n~~~\n```\n## Example\n~~~\n\n- Real item.\n\n## [0.1.0]\n\n- Old.\n",
    );
    let out2 = packaging_all(dir.path());
    assert_eq!(out2.status, 0, "expected pass: {}", out2.combined);
}

#[test]
fn packaging_shorter_closing_fence_does_not_close_the_block() {
    let dir = make_docs_root();
    put(
        dir.path(),
        "CHANGELOG.md",
        "## [0.2.0]\n\n````\n```\n- example\n````\n\n## [0.1.0]\n\n- Old.\n",
    );
    let out = packaging_all(dir.path());
    assert_eq!(out.status, 1, "expected exit 1: {}", out.combined);
    assert!(
        out.combined
            .contains("at least one nonblank Markdown list item"),
        "{}",
        out.combined
    );
}

#[test]
fn packaging_matching_or_longer_closing_fence_closes_the_block() {
    let dir = make_docs_root();
    put(
        dir.path(),
        "CHANGELOG.md",
        "## [0.2.0]\n\n```\n- example\n```\n\n- Real item.\n\n## [0.1.0]\n\n- Old.\n",
    );
    let out1 = packaging_all(dir.path());
    assert_eq!(out1.status, 0, "expected pass: {}", out1.combined);

    put(
        dir.path(),
        "CHANGELOG.md",
        "## [0.2.0]\n\n```\n- example\n`````\n\n- Real item.\n\n## [0.1.0]\n\n- Old.\n",
    );
    let out2 = packaging_all(dir.path());
    assert_eq!(out2.status, 0, "expected pass: {}", out2.combined);
}

#[test]
fn packaging_metadata_and_links_modes_do_not_require_license_or_changelog() {
    let dir = make_docs_root();
    let rm = fixture_git(dir.path(), &["rm", "-q", "LICENSE", "CHANGELOG.md"]);
    assert_eq!(rm.status, 0, "git rm failed: {}", rm.combined);
    fixture_commit(dir.path(), "drop packaging files");

    let meta_out = metadata(dir.path());
    assert_eq!(meta_out.status, 0, "metadata failed: {}", meta_out.combined);

    let links_out = links(dir.path());
    assert_eq!(links_out.status, 0, "links failed: {}", links_out.combined);
}

// ---- Instruction adapter validation (--all) (lines 1725-1811) ----

#[test]
fn instruction_adapters_matching_digest_hash_and_shared_lines_pass() {
    let dir = make_docs_root();
    put_instruction_fixture(dir.path());
    let out = docs_all(dir.path());
    assert_eq!(out.status, 0, "expected pass: {}", out.combined);
}

#[test]
fn instruction_adapters_stale_marker_hash_fails() {
    let dir = make_docs_root();
    put_instruction_fixture(dir.path());
    edit_file(
        dir.path(),
        ".docs/status/project-instructions.md",
        |mut t| {
            t.push_str("extra\n");
            t
        },
    );
    let out = docs_all(dir.path());
    assert_eq!(out.status, 1, "expected exit 1: {}", out.combined);
    assert!(
        out.combined
            .contains("CLAUDE.md: loom:project-instructions sha256"),
        "{}",
        out.combined
    );
    assert!(
        out.combined
            .contains("does not match canonical digest sha256"),
        "{}",
        out.combined
    );
}

#[test]
fn instruction_adapters_single_adapter_shared_line_drift_fails() {
    let dir = make_docs_root();
    put_instruction_fixture(dir.path());
    edit_file(dir.path(), "AGENTS.md", |t| {
        t.replace("Shared one", "Shared 1")
    });
    let out = docs_all(dir.path());
    assert_eq!(out.status, 1, "expected exit 1: {}", out.combined);
    assert!(
        out.combined
            .contains("AGENTS.md: loom:project-instructions shared lines differ from CLAUDE.md"),
        "{}",
        out.combined
    );
}

#[test]
fn instruction_adapters_client_specific_final_bullet_may_differ() {
    let dir = make_docs_root();
    put_instruction_fixture(dir.path());
    edit_file(dir.path(), "AGENTS.md", |t| {
        t.replace("Codex final bullet", "Codex other bullet")
    });
    let out = docs_all(dir.path());
    assert_eq!(out.status, 0, "expected pass: {}", out.combined);
}

#[test]
fn instruction_adapters_duplicate_begin_marker_fails() {
    let dir = make_docs_root();
    put_instruction_fixture(dir.path());
    edit_file(dir.path(), "AGENTS.md", |t| {
        let mut out = String::new();
        for line in t.split_inclusive('\n') {
            out.push_str(line);
            if line.contains("loom:project-instructions begin") {
                out.push_str(line);
            }
        }
        out
    });
    let out = docs_all(dir.path());
    assert_eq!(out.status, 1, "expected exit 1: {}", out.combined);
    assert!(
        out.combined
            .contains("AGENTS.md: expected exactly one loom:project-instructions begin marker"),
        "{}",
        out.combined
    );
}

#[test]
fn instruction_adapters_adapter_block_without_canonical_digest_fails() {
    let dir = make_docs_root();
    put_instruction_fixture(dir.path());
    fs::remove_file(dir.path().join(".docs/status/project-instructions.md"))
        .expect("remove project-instructions.md");
    let out = docs_all(dir.path());
    assert_eq!(out.status, 1, "expected exit 1: {}", out.combined);
    assert!(
        out.combined
            .contains(".docs/status/project-instructions.md: required file is missing"),
        "{}",
        out.combined
    );
}
