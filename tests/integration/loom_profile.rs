use crate::common;

use serde_json::json;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

const PROFILE_SHIM: &str = "plugins/loom/bin/loom-profile";

fn setup_root() -> common::TempDir {
    let root = common::TempDir::new("loom-profile-test");
    let loom_dir = root.path().join(".loom");
    fs::create_dir_all(&loom_dir)
        .unwrap_or_else(|e| panic!("failed to create {}: {e}", loom_dir.display()));
    root
}

fn run_profile(args: &[&str]) -> common::CmdOutput {
    common::run_shim(PROFILE_SHIM, args, None, &[], None)
}

fn expect_json(
    out: &common::CmdOutput,
    selected: &str,
    source: &str,
    recommended: &str,
    reason: &str,
) {
    let expected = format!(
        r#"{{"selected":"{selected}","source":"{source}","recommended":"{recommended}","reason":"{reason}"}}"#
    );
    assert_eq!(
        out.trimmed_stdout(),
        expected,
        "unexpected resolve JSON output (stderr: {})",
        out.stderr
    );
}

fn git_commit_as_test(repo: &Path, message: &str) {
    let commit = common::git_env(
        repo,
        &["commit", "-q", "-m", message],
        &[
            ("GIT_AUTHOR_NAME", Some("Test")),
            ("GIT_AUTHOR_EMAIL", Some("test@example.com")),
            ("GIT_COMMITTER_NAME", Some("Test")),
            ("GIT_COMMITTER_EMAIL", Some("test@example.com")),
        ],
    );
    assert_eq!(
        commit.status, 0,
        "git commit '{message}' failed: {}",
        commit.combined
    );
}

fn rev_parse_head(repo: &Path) -> String {
    let res = common::git(repo, &["rev-parse", "HEAD"]);
    assert_eq!(res.status, 0, "git rev-parse HEAD failed: {}", res.combined);
    res.trimmed_stdout().to_string()
}

fn init_test_git(root: &Path) -> String {
    let init = common::git(root, &["init", "-q", "-b", "main"]);
    assert_eq!(init.status, 0, "git init failed: {}", init.combined);
    let email = common::git(root, &["config", "user.email", "test@example.com"]);
    assert_eq!(
        email.status, 0,
        "git config user.email failed: {}",
        email.combined
    );
    let name = common::git(root, &["config", "user.name", "Test"]);
    assert_eq!(
        name.status, 0,
        "git config user.name failed: {}",
        name.combined
    );
    let gpg = common::git(root, &["config", "commit.gpgsign", "false"]);
    assert_eq!(
        gpg.status, 0,
        "git config commit.gpgsign failed: {}",
        gpg.combined
    );
    common::write_file(&root.join("app.sh"), "base\n");
    let add = common::git(root, &["add", "app.sh"]);
    assert_eq!(add.status, 0, "git add app.sh failed: {}", add.combined);
    git_commit_as_test(root, "base");
    rev_parse_head(root)
}

#[test]
fn default_selects_standard_with_unspecified_risk() {
    let root = setup_root();
    let root_str = root.path().to_string_lossy();
    let out = run_profile(&["resolve", &root_str]);
    assert_eq!(out.status, 0, "expected exit 0: {}", out.combined);
    expect_json(&out, "standard", "default", "standard", "risk unspecified");
}

#[test]
fn risk_table_recommends_without_changing_selection() {
    let root = setup_root();
    let root_str = root.path().to_string_lossy();
    for (risk, rec) in [("low", "light"), ("normal", "standard"), ("high", "strict")] {
        let out = run_profile(&["resolve", &root_str, "--risk", risk]);
        assert_eq!(
            out.status, 0,
            "expected exit 0 for --risk {risk}: {}",
            out.combined
        );
        expect_json(&out, "standard", "default", rec, &format!("{risk} risk"));
    }
}

