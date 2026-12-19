use crate::common;

use regex::Regex;
use serde_json::{Map, Value};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

const HOOK_SHIM: &str = "plugins/loom/hooks/precompact-write-ahead-backstop.sh";
const COORD_SHIM: &str = "plugins/loom/bin/loom-coord";
const INVALID_MSG: &str = "Loom hook input invalid for pre-compact.";
const DOCS_BLOCK_MSG: &str = "loom write-ahead backstop: .docs/ has not advanced before manual compaction (ADR 0013); commit a .docs/ checkpoint, then retry.";

struct TestRepo {
    _temp: Option<common::TempDir>,
    root: PathBuf,
    docs_sha: String,
}

impl TestRepo {
    fn new() -> Self {
        let temp = common::TempDir::new("loom-precompact-repo");
        let root = temp.path().to_path_buf();
        Self::init_at(Some(temp), root)
    }

    fn new_in_subdir(name: &str) -> (common::TempDir, Self) {
        let parent = common::TempDir::new("loom-precompact-wt");
        let repo_dir = parent.path().join(name);
        fs::create_dir_all(&repo_dir)
            .unwrap_or_else(|e| panic!("failed to create {}: {e}", repo_dir.display()));
        let repo = Self::init_at(None, repo_dir);
        (parent, repo)
    }

    fn init_at(temp: Option<common::TempDir>, root: PathBuf) -> Self {
        common::init_git_repo(&root);
        common::write_file(&root.join(".docs/status/handoff.md"), "initial\n");
        let add = common::git(&root, &["add", ".docs"]);
        assert_eq!(add.status, 0, "git add .docs failed: {}", add.combined);
        let commit = common::git_env(
            &root,
            &["commit", "-q", "-m", "seed docs"],
            &[
                ("GIT_AUTHOR_NAME", Some("Test")),
                ("GIT_AUTHOR_EMAIL", Some("test@example.com")),
                ("GIT_COMMITTER_NAME", Some("Test")),
                ("GIT_COMMITTER_EMAIL", Some("test@example.com")),
            ],
        );
        assert_eq!(commit.status, 0, "seed commit failed: {}", commit.combined);
        let docs_sha = Self::latest_docs_sha(&root);
        Self {
            _temp: temp,
            root,
            docs_sha,
        }
    }

    fn latest_docs_sha(root: &Path) -> String {
        let log = common::git(root, &["log", "-1", "--format=%H", "--", ".docs"]);
        assert_eq!(log.status, 0, "git log .docs failed: {}", log.combined);
        let sha = log.trimmed_stdout().to_string();
        assert!(!sha.is_empty(), "expected non-empty .docs SHA");
        sha
    }

    fn path(&self) -> &Path {
        &self.root
    }

    fn add_docs_commit(&mut self) {
        common::write_file(&self.root.join(".docs/status/handoff.md"), "updated\n");
        let add = common::git(&self.root, &["add", ".docs"]);
        assert_eq!(add.status, 0, "git add .docs failed: {}", add.combined);
        let commit = common::git_env(
            &self.root,
            &["commit", "-q", "-m", "advance docs"],
            &[
                ("GIT_AUTHOR_NAME", Some("Test")),
                ("GIT_AUTHOR_EMAIL", Some("test@example.com")),
                ("GIT_COMMITTER_NAME", Some("Test")),
                ("GIT_COMMITTER_EMAIL", Some("test@example.com")),
            ],
        );
        assert_eq!(
            commit.status, 0,
            "advance docs commit failed: {}",
            commit.combined
        );
        self.docs_sha = Self::latest_docs_sha(&self.root);
    }

    fn session_dir(&self, sid: &str) -> PathBuf {
        self.root.join(".git/loom/precompact").join(sid)
    }

    fn write_marker(&self, sid: &str, sha: &str) {
        common::write_file(&self.session_dir(sid).join("marker"), &format!("{sha}\n"));
    }

    fn read_marker(&self, sid: &str) -> String {
        let path = self.session_dir(sid).join("marker");
        fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read marker {}: {e}", path.display()))
            .trim_end_matches('\n')
            .to_string()
    }

    fn coord(&self, sub: &str, sid: &str, stdin: &str) {
        let out = common::run_shim(
            COORD_SHIM,
            &[sub, "--session", sid],
            Some(&self.root),
            &[
                ("GIT_CONFIG_GLOBAL", Some("/dev/null")),
                ("GIT_CONFIG_SYSTEM", Some("/dev/null")),
                ("GIT_CONFIG_NOSYSTEM", Some("1")),
                ("GIT_AUTHOR_NAME", None),
                ("GIT_AUTHOR_EMAIL", None),
                ("GIT_COMMITTER_NAME", None),
                ("GIT_COMMITTER_EMAIL", None),
            ],
            Some(stdin.as_bytes()),
        );
        assert_eq!(
            out.status, 0,
            "loom-coord {sub} --session {sid} failed: {}",
            out.combined
        );
    }
}

fn real_plugin_root() -> String {
    let root = common::repo_root().join("plugins/loom");
    let canon = fs::canonicalize(&root)
        .unwrap_or_else(|e| panic!("failed to canonicalize {}: {e}", root.display()));
    canon.to_string_lossy().into_owned()
}

fn mk_json(trigger: Option<&str>, session: Option<&str>, cwd: &Path) -> String {
    let mut map = Map::new();
    if let Some(t) = trigger {
        map.insert("trigger".to_string(), Value::String(t.to_string()));
    }
    if let Some(s) = session {
        map.insert("session_id".to_string(), Value::String(s.to_string()));
    }
    map.insert(
        "cwd".to_string(),
        Value::String(cwd.to_string_lossy().into_owned()),
    );
    Value::Object(map).to_string()
}

