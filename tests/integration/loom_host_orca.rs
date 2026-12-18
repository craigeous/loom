use crate::common;

use common::{CmdOutput, TempDir};
use std::fs;
use std::path::PathBuf;

const DEFAULT_ORCA_STUB: &str = r#"#!/bin/bash
for arg in "$@"; do
    printf '%s\n' "$arg" >>"${STUB_LOG:?}"
done

cmd="${1:-}"
if [ "$cmd" = "--version" ]; then
    echo "${STUB_ORCA_VERSION:-1.4.311}"
    exit 0
fi

shift
sub="${1:-}"
shift || true

case "$cmd:$sub" in
    terminal:create)
        if [ -n "${STUB_CREATE_EXIT:-}" ]; then
            exit "$STUB_CREATE_EXIT"
        fi
        if [ -n "${STUB_CREATE_OUTPUT:-}" ]; then
            printf '%s\n' "$STUB_CREATE_OUTPUT"
            exit 0
        fi
        cat <<'JSON'
{"ok":true,"result":{"terminal":{"handle":"term_created_1","tabId":"tab-1","processId":4242}}}
JSON
        exit 0
        ;;
    terminal:show)
        if [ -n "${STUB_SHOW_EXIT:-}" ]; then
            if [ -n "${STUB_SHOW_OUTPUT:-}" ]; then
                printf '%s\n' "$STUB_SHOW_OUTPUT"
            fi
            exit "$STUB_SHOW_EXIT"
        fi
        if [ -n "${STUB_SHOW_OUTPUT:-}" ]; then
            printf '%s\n' "$STUB_SHOW_OUTPUT"
            exit 0
        fi
        cat <<'JSON'
{"ok":true,"result":{"terminal":{"handle":"my-term","title":"Test Term","connected":true,"worktreePath":"/path/to/worktree","exitCause":null}}}
JSON
        exit 0
        ;;
    terminal:wait)
        if [ -n "${STUB_WAIT_EXIT:-}" ]; then
            exit "$STUB_WAIT_EXIT"
        fi
        cat <<'JSON'
{"ok":true,"result":{"wait":{"handle":"my-term","condition":"exit","satisfied":true,"status":"exited","exitCode":0}}}
JSON
        exit 0
        ;;
    terminal:read)
        if [ -n "${STUB_READ_EXIT:-}" ]; then
            if [ -n "${STUB_READ_OUTPUT:-}" ]; then
                printf '%s\n' "$STUB_READ_OUTPUT"
            fi
            exit "$STUB_READ_EXIT"
        fi
        if [ -n "${STUB_READ_OUTPUT:-}" ]; then
            printf '%s\n' "$STUB_READ_OUTPUT"
            exit 0
        fi
        # Default: produce 1000 lines in tail array
        lines_json=$(for i in $(seq 1 1000); do printf '"line %d",' "$i"; done | sed 's/,$//')
        printf '{"ok":true,"result":{"terminal":{"handle":"my-term","status":"active","tail":[%s],"returnedLineCount":1000}}}\n' "$lines_json"
        exit 0
        ;;
    terminal:close)
        if [ -n "${STUB_CLOSE_EXIT:-}" ]; then
            if [ -n "${STUB_CLOSE_OUTPUT:-}" ]; then
                printf '%s\n' "$STUB_CLOSE_OUTPUT"
            fi
            exit "$STUB_CLOSE_EXIT"
        fi
        if [ -n "${STUB_CLOSE_OUTPUT:-}" ]; then
            printf '%s\n' "$STUB_CLOSE_OUTPUT"
            exit 0
        fi
        cat <<'JSON'
{"ok":true,"result":{"close":{"handle":"my-term","tabId":"tab-123","ptyKilled":true}}}
JSON
        exit 0
        ;;
    agent:launch)
        cat <<'JSON'
{"ok":true,"result":{"outcome":{"kind":"terminal"},"terminal":{"handle":"term_agent_1"}}}
JSON
        exit 0
        ;;
    worktree:current)
        cat <<'JSON'
{"ok":true,"result":{"worktree":{"id":"repo::/tmp/wt","identity":{"key":"wt2:local:id1"},"path":"/tmp/wt","branch":"refs/heads/main","workspaceStatus":"in-progress","comment":"active"}}}
JSON
        exit 0
        ;;
    worktree:create)
        cat <<'JSON'
{"ok":true,"result":{"worktree":{"id":"repo::/tmp/wt-new","path":"/tmp/wt-new","branch":"refs/heads/loom/s1"}}}
JSON
        exit 0
        ;;
    worktree:set)
        echo '{"ok":true}'
        exit 0
        ;;
    worktree:rm)
        echo '{"ok":true,"result":{"removed":true}}'
        exit 0
        ;;
    *)
        exit 99
        ;;
