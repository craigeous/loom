use crate::common;

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::symlink;
use std::path::Path;

const VERIFY_SHIM: &str = "plugins/loom/bin/loom-verify-identity";
const UNKNOWN_SHA: &str = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef";

fn setup_repo() -> common::TempDir {
    let repo = common::TempDir::new("loom-verify-identity");
    common::init_git_repo(repo.path());
    let set_name = common::git(repo.path(), &["config", "user.name", "Real Person"]);
    assert_eq!(
        set_name.status, 0,
        "git config user.name failed: {}",
        set_name.combined
    );
    let set_email = common::git(repo.path(), &["config", "user.email", "real@example.com"]);
    assert_eq!(
        set_email.status, 0,
        "git config user.email failed: {}",
        set_email.combined
    );
    repo
}

fn verify_env(cwd: &Path, args: &[&str], extra_envs: &[(&str, Option<&str>)]) -> common::CmdOutput {
    let mut envs = vec![
        ("GIT_CONFIG_GLOBAL", Some("/dev/null")),
        ("GIT_CONFIG_SYSTEM", Some("/dev/null")),
        ("GIT_CONFIG_NOSYSTEM", Some("1")),
        ("GIT_AUTHOR_NAME", None),
        ("GIT_AUTHOR_EMAIL", None),
        ("GIT_COMMITTER_NAME", None),
        ("GIT_COMMITTER_EMAIL", None),
    ];
    envs.extend_from_slice(extra_envs);
    common::run_shim(VERIFY_SHIM, args, Some(cwd), &envs, None)
}

fn verify(cwd: &Path, args: &[&str]) -> common::CmdOutput {
    verify_env(cwd, args, &[])
}

fn commit_as(
    repo: &Path,
    author_name: &str,
    author_email: &str,
    committer_name: &str,
    committer_email: &str,
    file: &str,
) {
    let target = repo.join(file);
    let mut handle = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&target)
        .unwrap_or_else(|e| panic!("failed to open {} for append: {e}", target.display()));
    writeln!(handle, "{file}")
        .unwrap_or_else(|e| panic!("failed to write to {}: {e}", target.display()));

    let add = common::git(repo, &["add", file]);
    assert_eq!(add.status, 0, "git add {file} failed: {}", add.combined);

    let msg = format!("change {file}");
    let commit = common::git_env(
        repo,
        &["commit", "-q", "-m", &msg],
        &[
            ("GIT_AUTHOR_NAME", Some(author_name)),
            ("GIT_AUTHOR_EMAIL", Some(author_email)),
            ("GIT_COMMITTER_NAME", Some(committer_name)),
            ("GIT_COMMITTER_EMAIL", Some(committer_email)),
        ],
    );
    assert_eq!(
        commit.status, 0,
        "git commit for {file} failed: {}",
        commit.combined
    );
}

fn good_commit(repo: &Path, file: &str) {
    commit_as(
        repo,
        "Real Person",
        "real@example.com",
        "Real Person",
        "real@example.com",
        file,
    );
}

fn rev_parse_head(repo: &Path) -> String {
    let res = common::git(repo, &["rev-parse", "HEAD"]);
    assert_eq!(res.status, 0, "git rev-parse HEAD failed: {}", res.combined);
    res.trimmed_stdout().to_string()
}

#[test]
fn usage_no_argument_exits_1() {
    let repo = setup_repo();
    let out = verify(repo.path(), &[]);
    assert_eq!(
        out.status, 1,
        "expected exit 1, got {}: {}",
        out.status, out.combined
    );
    assert!(
        out.combined.contains("usage"),
        "expected usage in output: {}",
        out.combined
    );
}

#[test]
fn usage_two_arguments_exit_1() {
    let repo = setup_repo();
    let out = verify(repo.path(), &["unborn", "extra"]);
    assert_eq!(
        out.status, 1,
        "expected exit 1, got {}: {}",
        out.status, out.combined
    );
}

#[test]
fn baseline_malformed_baseline_exits_1() {
    let repo = setup_repo();
    good_commit(repo.path(), "a");
    let out = verify(repo.path(), &["not-a-sha"]);
    assert_eq!(
        out.status, 1,
        "expected exit 1, got {}: {}",
        out.status, out.combined
    );
}

#[test]
fn baseline_well_formed_but_unknown_sha_exits_1() {
    let repo = setup_repo();
    good_commit(repo.path(), "a");
    let out = verify(repo.path(), &[UNKNOWN_SHA]);
    assert_eq!(
        out.status, 1,
        "expected exit 1, got {}: {}",
        out.status, out.combined
    );
}