fn run_hook(
    cwd: Option<&Path>,
    extra_envs: &[(&str, Option<&str>)],
    stdin: Option<&[u8]>,
) -> common::CmdOutput {
    let mut envs = vec![
        ("PLUGIN_ROOT", None),
        ("CLAUDE_PLUGIN_ROOT", None),
        ("HERDR_PLUGIN_ROOT", None),
        ("LOOM_ROLE", None),
        ("LOOM_PRECOMPACT_LOG_CAP", None),
        ("GIT_CONFIG_GLOBAL", Some("/dev/null")),
        ("GIT_CONFIG_SYSTEM", Some("/dev/null")),
        ("GIT_CONFIG_NOSYSTEM", Some("1")),
        ("GIT_AUTHOR_NAME", None),
        ("GIT_AUTHOR_EMAIL", None),
        ("GIT_COMMITTER_NAME", None),
        ("GIT_COMMITTER_EMAIL", None),
    ];
    envs.extend_from_slice(extra_envs);
    common::run_shim(HOOK_SHIM, &[], cwd, &envs, stdin)
}

fn backstop_claude(cwd: Option<&Path>, payload: &str) -> common::CmdOutput {
    let root = real_plugin_root();
    let input = format!("{payload}\n");
    run_hook(
        cwd,
        &[
            ("CLAUDE_PLUGIN_ROOT", Some(root.as_str())),
            ("LOOM_ROLE", Some("orchestrator")),
        ],
        Some(input.as_bytes()),
    )
}

fn backstop_codex(cwd: Option<&Path>, payload: &str) -> common::CmdOutput {
    let root = real_plugin_root();
    let input = format!("{payload}\n");
    run_hook(
        cwd,
        &[
            ("PLUGIN_ROOT", Some(root.as_str())),
            ("LOOM_ROLE", Some("orchestrator")),
        ],
        Some(input.as_bytes()),
    )
}

fn assert_claude_block(out: &common::CmdOutput, expected_reason: &str) {
    assert_eq!(
        out.status, 2,
        "expected status 2, got {}: {}",
        out.status, out.combined
    );
    assert!(
        out.stdout.is_empty(),
        "expected empty stdout on Claude block, got: {:?}",
        out.stdout
    );
    assert_eq!(
        out.stderr.trim_end_matches('\n'),
        expected_reason,
        "unexpected stderr on Claude block: {:?}",
        out.stderr
    );
}

