use crate::common;

use std::fs;
use std::path::PathBuf;

const CLEANED_ENV_VARS: &[&str] = &[
    "LOOM_SYSTEMONE_ENABLED",
    "LOOM_SYSTEMONE_URL",
    "LOOM_SYSTEMONE_API_KEY",
    "TYPESAFE_API_KEY",
    "LOOM_SYSTEMONE_MODEL",
    "LOOM_SYSTEMONE_MAX_BYTES",
    "LOOM_SYSTEMONE_KEYCHAIN_SERVICE",
    "LOOM_SYSTEMONE_KEYCHAIN_ACCOUNT",
    "LOOM_DECIDE_OS_OVERRIDE",
    "LOOM_DECIDE_CURL_BIN",
    "LOOM_DECIDE_SECURITY_BIN",
    "LOOM_DECIDE_OSASCRIPT_BIN",
    "LOOM_DECIDE_POWERSHELL_BIN",
    "LOOM_DECIDE_SECRET_TOOL_BIN",
    "MOCK_SYSTEMONE_RESPONSE",
];

struct DecideEnv {
    work: common::TempDir,
    plan: PathBuf,
    diff: PathBuf,
    attempts: PathBuf,
    curl_stub: PathBuf,
    curl_log: PathBuf,
}

impl DecideEnv {
    fn new() -> Self {
        let work = common::TempDir::new("loom-decide");
        let plan = work.path().join("slice-plan.md");
        let diff = work.path().join("slice.diff");
        let attempts = work.path().join("attempts.jsonl");
        let curl_stub = work.path().join("curl-stub");
        let curl_log = work.path().join("curl-args.log");

        let mut plan_text = String::from(
            "---\nid: test-slice\nstatus: approved\n---\n# Test Slice\n\n## Context and narrative background\n\n",
        );
        for i in 1..=60 {
            plan_text.push_str(&format!(
                "Paragraph {i}: This is extensive architectural prose explaining historical context, prior art, and verbose background discussion that is useful for human readers but redundant for a structured decision model.\n\n"
            ));
        }
        plan_text.push_str(
            "## Acceptance criteria\n\n- [ ] Gate passes with 0 errors\n- [ ] Skeleton compression achieves >= 80% reduction\n\n",
        );
        plan_text.push_str("## Long narrative rationale\n\n");
        for i in 1..=40 {
            plan_text.push_str(&format!(
                "More verbose rationale line {i} discussing hypothetical alternatives that were not selected.\n"
            ));
        }
        plan_text.push_str(
            "\n## Files to touch\n\n- `plugins/loom/bin/loom-decide`\n\n## Verification\n\n- `bats plugins/loom/bin/loom-decide.bats`\n",
        );
        common::write_file(&plan, &plan_text);

        common::write_file(
            &diff,
            "--- a/plugins/loom/bin/loom-decide\n+++ b/plugins/loom/bin/loom-decide\n@@ -1,0 +1,2 @@\n+#!/usr/bin/env bash\n+set -u\n",
        );

        common::write_file(
            &attempts,
            "{\"attempt\":1,\"gate_exit\":2,\"summary\":\"failed test\"}\n{\"attempt\":2,\"gate_exit\":2,\"summary\":\"failed same test\"}\n",
        );

        common::write_executable(
            &curl_stub,
            "#!/usr/bin/env bash\nset -u\nprintf '%s\\n' \"$@\" >\"$TEST_CURL_LOG\"\nprintf '%s\\n' \"${MOCK_SYSTEMONE_RESPONSE:-}\"\n",
        );

        Self {
            work,
            plan,
            diff,
            attempts,
            curl_stub,
            curl_log,
        }
    }

