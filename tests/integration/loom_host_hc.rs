use crate::common;

use common::{CmdOutput, TempDir};
use std::fs;
use std::path::PathBuf;

const DEFAULT_HC_STUB: &str = r#"#!/bin/bash
for arg in "$@"; do
    printf '%s\n' "$arg" >>"${STUB_LOG:?}"
done
verb="${1:-}"
case "$verb" in
    --version)
        echo "hc ${STUB_HC_VERSION:-0.1.16}"
        exit 0
        ;;
    run)
        if [ -n "${STUB_RUN_EXIT:-}" ]; then
            exit "$STUB_RUN_EXIT"
        fi
        if [ -n "${STUB_RUN_OUTPUT:-}" ]; then
            printf '%s\n' "$STUB_RUN_OUTPUT"
            exit 0
        fi
        echo '{"address":"t7","name":"dev-1","state":"active"}'
        exit 0
        ;;
    read)
        if [ -n "${STUB_READ_EXIT:-}" ]; then
            exit "$STUB_READ_EXIT"
        fi
        for i in 1 2 3 4 5; do
            printf 'screen line %d\n' "$i"
        done
        exit 0
        ;;
    label)
        exit "${STUB_LABEL_EXIT:-0}"
        ;;
    get)
        if [ -n "${STUB_GET_EXIT:-}" ]; then
            exit "$STUB_GET_EXIT"
        fi
        cat <<'JSON'
{"name":"test-term","state":"active","status":"running","reported":"2026-11-08T03:00:00Z","exit_code":0}
JSON
        exit 0
        ;;
    wait)
        if [ -n "${STUB_WAIT_EXIT:-}" ]; then
            exit "$STUB_WAIT_EXIT"
        fi
        exit 0
        ;;
    events)
        if [ -n "${STUB_EVENTS_EXIT:-}" ]; then
            exit "$STUB_EVENTS_EXIT"
        fi
        for i in $(seq 1 1000); do
            printf 'event line %d\n' "$i"
        done
        exit 0
        ;;
    kill)
        if [ -n "${STUB_KILL_EXIT:-}" ]; then
            exit "$STUB_KILL_EXIT"
        fi
        exit 0
        ;;
    rm)
        if [ -n "${STUB_RM_EXIT:-}" ]; then
            exit "$STUB_RM_EXIT"
        fi
        exit 0
        ;;
    *)
        exit 99
        ;;
esac
"#;

const END_HC_STUB: &str = r#"#!/bin/bash
for arg in "$@"; do
    printf '%s\n' "$arg" >>"${STUB_LOG:?}"
done
verb="$1"
case "$verb" in
    kill) exit "${STUB_KILL_EXIT:-0}" ;;
    rm) exit 0 ;;
    get) exit "${STUB_GET_EXIT:-3}" ;;
    *) exit 99 ;;
esac
"#;

struct HcHarness {
    _dir: TempDir,
    bin_dir: PathBuf,
    stub_log: PathBuf,
}

impl HcHarness {
    fn new() -> Self {
        let dir = TempDir::new("loom-host-hc-test");
        let bin_dir = dir.path().join("bin");
        fs::create_dir_all(&bin_dir).expect("create stub bin dir");
        let stub_log = dir.path().join("hc.log");
        common::write_file(&stub_log, "");
        common::write_cached_stub(&bin_dir.join("hc"), DEFAULT_HC_STUB);
        Self {
            _dir: dir,
            bin_dir,
            stub_log,
        }
    }

    fn write_hc_stub(&self, script: &str) {
        common::write_cached_stub(&self.bin_dir.join("hc"), script);
    }

    fn truncate_log(&self) {
        common::write_file(&self.stub_log, "");
    }

    fn log_content(&self) -> String {
        fs::read_to_string(&self.stub_log)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", self.stub_log.display()))
    }

    fn log_lines(&self) -> Vec<String> {
        self.log_content()
            .lines()
            .map(ToString::to_string)
            .collect()
    }

