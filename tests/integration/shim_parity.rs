use crate::common;

use common::{CmdOutput, TempDir};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy)]
struct ShimSpec {
    rel_path: &'static str,
    name: &'static str,
    subcommand: &'static [&'static str],
    missing_exit: i32,
    missing_stderr: &'static str,
    usage_args: &'static [&'static str],
    needs_shim_dir: bool,
    needs_bash_ver: bool,
    needs_validate_dir: bool,
}

const ALL_SHIMS: &[ShimSpec] = &[
    ShimSpec {
        rel_path: "plugins/loom/bin/loom",
        name: "loom",
        subcommand: &[],
        missing_exit: 2,
        missing_stderr: "Rust binary not found",
        usage_args: &[],
        needs_shim_dir: true,
        needs_bash_ver: true,
        needs_validate_dir: false,
    },
    ShimSpec {
        rel_path: "plugins/loom/bin/loom-coord",
        name: "loom-coord",
        subcommand: &["coord"],
        missing_exit: 10,
        missing_stderr: "Rust binary not found",
        usage_args: &[],
        needs_shim_dir: true,
        needs_bash_ver: false,
        needs_validate_dir: false,
    },
    ShimSpec {
        rel_path: "plugins/loom/bin/loom-decide",
        name: "loom-decide",
        subcommand: &["decide"],
        missing_exit: 2,
        missing_stderr: "Rust binary not found",
        usage_args: &[],
        needs_shim_dir: true,
        needs_bash_ver: false,
        needs_validate_dir: false,
    },
    ShimSpec {
        rel_path: "plugins/loom/bin/loom-doctor",
        name: "loom-doctor",
        subcommand: &["doctor"],
        missing_exit: 2,
        missing_stderr: "Rust binary not found",
        usage_args: &["--bad-flag"],
        needs_shim_dir: true,
        needs_bash_ver: true,
        needs_validate_dir: false,
    },
    ShimSpec {
        rel_path: "plugins/loom/bin/loom-eval-workspace",
        name: "loom-eval-workspace",
        subcommand: &["eval-workspace"],
        missing_exit: 10,
        missing_stderr: "Rust binary not found",
        usage_args: &["--help"],
        needs_shim_dir: true,
        needs_bash_ver: false,
        needs_validate_dir: false,
    },
    ShimSpec {
        rel_path: "plugins/loom/bin/loom-host-hc",
        name: "loom-host-hc",
        subcommand: &["host-hc"],
        missing_exit: 2,
        missing_stderr: "Rust binary not found",
        usage_args: &[],
        needs_shim_dir: true,
        needs_bash_ver: false,
        needs_validate_dir: false,
    },
    ShimSpec {
        rel_path: "plugins/loom/bin/loom-host-orca",
        name: "loom-host-orca",
        subcommand: &["host-orca"],
        missing_exit: 2,
        missing_stderr: "Rust binary not found",
        usage_args: &[],
        needs_shim_dir: true,
        needs_bash_ver: false,
        needs_validate_dir: false,
    },
    ShimSpec {
        rel_path: "plugins/loom/bin/loom-land",
        name: "loom-land",
        subcommand: &["land"],
        missing_exit: 10,
        missing_stderr: "Rust binary not found",
        usage_args: &["--bogus-flag"],
        needs_shim_dir: true,
        needs_bash_ver: false,
        needs_validate_dir: false,
    },
    ShimSpec {
        rel_path: "plugins/loom/bin/loom-launch-role",
        name: "loom-launch-role",
        subcommand: &["launch-role"],
        missing_exit: 2,
        missing_stderr: "Rust binary not found",
        usage_args: &[],
        needs_shim_dir: true,
        needs_bash_ver: false,
        needs_validate_dir: false,
    },
    ShimSpec {
        rel_path: "plugins/loom/bin/loom-profile",
        name: "loom-profile",
        subcommand: &["profile"],
        missing_exit: 2,
        missing_stderr: "Rust binary not found",
        usage_args: &[],
        needs_shim_dir: true,
        needs_bash_ver: false,
        needs_validate_dir: false,
    },
    ShimSpec {
        rel_path: "plugins/loom/bin/loom-resolve-helper",
        name: "loom-resolve-helper",
        subcommand: &["resolve-helper"],
        missing_exit: 2,
        missing_stderr: "Rust binary not found",
        usage_args: &[],
        needs_shim_dir: true,
        needs_bash_ver: false,
        needs_validate_dir: false,
    },
    ShimSpec {
        rel_path: "plugins/loom/bin/loom-review",
        name: "loom-review",
        subcommand: &["review"],
        missing_exit: 10,
        missing_stderr: "Rust binary not found",
        usage_args: &["--help"],
        needs_shim_dir: true,
        needs_bash_ver: false,
        needs_validate_dir: false,
    },
    ShimSpec {
        rel_path: "plugins/loom/bin/loom-verify-identity",
        name: "loom-verify-identity",
        subcommand: &["verify-identity"],
        missing_exit: 2,
        missing_stderr: "Rust binary not found",
        usage_args: &[],
        needs_shim_dir: true,
        needs_bash_ver: false,
        needs_validate_dir: false,
    },
    ShimSpec {
        rel_path: "plugins/loom/hooks/git-identity-guard.sh",
        name: "git-identity-guard.sh",
        subcommand: &["hook", "git-identity-guard"],
        missing_exit: 2,
        missing_stderr: "Loom hook input invalid for pre-tool-use.",
        usage_args: &[],
        needs_shim_dir: false,
        needs_bash_ver: false,
        needs_validate_dir: false,
    },
    ShimSpec {
        rel_path: "plugins/loom/hooks/role-governance-guard.sh",
        name: "role-governance-guard.sh",
        subcommand: &["hook", "role-governance-guard"],
        missing_exit: 2,
        missing_stderr: "Loom hook input invalid for pre-tool-use.",
        usage_args: &[],
        needs_shim_dir: false,
        needs_bash_ver: false,
        needs_validate_dir: false,
    },
    ShimSpec {
        rel_path: "plugins/loom/hooks/precompact-write-ahead-backstop.sh",
        name: "precompact-write-ahead-backstop.sh",
        subcommand: &["hook", "precompact-write-ahead-backstop"],
        missing_exit: 2,
        missing_stderr: "Loom hook input invalid for pre-compact.",
        usage_args: &[],
        needs_shim_dir: false,
        needs_bash_ver: false,
        needs_validate_dir: false,
    },
    ShimSpec {
        rel_path: "scripts/validate-repository",
        name: "validate-repository",
        subcommand: &["validate"],
        missing_exit: 2,
        missing_stderr: "Rust binary not found",
        usage_args: &[],
        needs_shim_dir: false,
        needs_bash_ver: false,
        needs_validate_dir: true,
    },
];