fn assert_codex_block(out: &common::CmdOutput, expected_reason: &str) {
    assert_eq!(
        out.status, 0,
        "expected status 0 on Codex block, got {}: {}",
        out.status, out.combined
    );
    assert!(
        out.stderr.is_empty(),
        "expected empty stderr on Codex block, got: {:?}",
        out.stderr
    );
    let reason_json = serde_json::to_string(expected_reason).expect("valid reason string");
    let expected = format!(r#"{{"continue":false,"stopReason":{reason_json}}}"#);
    assert_eq!(
        out.stdout.trim_end_matches('\n'),
        expected,
        "unexpected stdout on Codex block: {:?}",
        out.stdout
    );
}

fn assert_no_tmp_files(dir: &Path) {
    if !dir.exists() {
        return;
    }
    for entry in
        fs::read_dir(dir).unwrap_or_else(|e| panic!("read_dir {} failed: {e}", dir.display()))
    {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        assert!(
            !name_str.starts_with(".tmp."),
            "unexpected leftover temp file: {}",
            path.display()
        );
        if path.is_dir() {
            assert_no_tmp_files(&path);
        }
    }
}

fn assert_fixture(client: &str, case_name: &str) {
    let dir = common::repo_root()
        .join("plugins/loom/hooks/fixtures/hook-wire-v1")
        .join(client)
        .join("pre-compact");
    let input_path = dir.join(format!("{case_name}.input.json"));
    let input_raw = fs::read_to_string(&input_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", input_path.display()));
    let mut input_val: Value = serde_json::from_str(&input_raw)
        .unwrap_or_else(|e| panic!("invalid JSON in {}: {e}", input_path.display()));
    let obj = input_val
        .as_object_mut()
        .expect("fixture input must be a JSON object");
    assert!(
        obj.get("trigger").is_some_and(Value::is_string),
        "fixture trigger must be a string"
    );
    let session = obj
        .get("session_id")
        .and_then(Value::as_str)
        .expect("fixture session_id must be a string")
        .to_string();

    let repo = TestRepo::new();
    if case_name == "block" {
        repo.write_marker(&session, &repo.docs_sha);
    }
    obj.insert(
        "cwd".to_string(),
        Value::String(repo.path().to_string_lossy().into_owned()),
    );
    let payload = Value::Object(obj.clone()).to_string();

    let env_var = match client {
        "codex" => "PLUGIN_ROOT",
        _ => "CLAUDE_PLUGIN_ROOT",
    };
    let root = real_plugin_root();
    let out = run_hook(
        Some(repo.path()),
        &[
            (env_var, Some(root.as_str())),
            ("LOOM_ROLE", Some("orchestrator")),
        ],
        Some(payload.as_bytes()),
    );

    let expected_exit: i32 = fs::read_to_string(dir.join(format!("{case_name}.exit")))
        .expect("read .exit fixture")
        .trim_end_matches('\n')
        .parse()
        .expect("parse .exit fixture");
    let expected_stdout =
        fs::read(dir.join(format!("{case_name}.stdout"))).expect("read .stdout fixture");
    let expected_stderr =
        fs::read(dir.join(format!("{case_name}.stderr"))).expect("read .stderr fixture");

    assert_eq!(
        out.status, expected_exit,
        "fixture {client}/pre-compact/{case_name}: exit mismatch ({} vs {expected_exit})\nstdout: {:?}\nstderr: {:?}",
        out.status, out.stdout, out.stderr
    );
    assert_eq!(
        out.stdout.as_bytes(),
        expected_stdout.as_slice(),
        "fixture {client}/pre-compact/{case_name}: stdout mismatch"
    );
    assert_eq!(
        out.stderr.as_bytes(),
        expected_stderr.as_slice(),
        "fixture {client}/pre-compact/{case_name}: stderr mismatch"
    );
}

#[test]
fn t1a_progress_advanced_manual_allows_and_updates_marker() {
    let repo = TestRepo::new();
    repo.write_marker("s1", "0000000000000000000000000000000000000000");
    let out = backstop_claude(
        Some(repo.path()),
        &mk_json(Some("manual"), Some("s1"), repo.path()),
    );
    assert_eq!(out.status, 0, "unexpected output: {}", out.combined);
    assert_eq!(repo.read_marker("s1"), repo.docs_sha);
}

#[test]
fn t1b_progress_advanced_auto_allows_and_updates_marker() {
    let repo = TestRepo::new();
    repo.write_marker("s2", "0000000000000000000000000000000000000000");
    let out = backstop_claude(
        Some(repo.path()),
        &mk_json(Some("auto"), Some("s2"), repo.path()),
    );
    assert_eq!(out.status, 0, "unexpected output: {}", out.combined);
    assert_eq!(repo.read_marker("s2"), repo.docs_sha);
}

#[test]
fn t2_no_progress_manual_blocks_with_exact_reason_and_unchanged_marker() {
    let repo = TestRepo::new();
    repo.write_marker("s3", &repo.docs_sha);
    let out = backstop_claude(
        Some(repo.path()),
        &mk_json(Some("manual"), Some("s3"), repo.path()),
    );
    assert_claude_block(&out, DOCS_BLOCK_MSG);
    assert_eq!(repo.read_marker("s3"), repo.docs_sha);
}

#[test]
fn t2codex_no_progress_manual_exits_0_with_continue_stop_reason_json() {
    let repo = TestRepo::new();
    repo.write_marker("s3c", &repo.docs_sha);
    let out = backstop_codex(
        Some(repo.path()),
        &mk_json(Some("manual"), Some("s3c"), repo.path()),
    );
    assert_codex_block(&out, DOCS_BLOCK_MSG);
}

#[test]
fn t3_no_progress_auto_exits_0_appends_log_and_leaves_marker_unchanged() {
    let repo = TestRepo::new();
    repo.write_marker("sess-abc", &repo.docs_sha);
    let out = backstop_claude(
        Some(repo.path()),
        &mk_json(Some("auto"), Some("sess-abc"), repo.path()),
    );
    assert_eq!(out.status, 0, "unexpected output: {}", out.combined);
    let log_path = repo.session_dir("sess-abc").join("log");
    assert!(log_path.is_file(), "expected log file at {:?}", log_path);
    let log_content = fs::read_to_string(&log_path).expect("read log");
    assert!(
        log_content.contains(&repo.docs_sha),
        "expected SHA {} in log: {:?}",
        repo.docs_sha,
        log_content
    );
    assert_eq!(repo.read_marker("sess-abc"), repo.docs_sha);
}

#[test]
fn t4_first_run_no_marker_creates_marker_with_current_sha() {
    let repo = TestRepo::new();
    let out = backstop_claude(
        Some(repo.path()),
        &mk_json(Some("manual"), Some("s4"), repo.path()),
    );
    assert_eq!(out.status, 0, "unexpected output: {}", out.combined);
    assert_eq!(repo.read_marker("s4"), repo.docs_sha);
}

#[test]
fn t5_round_trip_first_run_allow_no_progress_block_advance_allow() {
    let mut repo = TestRepo::new();
    let payload = mk_json(Some("manual"), Some("s5"), repo.path());

    let out1 = backstop_claude(Some(repo.path()), &payload);
    assert_eq!(out1.status, 0, "first run failed: {}", out1.combined);
    assert_eq!(repo.read_marker("s5"), repo.docs_sha);

    let out2 = backstop_claude(Some(repo.path()), &payload);
    assert_eq!(
        out2.status, 2,
        "second run did not block: {}",
        out2.combined
    );
    assert_eq!(repo.read_marker("s5"), repo.docs_sha);

    repo.add_docs_commit();

    let out3 = backstop_claude(Some(repo.path()), &payload);
    assert_eq!(
        out3.status, 0,
        "third run after commit failed: {}",
        out3.combined
    );
    assert_eq!(repo.read_marker("s5"), repo.docs_sha);
}

#[test]
fn t6a_missing_trigger_field_fails_closed() {
    let repo = TestRepo::new();
    repo.write_marker("s6", &repo.docs_sha);
    let out = backstop_claude(Some(repo.path()), &mk_json(None, Some("s6"), repo.path()));
    assert_claude_block(&out, INVALID_MSG);
}

#[test]
fn t6b_unknown_trigger_value_fails_closed() {
    let repo = TestRepo::new();
    repo.write_marker("s6b", &repo.docs_sha);
    let out = backstop_claude(
        Some(repo.path()),
        &mk_json(Some("bogus"), Some("s6b"), repo.path()),
    );
    assert_claude_block(&out, INVALID_MSG);
}

#[test]
fn t6c_obsolete_compaction_trigger_field_ignored_fails_closed() {
    let repo = TestRepo::new();
    repo.write_marker("s6c", &repo.docs_sha);
    let payload = serde_json::json!({
        "compaction_trigger": "manual",
        "session_id": "s6c",
        "cwd": repo.path(),
    })
    .to_string();
    let out = backstop_claude(Some(repo.path()), &payload);
    assert_claude_block(&out, INVALID_MSG);
}

#[test]
fn t6d_trigger_wrong_json_type_fails_closed() {
    let repo = TestRepo::new();
    let payload = serde_json::json!({
        "trigger": 7,
        "session_id": "s6d",
        "cwd": repo.path(),
    })
    .to_string();
    let out = backstop_claude(Some(repo.path()), &payload);
    assert_eq!(out.status, 2, "unexpected output: {}", out.combined);
}

#[test]
fn t6e_invalid_json_fails_closed() {
    let neutral = common::TempDir::new("loom-precompact-neutral");
    let out = backstop_claude(Some(neutral.path()), "not json");
    assert_claude_block(&out, INVALID_MSG);
}

#[test]
fn t6f_malformed_on_codex_wire_uses_json_envelope() {
    let neutral = common::TempDir::new("loom-precompact-neutral");
    let out = backstop_codex(Some(neutral.path()), "not json");
    assert_codex_block(&out, INVALID_MSG);
}

#[test]
fn t7a_missing_session_id_fails_closed() {
    let repo = TestRepo::new();
    let out = backstop_claude(
        Some(repo.path()),
        &mk_json(Some("manual"), None, repo.path()),
    );
    assert_claude_block(&out, INVALID_MSG);
}

#[test]
fn t7b_session_id_with_path_separator_fails_closed_without_creating_dir() {
    let repo = TestRepo::new();
    let out = backstop_claude(
        Some(repo.path()),
        &mk_json(Some("manual"), Some("../../etc"), repo.path()),
    );
    assert_claude_block(&out, INVALID_MSG);
    assert!(
        !repo.path().join(".git/loom/precompact").exists(),
        "precompact directory should not exist after path-traversal session_id"
    );
}

#[test]
fn t7c_session_id_with_embedded_whitespace_fails_closed() {
    let repo = TestRepo::new();
    let out = backstop_claude(
        Some(repo.path()),
        &mk_json(Some("manual"), Some("s x"), repo.path()),
    );
    assert_eq!(out.status, 2, "unexpected output: {}", out.combined);
}

#[test]
fn t7d_session_id_over_length_bound_fails_closed() {
    let repo = TestRepo::new();
    let long = "a".repeat(129);
    let out = backstop_claude(
        Some(repo.path()),
        &mk_json(Some("manual"), Some(&long), repo.path()),
    );
    assert_eq!(out.status, 2, "unexpected output: {}", out.combined);
}

#[test]
fn t7e_session_id_at_exact_length_bound_128_is_accepted() {
    let repo = TestRepo::new();
    let long = "a".repeat(128);
    let out = backstop_claude(
        Some(repo.path()),
        &mk_json(Some("manual"), Some(&long), repo.path()),
    );
    assert_eq!(out.status, 0, "unexpected output: {}", out.combined);
    assert_eq!(repo.read_marker(&long), repo.docs_sha);
}

#[test]
fn t8a_not_a_git_repo_fails_open() {
    let not_repo = common::TempDir::new("loom-precompact-notrepo");
    let out = backstop_claude(
        Some(not_repo.path()),
        &mk_json(Some("manual"), Some("s8"), not_repo.path()),
    );
    assert_eq!(out.status, 0, "unexpected output: {}", out.combined);
}

#[test]
fn t8b_empty_stdin_fails_open() {
    let neutral = common::TempDir::new("loom-precompact-neutral");
    let root = real_plugin_root();
    let out = run_hook(
        Some(neutral.path()),
        &[("CLAUDE_PLUGIN_ROOT", Some(root.as_str()))],
        None,
    );
    assert_eq!(out.status, 0, "unexpected output: {}", out.combined);
}

#[test]
fn t9_jq_absent_still_validates_and_blocks_stalled_manual_compaction() {
    let repo = TestRepo::new();
    repo.write_marker("s9", &repo.docs_sha);
    let stub = common::TempDir::new("loom-precompact-nojq");

    for tool in [
        "cat", "grep", "sed", "tr", "head", "date", "mkdir", "printf", "dirname", "mv", "tail",
    ] {
        for dir in ["/usr/bin", "/bin"] {
            let candidate = Path::new(dir).join(tool);
            if candidate.is_file() {
                symlink(&candidate, stub.path().join(tool))
                    .unwrap_or_else(|e| panic!("failed to symlink {tool}: {e}"));
                break;
            }
        }
    }

    let git_path = std::env::var_os("PATH")
        .and_then(|p| {
            std::env::split_paths(&p)
                .map(|dir| dir.join("git"))
                .find(|cand| cand.is_file())
        })
        .expect("git must exist on PATH");
    symlink(&git_path, stub.path().join("git")).expect("failed to symlink git into stub dir");

    let stub_path = stub.path().to_string_lossy().into_owned();
    let root = real_plugin_root();
    let input = format!("{}\n", mk_json(Some("manual"), Some("s9"), repo.path()));
    let out = run_hook(
        Some(repo.path()),
        &[
            ("PATH", Some(stub_path.as_str())),
            ("CLAUDE_PLUGIN_ROOT", Some(root.as_str())),
            ("LOOM_ROLE", Some("orchestrator")),
        ],
        Some(input.as_bytes()),
    );
    assert_eq!(out.status, 2, "unexpected output: {}", out.combined);
}

#[test]
fn t10_cwd_independence_uses_cwd_from_json() {
    let repo = TestRepo::new();
    repo.write_marker("s10", &repo.docs_sha);
    let other_dir = common::TempDir::new("loom-precompact-otherdir");
    let out = backstop_claude(
        Some(other_dir.path()),
        &mk_json(Some("manual"), Some("s10"), repo.path()),
    );
    assert_eq!(out.status, 2, "unexpected output: {}", out.combined);
}

#[test]
fn t11_concurrent_independent_sessions_never_share_state() {
    let repo = TestRepo::new();
    repo.write_marker("s11a", &repo.docs_sha);

    let out_b = backstop_claude(
        Some(repo.path()),
        &mk_json(Some("manual"), Some("s11b"), repo.path()),
    );
    assert_eq!(out_b.status, 0, "s11b failed: {}", out_b.combined);
    assert_eq!(repo.read_marker("s11b"), repo.docs_sha);

    let out_a = backstop_claude(
        Some(repo.path()),
        &mk_json(Some("manual"), Some("s11a"), repo.path()),
    );
    assert_eq!(out_a.status, 2, "s11a did not block: {}", out_a.combined);
}

#[test]
fn t12_auto_log_capped_at_loom_precompact_log_cap() {
    let repo = TestRepo::new();
    repo.write_marker("s12", &repo.docs_sha);
    let root = real_plugin_root();
    let input = format!("{}\n", mk_json(Some("auto"), Some("s12"), repo.path()));
    for _ in 0..5 {
        let out = run_hook(
            Some(repo.path()),
            &[
                ("CLAUDE_PLUGIN_ROOT", Some(root.as_str())),
                ("LOOM_ROLE", Some("orchestrator")),
                ("LOOM_PRECOMPACT_LOG_CAP", Some("3")),
            ],
            Some(input.as_bytes()),
        );
        assert_eq!(out.status, 0, "unexpected output: {}", out.combined);
    }
    let log = fs::read_to_string(repo.session_dir("s12").join("log")).expect("read log");
    assert_eq!(log.lines().count(), 3, "unexpected log contents: {log:?}");
}

#[test]
fn t13_interrupted_marker_write_leaves_prior_marker_intact() {
    let repo = TestRepo::new();
    repo.write_marker("s13", "0000000000000000000000000000000000000000");
    common::write_file(&repo.session_dir("s13").join(".tmp.stray.123"), "garbage");

    let out = backstop_claude(
        Some(repo.path()),
        &mk_json(Some("manual"), Some("s13"), repo.path()),
    );
    assert_eq!(out.status, 0, "unexpected output: {}", out.combined);
    assert_eq!(repo.read_marker("s13"), repo.docs_sha);
}

#[test]
fn t7f_session_id_with_single_dots_accepted() {
    let repo = TestRepo::new();
    let out = backstop_claude(
        Some(repo.path()),
        &mk_json(Some("manual"), Some("sess.1.a"), repo.path()),
    );
    assert_eq!(out.status, 0, "unexpected output: {}", out.combined);
    assert_eq!(repo.read_marker("sess.1.a"), repo.docs_sha);
}

#[test]
fn t7g_session_id_containing_double_dot_fails_closed() {
    let repo = TestRepo::new();
    let out = backstop_claude(
        Some(repo.path()),
        &mk_json(Some("manual"), Some("sess..1"), repo.path()),
    );
    assert_claude_block(&out, INVALID_MSG);
}

#[test]
fn t7h_session_id_with_leading_non_alphanumeric_fails_closed() {
    let repo = TestRepo::new();
    for bad in ["-bad", ".hidden", "_bad"] {
        let out = backstop_claude(
            Some(repo.path()),
            &mk_json(Some("manual"), Some(bad), repo.path()),
        );
        assert_eq!(
            out.status, 2,
            "expected status 2 for {bad:?}, got {}: {}",
            out.status, out.combined
        );
    }
    assert!(
        !repo.path().join(".git/loom/precompact").exists(),
        "precompact directory should not exist after invalid session_ids"
    );
}

#[test]
fn t7i_non_string_json_session_id_fails_closed() {
    let repo = TestRepo::new();
    let payload = serde_json::json!({
        "trigger": "manual",
        "session_id": 123,
        "cwd": repo.path(),
    })
    .to_string();
    let out = backstop_claude(Some(repo.path()), &payload);
    assert_claude_block(&out, INVALID_MSG);
}

#[test]
fn t12b_auto_log_record_shape_and_no_tmp_files() {
    let repo = TestRepo::new();
    repo.write_marker("s12b", &repo.docs_sha);
    let out = backstop_claude(
        Some(repo.path()),
        &mk_json(Some("auto"), Some("s12b"), repo.path()),
    );
    assert_eq!(out.status, 0, "unexpected output: {}", out.combined);

    let sdir = repo.session_dir("s12b");
    let line = fs::read_to_string(sdir.join("log"))
        .expect("read log")
        .trim_end_matches('\n')
        .to_string();
    let pattern = format!(
        r"^[0-9]{{4}}-[0-9]{{2}}-[0-9]{{2}}T[0-9:]{{8}}Z\ts12b\t{}$",
        regex::escape(&repo.docs_sha)
    );
    let re = Regex::new(&pattern).expect("valid regex");
    assert!(
        re.is_match(&line),
        "log line {line:?} did not match pattern {pattern}"
    );
    assert_no_tmp_files(&sdir);
}

#[test]
fn t12b_auto_log_no_non_tab_control_bytes_and_honors_cap() {
    let repo = TestRepo::new();
    repo.write_marker("s12b", &repo.docs_sha);
    let log_path = repo.session_dir("s12b").join("log");
    let root = real_plugin_root();
    let input = format!("{}\n", mk_json(Some("auto"), Some("s12b"), repo.path()));

    for _ in 0..6 {
        let out = run_hook(
            Some(repo.path()),
            &[
                ("CLAUDE_PLUGIN_ROOT", Some(root.as_str())),
                ("LOOM_ROLE", Some("orchestrator")),
                ("LOOM_PRECOMPACT_LOG_CAP", Some("5")),
            ],
            Some(input.as_bytes()),
        );
        assert_eq!(out.status, 0, "unexpected output: {}", out.combined);
    }

    let bytes = fs::read(&log_path).expect("read log bytes");
    let line_count = bytes.iter().filter(|&&b| b == b'\n').count();
    assert_eq!(line_count, 5, "expected 5 log lines");
    assert!(
        !bytes
            .iter()
            .any(|&b| matches!(b, 0x00..=0x08 | 0x0b..=0x1f | 0x7f)),
        "log contains forbidden ASCII control bytes: {:?}",
        bytes
    );
}

#[test]
fn t12b_invalid_or_leading_zero_log_cap_falls_back_to_200() {
    let repo = TestRepo::new();
    repo.write_marker("s12c", &repo.docs_sha);
    let log_path = repo.session_dir("s12c").join("log");
    let root = real_plugin_root();
    let input = format!("{}\n", mk_json(Some("auto"), Some("s12c"), repo.path()));
    let seed: String = (1..=250).map(|n| format!("{n}\n")).collect();

    for cap in ["abc", "08", "0", "-3", ""] {
        common::write_file(&log_path, &seed);
        let out = run_hook(
            Some(repo.path()),
            &[
                ("CLAUDE_PLUGIN_ROOT", Some(root.as_str())),
                ("LOOM_ROLE", Some("orchestrator")),
                ("LOOM_PRECOMPACT_LOG_CAP", Some(cap)),
            ],
            Some(input.as_bytes()),
        );
        assert_eq!(out.status, 0, "cap {cap:?} failed: {}", out.combined);
        let actual = fs::read_to_string(&log_path).expect("read log");
        assert_eq!(
            actual.lines().count(),
            200,
            "expected fallback cap 200 for LOOM_PRECOMPACT_LOG_CAP={cap:?}"
        );
    }
}

#[test]
fn t14_coordinated_session_allow_block_with_remediation_advance_unblocks() {
    let repo = TestRepo::new();
    repo.coord("session-start", "sc1", "");
    let payload = mk_json(Some("manual"), Some("sc1"), repo.path());

    let out1 = backstop_claude(Some(repo.path()), &payload);
    assert_eq!(out1.status, 0, "first run failed: {}", out1.combined);
    assert!(
        repo.read_marker("sc1").starts_with("checkpoint:"),
        "expected checkpoint: prefix in marker"
    );

    let msg = "loom write-ahead backstop: session checkpoint has not advanced before manual compaction (ADR 0013); write an advanced checkpoint via loom-coord checkpoint-write --session sc1, then retry.";
    let out2 = backstop_claude(Some(repo.path()), &payload);
    assert_claude_block(&out2, msg);

    let out2_codex = backstop_codex(Some(repo.path()), &payload);
    assert_codex_block(&out2_codex, msg);

    repo.coord("checkpoint-write", "sc1", "state-1");
    let out3 = backstop_claude(Some(repo.path()), &payload);
    assert_eq!(out3.status, 0, "advance failed: {}", out3.combined);

    // Rewriting identical checkpoint bytes does not advance.
    repo.coord("checkpoint-write", "sc1", "state-1");
    let out4 = backstop_claude(Some(repo.path()), &payload);
    assert_eq!(
        out4.status, 2,
        "identical checkpoint should still block: {}",
        out4.combined
    );

    repo.coord("checkpoint-write", "sc1", "state-2");
    let out5 = backstop_claude(Some(repo.path()), &payload);
    assert_eq!(out5.status, 0, "state-2 advance failed: {}", out5.combined);
}

#[test]
fn t15_coordinated_session_advance_never_unblocks_another() {
    let mut repo = TestRepo::new();
    repo.coord("session-start", "sA", "");
    repo.coord("session-start", "sB", "");

    let payload_a = mk_json(Some("manual"), Some("sA"), repo.path());
    let payload_b = mk_json(Some("manual"), Some("sB"), repo.path());

    assert_eq!(backstop_claude(Some(repo.path()), &payload_a).status, 0);
    assert_eq!(backstop_claude(Some(repo.path()), &payload_b).status, 0);

    repo.coord("checkpoint-write", "sA", "advanced");
    repo.add_docs_commit();

    assert_eq!(backstop_claude(Some(repo.path()), &payload_a).status, 0);
    assert_eq!(backstop_claude(Some(repo.path()), &payload_b).status, 2);
}

#[test]
fn t16_coordinated_session_dir_without_checkpoint_records_checkpoint_none() {
    let repo = TestRepo::new();
    repo.coord("session-start", "sc16", "");
    let chk = repo.path().join(".git/loom/session-sc16/checkpoint");
    let _ = fs::remove_file(&chk);

    let payload = mk_json(Some("manual"), Some("sc16"), repo.path());
    let out1 = backstop_claude(Some(repo.path()), &payload);
    assert_eq!(out1.status, 0, "first run failed: {}", out1.combined);
    assert_eq!(repo.read_marker("sc16"), "checkpoint:none");

    let out2 = backstop_claude(Some(repo.path()), &payload);
    assert_eq!(out2.status, 2, "expected block: {}", out2.combined);
    assert!(
        out2.stderr
            .contains("loom-coord checkpoint-write --session sc16"),
        "expected remediation hint in stderr: {:?}",
        out2.stderr
    );

    repo.coord("checkpoint-write", "sc16", "advance-from-none");
    let out3 = backstop_claude(Some(repo.path()), &payload);
    assert_eq!(
        out3.status, 0,
        "advance from none failed: {}",
        out3.combined
    );
    let advanced_marker = repo.read_marker("sc16");
    assert!(advanced_marker.starts_with("checkpoint:"));
    assert_ne!(advanced_marker, "checkpoint:none");
}

#[test]
fn t17_concurrent_compactions_across_sessions_keep_markers_intact() {
    let repo = TestRepo::new();
    repo.coord("session-start", "s-adv", "");
    repo.coord("session-start", "s-stale", "");

    let payload_adv = mk_json(Some("manual"), Some("s-adv"), repo.path());
    let payload_stale = mk_json(Some("manual"), Some("s-stale"), repo.path());

    assert_eq!(backstop_claude(Some(repo.path()), &payload_adv).status, 0);
    assert_eq!(backstop_claude(Some(repo.path()), &payload_stale).status, 0);

    repo.coord("checkpoint-write", "s-adv", "next");

    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(12);
        for _ in 0..6 {
            for (sid, payload) in [("s-adv", &payload_adv), ("s-stale", &payload_stale)] {
                let repo_path = repo.path();
                handles.push(scope.spawn(move || {
                    let out = backstop_claude(Some(repo_path), payload);
                    assert!(
                        out.status == 0 || out.status == 2,
                        "unexpected status {} for {sid}: {}",
                        out.status,
                        out.combined
                    );
                }));
            }
        }
        for h in handles {
            h.join().expect("worker thread panicked");
        }
    });

    assert!(repo.read_marker("s-adv").starts_with("checkpoint:"));
    assert!(repo.read_marker("s-stale").starts_with("checkpoint:"));
    assert_no_tmp_files(&repo.path().join(".git/loom/precompact"));

    assert_eq!(backstop_claude(Some(repo.path()), &payload_stale).status, 2);
    assert_eq!(backstop_claude(Some(repo.path()), &payload_adv).status, 2);
}