    fn run(
        &self,
        args: &[&str],
        extra_envs: &[(&str, Option<&str>)],
        stdin: Option<&[u8]>,
    ) -> common::CmdOutput {
        let curl_log_str = self.curl_log.to_string_lossy().into_owned();
        let mut envs: Vec<(&str, Option<&str>)> =
            Vec::with_capacity(CLEANED_ENV_VARS.len() + 1 + extra_envs.len());
        for &key in CLEANED_ENV_VARS {
            envs.push((key, None));
        }
        envs.push(("TEST_CURL_LOG", Some(&curl_log_str)));
        envs.extend_from_slice(extra_envs);
        common::run_shim("plugins/loom/bin/loom-decide", args, None, &envs, stdin)
    }

    fn run_enabled(
        &self,
        args: &[&str],
        mock_resp: &str,
        extra_envs: &[(&str, Option<&str>)],
    ) -> common::CmdOutput {
        let curl_stub_str = self.curl_stub.to_string_lossy().into_owned();
        let mut envs = vec![
            ("LOOM_SYSTEMONE_ENABLED", Some("1")),
            ("LOOM_SYSTEMONE_API_KEY", Some("ts-test-key")),
            ("LOOM_DECIDE_CURL_BIN", Some(curl_stub_str.as_str())),
            ("MOCK_SYSTEMONE_RESPONSE", Some(mock_resp)),
        ];
        envs.extend_from_slice(extra_envs);
        self.run(args, &envs, None)
    }

    fn read_curl_log(&self) -> String {
        fs::read_to_string(&self.curl_log)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", self.curl_log.display()))
    }
}

#[test]
fn invocation_relative_path_is_rejected_fail_closed() {
    let ctx = DecideEnv::new();
    let bin_dir = common::repo_root().join("plugins/loom/bin");
    let loom_bin = common::loom_bin();
    let loom_bin_str = loom_bin.to_string_lossy().into_owned();
    let plan_str = ctx.plan.to_string_lossy().into_owned();

    let out = common::run_bash_c(
        "./loom-decide skeleton-doc \"$1\"",
        &[&plan_str],
        Some(&bin_dir),
        &[("LOOM_BIN", Some(&loom_bin_str))],
        None,
    );
    assert_eq!(out.status, 2, "expected exit 2, got: {}", out.combined);
    assert!(
        out.combined.contains("must be invoked by absolute path"),
        "expected relative path error, got: {}",
        out.combined
    );
}

#[test]
fn usage_missing_subcommand_exits_1() {
    let ctx = DecideEnv::new();
    let out = ctx.run(&[], &[], None);
    assert_eq!(out.status, 1, "expected exit 1, got: {}", out.combined);
}

#[test]
fn skeleton_doc_deterministically_strips_narrative_prose_with_at_least_80_pct_reduction() {
    let ctx = DecideEnv::new();
    let plan_str = ctx.plan.to_string_lossy().into_owned();
    let out = ctx.run(&["skeleton-doc", &plan_str], &[], None);
    assert_eq!(out.status, 0, "skeleton-doc failed: {}", out.combined);
    assert!(out.stdout.contains("id: test-slice"), "{}", out.stdout);
    assert!(
        out.stdout.contains("## Acceptance criteria"),
        "{}",
        out.stdout
    );
    assert!(out.stdout.contains("## Files to touch"), "{}", out.stdout);
    assert!(out.stdout.contains("## Verification"), "{}", out.stdout);
    assert!(!out.stdout.contains("Paragraph 1:"), "{}", out.stdout);
    assert!(
        !out.stdout.contains("More verbose rationale"),
        "{}",
        out.stdout
    );

    let raw_bytes = fs::read(&ctx.plan).expect("read plan").len();
    let skel_bytes = out.trimmed_stdout().len();
    assert!(
        skel_bytes * 5 <= raw_bytes,
        "expected >=80% reduction: skel_bytes={skel_bytes}, raw_bytes={raw_bytes}"
    );
}

