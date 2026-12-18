use crate::common;

use common::TempDir;
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

fn copy_contract_root(dst: &Path) {
    let repo = common::repo_root();
    fs::create_dir_all(dst.join(".github/workflows")).unwrap();
    fs::create_dir_all(dst.join("scripts")).unwrap();
    fs::create_dir_all(dst.join("plugins/loom/bin")).unwrap();
    fs::create_dir_all(dst.join("plugins/loom/hooks")).unwrap();

    for rel in [
        "scripts/check",
        "scripts/check-toolchain.json",
        ".github/workflows/check.yml",
        "plugins/loom/bin/loom-coord",
        "plugins/loom/hooks/git-identity-guard.sh",
        "plugins/loom/hooks/precompact-write-ahead-backstop.sh",
    ] {
        let src = repo.join(rel);
        let out = dst.join(rel);
        if let Some(p) = out.parent() {
            fs::create_dir_all(p).unwrap();
        }
        fs::copy(&src, &out)
            .unwrap_or_else(|e| panic!("copy {} -> {}: {e}", src.display(), out.display()));
        let perms = fs::metadata(&src).unwrap().permissions();
        fs::set_permissions(&out, perms).unwrap();
    }

    let toolchain_raw = fs::read_to_string(repo.join("scripts/check-toolchain.json")).unwrap();
    let toolchain: Value = serde_json::from_str(&toolchain_raw).unwrap();
    let vendored = toolchain["vendored"]
        .as_array()
        .expect("vendored must be an array");
    for item in vendored {
        let rel = item["path"].as_str().unwrap();
        let src = repo.join(rel);
        let out = dst.join(rel);
        if let Some(p) = out.parent() {
            fs::create_dir_all(p).unwrap();
        }
        fs::copy(&src, &out).unwrap_or_else(|e| panic!("copy vendored {}: {e}", src.display()));
    }
}

fn make_contract_root() -> TempDir {
    let dir = TempDir::new("loom-check-contract");
    copy_contract_root(dir.path());
    dir
}

fn contract_check(root: &Path) -> common::CmdOutput {
    let script = root.join("scripts/check");
    common::run_cmd(
        Path::new("/bin/bash"),
        &[script.to_str().unwrap()],
        None,
        &[("LOOM_CHECK_CONTRACT_ONLY", Some("1"))],
        None,
    )
}

fn assert_required_bash_shebang_rejected(rel: &str) {
    let dir = make_contract_root();
    let target = dir.path().join(rel);
    let content = fs::read_to_string(&target).unwrap();
    let rest = content
        .split_once('\n')
        .map(|(_, after)| after)
        .unwrap_or("");
    fs::write(&target, format!("#!/bin/sh\n{rest}")).unwrap();
    let out = contract_check(dir.path());
    assert_eq!(out.status, 1, "expected status 1:\n{}", out.combined);
    let expected =
        format!("required Bash shebang drift: {rel} must start exactly with #!/usr/bin/env bash");
    assert!(
        out.combined.contains(&expected),
        "missing '{expected}' in:\n{}",
        out.combined
    );
}

fn rewrite_workflow(root: &Path, old: &str, next: &str) {
    let wf = root.join(".github/workflows/check.yml");
    let text = fs::read_to_string(&wf).unwrap();
    assert!(
        text.contains(old),
        "workflow snippet not found for replacement: {old:?}"
    );
    fs::write(&wf, text.replacen(old, next, 1)).unwrap();
}

fn mutate_contract<F>(root: &Path, mutator: F)
where
    F: FnOnce(&mut Value),
{
    let p = root.join("scripts/check-toolchain.json");
    let mut val: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    mutator(&mut val);
    fs::write(&p, serde_json::to_string_pretty(&val).unwrap()).unwrap();
}

fn host_platform() -> &'static str {
    let os = common::run_cmd(Path::new("uname"), &["-s"], None, &[], None);
    let arch = common::run_cmd(Path::new("uname"), &["-m"], None, &[], None);
    match (os.trimmed_stdout(), arch.trimmed_stdout()) {
        ("Darwin", "arm64") => "darwin-arm64",
        ("Darwin", "x86_64") => "darwin-x86_64",
        ("Linux", "x86_64") => "linux-x86_64",
        (o, a) => panic!("unsupported test host {o}:{a}"),
    }
}

fn prepare_cached_downloads(root: &Path) -> &'static str {
    let platform = host_platform();
    let repo_downloads = common::repo_root().join(".check-cache/downloads");
    let dst_downloads = root.join(".check-cache/downloads");
    fs::create_dir_all(&dst_downloads).unwrap();
    fs::set_permissions(root.join(".check-cache"), PermissionsExt::from_mode(0o700)).unwrap();
    fs::set_permissions(&dst_downloads, PermissionsExt::from_mode(0o700)).unwrap();

    for tool in ["shfmt", "shellcheck"] {
        let name = format!("{tool}-{platform}");
        let src = repo_downloads.join(&name);
        let dst = dst_downloads.join(&name);
        assert!(
            src.is_file(),
            "missing pinned download in repo cache: {} (run LOOM_CHECK_PROVISION_ONLY=1 /bin/bash scripts/check once)",
            src.display()
        );
        fs::copy(&src, &dst).unwrap();
        fs::set_permissions(&dst, PermissionsExt::from_mode(0o600)).unwrap();
    }
    platform
}

