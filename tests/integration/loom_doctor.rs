use crate::common;

use serde_json::Value;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

const IDS: &str = "host_and_os required_tools git_identity repo_cleanliness init_mode coordination review_protocol eval_protocol client_adapter hook_trust egress_sandbox";

fn sh_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn find_real_tool(name: &str) -> String {
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(name);
        if let Ok(meta) = fs::metadata(&cand)
            && meta.is_file()
            && (meta.permissions().mode() & 0o111 != 0)
        {
            return cand.to_string_lossy().into_owned();
        }
    }
    panic!("required host tool `{name}` not found in PATH");
}

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_secs()
}

struct DoctorEnv {
    work: common::TempDir,
    plugin: PathBuf,
    repo: PathBuf,
    stub_dir: PathBuf,
    home_dir: PathBuf,
    gitconfig: PathBuf,
    real_git: String,
}

fn cached_test_bash_version() -> &'static str {
    static BASH_VER: OnceLock<String> = OnceLock::new();
    BASH_VER.get_or_init(|| {
        let bash = common::test_bash();
        let out = common::run_cmd(
            &bash,
            &["-c", "printf %s \"$BASH_VERSION\""],
            None,
            &[],
            None,
        );
        assert_eq!(
            out.status, 0,
            "failed querying test bash version: {}",
            out.combined
        );
        out.stdout
    })
}

struct DoctorTemplate {
    tpl: common::InMemoryTemplate,
    real_git: String,
    uname_body: String,
}

impl DoctorEnv {
    fn build_template() -> DoctorTemplate {
        let work = common::TempDir::new("tpl-loom-doctor");
        let plugin = work.path().join("plugin");
        let plugin_bin = plugin.join("bin");
        let plugin_finders = plugin.join("finders");
        let stub_dir = work.path().join("stub");
        let home_dir = work.path().join("home");
        let repo = work.path().join("repo");
        let gitconfig = work.path().join("gitconfig");

        fs::create_dir_all(&plugin_bin).expect("mkdir plugin/bin");
        fs::create_dir_all(&plugin_finders).expect("mkdir plugin/finders");
        fs::create_dir_all(&stub_dir).expect("mkdir stub");
        fs::create_dir_all(&home_dir).expect("mkdir home");
        fs::create_dir_all(&repo).expect("mkdir repo");

        let real_git = find_real_tool("git");
        let real_uname = find_real_tool("uname");

        let src_bin = common::repo_root().join("plugins/loom/bin");
        for bin_name in ["loom-doctor", "loom"] {
            let src = src_bin.join(bin_name);
            let dst = plugin_bin.join(bin_name);
            fs::copy(&src, &dst)
                .unwrap_or_else(|e| panic!("failed to copy {}: {e}", src.display()));
            let mut perms = fs::metadata(&dst).expect("stat copied shim").permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&dst, perms).expect("chmod copied shim");
        }

        common::write_executable(
            &plugin_bin.join("loom-review"),
            "#!/usr/bin/env bash\nexit 0\n",
        );
        common::write_executable(
            &plugin_bin.join("loom-eval-workspace"),
            "#!/usr/bin/env bash\nexit 0\n",
        );
        for f in ["correctness", "tests", "security"] {
            common::write_file(
                &plugin_finders.join(format!("review-{f}-v1.md")),
                "finder\n",
            );
        }

        common::write_file(
            &gitconfig,
            "[user]\n\tname = Doctor Test\n\temail = doctor@example.com\n",
        );

        let env = Self {
            work,
            plugin,
            repo,
            stub_dir,
            home_dir,
            gitconfig,
            real_git: real_git.clone(),
        };

        let uname_body = format!(
            "case \"${{1:-}}\" in -s) echo \"${{FAKE_UNAME_S:-Darwin}}\";; -m) echo \"${{FAKE_UNAME_M:-arm64}}\";; -r) echo \"${{FAKE_UNAME_R:-23.0.0}}\";; *) exec {} \"$@\";; esac",
            sh_single_quote(&real_uname)
        );

        let init = common::git(&env.repo, &["init", "-q", "-b", "main", "."]);
        assert_eq!(init.status, 0, "git init failed: {}", init.combined);
        let gpg = common::git(&env.repo, &["config", "commit.gpgsign", "false"]);
        assert_eq!(gpg.status, 0, "git config gpgsign failed: {}", gpg.combined);

        common::write_file(&env.repo.join(".docs/spec/README.md"), "");
        for f in ["roadmap", "progress", "handoff"] {
            common::write_file(&env.repo.join(format!(".docs/status/{f}.md")), "");
        }
        env.commit_all("init");