#[test]
fn t18_linked_worktree_resolves_common_git_dir() {
    let (parent, repo) = TestRepo::new_in_subdir("repo");
    let wt_dir = parent.path().join("repo-wt");
    let wt_str = wt_dir.to_string_lossy().into_owned();
    let add_wt = common::git(
        repo.path(),
        &["worktree", "add", "-q", &wt_str, "-b", "wt-branch"],
    );
    assert_eq!(
        add_wt.status, 0,
        "git worktree add failed: {}",
        add_wt.combined
    );

    let payload = mk_json(Some("manual"), Some("s18"), &wt_dir);
    let out1 = backstop_claude(Some(&wt_dir), &payload);
    assert_eq!(out1.status, 0, "first run failed: {}", out1.combined);
    assert!(
        repo.path()
            .join(".git/loom/precompact/s18/marker")
            .is_file(),
        "expected marker in common git dir"
    );

    let out2 = backstop_claude(Some(&wt_dir), &payload);
    assert_eq!(
        out2.status, 2,
        "second run did not block: {}",
        out2.combined
    );

    let rm_wt = common::git(repo.path(), &["worktree", "remove", "--force", &wt_str]);
    assert_eq!(
        rm_wt.status, 0,
        "git worktree remove failed: {}",
        rm_wt.combined
    );
}