#[test]
fn not_a_repository_exits_1() {
    let norepo = common::TempDir::new("loom-verify-identity-norepo");
    let ceiling = norepo
        .path()
        .parent()
        .expect("temp dir has parent directory")
        .to_string_lossy()
        .into_owned();
    let out = verify_env(
        norepo.path(),
        &["unborn"],
        &[("GIT_CEILING_DIRECTORIES", Some(&ceiling))],
    );
    assert_eq!(
        out.status, 1,
        "expected exit 1 outside git repo, got {}: {}",
        out.status, out.combined
    );
}

#[test]
fn unborn_baseline_with_still_unborn_head_is_noop_0() {
    let repo = setup_repo();
    let out = verify(repo.path(), &["unborn"]);
    assert_eq!(
        out.status, 0,
        "expected exit 0, got {}: {}",
        out.status, out.combined
    );
}

#[test]
fn unborn_baseline_with_valid_first_commit_exits_0() {
    let repo = setup_repo();
    good_commit(repo.path(), "a");
    let out = verify(repo.path(), &["unborn"]);
    assert_eq!(
        out.status, 0,
        "expected exit 0, got {}: {}",
        out.status, out.combined
    );
}

#[test]
fn unchanged_head_is_noop_0_even_when_head_identity_is_bad() {
    let repo = setup_repo();
    commit_as(
        repo.path(),
        "Evil",
        "evil@example.com",
        "Evil",
        "evil@example.com",
        "a",
    );
    let base = rev_parse_head(repo.path());
    let out = verify(repo.path(), &[&base]);
    assert_eq!(
        out.status, 0,
        "expected exit 0, got {}: {}",
        out.status, out.combined
    );
}

#[test]
fn valid_new_commit_after_baseline_exits_0() {
    let repo = setup_repo();
    good_commit(repo.path(), "a");
    let base = rev_parse_head(repo.path());
    good_commit(repo.path(), "b");
    let out = verify(repo.path(), &[&base]);
    assert_eq!(
        out.status, 0,
        "expected exit 0, got {}: {}",
        out.status, out.combined
    );
}

#[test]
fn valid_amended_head_exits_0() {
    let repo = setup_repo();
    good_commit(repo.path(), "a");
    good_commit(repo.path(), "b");
    let base = rev_parse_head(repo.path());
    let amend = common::git_env(
        repo.path(),
        &["commit", "-q", "--amend", "-m", "amended"],
        &[
            ("GIT_COMMITTER_NAME", Some("Real Person")),
            ("GIT_COMMITTER_EMAIL", Some("real@example.com")),
        ],
    );
    assert_eq!(
        amend.status, 0,
        "git commit --amend failed: {}",
        amend.combined
    );
    assert_ne!(rev_parse_head(repo.path()), base);
    let out = verify(repo.path(), &[&base]);
    assert_eq!(
        out.status, 0,
        "expected exit 0, got {}: {}",
        out.status, out.combined
    );
}

#[test]
fn wrong_author_exits_2_with_sha_and_remediation() {
    let repo = setup_repo();
    good_commit(repo.path(), "a");
    let base = rev_parse_head(repo.path());
    commit_as(
        repo.path(),
        "Other",
        "other@example.com",
        "Real Person",
        "real@example.com",
        "b",
    );
    let bad = rev_parse_head(repo.path());
    let out = verify(repo.path(), &[&base]);
    assert_eq!(
        out.status, 2,
        "expected exit 2, got {}: {}",
        out.status, out.combined
    );
    assert!(
        out.combined.contains(&bad),
        "expected offending SHA {bad} in output: {}",
        out.combined
    );
    assert!(
        out.combined
            .contains("git commit --amend --reset-author --no-edit"),
        "expected remediation command in output: {}",
        out.combined
    );
    assert!(
        out.combined.contains("STOP"),
        "expected STOP in output: {}",
        out.combined
    );
    assert_eq!(rev_parse_head(repo.path()), bad);
}

#[test]
fn wrong_committer_exits_2() {
    let repo = setup_repo();
    good_commit(repo.path(), "a");
    let base = rev_parse_head(repo.path());
    commit_as(
        repo.path(),
        "Real Person",
        "real@example.com",
        "Other",
        "other@example.com",
        "b",
    );
    let bad = rev_parse_head(repo.path());
    let out = verify(repo.path(), &[&base]);
    assert_eq!(
        out.status, 2,
        "expected exit 2, got {}: {}",
        out.status, out.combined
    );
    assert!(
        out.combined.contains(&bad),
        "expected offending SHA {bad} in output: {}",
        out.combined
    );
    assert!(
        out.combined.contains("committer"),
        "expected committer in output: {}",
        out.combined
    );
}

