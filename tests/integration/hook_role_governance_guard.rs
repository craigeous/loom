use crate::common;

use common::{CmdOutput, TempDir};
use serde_json::json;
use std::path::PathBuf;

const GUARD_SHIM: &str = "plugins/loom/hooks/role-governance-guard.sh";
const INVALID_INPUT_REASON: &str = "Loom hook input invalid for pre-tool-use.";

const ORCH: &str =
    "Loom policy: Orchestrators cannot run test suites directly; delegate to an external worker.";
const EVAL: &str =
    "Loom policy: Evaluators are read-only and cannot mutate git history or checkout.";
const HC: &str = "Loom policy: hc is orchestrator-only; role sessions cannot call hc.";
const ORCA: &str = "Loom policy: orca is orchestrator-only; role sessions cannot call orca.";
const HC_ROLES: &[&str] = &[
    "researcher",
    "planner",
    "plan-evaluator",
    "developer",
    "code-evaluator",
    "foo",
];

fn real_plugin_root() -> PathBuf {
    common::repo_root().join("plugins/loom")
}

fn base_clean_envs() -> Vec<(&'static str, Option<&'static str>)> {
    vec![
        ("CLAUDE_PLUGIN_ROOT", None),
        ("PLUGIN_ROOT", None),
        ("HERDR_PLUGIN_ROOT", None),
        ("LOOM_ROLE", None),
        ("LOOM_ALLOW_ORCHESTRATOR_GATE", None),
    ]
}

fn run_guard_with_envs(extra_envs: &[(&str, Option<&str>)], stdin: &[u8]) -> CmdOutput {
    let mut envs = base_clean_envs();
    envs.extend_from_slice(extra_envs);
    common::run_shim(GUARD_SHIM, &[], None, &envs, Some(stdin))
}

fn run_direct_with_envs(extra_envs: &[(&str, Option<&str>)], stdin: &[u8]) -> CmdOutput {
    let mut envs = base_clean_envs();
    envs.extend_from_slice(extra_envs);
    common::run_loom(&["hook", "role-governance-guard"], None, &envs, Some(stdin))
}

fn command_payload(cmd: &str) -> String {
    json!({ "tool_input": { "command": cmd } }).to_string()
}

fn guard(role: Option<&str>, cmd: &str, allow_gate: bool) -> CmdOutput {
    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    let payload = command_payload(cmd);
    let mut envs = vec![("CLAUDE_PLUGIN_ROOT", Some(root_s.as_ref()))];
    if let Some(r) = role.filter(|s| !s.is_empty()) {
        envs.push(("LOOM_ROLE", Some(r)));
    }
    if allow_gate {
        envs.push(("LOOM_ALLOW_ORCHESTRATOR_GATE", Some("1")));
    }
    run_guard_with_envs(&envs, payload.as_bytes())
}

fn guard_codex(role: Option<&str>, cmd: &str) -> CmdOutput {
    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    let payload = command_payload(cmd);
    let mut envs = vec![("PLUGIN_ROOT", Some(root_s.as_ref()))];
    if let Some(r) = role.filter(|s| !s.is_empty()) {
        envs.push(("LOOM_ROLE", Some(r)));
    }
    run_guard_with_envs(&envs, payload.as_bytes())
}

fn assert_single_control_free_lf_line(text: &str, label: &str) {
    assert!(
        text.ends_with('\n'),
        "{label}: expected trailing LF in {text:?}"
    );
    assert!(
        !text.ends_with("\n\n"),
        "{label}: expected single trailing LF in {text:?}"
    );
    let body = &text[..text.len() - 1];
    assert!(
        !body.contains('\n'),
        "{label}: expected single line without embedded LF in {text:?}"
    );
    assert!(
        !body.bytes().any(|b| b < 0x20 || b == 0x7f),
        "{label}: unexpected control character in {text:?}"
    );
}

fn assert_allow(out: &CmdOutput, label: &str) {
    assert_eq!(
        out.status, 0,
        "{label}: expected exit 0, got {}: stdout={:?} stderr={:?}",
        out.status, out.stdout, out.stderr
    );
    assert!(
        out.stdout.is_empty(),
        "{label}: expected empty stdout, got {:?}",
        out.stdout
    );
    assert!(
        out.stderr.is_empty(),
        "{label}: expected empty stderr, got {:?}",
        out.stderr
    );
}