        let tpl = common::InMemoryTemplate::capture(env.work.path());
        DoctorTemplate {
            tpl,
            real_git,
            uname_body,
        }
    }

    fn new() -> Self {
        static DOCTOR_ENV_TEMPLATE: OnceLock<DoctorTemplate> = OnceLock::new();
        let dt = DOCTOR_ENV_TEMPLATE.get_or_init(Self::build_template);

        let work = common::TempDir::from_template("loom-doctor", &dt.tpl);
        let plugin = work.path().join("plugin");
        let repo = work.path().join("repo");
        let stub_dir = work.path().join("stub");
        let home_dir = work.path().join("home");
        let gitconfig = work.path().join("gitconfig");

        let env = Self {
            work,
            plugin,
            repo,
            stub_dir,
            home_dir,
            gitconfig,
            real_git: dt.real_git.clone(),
        };
        env.stub("uname", &dt.uname_body);
        env
    }

    fn stub(&self, name: &str, body: &str) {
        common::write_cached_stub(&self.stub_dir.join(name), &format!("#!/bin/sh\n{body}\n"));
    }

    fn commit_all(&self, msg: &str) {
        let add = common::git(&self.repo, &["add", "-A"]);
        assert_eq!(add.status, 0, "git add failed: {}", add.combined);
        let commit = common::git_env(
            &self.repo,
            &["commit", "-q", "--allow-empty", "-m", msg],
            &[
                ("GIT_AUTHOR_NAME", Some("T")),
                ("GIT_AUTHOR_EMAIL", Some("t@example.com")),
                ("GIT_COMMITTER_NAME", Some("T")),
                ("GIT_COMMITTER_EMAIL", Some("t@example.com")),
            ],
        );
        assert_eq!(commit.status, 0, "git commit failed: {}", commit.combined);
    }

    fn run_shim_in(
        &self,
        bin_path: &Path,
        cwd: &Path,
        args: &[&str],
        extra_envs: &[(&str, Option<&str>)],
    ) -> common::CmdOutput {
        let home_str = self.home_dir.to_string_lossy().into_owned();
        let gitconfig_str = self.gitconfig.to_string_lossy().into_owned();
        let base_path = std::env::var("PATH").unwrap_or_default();
        let stubbed_path = if base_path.is_empty() {
            self.stub_dir.to_string_lossy().into_owned()
        } else {
            format!("{}:{base_path}", self.stub_dir.display())
        };

        let mut envs: Vec<(&str, Option<&str>)> = vec![
            ("HOME", Some(&home_str)),
            ("GIT_CONFIG_SYSTEM", Some("/dev/null")),
            ("GIT_CONFIG_NOSYSTEM", Some("1")),
            ("GIT_CONFIG_GLOBAL", Some(&gitconfig_str)),
            ("GIT_AUTHOR_NAME", None),
            ("GIT_AUTHOR_EMAIL", None),
            ("GIT_COMMITTER_NAME", None),
            ("GIT_COMMITTER_EMAIL", None),
            ("LOOM_LEASE_TTL", None),
            ("LOOM_DOCTOR_BASH_VERSION", None),
            ("LOOM_SHIM_DIR", None),
            ("FAKE_UNAME_S", None),
            ("FAKE_UNAME_M", None),
            ("FAKE_UNAME_R", None),
            ("PATH", Some(&stubbed_path)),
        ];
        envs.extend_from_slice(extra_envs);
        common::run_shim_abs(bin_path, args, Some(cwd), &envs, None)
    }

    fn run_loom_doctor(
        &self,
        args: &[&str],
        extra_envs: &[(&str, Option<&str>)],
    ) -> common::CmdOutput {
        let home_str = self.home_dir.to_string_lossy().into_owned();
        let gitconfig_str = self.gitconfig.to_string_lossy().into_owned();
        let plugin_bin_str = self.plugin.join("bin").to_string_lossy().into_owned();
        let base_path = std::env::var("PATH").unwrap_or_default();
        let stubbed_path = if base_path.is_empty() {
            self.stub_dir.to_string_lossy().into_owned()
        } else {
            format!("{}:{base_path}", self.stub_dir.display())
        };

        let mut envs: Vec<(&str, Option<&str>)> = vec![
            ("HOME", Some(&home_str)),
            ("GIT_CONFIG_SYSTEM", Some("/dev/null")),
            ("GIT_CONFIG_NOSYSTEM", Some("1")),
            ("GIT_CONFIG_GLOBAL", Some(&gitconfig_str)),
            ("GIT_AUTHOR_NAME", None),
            ("GIT_AUTHOR_EMAIL", None),
            ("GIT_COMMITTER_NAME", None),
            ("GIT_COMMITTER_EMAIL", None),
            ("LOOM_LEASE_TTL", None),
            ("LOOM_DOCTOR_BASH_VERSION", Some(cached_test_bash_version())),
            ("LOOM_SHIM_DIR", Some(&plugin_bin_str)),
            ("LOOM_INVOKED_AS", Some("loom-doctor")),
            ("FAKE_UNAME_S", None),
            ("FAKE_UNAME_M", None),
            ("FAKE_UNAME_R", None),
            ("PATH", Some(&stubbed_path)),
        ];
        envs.extend_from_slice(extra_envs);
        let mut full_args = Vec::with_capacity(args.len() + 1);
        full_args.push("doctor");
        full_args.extend_from_slice(args);
        common::run_loom(&full_args, Some(&self.repo), &envs, None)
    }

    fn doctor(&self, args: &[&str]) -> common::CmdOutput {
        self.run_loom_doctor(args, &[])
    }

    fn doctor_env(&self, args: &[&str], extra_envs: &[(&str, Option<&str>)]) -> common::CmdOutput {
        self.run_loom_doctor(args, extra_envs)
    }

    fn loom_cli(&self, args: &[&str]) -> common::CmdOutput {
        self.run_shim_in(&self.plugin.join("bin/loom"), &self.repo, args, &[])
    }

    fn write_git_blob_ref(&self, ref_name: &str, content: &[u8]) {
        let repo_str = self.repo.to_string_lossy().into_owned();
        let hash = common::run_cmd(
            Path::new("git"),
            &["-C", &repo_str, "hash-object", "-w", "--stdin"],
            None,
            &[
                ("GIT_CONFIG_GLOBAL", Some("/dev/null")),
                ("GIT_CONFIG_SYSTEM", Some("/dev/null")),
                ("GIT_CONFIG_NOSYSTEM", Some("1")),
            ],
            Some(content),
        );
        assert_eq!(hash.status, 0, "git hash-object failed: {}", hash.combined);
        let oid = hash.trimmed_stdout();
        let upd = common::git(&self.repo, &["update-ref", ref_name, oid]);
        assert_eq!(upd.status, 0, "git update-ref failed: {}", upd.combined);
    }

    fn set_schema(&self, value: &str) {
        self.write_git_blob_ref("refs/loom/schema", value.as_bytes());
    }

    fn set_claim(&self, slice: &str, blob_text: &str) {
        self.write_git_blob_ref(&format!("refs/loom/claims/{slice}"), blob_text.as_bytes());
    }
}