#[test]
fn same_name_but_wrong_email_exits_2() {
    let repo = setup_repo();
    good_commit(repo.path(), "a");
    let base = rev_parse_head(repo.path());
    commit_as(
        repo.path(),
        "Real Person",
        "other@example.com",
        "Real Person",
        "real@example.com",
        "b",
    );
    let out = verify(repo.path(), &[&base]);
    assert_eq!(
        out.status, 2,
        "expected exit 2, got {}: {}",
        out.status, out.combined
    );
}

#[test]
fn loom_at_localhost_fallback_exits_2() {
    let repo = setup_repo();
    good_commit(repo.path(), "a");
    let base = rev_parse_head(repo.path());
    commit_as(
        repo.path(),
        "loom",
        "loom@localhost",
        "loom",
        "loom@localhost",
        "b",
    );
    let out = verify(repo.path(), &[&base]);
    assert_eq!(
        out.status, 2,
        "expected exit 2, got {}: {}",
        out.status, out.combined
    );
    assert!(
        out.combined.contains("localhost"),
        "expected localhost in output: {}",
        out.combined
    );
}

#[test]
fn configured_localhost_email_is_config_error_1() {
    let repo = setup_repo();
    let cfg = common::git(repo.path(), &["config", "user.email", "real@localhost"]);
    assert_eq!(
        cfg.status, 0,
        "git config user.email failed: {}",
        cfg.combined
    );
    good_commit(repo.path(), "a");
    let out = verify(repo.path(), &["unborn"]);
    assert_eq!(
        out.status, 1,
        "expected exit 1, got {}: {}",
        out.status, out.combined
    );
}

#[test]
fn multiple_new_commits_bad_middle_commit_is_found() {
    let repo = setup_repo();
    good_commit(repo.path(), "a");
    let base = rev_parse_head(repo.path());
    good_commit(repo.path(), "b");
    commit_as(
        repo.path(),
        "Other",
        "other@example.com",
        "Other",
        "other@example.com",
        "c",
    );
    let bad = rev_parse_head(repo.path());
    good_commit(repo.path(), "d");
    let out = verify(repo.path(), &[&base]);
    assert_eq!(
        out.status, 2,
        "expected exit 2, got {}: {}",
        out.status, out.combined
    );
    assert!(
        out.combined.contains(&bad),
        "expected bad middle SHA {bad} in output: {}",
        out.combined
    );
}

#[test]
fn multiple_bad_commits_are_all_reported() {
    let repo = setup_repo();
    good_commit(repo.path(), "a");
    let base = rev_parse_head(repo.path());
    commit_as(
        repo.path(),
        "Other",
        "other@example.com",
        "Other",
        "other@example.com",
        "b",
    );
    let bad1 = rev_parse_head(repo.path());
    commit_as(
        repo.path(),
        "Other",
        "other@example.com",
        "Other",
        "other@example.com",
        "c",
    );
    let bad2 = rev_parse_head(repo.path());
    let out = verify(repo.path(), &[&base]);
    assert_eq!(
        out.status, 2,
        "expected exit 2, got {}: {}",
        out.status, out.combined
    );
    assert!(
        out.combined.contains(&bad1),
        "expected {bad1} in output: {}",
        out.combined
    );
    assert!(
        out.combined.contains(&bad2),
        "expected {bad2} in output: {}",
        out.combined
    );
}

#[test]
fn unborn_baseline_checks_every_commit_including_bad_root_commit() {
    let repo = setup_repo();
    commit_as(
        repo.path(),
        "Other",
        "other@example.com",
        "Other",
        "other@example.com",
        "a",
    );
    good_commit(repo.path(), "b");
    let out = verify(repo.path(), &["unborn"]);
    assert_eq!(
        out.status, 2,
        "expected exit 2, got {}: {}",
        out.status, out.combined
    );
}

#[test]
fn missing_configured_user_name_fails_closed_1() {
    let repo = setup_repo();
    good_commit(repo.path(), "a");
    let base = rev_parse_head(repo.path());
    good_commit(repo.path(), "b");
    let unset = common::git(repo.path(), &["config", "--unset", "user.name"]);
    assert_eq!(
        unset.status, 0,
        "git config --unset user.name failed: {}",
        unset.combined
    );
    let out = verify(repo.path(), &[&base]);
    assert_eq!(
        out.status, 1,
        "expected exit 1, got {}: {}",
        out.status, out.combined
    );
}

#[test]
fn missing_configured_user_email_fails_closed_1() {
    let repo = setup_repo();
    good_commit(repo.path(), "a");
    let base = rev_parse_head(repo.path());
    good_commit(repo.path(), "b");
    let unset = common::git(repo.path(), &["config", "--unset", "user.email"]);
    assert_eq!(
        unset.status, 0,
        "git config --unset user.email failed: {}",
        unset.combined
    );
    let out = verify(repo.path(), &[&base]);
    assert_eq!(
        out.status, 1,
        "expected exit 1, got {}: {}",
        out.status, out.combined
    );
}