fn assert_claude_block(out: &CmdOutput, expected_reason: Option<&str>, label: &str) {
    assert_eq!(
        out.status, 2,
        "{label}: expected exit 2, got {}: stdout={:?} stderr={:?}",
        out.status, out.stdout, out.stderr
    );
    assert!(
        out.stdout.is_empty(),
        "{label}: expected empty stdout on Claude block, got {:?}",
        out.stdout
    );
    assert_single_control_free_lf_line(&out.stderr, label);
    if let Some(reason) = expected_reason {
        assert_eq!(
            out.stderr,
            format!("{reason}\n"),
            "{label}: unexpected Claude stderr reason"
        );
    }
}

fn assert_codex_deny(out: &CmdOutput, expected_reason: &str, label: &str) {
    assert_eq!(
        out.status, 0,
        "{label}: expected exit 0 on Codex deny, got {}: stdout={:?} stderr={:?}",
        out.status, out.stdout, out.stderr
    );
    assert!(
        out.stderr.is_empty(),
        "{label}: expected empty stderr on Codex deny, got {:?}",
        out.stderr
    );
    assert_single_control_free_lf_line(&out.stdout, label);
    let doc = out.json();
    assert_eq!(
        doc.get("hookSpecificOutput"),
        Some(&json!({
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": expected_reason
        })),
        "{label}: unexpected Codex hookSpecificOutput in {}",
        out.stdout
    );
}

fn assert_parity(label: &str, shim_out: &CmdOutput, direct_out: &CmdOutput) {
    assert_eq!(
        shim_out.status, direct_out.status,
        "{label}: status mismatch shim={} direct={}",
        shim_out.status, direct_out.status
    );
    assert_eq!(
        shim_out.stdout, direct_out.stdout,
        "{label}: stdout mismatch"
    );
    assert_eq!(
        shim_out.stderr, direct_out.stderr,
        "{label}: stderr mismatch"
    );
}

fn hc_guard_denied(cmd: &str) {
    for &role in HC_ROLES {
        let claude = guard(Some(role), cmd, false);
        assert_claude_block(
            &claude,
            Some(HC),
            &format!("hc claude role={role} cmd={cmd:?}"),
        );
        let codex = guard_codex(Some(role), cmd);
        assert_codex_deny(&codex, HC, &format!("hc codex role={role} cmd={cmd:?}"));
    }
}

fn orca_guard_denied(cmd: &str) {
    for &role in HC_ROLES {
        let claude = guard(Some(role), cmd, false);
        assert_claude_block(
            &claude,
            Some(ORCA),
            &format!("orca claude role={role} cmd={cmd:?}"),
        );
        let codex = guard_codex(Some(role), cmd);
        assert_codex_deny(&codex, ORCA, &format!("orca codex role={role} cmd={cmd:?}"));
    }
}

fn wire_allowed(role: Option<&str>, cmd: &str) {
    let claude = guard(role, cmd, false);
    assert_allow(&claude, &format!("allow claude role={role:?} cmd={cmd:?}"));
    let codex = guard_codex(role, cmd);
    assert_allow(&codex, &format!("allow codex role={role:?} cmd={cmd:?}"));
}

#[test]
fn unset_loom_role_fails_open_for_test_runners_and_git_mutation() {
    assert_allow(
        &guard(None, "scripts/check", false),
        "unset role scripts/check",
    );
    assert_allow(
        &guard(None, "git commit -m x", false),
        "unset role git commit",
    );
}

#[test]
fn orchestrator_blocks_scripts_check() {
    let out = guard(
        Some("orchestrator"),
        "TMPDIR=/private/tmp scripts/check",
        false,
    );
    assert_claude_block(&out, Some(ORCH), "orchestrator scripts/check");
}

#[test]
fn orchestrator_blocks_bats_cargo_test_npm_test_pytest() {
    for cmd in [
        "bats foo.bats",
        "cargo test",
        "npm test",
        "pytest -q",
        "cd x && bats a.bats",
    ] {
        let out = guard(Some("orchestrator"), cmd, false);
        assert_claude_block(&out, Some(ORCH), cmd);
    }
}