#[test]
fn skeleton_diff_extracts_git_diff_stat_and_u0_from_git_repo() {
    let ctx = DecideEnv::new();
    let repo = ctx.work.path().join("repo");
    fs::create_dir_all(&repo).expect("create repo dir");
    common::init_git_repo(&repo);

    let mut content = String::new();
    for i in 1..=50 {
        content.push_str(&format!("{i}\n"));
    }
    common::write_file(&repo.join("file.txt"), &content);
    let add = common::git(&repo, &["add", "file.txt"]);
    assert_eq!(add.status, 0, "git add failed: {}", add.combined);
    let commit = common::git_env(
        &repo,
        &["commit", "-q", "-m", "initial"],
        &[
            ("GIT_AUTHOR_NAME", Some("Test")),
            ("GIT_AUTHOR_EMAIL", Some("test@example.com")),
            ("GIT_COMMITTER_NAME", Some("Test")),
            ("GIT_COMMITTER_EMAIL", Some("test@example.com")),
        ],
    );
    assert_eq!(commit.status, 0, "git commit failed: {}", commit.combined);

    let modified = content.replace("\n25\n", "\n25-modified\n");
    common::write_file(&repo.join("file.txt"), &modified);

    let repo_str = repo.to_string_lossy().into_owned();
    let out = ctx.run(&["skeleton-diff", &repo_str, "HEAD"], &[], None);
    assert_eq!(out.status, 0, "skeleton-diff failed: {}", out.combined);
    assert!(
        out.stdout.contains("### git diff --stat (HEAD)"),
        "{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("### git diff -U0 (HEAD)"),
        "{}",
        out.stdout
    );
    assert!(out.stdout.contains("-25"), "{}", out.stdout);
    assert!(out.stdout.contains("+25-modified"), "{}", out.stdout);
    assert!(!out.stdout.contains("\n 10\n"), "{}", out.stdout);
}

#[test]
fn disabled_mode_default_skips_cleanly_exit_0() {
    let ctx = DecideEnv::new();
    let plan_str = ctx.plan.to_string_lossy().into_owned();
    let diff_str = ctx.diff.to_string_lossy().into_owned();

    let out = ctx.run(
        &["eval-audit", "--plan", &plan_str, "--diff", &diff_str],
        &[("LOOM_SYSTEMONE_ENABLED", Some("0"))],
        None,
    );
    assert_eq!(out.status, 0, "{}", out.combined);
    let json = out.json();
    assert_eq!(json["status"], "skipped");
    assert_eq!(json["reason"], "systemone_disabled");
}

#[test]
fn disabled_mode_require_fails_closed_exit_2() {
    let ctx = DecideEnv::new();
    let plan_str = ctx.plan.to_string_lossy().into_owned();
    let diff_str = ctx.diff.to_string_lossy().into_owned();

    let out = ctx.run(
        &[
            "eval-audit",
            "--plan",
            &plan_str,
            "--diff",
            &diff_str,
            "--require",
        ],
        &[("LOOM_SYSTEMONE_ENABLED", Some("0"))],
        None,
    );
    assert_eq!(out.status, 2, "{}", out.combined);
    assert!(out.stdout.contains("\"status\":\"fail\""), "{}", out.stdout);
}

#[test]
fn eval_audit_passes_when_metrics_within_thresholds() {
    let ctx = DecideEnv::new();
    let plan_str = ctx.plan.to_string_lossy().into_owned();
    let diff_str = ctx.diff.to_string_lossy().into_owned();
    let mock_resp = r#"{"id":"sys1_test","model":"jev-latest","results":{"scope_creep":{"noul":0.05,"confidence":0.94},"unproven_acceptance_criteria":{"noul":0.08,"confidence":0.91},"defect_severity":{"score":0.2,"confidence":0.89,"probabilities":[0.82,0.16,0.02,0.0]}}}"#;

    let out = ctx.run_enabled(
        &["eval-audit", "--plan", &plan_str, "--diff", &diff_str],
        mock_resp,
        &[],
    );
    assert_eq!(out.status, 0, "{}", out.combined);
    let json = out.json();
    assert_eq!(json["status"], "pass");
    assert_eq!(json["gate"], "eval-audit");
}