fn selected_bash_version(bash: &Path) -> String {
    let out = common::run_cmd(
        bash,
        &["-c", "printf %s \"$BASH_VERSION\""],
        None,
        &[],
        None,
    );
    assert_eq!(
        out.status,
        0,
        "failed to query BASH_VERSION from {}: {}",
        bash.display(),
        out.combined
    );
    let ver = out.trimmed_stdout().to_string();
    assert!(
        !ver.is_empty(),
        "empty BASH_VERSION from {}",
        bash.display()
    );
    ver
}

fn parse_bash_major_minor(bash_version: &str) -> (u64, u64) {
    let core = bash_version.split('(').next().unwrap_or(bash_version);
    let mut parts = core.split('.');
    let major = parts
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or_else(|| panic!("invalid bash major version in {bash_version:?}"));
    let minor = parts
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or_else(|| panic!("invalid bash minor version in {bash_version:?}"));
    (major, minor)
}

fn clean_hermetic_envs() -> Vec<(&'static str, Option<&'static str>)> {
    vec![
        ("LOOM_ROLE", None),
        ("LOOM_LAUNCH_ROLE_ACTIVE", None),
        ("LOOM_LAUNCH_ROLE_ALLOW_DELEGATION", None),
        ("LOOM_AUTHOR_CLIENT", None),
        ("LOOM_AUTHOR_MODEL", None),
        ("LOOM_ROUTING_FILE", None),
        ("LOOM_COMPATIBILITY_RELEASE_SHIM", None),
        ("LOOM_INVOKED_AS", None),
        ("LOOM_SHIM_DIR", None),
        ("LOOM_VALIDATE_SCRIPT_DIR", None),
        ("LOOM_DOCTOR_BASH_VERSION", None),
        ("CODEX_MODEL", None),
        ("MODEL_REASONING_EFFORT", None),
        ("OPENAI_MODEL", None),
        ("ANTHROPIC_MODEL", None),
        ("CLAUDE_MODEL", None),
        ("LOOM_LAUNCH_ROLE_MODEL", None),
        ("LOOM_LAUNCH_ROLE_EFFORT", None),
        ("LOOM_LAUNCH_ROLE_SELECTOR", None),
        ("PLUGIN_ROOT", None),
        ("CLAUDE_PLUGIN_ROOT", None),
    ]
}

fn clean_path_without_loom(prefix_dirs: &[&Path]) -> String {
    let mut entries: Vec<String> = prefix_dirs
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    if let Some(existing) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&existing) {
            if !dir.join("loom").exists() {
                entries.push(dir.to_string_lossy().into_owned());
            }
        }
    }
    entries.join(":")
}

fn setup_bash_wrapper_dir(tmp: &Path) -> PathBuf {
    let dir = tmp.join("selected-bash-bin");
    fs::create_dir_all(&dir).expect("mkdir selected-bash-bin");
    let link = dir.join("bash");
    if !link.exists() {
        symlink(common::test_bash(), &link).expect("symlink bash -> test_bash");
    }
    dir
}

fn copy_shim_workspace(dst_root: &Path) {
    let src_root = common::repo_root();
    common::copy_dir_all(
        &src_root.join("plugins/loom"),
        &dst_root.join("plugins/loom"),
    );
    common::write_executable(
        &dst_root.join("scripts/validate-repository"),
        &fs::read_to_string(src_root.join("scripts/validate-repository"))
            .expect("read scripts/validate-repository"),
    );
}

fn assert_parity(label: &str, shim_out: &CmdOutput, direct_out: &CmdOutput) {
    assert_eq!(
        shim_out.status,
        direct_out.status,
        "{label}: status mismatch: shim={} vs direct={}\n--- shim stdout ---\n{}\n--- shim stderr ---\n{}\n--- direct stdout ---\n{}\n--- direct stderr ---\n{}",
        shim_out.status,
        direct_out.status,
        shim_out.stdout,
        shim_out.stderr,
        direct_out.stdout,
        direct_out.stderr
    );
    assert_eq!(
        shim_out.stdout, direct_out.stdout,
        "{label}: stdout mismatch\n--- shim ---\n{}\n--- direct ---\n{}",
        shim_out.stdout, direct_out.stdout
    );
    assert_eq!(
        shim_out.stderr, direct_out.stderr,
        "{label}: stderr mismatch\n--- shim ---\n{}\n--- direct ---\n{}",
        shim_out.stderr, direct_out.stderr
    );
}

struct ShimEnvCtx {
    plugin_bin_dir: String,
    scripts_dir: String,
    bash_ver: String,
}

