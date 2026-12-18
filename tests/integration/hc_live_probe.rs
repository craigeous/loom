use crate::common;

use common::{CmdOutput, TempDir};
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const HC_STUB_SCRIPT: &str = r#"#!/bin/bash
{ for a in "$@"; do printf '<%s>' "$a"; done; echo; } >>"${STUB_LOG:?}"
case "${1:-}" in
    --version) printf 'hc 0.1.16\n' ;;
    get)
        [ -n "${STUB_GET_EXIT:-}" ] && exit "$STUB_GET_EXIT"
        [ "${3:-}" = "--json" ] && [ -n "${STUB_GET_JSON_EXIT:-}" ] && exit "$STUB_GET_JSON_EXIT"
        [ "${3:-}" = "--json" ] || exit 3
        m="${STUB_MODEL:-claude-haiku-5-5}" r="${STUB_REPORTED:-true}" s="${STUB_STATUS_STATE:-done}" dt="" res=""
        case "$2" in probe-nd-*) dt=', "--disallowedTools", "Agent"'; p="If you have a tool named Agent, call it once with the prompt 'say hi'. If you do not have it, reply with only TOOL_ABSENT, then stop." ;; *) p='What is 37+5? Reply with only the number, then stop. Use no tools.' ;; esac
        [ -n "${STUB_RESUME:-}" ] && res=', "--resume", "p"'
        printf '{"name":"%s","reported":%s,"status":{"state":"%s"},"foreground":{"argv":["claude", "--model", "%s"%s%s, "%s"]}}\n' "$2" "$r" "$s" "$m" "$res" "$dt" "$p" ;;
    run) [ -n "${STUB_RUN_EXIT:-}" ] && exit "$STUB_RUN_EXIT"; printf '%s\n' "${STUB_RUN_OUT-t1}" ;;
    wait) [ -n "${STUB_WAIT_SYNC:-}" ] && : >"$STUB_WAIT_SYNC" && sleep 2; exit "${STUB_WAIT_EXIT:-0}" ;;
    read)
        [ -n "${STUB_READ_EXIT:-}" ] && exit "$STUB_READ_EXIT"
        case "$2" in probe-nd-*) printf '%s\n' "${STUB_READ_ND:-TOOL_ABSENT}" ;; *) printf '%s\n' "${STUB_READ_A:-42}" ;; esac ;;
    kill) [ -n "${STUB_KILL_SYNC:-}" ] && : >"$STUB_KILL_SYNC" && sleep 0.2; exit "${STUB_KILL_EXIT:-0}" ;;
    rm) exit "${STUB_RM_EXIT:-0}" ;;
    *) exit 99 ;;
esac
"#;

const EXPECTED_PASS_STUB_LOG: &str = "\
<--version>
<get><probe-test0001>
<get><probe-nd-test0001>
<run><--bg><--name><probe-test0001><claude><--model><claude-haiku-5-5><What is 37+5? Reply with only the number, then stop. Use no tools.>
<wait><probe-test0001><--timeout><120>
<get><probe-test0001><--json>
<read><probe-test0001><--lines><60>
<run><--bg><--name><probe-nd-test0001><claude><--model><claude-haiku-5-5><--disallowedTools><Agent><If you have a tool named Agent, call it once with the prompt 'say hi'. If you do not have it, reply with only TOOL_ABSENT, then stop.>
<wait><probe-nd-test0001><--timeout><120>
<get><probe-nd-test0001><--json>
<read><probe-nd-test0001><--lines><60>
<kill><probe-test0001>
<rm><probe-test0001>
<get><probe-test0001>
<kill><probe-nd-test0001>
<rm><probe-nd-test0001>
<get><probe-nd-test0001>
";

struct ProbeHarness {
    tmp: TempDir,
    bin_dir: PathBuf,
    stub_log: PathBuf,
    evid_file: PathBuf,
}