#[test]
fn eval_audit_fails_closed_when_scope_creep_exceeded() {
    let ctx = DecideEnv::new();
    let plan_str = ctx.plan.to_string_lossy().into_owned();
    let diff_str = ctx.diff.to_string_lossy().into_owned();
    let mock_resp = r#"{"results":{"scope_creep":{"noul":0.85,"confidence":0.92},"unproven_acceptance_criteria":{"noul":0.10,"confidence":0.90},"defect_severity":{"score":0.5,"confidence":0.88}}}"#;

    let out = ctx.run_enabled(
        &["eval-audit", "--plan", &plan_str, "--diff", &diff_str],
        mock_resp,
        &[],
    );
    assert_eq!(out.status, 2, "{}", out.combined);
    let json = out.json();
    assert_eq!(json["status"], "fail");
    assert_eq!(json["reasons"][0], "scope_creep_exceeded");
}

#[test]
fn eval_audit_fails_closed_when_defect_severity_or_low_confidence() {
    let ctx = DecideEnv::new();
    let plan_str = ctx.plan.to_string_lossy().into_owned();
    let diff_str = ctx.diff.to_string_lossy().into_owned();
    let mock_resp = r#"{"results":{"scope_creep":{"noul":0.10,"confidence":0.92},"unproven_acceptance_criteria":{"noul":0.10,"confidence":0.90},"defect_severity":{"score":2.4,"confidence":0.50}}}"#;

    let out = ctx.run_enabled(
        &["eval-audit", "--plan", &plan_str, "--diff", &diff_str],
        mock_resp,
        &[],
    );
    assert_eq!(out.status, 2, "{}", out.combined);
    let json = out.json();
    let reasons = json["reasons"].as_array().expect("reasons array");
    assert!(
        reasons.iter().any(|r| r == "defect_severity_exceeded"),
        "{reasons:?}"
    );
    assert!(reasons.iter().any(|r| r == "low_confidence"), "{reasons:?}");
}

#[test]
fn eval_audit_payload_exceeding_max_bytes_triggers_compression_and_long_context() {
    let ctx = DecideEnv::new();
    let plan_str = ctx.plan.to_string_lossy().into_owned();
    let diff_str = ctx.diff.to_string_lossy().into_owned();
    let mock_resp = r#"{"results":{"scope_creep":{"noul":0.05,"confidence":0.94},"unproven_acceptance_criteria":{"noul":0.08,"confidence":0.91},"defect_severity":{"score":0.1,"confidence":0.90}}}"#;

    let out = ctx.run_enabled(
        &["eval-audit", "--plan", &plan_str, "--diff", &diff_str],
        mock_resp,
        &[("LOOM_SYSTEMONE_MAX_BYTES", Some("128"))],
    );
    assert_eq!(out.status, 0, "{}", out.combined);
    let json = out.json();
    assert_eq!(json["compressed"], true);
    assert_eq!(json["long_context"], true);
    let log = ctx.read_curl_log();
    assert!(
        log.contains("TypeSafe-Danger-Zone-Long-Context: true"),
        "{log}"
    );
}

#[test]
fn loop_health_passes_on_low_wheel_spinning_and_retry_local() {
    let ctx = DecideEnv::new();
    let attempts_str = ctx.attempts.to_string_lossy().into_owned();
    let mock_resp = r#"{"results":{"wheel_spinning":{"noul":0.15,"confidence":0.89},"weakened_test_oracle":{"noul":0.02,"confidence":0.95},"next_action":{"choice":"retry_local","confidence":0.88}}}"#;

    let out = ctx.run_enabled(
        &["loop-health", "--attempts", &attempts_str],
        mock_resp,
        &[],
    );
    assert_eq!(out.status, 0, "{}", out.combined);
    let json = out.json();
    assert_eq!(json["status"], "pass");
    assert_eq!(json["next_action"], "retry_local");
}