#[test]
fn baseline_given_but_head_unborn_fails_closed_1() {
    let repo = setup_repo();
    let out = verify(repo.path(), &[UNKNOWN_SHA]);
    assert_eq!(
        out.status, 1,
        "expected exit 1, got {}: {}",
        out.status, out.combined
    );
}

#[test]
fn unborn_baseline_with_corrupt_head_ref_fails_closed_1() {
    let repo = setup_repo();
    good_commit(repo.path(), "a");
    let sym = common::git(repo.path(), &["symbolic-ref", "HEAD"]);
    assert_eq!(
        sym.status, 0,
        "git symbolic-ref HEAD failed: {}",
        sym.combined
    );
    common::write_file(
        &repo.path().join(".git").join(sym.trimmed_stdout()),
        "garbage\n",
    );
    let out = verify(repo.path(), &["unborn"]);
    assert_eq!(
        out.status, 1,
        "expected exit 1, got {}: {}",
        out.status, out.combined
    );
}

#[test]
fn unborn_baseline_with_corrupt_head_file_fails_closed_1() {
    let repo = setup_repo();
    common::write_file(&repo.path().join(".git/HEAD"), "garbage\n");
    let out = verify(repo.path(), &["unborn"]);
    assert_eq!(
        out.status, 1,
        "expected exit 1, got {}: {}",
        out.status, out.combined
    );
}

#[test]
fn unborn_baseline_with_dangling_symlink_head_ref_fails_closed_1() {
    let repo = setup_repo();
    let sym = common::git(repo.path(), &["symbolic-ref", "--short", "HEAD"]);
    assert_eq!(
        sym.status, 0,
        "git symbolic-ref --short HEAD failed: {}",
        sym.combined
    );
    let branch = sym.trimmed_stdout();
    let heads_dir = repo.path().join(".git/refs/heads");
    fs::create_dir_all(&heads_dir)
        .unwrap_or_else(|e| panic!("failed to create {}: {e}", heads_dir.display()));
    let ref_link = heads_dir.join(branch);
    symlink(repo.path().join("nonexistent-target"), &ref_link)
        .unwrap_or_else(|e| panic!("failed to symlink {}: {e}", ref_link.display()));
    let out = verify(repo.path(), &["unborn"]);
    assert_eq!(
        out.status, 1,
        "expected exit 1, got {}: {}",
        out.status, out.combined
    );
}

#[test]
fn verifier_never_mutates_history_on_violation() {
    let repo = setup_repo();
    good_commit(repo.path(), "a");
    let base = rev_parse_head(repo.path());
    commit_as(
        repo.path(),
        "Other",
        "other@example.com",
        "Other",
        "other@example.com",
        "b",
    );
    let before = rev_parse_head(repo.path());
    let count_before_res = common::git(repo.path(), &["rev-list", "--all", "--count"]);
    assert_eq!(
        count_before_res.status, 0,
        "git rev-list --count failed: {}",
        count_before_res.combined
    );
    let count_before = count_before_res.trimmed_stdout().to_string();

    let out = verify(repo.path(), &[&base]);
    assert_eq!(
        out.status, 2,
        "expected exit 2, got {}: {}",
        out.status, out.combined
    );
    assert_eq!(rev_parse_head(repo.path()), before);
    let count_after_res = common::git(repo.path(), &["rev-list", "--all", "--count"]);
    assert_eq!(count_after_res.status, 0);
    assert_eq!(count_after_res.trimmed_stdout(), count_before);
}

#[test]
fn bypassed_bad_commit_stops_workflow_remediation_reverifies_clean() {
    let repo = setup_repo();
    good_commit(repo.path(), "a");
    let base = rev_parse_head(repo.path());
    commit_as(
        repo.path(),
        "Other",
        "other@example.com",
        "Other",
        "other@example.com",
        "b",
    );
    let bad = verify(repo.path(), &[&base]);
    assert_eq!(
        bad.status, 2,
        "expected exit 2, got {}: {}",
        bad.status, bad.combined
    );
    let amend = common::git(
        repo.path(),
        &["commit", "-q", "--amend", "--reset-author", "--no-edit"],
    );
    assert_eq!(
        amend.status, 0,
        "git commit --amend --reset-author failed: {}",
        amend.combined
    );
    let clean = verify(repo.path(), &[&base]);
    assert_eq!(
        clean.status, 0,
        "expected exit 0 after remediation, got {}: {}",
        clean.status, clean.combined
    );
}