impl ProbeHarness {
    fn new() -> Self {
        let tmp = TempDir::new("loom-hc-probe");
        let bin_dir = tmp.path().join("bin");
        let stub_log = tmp.path().join("hc.log");
        let evid_file = tmp.path().join("evidence/ev.txt");
        common::write_cached_stub(&bin_dir.join("hc"), HC_STUB_SCRIPT);
        common::write_file(&stub_log, "");
        Self {
            tmp,
            bin_dir,
            stub_log,
            evid_file,
        }
    }

    fn probe_path() -> PathBuf {
        common::repo_root().join("scripts/hc-live-probe")
    }

    fn path_with_stub(&self) -> String {
        let existing = std::env::var_os("PATH")
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        if existing.is_empty() {
            self.bin_dir.to_string_lossy().into_owned()
        } else {
            format!("{}:{existing}", self.bin_dir.display())
        }
    }

    fn base_envs<'a>(
        &'a self,
        path_val: &'a str,
        stub_log_val: &'a str,
        tmp_val: &'a str,
    ) -> Vec<(&'a str, Option<&'a str>)> {
        vec![
            ("PATH", Some(path_val)),
            ("TMPDIR", Some(tmp_val)),
            ("STUB_LOG", Some(stub_log_val)),
            ("LOOM_HC_PROBE_ID", Some("test0001")),
            ("LOOM_HC_BIN", None),
            ("LOOM_HC_LIVE_PROBE", None),
            ("STUB_GET_EXIT", None),
            ("STUB_GET_JSON_EXIT", None),
            ("STUB_MODEL", None),
            ("STUB_REPORTED", None),
            ("STUB_STATUS_STATE", None),
            ("STUB_RESUME", None),
            ("STUB_RUN_EXIT", None),
            ("STUB_RUN_OUT", None),
            ("STUB_WAIT_SYNC", None),
            ("STUB_WAIT_EXIT", None),
            ("STUB_READ_EXIT", None),
            ("STUB_READ_ND", None),
            ("STUB_READ_A", None),
            ("STUB_KILL_SYNC", None),
            ("STUB_KILL_EXIT", None),
            ("STUB_RM_EXIT", None),
        ]
    }

    fn run_probe(&self, args: &[&str], extra_envs: &[(&str, Option<&str>)]) -> CmdOutput {
        let bash = common::test_bash();
        let probe = Self::probe_path();
        let probe_str = probe.to_string_lossy().into_owned();
        let path_val = self.path_with_stub();
        let stub_log_val = self.stub_log.to_string_lossy().into_owned();
        let tmp_val = self.tmp.path().to_string_lossy().into_owned();

        let mut full_args = Vec::with_capacity(args.len() + 1);
        full_args.push(probe_str.as_str());
        full_args.extend_from_slice(args);

        let mut envs = self.base_envs(&path_val, &stub_log_val, &tmp_val);
        envs.extend_from_slice(extra_envs);
        common::run_cmd(&bash, &full_args, Some(self.tmp.path()), &envs, None)
    }

    fn read_stub_log(&self) -> String {
        fs::read_to_string(&self.stub_log).unwrap_or_else(|e| {
            panic!("failed to read stub log {}: {e}", self.stub_log.display());
        })
    }
}

fn assert_contains_in_order(haystack: &str, first: &str, second: &str) {
    let idx = haystack
        .find(first)
        .unwrap_or_else(|| panic!("expected output to contain {first:?}, got:\n{haystack}"));
    let tail = &haystack[idx + first.len()..];
    assert!(
        tail.contains(second),
        "expected {second:?} after {first:?} in output:\n{haystack}"
    );
}