#[test]
fn orchestrator_may_run_scripts_check_with_loom_allow_orchestrator_gate() {
    let out = guard(Some("orchestrator"), "scripts/check", true);
    assert_allow(&out, "orchestrator GATE=1 scripts/check");

    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    let direct = run_direct_with_envs(
        &[
            ("CLAUDE_PLUGIN_ROOT", Some(root_s.as_ref())),
            ("LOOM_ROLE", Some("orchestrator")),
            ("LOOM_ALLOW_ORCHESTRATOR_GATE", Some("1")),
        ],
        command_payload("scripts/check").as_bytes(),
    );
    assert_parity("orchestrator gate allow direct", &out, &direct);
}

#[test]
fn orchestrator_gate_allowance_does_not_unlock_bats() {
    let out = guard(Some("orchestrator"), "bats foo.bats", true);
    assert_claude_block(&out, Some(ORCH), "orchestrator GATE=1 bats");
}

#[test]
fn orchestrator_allows_non_test_commands() {
    for cmd in [
        "git status",
        "git commit -m x",
        "git show HEAD",
        "ls scripts",
    ] {
        assert_allow(&guard(Some("orchestrator"), cmd, false), cmd);
    }
}

#[test]
fn evaluators_block_git_mutation() {
    for role in ["plan-evaluator", "code-evaluator"] {
        for cmd in [
            "git commit -m x",
            "git push",
            "git merge x",
            "git rebase main",
            "git cherry-pick abc",
            "git apply p.diff",
            "git reset --hard HEAD~1",
        ] {
            let out = guard(Some(role), cmd, false);
            assert_claude_block(&out, Some(EVAL), &format!("{role}: {cmd}"));
        }
    }
}

#[test]
fn code_evaluator_allows_read_only_inspection() {
    for cmd in [
        "git diff HEAD~1",
        "git log --oneline",
        "git reset --soft HEAD",
        "cat file",
        "scripts/check",
        "bats x.bats",
    ] {
        assert_allow(&guard(Some("code-evaluator"), cmd, false), cmd);
    }
}

#[test]
fn arguments_mentioning_test_runners_or_mutations_are_allowed() {
    for role in [
        "orchestrator",
        "code-evaluator",
        "plan-evaluator",
        "developer",
    ] {
        for cmd in [
            "echo bats",
            "git log --grep=bats",
            "cat test.bats",
            "echo 'git commit'",
            r#"echo "scripts/check""#,
        ] {
            assert_allow(&guard(Some(role), cmd, false), &format!("{role}: {cmd}"));
        }
    }
}

#[test]
fn landing_exception_does_not_unlock_other_runners_in_compound_commands() {
    assert_claude_block(
        &guard(Some("orchestrator"), "scripts/check && bats foo.bats", true),
        Some(ORCH),
        "compound && bats",
    );
    assert_claude_block(
        &guard(Some("orchestrator"), "bats foo.bats; scripts/check", true),
        Some(ORCH),
        "compound bats;",
    );
    assert_allow(
        &guard(Some("orchestrator"), "scripts/check", true),
        "GATE=1 scripts/check",
    );
}

#[test]
fn evaluators_block_git_mutation_behind_value_taking_global_options() {
    for cmd in [
        "git -C /tmp commit -m x",
        "git -c user.name=x commit -m x",
        "git --git-dir /tmp/g push",
        "git --git-dir=/tmp/g -C /tmp reset --hard",
        "git --no-pager -C . merge x",
    ] {
        assert_claude_block(
            &guard(Some("code-evaluator"), cmd, false),
            Some(EVAL),
            &format!("code-evaluator: {cmd}"),
        );
        assert_claude_block(
            &guard(Some("plan-evaluator"), cmd, false),
            Some(EVAL),
            &format!("plan-evaluator: {cmd}"),
        );
    }
    assert_allow(
        &guard(Some("code-evaluator"), "git -C /tmp log --oneline", false),
        "code-evaluator -C log",
    );
}