fn check_entry<'a>(report: &'a Value, id: &str) -> &'a Value {
    report["checks"]
        .as_array()
        .expect("checks array")
        .iter()
        .find(|c| c["id"] == id)
        .unwrap_or_else(|| panic!("missing check id `{id}` in report: {report}"))
}

fn check_field(out: &common::CmdOutput, id: &str, field: &str) -> String {
    let report = out.json();
    let entry = check_entry(&report, id);
    entry[field]
        .as_str()
        .unwrap_or_else(|| panic!("missing string field `{field}` for `{id}`: {entry}"))
        .to_string()
}

fn schema_path() -> PathBuf {
    common::repo_root().join("plugins/loom/schemas/loom-doctor-report-v1.schema.json")
}

// ---------------------------------------------------------------------------
// Output forms, pass baseline, unchecked labels
// ---------------------------------------------------------------------------

#[test]
fn clean_initialized_repo_human_report_passes_with_explicit_unchecked_labels() {
    let ctx = DoctorEnv::new();
    let out = ctx.doctor(&[]);
    assert_eq!(out.status, 0, "{}", out.combined);
    assert!(out.stdout.contains("[PASS] host_and_os:"), "{}", out.stdout);
    assert!(
        out.stdout.contains("[PASS] init_mode: mode=Initialized"),
        "{}",
        out.stdout
    );
    assert!(
        out.stdout
            .contains("[PASS] coordination: no coordination state"),
        "{}",
        out.stdout
    );
    assert!(
        out.stdout
            .contains("[UNCHECKED] client_adapter: unchecked:"),
        "{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("[UNCHECKED] hook_trust: unchecked:"),
        "{}",
        out.stdout
    );
    assert!(
        out.stdout
            .contains("[UNCHECKED] egress_sandbox: unchecked:"),
        "{}",
        out.stdout
    );
    assert!(out.stdout.contains("Result: pass"), "{}", out.stdout);
    assert!(!out.stdout.contains("[FAIL]"), "{}", out.stdout);
}

#[test]
fn json_report_lists_fixed_ids_in_order_and_unchecked_items_stay_unchecked() {
    let ctx = DoctorEnv::new();
    let out = ctx.doctor(&["--json"]);
    assert_eq!(out.status, 0, "{}", out.combined);
    let report = out.json();
    let ids: Vec<&str> = report["checks"]
        .as_array()
        .expect("checks array")
        .iter()
        .map(|c| c["id"].as_str().expect("id string"))
        .collect();
    assert_eq!(ids.join(" "), IDS);
    assert_eq!(report["schema"], "loom-doctor-report/v1");
    assert_eq!(report["result"], "pass");
    for id in ["client_adapter", "hook_trust", "egress_sandbox"] {
        assert_eq!(check_field(&out, id, "status"), "unchecked");
    }
}

#[test]
fn json_report_validates_against_doctor_report_schema() {
    let ctx = DoctorEnv::new();
    let out = ctx.doctor(&["--json"]);
    assert_eq!(out.status, 0, "{}", out.combined);
    let doc = out.json();
    if let Err(errs) = common::validate_json_schema(&schema_path(), &doc) {
        panic!("schema validation failed: {errs:?}");
    }
}