impl ShimEnvCtx {
    fn from_root(root: &Path) -> Self {
        let bash = common::test_bash();
        Self {
            plugin_bin_dir: root.join("plugins/loom/bin").to_string_lossy().into_owned(),
            scripts_dir: root.join("scripts").to_string_lossy().into_owned(),
            bash_ver: selected_bash_version(&bash),
        }
    }

    fn run_direct(
        &self,
        shim: &ShimSpec,
        args: &[&str],
        cwd: Option<&Path>,
        extra_envs: &[(&str, Option<&str>)],
        stdin: Option<&[u8]>,
    ) -> CmdOutput {
        let mut full_args: Vec<&str> = Vec::with_capacity(shim.subcommand.len() + args.len());
        full_args.extend_from_slice(shim.subcommand);
        full_args.extend_from_slice(args);

        let mut envs = clean_hermetic_envs();
        if shim.needs_shim_dir {
            envs.push(("LOOM_SHIM_DIR", Some(&self.plugin_bin_dir)));
        }
        if shim.needs_bash_ver {
            envs.push(("LOOM_DOCTOR_BASH_VERSION", Some(&self.bash_ver)));
        }
        if shim.needs_validate_dir {
            envs.push(("LOOM_VALIDATE_SCRIPT_DIR", Some(&self.scripts_dir)));
        }
        envs.extend_from_slice(extra_envs);
        common::run_loom(&full_args, cwd, &envs, stdin)
    }
}

#[test]
fn selected_bash_meets_floor_and_expected_version() {
    let bash = common::test_bash();
    assert!(
        bash.is_absolute(),
        "selected Bash must be absolute: {}",
        bash.display()
    );
    let meta = fs::metadata(&bash)
        .unwrap_or_else(|e| panic!("selected Bash missing ({}): {e}", bash.display()));
    assert!(
        meta.is_file() && (meta.permissions().mode() & 0o111 != 0),
        "selected Bash is not an executable regular file: {}",
        bash.display()
    );

    let bash_ver = selected_bash_version(&bash);
    let (major, minor) = parse_bash_major_minor(&bash_ver);
    assert!(
        (major, minor) >= (3, 2),
        "selected Bash {bash_ver} ({}) is below required 3.2",
        bash.display()
    );

    if let Ok(expected) = std::env::var("LOOM_EXPECTED_BASH_VERSION")
        && !expected.is_empty()
    {
        let re = Regex::new(&expected).unwrap_or_else(|e| {
            panic!("invalid LOOM_EXPECTED_BASH_VERSION regex {expected:?}: {e}")
        });
        assert!(
            re.is_match(&bash_ver),
            "selected Bash version {bash_ver:?} does not match LOOM_EXPECTED_BASH_VERSION {expected:?}"
        );
    }

    let tmp = TempDir::new("loom-bash-child");
    let bash_dir = setup_bash_wrapper_dir(tmp.path());
    let path_val = clean_path_without_loom(&[&bash_dir]);
    let child_fixture = tmp.path().join("runtime-child");
    common::write_executable(
        &child_fixture,
        "#!/usr/bin/env bash\nprintf 'executable-child BASH_VERSION=%s\\n' \"$BASH_VERSION\"\n",
    );
    let child_out = common::run_cmd(
        &child_fixture,
        &[],
        None,
        &[("PATH", Some(&path_val))],
        None,
    );
    assert_eq!(
        child_out.status, 0,
        "runtime-child failed: {}",
        child_out.combined
    );
    assert_eq!(
        child_out.trimmed_stdout(),
        format!("executable-child BASH_VERSION={bash_ver}")
    );
}

#[test]
fn all_thin_shims_pass_bash_n_syntax_under_selected_bash() {
    let root = common::repo_root();
    let bash = common::test_bash();

    let mut discovered = BTreeSet::new();
    for entry in fs::read_dir(root.join("plugins/loom/bin")).expect("read_dir plugins/loom/bin") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if path.is_file() && !name_str.ends_with(".bats") {
            discovered.insert(format!("plugins/loom/bin/{name_str}"));
        }
    }
    for entry in fs::read_dir(root.join("plugins/loom/hooks")).expect("read_dir plugins/loom/hooks")
    {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if path.is_file() && name_str.ends_with(".sh") {
            discovered.insert(format!("plugins/loom/hooks/{name_str}"));
        }
    }
    let val_script = root.join("scripts/validate-repository");
    assert!(val_script.is_file(), "scripts/validate-repository missing");
    discovered.insert("scripts/validate-repository".to_string());

    let expected: BTreeSet<String> = ALL_SHIMS.iter().map(|s| s.rel_path.to_string()).collect();
    assert_eq!(
        discovered, expected,
        "discovered shim scripts must match ALL_SHIMS exactly"
    );

    let mut all_paths = Vec::with_capacity(ALL_SHIMS.len());
    for shim in ALL_SHIMS {
        let full = root.join(shim.rel_path);
        let meta =
            fs::metadata(&full).unwrap_or_else(|e| panic!("cannot stat {}: {e}", full.display()));
        assert!(
            meta.is_file() && (meta.permissions().mode() & 0o111 != 0),
            "shim is not executable regular file: {}",
            full.display()
        );
        let content = fs::read_to_string(&full)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", full.display()));
        let first_line = content.lines().next().unwrap_or("");
        assert_eq!(
            first_line, "#!/usr/bin/env bash",
            "unexpected shebang in {}",
            shim.rel_path
        );

        let full_str = full.to_string_lossy().into_owned();
        let res = common::run_cmd(&bash, &["-n", &full_str], None, &[], None);
        assert_eq!(
            res.status, 0,
            "bash -n failed on {}: {}",
            shim.rel_path, res.combined
        );
        assert!(
            res.stderr.is_empty(),
            "unexpected stderr from bash -n on {}: {}",
            shim.rel_path,
            res.stderr
        );
        all_paths.push(full_str);
    }

    let mut batch_args = Vec::with_capacity(all_paths.len() + 1);
    batch_args.push("-n");
    for p in &all_paths {
        batch_args.push(p.as_str());
    }
    let batch = common::run_cmd(&bash, &batch_args, None, &[], None);
    assert_eq!(batch.status, 0, "batch bash -n failed: {}", batch.combined);
}