#[test]
fn quoted_command_words_are_dequoted_quoted_arguments_ignored() {
    assert_claude_block(
        &guard(Some("orchestrator"), "'bats' tests", false),
        Some(ORCH),
        "'bats' tests",
    );
    assert_claude_block(
        &guard(Some("orchestrator"), r#""cargo" test"#, false),
        Some(ORCH),
        "\"cargo\" test",
    );
    assert_claude_block(
        &guard(Some("code-evaluator"), "git 'commit' -m x", false),
        Some(EVAL),
        "git 'commit'",
    );
    assert_claude_block(
        &guard(Some("code-evaluator"), r#"git "commit" -m x"#, false),
        Some(EVAL),
        "git \"commit\"",
    );
    assert_allow(
        &guard(Some("orchestrator"), "echo 'bats'", false),
        "echo 'bats'",
    );
    assert_allow(
        &guard(Some("orchestrator"), "echo 'a; bats'", false),
        "echo 'a; bats'",
    );
    assert_allow(
        &guard(Some("code-evaluator"), r#"git log --grep="bats""#, false),
        "git log --grep=\"bats\"",
    );
    assert_allow(
        &guard(Some("code-evaluator"), "git log --grep='commit'", false),
        "git log --grep='commit'",
    );
}

#[test]
fn missing_or_empty_command_allows() {
    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    let envs = [
        ("LOOM_ROLE", Some("orchestrator")),
        ("CLAUDE_PLUGIN_ROOT", Some(root_s.as_ref())),
    ];
    assert_allow(
        &run_guard_with_envs(&envs, br#"{"tool_input":{}}"#),
        "missing command",
    );
    assert_allow(
        &run_guard_with_envs(&envs, br#"{"tool_input":{"command":""}}"#),
        "empty command",
    );
}

#[test]
fn claude_wire_stderr_reason_empty_stdout_exit_2() {
    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    let envs = [
        ("LOOM_ROLE", Some("orchestrator")),
        ("CLAUDE_PLUGIN_ROOT", Some(root_s.as_ref())),
    ];
    let payload = br#"{"tool_input":{"command":"cargo test"}}"#;
    let out = run_guard_with_envs(&envs, payload);
    assert_claude_block(&out, Some(ORCH), "Claude wire");

    let direct = run_direct_with_envs(&envs, payload);
    assert_parity("claude wire direct", &out, &direct);
}

#[test]
fn codex_wire_deny_json_on_stdout_exit_0() {
    let out = guard_codex(Some("code-evaluator"), "git push");
    assert_codex_deny(&out, EVAL, "Codex wire deny");

    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    let direct = run_direct_with_envs(
        &[
            ("LOOM_ROLE", Some("code-evaluator")),
            ("PLUGIN_ROOT", Some(root_s.as_ref())),
        ],
        command_payload("git push").as_bytes(),
    );
    assert_parity("codex deny direct", &out, &direct);
}

#[test]
fn codex_wire_allow_is_silent_exit_0() {
    let out = guard_codex(Some("orchestrator"), "git status");
    assert_allow(&out, "Codex wire allow");

    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    let direct = run_direct_with_envs(
        &[
            ("LOOM_ROLE", Some("orchestrator")),
            ("PLUGIN_ROOT", Some(root_s.as_ref())),
        ],
        command_payload("git status").as_bytes(),
    );
    assert_parity("codex allow direct", &out, &direct);
}

#[test]
fn invalid_root_invalid_json_and_wrong_typed_command_fail_closed() {
    let root = real_plugin_root();
    let root_s = root.to_string_lossy();

    let no_root = run_guard_with_envs(
        &[("LOOM_ROLE", Some("orchestrator"))],
        br#"{"tool_input":{"command":"ls"}}"#,
    );
    assert_claude_block(&no_root, Some(INVALID_INPUT_REASON), "invalid root");
    let direct_no_root = run_direct_with_envs(
        &[("LOOM_ROLE", Some("orchestrator"))],
        br#"{"tool_input":{"command":"ls"}}"#,
    );
    assert_parity("invalid root direct", &no_root, &direct_no_root);

    let bad_json = run_guard_with_envs(
        &[
            ("LOOM_ROLE", Some("orchestrator")),
            ("CLAUDE_PLUGIN_ROOT", Some(root_s.as_ref())),
        ],
        b"not json",
    );
    assert_claude_block(&bad_json, Some(INVALID_INPUT_REASON), "invalid json");

    let bad_cmd_type = run_guard_with_envs(
        &[
            ("LOOM_ROLE", Some("orchestrator")),
            ("CLAUDE_PLUGIN_ROOT", Some(root_s.as_ref())),
        ],
        br#"{"tool_input":{"command":5}}"#,
    );
    assert_claude_block(&bad_cmd_type, Some(INVALID_INPUT_REASON), "command=5");
}

#[test]
fn quoted_executable_paths_containing_spaces_blocked_at_command_position() {
    assert_claude_block(
        &guard(Some("orchestrator"), r#""/tmp/my tools/bats" tests"#, false),
        Some(ORCH),
        "quoted space bats",
    );
    assert_claude_block(
        &guard(
            Some("orchestrator"),
            "'/tmp/space dir/scripts/check'",
            false,
        ),
        Some(ORCH),
        "quoted space check",
    );
    assert_allow(
        &guard(
            Some("orchestrator"),
            r#""/tmp/space dir/scripts/check""#,
            true,
        ),
        "quoted space check with GATE=1",
    );
    assert_allow(
        &guard(Some("orchestrator"), r#"echo "/tmp/my tools/bats""#, false),
        "echo quoted space bats",
    );
}

#[test]
fn quoted_executable_paths_with_spaces_blocked_after_env_assignments() {
    assert_claude_block(
        &guard(
            Some("orchestrator"),
            r#"FOO=1 "/tmp/my tools/bats" tests"#,
            false,
        ),
        Some(ORCH),
        "FOO=1 quoted space bats",
    );
    assert_claude_block(
        &guard(
            Some("orchestrator"),
            r#"FOO=1 "/tmp/space dir/scripts/check""#,
            false,
        ),
        Some(ORCH),
        "FOO=1 quoted space check",
    );
    assert_allow(
        &guard(
            Some("orchestrator"),
            r#"FOO=1 "/tmp/space dir/scripts/check""#,
            true,
        ),
        "FOO=1 quoted space check GATE=1",
    );
    assert_allow(
        &guard(
            Some("orchestrator"),
            r#"echo FOO=1 "/tmp/my tools/bats""#,
            false,
        ),
        "echo FOO=1 quoted space bats",
    );
}

#[test]
fn herdr_root_retired_lone_herdr_plugin_root_fails_closed() {
    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    let payload = command_payload("git commit -m x");
    let out = run_guard_with_envs(
        &[
            ("LOOM_ROLE", Some("code-evaluator")),
            ("HERDR_PLUGIN_ROOT", Some(root_s.as_ref())),
        ],
        payload.as_bytes(),
    );
    assert_claude_block(&out, Some(INVALID_INPUT_REASON), "herdr root retired");
}

#[test]
fn root_both_plugin_root_and_claude_plugin_root_same_root_selects_codex() {
    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    let envs = [
        ("LOOM_ROLE", Some("code-evaluator")),
        ("PLUGIN_ROOT", Some(root_s.as_ref())),
        ("CLAUDE_PLUGIN_ROOT", Some(root_s.as_ref())),
    ];

    let allow_out = run_guard_with_envs(&envs, command_payload("git status").as_bytes());
    assert_allow(&allow_out, "dual same root allow");

    let deny_payload = command_payload("git commit -m x");
    let deny_out = run_guard_with_envs(&envs, deny_payload.as_bytes());
    assert_codex_deny(&deny_out, EVAL, "dual same root deny");

    let direct = run_direct_with_envs(&envs, deny_payload.as_bytes());
    assert_parity("dual same root deny direct", &deny_out, &direct);
}

#[test]
fn root_distinct_valid_plugin_root_and_claude_plugin_root_ambiguous_fails_closed() {
    let second_root = TempDir::new("second-root");
    common::write_file(
        &second_root.path().join(".claude-plugin/plugin.json"),
        "{\"name\":\"loom\",\"version\":\"0.3.0\"}\n",
    );
    let real_root = real_plugin_root();
    let real_s = real_root.to_string_lossy();
    let second_s = second_root.path().to_string_lossy();
    let out = run_guard_with_envs(
        &[
            ("LOOM_ROLE", Some("code-evaluator")),
            ("PLUGIN_ROOT", Some(real_s.as_ref())),
            ("CLAUDE_PLUGIN_ROOT", Some(second_s.as_ref())),
        ],
        command_payload("git status").as_bytes(),
    );
    assert_claude_block(&out, Some(INVALID_INPUT_REASON), "ambiguous distinct roots");
}

#[test]
fn hc_direct_invocation_is_denied() {
    hc_guard_denied("hc ls");
    hc_guard_denied("hc run --bg x claude");
    hc_guard_denied("hc get t1 --json");

    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    let envs = [
        ("CLAUDE_PLUGIN_ROOT", Some(root_s.as_ref())),
        ("LOOM_ROLE", Some("developer")),
    ];
    let payload = command_payload("hc ls");
    assert_parity(
        "hc direct parity",
        &run_guard_with_envs(&envs, payload.as_bytes()),
        &run_direct_with_envs(&envs, payload.as_bytes()),
    );
}

#[test]
fn hc_assignment_and_env_prefixes_are_denied() {
    for cmd in [
        "A=1 hc ls",
        "env A=1 hc get t1",
        "A=1 env B=2 hc ls",
        "env -i hc ls",
        "command hc read t1",
        "exec hc ls",
        "time hc ls",
    ] {
        hc_guard_denied(cmd);
    }
}

#[test]
fn hc_sh_c_strings_are_denied() {
    for cmd in [
        r#"sh -c "hc ls""#,
        "sh -c 'hc kill t1'",
        r#"sh -c "echo a; hc ls""#,
    ] {
        hc_guard_denied(cmd);
    }
}

#[test]
fn hc_bash_c_strings_are_denied() {
    for cmd in [
        r#"bash -c "hc ls""#,
        "bash -lc 'hc send t1 x'",
        r#"env -i bash -c "hc ls""#,
    ] {
        hc_guard_denied(cmd);
    }
}

#[test]
fn hc_eval_strings_are_denied() {
    for cmd in [r#"eval "hc ls""#, "eval 'hc rm t1'"] {
        hc_guard_denied(cmd);
    }
}

#[test]
fn hc_backtick_substitution_is_denied() {
    for cmd in ["echo `hc ls`", "x=`hc get t1`"] {
        hc_guard_denied(cmd);
    }
}

#[test]
fn hc_command_substitution_is_denied() {
    for cmd in ["echo $(hc ls)", "x=$(hc get t1); echo $x"] {
        hc_guard_denied(cmd);
    }
}

#[test]
fn hc_timeout_wrapper_is_denied() {
    for cmd in ["timeout 5 hc wait t1", "timeout -k 1 5 hc ls"] {
        hc_guard_denied(cmd);
    }
}

#[test]
fn hc_xargs_is_denied() {
    for cmd in [
        "echo t1 | xargs hc get",
        r#"printf 't1\n' | xargs -I{} hc kill {}"#,
    ] {
        hc_guard_denied(cmd);
    }
}

#[test]
fn hc_absolute_and_relative_paths_are_denied() {
    for cmd in [
        "/usr/local/bin/hc ls",
        "/opt/homebrew/bin/hc kill t1",
        "./hc ls",
    ] {
        hc_guard_denied(cmd);
    }
}

#[test]
fn hc_chained_nohup_exec_terminated_and_quote_obfuscated_forms_denied() {
    for cmd in [
        "ls && hc send t1 x",
        "nohup hc wait t1",
        r"find . -exec hc\;",
        "ls;hc ls",
        "echo $(hc)",
        r#"h"c" ls"#,
        r"h\c ls",
    ] {
        hc_guard_denied(cmd);
    }
}

#[test]
fn hc_unbalanced_quote_does_not_bypass_hc_deny() {
    hc_guard_denied("hc ls # '");
}

#[test]
fn hc_unspaced_pipe_and_background_separators_are_denied() {
    for cmd in ["ls|hc ls", "ls&hc ls"] {
        hc_guard_denied(cmd);
    }
}

#[test]
fn hc_line_continuation_inside_executable_name_is_denied() {
    for cmd in ["h\\\nc ls", "h\\\nc get t1", "ls && h\\\nc send t1 x"] {
        hc_guard_denied(cmd);
    }
}

#[test]
fn hc_line_continuation_inside_path_executable_name_is_denied() {
    for cmd in ["/usr/local/bin/h\\\nc ls", "./h\\\nc kill t1"] {
        hc_guard_denied(cmd);
    }
}

#[test]
fn hc_line_continuation_inside_sh_c_or_bash_c_string_is_denied() {
    for cmd in [
        "sh -c \"h\\\nc ls\"",
        "sh -c 'h\\\nc ls'",
        "bash -c \"h\\\nc ls\"",
        "bash -lc 'h\\\nc get t1'",
    ] {
        hc_guard_denied(cmd);
    }
}

#[test]
fn hc_escaped_backslash_before_newline_does_not_hide_later_hc() {
    hc_guard_denied("x\\\\\nhc ls");
}

#[test]
fn hc_words_merely_containing_hc_allowed_for_every_role() {
    let mut roles: Vec<Option<&str>> = vec![None, Some("orchestrator")];
    roles.extend(HC_ROLES.iter().copied().map(Some));
    for role in roles {
        for cmd in [
            "echo abc",
            "which-hc",
            "./hc.sh",
            "git status",
            "rg -n chc plugins",
        ] {
            wire_allowed(role, cmd);
        }
    }
}

#[test]
fn hc_documented_false_positives_denied_for_non_orchestrator_roles() {
    hc_guard_denied(r#"git commit -m "hc run""#);
    hc_guard_denied("echo hc");
}

#[test]
fn hc_orchestrator_and_unset_loom_role_not_affected() {
    for cmd in [
        "hc ls",
        "/usr/local/bin/hc run --bg x claude",
        r#"sh -c "hc ls""#,
    ] {
        wire_allowed(Some("orchestrator"), cmd);
        wire_allowed(None, cmd);
    }
}

#[test]
fn unset_loom_role_exits_0_immediately_even_with_unset_plugin_root_or_invalid_json() {
    let p1 = br#"{"tool_input":{"command":"git fetch origin main"}}"#;
    let out1 = run_guard_with_envs(&[], p1);
    assert_allow(&out1, "unset role unset root valid json");
    assert_parity(
        "unset role valid json direct",
        &out1,
        &run_direct_with_envs(&[], p1),
    );

    let out2 = run_guard_with_envs(&[], b"not json");
    assert_allow(&out2, "unset role unset root invalid json");
    assert_parity(
        "unset role invalid json direct",
        &out2,
        &run_direct_with_envs(&[], b"not json"),
    );
}

#[test]
fn orca_direct_path_variant_shell_substitution_and_obfuscated_forms_denied() {
    for cmd in [
        "orca status --json",
        "/Applications/Orca.app/Contents/Resources/bin/orca terminal list",
        "orca-dev worktree list",
        "orca-ide status",
        r#"sh -c "orca terminal read t1""#,
        "echo $(orca agent list)",
        r#"o"r"ca status"#,
        "o\\\nrca status",
    ] {
        orca_guard_denied(cmd);
    }

    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    let envs = [
        ("PLUGIN_ROOT", Some(root_s.as_ref())),
        ("LOOM_ROLE", Some("developer")),
    ];
    let payload = command_payload("orca status --json");
    assert_parity(
        "orca codex direct parity",
        &run_guard_with_envs(&envs, payload.as_bytes()),
        &run_direct_with_envs(&envs, payload.as_bytes()),
    );
}

#[test]
fn orca_non_invocations_and_orchestrator_unset_loom_role_allowed_both_wires() {
    let mut roles: Vec<Option<&str>> = vec![None, Some("orchestrator")];
    roles.extend(HC_ROLES.iter().copied().map(Some));
    for role in roles {
        for cmd in [
            "loom-host-orca status t1",
            "cat src/host_orca.rs",
            "cat orca-host-v1.json",
            "which-orca",
        ] {
            wire_allowed(role, cmd);
        }
    }
    for cmd in ["orca status --json", "orca terminal create --command ls"] {
        wire_allowed(Some("orchestrator"), cmd);
        wire_allowed(None, cmd);
    }
}