#[test]
fn schema_rejects_unexpected_properties_reordered_ids_and_unchecked_as_pass() {
    let ctx = DoctorEnv::new();
    let out = ctx.doctor(&["--json"]);
    assert_eq!(out.status, 0, "{}", out.combined);
    let base = out.json();
    let schema = schema_path();

    let mut bad1 = base.clone();
    bad1.as_object_mut()
        .expect("root obj")
        .insert("extra".to_string(), Value::from(1));
    assert!(
        common::validate_json_schema(&schema, &bad1).is_err(),
        "expected bad1 (.extra=1) to fail schema"
    );

    let mut bad2 = base.clone();
    bad2["checks"].as_array_mut().expect("checks").swap(0, 1);
    assert!(
        common::validate_json_schema(&schema, &bad2).is_err(),
        "expected bad2 (reordered ids) to fail schema"
    );

    let mut bad3 = base.clone();
    bad3["checks"][8]["status"] = Value::from("pass");
    assert!(
        common::validate_json_schema(&schema, &bad3).is_err(),
        "expected bad3 (unchecked item as pass) to fail schema"
    );

    let mut bad4 = base;
    bad4["checks"][0]
        .as_object_mut()
        .expect("check[0] obj")
        .insert("extra".to_string(), Value::from(1));
    assert!(
        common::validate_json_schema(&schema, &bad4).is_err(),
        "expected bad4 (checks[0].extra=1) to fail schema"
    );
}

#[test]
fn doctor_is_read_only_working_tree_and_refs_are_unchanged() {
    let ctx = DoctorEnv::new();
    ctx.set_schema("2");
    let before_refs = common::git(&ctx.repo, &["for-each-ref"]);
    assert_eq!(before_refs.status, 0, "{}", before_refs.combined);

    let human = ctx.doctor(&[]);
    assert_eq!(human.status, 0, "{}", human.combined);
    let json = ctx.doctor(&["--json"]);
    assert_eq!(json.status, 0, "{}", json.combined);

    let status = common::git(&ctx.repo, &["status", "--porcelain"]);
    assert!(status.stdout.is_empty(), "dirty tree: {}", status.stdout);
    let after_refs = common::git(&ctx.repo, &["for-each-ref"]);
    assert_eq!(after_refs.stdout, before_refs.stdout);
}

// ---------------------------------------------------------------------------
// Warnings and errors
// ---------------------------------------------------------------------------

#[test]
fn dirty_tree_is_a_warning_with_exit_0() {
    let ctx = DoctorEnv::new();
    common::write_file(&ctx.repo.join("untracked.txt"), "x\n");

    let human = ctx.doctor(&[]);
    assert_eq!(human.status, 0, "{}", human.combined);
    assert!(
        human.stdout.contains("[WARN] repo_cleanliness:"),
        "{}",
        human.stdout
    );
    assert!(human.stdout.contains("Result: warning"), "{}", human.stdout);

    let json = ctx.doctor(&["--json"]);
    assert_eq!(json.status, 0, "{}", json.combined);
    assert_eq!(check_field(&json, "repo_cleanliness", "status"), "warning");
    assert_eq!(json.json()["result"], "warning");
}

#[test]
fn unsupported_os_and_architecture_are_errors_exit_1() {
    let ctx = DoctorEnv::new();

    let human = ctx.doctor_env(
        &[],
        &[
            ("FAKE_UNAME_S", Some("Linux")),
            ("FAKE_UNAME_M", Some("aarch64")),
        ],
    );
    assert_eq!(human.status, 1, "{}", human.combined);
    assert!(
        human
            .stdout
            .contains("[FAIL] host_and_os: unsupported host"),
        "{}",
        human.stdout
    );

    let json = ctx.doctor_env(&["--json"], &[("FAKE_UNAME_S", Some("Plan9"))]);
    assert_eq!(json.status, 1, "{}", json.combined);
    assert_eq!(check_field(&json, "host_and_os", "status"), "error");
    assert_eq!(json.json()["result"], "error");
}

#[test]
fn supported_linux_x86_64_passes_and_macos_older_than_14_fails() {
    let ctx = DoctorEnv::new();

    let linux_out = ctx.doctor_env(
        &["--json"],
        &[
            ("FAKE_UNAME_S", Some("Linux")),
            ("FAKE_UNAME_M", Some("x86_64")),
            ("FAKE_UNAME_R", Some("6.5.0")),
        ],
    );
    assert_eq!(check_field(&linux_out, "host_and_os", "status"), "pass");

    let old_mac = ctx.doctor_env(&["--json"], &[("FAKE_UNAME_R", Some("22.6.0"))]);
    assert_eq!(old_mac.status, 1, "{}", old_mac.combined);
    assert_eq!(check_field(&old_mac, "host_and_os", "status"), "error");
}