fn provision_check(root: &Path) -> common::CmdOutput {
    let script = root.join("scripts/check");
    common::run_cmd(
        Path::new("/bin/bash"),
        &[script.to_str().unwrap()],
        None,
        &[("LOOM_CHECK_PROVISION_ONLY", Some("1"))],
        None,
    )
}

fn which(prog: &str) -> String {
    let out = common::run_cmd(
        Path::new("/bin/sh"),
        &["-c", &format!("command -v {prog}")],
        None,
        &[],
        None,
    );
    assert_eq!(out.status, 0, "cannot locate {prog}");
    out.trimmed_stdout().to_string()
}

fn ambient_path() -> String {
    std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string())
}

fn make_runtime_floor_shim(root: &Path, tool: &str, advertised_version: &str, delegate: &str) {
    let bin_dir = root.join("runtime-floor-bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let content = match tool {
        "git" => format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then printf 'git version %s\\n' '{advertised_version}'; exit 0; fi\nexec '{delegate}' \"$@\"\n"
        ),
        "jq" => format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then printf 'jq-%s\\n' '{advertised_version}'; exit 0; fi\nexec '{delegate}' \"$@\"\n"
        ),
        _ => panic!("unknown tool {tool}"),
    };
    common::write_executable(&bin_dir.join(tool), &content);
}

fn make_unsupported_host_shims(root: &Path, rejected_os: &str, rejected_arch: &str) -> PathBuf {
    let shim_root = root.join("unsupported-host-bin");
    let uname_count = root.join("uname-s-count");
    let provision_marker = root.join("provisioning-reached");
    let real_uname = which("uname");
    let real_jq = which("jq");

    let uname_script = format!(
        "#!/bin/sh\n\
         case \"$1\" in\n\
         -s)\n\
           count_file='{}'\n\
           count=0\n\
           [ ! -f \"$count_file\" ] || count=$(cat \"$count_file\")\n\
           count=$((count + 1))\n\
           printf '%s\\n' \"$count\" >\"$count_file\"\n\
           if [ \"$count\" -le 2 ]; then exec '{}' -s; fi\n\
           printf '%s\\n' '{rejected_os}'\n\
           ;;\n\
         -m) printf '%s\\n' '{rejected_arch}' ;;\n\
         *) exec '{}' \"$@\" ;;\n\
         esac\n",
        uname_count.display(),
        real_uname,
        real_uname,
    );
    let jq_script = format!(
        "#!/bin/sh\ncase \"$*\" in *\".downloads[]\"*) : >'{}' ;; esac\nexec '{}' \"$@\"\n",
        provision_marker.display(),
        real_jq
    );
    let curl_script = format!("#!/bin/sh\n: >'{}'\nexit 88\n", provision_marker.display());

    common::write_executable(&shim_root.join("uname"), &uname_script);
    common::write_executable(&shim_root.join("jq"), &jq_script);
    common::write_executable(&shim_root.join("curl"), &curl_script);
    provision_marker
}

fn assert_unsupported_host_rejected_before_provisioning(
    root: &Path,
    provision_marker: &Path,
    expected_diagnostic: &str,
) {
    let path_val = format!(
        "{}:{}",
        root.join("unsupported-host-bin").display(),
        ambient_path()
    );
    let script = root.join("scripts/check");
    let out = common::run_cmd(
        Path::new("/bin/bash"),
        &[script.to_str().unwrap()],
        None,
        &[("PATH", Some(&path_val))],
        None,
    );
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    let matches = out
        .combined
        .lines()
        .filter(|l| *l == expected_diagnostic)
        .count();
    assert_eq!(
        matches, 1,
        "expected exact single diagnostic {expected_diagnostic:?} in:\n{}",
        out.combined
    );
    assert!(!provision_marker.exists(), "provisioning should not run");
    assert!(
        !out.combined.contains("Downloading pinned"),
        "unexpected download output:\n{}",
        out.combined
    );
}