#[test]
fn all_shims_match_direct_loom_dispatch_with_loom_bin() {
    let root = common::repo_root();
    let ctx = ShimEnvCtx::from_root(&root);
    let plugin_root_s = root.join("plugins/loom").to_string_lossy().into_owned();
    let root_s = root.to_string_lossy().into_owned();

    let tmp = TempDir::new("loom-shim-dispatch");
    let repo_dir = tmp.path().join("repo");
    fs::create_dir_all(&repo_dir).expect("mkdir repo");
    common::init_seeded_repo(&repo_dir);

    let sample_md = tmp.path().join("sample.md");
    common::write_file(
        &sample_md,
        "---\nid: s1\nstatus: draft\n---\n# Title\n\n## Decision\n\nKeep it minimal.\n",
    );
    let sample_md_s = sample_md.to_string_lossy().into_owned();

    // 1. Usage / baseline parity for every one of the 17 shims.
    for shim in ALL_SHIMS {
        let envs = clean_hermetic_envs();
        let abs = root.join(shim.rel_path);
        let shim_out =
            common::run_shim_abs(&abs, shim.usage_args, Some(&repo_dir), &envs, Some(b""));
        let direct_out = ctx.run_direct(shim, shim.usage_args, Some(&repo_dir), &envs, Some(b""));
        assert_parity(shim.rel_path, &shim_out, &direct_out);
    }

    // 2. Functional subcommand parity & schema validation across shims.
    let envs = clean_hermetic_envs();

    // loom profile policy
    let s_loom = common::run_shim(
        "plugins/loom/bin/loom",
        &["profile", "policy", "light"],
        Some(&repo_dir),
        &envs,
        None,
    );
    let d_loom = common::run_loom(
        &["profile", "policy", "light"],
        Some(&repo_dir),
        &envs,
        None,
    );
    assert_eq!(s_loom.status, 0);
    assert_parity("loom profile policy", &s_loom, &d_loom);

    // loom-coord list-claims
    let s_coord = common::run_shim(
        "plugins/loom/bin/loom-coord",
        &["list-claims"],
        Some(&repo_dir),
        &envs,
        None,
    );
    let d_coord = common::run_loom(&["coord", "list-claims"], Some(&repo_dir), &envs, None);
    assert_parity("loom-coord list-claims", &s_coord, &d_coord);

    // loom-decide skeleton-doc
    let s_decide = common::run_shim(
        "plugins/loom/bin/loom-decide",
        &["skeleton-doc", &sample_md_s],
        Some(&repo_dir),
        &envs,
        None,
    );
    let d_decide = common::run_loom(
        &["decide", "skeleton-doc", &sample_md_s],
        Some(&repo_dir),
        &envs,
        None,
    );
    assert_eq!(s_decide.status, 0);
    assert_parity("loom-decide skeleton-doc", &s_decide, &d_decide);

    // loom-doctor --json + schema validation
    let mut doc_envs = clean_hermetic_envs();
    doc_envs.push(("LOOM_DOCTOR_BASH_VERSION", Some(&ctx.bash_ver)));
    let s_doc = common::run_shim(
        "plugins/loom/bin/loom-doctor",
        &["--json"],
        Some(&repo_dir),
        &doc_envs,
        None,
    );
    let mut doc_direct_envs = doc_envs.clone();
    doc_direct_envs.push(("LOOM_SHIM_DIR", Some(&ctx.plugin_bin_dir)));
    let d_doc = common::run_loom(
        &["doctor", "--json"],
        Some(&repo_dir),
        &doc_direct_envs,
        None,
    );
    assert_parity("loom-doctor --json", &s_doc, &d_doc);
    let doc_json = s_doc.json();
    common::validate_json_schema(
        &root.join("plugins/loom/schemas/loom-doctor-report-v1.schema.json"),
        &doc_json,
    )
    .unwrap_or_else(|e| panic!("doctor JSON schema validation failed: {e:?}"));

    // loom-eval-workspace unknown subcommand
    let s_eval = common::run_shim(
        "plugins/loom/bin/loom-eval-workspace",
        &["no-such-sub"],
        Some(&repo_dir),
        &envs,
        None,
    );
    let d_eval = common::run_loom(
        &["eval-workspace", "no-such-sub"],
        Some(&repo_dir),
        &envs,
        None,
    );
    assert_eq!(s_eval.status, 1);
    assert_parity("loom-eval-workspace unknown", &s_eval, &d_eval);

    // loom-host-hc & loom-host-orca validation parity
    let s_hc = common::run_shim(
        "plugins/loom/bin/loom-host-hc",
        &["wait", "-bad"],
        Some(&repo_dir),
        &envs,
        None,
    );
    let d_hc = common::run_loom(&["host-hc", "wait", "-bad"], Some(&repo_dir), &envs, None);
    assert_eq!(s_hc.status, 2);
    assert_parity("loom-host-hc wait -bad", &s_hc, &d_hc);

    let s_orca = common::run_shim(
        "plugins/loom/bin/loom-host-orca",
        &["wait", "-bad"],
        Some(&repo_dir),
        &envs,
        None,
    );
    let d_orca = common::run_loom(&["host-orca", "wait", "-bad"], Some(&repo_dir), &envs, None);
    assert_eq!(s_orca.status, 2);
    assert_parity("loom-host-orca wait -bad", &s_orca, &d_orca);

    // loom-launch-role claude researcher + schema validation
    let s_lr = common::run_shim(
        "plugins/loom/bin/loom-launch-role",
        &["claude", "researcher"],
        Some(&repo_dir),
        &envs,
        None,
    );
    let mut lr_direct_envs = envs.clone();
    lr_direct_envs.push(("LOOM_SHIM_DIR", Some(&ctx.plugin_bin_dir)));
    let d_lr = common::run_loom(
        &["launch-role", "claude", "researcher"],
        Some(&repo_dir),
        &lr_direct_envs,
        None,
    );
    assert_eq!(s_lr.status, 0, "loom-launch-role failed: {}", s_lr.combined);
    assert_eq!(d_lr.status, 0, "loom launch-role failed: {}", d_lr.combined);
    let mut s_lr_json = s_lr.json();
    let mut d_lr_json = d_lr.json();
    common::validate_json_schema(
        &root.join("plugins/loom/schemas/loom-role-launch-v1.schema.json"),
        &s_lr_json,
    )
    .unwrap_or_else(|e| panic!("launch-role JSON schema validation failed: {e:?}"));
    // coldId is random per invocation; assert both are non-empty then normalize for deep equality.
    assert!(
        s_lr_json
            .get("coldId")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    );
    assert!(
        d_lr_json
            .get("coldId")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    );
    s_lr_json["coldId"] = Value::String("normalized".to_string());
    d_lr_json["coldId"] = Value::String("normalized".to_string());
    assert_eq!(s_lr_json, d_lr_json);

    // loom-profile policy
    let s_prof = common::run_shim(
        "plugins/loom/bin/loom-profile",
        &["policy", "standard"],
        Some(&repo_dir),
        &envs,
        None,
    );
    let d_prof = common::run_loom(
        &["profile", "policy", "standard"],
        Some(&repo_dir),
        &envs,
        None,
    );
    assert_eq!(s_prof.status, 0);
    assert_parity("loom-profile policy", &s_prof, &d_prof);

    // loom-resolve-helper claude loom-doctor
    let mut rh_envs = clean_hermetic_envs();
    rh_envs.push(("CLAUDE_PLUGIN_ROOT", Some(&plugin_root_s)));
    let s_rh = common::run_shim(
        "plugins/loom/bin/loom-resolve-helper",
        &["claude", "loom-doctor"],
        Some(&repo_dir),
        &rh_envs,
        None,
    );
    let d_rh = common::run_loom(
        &["resolve-helper", "claude", "loom-doctor"],
        Some(&repo_dir),
        &rh_envs,
        None,
    );
    assert_eq!(
        s_rh.status, 0,
        "loom-resolve-helper failed: {}",
        s_rh.combined
    );
    assert_parity("loom-resolve-helper", &s_rh, &d_rh);
    assert_eq!(
        s_rh.trimmed_stdout(),
        root.join("plugins/loom/bin/loom-doctor").to_string_lossy()
    );

    // loom-review unknown subcommand
    let s_rev = common::run_shim(
        "plugins/loom/bin/loom-review",
        &["no-such-sub"],
        Some(&repo_dir),
        &envs,
        None,
    );
    let d_rev = common::run_loom(&["review", "no-such-sub"], Some(&repo_dir), &envs, None);
    assert_eq!(s_rev.status, 1);
    assert_parity("loom-review unknown", &s_rev, &d_rev);

    // loom-verify-identity unborn
    let s_vid = common::run_shim(
        "plugins/loom/bin/loom-verify-identity",
        &["unborn"],
        Some(&repo_dir),
        &envs,
        None,
    );
    let d_vid = common::run_loom(&["verify-identity", "unborn"], Some(&repo_dir), &envs, None);
    assert_eq!(s_vid.status, 0);
    assert_parity("loom-verify-identity unborn", &s_vid, &d_vid);

    // Hooks (Codex + Claude modes)
    let mut codex_envs = clean_hermetic_envs();
    codex_envs.push(("PLUGIN_ROOT", Some(&plugin_root_s)));
    let mut claude_envs = clean_hermetic_envs();
    claude_envs.push(("CLAUDE_PLUGIN_ROOT", Some(&plugin_root_s)));
    claude_envs.push(("LOOM_ROLE", Some("developer")));

    let author_payload = br#"{"tool_input":{"command":"git commit --author='X <x@y>' -m hi"}}"#;
    let s_git_codex = common::run_shim(
        "plugins/loom/hooks/git-identity-guard.sh",
        &[],
        Some(&repo_dir),
        &codex_envs,
        Some(author_payload),
    );
    let d_git_codex = common::run_loom(
        &["hook", "git-identity-guard"],
        Some(&repo_dir),
        &codex_envs,
        Some(author_payload),
    );
    assert_eq!(s_git_codex.status, 0);
    assert!(s_git_codex.stdout.contains("permissionDecision"));
    assert_parity("git-identity-guard codex", &s_git_codex, &d_git_codex);

    let hc_payload = br#"{"tool_input":{"command":"hc run --bg t1"}}"#;
    let s_role_claude = common::run_shim(
        "plugins/loom/hooks/role-governance-guard.sh",
        &[],
        Some(&repo_dir),
        &claude_envs,
        Some(hc_payload),
    );
    let d_role_claude = common::run_loom(
        &["hook", "role-governance-guard"],
        Some(&repo_dir),
        &claude_envs,
        Some(hc_payload),
    );
    assert_eq!(s_role_claude.status, 2);
    assert_parity(
        "role-governance-guard claude",
        &s_role_claude,
        &d_role_claude,
    );

    let precompact_payload = br#"{"trigger":"auto","session_id":"s1"}"#;
    let s_pc = common::run_shim(
        "plugins/loom/hooks/precompact-write-ahead-backstop.sh",
        &[],
        Some(&repo_dir),
        &claude_envs,
        Some(precompact_payload),
    );
    let d_pc = common::run_loom(
        &["hook", "precompact-write-ahead-backstop"],
        Some(&repo_dir),
        &claude_envs,
        Some(precompact_payload),
    );
    assert_eq!(s_pc.status, 0);
    assert_parity("precompact claude", &s_pc, &d_pc);

    // scripts/validate-repository usage & --metadata
    let s_val_usage = common::run_shim("scripts/validate-repository", &[], None, &envs, None);
    let d_val_usage = common::run_loom(&["validate"], None, &envs, None);
    assert_eq!(s_val_usage.status, 2);
    assert!(
        s_val_usage.stderr.contains("--root PATH")
            && s_val_usage.stderr.contains("(--metadata|--links|--all)"),
        "validate usage missing required flags:\n{}",
        s_val_usage.stderr
    );
    assert_parity("validate usage", &s_val_usage, &d_val_usage);

    let s_val_meta = common::run_shim(
        "scripts/validate-repository",
        &["--root", &root_s, "--metadata"],
        None,
        &envs,
        None,
    );
    let d_val_meta = common::run_loom(
        &["validate", "--root", &root_s, "--metadata"],
        None,
        &envs,
        None,
    );
    assert_eq!(
        s_val_meta.status, 0,
        "validate failed: {}",
        s_val_meta.combined
    );
    assert_parity("validate --metadata", &s_val_meta, &d_val_meta);
}