#[test]
fn bash_below_3_2_is_an_error() {
    let ctx = DoctorEnv::new();
    let out = ctx.doctor_env(&["--json"], &[("LOOM_DOCTOR_BASH_VERSION", Some("3.1.17"))]);
    assert_eq!(out.status, 1, "{}", out.combined);
    assert_eq!(check_field(&out, "host_and_os", "status"), "error");
    assert!(
        check_field(&out, "host_and_os", "evidence").contains("3.1.17"),
        "{}",
        out.stdout
    );
}

#[test]
fn bash_below_3_2_also_errors_required_tools() {
    let ctx = DoctorEnv::new();
    let out = ctx.doctor_env(&["--json"], &[("LOOM_DOCTOR_BASH_VERSION", Some("3.1"))]);
    assert_eq!(out.status, 1, "{}", out.combined);
    assert_eq!(check_field(&out, "required_tools", "status"), "error");
    assert!(
        check_field(&out, "required_tools", "evidence").contains("bash>=3.2"),
        "{}",
        out.stdout
    );
}

#[test]
fn old_tool_versions_are_errors_naming_the_tool() {
    let ctx = DoctorEnv::new();
    ctx.stub("jq", "echo jq-1.5");
    let out = ctx.doctor(&["--json"]);
    assert_eq!(out.status, 1, "{}", out.combined);
    assert_eq!(check_field(&out, "required_tools", "status"), "error");
    assert!(
        check_field(&out, "required_tools", "evidence").contains("jq>=1.6"),
        "{}",
        out.stdout
    );
}

#[test]
fn old_git_is_reported_and_node_is_not_required() {
    let ctx = DoctorEnv::new();
    ctx.stub("node", "exit 127");

    let no_node_out = ctx.doctor(&["--json"]);
    assert_eq!(no_node_out.status, 0, "{}", no_node_out.combined);
    assert_eq!(
        check_field(&no_node_out, "required_tools", "status"),
        "pass"
    );
    let pass_ev = check_field(&no_node_out, "required_tools", "evidence");
    assert_eq!(pass_ev, "bash, git>=2.34, jq>=1.6, sha256 usable");
    assert!(!pass_ev.contains("node"), "{pass_ev}");

    let git_stub = format!(
        "if [ \"${{1:-}}\" = \"--version\" ]; then echo \"git version 2.30.1\"; exit 0; fi\nexec {} \"$@\"",
        sh_single_quote(&ctx.real_git)
    );
    ctx.stub("git", &git_stub);

    let out = ctx.doctor(&["--json"]);
    assert_eq!(out.status, 1, "{}", out.combined);
    let ev = check_field(&out, "required_tools", "evidence");
    assert!(ev.contains("git>=2.34"), "{ev}");
    assert!(!ev.contains("node"), "{ev}");
}

#[test]
fn missing_sha256_tooling_is_an_error_and_either_tool_suffices() {
    let ctx = DoctorEnv::new();
    ctx.stub("shasum", "exit 127");
    ctx.stub("sha256sum", "exit 127");

    let fail_out = ctx.doctor(&["--json"]);
    assert_eq!(fail_out.status, 1, "{}", fail_out.combined);
    let ev = check_field(&fail_out, "required_tools", "evidence");
    assert!(ev.contains("sha256"), "{ev}");

    ctx.stub("sha256sum", "cat >/dev/null; echo ok");
    let pass_out = ctx.doctor(&["--json"]);
    assert_eq!(
        check_field(&pass_out, "required_tools", "status"),
        "pass",
        "{}",
        pass_out.stdout
    );
}

#[test]
fn missing_jq_is_an_error_but_json_still_emits_a_report() {
    let ctx = DoctorEnv::new();
    ctx.stub("jq", "exit 127");

    let out = ctx.doctor(&["--json"]);
    assert_eq!(out.status, 1, "{}", out.combined);
    assert!(
        out.stdout
            .starts_with("{\"schema\":\"loom-doctor-report/v1\",\"result\":\"error\""),
        "{}",
        out.stdout
    );
}

#[test]
fn incomplete_git_identity_is_an_error() {
    let ctx = DoctorEnv::new();
    common::write_file(&ctx.gitconfig, "[user]\n\tuseConfigOnly = true\n");

    let human = ctx.doctor(&[]);
    assert_eq!(human.status, 1, "{}", human.combined);
    assert!(
        human.stdout.contains("[FAIL] git_identity:"),
        "{}",
        human.stdout
    );

    common::write_file(
        &ctx.gitconfig,
        "[user]\n\tuseConfigOnly = true\n\tname = Only Name\n",
    );
    let json = ctx.doctor(&["--json"]);
    assert_eq!(check_field(&json, "git_identity", "status"), "error");
}