#[test]
fn loop_health_fails_closed_when_wheel_spinning_or_switch_model_family() {
    let ctx = DecideEnv::new();
    let attempts_str = ctx.attempts.to_string_lossy().into_owned();
    let mock_resp = r#"{"results":{"wheel_spinning":{"noul":0.88,"confidence":0.93},"weakened_test_oracle":{"noul":0.10,"confidence":0.91},"next_action":{"choice":"switch_model_family","confidence":0.90}}}"#;

    let out = ctx.run_enabled(
        &["loop-health", "--attempts", &attempts_str],
        mock_resp,
        &[],
    );
    assert_eq!(out.status, 2, "{}", out.combined);
    let json = out.json();
    assert_eq!(json["status"], "fail");
    assert_eq!(json["next_action"], "switch_model_family");
}

#[test]
fn route_role_deterministically_excludes_author_client_for_code_evaluator() {
    let ctx = DecideEnv::new();
    let plan_str = ctx.plan.to_string_lossy().into_owned();
    let mock_resp = r#"{"results":{"slice_complexity":{"score":1.8,"confidence":0.86},"target_client":{"choice":"claude","confidence":0.85,"probabilities":{"claude":0.55,"codex":0.35,"antigravity":0.10}}}}"#;

    let out = ctx.run_enabled(
        &[
            "route-role",
            "--role",
            "code-evaluator",
            "--state",
            &plan_str,
            "--author-client",
            "claude",
        ],
        mock_resp,
        &[],
    );
    assert_eq!(out.status, 0, "{}", out.combined);
    let json = out.json();
    assert_eq!(json["selected_client"], "codex");
    assert_eq!(json["cross_family_enforced"], true);
}

#[test]
fn endpoint_policy_self_hosted_works_without_api_key_while_typesafe_requires_key() {
    let ctx = DecideEnv::new();
    let attempts_str = ctx.attempts.to_string_lossy().into_owned();
    let curl_stub_str = ctx.curl_stub.to_string_lossy().into_owned();
    let mock_resp = r#"{"results":{"wheel_spinning":{"noul":0.10},"weakened_test_oracle":{"noul":0.05},"next_action":{"choice":"retry_local","confidence":0.90}}}"#;

    let fail_out = ctx.run(
        &["loop-health", "--attempts", &attempts_str],
        &[
            ("LOOM_SYSTEMONE_ENABLED", Some("1")),
            (
                "LOOM_SYSTEMONE_URL",
                Some("https://api.typesafe.ai/v1/systemone"),
            ),
            ("LOOM_SYSTEMONE_API_KEY", Some("")),
            ("TYPESAFE_API_KEY", Some("")),
            (
                "LOOM_DECIDE_SECURITY_BIN",
                Some("/nonexistent-security-bin"),
            ),
            ("LOOM_DECIDE_CURL_BIN", Some(&curl_stub_str)),
            ("MOCK_SYSTEMONE_RESPONSE", Some(mock_resp)),
        ],
        None,
    );
    assert_eq!(fail_out.status, 2, "{}", fail_out.combined);

    let pass_out = ctx.run(
        &["loop-health", "--attempts", &attempts_str],
        &[
            ("LOOM_SYSTEMONE_ENABLED", Some("1")),
            (
                "LOOM_SYSTEMONE_URL",
                Some("http://127.0.0.1:8080/v1/systemone"),
            ),
            ("LOOM_SYSTEMONE_API_KEY", Some("")),
            ("TYPESAFE_API_KEY", Some("")),
            (
                "LOOM_DECIDE_SECURITY_BIN",
                Some("/nonexistent-security-bin"),
            ),
            ("LOOM_DECIDE_CURL_BIN", Some(&curl_stub_str)),
            ("MOCK_SYSTEMONE_RESPONSE", Some(mock_resp)),
        ],
        None,
    );
    assert_eq!(pass_out.status, 0, "{}", pass_out.combined);
}