#[test]
fn all_shims_resolve_through_symlinks_in_tempdir() {
    let root = common::repo_root();
    let ctx = ShimEnvCtx::from_root(&root);
    let plugin_root_s = root.join("plugins/loom").to_string_lossy().into_owned();
    let loom_bin_s = common::loom_bin().to_string_lossy().into_owned();

    let tmp = TempDir::new("loom-shim-symlinks");
    let links_dir = tmp.path().join("links");
    let hop_dir = tmp.path().join("hop");
    fs::create_dir_all(&links_dir).expect("mkdir links");
    fs::create_dir_all(&hop_dir).expect("mkdir hop");
    let bash_dir = setup_bash_wrapper_dir(tmp.path());
    let path_val = clean_path_without_loom(&[&bash_dir]);

    let repo_dir = tmp.path().join("repo");
    fs::create_dir_all(&repo_dir).expect("mkdir repo");
    common::init_seeded_repo(&repo_dir);

    for shim in ALL_SHIMS {
        let target = root.join(shim.rel_path);
        let first_hop = links_dir.join(shim.name);
        let second_hop = hop_dir.join(shim.name);
        symlink(&target, &first_hop).expect("create first symlink hop");
        symlink(format!("../links/{}", shim.name), &second_hop)
            .expect("create relative second hop");

        let mut envs = clean_hermetic_envs();
        envs.push(("PATH", Some(&path_val)));
        envs.push(("LOOM_BIN", Some(&loom_bin_s)));

        let direct_out = ctx.run_direct(shim, shim.usage_args, Some(&repo_dir), &envs, Some(b""));

        let bash_link_out = common::run_shim_abs(
            &second_hop,
            shim.usage_args,
            Some(&repo_dir),
            &envs,
            Some(b""),
        );
        assert_parity(
            &format!("symlink-bash {}", shim.name),
            &bash_link_out,
            &direct_out,
        );

        let exec_link_out = common::run_cmd(
            &second_hop,
            shim.usage_args,
            Some(&repo_dir),
            &envs,
            Some(b""),
        );
        assert_parity(
            &format!("symlink-exec {}", shim.name),
            &exec_link_out,
            &direct_out,
        );
    }

    // Prove _self_dir dereferenced through the symlink rather than stopping at tmp/hop:
    // validate-repository --metadata without --root from non-git `tmp` succeeds only if
    // LOOM_VALIDATE_SCRIPT_DIR resolved to `<repo_root>/scripts`.
    let mut val_envs = clean_hermetic_envs();
    val_envs.push(("PATH", Some(&path_val)));
    val_envs.push(("LOOM_BIN", Some(&loom_bin_s)));
    let val_link_out = common::run_cmd(
        &hop_dir.join("validate-repository"),
        &["--metadata"],
        Some(tmp.path()),
        &val_envs,
        None,
    );
    assert_eq!(
        val_link_out.status, 0,
        "symlinked validate-repository failed to resolve repo root via _self_dir:\n{}",
        val_link_out.combined
    );

    let mut rh_envs = clean_hermetic_envs();
    rh_envs.push(("PATH", Some(&path_val)));
    rh_envs.push(("LOOM_BIN", Some(&loom_bin_s)));
    rh_envs.push(("CLAUDE_PLUGIN_ROOT", Some(&plugin_root_s)));
    let rh_link_out = common::run_cmd(
        &hop_dir.join("loom-resolve-helper"),
        &["claude", "loom-doctor"],
        Some(tmp.path()),
        &rh_envs,
        None,
    );
    assert_eq!(
        rh_link_out.status, 0,
        "symlinked loom-resolve-helper failed:\n{}",
        rh_link_out.combined
    );
    assert_eq!(
        rh_link_out.trimmed_stdout(),
        root.join("plugins/loom/bin/loom-doctor").to_string_lossy()
    );
}