#[test]
fn git_identity_follows_effective_author_identity_and_supported_overrides() {
    let ctx = DoctorEnv::new();
    common::write_file(&ctx.gitconfig, "[user]\n\tuseConfigOnly = true\n");

    let both_env = ctx.doctor_env(
        &["--json"],
        &[
            ("GIT_AUTHOR_NAME", Some("Env")),
            ("GIT_AUTHOR_EMAIL", Some("env@example.com")),
        ],
    );
    assert_eq!(check_field(&both_env, "git_identity", "status"), "pass");

    let name_only_env = ctx.doctor_env(&["--json"], &[("GIT_AUTHOR_NAME", Some("Env"))]);
    assert_eq!(
        check_field(&name_only_env, "git_identity", "status"),
        "error"
    );

    common::write_file(
        &ctx.gitconfig,
        "[author]\n\tname = Au\n\temail = au@example.com\n[user]\n\tuseConfigOnly = true\n",
    );
    let author_cfg = ctx.doctor(&["--json"]);
    assert_eq!(check_field(&author_cfg, "git_identity", "status"), "pass");

    common::write_file(
        &ctx.gitconfig,
        "[user]\n\tname = Loom\n\temail = loom@localhost\n",
    );
    let placeholder_cfg = ctx.doctor(&["--json"]);
    assert_eq!(
        check_field(&placeholder_cfg, "git_identity", "status"),
        "error"
    );
}

#[test]
fn outside_git_work_tree_repo_dependent_checks_error() {
    let ctx = DoctorEnv::new();
    let plain = ctx.work.path().join("plain");
    fs::create_dir_all(&plain).expect("mkdir plain");

    let out = ctx.run_shim_in(
        &ctx.plugin.join("bin/loom-doctor"),
        &plain,
        &["--json"],
        &[],
    );
    assert_eq!(out.status, 1, "{}", out.combined);
    for id in ["repo_cleanliness", "init_mode", "coordination"] {
        assert_eq!(check_field(&out, id, "status"), "error");
    }
    assert_eq!(check_field(&out, "review_protocol", "status"), "pass");
}

// ---------------------------------------------------------------------------
// Init-mode classifier
// ---------------------------------------------------------------------------

#[test]
fn init_mode_greenfield_for_empty_ish_repo_without_docs() {
    let ctx = DoctorEnv::new();
    fs::remove_dir_all(ctx.repo.join(".docs")).expect("rm .docs");
    common::write_file(&ctx.repo.join("README.md"), "# readme\n");
    ctx.commit_all("greenfield");

    let out = ctx.doctor(&["--json"]);
    assert!(
        check_field(&out, "init_mode", "evidence").starts_with("mode=Greenfield"),
        "{}",
        out.stdout
    );
    assert_eq!(check_field(&out, "init_mode", "status"), "pass");
}

#[test]
fn init_mode_unaligned_bare_for_non_empty_repo_with_no_docs_spine() {
    let ctx = DoctorEnv::new();
    fs::remove_dir_all(ctx.repo.join(".docs")).expect("rm .docs");
    common::write_file(&ctx.repo.join("main.c"), "int main(){}\n");
    ctx.commit_all("bare");

    let out = ctx.doctor(&["--json"]);
    assert!(
        check_field(&out, "init_mode", "evidence").starts_with("mode=Unaligned-bare"),
        "{}",
        out.stdout
    );
}

#[test]
fn init_mode_partial_docs_is_unaligned_not_initialized() {
    let ctx = DoctorEnv::new();
    fs::remove_file(ctx.repo.join(".docs/status/handoff.md")).expect("rm handoff.md");
    ctx.commit_all("partial");

    let out = ctx.doctor(&["--json"]);
    assert!(
        check_field(&out, "init_mode", "evidence").starts_with("mode=Unaligned-bare"),
        "{}",
        out.stdout
    );
}

#[test]
fn init_mode_unaligned_migrate_when_pre_existing_docs_spine_exists() {
    let ctx = DoctorEnv::new();
    fs::remove_dir_all(ctx.repo.join(".docs")).expect("rm .docs");
    common::write_file(&ctx.repo.join("docs/specs/one.md"), "s\n");
    common::write_file(&ctx.repo.join("main.c"), "int main(){}\n");
    ctx.commit_all("migrate");

    let out = ctx.doctor(&["--json"]);
    assert!(
        check_field(&out, "init_mode", "evidence").starts_with("mode=Unaligned-migrate"),
        "{}",
        out.stdout
    );
}

#[test]
fn init_mode_initialized_wins_over_otherwise_empty_repo() {
    let ctx = DoctorEnv::new();
    let out = ctx.doctor(&["--json"]);
    assert!(
        check_field(&out, "init_mode", "evidence").starts_with("mode=Initialized"),
        "{}",
        out.stdout
    );
}

// ---------------------------------------------------------------------------
// Coordination state
// ---------------------------------------------------------------------------

#[test]
fn coordination_schema_2_with_fresh_claim_passes() {
    let ctx = DoctorEnv::new();
    ctx.set_schema("2");
    let now = now_epoch();
    ctx.set_claim("s1", &format!("sid\t{now}\n"));

    let out = ctx.doctor(&["--json"]);
    assert_eq!(out.status, 0, "{}", out.combined);
    assert_eq!(check_field(&out, "coordination", "status"), "pass");
    assert!(
        check_field(&out, "coordination", "evidence").contains("1 claim"),
        "{}",
        out.stdout
    );
}