esac
"#;

struct OrcaHarness {
    dir: TempDir,
    bin_dir: PathBuf,
    stub_log: PathBuf,
}

impl OrcaHarness {
    fn new() -> Self {
        let dir = TempDir::new("loom-host-orca-test");
        let bin_dir = dir.path().join("bin");
        fs::create_dir_all(&bin_dir).expect("create stub bin dir");
        let stub_log = dir.path().join("orca.log");
        common::write_file(&stub_log, "");
        common::write_cached_stub(&bin_dir.join("orca"), DEFAULT_ORCA_STUB);
        Self {
            dir,
            bin_dir,
            stub_log,
        }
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
            ("ORCA_CLI_COMMAND", None),
            ("LOOM_ORCA_BIN", None),
            ("STUB_ORCA_VERSION", None),
            ("STUB_CREATE_EXIT", None),
            ("STUB_CREATE_OUTPUT", None),
            ("STUB_SHOW_EXIT", None),
            ("STUB_SHOW_OUTPUT", None),
            ("STUB_WAIT_EXIT", None),
            ("STUB_READ_EXIT", None),
            ("STUB_READ_OUTPUT", None),
            ("STUB_CLOSE_EXIT", None),
            ("STUB_CLOSE_OUTPUT", None),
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
        common::run_shim("plugins/loom/bin/loom-host-orca", args, None, &envs, None)
    }

    fn run_direct(&self, args: &[&str], extra: &[(&str, Option<&str>)]) -> CmdOutput {
        let sys_path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string());
        let path_val = format!("{}:{sys_path}", self.bin_dir.display());
        let stub_log_val = self.stub_log.to_string_lossy().into_owned();
        let envs = self.build_envs(&path_val, &stub_log_val, extra);
        let mut full_args = Vec::with_capacity(args.len() + 1);
        full_args.push("host-orca");
        full_args.extend_from_slice(args);
        common::run_loom(&full_args, None, &envs, None)
    }
}