#[test]
fn all_shims_discover_loom_on_path_in_copied_root_without_target() {
    let tmp = TempDir::new("loom-shim-path-lookup");
    let copied_root = tmp.path().join("copied");
    copy_shim_workspace(&copied_root);
    assert!(!copied_root.join("target").exists());

    let blank_home = tmp.path().join("blank-home");
    fs::create_dir_all(&blank_home).expect("mkdir blank-home");
    let home_s = blank_home.to_string_lossy().into_owned();

    let decoy_bin = tmp.path().join("decoy-bin");
    common::write_executable(
        &decoy_bin.join("loom"),
        "#!/usr/bin/env bash\necho DECOY_INVOKED >&2\nexit 99\n",
    );

    let real_bin = tmp.path().join("real-bin");
    fs::create_dir_all(&real_bin).expect("mkdir real-bin");
    symlink(common::loom_bin(), real_bin.join("loom")).expect("symlink real loom binary");

    let bash_dir = setup_bash_wrapper_dir(tmp.path());
    let shim_bin_dir = copied_root.join("plugins/loom/bin");
    let path_val = clean_path_without_loom(&[&bash_dir, &shim_bin_dir, &decoy_bin, &real_bin]);

    let sym_dir = tmp.path().join("sym");
    fs::create_dir_all(&sym_dir).expect("mkdir sym");

    let repo_dir = tmp.path().join("repo");
    fs::create_dir_all(&repo_dir).expect("mkdir repo");
    common::init_seeded_repo(&repo_dir);

    let ctx = ShimEnvCtx::from_root(&copied_root);
    let copied_plugin_s = copied_root
        .join("plugins/loom")
        .to_string_lossy()
        .into_owned();

    for shim in ALL_SHIMS {
        let copied_shim = copied_root.join(shim.rel_path);
        let sym_shim = sym_dir.join(shim.name);
        symlink(&copied_shim, &sym_shim).expect("symlink to copied shim");

        let mut envs = clean_hermetic_envs();
        envs.push(("LOOM_BIN", None));
        envs.push(("HOME", Some(&home_s)));
        envs.push(("PATH", Some(&path_val)));

        let direct_out = ctx.run_direct(shim, shim.usage_args, Some(&repo_dir), &envs, Some(b""));

        let copied_out = common::run_cmd(
            &copied_shim,
            shim.usage_args,
            Some(&repo_dir),
            &envs,
            Some(b""),
        );
        assert_parity(
            &format!("path-lookup copied {}", shim.name),
            &copied_out,
            &direct_out,
        );

        let sym_out = common::run_cmd(
            &sym_shim,
            shim.usage_args,
            Some(&repo_dir),
            &envs,
            Some(b""),
        );
        assert_parity(
            &format!("path-lookup symlink {}", shim.name),
            &sym_out,
            &direct_out,
        );
    }

    // Verify LOOM_SHIM_DIR resolved to copied_root, not original repo_root.
    let mut rh_envs = clean_hermetic_envs();
    rh_envs.push(("LOOM_BIN", None));
    rh_envs.push(("HOME", Some(&home_s)));
    rh_envs.push(("PATH", Some(&path_val)));
    rh_envs.push(("CLAUDE_PLUGIN_ROOT", Some(&copied_plugin_s)));
    let rh_out = common::run_cmd(
        &sym_dir.join("loom-resolve-helper"),
        &["claude", "loom-doctor"],
        Some(&repo_dir),
        &rh_envs,
        None,
    );
    assert_eq!(
        rh_out.status, 0,
        "resolve-helper failed:\n{}",
        rh_out.combined
    );
    assert_eq!(
        rh_out.trimmed_stdout(),
        copied_root
            .join("plugins/loom/bin/loom-doctor")
            .to_string_lossy()
    );
}