#[test]
fn coordination_claim_at_or_beyond_lease_ttl_is_stale_warning() {
    let ctx = DoctorEnv::new();
    ctx.set_schema("2");
    let now = now_epoch();
    ctx.set_claim("old", &format!("sid\t{}\n", now - 7200));

    let human = ctx.doctor(&[]);
    assert_eq!(human.status, 0, "{}", human.combined);
    assert!(
        human.stdout.contains("[WARN] coordination:"),
        "{}",
        human.stdout
    );

    let high_ttl = ctx.doctor_env(&["--json"], &[("LOOM_LEASE_TTL", Some("100000"))]);
    assert_eq!(check_field(&high_ttl, "coordination", "status"), "pass");

    ctx.set_claim("fresh", &format!("sid\t{now}\n"));
    let zero_ttl = ctx.doctor_env(&["--json"], &[("LOOM_LEASE_TTL", Some("0"))]);
    assert_eq!(check_field(&zero_ttl, "coordination", "status"), "warning");
}

#[test]
fn coordination_leading_zero_timestamps_and_ttl_normalize_like_loom_coord() {
    let ctx = DoctorEnv::new();
    ctx.set_schema("2");
    let now = now_epoch();
    ctx.set_claim("lz", &format!("sid\t0{now}\n"));

    let out = ctx.doctor_env(&["--json"], &[("LOOM_LEASE_TTL", Some("003600"))]);
    assert_eq!(out.status, 0, "{}", out.combined);
    assert_eq!(check_field(&out, "coordination", "status"), "pass");
}

#[test]
fn coordination_unreadable_timestamp_is_error_never_stale() {
    let ctx = DoctorEnv::new();
    ctx.set_schema("2");
    ctx.set_claim("bad", "sid\tnot-a-number\n");

    let out1 = ctx.doctor(&["--json"]);
    assert_eq!(out1.status, 1, "{}", out1.combined);
    assert_eq!(check_field(&out1, "coordination", "status"), "error");
    assert!(
        check_field(&out1, "coordination", "evidence").contains("bad"),
        "{}",
        out1.stdout
    );

    ctx.set_claim("bad", "sid\n");
    let out2 = ctx.doctor(&["--json"]);
    assert_eq!(check_field(&out2, "coordination", "status"), "error");
}

#[test]
fn coordination_malformed_claim_records_with_numeric_timestamps_are_errors() {
    let ctx = DoctorEnv::new();
    ctx.set_schema("2");
    let now = now_epoch();

    ctx.set_claim("empty", &format!("\t{now}\n"));
    let out1 = ctx.doctor(&["--json"]);
    assert_eq!(out1.status, 1, "{}", out1.combined);
    assert_eq!(check_field(&out1, "coordination", "status"), "error");
    assert!(
        check_field(&out1, "coordination", "evidence").contains("malformed"),
        "{}",
        out1.stdout
    );
    let del1 = common::git(&ctx.repo, &["update-ref", "-d", "refs/loom/claims/empty"]);
    assert_eq!(del1.status, 0, "{}", del1.combined);

    ctx.set_claim("badid", &format!("-bad id\t{now}\n"));
    let out2 = ctx.doctor(&["--json"]);
    assert_eq!(check_field(&out2, "coordination", "status"), "error");
    let del2 = common::git(&ctx.repo, &["update-ref", "-d", "refs/loom/claims/badid"]);
    assert_eq!(del2.status, 0, "{}", del2.combined);

    ctx.set_claim("ok", &format!("sid.1_a-b\t{now}\n"));
    let out3 = ctx.doctor(&["--json"]);
    assert_eq!(check_field(&out3, "coordination", "status"), "pass");
}

#[test]
fn coordination_incompatible_schema_version_is_error() {
    let ctx = DoctorEnv::new();
    ctx.set_schema("3");
    let out = ctx.doctor(&["--json"]);
    assert_eq!(out.status, 1, "{}", out.combined);
    assert_eq!(check_field(&out, "coordination", "status"), "error");
}

#[test]
fn coordination_claims_without_schema_ref_are_error() {
    let ctx = DoctorEnv::new();
    let now = now_epoch();
    ctx.set_claim("orphan", &format!("sid\t{now}\n"));
    let out = ctx.doctor(&["--json"]);
    assert_eq!(out.status, 1, "{}", out.combined);
    assert_eq!(check_field(&out, "coordination", "status"), "error");
}

// ---------------------------------------------------------------------------
// Protocol assets
// ---------------------------------------------------------------------------