#[test]
fn red_green_recognized_trigger_proceeds_while_unrecognized_rejected() {
    let repo = TestRepo::new();
    repo.write_marker("rg1", "0000000000000000000000000000000000000000");
    let ok = backstop_claude(
        Some(repo.path()),
        &mk_json(Some("manual"), Some("rg1"), repo.path()),
    );
    assert_eq!(ok.status, 0, "recognized trigger failed: {}", ok.combined);

    let bad = backstop_claude(
        Some(repo.path()),
        &mk_json(Some("weird"), Some("rg2"), repo.path()),
    );
    assert_eq!(
        bad.status, 2,
        "unrecognized trigger should fail: {}",
        bad.combined
    );
}

#[test]
fn fixture_claude_pre_compact_allow() {
    assert_fixture("claude", "allow");
}

#[test]
fn fixture_claude_pre_compact_block() {
    assert_fixture("claude", "block");
}

#[test]
fn fixture_claude_pre_compact_malformed() {
    assert_fixture("claude", "malformed");
}

#[test]
fn fixture_codex_pre_compact_allow() {
    assert_fixture("codex", "allow");
}

#[test]
fn fixture_codex_pre_compact_block() {
    assert_fixture("codex", "block");
}

#[test]
fn fixture_codex_pre_compact_malformed() {
    assert_fixture("codex", "malformed");
}