#[test]
fn keychain_resolves_api_key_from_macos_keychain_when_env_unset() {
    let ctx = DecideEnv::new();
    let sec_stub = ctx.work.path().join("security-stub");
    common::write_executable(
        &sec_stub,
        "#!/usr/bin/env bash\nif [ \"${1:-}\" = \"find-generic-password\" ]; then\n    printf 'kc-secret-key-999\\n'\n    exit 0\nfi\nexit 1\n",
    );

    let attempts_str = ctx.attempts.to_string_lossy().into_owned();
    let sec_stub_str = sec_stub.to_string_lossy().into_owned();
    let curl_stub_str = ctx.curl_stub.to_string_lossy().into_owned();
    let mock_resp = r#"{"answers":{"wheel_spinning":{"noul":0.10},"weakened_test_oracle":{"noul":0.05},"next_action":{"choice":"retry_local","confidence":0.90}}}"#;

    let out = ctx.run(
        &["loop-health", "--attempts", &attempts_str],
        &[
            ("LOOM_SYSTEMONE_ENABLED", Some("1")),
            (
                "LOOM_SYSTEMONE_URL",
                Some("https://api.typesafe.ai/v1/systemone"),
            ),
            ("LOOM_SYSTEMONE_API_KEY", Some("")),
            ("TYPESAFE_API_KEY", Some("")),
            ("LOOM_DECIDE_OS_OVERRIDE", Some("macos")),
            ("LOOM_DECIDE_SECURITY_BIN", Some(&sec_stub_str)),
            ("LOOM_DECIDE_CURL_BIN", Some(&curl_stub_str)),
            ("MOCK_SYSTEMONE_RESPONSE", Some(mock_resp)),
        ],
        None,
    );
    assert_eq!(out.status, 0, "{}", out.combined);
    let log = ctx.read_curl_log();
    assert!(
        log.contains("Authorization: Bearer kc-secret-key-999"),
        "{log}"
    );
}

#[test]
fn config_file_loads_loom_systemone_config_v1_when_env_vars_unset() {
    let ctx = DecideEnv::new();
    let cfg = ctx.work.path().join("systemone-config.json");
    common::write_file(
        &cfg,
        "{\"schema\":\"loom-systemone-config/v1\",\"enabled\":true,\"url\":\"http://127.0.0.1:8080/v1/systemone\",\"model\":\"jev-custom\",\"max_bytes\":16384}\n",
    );

    let attempts_str = ctx.attempts.to_string_lossy().into_owned();
    let cfg_str = cfg.to_string_lossy().into_owned();
    let curl_stub_str = ctx.curl_stub.to_string_lossy().into_owned();
    let mock_resp = r#"{"results":{"wheel_spinning":{"noul":0.10},"weakened_test_oracle":{"noul":0.05},"next_action":{"choice":"retry_local","confidence":0.90}}}"#;

    let out = ctx.run(
        &[
            "loop-health",
            "--attempts",
            &attempts_str,
            "--config",
            &cfg_str,
        ],
        &[
            ("LOOM_DECIDE_CURL_BIN", Some(&curl_stub_str)),
            ("MOCK_SYSTEMONE_RESPONSE", Some(mock_resp)),
        ],
        None,
    );
    assert_eq!(out.status, 0, "{}", out.combined);
    let log = ctx.read_curl_log();
    assert!(log.contains("http://127.0.0.1:8080/v1/systemone"), "{log}");
    assert!(log.contains("\"model\":\"jev-custom\""), "{log}");
}