fn run_signal_case(signal_name: &str, expected_status: i32) {
    let dir = make_contract_root();
    let root = dir.path();
    let pause = root.join("pause");
    let success = root.join("success");
    let log_path = root.join("check.log");
    let log_file = File::create(&log_path).unwrap();
    let err_file = log_file.try_clone().unwrap();

    unsafe extern "C" {
        fn signal(sig: i32, handler: usize) -> usize;
    }

    let mut cmd = Command::new("/bin/bash");
    cmd.arg(root.join("scripts/check"))
        .env("LOOM_CHECK_TEST_PAUSE", &pause)
        .env("LOOM_CHECK_TEST_SUCCESS_MARKER", &success)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(err_file));
    unsafe {
        cmd.pre_exec(|| {
            // Restore SIG_DFL for HUP/INT/TERM if parent runner (e.g. background PTY) left SIG_IGN.
            signal(1, 0);
            signal(2, 0);
            signal(15, 0);
            Ok(())
        });
    }
    let mut child = cmd.spawn().expect("spawn scripts/check");

    let ready = root.join("pause.ready");
    let mut ready_seen = false;
    for _ in 0..200 {
        if ready.exists() {
            ready_seen = true;
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    if !ready_seen {
        let _ = child.kill();
        let _ = child.wait();
        panic!(
            "timed out waiting for {}. Log:\n{}",
            ready.display(),
            fs::read_to_string(&log_path).unwrap_or_default()
        );
    }

    let pid_str = child.id().to_string();
    let kill_out = common::run_cmd(
        Path::new("/bin/kill"),
        &["-s", signal_name, &pid_str],
        None,
        &[],
        None,
    );
    let wait_status = child.wait().expect("wait child");
    let actual_code = wait_status
        .code()
        .or_else(|| wait_status.signal().map(|s| 128 + s))
        .unwrap_or(1);

    assert_eq!(kill_out.status, 0, "kill failed: {}", kill_out.combined);
    assert_eq!(
        actual_code,
        expected_status,
        "wrong exit status on SIG{signal_name}:\n{}",
        fs::read_to_string(&log_path).unwrap_or_default()
    );

    let run_dir = fs::read_to_string(root.join("pause.run-dir")).unwrap();
    let run_dir = run_dir.trim();
    assert!(
        !Path::new(run_dir).exists(),
        "run dir leaked after SIG{signal_name}: {run_dir}"
    );
    assert!(!success.exists(), "success marker unexpectedly created");
    let log_text = fs::read_to_string(&log_path).unwrap_or_default();
    assert!(
        !log_text.contains("All checks passed"),
        "All checks passed unexpectedly in log:\n{log_text}"
    );
}

fn dir_mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn exact_workflow_and_toolchain_contract_passes() {
    let dir = make_contract_root();
    let out = contract_check(dir.path());
    assert_eq!(out.status, 0, "{}", out.combined);
}

#[test]
fn loom_coord_exact_bash_shebang_is_mechanically_required() {
    assert_required_bash_shebang_rejected("plugins/loom/bin/loom-coord");
}

#[test]
fn git_identity_guard_exact_bash_shebang_is_mechanically_required() {
    assert_required_bash_shebang_rejected("plugins/loom/hooks/git-identity-guard.sh");
}

#[test]
fn precompact_backstop_exact_bash_shebang_is_mechanically_required() {
    assert_required_bash_shebang_rejected("plugins/loom/hooks/precompact-write-ahead-backstop.sh");
}

#[test]
fn workflow_runner_row_deletion_fails() {
    let dir = make_contract_root();
    let wf = dir.path().join(".github/workflows/check.yml");
    let text = fs::read_to_string(&wf).unwrap();
    let needle = "\n          - runner: macos-15-intel\n";
    let start = text.find(needle).expect("macos-15-intel row present");
    let after = &text[start + needle.len()..];
    let next_section = after.find("    steps:\n").expect("steps after matrix");
    let updated = format!("{}\n{}", &text[..start], &after[next_section..]);
    fs::write(&wf, updated).unwrap();
    let out = contract_check(dir.path());
    assert_ne!(out.status, 0, "expected failure:\n{}", out.combined);
    assert!(
        out.combined
            .contains("workflow exact-contract digest drift"),
        "{}",
        out.combined
    );
}

#[test]
fn workflow_inline_comment_spoof_fails_exact_verified_contract() {
    let dir = make_contract_root();
    rewrite_workflow(
        dir.path(),
        "          persist-credentials: false",
        "          persist-credentials: true # persist-credentials: false",
    );
    let out = contract_check(dir.path());
    assert_ne!(out.status, 0);
    assert!(
        out.combined
            .contains("workflow exact-contract digest drift"),
        "{}",
        out.combined
    );
}

#[test]
fn workflow_commented_out_security_setting_fails_exact_verified_contract() {
    let dir = make_contract_root();
    rewrite_workflow(
        dir.path(),
        "          ref: ${{ github.event.pull_request.head.sha || github.sha }}",
        "          # ref: ${{ github.event.pull_request.head.sha || github.sha }}",
    );
    let out = contract_check(dir.path());
    assert_ne!(out.status, 0);
    assert!(
        out.combined
            .contains("workflow exact-contract digest drift"),
        "{}",
        out.combined
    );
}

#[test]
fn workflow_duplicate_key_fails_exact_verified_contract() {
    let dir = make_contract_root();
    rewrite_workflow(
        dir.path(),
        "          fetch-depth: 0",
        "          fetch-depth: 0\n          fetch-depth: 1",
    );
    let out = contract_check(dir.path());
    assert_ne!(out.status, 0);
    assert!(
        out.combined
            .contains("workflow exact-contract digest drift"),
        "{}",
        out.combined
    );
}

#[test]
fn workflow_relocated_exact_head_string_fails_exact_verified_contract() {
    let dir = make_contract_root();
    rewrite_workflow(
        dir.path(),
        "          test \"$actual_head\" = \"$EXPECTED_HEAD\"",
        "      # test \"$actual_head\" = \"$EXPECTED_HEAD\"\n          test -n \"$actual_head\"",
    );
    let out = contract_check(dir.path());
    assert_ne!(out.status, 0);
    assert!(
        out.combined
            .contains("workflow exact-contract digest drift"),
        "{}",
        out.combined
    );
}

#[test]
fn workflow_runner_label_mutation_fails() {
    let dir = make_contract_root();
    rewrite_workflow(
        dir.path(),
        "          - runner: ubuntu-22.04",
        "          - runner: ubuntu-20.04",
    );
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn workflow_host_mutation_fails() {
    let dir = make_contract_root();
    rewrite_workflow(
        dir.path(),
        "            host: Linux",
        "            host: Other",
    );
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn workflow_architecture_mutation_fails() {
    let dir = make_contract_root();
    rewrite_workflow(
        dir.path(),
        "            architecture: x86_64",
        "            architecture: arm64",
    );
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn workflow_release_mutation_fails() {
    let dir = make_contract_root();
    rewrite_workflow(
        dir.path(),
        "            release: \"22.04\"",
        "            release: \"20.04\"",
    );
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn workflow_selected_shell_mutation_fails() {
    let dir = make_contract_root();
    rewrite_workflow(
        dir.path(),
        "            shell: /usr/bin/bash",
        "            shell: /bin/bash",
    );
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn workflow_bash_regex_mutation_fails() {
    let dir = make_contract_root();
    rewrite_workflow(
        dir.path(),
        "            bash_regex: '^5\\.'",
        "            bash_regex: '^4\\.'",
    );
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn workflow_checkout_action_pin_mutation_fails() {
    let dir = make_contract_root();
    rewrite_workflow(
        dir.path(),
        "actions/checkout@11bd71901bbe5b1630ceea73d27597364c9af683",
        "actions/checkout@0000000000000000000000000000000000000000",
    );
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn workflow_exact_head_checkout_ref_mutation_fails() {
    let dir = make_contract_root();
    rewrite_workflow(
        dir.path(),
        "          ref: ${{ github.event.pull_request.head.sha || github.sha }}",
        "          ref: ${{ github.sha }}",
    );
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn workflow_exact_head_environment_mutation_fails() {
    let dir = make_contract_root();
    rewrite_workflow(
        dir.path(),
        "          EXPECTED_HEAD: ${{ github.event.pull_request.head.sha || github.sha }}",
        "          EXPECTED_HEAD: ${{ github.sha }}",
    );
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn workflow_exact_head_assertion_mutation_fails() {
    let dir = make_contract_root();
    rewrite_workflow(
        dir.path(),
        "          test \"$actual_head\" = \"$EXPECTED_HEAD\"",
        "          test -n \"$actual_head\"",
    );
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn workflow_exact_head_log_deletion_fails() {
    let dir = make_contract_root();
    rewrite_workflow(
        dir.path(),
        "          printf 'Exact HEAD: %s\\n' \"$actual_head\"",
        "          true",
    );
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn workflow_selected_shell_physical_resolver_deletion_fails() {
    let dir = make_contract_root();
    rewrite_workflow(
        dir.path(),
        "          physical_shell=$(resolve_executable \"$SELECTED_BASH\")",
        "          physical_shell=\"$SELECTED_BASH\"",
    );
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn toolchain_runner_deletion_fails_closed() {
    let dir = make_contract_root();
    mutate_contract(dir.path(), |v| {
        v["runners"].as_array_mut().unwrap().remove(3);
    });
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn exact_tool_version_mutation_fails_closed() {
    let dir = make_contract_root();
    mutate_contract(dir.path(), |v| {
        v["tools"]["shfmt"] = json!("3.14.0");
    });
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn runtime_floor_mutation_fails_closed() {
    let dir = make_contract_root();
    mutate_contract(dir.path(), |v| {
        v["runtimeFloors"]["bash"] = json!("3.1");
    });
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn checkout_contract_pin_mutation_fails_closed() {
    let dir = make_contract_root();
    let zeroes = "0".repeat(40);
    mutate_contract(dir.path(), |v| {
        v["actions"]["checkout"] = json!(zeroes);
    });
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn retired_node_or_package_lock_fields_fail_closed() {
    let dir = make_contract_root();
    let zeroes = "0".repeat(64);
    mutate_contract(dir.path(), |v| {
        v.as_object_mut()
            .unwrap()
            .insert("packageLockSha256".to_string(), json!(zeroes));
    });
    assert_ne!(contract_check(dir.path()).status, 0);

    let dir2 = make_contract_root();
    mutate_contract(dir2.path(), |v| {
        v["tools"]["node"] = json!("22.17.0");
    });
    assert_ne!(contract_check(dir2.path()).status, 0);
}

#[test]
fn unexpected_toolchain_top_level_field_fails_closed() {
    let dir = make_contract_root();
    mutate_contract(dir.path(), |v| {
        v["unexpected"] = json!(true);
    });
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn required_download_deletion_fails_closed() {
    let dir = make_contract_root();
    mutate_contract(dir.path(), |v| {
        v["downloads"].as_array_mut().unwrap().remove(0);
    });
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn download_platform_mutation_fails_closed() {
    let dir = make_contract_root();
    mutate_contract(dir.path(), |v| {
        v["downloads"][0]["platform"] = json!("other");
    });
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn download_url_mutation_fails_closed() {
    let dir = make_contract_root();
    mutate_contract(dir.path(), |v| {
        v["downloads"][0]["url"] = json!("https://example.invalid/tool");
    });
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn download_digest_mutation_fails_closed_on_an_unselected_platform() {
    let dir = make_contract_root();
    let zeroes = "0".repeat(64);
    mutate_contract(dir.path(), |v| {
        v["downloads"][1]["sha256"] = json!(zeroes);
    });
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn required_vendored_asset_deletion_fails_closed() {
    let dir = make_contract_root();
    mutate_contract(dir.path(), |v| {
        v["vendored"].as_array_mut().unwrap().remove(0);
    });
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn vendored_asset_path_mutation_fails_closed() {
    let dir = make_contract_root();
    mutate_contract(dir.path(), |v| {
        v["vendored"][0]["path"] = json!("scripts/schemas/alternate.json");
    });
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn vendored_provenance_omission_fails_closed() {
    let dir = make_contract_root();
    mutate_contract(dir.path(), |v| {
        v["vendored"][0]
            .as_object_mut()
            .unwrap()
            .remove("provenance");
    });
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn vendored_provenance_kind_mutation_fails_closed() {
    let dir = make_contract_root();
    mutate_contract(dir.path(), |v| {
        v["vendored"][0]["kind"] = json!("unknown");
    });
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn vendored_digest_mutation_fails_closed() {
    let dir = make_contract_root();
    let zeroes = "0".repeat(64);
    mutate_contract(dir.path(), |v| {
        v["vendored"][0]["sha256"] = json!(zeroes);
    });
    assert_ne!(contract_check(dir.path()).status, 0);
}

#[test]
fn gate_independently_rejects_a_selected_bash_below_3_2() {
    let dir = make_contract_root();
    let fake_shell = dir.path().join("bash-3.1");
    common::write_executable(&fake_shell, "#!/bin/sh\nprintf %s \"3.1.99\"\n");
    let script = dir.path().join("scripts/check");
    let out = common::run_cmd(
        Path::new("/bin/bash"),
        &[script.to_str().unwrap()],
        None,
        &[
            ("LOOM_CHECK_BASH_ONLY", Some("1")),
            ("LOOM_TEST_BASH", Some(fake_shell.to_str().unwrap())),
            ("LOOM_EXPECTED_BASH_VERSION", Some("^3\\.1")),
        ],
        None,
    );
    assert_ne!(out.status, 0);
    assert!(
        out.combined
            .contains("selected LOOM_TEST_BASH 3.1.99 is below required 3.2"),
        "{}",
        out.combined
    );
}

#[test]
fn git_immediately_below_2_34_is_rejected_with_an_actionable_diagnostic() {
    let dir = make_contract_root();
    make_runtime_floor_shim(dir.path(), "git", "2.33", &which("git"));
    let path_val = format!(
        "{}:{}",
        dir.path().join("runtime-floor-bin").display(),
        ambient_path()
    );
    let script = dir.path().join("scripts/check");
    let out = common::run_cmd(
        Path::new("/bin/bash"),
        &[script.to_str().unwrap()],
        None,
        &[
            ("PATH", Some(&path_val)),
            ("LOOM_CHECK_BASH_ONLY", Some("1")),
        ],
        None,
    );
    assert_eq!(out.status, 1, "{}", out.combined);
    assert!(
        out.combined.contains("Git 2.33 is below required 2.34"),
        "{}",
        out.combined
    );
}

#[test]
fn git_exact_floor_2_34_is_accepted() {
    let dir = make_contract_root();
    make_runtime_floor_shim(dir.path(), "git", "2.34", &which("git"));
    let path_val = format!(
        "{}:{}",
        dir.path().join("runtime-floor-bin").display(),
        ambient_path()
    );
    let script = dir.path().join("scripts/check");
    let out = common::run_cmd(
        Path::new("/bin/bash"),
        &[script.to_str().unwrap()],
        None,
        &[
            ("PATH", Some(&path_val)),
            ("LOOM_CHECK_BASH_ONLY", Some("1")),
        ],
        None,
    );
    assert_eq!(out.status, 0, "{}", out.combined);
    assert!(
        out.combined.contains("Selected Bash floor check passed"),
        "{}",
        out.combined
    );
}

#[test]
fn jq_immediately_below_1_6_is_rejected_with_an_actionable_diagnostic() {
    let dir = make_contract_root();
    make_runtime_floor_shim(dir.path(), "jq", "1.5", &which("jq"));
    let path_val = format!(
        "{}:{}",
        dir.path().join("runtime-floor-bin").display(),
        ambient_path()
    );
    let script = dir.path().join("scripts/check");
    let out = common::run_cmd(
        Path::new("/bin/bash"),
        &[script.to_str().unwrap()],
        None,
        &[
            ("PATH", Some(&path_val)),
            ("LOOM_CHECK_BASH_ONLY", Some("1")),
        ],
        None,
    );
    assert_eq!(out.status, 1, "{}", out.combined);
    assert!(
        out.combined.contains("jq 1.5 is below required 1.6"),
        "{}",
        out.combined
    );
}

#[test]
fn jq_exact_floor_1_6_is_accepted() {
    let dir = make_contract_root();
    make_runtime_floor_shim(dir.path(), "jq", "1.6", &which("jq"));
    let path_val = format!(
        "{}:{}",
        dir.path().join("runtime-floor-bin").display(),
        ambient_path()
    );
    let script = dir.path().join("scripts/check");
    let out = common::run_cmd(
        Path::new("/bin/bash"),
        &[script.to_str().unwrap()],
        None,
        &[
            ("PATH", Some(&path_val)),
            ("LOOM_CHECK_BASH_ONLY", Some("1")),
        ],
        None,
    );
    assert_eq!(out.status, 0, "{}", out.combined);
    assert!(
        out.combined.contains("Selected Bash floor check passed"),
        "{}",
        out.combined
    );
}

#[test]
fn unknown_host_os_is_rejected_before_provisioning() {
    let dir = make_contract_root();
    let marker = make_unsupported_host_shims(dir.path(), "Plan9", "x86_64");
    assert_unsupported_host_rejected_before_provisioning(
        dir.path(),
        &marker,
        "Unsupported check host: Plan9 x86_64",
    );
}

#[test]
fn supported_host_os_with_unsupported_architecture_is_rejected_before_provisioning() {
    let dir = make_contract_root();
    let os_out = common::run_cmd(Path::new("uname"), &["-s"], None, &[], None);
    let os = os_out.trimmed_stdout().to_string();
    let marker = make_unsupported_host_shims(dir.path(), &os, "riscv64");
    let diag = format!("Unsupported check host: {os} riscv64");
    assert_unsupported_host_rejected_before_provisioning(dir.path(), &marker, &diag);
}

#[test]
fn first_stage_failure_preserves_status_and_emits_one_exact_diagnostic_before_later_stages() {
    let dir = make_contract_root();
    let script = dir.path().join("scripts/check");
    let out = common::run_cmd(
        Path::new("/bin/bash"),
        &[script.to_str().unwrap()],
        None,
        &[
            (
                "LOOM_CHECK_TEST_FAIL_STAGE",
                Some("toolchain contract and pinned digests"),
            ),
            ("LOOM_CHECK_TEST_FAIL_STATUS", Some("67")),
        ],
        None,
    );
    assert_eq!(out.status, 67, "{}", out.combined);
    let diagnostic = "FAILED stage toolchain contract and pinned digests (exit 67)";
    assert_eq!(
        out.combined.lines().filter(|l| *l == diagnostic).count(),
        1,
        "{}",
        out.combined
    );
    assert_eq!(
        out.combined
            .lines()
            .filter(|l| l.starts_with("FAILED stage "))
            .count(),
        1,
        "{}",
        out.combined
    );
    assert!(
        out.combined
            .contains("==> toolchain contract and pinned digests")
    );
    assert!(!out.combined.contains("==> Rust format, lint, and tests"));
    assert!(!out.combined.contains("==> shfmt"));
}

#[test]
fn advanced_stage_failure_preserves_status_and_stops_before_every_later_stage() {
    let dir = make_contract_root();
    prepare_cached_downloads(dir.path());
    let script = dir.path().join("scripts/check");
    let out = common::run_cmd(
        Path::new("/bin/bash"),
        &[script.to_str().unwrap()],
        None,
        &[
            (
                "LOOM_CHECK_TEST_FAIL_STAGE",
                Some("Rust format, lint, and tests"),
            ),
            ("LOOM_CHECK_TEST_FAIL_STATUS", Some("73")),
        ],
        None,
    );
    assert_eq!(out.status, 73, "{}", out.combined);
    let diagnostic = "FAILED stage Rust format, lint, and tests (exit 73)";
    assert_eq!(
        out.combined.lines().filter(|l| *l == diagnostic).count(),
        1,
        "{}",
        out.combined
    );
    assert_eq!(
        out.combined
            .lines()
            .filter(|l| l.starts_with("FAILED stage "))
            .count(),
        1,
        "{}",
        out.combined
    );
    assert!(
        out.combined
            .contains("==> toolchain contract and pinned digests")
    );
    assert!(out.combined.contains("==> Rust format, lint, and tests"));
    assert!(!out.combined.contains("==> repository validation"));
    assert!(!out.combined.contains("==> shfmt"));
    assert!(!out.combined.contains("==> ShellCheck"));
}

#[test]
fn gate_resolves_terminal_and_relative_multihop_selected_bash_symlinks() {
    let dir = make_contract_root();
    let root = dir.path();
    let links_sub = root.join("bash-links/sub");
    fs::create_dir_all(&links_sub).unwrap();
    let bash_physical = common::test_bash();
    let bash_ver = common::run_cmd(
        &bash_physical,
        &["-c", "printf %s \"$BASH_VERSION\""],
        None,
        &[],
        None,
    )
    .stdout;
    let expected_regex = std::env::var("LOOM_EXPECTED_BASH_VERSION")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("^{}\\.", bash_ver.split('.').next().unwrap()));

    symlink(&bash_physical, links_sub.join("terminal")).unwrap();
    symlink("sub/terminal", root.join("bash-links/selected")).unwrap();

    let script = root.join("scripts/check");
    let selected = root.join("bash-links/selected");
    let out = common::run_cmd(
        Path::new("/bin/bash"),
        &[script.to_str().unwrap()],
        None,
        &[
            ("LOOM_CHECK_BASH_ONLY", Some("1")),
            ("LOOM_TEST_BASH", Some(selected.to_str().unwrap())),
            ("LOOM_EXPECTED_BASH_VERSION", Some(&expected_regex)),
        ],
        None,
    );
    assert_eq!(out.status, 0, "{}", out.combined);
    assert!(
        out.combined.contains("Selected Bash floor check passed"),
        "{}",
        out.combined
    );
}

#[test]
fn gate_hup_cleanup_is_deterministic_and_exits_129_without_success() {
    run_signal_case("HUP", 129);
}

#[test]
fn gate_int_cleanup_is_deterministic_and_exits_130_without_success() {
    run_signal_case("INT", 130);
}

#[test]
fn gate_term_cleanup_is_deterministic_and_exits_143_without_success() {
    run_signal_case("TERM", 143);
}

#[test]
fn fresh_provisioning_ignores_a_poisoned_persistent_extracted_tool_tree() {
    let dir = make_contract_root();
    prepare_cached_downloads(dir.path());
    let marker = dir.path().join("executed");
    let poisoned = dir.path().join(".check-cache/tools/bin/shfmt");
    common::write_executable(
        &poisoned,
        &format!("#!/bin/sh\n: >'{}'\nprintf v3.13.1\n", marker.display()),
    );

    let out = provision_check(dir.path());
    assert_eq!(out.status, 0, "{}", out.combined);
    assert!(!marker.exists(), "poisoned persistent tool ran");

    let run_leftovers: Vec<_> = fs::read_dir(dir.path().join(".check-cache"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("run."))
        .collect();
    assert!(
        run_leftovers.is_empty(),
        "leftover run dirs: {run_leftovers:?}"
    );
}

#[test]
fn tool_version_probing_cannot_execute_poisoned_ambient_shfmt_or_shellcheck() {
    let dir = make_contract_root();
    prepare_cached_downloads(dir.path());
    let marker = dir.path().join("ambient-tool-executed");
    let fake_bin = dir.path().join("fake-bin");
    for tool in ["shfmt", "shellcheck"] {
        common::write_executable(
            &fake_bin.join(tool),
            &format!("#!/bin/sh\n: >'{}'\nexit 97\n", marker.display()),
        );
    }

    let path_val = format!("{}:{}", fake_bin.display(), ambient_path());
    let bash_physical = common::test_bash();
    let bash_ver = common::run_cmd(
        &bash_physical,
        &["-c", "printf %s \"$BASH_VERSION\""],
        None,
        &[],
        None,
    )
    .stdout;
    let expected_regex = format!("^{}\\.", bash_ver.split('.').next().unwrap());
    let script = dir.path().join("scripts/check");
    let out = common::run_cmd(
        Path::new("/bin/bash"),
        &[script.to_str().unwrap()],
        None,
        &[
            ("PATH", Some(&path_val)),
            ("LOOM_TEST_BASH", Some(bash_physical.to_str().unwrap())),
            ("LOOM_EXPECTED_BASH_VERSION", Some(&expected_regex)),
            ("LOOM_CHECK_PROVISION_ONLY", Some("1")),
        ],
        None,
    );
    assert_eq!(out.status, 0, "{}", out.combined);
    assert!(!marker.exists(), "ambient poisoned tool executed");
}

#[test]
fn cache_root_symlink_is_rejected_without_touching_its_owned_target() {
    let dir = make_contract_root();
    let outside = TempDir::new("loom-check-outside");
    let sentinel = outside.path().join("value");
    common::write_file(&sentinel, "unchanged\n");
    symlink(outside.path(), dir.path().join(".check-cache")).unwrap();

    let out = provision_check(dir.path());
    assert_ne!(out.status, 0, "{}", out.combined);
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "unchanged\n");
}

#[test]
fn cached_download_symlink_is_rejected_without_overwriting_its_target() {
    let dir = make_contract_root();
    let platform = prepare_cached_downloads(dir.path());
    let outside = TempDir::new("loom-check-outside");
    let sentinel = outside.path().join("sentinel");
    common::write_file(&sentinel, "unchanged\n");

    let target = dir
        .path()
        .join(format!(".check-cache/downloads/shfmt-{platform}"));
    fs::remove_file(&target).unwrap();
    symlink(&sentinel, &target).unwrap();

    let out = provision_check(dir.path());
    assert_ne!(out.status, 0, "{}", out.combined);
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "unchanged\n");
}

#[test]
fn owner_controlled_cache_directories_are_repaired_before_use() {
    let dir = make_contract_root();
    prepare_cached_downloads(dir.path());
    fs::set_permissions(
        dir.path().join(".check-cache"),
        PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    fs::set_permissions(
        dir.path().join(".check-cache/downloads"),
        PermissionsExt::from_mode(0o755),
    )
    .unwrap();

    let out = provision_check(dir.path());
    assert_eq!(out.status, 0, "{}", out.combined);
    assert_eq!(dir_mode(&dir.path().join(".check-cache")), 0o700);
    assert_eq!(dir_mode(&dir.path().join(".check-cache/downloads")), 0o700);
}

#[test]
fn hard_linked_cached_download_is_rejected_without_mutating_its_outside_sentinel() {
    let dir = make_contract_root();
    let platform = prepare_cached_downloads(dir.path());
    let outside = TempDir::new("loom-check-outside");
    let cache_file = dir
        .path()
        .join(format!(".check-cache/downloads/shfmt-{platform}"));
    let sentinel = outside.path().join("shfmt-sentinel");
    // Move across filesystems may fail with EXDEV if TMPDIR differs; copy+remove then hard-link works within same filesystem.
    fs::copy(&cache_file, &sentinel).unwrap();
    fs::remove_file(&cache_file).unwrap();
    fs::set_permissions(&sentinel, PermissionsExt::from_mode(0o666)).unwrap();
    fs::hard_link(&sentinel, &cache_file).unwrap();

    let before_digest = common::sha256_file(&sentinel);
    let before_mode = dir_mode(&sentinel);

    let out = provision_check(dir.path());
    assert_ne!(out.status, 0, "{}", out.combined);
    assert!(
        out.combined.contains("unsafe cached download link count"),
        "{}",
        out.combined
    );
    assert_eq!(common::sha256_file(&sentinel), before_digest);
    assert_eq!(dir_mode(&sentinel), before_mode);
}

#[test]
fn unexpected_cache_ownership_is_rejected() {
    let dir = make_contract_root();
    prepare_cached_downloads(dir.path());
    let fake_bin = dir.path().join("fake-bin");
    let real_id = which("id");
    common::write_executable(
        &fake_bin.join("id"),
        &format!(
            "#!/bin/sh\nif [ \"$1\" = -u ]; then printf '999999\\n'; else exec '{real_id}' \"$@\"; fi\n"
        ),
    );
    let path_val = format!("{}:{}", fake_bin.display(), ambient_path());
    let script = dir.path().join("scripts/check");
    let out = common::run_cmd(
        Path::new("/bin/bash"),
        &[script.to_str().unwrap()],
        None,
        &[
            ("PATH", Some(&path_val)),
            ("LOOM_CHECK_PROVISION_ONLY", Some("1")),
        ],
        None,
    );
    assert_ne!(out.status, 0, "{}", out.combined);
    assert!(
        out.combined.contains("unsafe cache directory owner"),
        "{}",
        out.combined
    );
}

#[test]
fn cache_rewrite_race_never_executes_unauthenticated_bytes() {
    let dir = make_contract_root();
    let platform = prepare_cached_downloads(dir.path());
    let cache_file = dir
        .path()
        .join(format!(".check-cache/downloads/shfmt-{platform}"));
    let good_file = dir.path().join("shfmt.good");
    let bad_file = dir.path().join("shfmt.bad");
    let marker = dir.path().join("unauthenticated-executed");

    let good_bytes = fs::read(&cache_file).unwrap();
    fs::write(&good_file, &good_bytes).unwrap();
    let bad_bytes = format!("#!/bin/sh\n: >'{}'\nprintf v3.13.1\n", marker.display()).into_bytes();
    fs::write(&bad_file, &bad_bytes).unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let cache_bg = cache_file.clone();
    let handle = thread::spawn(move || {
        while !stop_bg.load(Ordering::Relaxed) {
            if let Ok(mut f) = OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&cache_bg)
            {
                use std::io::Write;
                let _ = f.write_all(&bad_bytes);
            }
            if let Ok(mut f) = OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&cache_bg)
            {
                use std::io::Write;
                let _ = f.write_all(&good_bytes);
            }
        }
    });

    let out = provision_check(dir.path());
    stop.store(true, Ordering::Relaxed);
    handle.join().unwrap();

    assert!(
        out.status == 0 || out.combined.contains("digest mismatch"),
        "unexpected exit {}:\n{}",
        out.status,
        out.combined
    );
    assert!(!marker.exists(), "unauthenticated bytes were executed");
}