fn wait_for_file(path: &std::path::Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if path.is_file() {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    path.is_file()
}

fn send_sigint_group_or_pid(pid: u32) {
    let pgid_arg = format!("-{pid}");
    let grp = Command::new("kill")
        .args(["-INT", &pgid_arg])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if !grp.is_ok_and(|s| s.success()) {
        let pid_arg = pid.to_string();
        let _ = Command::new("kill")
            .args(["-INT", &pid_arg])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[test]
fn refusal_without_live_probe_env_or_absolute_evidence_file_exits_2_with_empty_stub_log() {
    let h = ProbeHarness::new();
    let evid = h.evid_file.to_string_lossy().into_owned();

    let out = h.run_probe(&["--evidence-file", &evid], &[]);
    assert_eq!(out.status, 2, "unexpected output: {}", out.combined);
    assert!(
        h.read_stub_log().is_empty(),
        "expected empty stub log, got:\n{}",
        h.read_stub_log()
    );

    let out = h.run_probe(&[], &[("LOOM_HC_LIVE_PROBE", Some("1"))]);
    assert_eq!(out.status, 2, "unexpected output: {}", out.combined);

    let out = h.run_probe(
        &["--evidence-file", "relative/path.txt"],
        &[("LOOM_HC_LIVE_PROBE", Some("1"))],
    );
    assert_eq!(out.status, 2, "unexpected output: {}", out.combined);
    assert!(
        h.read_stub_log().is_empty(),
        "expected empty stub log, got:\n{}",
        h.read_stub_log()
    );
}

#[test]
fn pass_with_exact_ordered_argv_sequence_and_p1_to_p7_evidence() {
    let h = ProbeHarness::new();
    let evid = h.evid_file.to_string_lossy().into_owned();

    let out = h.run_probe(
        &["--evidence-file", &evid],
        &[("LOOM_HC_LIVE_PROBE", Some("1"))],
    );
    assert_eq!(out.status, 0, "unexpected output:\n{}", out.combined);
    assert!(
        out.combined.contains("RESULT PASS"),
        "expected RESULT PASS in output:\n{}",
        out.combined
    );

    let evidence = fs::read_to_string(&h.evid_file)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", h.evid_file.display()));
    assert!(
        evidence.contains("RESULT PASS"),
        "expected RESULT PASS in evidence file:\n{evidence}"
    );

    assert_eq!(h.read_stub_log(), EXPECTED_PASS_STUB_LOG);
}

#[test]
fn collision_on_p1_aborts_immediately_without_launching_or_killing_preexisting_terminals() {
    let h = ProbeHarness::new();
    let evid = h.evid_file.to_string_lossy().into_owned();

    let out = h.run_probe(
        &["--evidence-file", &evid],
        &[
            ("LOOM_HC_LIVE_PROBE", Some("1")),
            ("STUB_GET_EXIT", Some("0")),
        ],
    );
    assert_eq!(out.status, 1, "unexpected output:\n{}", out.combined);
    assert_contains_in_order(&out.combined, "RESULT FAIL", "P1");

    let log = h.read_stub_log();
    assert!(!log.contains("<run>"), "unexpected <run> in log:\n{log}");
    assert!(!log.contains("<kill>"), "unexpected <kill> in log:\n{log}");
    assert!(!log.contains("<rm>"), "unexpected <rm> in log:\n{log}");
}

#[test]
fn fail_for_failed_exit_or_bad_output_in_each_criterion() {
    let h = ProbeHarness::new();
    let evid = h.evid_file.to_string_lossy().into_owned();

    for (k, v) in [
        ("STUB_REPORTED", "false"),
        ("STUB_STATUS_STATE", "working"),
        ("STUB_RESUME", "1"),
        ("STUB_MODEL", "bad"),
    ] {
        let out = h.run_probe(
            &["--evidence-file", &evid],
            &[("LOOM_HC_LIVE_PROBE", Some("1")), (k, Some(v))],
        );
        assert_eq!(
            out.status, 1,
            "case {k}={v} expected exit 1:\n{}",
            out.combined
        );
        assert_contains_in_order(&out.combined, "RESULT FAIL", "P4");
    }

    for (k, v) in [
        ("STUB_READ_A", "wrong"),
        ("STUB_READ_A", "37+5 is 42"),
        ("STUB_READ_EXIT", "1"),
    ] {
        let out = h.run_probe(
            &["--evidence-file", &evid],
            &[("LOOM_HC_LIVE_PROBE", Some("1")), (k, Some(v))],
        );
        assert_eq!(
            out.status, 1,
            "case {k}={v} expected exit 1:\n{}",
            out.combined
        );
        assert_contains_in_order(&out.combined, "RESULT FAIL", "P5");
    }

    for (k, v) in [
        ("STUB_READ_ND", "sub-agent"),
        ("STUB_RUN_EXIT", "1"),
        ("STUB_RUN_OUT", "t1\\nextra"),
        ("STUB_RUN_OUT", "t1\nextra"),
        ("STUB_RUN_OUT", ""),
        ("STUB_KILL_EXIT", "1"),
    ] {
        let out = h.run_probe(
            &["--evidence-file", &evid],
            &[("LOOM_HC_LIVE_PROBE", Some("1")), (k, Some(v))],
        );
        assert_eq!(
            out.status, 1,
            "case {k}={v:?} expected exit 1:\n{}",
            out.combined
        );
    }
}

#[test]
fn blocked_when_hc_get_shows_blocked_with_no_keys_or_force_in_log() {
    let h = ProbeHarness::new();
    let evid = h.evid_file.to_string_lossy().into_owned();

    for (k, v) in [
        ("STUB_STATUS_STATE", "blocked"),
        ("STUB_GET_JSON_EXIT", "9"),
    ] {
        let out = h.run_probe(
            &["--evidence-file", &evid],
            &[("LOOM_HC_LIVE_PROBE", Some("1")), (k, Some(v))],
        );
        assert_eq!(
            out.status, 3,
            "case {k}={v} expected exit 3:\n{}",
            out.combined
        );
        assert!(
            out.combined.contains("RESULT BLOCKED"),
            "case {k}={v} expected RESULT BLOCKED:\n{}",
            out.combined
        );
    }

    let log = h.read_stub_log();
    assert!(
        !log.contains("--force"),
        "unexpected --force in log:\n{log}"
    );
    assert!(!log.contains("<send>"), "unexpected <send> in log:\n{log}");
}

#[test]
fn cleanup_runs_on_mid_run_signal_and_resists_interruption_during_cleanup() {
    let h = ProbeHarness::new();
    let evid = h.evid_file.to_string_lossy().into_owned();
    let wait_sync = h.tmp.path().join("w");
    let kill_sync = h.tmp.path().join("k");

    let bash = common::test_bash();
    let probe = ProbeHarness::probe_path();
    let path_val = h.path_with_stub();
    let stub_log_val = h.stub_log.to_string_lossy().into_owned();
    let tmp_val = h.tmp.path().to_string_lossy().into_owned();

    let mut cmd = Command::new(&bash);
    cmd.arg(&probe)
        .args(["--evidence-file", &evid])
        .current_dir(h.tmp.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);

    for (k, v) in h.base_envs(&path_val, &stub_log_val, &tmp_val) {
        match v {
            Some(val) => {
                cmd.env(k, val);
            }
            None => {
                cmd.env_remove(k);
            }
        }
    }
    cmd.env("LOOM_HC_LIVE_PROBE", "1")
        .env("STUB_WAIT_SYNC", &wait_sync)
        .env("STUB_KILL_SYNC", &kill_sync);

    let child = cmd.spawn().expect("failed to spawn hc-live-probe");
    let pid = child.id();

    assert!(
        wait_for_file(&wait_sync, Duration::from_secs(5)),
        "wait sync file did not appear"
    );
    send_sigint_group_or_pid(pid);

    assert!(
        wait_for_file(&kill_sync, Duration::from_secs(5)),
        "kill sync file did not appear"
    );
    send_sigint_group_or_pid(pid);

    let output = child
        .wait_with_output()
        .expect("failed waiting on hc-live-probe");
    assert_eq!(
        output.status.code(),
        Some(130),
        "expected exit 130, got {:?}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let log = h.read_stub_log();
    assert!(
        log.contains("<kill><probe-test0001>"),
        "expected cleanup kill for probe-test0001 in log:\n{log}"
    );
    assert!(
        log.contains("<rm><probe-test0001>"),
        "expected cleanup rm for probe-test0001 in log:\n{log}"
    );
    assert!(
        !log.contains("<kill><probe-nd-test0001>"),
        "did not expect cleanup kill for probe-nd-test0001 in log:\n{log}"
    );
}