#[test]
fn root_dual_identical_plugin_and_claude_roots_selects_codex() {
    let repo = TestRepo::new();
    let root = real_plugin_root();
    let payload = mk_json(Some("manual"), Some("s-both"), repo.path());
    let input = format!("{payload}\n");
    let envs = [
        ("PLUGIN_ROOT", Some(root.as_str())),
        ("CLAUDE_PLUGIN_ROOT", Some(root.as_str())),
        ("LOOM_ROLE", Some("orchestrator")),
    ];

    let out1 = run_hook(Some(repo.path()), &envs, Some(input.as_bytes()));
    assert_eq!(out1.status, 0, "unexpected status: {}", out1.combined);
    assert!(
        out1.combined.is_empty(),
        "expected empty output on first-run allow, got: {:?}",
        out1.combined
    );

    // Second run hits no-progress manual and proves Codex wire was selected.
    let out2 = run_hook(Some(repo.path()), &envs, Some(input.as_bytes()));
    assert_codex_block(&out2, DOCS_BLOCK_MSG);
}

#[test]
fn root_multiple_distinct_valid_roots_fail_closed() {
    let repo = TestRepo::new();
    let second_root = common::TempDir::new("loom-second-root");
    common::write_file(
        &second_root.path().join(".claude-plugin/plugin.json"),
        "{\"name\":\"loom\",\"version\":\"0.3.0\"}\n",
    );

    let real_root = real_plugin_root();
    let second_str = second_root.path().to_string_lossy().into_owned();
    let input = format!("{}\n", mk_json(Some("manual"), Some("s-both"), repo.path()));

    let out = run_hook(
        Some(repo.path()),
        &[
            ("PLUGIN_ROOT", Some(real_root.as_str())),
            ("CLAUDE_PLUGIN_ROOT", Some(second_str.as_str())),
        ],
        Some(input.as_bytes()),
    );
    assert_claude_block(&out, INVALID_MSG);
}