#[test]
fn launch_refuses_evaluator_roles_and_below_floor_orca_before_invoking_terminal_create() {
    let h = OrcaHarness::new();
    for role in ["plan-evaluator", "code-evaluator"] {
        h.truncate_log();
        let out = h.run(
            &[
                "launch",
                "--role",
                role,
                "--worktree",
                "path:/tmp/wt",
                "--command",
                "echo hi",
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
            "expected empty log, got:\n{}",
            h.log_content()
        );
    }

    h.truncate_log();
    let out = h.run(
        &[
            "launch",
            "--role",
            "developer",
            "--worktree",
            "path:/tmp/wt",
            "--command",
            "echo hi",
        ],
        &[("STUB_ORCA_VERSION", Some("1.4.249"))],
    );
    assert_eq!(out.status, 2, "combined: {}", out.combined);
    assert!(
        out.combined.contains("below required floor 1.4.250"),
        "unexpected output: {}",
        out.combined
    );
    assert!(
        !h.log_lines().iter().any(|l| l == "terminal"),
        "orca terminal should not have been invoked:\n{}",
        h.log_content()
    );
}

#[test]
fn launch_starts_authoring_terminal_and_agent_sessions_and_honors_orca_cli_command_precedence() {
    let h = OrcaHarness::new();
    let term_out = h.run(
        &[
            "launch",
            "--role",
            "developer",
            "--worktree",
            "path:/tmp/wt",
            "--title",
            "loom:dev",
            "--env",
            "EXTRA_VAR=abc",
            "--command",
            "echo hi",
        ],
        &[],
    );
    assert_eq!(term_out.status, 0, "combined: {}", term_out.combined);
    let j = term_out.json();
    let term_summary = format!(
        "{}|{}|{}|{}|{}|{}",
        j["schema"].as_str().unwrap_or(""),
        j["host"].as_str().unwrap_or(""),
        j["mode"].as_str().unwrap_or(""),
        j["role"].as_str().unwrap_or(""),
        j["handle"].as_str().unwrap_or(""),
        j["orcaVersion"].as_str().unwrap_or(""),
    );
    assert_eq!(
        term_summary,
        "loom-host-launch/v1|orca|terminal|developer|term_created_1|1.4.311"
    );
    let lines = h.log_lines();
    assert!(lines.iter().any(|l| l == "terminal"));
    assert!(lines.iter().any(|l| l == "create"));
    let log = h.log_content();
    assert!(log.contains("LOOM_ROLE='developer'"), "log:\n{log}");
    assert!(log.contains("EXTRA_VAR='abc'"), "log:\n{log}");

    h.truncate_log();
    let agent_out = h.run(
        &[
            "launch",
            "--mode",
            "agent",
            "--role",
            "planner",
            "--worktree",
            "path:/tmp/wt",
            "--agent",
            "codex",
            "--model",
            "gpt-6.1-sol",
            "--effort",
            "high",
            "--prompt",
            "plan",
        ],
        &[],
    );
    assert_eq!(agent_out.status, 0, "combined: {}", agent_out.combined);
    let aj = agent_out.json();
    let agent_summary = format!(
        "{}|{}|{}|{}",
        aj["mode"].as_str().unwrap_or(""),
        aj["role"].as_str().unwrap_or(""),
        aj["agent"].as_str().unwrap_or(""),
        aj["handle"].as_str().unwrap_or(""),
    );
    assert_eq!(agent_summary, "agent|planner|codex|term_agent_1");

    let alt_bin = h.dir.path().join("alt-orca");
    let alt_log = h.dir.path().join("alt.log");
    common::write_cached_stub(
        &alt_bin,
        r#"#!/bin/bash
printf 'ALT:%s\n' "$1" >>"${ALT_LOG:?}"
if [ "$1" = "--version" ]; then echo "1.4.311"; exit 0; fi
echo '{"ok":true,"result":{"worktree":{"id":"alt","identity":{"key":"k"},"path":"/alt","branch":"main","workspaceStatus":"todo","comment":""}}}'
"#,
    );
    let alt_bin_str = alt_bin.to_string_lossy().into_owned();
    let alt_log_str = alt_log.to_string_lossy().into_owned();
    let alt_out = h.run(
        &["worktree-current"],
        &[
            ("ORCA_CLI_COMMAND", Some(&alt_bin_str)),
            ("ALT_LOG", Some(&alt_log_str)),
        ],
    );
    assert_eq!(alt_out.status, 0, "combined: {}", alt_out.combined);
    assert_eq!(alt_out.json()["id"], "alt");
    let alt_logged = fs::read_to_string(&alt_log).expect("read alt.log");
    assert!(
        alt_logged.contains("ALT:worktree"),
        "alt.log:\n{alt_logged}"
    );

    h.truncate_log();
    let stub_orca_str = h.bin_dir.join("orca").to_string_lossy().into_owned();
    let win_out = h.run(
        &["worktree-current"],
        &[
            ("LOOM_ORCA_BIN", Some(&stub_orca_str)),
            ("ORCA_CLI_COMMAND", Some(&alt_bin_str)),
            ("ALT_LOG", Some(&alt_log_str)),
        ],
    );
    assert_eq!(win_out.status, 0, "combined: {}", win_out.combined);
    assert_eq!(win_out.json()["path"], "/tmp/wt");
}

#[test]
fn worktree_create_set_and_rm_enforce_validation_and_forward_to_orca() {
    let h = OrcaHarness::new();
    let create_out = h.run(
        &[
            "worktree-create",
            "--name",
            "slice-wt",
            "--branch",
            "loom/s1",
            "--repo",
            "path:/repo",
            "--comment",
            "loom: s1",
        ],
        &[],
    );
    assert_eq!(create_out.status, 0, "combined: {}", create_out.combined);
    let cj = create_out.json();
    let create_summary = format!(
        "{}|{}|{}|{}",
        cj["schema"].as_str().unwrap_or(""),
        cj["host"].as_str().unwrap_or(""),
        cj["name"].as_str().unwrap_or(""),
        cj["path"].as_str().unwrap_or(""),
    );
    assert_eq!(
        create_summary,
        "loom-host-worktree/v1|orca|slice-wt|/tmp/wt-new"
    );

    let set_out = h.run(
        &[
            "worktree-set",
            "--worktree",
            "path:/tmp/wt",
            "--comment",
            "loom: dev",
            "--workspace-status",
            "in-progress",
            "--unread",
        ],
        &[],
    );
    assert_eq!(set_out.status, 0, "combined: {}", set_out.combined);
    assert_eq!(set_out.json()["ok"], true);

    h.truncate_log();
    let bad_rm = h.run(&["worktree-rm", "--worktree", "current"], &[]);
    assert_eq!(bad_rm.status, 2, "combined: {}", bad_rm.combined);
    assert!(
        bad_rm
            .combined
            .contains("refusing worktree-rm with relative selector"),
        "unexpected output: {}",
        bad_rm.combined
    );
    assert!(h.log_content().is_empty());

    let rm_out = h.run(
        &[
            "worktree-rm",
            "--worktree",
            "path:/tmp/wt-new",
            "--force",
            "--delete-branch",
        ],
        &[],
    );
    assert_eq!(rm_out.status, 0, "combined: {}", rm_out.combined);
    assert_eq!(rm_out.json()["ok"], true);
}

#[test]
fn unknown_subcommand_exits_1_with_empty_stub_log() {
    let h = OrcaHarness::new();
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
fn bad_handle_formats_are_refused_before_invoking_orca() {
    let h = OrcaHarness::new();
    for bad_handle in [
        "-x",
        "a b",
        "",
        "valid\ninvalid",
        "valid\rinvalid",
        "abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqrstuvwxyz012345",
    ] {
        for args in [
            vec!["status", bad_handle],
            vec!["wait", bad_handle, "--timeout", "10"],
            vec!["read", bad_handle],
            vec!["events", bad_handle],
            vec!["end", bad_handle],
        ] {
            let out = h.run(&args, &[]);
            assert_ne!(
                out.status, 0,
                "expected non-zero for {:?}, got 0: {}",
                args, out.combined
            );
            assert!(
                h.log_content().is_empty(),
                "expected empty log for {:?}, got:\n{}",
                args,
                h.log_content()
            );
        }
    }
}

#[test]
fn status_parses_json_shape_maps_stale_to_not_found_and_fails_closed_on_malformed_or_cli_error() {
    let h = OrcaHarness::new();
    let ok = h.run(&["status", "my-term"], &[]);
    assert_eq!(ok.status, 0, "combined: {}", ok.combined);
    assert_eq!(
        ok.trimmed_stdout(),
        r#"{"handle":"my-term","title":"Test Term","connected":true,"exitCause":null,"worktreePath":"/path/to/worktree"}"#
    );
    assert_eq!(
        h.log_lines(),
        vec!["terminal", "show", "--terminal", "my-term", "--json"]
    );

    h.truncate_log();
    let direct = h.run_direct(&["status", "my-term"], &[]);
    assert_eq!(direct.status, 0, "combined: {}", direct.combined);
    assert_eq!(direct.trimmed_stdout(), ok.trimmed_stdout());
    assert_eq!(
        h.log_lines(),
        vec!["terminal", "show", "--terminal", "my-term", "--json"]
    );

    h.truncate_log();
    let stale = h.run(
        &["status", "my-term"],
        &[
            ("STUB_SHOW_EXIT", Some("1")),
            (
                "STUB_SHOW_OUTPUT",
                Some(r#"{"ok":false,"error":{"code":"terminal_handle_stale","message":"terminal_handle_stale"}}"#),
            ),
        ],
    );
    assert_eq!(stale.status, 2, "combined: {}", stale.combined);
    assert_eq!(stale.trimmed_stdout(), "not_found");

    h.truncate_log();
    let non_stale = h.run(
        &["status", "my-term"],
        &[
            ("STUB_SHOW_EXIT", Some("5")),
            (
                "STUB_SHOW_OUTPUT",
                Some(r#"{"ok":false,"error":{"code":"internal_error"}}"#),
            ),
        ],
    );
    assert_eq!(non_stale.status, 2, "combined: {}", non_stale.combined);
    assert!(
        non_stale
            .combined
            .contains("orca terminal show exited with status 5"),
        "unexpected output: {}",
        non_stale.combined
    );

    for bad_payload in ["not json", "", "   "] {
        h.truncate_log();
        let bad = h.run(
            &["status", "my-term"],
            &[
                ("STUB_SHOW_EXIT", Some("0")),
                ("STUB_SHOW_OUTPUT", Some(bad_payload)),
            ],
        );
        assert_eq!(bad.status, 2, "payload={bad_payload:?}: {}", bad.combined);
        assert!(
            bad.combined
                .contains("failed to parse orca terminal show JSON"),
            "payload={bad_payload:?}: {}",
            bad.combined
        );
    }
}

#[test]
fn wait_requires_valid_timeout_and_maps_exit_codes_correctly() {
    let h = OrcaHarness::new();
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
    assert_eq!(
        h.log_lines(),
        vec![
            "terminal",
            "wait",
            "--terminal",
            "my-term",
            "--for",
            "exit",
            "--timeout-ms",
            "30000",
            "--json"
        ]
    );

    for orca_exit in ["1", "124", "3"] {
        h.truncate_log();
        let deg = h.run(
            &["wait", "my-term", "--timeout", "15"],
            &[("STUB_WAIT_EXIT", Some(orca_exit))],
        );
        assert_eq!(deg.status, 4, "orca_exit={orca_exit}: {}", deg.combined);
        let expected =
            format!("degraded: wait did not return (orca exit {orca_exit}); not completion");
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
fn read_and_events_map_lines_to_limit_and_truncate_tail_lines() {
    let h = OrcaHarness::new();
    let r10 = h.run(&["read", "my-term", "--lines", "10"], &[]);
    assert_eq!(r10.status, 0, "combined: {}", r10.combined);
    let lines: Vec<&str> = r10.stdout.lines().collect();
    assert_eq!(lines.len(), 10);
    assert_eq!(lines[0], "line 1");
    assert_eq!(lines[9], "line 10");
    assert_eq!(
        h.log_lines(),
        vec![
            "terminal",
            "read",
            "--terminal",
            "my-term",
            "--limit",
            "10",
            "--json"
        ]
    );

    h.truncate_log();
    let ev_def = h.run(&["events", "my-term"], &[]);
    assert_eq!(ev_def.status, 0, "combined: {}", ev_def.combined);
    assert_eq!(ev_def.stdout.lines().count(), 500);
    assert_eq!(
        h.log_lines(),
        vec![
            "terminal",
            "read",
            "--terminal",
            "my-term",
            "--limit",
            "500",
            "--json"
        ]
    );

    for bad_lines in ["0", "501", "-1", "abc", "999999999999999999999999999999"] {
        let bad = h.run(&["read", "my-term", "--lines", bad_lines], &[]);
        assert_eq!(bad.status, 1, "bad_lines={bad_lines}: {}", bad.combined);
    }

    let cli_err = h.run(&["read", "my-term"], &[("STUB_READ_EXIT", Some("3"))]);
    assert_eq!(cli_err.status, 2, "combined: {}", cli_err.combined);
    assert!(
        cli_err
            .combined
            .contains("orca terminal read exited with status 3"),
        "unexpected output: {}",
        cli_err.combined
    );

    let json_err = h.run(
        &["read", "my-term"],
        &[
            ("STUB_READ_EXIT", Some("0")),
            ("STUB_READ_OUTPUT", Some("not json")),
        ],
    );
    assert_eq!(json_err.status, 2, "combined: {}", json_err.combined);
    assert!(
        json_err
            .combined
            .contains("failed to parse orca terminal read JSON"),
        "unexpected output: {}",
        json_err.combined
    );
}

#[test]
fn end_invokes_close_and_verifies_cleanup_with_strict_fail_closed_validation() {
    let h = OrcaHarness::new();
    let close_ok =
        r#"{"ok":true,"result":{"close":{"handle":"my-term","tabId":"tab-123","ptyKilled":true}}}"#;
    let stale_err = r#"{"ok":false,"error":{"code":"terminal_handle_stale","message":"terminal_handle_stale"}}"#;

    // Positive case 1: close exit 0 -> show exit 1 (stale) confirms cleanup
    let pos1 = h.run(
        &["end", "my-term"],
        &[
            ("STUB_CLOSE_EXIT", Some("0")),
            ("STUB_CLOSE_OUTPUT", Some(close_ok)),
            ("STUB_SHOW_EXIT", Some("1")),
            ("STUB_SHOW_OUTPUT", Some(stale_err)),
        ],
    );
    assert_eq!(pos1.status, 0, "pos1: {}", pos1.combined);
    assert_eq!(
        h.log_lines(),
        vec![
            "terminal",
            "close",
            "--terminal",
            "my-term",
            "--tab",
            "--json",
            "terminal",
            "show",
            "--terminal",
            "my-term",
            "--json"
        ]
    );

    // Positive case 2: close exit 0 -> show exit 0 with connected=false and exitCause=operator_close
    h.truncate_log();
    let pos2 = h.run(
        &["end", "my-term"],
        &[
            ("STUB_CLOSE_EXIT", Some("0")),
            ("STUB_CLOSE_OUTPUT", Some(close_ok)),
            ("STUB_SHOW_EXIT", Some("0")),
            (
                "STUB_SHOW_OUTPUT",
                Some(r#"{"ok":true,"result":{"terminal":{"handle":"my-term","title":"T","connected":false,"worktreePath":"/p","exitCause":{"kind":"operator_close"}}}}"#),
            ),
        ],
    );
    assert_eq!(pos2.status, 0, "pos2: {}", pos2.combined);

    // Positive case 3: close exit 1 (stale) -> show exit 1 (stale) confirms cleanup
    h.truncate_log();
    let pos3 = h.run(
        &["end", "my-term"],
        &[
            ("STUB_CLOSE_EXIT", Some("1")),
            (
                "STUB_CLOSE_OUTPUT",
                Some(r#"{"ok":false,"error":{"code":"terminal_handle_stale","message":"stale"}}"#),
            ),
            ("STUB_SHOW_EXIT", Some("1")),
            (
                "STUB_SHOW_OUTPUT",
                Some(r#"{"ok":false,"error":{"code":"terminal_handle_stale","message":"stale"}}"#),
            ),
        ],
    );
    assert_eq!(pos3.status, 0, "pos3: {}", pos3.combined);

    struct EndNegCase<'a> {
        label: &'a str,
        envs: &'a [(&'a str, Option<&'a str>)],
        expected_msg: &'a str,
    }

    // Negative cases 1-8
    let neg_cases = [
        EndNegCase {
            label: "neg1 close malformed JSON",
            envs: &[
                ("STUB_CLOSE_EXIT", Some("0")),
                ("STUB_CLOSE_OUTPUT", Some("not-json")),
            ],
            expected_msg: "failed to parse orca terminal close JSON",
        },
        EndNegCase {
            label: "neg2 close handle mismatch",
            envs: &[
                ("STUB_CLOSE_EXIT", Some("0")),
                (
                    "STUB_CLOSE_OUTPUT",
                    Some(
                        r#"{"ok":true,"result":{"close":{"handle":"other-term","tabId":"tab-123","ptyKilled":true}}}"#,
                    ),
                ),
            ],
            expected_msg: "orca terminal close response did not confirm handle my-term",
        },
        EndNegCase {
            label: "neg3 close exit 1 malformed JSON",
            envs: &[
                ("STUB_CLOSE_EXIT", Some("1")),
                ("STUB_CLOSE_OUTPUT", Some("not-json")),
            ],
            expected_msg: "failed to parse orca terminal close JSON",
        },
        EndNegCase {
            label: "neg4 close exit 1 non-stale error",
            envs: &[
                ("STUB_CLOSE_EXIT", Some("1")),
                (
                    "STUB_CLOSE_OUTPUT",
                    Some(r#"{"ok":false,"error":{"code":"other_error"}}"#),
                ),
            ],
            expected_msg: "orca terminal close exited with status 1 but was not stale",
        },
        EndNegCase {
            label: "neg5 close unexpected exit code 2",
            envs: &[
                ("STUB_CLOSE_EXIT", Some("2")),
                ("STUB_CLOSE_OUTPUT", Some(r#"{"ok":false}"#)),
            ],
            expected_msg: "orca terminal close exited with status 2",
        },
        EndNegCase {
            label: "neg6 show after close malformed JSON",
            envs: &[
                ("STUB_CLOSE_EXIT", Some("0")),
                ("STUB_CLOSE_OUTPUT", Some(close_ok)),
                ("STUB_SHOW_EXIT", Some("0")),
                ("STUB_SHOW_OUTPUT", Some("not-json")),
            ],
            expected_msg: "failed to parse orca terminal show JSON",
        },
        EndNegCase {
            label: "neg7 show after close reports connected true",
            envs: &[
                ("STUB_CLOSE_EXIT", Some("0")),
                ("STUB_CLOSE_OUTPUT", Some(close_ok)),
                ("STUB_SHOW_EXIT", Some("0")),
                (
                    "STUB_SHOW_OUTPUT",
                    Some(
                        r#"{"ok":true,"result":{"terminal":{"handle":"my-term","title":"T","connected":true,"worktreePath":"/p","exitCause":null}}}"#,
                    ),
                ),
            ],
            expected_msg: "orca terminal show after close did not confirm terminal termination",
        },
        EndNegCase {
            label: "neg8 show after close reports unrecognized exitCause",
            envs: &[
                ("STUB_CLOSE_EXIT", Some("0")),
                ("STUB_CLOSE_OUTPUT", Some(close_ok)),
                ("STUB_SHOW_EXIT", Some("0")),
                (
                    "STUB_SHOW_OUTPUT",
                    Some(
                        r#"{"ok":true,"result":{"terminal":{"handle":"my-term","title":"T","connected":false,"worktreePath":"/p","exitCause":{"kind":"unknown_cause"}}}}"#,
                    ),
                ),
            ],
            expected_msg: "orca terminal show after close did not confirm terminal termination",
        },
    ];

    for case in neg_cases {
        h.truncate_log();
        let out = h.run(&["end", "my-term"], case.envs);
        assert_eq!(out.status, 2, "{}: {}", case.label, out.combined);
        assert!(
            out.combined.contains(case.expected_msg),
            "{}: expected '{}' in: {}",
            case.label,
            case.expected_msg,
            out.combined
        );
    }
}

#[test]
fn only_terminal_with_show_wait_read_close_are_ever_invoked_on_orca_across_all_subcommands() {
    let h = OrcaHarness::new();
    let s = h.run(&["status", "my-term"], &[]);
    assert_eq!(s.status, 0, "status: {}", s.combined);
    let w = h.run(&["wait", "my-term", "--timeout", "10"], &[]);
    assert_eq!(w.status, 0, "wait: {}", w.combined);
    let ev = h.run(&["events", "my-term", "--lines", "5"], &[]);
    assert_eq!(ev.status, 0, "events: {}", ev.combined);
    let end = h.run(
        &["end", "my-term"],
        &[
            ("STUB_CLOSE_EXIT", Some("0")),
            (
                "STUB_CLOSE_OUTPUT",
                Some(r#"{"ok":true,"result":{"close":{"handle":"my-term","tabId":"tab-123","ptyKilled":true}}}"#),
            ),
            ("STUB_SHOW_EXIT", Some("1")),
            (
                "STUB_SHOW_OUTPUT",
                Some(r#"{"ok":false,"error":{"code":"terminal_handle_stale","message":"terminal_handle_stale"}}"#),
            ),
        ],
    );
    assert_eq!(end.status, 0, "end: {}", end.combined);

    let lines = h.log_lines();
    assert!(!lines.is_empty());
    for arg in &lines {
        assert!(
            matches!(
                arg.as_str(),
                "terminal"
                    | "show"
                    | "wait"
                    | "read"
                    | "close"
                    | "my-term"
                    | "--terminal"
                    | "--json"
                    | "--timeout-ms"
                    | "10000"
                    | "--for"
                    | "exit"
                    | "--limit"
                    | "5"
                    | "--tab"
            ),
            "unexpected orca argument: {arg}"
        );
    }
}