#[test]
fn relative_path_invocation_refused_on_launch_role_and_land() {
    let root = common::repo_root();
    let bash = common::test_bash();
    let loom_bin_s = common::loom_bin().to_string_lossy().into_owned();

    let tmp = TempDir::new("loom-rel-refusal");
    let bash_dir = setup_bash_wrapper_dir(tmp.path());
    let path_val = clean_path_without_loom(&[&bash_dir]);

    let mut envs = clean_hermetic_envs();
    envs.push(("LOOM_BIN", Some(&loom_bin_s)));
    envs.push(("PATH", Some(&path_val)));

    // 1. Direct relative paths via bash and via executable invocation from repo_root.
    for rel_prog in [
        "plugins/loom/bin/loom-launch-role",
        "./plugins/loom/bin/loom-launch-role",
    ] {
        let out_bash = common::run_cmd(
            &bash,
            &[rel_prog, "codex", "researcher"],
            Some(&root),
            &envs,
            None,
        );
        assert_eq!(
            out_bash.status, 2,
            "expected exit 2 for bash {rel_prog}:\n{}",
            out_bash.combined
        );
        assert!(
            out_bash.stderr.contains("must be invoked by absolute path"),
            "expected absolute-path refusal for bash {rel_prog}:\n{}",
            out_bash.stderr
        );

        let out_exec = common::run_cmd(
            Path::new(rel_prog),
            &["codex", "researcher"],
            Some(&root),
            &envs,
            None,
        );
        assert_eq!(
            out_exec.status, 2,
            "expected exit 2 for exec {rel_prog}:\n{}",
            out_exec.combined
        );
        assert!(
            out_exec.stderr.contains("must be invoked by absolute path"),
            "expected absolute-path refusal for exec {rel_prog}:\n{}",
            out_exec.stderr
        );
    }

    for rel_prog in ["plugins/loom/bin/loom-land", "./plugins/loom/bin/loom-land"] {
        let out_bash = common::run_cmd(&bash, &[rel_prog], Some(&root), &envs, None);
        assert_eq!(
            out_bash.status, 1,
            "expected exit 1 for bash {rel_prog}:\n{}",
            out_bash.combined
        );
        assert!(
            out_bash.stderr.contains("must be invoked by absolute path"),
            "expected absolute-path refusal for bash {rel_prog}:\n{}",
            out_bash.stderr
        );

        let out_exec = common::run_cmd(Path::new(rel_prog), &[], Some(&root), &envs, None);
        assert_eq!(
            out_exec.status, 1,
            "expected exit 1 for exec {rel_prog}:\n{}",
            out_exec.combined
        );
        assert!(
            out_exec.stderr.contains("must be invoked by absolute path"),
            "expected absolute-path refusal for exec {rel_prog}:\n{}",
            out_exec.stderr
        );
    }

    // Also verify loom-decide refuses relative invocation.
    let out_decide = common::run_cmd(
        &bash,
        &["./plugins/loom/bin/loom-decide"],
        Some(&root),
        &envs,
        None,
    );
    assert_eq!(out_decide.status, 2);
    assert!(
        out_decide
            .stderr
            .contains("must be invoked by absolute path"),
        "expected absolute-path refusal for loom-decide:\n{}",
        out_decide.stderr
    );

    // 2. Relative symlink in a TempDir pointing to the shims.
    symlink(
        root.join("plugins/loom/bin/loom-launch-role"),
        tmp.path().join("rel-launch-role"),
    )
    .expect("symlink rel-launch-role");
    symlink(
        root.join("plugins/loom/bin/loom-land"),
        tmp.path().join("rel-land"),
    )
    .expect("symlink rel-land");

    let sym_lr = common::run_cmd(
        &bash,
        &["./rel-launch-role", "codex", "researcher"],
        Some(tmp.path()),
        &envs,
        None,
    );
    assert_eq!(sym_lr.status, 2);
    assert!(
        sym_lr.stderr.contains("must be invoked by absolute path"),
        "expected refusal for ./rel-launch-role:\n{}",
        sym_lr.stderr
    );

    let sym_land = common::run_cmd(&bash, &["./rel-land"], Some(tmp.path()), &envs, None);
    assert_eq!(sym_land.status, 1);
    assert!(
        sym_land.stderr.contains("must be invoked by absolute path"),
        "expected refusal for ./rel-land:\n{}",
        sym_land.stderr
    );

    // 3. Contrast: absolute path passes the invocation check.
    let abs_lr = common::run_shim(
        "plugins/loom/bin/loom-launch-role",
        &["claude", "researcher"],
        Some(&root),
        &envs,
        None,
    );
    assert_eq!(
        abs_lr.status, 0,
        "absolute loom-launch-role failed: {}",
        abs_lr.combined
    );

    let abs_land = common::run_shim(
        "plugins/loom/bin/loom-land",
        &["--bogus-flag"],
        Some(&root),
        &envs,
        None,
    );
    assert!(!abs_land.stderr.contains("must be invoked by absolute path"));
}