#[test]
fn herdr_root_retired_lone_herdr_plugin_root_fails_closed() {
    let neutral = common::TempDir::new("loom-precompact-neutral");
    let real_root = real_plugin_root();
    let payload = mk_json(Some("manual"), Some("s-herdr"), neutral.path());
    let input = format!("{payload}\n");
    let out = run_hook(
        Some(neutral.path()),
        &[("HERDR_PLUGIN_ROOT", Some(real_root.as_str()))],
        Some(input.as_bytes()),
    );
    assert_claude_block(&out, INVALID_MSG);
}

#[test]
fn non_loom_session_allows_repeated_manual_compaction_even_with_stale_marker() {
    let repo = TestRepo::new();
    let root = real_plugin_root();
    repo.write_marker("s-human", &repo.docs_sha);
    let stale_input = format!(
        "{}\n",
        mk_json(Some("manual"), Some("s-human"), repo.path())
    );

    let out_claude = run_hook(
        Some(repo.path()),
        &[("CLAUDE_PLUGIN_ROOT", Some(root.as_str()))],
        Some(stale_input.as_bytes()),
    );
    assert_eq!(
        out_claude.status, 0,
        "unexpected output: {}",
        out_claude.combined
    );
    assert!(
        out_claude.stdout.is_empty(),
        "stdout: {:?}",
        out_claude.stdout
    );
    assert!(
        out_claude.stderr.is_empty(),
        "stderr: {:?}",
        out_claude.stderr
    );

    let out_codex = run_hook(
        Some(repo.path()),
        &[("PLUGIN_ROOT", Some(root.as_str()))],
        Some(stale_input.as_bytes()),
    );
    assert_eq!(
        out_codex.status, 0,
        "unexpected output: {}",
        out_codex.combined
    );
    assert!(
        out_codex.stdout.is_empty(),
        "stdout: {:?}",
        out_codex.stdout
    );
    assert!(
        out_codex.stderr.is_empty(),
        "stderr: {:?}",
        out_codex.stderr
    );

    let fresh_input = format!(
        "{}\n",
        mk_json(Some("manual"), Some("s-human-fresh"), repo.path())
    );
    let out_fresh = run_hook(
        Some(repo.path()),
        &[("CLAUDE_PLUGIN_ROOT", Some(root.as_str()))],
        Some(fresh_input.as_bytes()),
    );
    assert_eq!(
        out_fresh.status, 0,
        "unexpected output: {}",
        out_fresh.combined
    );
    assert!(
        out_fresh.stdout.is_empty(),
        "stdout: {:?}",
        out_fresh.stdout
    );
    assert!(
        out_fresh.stderr.is_empty(),
        "stderr: {:?}",
        out_fresh.stderr
    );
    assert!(
        !repo.session_dir("s-human-fresh").exists(),
        "non-Loom session should not create precompact state directory"
    );
}