#[test]
fn secret_set_and_secret_status_macos_gui_stores_in_keychain_without_leaking_secret() {
    let ctx = DecideEnv::new();
    let osa_stub = ctx.work.path().join("osascript-stub");
    let sec_stub = ctx.work.path().join("security-store-stub");
    let stored_file = ctx.work.path().join("kc-stored");

    common::write_executable(
        &osa_stub,
        "#!/usr/bin/env bash\nprintf 'super-secret-gui-key-777\\n'\n",
    );
    common::write_executable(
        &sec_stub,
        "#!/usr/bin/env bash\nif [ \"${1:-}\" = \"add-generic-password\" ]; then\n    printf '%s\\n' \"$*\" >\"$TEST_KC_STORED\"\n    exit 0\nfi\nif [ \"${1:-}\" = \"find-generic-password\" ]; then\n    [ -f \"$TEST_KC_STORED\" ] && printf 'super-secret-gui-key-777\\n' && exit 0\n    exit 1\nfi\nexit 1\n",
    );

    let osa_str = osa_stub.to_string_lossy().into_owned();
    let sec_str = sec_stub.to_string_lossy().into_owned();
    let stored_str = stored_file.to_string_lossy().into_owned();

    let set_out = ctx.run(
        &["secret-set", "--gui"],
        &[
            ("LOOM_DECIDE_OS_OVERRIDE", Some("macos")),
            ("LOOM_DECIDE_OSASCRIPT_BIN", Some(&osa_str)),
            ("LOOM_DECIDE_SECURITY_BIN", Some(&sec_str)),
            ("TEST_KC_STORED", Some(&stored_str)),
        ],
        None,
    );
    assert_eq!(set_out.status, 0, "{}", set_out.combined);
    let set_json = set_out.json();
    assert_eq!(set_json["os"], "macos");
    assert_eq!(set_json["backend"], "macos-keychain");
    assert_eq!(set_json["configured"], true);
    assert!(
        !set_out.combined.contains("super-secret-gui-key-777"),
        "secret leaked to output: {}",
        set_out.combined
    );
    let stored = fs::read_to_string(&stored_file).expect("read stored_file");
    assert!(stored.contains("super-secret-gui-key-777"), "{stored}");

    let status_out = ctx.run(
        &["secret-status"],
        &[
            ("LOOM_SYSTEMONE_API_KEY", Some("")),
            ("TYPESAFE_API_KEY", Some("")),
            ("LOOM_DECIDE_OS_OVERRIDE", Some("macos")),
            ("LOOM_DECIDE_SECURITY_BIN", Some(&sec_str)),
            ("TEST_KC_STORED", Some(&stored_str)),
        ],
        None,
    );
    assert_eq!(status_out.status, 0, "{}", status_out.combined);
    let status_json = status_out.json();
    assert_eq!(status_json["configured"], true);
    assert_eq!(status_json["source"], "macos-keychain");
    assert!(
        !status_out.combined.contains("super-secret-gui-key-777"),
        "secret leaked to output: {}",
        status_out.combined
    );
}

#[test]
fn secret_set_windows_os_detection_uses_windows_dpapi_vault_without_leaking_secret() {
    let ctx = DecideEnv::new();
    let ps_stub = ctx.work.path().join("powershell-stub");
    let ps_log = ctx.work.path().join("ps-log");

    common::write_executable(
        &ps_stub,
        "#!/usr/bin/env bash\ncat >\"$TEST_PS_LOG\"\nexit 0\n",
    );

    let ps_str = ps_stub.to_string_lossy().into_owned();
    let ps_log_str = ps_log.to_string_lossy().into_owned();

    let out = ctx.run(
        &["secret-set", "--stdin"],
        &[
            ("LOOM_DECIDE_OS_OVERRIDE", Some("windows")),
            ("LOOM_DECIDE_POWERSHELL_BIN", Some(&ps_str)),
            ("TEST_PS_LOG", Some(&ps_log_str)),
        ],
        Some(b"win-dpapi-secret-456\n"),
    );
    assert_eq!(out.status, 0, "{}", out.combined);
    let json = out.json();
    assert_eq!(json["os"], "windows");
    assert_eq!(json["backend"], "windows-dpapi-vault");
    assert_eq!(json["configured"], true);
    assert!(
        !out.combined.contains("win-dpapi-secret-456"),
        "secret leaked to output: {}",
        out.combined
    );
    let logged = fs::read_to_string(&ps_log).expect("read ps_log");
    assert!(logged.contains("win-dpapi-secret-456"), "{logged}");
}
