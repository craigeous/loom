use crate::common;

use common::{CmdOutput, TempDir};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

const GUARD_SHIM: &str = "plugins/loom/hooks/git-identity-guard.sh";
const INVALID_INPUT_REASON: &str = "Loom hook input invalid for pre-tool-use.";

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
    common::run_loom(&["hook", "git-identity-guard"], None, &envs, Some(stdin))
}

fn guard(json_payload: &str) -> CmdOutput {
    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    run_guard_with_envs(
        &[("CLAUDE_PLUGIN_ROOT", Some(root_s.as_ref()))],
        json_payload.as_bytes(),
    )
}

fn guard_codex(json_payload: &str) -> CmdOutput {
    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    run_guard_with_envs(
        &[("PLUGIN_ROOT", Some(root_s.as_ref()))],
        json_payload.as_bytes(),
    )
}

fn command_payload(cmd: &str) -> String {
    json!({ "tool_input": { "command": cmd } }).to_string()
}

fn guard_cmd(cmd: &str) -> CmdOutput {
    guard(&command_payload(cmd))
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

fn assert_codex_deny(out: &CmdOutput, expected_reason: Option<&str>, label: &str) {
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
    let hook_out = doc
        .get("hookSpecificOutput")
        .unwrap_or_else(|| panic!("{label}: missing hookSpecificOutput in {}", out.stdout));
    assert_eq!(
        hook_out.get("hookEventName").and_then(Value::as_str),
        Some("PreToolUse"),
        "{label}: unexpected hookEventName in {}",
        out.stdout
    );
    assert_eq!(
        hook_out.get("permissionDecision").and_then(Value::as_str),
        Some("deny"),
        "{label}: unexpected permissionDecision in {}",
        out.stdout
    );
    let actual_reason = hook_out
        .get("permissionDecisionReason")
        .and_then(Value::as_str)
        .unwrap_or_else(|| {
            panic!(
                "{label}: missing permissionDecisionReason in {}",
                out.stdout
            )
        });
    assert!(
        !actual_reason.is_empty(),
        "{label}: empty permissionDecisionReason"
    );
    if let Some(reason) = expected_reason {
        assert_eq!(
            *hook_out,
            json!({
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": reason
            }),
            "{label}: unexpected hookSpecificOutput JSON"
        );
    }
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

fn assert_fixture(client: &str, case_name: &str) {
    let repo = common::repo_root();
    let fixture_dir = repo
        .join("plugins/loom/hooks/fixtures/hook-wire-v1")
        .join(client)
        .join("pre-tool-use");
    let input_path = fixture_dir.join(format!("{case_name}.input.json"));
    let input_bytes = fs::read(&input_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", input_path.display()));
    let input_json: Value = serde_json::from_slice(&input_bytes)
        .unwrap_or_else(|e| panic!("invalid JSON in {}: {e}", input_path.display()));

    let schema_path = repo.join("plugins/loom/schemas/loom-hook-wire-fixture-v1.schema.json");
    if let Err(errs) = common::validate_json_schema(&schema_path, &input_json) {
        panic!(
            "schema validation failed for {}: {}",
            input_path.display(),
            errs.join("; ")
        );
    }
    assert!(
        input_json.get("tool_input").is_some_and(Value::is_object),
        "{}: expected .tool_input to be an object",
        input_path.display()
    );

    let expected_exit: i32 = fs::read_to_string(fixture_dir.join(format!("{case_name}.exit")))
        .expect("read fixture .exit")
        .trim_end_matches('\n')
        .parse()
        .expect("parse fixture .exit");
    let expected_stdout = fs::read_to_string(fixture_dir.join(format!("{case_name}.stdout")))
        .expect("read fixture .stdout");
    let expected_stderr = fs::read_to_string(fixture_dir.join(format!("{case_name}.stderr")))
        .expect("read fixture .stderr");

    let env_var = match client {
        "codex" => "PLUGIN_ROOT",
        _ => "CLAUDE_PLUGIN_ROOT",
    };
    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    let envs = [(env_var, Some(root_s.as_ref()))];

    let shim_out = run_guard_with_envs(&envs, &input_bytes);
    let direct_out = run_direct_with_envs(&envs, &input_bytes);
    assert_parity(&format!("{client}/{case_name}"), &shim_out, &direct_out);

    assert_eq!(
        shim_out.status, expected_exit,
        "{client}/{case_name}: exit mismatch"
    );
    assert_eq!(
        shim_out.stdout, expected_stdout,
        "{client}/{case_name}: stdout mismatch"
    );
    assert_eq!(
        shim_out.stderr, expected_stderr,
        "{client}/{case_name}: stderr mismatch"
    );
}

// ---------------------------------------------------------------------------
// BLOCK cases (exit 2) — identity override detected (Claude wire)
// ---------------------------------------------------------------------------

#[test]
fn block_b01_commit_author_eq_with_quoted_value() {
    let out = guard(r#"{"tool_input":{"command":"git commit --author=\"x <x@y>\" -m z"}}"#);
    assert_claude_block(&out, None, "B01");
}

#[test]
fn block_b02_dash_c_user_email_override() {
    let out = guard(r#"{"tool_input":{"command":"git -c user.email=x@y commit -m z"}}"#);
    assert_claude_block(&out, None, "B02");
}

#[test]
fn block_b03_dash_c_user_name_override() {
    let out = guard(r#"{"tool_input":{"command":"git -c user.name=Foo commit -m z"}}"#);
    assert_claude_block(&out, None, "B03");
}

#[test]
fn block_b04_inline_git_author_name_env() {
    let out = guard(r#"{"tool_input":{"command":"GIT_AUTHOR_NAME=Foo git commit -m z"}}"#);
    assert_claude_block(&out, None, "B04");
}

#[test]
fn block_b05_exported_git_committer_email_env() {
    let out =
        guard(r#"{"tool_input":{"command":"export GIT_COMMITTER_EMAIL=x@y; git commit -m z"}}"#);
    assert_claude_block(&out, None, "B05");
}

#[test]
fn block_b06_author_with_space_form() {
    let out = guard(r#"{"tool_input":{"command":"git commit --author bar -m z"}}"#);
    assert_claude_block(&out, None, "B06");
}

#[test]
fn block_b07_dash_c_git_author_name_override() {
    let out = guard(r#"{"tool_input":{"command":"git -c GIT_AUTHOR_NAME=x commit"}}"#);
    assert_claude_block(&out, None, "B07");
}

#[test]
fn block_b08_author_eq_with_quoted_value_and_quoted_message() {
    let out = guard(r#"{"tool_input":{"command":"git commit --author=\"evil <e@e>\" -m \"ok\""}}"#);
    assert_claude_block(&out, None, "B08");
}

#[test]
fn block_b09_author_eq_beside_escaped_inner_quote() {
    let out =
        guard(r#"{"tool_input":{"command":"git commit --author=evil -m \"say \\\"hi\\\"\""}}"#);
    assert_claude_block(&out, None, "B09");
}

#[test]
fn block_b10_read_over_block_dash_c_user_email_on_log() {
    let out = guard(r#"{"tool_input":{"command":"git -c user.email=x@y log"}}"#);
    assert_claude_block(&out, None, "B10");
}

#[test]
fn block_b11_read_over_block_git_log_author_eq() {
    let out = guard(r#"{"tool_input":{"command":"git log --author=alice"}}"#);
    assert_claude_block(&out, None, "B11");
}

#[test]
fn block_stderr_single_control_char_free_lf_terminated_line() {
    let payload = r#"{"tool_input":{"command":"git commit --author=evil -m z"}}"#;
    let expected = "loom identity guard: blocked --author override (ADR 0003 requires the uniform commit identity).";
    let out = guard(payload);
    assert_claude_block(&out, Some(expected), "BLOCK stderr exact");

    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    let direct = run_direct_with_envs(
        &[("CLAUDE_PLUGIN_ROOT", Some(root_s.as_ref()))],
        payload.as_bytes(),
    );
    assert_parity("claude block direct", &out, &direct);
}

// ---------------------------------------------------------------------------
// ALLOW cases (exit 0) — no identity override (Claude wire)
// ---------------------------------------------------------------------------

#[test]
fn allow_a01_plain_commit_no_override() {
    let payload = r#"{"tool_input":{"command":"git commit -m \"msg\""}}"#;
    let out = guard(payload);
    assert_allow(&out, "A01");

    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    let direct = run_direct_with_envs(
        &[("CLAUDE_PLUGIN_ROOT", Some(root_s.as_ref()))],
        payload.as_bytes(),
    );
    assert_parity("claude allow direct", &out, &direct);
}

#[test]
fn allow_a02_dash_c_core_is_non_identity_config() {
    let out = guard(r#"{"tool_input":{"command":"git -c core.pager=cat log"}}"#);
    assert_allow(&out, "A02");
}

#[test]
fn allow_a03_not_a_git_command() {
    let out = guard(r#"{"tool_input":{"command":"ls -la"}}"#);
    assert_allow(&out, "A03");
}

#[test]
fn allow_a04_git_only_as_substring_of_another_word() {
    let out = guard(r#"{"tool_input":{"command":"echo legitimate=1"}}"#);
    assert_allow(&out, "A04");
}

// Accepted false positives: tokens are scanned in the raw text, quoted bodies
// included, so recognized tokens inside messages or read filters are blocked.
#[test]
fn block_f05_author_flag_text_inside_message_body() {
    let out = guard(r#"{"tool_input":{"command":"git commit -m \"fix --author= parsing\""}}"#);
    assert_claude_block(&out, None, "F05");
}

#[test]
fn block_f07_git_author_name_inside_message_body() {
    let out = guard(
        r#"{"tool_input":{"command":"git commit -m \"set GIT_AUTHOR_NAME=foo in script\""}}"#,
    );
    assert_claude_block(&out, None, "F07");
}

#[test]
fn block_f08_dash_c_user_email_inside_message_body() {
    let out =
        guard(r#"{"tool_input":{"command":"git commit -m \"add -c user.email= override\""}}"#);
    assert_claude_block(&out, None, "F08");
}

#[test]
fn block_f09_grep_value_naming_the_author_flag() {
    let out = guard(r#"{"tool_input":{"command":"git log --grep=\"--author=\""}}"#);
    assert_claude_block(&out, None, "F09");
}

#[test]
fn block_f10_escaped_inner_quote_message_with_author_flag_text() {
    let out = guard(
        r#"{"tool_input":{"command":"git commit -m \"use \\\"--author=\\\" flag carefully\""}}"#,
    );
    assert_claude_block(&out, None, "F10");
}

// ---------------------------------------------------------------------------
// Wrapped commands, unbalanced quoting, env/-c variants
// ---------------------------------------------------------------------------

#[test]
fn block_w01_author_flag_inside_bash_c_quoted_body() {
    let out = guard(r#"{"tool_input":{"command":"bash -c \"git commit --author=x -m z\""}}"#);
    assert_claude_block(&out, None, "W01");
}

#[test]
fn block_w02_author_flag_inside_sh_c_single_quoted_body() {
    let out = guard(r#"{"tool_input":{"command":"sh -c 'git commit --author x -m z'"}}"#);
    assert_claude_block(&out, None, "W02");
}

#[test]
fn block_w03_env_wrapper_with_git_committer_name_assignment() {
    let out = guard(r#"{"tool_input":{"command":"env GIT_COMMITTER_NAME=x git commit -m z"}}"#);
    assert_claude_block(&out, None, "W03");
}

#[test]
fn block_w04_git_author_date_assignment() {
    let out = guard(r#"{"tool_input":{"command":"GIT_AUTHOR_DATE=2020-01-01 git commit -m z"}}"#);
    assert_claude_block(&out, None, "W04");
}

#[test]
fn block_w05_unbalanced_quoting_does_not_discard_recognized_token() {
    let out = guard(r#"{"tool_input":{"command":"git commit --author=x -m \"wip"}}"#);
    assert_claude_block(&out, None, "W05");
}

#[test]
fn block_w06_dash_c_author_name_and_committer_email_overrides() {
    assert_claude_block(
        &guard(r#"{"tool_input":{"command":"git -c author.name=x commit -m z"}}"#),
        None,
        "W06 author.name",
    );
    assert_claude_block(
        &guard(r#"{"tool_input":{"command":"git -c committer.email=x@y commit -m z"}}"#),
        None,
        "W06 committer.email",
    );
}

#[test]
fn block_w07_dash_c_with_quoted_user_key_inside_bash_c() {
    let out = guard(r#"{"tool_input":{"command":"bash -c \"git -c user.name=x commit -m z\""}}"#);
    assert_claude_block(&out, None, "W07");
}

#[test]
fn block_w08_dash_c_git_committer_email_override() {
    let out = guard(r#"{"tool_input":{"command":"git -c GIT_COMMITTER_EMAIL=x commit -m z"}}"#);
    assert_claude_block(&out, None, "W08");
}

// ---------------------------------------------------------------------------
// git config identity writes (all scopes) vs safe reads
// ---------------------------------------------------------------------------

#[test]
fn block_c01_git_config_user_name_and_user_email() {
    assert_claude_block(
        &guard(r#"{"tool_input":{"command":"git config user.name Foo"}}"#),
        None,
        "C01 user.name",
    );
    assert_claude_block(
        &guard(r#"{"tool_input":{"command":"git config user.email x@y"}}"#),
        None,
        "C01 user.email",
    );
}

#[test]
fn block_c02_git_config_in_each_scope_and_file_form() {
    for cmd in [
        "git config --local user.name Foo",
        "git config --global user.email x@y",
        "git config --system user.name Foo",
        "git config --file .gitconfig user.email x@y",
        "git config --global author.name Foo",
        "git config committer.email x@y",
    ] {
        assert_claude_block(&guard_cmd(cmd), None, cmd);
    }
}

#[test]
fn block_c03_unset_replace_all_add_and_edit_forms() {
    for cmd in [
        "git config --unset user.name",
        "git config --global --unset-all user.email",
        "git config --replace-all user.name Foo",
        "git config --add user.email x@y",
        "git config --edit --global user.name",
        "git config --global --unset committer.name",
    ] {
        assert_claude_block(&guard_cmd(cmd), None, cmd);
    }
}

#[test]
fn block_c04_quoted_value_and_wrapped_git_config_write() {
    assert_claude_block(
        &guard(r#"{"tool_input":{"command":"git config user.name \"Foo Bar\""}}"#),
        None,
        "C04 quoted value",
    );
    assert_claude_block(
        &guard(r#"{"tool_input":{"command":"bash -c \"git config --global user.email x@y\""}}"#),
        None,
        "C04 bash -c",
    );
}

#[test]
fn block_c05_write_after_safe_read_on_later_line() {
    let out = guard(
        r#"{"tool_input":{"command":"git config --get user.name\ngit config user.name Foo"}}"#,
    );
    assert_claude_block(&out, None, "C05");
}

#[test]
fn block_c06_write_after_safe_read_on_same_line() {
    assert_claude_block(
        &guard(
            r#"{"tool_input":{"command":"git config --get user.name; git config user.name Evil"}}"#,
        ),
        None,
        "C06 semicolon claude",
    );
    assert_claude_block(
        &guard(
            r#"{"tool_input":{"command":"git config --get user.name && git config user.name Evil"}}"#,
        ),
        None,
        "C06 && claude",
    );
    assert_codex_deny(
        &guard_codex(
            r#"{"tool_input":{"command":"git config --get user.name; git config user.name Evil"}}"#,
        ),
        None,
        "C06 semicolon codex",
    );
}

#[test]
fn block_b12_quoted_bare_author_flag_claude_and_codex_wire() {
    let sq_json = r#"{"tool_input":{"command":"git commit \u0027--author\u0027 \u0027Evil <evil@example.com>\u0027 -m z"}}"#;
    assert_claude_block(&guard(sq_json), None, "B12 single-quoted claude");
    assert_claude_block(
        &guard(r#"{"tool_input":{"command":"git commit \"--author\" \"Evil <e@e>\" -m z"}}"#),
        None,
        "B12 double-quoted claude",
    );
    assert_codex_deny(&guard_codex(sq_json), None, "B12 single-quoted codex");
}

#[test]
fn allow_r01_bare_reads_of_identity_keys() {
    for cmd in [
        "git config user.name",
        "git config user.email",
        "git config --global user.name",
        "git config --get user.email",
        "git config --global --get user.name",
        "git config --list",
        "git config --get-all user.email",
        "git config user.name && git commit -m z",
        "git config --local user.email | cat",
    ] {
        assert_allow(&guard_cmd(cmd), cmd);
    }
}

#[test]
fn allow_r02_non_identity_git_config_writes_untouched() {
    assert_allow(
        &guard(r#"{"tool_input":{"command":"git config core.editor vim"}}"#),
        "R02 core.editor",
    );
    assert_allow(
        &guard(r#"{"tool_input":{"command":"git config --global pull.rebase true"}}"#),
        "R02 pull.rebase",
    );
}

#[test]
fn allow_r03_ordinary_commit_mentioning_config_in_prose() {
    let out = guard(r#"{"tool_input":{"command":"git commit -m \"tidy config loading\""}}"#);
    assert_allow(&out, "R03");
}

#[test]
fn codex_block_wrapped_author_bypass_and_config_write_use_codex_envelope() {
    let cfg_out = guard_codex(r#"{"tool_input":{"command":"bash -c \"git config user.name x\""}}"#);
    assert_codex_deny(&cfg_out, None, "codex config write");
    assert!(
        cfg_out.stdout.starts_with(
            r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"loom identity guard: blocked git config write"#
        ),
        "unexpected codex config write stdout: {}",
        cfg_out.stdout
    );

    let sh_out = guard_codex(r#"{"tool_input":{"command":"sh -c \"git commit --author=x\""}}"#);
    assert_codex_deny(&sh_out, None, "codex sh -c author");
}

#[test]
fn allow_a13_unbalanced_quoting_with_no_recognized_token_allows() {
    let out = guard(r#"{"tool_input":{"command":"git commit -m \"wip"}}"#);
    assert_allow(&out, "A13");
}

#[test]
fn allow_a14_plain_git_push_no_override_token() {
    let out = guard(r#"{"tool_input":{"command":"git push"}}"#);
    assert_allow(&out, "A14");
}

#[test]
fn allow_a15_missing_tool_input_command_allows() {
    let out = guard("{}");
    assert_allow(&out, "A15");
}

// ---------------------------------------------------------------------------
// Codex wire — same policy decisions, Codex envelope (spec 08)
// ---------------------------------------------------------------------------

#[test]
fn codex_allow_exit_0_empty_stdout_stderr() {
    let payload = r#"{"tool_input":{"command":"git commit -m ok"}}"#;
    let out = guard_codex(payload);
    assert_allow(&out, "codex ALLOW");

    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    let direct = run_direct_with_envs(
        &[("PLUGIN_ROOT", Some(root_s.as_ref()))],
        payload.as_bytes(),
    );
    assert_parity("codex allow direct", &out, &direct);
}

#[test]
fn codex_block_exit_0_empty_stderr_exact_hook_specific_output_json() {
    let payload = r#"{"tool_input":{"command":"git commit --author=evil -m z"}}"#;
    let expected = r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"loom identity guard: blocked --author override (ADR 0003 requires the uniform commit identity)."}}"#;
    let out = guard_codex(payload);
    assert_codex_deny(
        &out,
        Some(
            "loom identity guard: blocked --author override (ADR 0003 requires the uniform commit identity).",
        ),
        "codex BLOCK exact",
    );
    assert_eq!(out.stdout, format!("{expected}\n"));

    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    let direct = run_direct_with_envs(
        &[("PLUGIN_ROOT", Some(root_s.as_ref()))],
        payload.as_bytes(),
    );
    assert_parity("codex block direct", &out, &direct);
}

// ---------------------------------------------------------------------------
// Malformed input (spec 08 fixed reason) — fails closed through the client wire
// ---------------------------------------------------------------------------

#[test]
fn malformed_invalid_json_fails_closed_claude() {
    let out = guard("not json");
    assert_claude_block(&out, Some(INVALID_INPUT_REASON), "malformed json claude");

    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    let direct = run_direct_with_envs(
        &[("CLAUDE_PLUGIN_ROOT", Some(root_s.as_ref()))],
        b"not json",
    );
    assert_parity("malformed claude direct", &out, &direct);
}

#[test]
fn malformed_invalid_json_fails_closed_codex() {
    let expected = format!(
        r#"{{"hookSpecificOutput":{{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"{INVALID_INPUT_REASON}"}}}}"#
    );
    let out = guard_codex("not json");
    assert_codex_deny(&out, Some(INVALID_INPUT_REASON), "malformed json codex");
    assert_eq!(out.stdout, format!("{expected}\n"));

    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    let direct = run_direct_with_envs(&[("PLUGIN_ROOT", Some(root_s.as_ref()))], b"not json");
    assert_parity("malformed codex direct", &out, &direct);
}

#[test]
fn malformed_tool_input_command_wrong_type_number_fails_closed() {
    let out = guard(r#"{"tool_input":{"command":42}}"#);
    assert_claude_block(&out, Some(INVALID_INPUT_REASON), "command number");
}

#[test]
fn malformed_tool_input_command_wrong_type_array_fails_closed() {
    let out = guard(r#"{"tool_input":{"command":["git","commit"]}}"#);
    assert_claude_block(&out, Some(INVALID_INPUT_REASON), "command array");
}

#[test]
fn malformed_tool_input_not_an_object_fails_closed() {
    let out = guard(r#"{"tool_input":"nope"}"#);
    assert_claude_block(&out, Some(INVALID_INPUT_REASON), "tool_input string");
}

// ---------------------------------------------------------------------------
// Root/client selection (spec 10) — empty/ambiguous/mismatched roots
// ---------------------------------------------------------------------------

#[test]
fn root_neither_plugin_root_nor_claude_plugin_root_fails_closed() {
    let payload = br#"{"tool_input":{"command":"git commit -m ok"}}"#;
    let out = run_guard_with_envs(&[], payload);
    assert_claude_block(&out, Some(INVALID_INPUT_REASON), "no root");

    let direct = run_direct_with_envs(&[], payload);
    assert_parity("no root direct", &out, &direct);
}

#[test]
fn root_both_plugin_root_and_claude_plugin_root_same_root_selects_codex() {
    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    let envs = [
        ("PLUGIN_ROOT", Some(root_s.as_ref())),
        ("CLAUDE_PLUGIN_ROOT", Some(root_s.as_ref())),
    ];

    let allow_out = run_guard_with_envs(&envs, br#"{"tool_input":{"command":"git commit -m ok"}}"#);
    assert_allow(&allow_out, "dual same root allow");

    let block_payload = br#"{"tool_input":{"command":"git commit --author=\"x <x@y>\" -m z"}}"#;
    let block_out = run_guard_with_envs(&envs, block_payload);
    assert_codex_deny(&block_out, None, "dual same root block");

    let direct = run_direct_with_envs(&envs, block_payload);
    assert_parity("dual same root block direct", &block_out, &direct);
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
    let envs = [
        ("PLUGIN_ROOT", Some(real_s.as_ref())),
        ("CLAUDE_PLUGIN_ROOT", Some(second_s.as_ref())),
    ];
    let payload = br#"{"tool_input":{"command":"git commit -m ok"}}"#;
    let out = run_guard_with_envs(&envs, payload);
    assert_claude_block(&out, Some(INVALID_INPUT_REASON), "distinct ambiguous roots");

    let direct = run_direct_with_envs(&envs, payload);
    assert_parity("distinct ambiguous roots direct", &out, &direct);
}

#[test]
fn root_claude_plugin_root_non_plugin_directory_fails_closed() {
    let not_root = TempDir::new("not-plugin-root");
    let not_root_s = not_root.path().to_string_lossy();
    let out = run_guard_with_envs(
        &[("CLAUDE_PLUGIN_ROOT", Some(not_root_s.as_ref()))],
        br#"{"tool_input":{"command":"git commit -m ok"}}"#,
    );
    assert_claude_block(&out, Some(INVALID_INPUT_REASON), "non-plugin directory");
}

#[test]
fn root_relative_claude_plugin_root_fails_closed() {
    let out = run_guard_with_envs(
        &[("CLAUDE_PLUGIN_ROOT", Some("relative/path"))],
        br#"{"tool_input":{"command":"git commit -m ok"}}"#,
    );
    assert_claude_block(&out, None, "relative CLAUDE_PLUGIN_ROOT");
}

#[test]
fn jq_absent_native_rust_guard_validates_root_and_json_without_jq_on_path() {
    let stub = TempDir::new("no-jq-path");
    for tool in [
        "cat", "sed", "tr", "wc", "grep", "dirname", "mv", "mkdir", "cd", "pwd",
    ] {
        for dir in ["/usr/bin", "/bin"] {
            let src = Path::new(dir).join(tool);
            if src.exists() {
                symlink(&src, stub.path().join(tool))
                    .unwrap_or_else(|e| panic!("symlink {} failed: {e}", src.display()));
                break;
            }
        }
    }
    let stub_s = stub.path().to_string_lossy();
    let jq_check = common::run_bash_c(
        "command -v jq",
        &[],
        None,
        &[("PATH", Some(stub_s.as_ref()))],
        None,
    );
    assert_ne!(jq_check.status, 0, "jq unexpectedly present in stub PATH");

    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    let envs = [
        ("PATH", Some(stub_s.as_ref())),
        ("CLAUDE_PLUGIN_ROOT", Some(root_s.as_ref())),
    ];

    let allow_payload = br#"{"tool_input":{"command":"git commit -m ok"}}"#;
    let allow_out = run_guard_with_envs(&envs, allow_payload);
    assert_allow(&allow_out, "jq absent allow");

    let block_payload = br#"{"tool_input":{"command":"git commit --author='x <x@y>' -m ok"}}"#;
    let block_out = run_guard_with_envs(&envs, block_payload);
    assert_claude_block(&block_out, None, "jq absent block");

    let direct_block = run_direct_with_envs(&envs, block_payload);
    assert_parity("jq absent direct", &block_out, &direct_block);
}

// ---------------------------------------------------------------------------
// RED-GREEN sentinel — proves the malformed-command-type guard is exercised
// ---------------------------------------------------------------------------

#[test]
fn red_green_well_typed_command_allows_while_wrong_typed_rejected() {
    assert_allow(
        &guard(r#"{"tool_input":{"command":"git push"}}"#),
        "RED-GREEN allow",
    );
    assert_claude_block(
        &guard(r#"{"tool_input":{"command":7}}"#),
        None,
        "RED-GREEN reject",
    );
}

// ---------------------------------------------------------------------------
// hook-wire-v1 fixture conformance (spec 08) — pre-tool-use half
// ---------------------------------------------------------------------------

#[test]
fn fixture_claude_pre_tool_use_allow() {
    assert_fixture("claude", "allow");
}

#[test]
fn fixture_claude_pre_tool_use_block() {
    assert_fixture("claude", "block");
}

#[test]
fn fixture_claude_pre_tool_use_malformed() {
    assert_fixture("claude", "malformed");
}

#[test]
fn fixture_codex_pre_tool_use_allow() {
    assert_fixture("codex", "allow");
}

#[test]
fn fixture_codex_pre_tool_use_block() {
    assert_fixture("codex", "block");
}

#[test]
fn fixture_codex_pre_tool_use_malformed() {
    assert_fixture("codex", "malformed");
}

// --- Herdr root retired (ADR 0031 §7): a lone HERDR_PLUGIN_ROOT is never a root ---

#[test]
fn herdr_root_retired_lone_herdr_plugin_root_fails_closed() {
    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    let out = run_guard_with_envs(
        &[("HERDR_PLUGIN_ROOT", Some(root_s.as_ref()))],
        br#"{"tool_input":{"command":"git commit -m ok"}}"#,
    );
    assert_claude_block(&out, Some(INVALID_INPUT_REASON), "herdr root retired");
}

#[test]
fn cwd_non_loom_git_repo_unset_loom_role_passes_through() {
    let repo = TempDir::new("non-loom-git-repo");
    common::init_git_repo(repo.path());
    let repo_s = repo.path().to_string_lossy().into_owned();
    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    let envs = [("CLAUDE_PLUGIN_ROOT", Some(root_s.as_ref()))];

    let json1 = json!({
        "cwd": repo_s,
        "tool_input": { "command": "git log --author=alice" }
    })
    .to_string();
    let out1 = run_guard_with_envs(&envs, json1.as_bytes());
    assert_allow(&out1, "non-Loom repo log --author");

    let json2 = json!({
        "cwd": repo_s,
        "tool_input": { "command": "git commit --author=evil -m z" }
    })
    .to_string();
    let out2 = run_guard_with_envs(&envs, json2.as_bytes());
    assert_allow(&out2, "non-Loom repo commit --author");

    let direct2 = run_direct_with_envs(&envs, json2.as_bytes());
    assert_parity("non-Loom repo direct", &out2, &direct2);
}

#[test]
fn cwd_non_loom_git_repo_active_loom_role_blocks_identity_override() {
    let repo = TempDir::new("non-loom-git-repo-role");
    common::init_git_repo(repo.path());
    let repo_s = repo.path().to_string_lossy().into_owned();
    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    let envs = [
        ("LOOM_ROLE", Some("developer")),
        ("CLAUDE_PLUGIN_ROOT", Some(root_s.as_ref())),
    ];
    let payload = json!({
        "cwd": repo_s,
        "tool_input": { "command": "git commit --author=evil -m z" }
    })
    .to_string();

    let out = run_guard_with_envs(&envs, payload.as_bytes());
    assert_claude_block(&out, None, "non-Loom repo with LOOM_ROLE=developer");

    let direct = run_direct_with_envs(&envs, payload.as_bytes());
    assert_parity("non-Loom repo active role direct", &out, &direct);
}

#[test]
fn cwd_loom_managed_git_repo_unset_loom_role_blocks_identity_override() {
    let repo = TempDir::new("loom-managed-git-repo");
    common::init_git_repo(repo.path());
    fs::create_dir_all(repo.path().join(".docs/status")).expect("mkdir .docs/status");
    let repo_s = repo.path().to_string_lossy().into_owned();
    let root = real_plugin_root();
    let root_s = root.to_string_lossy();
    let envs = [("CLAUDE_PLUGIN_ROOT", Some(root_s.as_ref()))];
    let payload = json!({
        "cwd": repo_s,
        "tool_input": { "command": "git commit --author=evil -m z" }
    })
    .to_string();

    let out = run_guard_with_envs(&envs, payload.as_bytes());
    assert_claude_block(&out, None, "Loom-managed repo unset LOOM_ROLE");

    let direct = run_direct_with_envs(&envs, payload.as_bytes());
    assert_parity("Loom-managed repo direct", &out, &direct);
}