#[test]
fn coordinated_session_blocks_stalled_manual_compaction_even_without_loom_role() {
    let repo = TestRepo::new();
    let root = real_plugin_root();
    repo.coord("session-start", "sc-norole", "");
    let input = format!(
        "{}\n",
        mk_json(Some("manual"), Some("sc-norole"), repo.path())
    );
    let envs = [("CLAUDE_PLUGIN_ROOT", Some(root.as_str()))];

    let out1 = run_hook(Some(repo.path()), &envs, Some(input.as_bytes()));
    assert_eq!(out1.status, 0, "first run failed: {}", out1.combined);
    assert!(
        repo.read_marker("sc-norole").starts_with("checkpoint:"),
        "expected checkpoint: prefix in marker"
    );

    let out2 = run_hook(Some(repo.path()), &envs, Some(input.as_bytes()));
    let msg = "loom write-ahead backstop: session checkpoint has not advanced before manual compaction (ADR 0013); write an advanced checkpoint via loom-coord checkpoint-write --session sc-norole, then retry.";
    assert_claude_block(&out2, msg);
}

#[test]
fn loom_role_session_blocks_stalled_manual_compaction_for_non_orchestrator_roles() {
    let repo = TestRepo::new();
    let root = real_plugin_root();
    let input = format!("{}\n", mk_json(Some("manual"), Some("s-dev"), repo.path()));
    let envs = [
        ("CLAUDE_PLUGIN_ROOT", Some(root.as_str())),
        ("LOOM_ROLE", Some("developer")),
    ];

    let out1 = run_hook(Some(repo.path()), &envs, Some(input.as_bytes()));
    assert_eq!(out1.status, 0, "first run failed: {}", out1.combined);
    assert_eq!(repo.read_marker("s-dev"), repo.docs_sha);

    let out2 = run_hook(Some(repo.path()), &envs, Some(input.as_bytes()));
    assert_claude_block(&out2, DOCS_BLOCK_MSG);
}