#[test]
fn cli_profiles_select_with_source_cli() {
    let root = setup_root();
    let root_str = root.path().to_string_lossy();
    for p in ["light", "standard", "strict"] {
        let out = run_profile(&["resolve", &root_str, "--profile", p, "--risk", "high"]);
        assert_eq!(
            out.status, 0,
            "expected exit 0 for --profile {p}: {}",
            out.combined
        );
        expect_json(&out, p, "cli", "strict", "high risk");
    }
}

#[test]
fn file_profile_is_used_when_no_flag() {
    let root = setup_root();
    let root_str = root.path().to_string_lossy();
    for p in ["light", "standard", "strict"] {
        common::write_file(
            &root.path().join(".loom/profile.json"),
            &format!("{{\"profile\":\"{p}\"}}\n"),
        );
        let out = run_profile(&["resolve", &root_str, "--risk", "low"]);
        assert_eq!(
            out.status, 0,
            "expected exit 0 for file profile {p}: {}",
            out.combined
        );
        expect_json(&out, p, "file", "light", "low risk");
    }
}

#[test]
fn cli_overrides_a_valid_file() {
    let root = setup_root();
    let root_str = root.path().to_string_lossy();
    common::write_file(
        &root.path().join(".loom/profile.json"),
        r#"{"profile":"strict"}"#,
    );
    let out = run_profile(&["resolve", &root_str, "--profile", "light"]);
    assert_eq!(out.status, 0, "expected exit 0: {}", out.combined);
    expect_json(&out, "light", "cli", "standard", "risk unspecified");
}

#[test]
fn output_is_deterministic() {
    let root = setup_root();
    let root_str = root.path().to_string_lossy();
    common::write_file(
        &root.path().join(".loom/profile.json"),
        r#"{"profile":"light"}"#,
    );
    let first = run_profile(&["resolve", &root_str, "--risk", "high"]);
    assert_eq!(first.status, 0, "first run failed: {}", first.combined);
    let second = run_profile(&["resolve", &root_str, "--risk", "high"]);
    assert_eq!(second.status, 0, "second run failed: {}", second.combined);
    assert_eq!(second.stdout, first.stdout);
}

#[test]
fn duplicate_keys_follow_jq_last_key_wins() {
    let root = setup_root();
    let root_str = root.path().to_string_lossy();
    common::write_file(
        &root.path().join(".loom/profile.json"),
        r#"{"profile":"light","profile":"strict"}"#,
    );
    let out = run_profile(&["resolve", &root_str]);
    assert_eq!(out.status, 0, "expected exit 0: {}", out.combined);
    expect_json(&out, "strict", "file", "standard", "risk unspecified");
}

#[test]
fn invalid_config_exits_1_even_when_cli_overrides() {
    let root = setup_root();
    let root_str = root.path().to_string_lossy();
    let cfg_path = root.path().join(".loom/profile.json");

    let invalid_bodies = [
        "{",
        "",
        "[]",
        "\"light\"",
        "{}",
        r#"{"profile":1}"#,
        r#"{"profile":null}"#,
        r#"{"profile":"turbo"}"#,
        r#"{"profile":"light","extra":1}"#,
        r#"{"extra":"light"}"#,
        r#"{"profile":"light"}{"profile":"light"}"#,
    ];

    for body in invalid_bodies {
        common::write_file(&cfg_path, body);
        let out = run_profile(&["resolve", &root_str]);
        assert_eq!(
            out.status, 1,
            "expected exit 1 for body '{body}', got {}: {}",
            out.status, out.combined
        );
        assert!(
            out.stdout.is_empty(),
            "expected empty stdout for invalid body '{body}', got: {}",
            out.stdout
        );
        assert!(
            !out.stderr.is_empty(),
            "expected non-empty stderr for invalid body '{body}'"
        );

        let override_out = run_profile(&["resolve", &root_str, "--profile", "light"]);
        assert_eq!(
            override_out.status, 1,
            "expected exit 1 with --profile override for invalid body '{body}', got {}: {}",
            override_out.status, override_out.combined
        );
    }
}