    fn build_envs<'a>(
        &self,
        path_val: &'a str,
        stub_log_val: &'a str,
        extra: &[(&'a str, Option<&'a str>)],
    ) -> Vec<(&'a str, Option<&'a str>)> {
        let mut envs = vec![
            ("LOOM_HC_BIN", None),
            ("HC_TERMINAL_ID", None),
            ("STUB_HC_VERSION", None),
            ("STUB_RUN_EXIT", None),
            ("STUB_RUN_OUTPUT", None),
            ("STUB_READ_EXIT", None),
            ("STUB_LABEL_EXIT", None),
            ("STUB_GET_EXIT", None),
            ("STUB_WAIT_EXIT", None),
            ("STUB_EVENTS_EXIT", None),
            ("STUB_KILL_EXIT", None),
            ("STUB_RM_EXIT", None),
            ("STUB_LOG", Some(stub_log_val)),
            ("PATH", Some(path_val)),
        ];
        envs.extend_from_slice(extra);
        envs
    }

    fn run(&self, args: &[&str], extra: &[(&str, Option<&str>)]) -> CmdOutput {
        let sys_path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string());
        let path_val = format!("{}:{sys_path}", self.bin_dir.display());
        let stub_log_val = self.stub_log.to_string_lossy().into_owned();
        let envs = self.build_envs(&path_val, &stub_log_val, extra);
        common::run_shim("plugins/loom/bin/loom-host-hc", args, None, &envs, None)
    }

    fn run_direct(&self, args: &[&str], extra: &[(&str, Option<&str>)]) -> CmdOutput {
        let sys_path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string());
        let path_val = format!("{}:{sys_path}", self.bin_dir.display());
        let stub_log_val = self.stub_log.to_string_lossy().into_owned();
        let envs = self.build_envs(&path_val, &stub_log_val, extra);
        let mut full_args = Vec::with_capacity(args.len() + 1);
        full_args.push("host-hc");
        full_args.extend_from_slice(args);
        common::run_loom(&full_args, None, &envs, None)
    }
}

#[test]
fn launch_refuses_evaluator_roles_and_below_floor_hc_before_invoking_hc_run() {
    let h = HcHarness::new();
    for role in ["plan-evaluator", "code-evaluator"] {
        h.truncate_log();
        let out = h.run(
            &[
                "launch",
                "--role",
                role,
                "--name",
                "eval-1",
                "--cwd",
                "/tmp/repo",
                "--",
                "echo",
                "hi",
            ],
            &[],
        );
        assert_eq!(out.status, 2, "combined: {}", out.combined);
        assert!(
            out.combined.contains("forbidden: evaluator role"),
            "unexpected output: {}",
            out.combined
        );
        assert!(
            h.log_content().is_empty(),
            "expected empty stub log, got:\n{}",
            h.log_content()
        );
    }

    h.truncate_log();
    let out = h.run(
        &[
            "launch",
            "--role",
            "developer",
            "--name",
            "dev-1",
            "--cwd",
            "/tmp/repo",
            "--",
            "echo",
            "hi",
        ],
        &[("STUB_HC_VERSION", Some("0.1.15"))],
    );
    assert_eq!(out.status, 2, "combined: {}", out.combined);
    assert!(
        out.combined.contains("below required floor 0.1.16"),
        "unexpected output: {}",
        out.combined
    );
    assert!(
        !h.log_lines().iter().any(|line| line == "run"),
        "hc run should not have been invoked, log:\n{}",
        h.log_content()
    );
}