#[test]
fn missing_finder_asset_fails_review_protocol() {
    let ctx = DoctorEnv::new();
    fs::remove_file(ctx.plugin.join("finders/review-security-v1.md")).expect("rm finder");

    let out = ctx.doctor(&[]);
    assert_eq!(out.status, 1, "{}", out.combined);
    assert!(
        out.stdout.contains("[FAIL] review_protocol:")
            && out.stdout.contains("review-security-v1.md"),
        "{}",
        out.stdout
    );
}

#[test]
fn non_executable_loom_review_fails_review_protocol() {
    let ctx = DoctorEnv::new();
    let review = ctx.plugin.join("bin/loom-review");
    let mut perms = fs::metadata(&review)
        .expect("stat loom-review")
        .permissions();
    perms.set_mode(0o644);
    fs::set_permissions(&review, perms).expect("chmod -x loom-review");

    let out = ctx.doctor(&["--json"]);
    assert_eq!(out.status, 1, "{}", out.combined);
    assert_eq!(check_field(&out, "review_protocol", "status"), "error");
}

#[test]
fn missing_loom_eval_workspace_fails_eval_protocol_only() {
    let ctx = DoctorEnv::new();
    fs::remove_file(ctx.plugin.join("bin/loom-eval-workspace")).expect("rm loom-eval-workspace");

    let out = ctx.doctor(&["--json"]);
    assert_eq!(out.status, 1, "{}", out.combined);
    assert_eq!(check_field(&out, "eval_protocol", "status"), "error");
    assert_eq!(check_field(&out, "review_protocol", "status"), "pass");
}

// ---------------------------------------------------------------------------
// Invocation and exit codes
// ---------------------------------------------------------------------------

#[test]
fn invalid_arguments_exit_2_with_usage_on_stderr() {
    let ctx = DoctorEnv::new();
    let cases: &[&[&str]] = &[
        &["--bogus"],
        &["--json", "extra"],
        &["json"],
        &["-h"],
        &["--json", "--json"],
    ];
    for args in cases {
        let out = ctx.doctor(args);
        assert_eq!(out.status, 2, "args={args:?} out={}", out.combined);
        assert!(
            out.stdout.is_empty(),
            "expected empty stdout for {args:?}, got: {}",
            out.stdout
        );
        assert!(
            out.stderr.starts_with("usage: loom-doctor"),
            "expected usage on stderr for {args:?}, got: {}",
            out.stderr
        );
    }
}

// ---------------------------------------------------------------------------
// loom CLI entry point
// ---------------------------------------------------------------------------

#[test]
fn loom_doctor_dispatches_to_loom_doctor_with_same_human_report() {
    let ctx = DoctorEnv::new();
    let direct = ctx.doctor(&[]);
    let via_cli = ctx.loom_cli(&["doctor"]);
    assert_eq!(via_cli.status, 0, "{}", via_cli.combined);

    fn filter(s: &str) -> Vec<&str> {
        s.lines()
            .filter(|line| !line.contains("host_and_os"))
            .collect()
    }
    assert_eq!(filter(&via_cli.stdout), filter(&direct.stdout));
}

#[test]
fn loom_doctor_json_dispatches_to_loom_doctor_json() {
    let ctx = DoctorEnv::new();
    let out = ctx.loom_cli(&["doctor", "--json"]);
    assert_eq!(out.status, 0, "{}", out.combined);
    assert_eq!(out.json()["schema"], "loom-doctor-report/v1");
}

#[test]
fn loom_forwards_helper_exit_status() {
    let ctx = DoctorEnv::new();
    fs::remove_file(ctx.plugin.join("bin/loom-eval-workspace")).expect("rm loom-eval-workspace");

    let out = ctx.loom_cli(&["doctor"]);
    assert_eq!(out.status, 1, "{}", out.combined);
    assert!(
        out.stdout.contains("[FAIL] eval_protocol:"),
        "{}",
        out.stdout
    );
}

#[test]
fn loom_forwards_invalid_doctor_arguments_as_exit_2() {
    let ctx = DoctorEnv::new();
    let out = ctx.loom_cli(&["doctor", "--bogus"]);
    assert_eq!(out.status, 2, "{}", out.combined);
}

#[test]
fn loom_rejects_unsupported_and_missing_commands_with_exit_2() {
    let ctx = DoctorEnv::new();
    let bad = ctx.loom_cli(&["status"]);
    assert_eq!(bad.status, 2, "{}", bad.combined);
    assert!(
        bad.stderr.starts_with("usage: loom doctor"),
        "{}",
        bad.stderr
    );

    let missing = ctx.loom_cli(&[]);
    assert_eq!(missing.status, 2, "{}", missing.combined);
}

#[test]
fn loom_resolves_adjacent_helper_through_symlink() {
    let ctx = DoctorEnv::new();
    let link = ctx.work.path().join("loom-link");
    symlink(ctx.plugin.join("bin/loom"), &link).expect("symlink loom-link");

    let out = ctx.run_shim_in(&link, &ctx.repo, &["doctor", "--json"], &[]);
    assert_eq!(out.status, 0, "{}", out.combined);
    assert_eq!(out.json()["result"], "pass");
}