#[test]
fn symlink_and_non_regular_profile_paths_exit_1() {
    let root = setup_root();
    let root_str = root.path().to_string_lossy();
    let real_json = root.path().join("real.json");
    let cfg_path = root.path().join(".loom/profile.json");

    common::write_file(&real_json, r#"{"profile":"light"}"#);
    symlink(&real_json, &cfg_path)
        .unwrap_or_else(|e| panic!("failed to symlink {}: {e}", cfg_path.display()));
    let symlink_out = run_profile(&["resolve", &root_str]);
    assert_eq!(
        symlink_out.status, 1,
        "expected exit 1 for symlink profile.json, got {}: {}",
        symlink_out.status, symlink_out.combined
    );

    fs::remove_file(&cfg_path)
        .unwrap_or_else(|e| panic!("failed to remove symlink {}: {e}", cfg_path.display()));
    fs::create_dir(&cfg_path)
        .unwrap_or_else(|e| panic!("failed to create dir {}: {e}", cfg_path.display()));
    let dir_out = run_profile(&["resolve", &root_str]);
    assert_eq!(
        dir_out.status, 1,
        "expected exit 1 for directory profile.json, got {}: {}",
        dir_out.status, dir_out.combined
    );
}

#[test]
fn usage_errors_exit_2() {
    let root = setup_root();
    let r = root.path().to_string_lossy().into_owned();
    let cases: Vec<Vec<&str>> = vec![
        vec![],
        vec!["resolve"],
        vec!["bogus", &r],
        vec!["resolve", &r, "--profile"],
        vec!["resolve", &r, "--risk"],
        vec!["resolve", &r, "--profile", "turbo"],
        vec!["resolve", &r, "--risk", "extreme"],
        vec!["resolve", &r, "--profile", "light", "--profile", "strict"],
        vec!["resolve", &r, "--risk", "low", "--risk", "high"],
        vec!["resolve", &r, "--with-policy", "--with-policy"],
        vec!["resolve", &r, "--unknown", "x"],
        vec!["resolve", &r, "extra"],
        vec!["policy"],
        vec!["policy", "turbo"],
        vec!["policy", "light", "extra"],
        vec!["check-light"],
        vec!["check-light", &r],
        vec!["check-light", &r, "a"],
        vec!["check-light", &r, "a", "b", "extra"],
    ];

    for args in cases {
        let out = run_profile(&args);
        assert_eq!(
            out.status, 2,
            "expected exit 2 for args {:?}, got {}: {}",
            args, out.status, out.combined
        );
    }
}

#[test]
fn missing_repo_directory_exits_1() {
    let root = setup_root();
    let nope = root.path().join("nope");
    let nope_str = nope.to_string_lossy();
    let out = run_profile(&["resolve", &nope_str]);
    assert_eq!(
        out.status, 1,
        "expected exit 1 for missing repo dir, got {}: {}",
        out.status, out.combined
    );
}

fn stage_contract(policy: &serde_json::Value) -> [Option<&str>; 6] {
    [
        policy["stages"]["research"].as_str(),
        policy["stages"]["plan_eval"].as_str(),
        policy["stages"]["local_review"].as_str(),
        policy["stages"]["gate"].as_str(),
        policy["stages"]["code_eval"].as_str(),
        policy["stages"]["gate_rerun"].as_str(),
    ]
}

#[test]
fn policy_subcommand_returns_exact_stage_contracts() {
    let light_out = run_profile(&["policy", "light"]);
    assert_eq!(
        light_out.status, 0,
        "policy light failed: {}",
        light_out.combined
    );
    let light = light_out.json();
    assert_eq!(light["profile"], "light");
    assert_eq!(
        stage_contract(&light),
        [
            Some("skip"),
            Some("skip"),
            Some("skip"),
            Some("required"),
            Some("required"),
            Some("required"),
        ]
    );
    assert_eq!(
        light["constraints"]["disallowed_paths"],
        json!([".docs/spec/", ".docs/ADR/"])
    );
    assert_eq!(light["constraints"]["target_max_loc"], 150);
    assert_eq!(light["constraints"]["history_default"], "squash");

    let standard_out = run_profile(&["policy", "standard"]);
    assert_eq!(
        standard_out.status, 0,
        "policy standard failed: {}",
        standard_out.combined
    );
    let standard = standard_out.json();
    assert_eq!(
        stage_contract(&standard),
        [
            Some("optional"),
            Some("required"),
            Some("required"),
            Some("required"),
            Some("required"),
            Some("required"),
        ]
    );
    assert_eq!(standard["stages"]["advisory_pauses"], json!([]));

    let strict_out = run_profile(&["policy", "strict"]);
    assert_eq!(
        strict_out.status, 0,
        "policy strict failed: {}",
        strict_out.combined
    );
    let strict = strict_out.json();
    assert_eq!(
        stage_contract(&strict),
        [
            Some("recommended"),
            Some("required"),
            Some("required"),
            Some("required"),
            Some("required"),
            Some("required"),
        ]
    );
    assert_eq!(
        strict["stages"]["advisory_pauses"],
        json!(["before-develop", "before-publish"])
    );
}

#[test]
fn resolve_with_policy_includes_stages_and_constraints_while_preserving_default_output() {
    let root = setup_root();
    let root_str = root.path().to_string_lossy();

    let plain = run_profile(&["resolve", &root_str, "--profile", "light", "--risk", "low"]);
    assert_eq!(plain.status, 0, "resolve plain failed: {}", plain.combined);
    expect_json(&plain, "light", "cli", "light", "low risk");

    let with_policy = run_profile(&[
        "resolve",
        &root_str,
        "--profile",
        "light",
        "--risk",
        "low",
        "--with-policy",
    ]);
    assert_eq!(
        with_policy.status, 0,
        "resolve --with-policy failed: {}",
        with_policy.combined
    );
    let val = with_policy.json();
    assert_eq!(val["selected"], "light");
    assert_eq!(val["source"], "cli");
    assert_eq!(val["recommended"], "light");
    assert_eq!(val["reason"], "low risk");
    assert_eq!(val["stages"]["plan_eval"], "skip");
    assert_eq!(val["stages"]["local_review"], "skip");
    assert_eq!(val["stages"]["code_eval"], "required");
    assert_eq!(val["constraints"]["target_max_loc"], 150);
}

#[test]
fn check_light_accepts_normal_code_diffs_and_reports_advisory_over_budget_above_150_loc() {
    let root = setup_root();
    let root_str = root.path().to_string_lossy();
    let base_sha = init_test_git(root.path());

    common::write_file(
        &root.path().join("fix.txt"),
        "fix1\nfix2\nfix3\nfix4\nfix5\n",
    );
    let add_fix = common::git(root.path(), &["add", "fix.txt"]);
    assert_eq!(
        add_fix.status, 0,
        "git add fix.txt failed: {}",
        add_fix.combined
    );
    git_commit_as_test(root.path(), "small fix");
    let small_sha = rev_parse_head(root.path());

    let small_out = run_profile(&["check-light", &root_str, &base_sha, &small_sha]);
    assert_eq!(
        small_out.status, 0,
        "check-light small diff failed: {}",
        small_out.combined
    );
    let small = small_out.json();
    assert_eq!(small["eligible"], true);
    assert_eq!(small["profile"], "light");
    assert_eq!(small["files_changed"], 1);
    assert_eq!(small["churn_loc"], 5);
    assert_eq!(small["target_max_loc"], 150);
    assert_eq!(small["advisory_over_budget"], false);

    let big_body: String = (1..=160).map(|i| format!("{i}\n")).collect();
    common::write_file(&root.path().join("big.txt"), &big_body);
    let add_big = common::git(root.path(), &["add", "big.txt"]);
    assert_eq!(
        add_big.status, 0,
        "git add big.txt failed: {}",
        add_big.combined
    );
    git_commit_as_test(root.path(), "larger change");
    let big_sha = rev_parse_head(root.path());

    let big_out = run_profile(&["check-light", &root_str, &base_sha, &big_sha]);
    assert_eq!(
        big_out.status, 0,
        "check-light big diff failed: {}",
        big_out.combined
    );
    let big = big_out.json();
    assert_eq!(big["eligible"], true);
    assert_eq!(big["files_changed"], 2);
    assert_eq!(big["churn_loc"], 165);
    assert_eq!(big["advisory_over_budget"], true);
}

#[test]
fn check_light_fails_closed_on_diffs_touching_spec_or_adr() {
    let root = setup_root();
    let root_str = root.path().to_string_lossy();
    let base_sha = init_test_git(root.path());

    for rel in [
        ".docs/spec/foo.md",
        ".docs/ADR/0001-x.md",
        ".docs/adr/0002-y.md",
    ] {
        common::write_file(&root.path().join(rel), "change\n");
        let add = common::git(root.path(), &["add", rel]);
        assert_eq!(add.status, 0, "git add {rel} failed: {}", add.combined);
        git_commit_as_test(root.path(), &format!("touch {rel}"));
        let head_sha = rev_parse_head(root.path());

        let out = run_profile(&["check-light", &root_str, &base_sha, &head_sha]);
        assert_eq!(
            out.status, 1,
            "expected exit 1 for {rel}, got {}: {}",
            out.status, out.combined
        );
        assert!(
            out.stderr.contains("disallowed"),
            "expected 'disallowed' in stderr for {rel}, got: {}",
            out.stderr
        );

        let reset = common::git(root.path(), &["reset", "--hard", "-q", &base_sha]);
        assert_eq!(
            reset.status, 0,
            "git reset --hard failed: {}",
            reset.combined
        );
    }

    let bad_rev_out = run_profile(&["check-light", &root_str, "deadbeef", &base_sha]);
    assert_eq!(
        bad_rev_out.status, 1,
        "expected exit 1 for unknown base rev, got {}: {}",
        bad_rev_out.status, bad_rev_out.combined
    );
}

#[test]
fn docs_document_differentiated_workflow_profiles_and_mandatory_invariants() {
    let repo = common::repo_root();
    let docs = [
        repo.join("plugins/loom/skills/loom-playbook/references/orchestration.md"),
        repo.join("plugins/loom/skills/loom-run/SKILL.md"),
    ];
    let required_phrases = [
        "Light",
        "Standard",
        "Strict",
        "resume reads the recorded profile",
        "invalid configuration stops dispatch",
        "advisory human pauses before developer dispatch and publication",
        "skipped: profile-light",
        "loom-profile check-light",
        "disallowed under Light",
        "verified remote landing remain mandatory",
    ];

    for doc in &docs {
        let content = fs::read_to_string(doc)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", doc.display()));
        assert!(
            content.lines().any(|line| line == "## Workflow Profiles"),
            "missing '## Workflow Profiles' heading in {}",
            doc.display()
        );

        let mut in_section = false;
        let mut section_lines = Vec::new();
        for line in content.lines() {
            if line.starts_with("## ") {
                in_section = line == "## Workflow Profiles";
            }
            if in_section {
                section_lines.push(line);
            }
        }
        let joined = section_lines.join(" ");
        let mut flat = String::with_capacity(joined.len());
        let mut prev_space = false;
        for ch in joined.chars() {
            if ch == ' ' {
                if !prev_space {
                    flat.push(' ');
                    prev_space = true;
                }
            } else {
                flat.push(ch);
                prev_space = false;
            }
        }

        for phrase in required_phrases {
            assert!(
                flat.contains(phrase),
                "missing phrase '{phrase}' in Workflow Profiles section of {}",
                doc.display()
            );
        }
    }
}