#[test]
fn all_shims_fail_closed_when_native_binary_is_missing() {
    let tmp = TempDir::new("loom-missing-bin");
    let copied_root = tmp.path().join("copied");
    copy_shim_workspace(&copied_root);
    assert!(!copied_root.join("target").exists());

    let blank_home = tmp.path().join("blank-home");
    fs::create_dir_all(&blank_home).expect("mkdir blank-home");
    let home_s = blank_home.to_string_lossy().into_owned();

    let decoy_bin = tmp.path().join("decoy-bin");
    let decoy_loom = decoy_bin.join("loom");
    common::write_executable(
        &decoy_loom,
        "#!/usr/bin/env bash\necho DECOY_INVOKED >&2\nexit 99\n",
    );
    let decoy_loom_s = decoy_loom.to_string_lossy().into_owned();

    assert!(
        !Path::new("/usr/bin/loom").exists() && !Path::new("/bin/loom").exists(),
        "unexpected system /usr/bin/loom or /bin/loom interferes with missing-binary test"
    );

    let shim_bin_dir = copied_root.join("plugins/loom/bin");
    let path_no_loom = format!(
        "{}:{}:/usr/bin:/bin",
        shim_bin_dir.display(),
        decoy_bin.display()
    );
    let bash = common::test_bash();
    let missing_path = tmp.path().join("nonexistent-loom");
    let missing_path_s = missing_path.to_string_lossy().into_owned();

    for (label, loom_bin_env) in [
        ("unset", None),
        ("empty", Some("")),
        ("decoy-shebang", Some(decoy_loom_s.as_str())),
        ("nonexistent", Some(missing_path_s.as_str())),
    ] {
        for shim in ALL_SHIMS {
            let copied_shim = copied_root.join(shim.rel_path);
            let copied_shim_s = copied_shim.to_string_lossy().into_owned();
            let mut envs = clean_hermetic_envs();
            envs.push(("LOOM_BIN", loom_bin_env));
            envs.push(("HOME", Some(&home_s)));
            envs.push(("PATH", Some(&path_no_loom)));

            let out = common::run_cmd(&bash, &[&copied_shim_s], Some(tmp.path()), &envs, Some(b""));
            assert_eq!(
                out.status, shim.missing_exit,
                "missing-binary ({label}) on {}: expected exit {}, got {}:\n{}",
                shim.rel_path, shim.missing_exit, out.status, out.combined
            );
            assert!(
                out.stderr.contains(shim.missing_stderr),
                "missing-binary ({label}) on {}: expected stderr containing {:?}, got:\n{}",
                shim.rel_path,
                shim.missing_stderr,
                out.stderr
            );
            assert!(
                out.stdout.is_empty(),
                "missing-binary ({label}) on {}: expected empty stdout, got:\n{}",
                shim.rel_path,
                out.stdout
            );
        }
    }
}