#[test]
fn launch_invokes_hc_run_with_authoring_invariants_returns_schema_and_checks_first_message() {
    let h = HcHarness::new();
    let out = h.run(
        &[
            "launch",
            "--role",
            "developer",
            "--name",
            "dev-1",
            "--cwd",
            "/tmp/repo",
            "--slice",
            "s1",
            "--label",
            "tag=v1",
            "--env",
            "FOO=bar",
            "--",
            "echo",
            "hi",
        ],
        &[],
    );
    assert_eq!(out.status, 0, "combined: {}", out.combined);
    let j = out.json();
    let summary = format!(
        "{}|{}|{}|{}|{}|{}",
        j["schema"].as_str().unwrap_or(""),
        j["host"].as_str().unwrap_or(""),
        j["role"].as_str().unwrap_or(""),
        j["name"].as_str().unwrap_or(""),
        j["address"].as_str().unwrap_or(""),
        j["hcVersion"].as_str().unwrap_or(""),
    );
    assert_eq!(summary, "loom-host-launch/v1|hc|developer|dev-1|t7|0.1.16");

    let lines = h.log_lines();
    for expected in [
        "--bg",
        "--no-notify",
        "loom_role=developer",
        "loom_slice=s1",
        "LOOM_ROLE=developer",
        "FOO=bar",
    ] {
        assert!(
            lines.iter().any(|l| l == expected),
            "missing '{expected}' in stub log:\n{}",
            h.log_content()
        );
    }

    let fail_out = h.run(
        &[
            "launch",
            "--role",
            "developer",
            "--name",
            "dev-2",
            "--cwd",
            "/tmp/repo",
            "--",
            "echo",
            "hi",
        ],
        &[(
            "STUB_RUN_OUTPUT",
            Some(r#"{"address":"t8","first_message":{"sent":false,"reason":"prompt_not_ready"}}"#),
        )],
    );
    assert_eq!(fail_out.status, 2, "combined: {}", fail_out.combined);
    assert!(
        fail_out.combined.contains("first_message_not_sent"),
        "unexpected output: {}",
        fail_out.combined
    );
}

#[test]
fn read_and_label_validate_arguments_and_forward_cleanly() {
    let h = HcHarness::new();
    let out = h.run(&["read", "my-term", "--lines", "3"], &[]);
    assert_eq!(out.status, 0, "combined: {}", out.combined);
    let lines: Vec<&str> = out.stdout.lines().collect();
    assert_eq!(lines.len(), 3, "stdout: {}", out.stdout);
    assert_eq!(lines[0], "screen line 1");

    let err_out = h.run(
        &["read", "my-term", "--lines", "3"],
        &[("STUB_READ_EXIT", Some("4"))],
    );
    assert_eq!(err_out.status, 2, "combined: {}", err_out.combined);

    let label_ok = h.run(&["label", "my-term", "loom_status=Implemented"], &[]);
    assert_eq!(label_ok.status, 0, "combined: {}", label_ok.combined);
    assert!(
        h.log_lines().iter().any(|l| l == "label"),
        "expected 'label' in log:\n{}",
        h.log_content()
    );

    let label_bad = h.run(&["label", "my-term", "invalidlabel"], &[]);
    assert_eq!(label_bad.status, 2, "combined: {}", label_bad.combined);
}

#[test]
fn unknown_subcommand_exits_1_with_empty_stub_log() {
    let h = HcHarness::new();
    let out = h.run(&["unknown-verb"], &[]);
    assert_eq!(out.status, 1, "combined: {}", out.combined);
    assert!(h.log_content().is_empty());

    let empty_out = h.run(&[], &[]);
    assert_eq!(empty_out.status, 1, "combined: {}", empty_out.combined);
    assert!(h.log_content().is_empty());

    let direct_out = h.run_direct(&["unknown-verb"], &[]);
    assert_eq!(direct_out.status, 1, "combined: {}", direct_out.combined);
    assert!(h.log_content().is_empty());
}

#[test]
fn bad_terminal_names_are_refused_before_invoking_hc() {
    let h = HcHarness::new();
    for bad_name in [
        "-x",
        "A",
        "abcdefghijklmnopqrstuvwxyz0123456",
        "a b",
        "",
        "valid\ninvalid",
        "valid\rinvalid",
    ] {
        for args in [
            vec!["status", bad_name],
            vec!["wait", bad_name, "--timeout", "10"],
            vec!["events", bad_name],
            vec!["end", bad_name],
        ] {
            let out = h.run(&args, &[]);
            assert_ne!(
                out.status, 0,
                "expected non-zero for {:?}, got 0: {}",
                args, out.combined
            );
            assert!(
                h.log_content().is_empty(),
                "expected empty stub log for {:?}, got:\n{}",
                args,
                h.log_content()
            );
        }
    }
}

#[test]
fn status_outputs_compact_json_maps_exit_code_and_exit_3_to_not_found() {
    let h = HcHarness::new();
    let out = h.run(&["status", "my-term"], &[]);
    assert_eq!(out.status, 0, "combined: {}", out.combined);
    assert_eq!(
        out.trimmed_stdout(),
        r#"{"name":"test-term","state":"active","status":"running","reported":"2026-11-08T03:00:00Z","exitCode":0}"#
    );
    assert_eq!(h.log_lines(), vec!["get", "my-term", "--json"]);

    h.truncate_log();
    let direct = h.run_direct(&["status", "my-term"], &[]);
    assert_eq!(direct.status, 0, "combined: {}", direct.combined);
    assert_eq!(direct.trimmed_stdout(), out.trimmed_stdout());
    assert_eq!(h.log_lines(), vec!["get", "my-term", "--json"]);

    h.truncate_log();
    let nf_out = h.run(&["status", "my-term"], &[("STUB_GET_EXIT", Some("3"))]);
    assert_eq!(nf_out.status, 2, "combined: {}", nf_out.combined);
    assert_eq!(nf_out.trimmed_stdout(), "not_found");
}

#[test]
fn wait_requires_valid_timeout_and_maps_exit_codes_correctly() {
    let h = HcHarness::new();
    let missing = h.run(&["wait", "my-term"], &[]);
    assert_eq!(missing.status, 1, "combined: {}", missing.combined);
    assert!(h.log_content().is_empty());

    for bad_timeout in [
        "0",
        "3601",
        "abc",
        "-5",
        "",
        "999999999999999999999999999999",
    ] {
        let out = h.run(&["wait", "my-term", "--timeout", bad_timeout], &[]);
        assert_eq!(out.status, 1, "bad_timeout={bad_timeout}: {}", out.combined);
        assert!(h.log_content().is_empty());
    }

    let ok = h.run(&["wait", "my-term", "--timeout", "30"], &[]);
    assert_eq!(ok.status, 0, "combined: {}", ok.combined);
    assert_eq!(ok.trimmed_stdout(), "returned: read the committed artifact");

    for hc_exit in ["1", "124", "3"] {
        h.truncate_log();
        let deg = h.run(
            &["wait", "my-term", "--timeout", "15"],
            &[("STUB_WAIT_EXIT", Some(hc_exit))],
        );
        assert_eq!(deg.status, 4, "hc_exit={hc_exit}: {}", deg.combined);
        let expected = format!("degraded: wait did not return (hc exit {hc_exit}); not completion");
        assert!(
            deg.combined.contains(&expected),
            "expected '{expected}' in: {}",
            deg.combined
        );
        assert!(
            !deg.combined.contains("complete"),
            "output must never contain 'complete': {}",
            deg.combined
        );
    }
}

#[test]
fn events_truncates_output_after_specified_or_default_lines() {
    let h = HcHarness::new();
    let out10 = h.run(&["events", "my-term", "--lines", "10"], &[]);
    assert_eq!(out10.status, 0, "combined: {}", out10.combined);
    assert_eq!(out10.stdout.lines().count(), 10);

    let out_def = h.run(&["events", "my-term"], &[]);
    assert_eq!(out_def.status, 0, "combined: {}", out_def.combined);
    assert_eq!(out_def.stdout.lines().count(), 500);

    for bad_lines in ["0", "501", "-1", "abc", "999999999999999999999999999999"] {
        let bad = h.run(&["events", "my-term", "--lines", bad_lines], &[]);
        assert_eq!(bad.status, 1, "bad_lines={bad_lines}: {}", bad.combined);
    }
}

#[test]
fn end_invokes_kill_rm_get_in_order_and_accepts_kill_exit_11() {
    let h = HcHarness::new();
    h.write_hc_stub(END_HC_STUB);

    let out = h.run(&["end", "my-term"], &[]);
    assert_eq!(out.status, 0, "combined: {}", out.combined);
    assert_eq!(
        h.log_lines(),
        vec![
            "kill", "my-term", "rm", "my-term", "get", "my-term", "--json"
        ]
    );

    h.truncate_log();
    let exit11 = h.run(&["end", "my-term"], &[("STUB_KILL_EXIT", Some("11"))]);
    assert_eq!(exit11.status, 0, "combined: {}", exit11.combined);

    h.truncate_log();
    let still_present = h.run(&["end", "my-term"], &[("STUB_GET_EXIT", Some("0"))]);
    assert_eq!(
        still_present.status, 2,
        "combined: {}",
        still_present.combined
    );
}

#[test]
fn only_get_wait_events_kill_rm_are_ever_invoked_on_hc_across_all_subcommands() {
    let h = HcHarness::new();
    let s = h.run(&["status", "my-term"], &[]);
    assert_eq!(s.status, 0, "status: {}", s.combined);
    let w = h.run(&["wait", "my-term", "--timeout", "10"], &[]);
    assert_eq!(w.status, 0, "wait: {}", w.combined);
    let ev = h.run(&["events", "my-term", "--lines", "5"], &[]);
    assert_eq!(ev.status, 0, "events: {}", ev.combined);
    let end = h.run(&["end", "my-term"], &[("STUB_GET_EXIT", Some("3"))]);
    assert_eq!(end.status, 0, "end: {}", end.combined);

    let lines = h.log_lines();
    assert!(!lines.is_empty());
    for arg in &lines {
        assert!(
            matches!(
                arg.as_str(),
                "get"
                    | "wait"
                    | "events"
                    | "kill"
                    | "rm"
                    | "my-term"
                    | "--json"
                    | "--timeout"
                    | "10"
                    | "--terminal"
            ),
            "unexpected hc argument: {arg}"
        );
    }
}
