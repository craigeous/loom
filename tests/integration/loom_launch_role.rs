use crate::common;

use regex::Regex;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

const SHIM_REL_PATH: &str = "plugins/loom/bin/loom-launch-role";
const SCHEMA_REL_PATH: &str = "plugins/loom/schemas/loom-role-launch-v1.schema.json";
const ROLES: [&str; 5] = [
    "researcher",
    "planner",
    "plan-evaluator",
    "developer",
    "code-evaluator",
];

const CLEANED_ENV_VARS: &[&str] = &[
    "LOOM_LAUNCH_ROLE_ACTIVE",
    "LOOM_ROLE",
    "CODEX_MODEL",
    "MODEL_REASONING_EFFORT",
    "OPENAI_MODEL",
    "ANTHROPIC_MODEL",
    "CLAUDE_MODEL",
    "LOOM_LAUNCH_ROLE_MODEL",
    "LOOM_LAUNCH_ROLE_EFFORT",
    "LOOM_LAUNCH_ROLE_SELECTOR",
    "LOOM_LAUNCH_ROLE_ALLOW_DELEGATION",
    "LOOM_REQUIRE_CROSS_FAMILY_EVAL",
    "LOOM_AUTHOR_CLIENT",
    "LOOM_AUTHOR_MODEL",
    "LOOM_ROUTING_FILE",
    "LOOM_COMPATIBILITY_RELEASE",
    "LOOM_COMPATIBILITY_RELEASE_SHIM",
    "LOOM_LAUNCH_ROLE_CODEX_BIN",
    "LOOM_LAUNCH_ROLE_AGY_BIN",
    "LOOM_SHIM_DIR",
    "LOOM_INVOKED_AS",
    "CLAUDE_PLUGIN_ROOT",
    "PLUGIN_ROOT",
    "CODEX_HOME",
];

struct TestCtx {
    _dir: common::TempDir,
    home: PathBuf,
    cache: PathBuf,
    no_agy: PathBuf,
    stub_dir: PathBuf,
    codex_stub: PathBuf,
    codex_record: PathBuf,
    agy_stub: PathBuf,
}

impl TestCtx {
    fn new(prefix: &str) -> Self {
        let dir = common::TempDir::new(prefix);
        let home = dir.path().join("home");
        let cache = dir.path().join("cache");
        let no_agy = dir.path().join("no-agy");
        let stub_dir = dir.path().join("stubs");
        let codex_stub = stub_dir.join("codex-stub");
        let codex_record = stub_dir.join("record");
        let agy_stub = stub_dir.join("agy-stub");
        fs::create_dir_all(&home).expect("create hermetic HOME");
        Self {
            _dir: dir,
            home,
            cache,
            no_agy,
            stub_dir,
            codex_stub,
            codex_record,
            agy_stub,
        }
    }

    fn path(&self) -> &Path {
        self._dir.path()
    }

    fn codex_stub_str(&self) -> &str {
        self.codex_stub.to_str().expect("UTF-8 codex_stub path")
    }

    fn agy_stub_str(&self) -> &str {
        self.agy_stub.to_str().expect("UTF-8 agy_stub path")
    }

    fn make_codex_stub(&self) {
        let _ = fs::remove_file(&self.codex_record);
        let record_str = self.codex_record.to_str().expect("UTF-8 codex_record path");
        let bash = common::test_bash();
        let script = format!(
            "#!{}\n{{\n    printf 'ACTIVE=%s\\n' \"${{LOOM_LAUNCH_ROLE_ACTIVE:-}}\"\n    printf 'ARGC=%s\\n' \"$#\"\n    for a in \"$@\"; do printf 'ARG:%s\\n' \"$a\"; done\n}} >\"{}\"\nexit 0\n",
            bash.display(),
            record_str
        );
        common::write_executable(&self.codex_stub, &script);
    }

    fn make_agy_stub(&self) {
        self.make_codex_stub();
        let bash = common::test_bash();
        let script = format!(
            "#!{}\nif [ \"$1\" = \"--version\" ]; then\n    printf '1.4.12\\n'\n    exit 0\nfi\nprintf \"Fetching available models...\\n\"\nprintf \"claude-opus-5-5-high\\tClaude Opus 5.5 (High)\\n\"\nprintf \"claude-opus-5-5-low\\tClaude Opus 5.5 (Low)\\n\"\nprintf \"gemini-3.8-flash-low\\tFlash (Low)\\n\"\n",
            bash.display()
        );
        common::write_cached_stub(&self.agy_stub, &script);
    }

    fn write_codex_config(&self, lines: &[&str]) {
        let mut content = lines.join("\n");
        content.push('\n');
        common::write_file(&self.home.join(".codex/config.toml"), &content);
    }

    fn agy_cache_path(&self) -> PathBuf {
        self.cache.join("loom/agy-models.json")
    }

    fn write_agy_cache(&self, fetched_at: i64, models: &[&str]) {
        let path = self.agy_cache_path();
        let doc = json!({
            "fetchedAt": fetched_at,
            "models": models,
        });
        let mut text = serde_json::to_string_pretty(&doc).expect("serialize agy cache");
        text.push('\n');
        common::write_file(&path, &text);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("chmod 600 agy cache");
    }

    fn build_envs<'a>(
        &'a self,
        extra_envs: &[(&'a str, Option<&'a str>)],
    ) -> Vec<(&'a str, Option<&'a str>)> {
        let mut envs: Vec<(&'a str, Option<&'a str>)> =
            Vec::with_capacity(CLEANED_ENV_VARS.len() + 3 + extra_envs.len());
        for &key in CLEANED_ENV_VARS {
            envs.push((key, None));
        }
        envs.push(("HOME", Some(self.home.to_str().expect("UTF-8 HOME"))));
        envs.push((
            "XDG_CACHE_HOME",
            Some(self.cache.to_str().expect("UTF-8 XDG_CACHE_HOME")),
        ));
        envs.push((
            "LOOM_LAUNCH_ROLE_AGY_BIN",
            Some(self.no_agy.to_str().expect("UTF-8 no_agy")),
        ));
        envs.extend_from_slice(extra_envs);
        envs
    }

    fn run_shim_only(
        &self,
        shim_abs: Option<&Path>,
        args: &[&str],
        cwd: Option<&Path>,
        extra_envs: &[(&str, Option<&str>)],
    ) -> common::CmdOutput {
        let envs = self.build_envs(extra_envs);
        match shim_abs {
            Some(path) => common::run_shim_abs(path, args, cwd, &envs, None),
            None => common::run_shim(SHIM_REL_PATH, args, cwd, &envs, None),
        }
    }

    fn run_direct_only(
        &self,
        shim_dir: Option<&Path>,
        args: &[&str],
        cwd: Option<&Path>,
        extra_envs: &[(&str, Option<&str>)],
    ) -> common::CmdOutput {
        let default_dir = common::repo_root().join("plugins/loom/bin");
        let dir = shim_dir.unwrap_or(&default_dir);
        let dir_str = dir.to_string_lossy().into_owned();
        let invoked_str = dir.join("loom-launch-role").to_string_lossy().into_owned();
        let bin_str = common::loom_bin().to_string_lossy().into_owned();
        let mut envs = self.build_envs(&[]);
        envs.push(("LOOM_SHIM_DIR", Some(dir_str.as_str())));
        envs.push(("LOOM_INVOKED_AS", Some(invoked_str.as_str())));
        envs.push(("LOOM_BIN", Some(bin_str.as_str())));
        envs.extend_from_slice(extra_envs);
        let mut loom_args = Vec::with_capacity(args.len() + 1);
        loom_args.push("launch-role");
        loom_args.extend_from_slice(args);
        common::run_loom(&loom_args, cwd, &envs, None)
    }

    fn run_with_parity(
        &self,
        shim_abs: Option<&Path>,
        args: &[&str],
        cwd: Option<&Path>,
        extra_envs: &[(&str, Option<&str>)],
    ) -> common::CmdOutput {
        let shim_out = self.run_shim_only(shim_abs, args, cwd, extra_envs);
        let shim_dir = shim_abs.and_then(Path::parent);
        let direct_out = self.run_direct_only(shim_dir, args, cwd, extra_envs);
        assert_eq!(
            shim_out.status, direct_out.status,
            "shim vs direct status mismatch for args {args:?}: shim={} ({:?}) vs direct={} ({:?})",
            shim_out.status, shim_out.combined, direct_out.status, direct_out.combined
        );
        assert_eq!(
            shim_out.stderr, direct_out.stderr,
            "shim vs direct stderr mismatch for args {args:?}"
        );
        if shim_out.status == 0 {
            let mut shim_json = shim_out.json();
            let mut direct_json = direct_out.json();
            assert!(
                shim_json
                    .get("coldId")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty()),
                "shim JSON missing coldId: {shim_json}"
            );
            assert!(
                direct_json
                    .get("coldId")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty()),
                "direct JSON missing coldId: {direct_json}"
            );
            shim_json["coldId"] = Value::String("normalized".to_string());
            direct_json["coldId"] = Value::String("normalized".to_string());
            assert_eq!(
                shim_json, direct_json,
                "shim vs direct JSON mismatch for args {args:?}"
            );
        } else {
            assert_eq!(
                shim_out.stdout, direct_out.stdout,
                "shim vs direct stdout mismatch on failure for args {args:?}"
            );
        }
        shim_out
    }

    fn launch(&self, args: &[&str]) -> common::CmdOutput {
        self.run_direct_only(None, args, None, &[])
    }

    fn launch_env(&self, extra_envs: &[(&str, Option<&str>)], args: &[&str]) -> common::CmdOutput {
        self.run_direct_only(None, args, None, extra_envs)
    }

    fn launch_codex(&self, args: &[&str]) -> common::CmdOutput {
        self.launch_env(
            &[("LOOM_LAUNCH_ROLE_CODEX_BIN", Some(self.codex_stub_str()))],
            args,
        )
    }

    fn launch_fixture(&self, fixture: &FixtureRoot, args: &[&str]) -> common::CmdOutput {
        let shim_dir = fixture.path().join("bin");
        self.run_direct_only(Some(&shim_dir), args, None, &[])
    }

    fn launch_fixture_codex(&self, fixture: &FixtureRoot, args: &[&str]) -> common::CmdOutput {
        let shim_dir = fixture.path().join("bin");
        self.run_direct_only(
            Some(&shim_dir),
            args,
            None,
            &[("LOOM_LAUNCH_ROLE_CODEX_BIN", Some(self.codex_stub_str()))],
        )
    }

    fn read_record(&self) -> String {
        fs::read_to_string(&self.codex_record).unwrap_or_else(|e| {
            panic!(
                "failed to read codex record {}: {e}",
                self.codex_record.display()
            )
        })
    }
}

struct FixtureRoot {
    _dir: common::TempDir,
    root: PathBuf,
}

impl FixtureRoot {
    fn build_template() -> common::InMemoryTemplate {
        let dir = common::TempDir::new("tpl-loom-launch-role-root");
        let root = dir.path().to_path_buf();
        let repo = common::repo_root();
        let plugin = repo.join("plugins/loom");

        let shim_dst = root.join("bin/loom-launch-role");
        fs::create_dir_all(shim_dst.parent().unwrap()).expect("mkdir bin");
        fs::copy(plugin.join("bin/loom-launch-role"), &shim_dst).expect("copy shim");
        fs::set_permissions(&shim_dst, fs::Permissions::from_mode(0o755)).expect("chmod shim");

        fs::create_dir_all(root.join("adapters/compatibility")).expect("mkdir compat");
        for ver in ["v0.2.0.json", "v0.3.0.json", "v0.4.0.json", "v0.4.1.json"] {
            fs::copy(
                plugin.join("adapters/compatibility").join(ver),
                root.join("adapters/compatibility").join(ver),
            )
            .expect("copy compat matrix");
        }

        fs::create_dir_all(root.join("schemas")).expect("mkdir schemas");
        fs::copy(
            plugin.join("schemas/loom-role-launch-v1.schema.json"),
            root.join("schemas/loom-role-launch-v1.schema.json"),
        )
        .expect("copy schema");

        fs::create_dir_all(root.join("agents")).expect("mkdir agents");
        fs::create_dir_all(root.join("roles")).expect("mkdir roles");
        for role in ROLES {
            fs::copy(
                plugin.join("agents").join(format!("{role}.md")),
                root.join("agents").join(format!("{role}.md")),
            )
            .expect("copy agent");
            fs::copy(
                plugin.join("roles").join(format!("{role}.md")),
                root.join("roles").join(format!("{role}.md")),
            )
            .expect("copy role");
            let skill_dir = root.join("skills").join(format!("loom-{role}"));
            fs::create_dir_all(&skill_dir).expect("mkdir skill");
            fs::copy(
                plugin.join("skills").join(format!("loom-{role}/SKILL.md")),
                skill_dir.join("SKILL.md"),
            )
            .expect("copy skill");
        }

        common::InMemoryTemplate::capture(&root)
    }

    fn new() -> Self {
        static FIXTURE_ROOT_TEMPLATE: OnceLock<common::InMemoryTemplate> = OnceLock::new();
        let tpl = FIXTURE_ROOT_TEMPLATE.get_or_init(Self::build_template);
        let dir = common::TempDir::from_template("loom-launch-role-root", tpl);
        let root = dir.path().to_path_buf();
        Self { _dir: dir, root }
    }

    fn path(&self) -> &Path {
        &self.root
    }

    fn shim_path(&self) -> PathBuf {
        self.root.join("bin/loom-launch-role")
    }

    fn edit_json(&self, rel: &str, edit: impl FnOnce(&mut Value)) {
        let p = self.root.join(rel);
        let raw = fs::read_to_string(&p)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", p.display()));
        let mut val: Value = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("failed to parse {}: {e}", p.display()));
        edit(&mut val);
        let out = serde_json::to_string_pretty(&val).expect("serialize JSON");
        common::write_file(&p, &format!("{out}\n"));
    }

    fn replace_in_file(&self, rel: &str, from: &str, to: &str) {
        let p = self.root.join(rel);
        let raw = fs::read_to_string(&p)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", p.display()));
        assert!(
            raw.contains(from),
            "expected {from:?} in {} before replacement",
            p.display()
        );
        common::write_file(&p, &raw.replace(from, to));
    }

    fn remove_lines_starting_with(&self, rel: &str, prefix: &str) {
        let p = self.root.join(rel);
        let raw = fs::read_to_string(&p)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", p.display()));
        let kept: Vec<&str> = raw
            .lines()
            .filter(|line| !line.starts_with(prefix))
            .collect();
        let mut out = kept.join("\n");
        if raw.ends_with('\n') {
            out.push('\n');
        }
        common::write_file(&p, &out);
    }
}

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock")
        .as_secs() as i64
}

fn assert_status(out: &common::CmdOutput, expected: i32, ctx: &str) {
    assert_eq!(
        out.status, expected,
        "{ctx}: expected exit {expected}, got {}\nstdout: {}\nstderr: {}",
        out.status, out.stdout, out.stderr
    );
}

fn assert_valid_schema(doc: &Value) {
    let schema_path = common::repo_root().join(SCHEMA_REL_PATH);
    common::validate_json_schema(&schema_path, doc)
        .unwrap_or_else(|errs| panic!("launch schema validation failed: {errs:?}\ndoc: {doc}"));
}

fn normalize_without_cold_id(val: &Value) -> Value {
    let mut cloned = val.clone();
    if let Some(obj) = cloned.as_object_mut() {
        obj.remove("coldId");
    }
    cloned
}

// ---------------------------------------------------------------------------
// Positive: Claude, all five roles (all three profiles), real repo tree
// ---------------------------------------------------------------------------

#[test]
fn claude_researcher_launches_on_economy_haiku_with_no_agent_capability() {
    let ctx = TestCtx::new("lr-claude-res");
    let out = ctx.launch(&["claude", "researcher"]);
    assert_status(&out, 0, "claude researcher");
    let j = out.json();
    assert_valid_schema(&j);
    assert_eq!(j["client"], "claude");
    assert_eq!(j["role"], "researcher");
    assert_eq!(j["profile"], "Economy");
    assert_eq!(j["claude"]["selector"], "haiku");
    assert_eq!(j["claude"]["agentCapability"], false);
    assert_eq!(j["cold"], true);
    assert_eq!(j["delegation"], false);
    assert_eq!(j["permissions"], "one-level");
}

#[test]
fn claude_developer_launches_on_standard_sonnet() {
    let ctx = TestCtx::new("lr-claude-dev");
    let out = ctx.launch(&["claude", "developer"]);
    assert_status(&out, 0, "claude developer");
    let j = out.json();
    assert_valid_schema(&j);
    assert_eq!(j["profile"], "Standard");
    assert_eq!(j["claude"]["selector"], "sonnet");
}

#[test]
fn claude_planner_launches_on_deep_review_opus() {
    let ctx = TestCtx::new("lr-claude-plan");
    let out = ctx.launch(&["claude", "planner"]);
    assert_status(&out, 0, "claude planner");
    let j = out.json();
    assert_valid_schema(&j);
    assert_eq!(j["profile"], "Deep review");
    assert_eq!(j["claude"]["selector"], "opus");
}

#[test]
fn claude_plan_evaluator_launches_on_deep_review_opus() {
    let ctx = TestCtx::new("lr-claude-pe");
    let out = ctx.launch(&["claude", "plan-evaluator"]);
    assert_status(&out, 0, "claude plan-evaluator");
    let j = out.json();
    assert_valid_schema(&j);
    assert_eq!(j["profile"], "Deep review");
    assert_eq!(j["claude"]["selector"], "opus");
}

#[test]
fn claude_code_evaluator_launches_on_deep_review_opus() {
    let ctx = TestCtx::new("lr-claude-ce");
    let out = ctx.launch(&["claude", "code-evaluator"]);
    assert_status(&out, 0, "claude code-evaluator");
    let j = out.json();
    assert_valid_schema(&j);
    assert_eq!(j["profile"], "Deep review");
    assert_eq!(j["claude"]["selector"], "opus");
}

// ---------------------------------------------------------------------------
// Positive: Codex, all five roles (all three profiles), stubbed child
// ---------------------------------------------------------------------------

#[test]
fn codex_researcher_launches_on_economy_gpt_6_1_terra_low() {
    let ctx = TestCtx::new("lr-codex-res");
    ctx.make_codex_stub();
    let out = ctx.launch_codex(&["codex", "researcher"]);
    assert_status(&out, 0, "codex researcher");
    let j = out.json();
    assert_valid_schema(&j);
    assert_eq!(j["profile"], "Economy");
    assert_eq!(j["codex"]["model"], "gpt-6.1-terra");
    assert_eq!(j["codex"]["effort"], "low");
    let rec = ctx.read_record();
    assert!(rec.contains("ACTIVE=1"), "record:\n{rec}");
    assert!(rec.contains("ARG:$loom-researcher"), "record:\n{rec}");
}

#[test]
fn codex_developer_launches_on_standard_gpt_6_1_terra_medium() {
    let ctx = TestCtx::new("lr-codex-dev");
    ctx.make_codex_stub();
    let out = ctx.launch_codex(&["codex", "developer"]);
    assert_status(&out, 0, "codex developer");
    let j = out.json();
    assert_valid_schema(&j);
    assert_eq!(j["profile"], "Standard");
    assert_eq!(j["codex"]["model"], "gpt-6.1-terra");
    assert_eq!(j["codex"]["effort"], "medium");
}

#[test]
fn codex_planner_launches_on_deep_review_gpt_6_1_sol_high() {
    let ctx = TestCtx::new("lr-codex-plan");
    ctx.make_codex_stub();
    let out = ctx.launch_codex(&["codex", "planner"]);
    assert_status(&out, 0, "codex planner");
    let j = out.json();
    assert_valid_schema(&j);
    assert_eq!(j["profile"], "Deep review");
    assert_eq!(j["codex"]["model"], "gpt-6.1-sol");
    assert_eq!(j["codex"]["effort"], "high");
}

#[test]
fn codex_plan_evaluator_launches_on_deep_review_gpt_6_1_sol_high() {
    let ctx = TestCtx::new("lr-codex-pe");
    ctx.make_codex_stub();
    let out = ctx.launch_codex(&["codex", "plan-evaluator"]);
    assert_status(&out, 0, "codex plan-evaluator");
    let j = out.json();
    assert_valid_schema(&j);
    assert_eq!(j["profile"], "Deep review");
    assert_eq!(j["codex"]["model"], "gpt-6.1-sol");
    assert_eq!(j["codex"]["effort"], "high");
}

#[test]
fn codex_code_evaluator_launches_on_deep_review_gpt_6_1_sol_high() {
    let ctx = TestCtx::new("lr-codex-ce");
    ctx.make_codex_stub();
    let out = ctx.launch_codex(&["codex", "code-evaluator"]);
    assert_status(&out, 0, "codex code-evaluator");
    let j = out.json();
    assert_valid_schema(&j);
    assert_eq!(j["profile"], "Deep review");
    assert_eq!(j["codex"]["model"], "gpt-6.1-sol");
    assert_eq!(j["codex"]["effort"], "high");
}

// ---------------------------------------------------------------------------
// Codex argv/env contract
// ---------------------------------------------------------------------------

#[test]
fn codex_exact_argv_contract() {
    let ctx = TestCtx::new("lr-codex-argv");
    ctx.make_codex_stub();
    let out = ctx.launch_codex(&["codex", "researcher"]);
    assert_status(&out, 0, "codex argv contract");
    let rec = ctx.read_record();
    for expected in [
        "ARG:exec",
        "ARG:--ephemeral",
        "ARG:--ignore-user-config",
        "ARG:--strict-config",
        "ARG:--disable",
        "ARG:multi_agent",
        "ARG:--sandbox",
        "ARG:read-only",
        "ARG:--model",
        "ARG:gpt-6.1-terra",
        "ARG:model_reasoning_effort=low",
        "ARG:tools.web_search=false",
    ] {
        assert!(
            rec.lines().any(|l| l == expected),
            "expected {expected} in record:\n{rec}"
        );
    }
    assert!(
        !rec.contains("ARG:--output-schema"),
        "unexpected --output-schema in record:\n{rec}"
    );
}

#[test]
fn codex_never_emits_bare_model_without_exact_matrix_value() {
    let ctx = TestCtx::new("lr-codex-bare-model");
    ctx.make_codex_stub();
    let out = ctx.launch_codex(&["codex", "researcher"]);
    assert_status(&out, 0, "codex model arg");
    let rec = ctx.read_record();
    let lines: Vec<&str> = rec.lines().collect();
    let pos = lines
        .iter()
        .position(|&l| l == "ARG:--model")
        .unwrap_or_else(|| panic!("missing ARG:--model in record:\n{rec}"));
    assert_eq!(
        lines.get(pos + 1).copied(),
        Some("ARG:gpt-6.1-terra"),
        "expected ARG:gpt-6.1-terra immediately after ARG:--model:\n{rec}"
    );
}

// ---------------------------------------------------------------------------
// Usage errors (exit 1)
// ---------------------------------------------------------------------------

#[test]
fn usage_unknown_client_fails_with_usage_error() {
    let ctx = TestCtx::new("lr-usage-client");
    let out = ctx.launch(&["bogus", "researcher"]);
    assert_status(&out, 1, "unknown client");
}

#[test]
fn usage_unknown_or_renamed_role_fails_with_usage_error() {
    let ctx = TestCtx::new("lr-usage-role");
    let out = ctx.launch(&["claude", "Researcher"]);
    assert_status(&out, 1, "unknown/renamed role");
}

#[test]
fn usage_missing_arguments_fails_with_usage_error() {
    let ctx = TestCtx::new("lr-usage-missing");
    let out = ctx.launch(&["claude"]);
    assert_status(&out, 1, "missing role argument");
}

#[test]
fn usage_no_arguments_fails_with_usage_error() {
    let ctx = TestCtx::new("lr-usage-empty");
    let out = ctx.launch(&[]);
    assert_status(&out, 1, "no arguments");
}

#[test]
fn usage_extra_arguments_fail_with_usage_error() {
    let ctx = TestCtx::new("lr-usage-extra");
    let out = ctx.launch(&["claude", "researcher", "extra"]);
    assert_status(&out, 1, "extra argument");
}

#[test]
fn usage_never_accepts_caller_supplied_vendor_selector() {
    let ctx = TestCtx::new("lr-usage-selector");
    let out = ctx.launch(&["codex", "researcher", "gpt-6.1-terra"]);
    assert_status(&out, 1, "vendor selector positional argument");
}

// ---------------------------------------------------------------------------
// Fail-closed guards (exit 2)
// ---------------------------------------------------------------------------

#[test]
fn guard_descendant_launch_attempt_rejected_when_active_set() {
    let ctx = TestCtx::new("lr-guard-active-claude");
    let out = ctx.launch_env(
        &[("LOOM_LAUNCH_ROLE_ACTIVE", Some("1"))],
        &["claude", "researcher"],
    );
    assert_status(&out, 2, "descendant launch claude");
    assert!(
        out.combined.contains("descendant launch attempt"),
        "output: {}",
        out.combined
    );
}

#[test]
fn guard_descendant_launch_attempt_rejected_for_codex_too() {
    let ctx = TestCtx::new("lr-guard-active-codex");
    ctx.make_codex_stub();
    let out = ctx.launch_env(
        &[
            ("LOOM_LAUNCH_ROLE_ACTIVE", Some("1")),
            ("LOOM_LAUNCH_ROLE_CODEX_BIN", Some(ctx.codex_stub_str())),
        ],
        &["codex", "researcher"],
    );
    assert_status(&out, 2, "descendant launch codex");
    assert!(
        !ctx.codex_record.exists(),
        "codex stub must not execute on rejected launch"
    );
}

#[test]
fn guard_inherited_codex_model_rejected() {
    let ctx = TestCtx::new("lr-guard-codex-model");
    let out = ctx.launch_env(&[("CODEX_MODEL", Some("hacked"))], &["codex", "researcher"]);
    assert_status(&out, 2, "inherited CODEX_MODEL");
    assert!(
        out.combined.contains("override vendor model/effort"),
        "output: {}",
        out.combined
    );
}

#[test]
fn guard_inherited_model_reasoning_effort_rejected() {
    let ctx = TestCtx::new("lr-guard-reasoning-effort");
    let out = ctx.launch_env(
        &[("MODEL_REASONING_EFFORT", Some("hacked"))],
        &["codex", "researcher"],
    );
    assert_status(&out, 2, "inherited MODEL_REASONING_EFFORT");
}

#[test]
fn guard_inherited_openai_model_rejected() {
    let ctx = TestCtx::new("lr-guard-openai-model");
    let out = ctx.launch_env(
        &[("OPENAI_MODEL", Some("hacked"))],
        &["codex", "researcher"],
    );
    assert_status(&out, 2, "inherited OPENAI_MODEL");
}

#[test]
fn guard_inherited_anthropic_model_rejected() {
    let ctx = TestCtx::new("lr-guard-anthropic-model");
    let out = ctx.launch_env(
        &[("ANTHROPIC_MODEL", Some("hacked"))],
        &["claude", "researcher"],
    );
    assert_status(&out, 2, "inherited ANTHROPIC_MODEL");
}

#[test]
fn guard_inherited_claude_model_rejected() {
    let ctx = TestCtx::new("lr-guard-claude-model");
    let out = ctx.launch_env(
        &[("CLAUDE_MODEL", Some("hacked"))],
        &["claude", "researcher"],
    );
    assert_status(&out, 2, "inherited CLAUDE_MODEL");
}

#[test]
fn guard_enabled_delegation_feature_rejected() {
    let ctx = TestCtx::new("lr-guard-delegation-on");
    let out = ctx.launch_env(
        &[("LOOM_LAUNCH_ROLE_ALLOW_DELEGATION", Some("1"))],
        &["codex", "researcher"],
    );
    assert_status(&out, 2, "delegation feature enabled");
    assert!(
        out.combined.contains("delegation feature enabled"),
        "output: {}",
        out.combined
    );
}

#[test]
fn guard_falsy_delegation_feature_does_not_trip_guard() {
    let ctx = TestCtx::new("lr-guard-delegation-off");
    let out = ctx.launch_env(
        &[("LOOM_LAUNCH_ROLE_ALLOW_DELEGATION", Some("0"))],
        &["claude", "researcher"],
    );
    assert_status(&out, 0, "falsy delegation env");
}

#[test]
fn guard_invocation_must_be_by_absolute_path() {
    let ctx = TestCtx::new("lr-guard-abs-path");
    let bin_dir = common::repo_root().join("plugins/loom/bin");
    let bin_dir_str = bin_dir.to_string_lossy().into_owned();
    let bash_str = common::test_bash().to_string_lossy().into_owned();
    let loom_bin_str = common::loom_bin().to_string_lossy().into_owned();

    let envs = ctx.build_envs(&[("LOOM_BIN", Some(loom_bin_str.as_str()))]);
    let out = common::run_bash_c(
        r#"cd "$1" && exec "$2" ./loom-launch-role claude researcher"#,
        &[bin_dir_str.as_str(), bash_str.as_str()],
        Some(&bin_dir),
        &envs,
        None,
    );
    assert_status(&out, 2, "relative shim invocation via bash");
    assert!(
        out.combined.contains("absolute path"),
        "expected absolute path refusal:\n{}",
        out.combined
    );

    let direct_rel = ctx.run_direct_only(
        Some(&bin_dir),
        &["claude", "researcher"],
        None,
        &[("LOOM_INVOKED_AS", Some("./loom-launch-role"))],
    );
    assert_status(&direct_rel, 2, "relative LOOM_INVOKED_AS on direct loom");
    assert!(
        direct_rel.combined.contains("absolute path"),
        "expected absolute path refusal on direct loom:\n{}",
        direct_rel.combined
    );
}

// ---------------------------------------------------------------------------
// Cold IDs
// ---------------------------------------------------------------------------

#[test]
fn cold_id_two_invocations_never_reuse_same_launch_id() {
    let ctx = TestCtx::new("lr-cold-id");
    let out1 = ctx.run_shim_only(None, &["claude", "researcher"], None, &[]);
    assert_status(&out1, 0, "first launch");
    let out2 = ctx.run_shim_only(None, &["claude", "researcher"], None, &[]);
    assert_status(&out2, 0, "second launch");
    assert_ne!(out1.stdout, out2.stdout);

    let id1 = out1.json()["coldId"]
        .as_str()
        .expect("coldId string 1")
        .to_string();
    let id2 = out2.json()["coldId"]
        .as_str()
        .expect("coldId string 2")
        .to_string();
    assert_ne!(id1, id2);
    assert!(
        id1.len() >= 16 && id1.chars().all(|c| c.is_ascii_alphanumeric()),
        "unexpected coldId entropy/format: {id1}"
    );
    assert!(
        id2.len() >= 16 && id2.chars().all(|c| c.is_ascii_alphanumeric()),
        "unexpected coldId entropy/format: {id2}"
    );

    let d1 = ctx.run_direct_only(None, &["claude", "researcher"], None, &[]);
    let d2 = ctx.run_direct_only(None, &["claude", "researcher"], None, &[]);
    assert_status(&d1, 0, "direct launch 1");
    assert_status(&d2, 0, "direct launch 2");
    assert_ne!(d1.json()["coldId"], d2.json()["coldId"]);
}

// ---------------------------------------------------------------------------
// Claude negative paths (fixture)
// ---------------------------------------------------------------------------

#[test]
fn claude_missing_agent_adapter_file_fails_closed() {
    let ctx = TestCtx::new("lr-claude-missing-agent");
    let fixture = FixtureRoot::new();
    fs::remove_file(fixture.path().join("agents/researcher.md")).expect("remove agent");
    let out = ctx.launch_fixture(&fixture, &["claude", "researcher"]);
    assert_status(&out, 2, "missing agent adapter");
    assert!(
        out.combined.contains("agent adapter is missing"),
        "output: {}",
        out.combined
    );
}

#[test]
fn claude_agent_adapter_missing_model_field_fails_closed() {
    let ctx = TestCtx::new("lr-claude-missing-model");
    let fixture = FixtureRoot::new();
    fixture.remove_lines_starting_with("agents/researcher.md", "model: ");
    let out = ctx.launch_fixture(&fixture, &["claude", "researcher"]);
    assert_status(&out, 2, "agent missing model field");
    assert!(
        out.combined.contains("no model field"),
        "output: {}",
        out.combined
    );
}

#[test]
fn claude_agent_adapter_missing_tools_field_fails_closed() {
    let ctx = TestCtx::new("lr-claude-missing-tools");
    let fixture = FixtureRoot::new();
    fixture.remove_lines_starting_with("agents/researcher.md", "tools: ");
    let out = ctx.launch_fixture(&fixture, &["claude", "researcher"]);
    assert_status(&out, 2, "agent missing tools field");
    assert!(
        out.combined.contains("no tools field"),
        "output: {}",
        out.combined
    );
}

#[test]
fn claude_substituted_model_in_agent_adapter_fails_closed() {
    let ctx = TestCtx::new("lr-claude-sub-model");
    let fixture = FixtureRoot::new();
    fixture.replace_in_file("agents/researcher.md", "model: haiku", "model: sonnet");
    let out = ctx.launch_fixture(&fixture, &["claude", "researcher"]);
    assert_status(&out, 2, "substituted model in agent adapter");
    assert!(
        out.combined
            .contains("does not match the compatibility matrix tier"),
        "output: {}",
        out.combined
    );
}

#[test]
fn claude_inherited_model_value_fails_closed() {
    let ctx = TestCtx::new("lr-claude-inherit-model");
    let fixture = FixtureRoot::new();
    fixture.replace_in_file("agents/researcher.md", "model: haiku", "model: inherit");
    let out = ctx.launch_fixture(&fixture, &["claude", "researcher"]);
    assert_status(&out, 2, "inherited model in agent adapter");
}

#[test]
fn claude_agent_capability_grant_in_tools_field_fails_closed() {
    let ctx = TestCtx::new("lr-claude-agent-tool");
    let fixture = FixtureRoot::new();
    let agent_path = fixture.path().join("agents/researcher.md");
    let raw = fs::read_to_string(&agent_path).expect("read agent");
    let updated: Vec<String> = raw
        .lines()
        .map(|l| {
            if l.starts_with("tools: ") {
                "tools: Read, Grep, Glob, Agent".to_string()
            } else {
                l.to_string()
            }
        })
        .collect();
    common::write_file(&agent_path, &format!("{}\n", updated.join("\n")));

    let out = ctx.launch_fixture(&fixture, &["claude", "researcher"]);
    assert_status(&out, 2, "Agent capability in tools");
    assert!(
        out.combined.contains("forbidden Agent capability"),
        "output: {}",
        out.combined
    );
}

#[test]
fn red_green_agent_adapter_model_tampering_flips_valid_to_reject() {
    let ctx = TestCtx::new("lr-rg-claude");
    let fixture = FixtureRoot::new();
    let ok = ctx.launch_fixture(&fixture, &["claude", "researcher"]);
    assert_status(&ok, 0, "valid fixture before tamper");
    fixture.replace_in_file("agents/researcher.md", "model: haiku", "model: sonnet");
    let bad = ctx.launch_fixture(&fixture, &["claude", "researcher"]);
    assert_status(&bad, 2, "tampered fixture rejected");
}

// ---------------------------------------------------------------------------
// Codex negative paths (fixture)
// ---------------------------------------------------------------------------

#[test]
fn codex_missing_compatibility_matrix_fails_closed() {
    let ctx = TestCtx::new("lr-codex-no-matrix");
    let fixture = FixtureRoot::new();
    ctx.make_codex_stub();
    fs::remove_file(fixture.path().join("adapters/compatibility/v0.4.1.json"))
        .expect("remove v0.4.1.json");
    let out = ctx.launch_fixture_codex(&fixture, &["codex", "researcher"]);
    assert_status(&out, 2, "missing compatibility matrix");
    assert!(
        out.combined.contains("compatibility matrix is missing"),
        "output: {}",
        out.combined
    );
}

#[test]
fn codex_wrong_matrix_schema_identity_fails_closed() {
    let ctx = TestCtx::new("lr-codex-bad-schema-id");
    let fixture = FixtureRoot::new();
    ctx.make_codex_stub();
    fixture.edit_json("adapters/compatibility/v0.4.1.json", |v| {
        v["schema"] = json!("bogus");
    });
    let out = ctx.launch_fixture_codex(&fixture, &["codex", "researcher"]);
    assert_status(&out, 2, "wrong matrix schema");
    assert!(
        out.combined.contains("schema mismatch"),
        "output: {}",
        out.combined
    );
}

#[test]
fn codex_wrong_matrix_version_fails_closed() {
    let ctx = TestCtx::new("lr-codex-bad-ver");
    let fixture = FixtureRoot::new();
    ctx.make_codex_stub();
    fixture.edit_json("adapters/compatibility/v0.4.1.json", |v| {
        v["version"] = json!("9.9.9");
    });
    let out = ctx.launch_fixture_codex(&fixture, &["codex", "researcher"]);
    assert_status(&out, 2, "wrong matrix version");
    assert!(
        out.combined.contains("version mismatch"),
        "output: {}",
        out.combined
    );
}

#[test]
fn codex_role_absent_from_consumers_fails_closed() {
    let ctx = TestCtx::new("lr-codex-no-consumer");
    let fixture = FixtureRoot::new();
    ctx.make_codex_stub();
    fixture.edit_json("adapters/compatibility/v0.4.1.json", |v| {
        if let Some(arr) = v["profiles"].as_array_mut() {
            for p in arr {
                if p["profile"] == "Economy" {
                    p["consumers"] = json!([]);
                }
            }
        }
    });
    let out = ctx.launch_fixture_codex(&fixture, &["codex", "researcher"]);
    assert_status(&out, 2, "absent consumer role");
    assert!(
        out.combined.contains("no profile mapped for role"),
        "output: {}",
        out.combined
    );
}

#[test]
fn codex_missing_model_for_resolved_profile_fails_closed() {
    let ctx = TestCtx::new("lr-codex-no-model");
    let fixture = FixtureRoot::new();
    ctx.make_codex_stub();
    fixture.edit_json("adapters/compatibility/v0.4.1.json", |v| {
        if let Some(arr) = v["profiles"].as_array_mut() {
            for p in arr {
                if p["profile"] == "Economy"
                    && let Some(obj) = p["codex"].as_object_mut()
                {
                    obj.remove("model");
                }
            }
        }
    });
    let out = ctx.launch_fixture_codex(&fixture, &["codex", "researcher"]);
    assert_status(&out, 2, "missing codex model in matrix");
    assert!(
        out.combined.contains("no Codex model mapped"),
        "output: {}",
        out.combined
    );
}

#[test]
fn codex_missing_effort_for_resolved_profile_fails_closed() {
    let ctx = TestCtx::new("lr-codex-no-effort");
    let fixture = FixtureRoot::new();
    ctx.make_codex_stub();
    fixture.edit_json("adapters/compatibility/v0.4.1.json", |v| {
        if let Some(arr) = v["profiles"].as_array_mut() {
            for p in arr {
                if p["profile"] == "Economy"
                    && let Some(obj) = p["codex"].as_object_mut()
                {
                    obj.remove("effort");
                }
            }
        }
    });
    let out = ctx.launch_fixture_codex(&fixture, &["codex", "researcher"]);
    assert_status(&out, 2, "missing codex effort in matrix");
    assert!(
        out.combined.contains("no Codex effort mapped"),
        "output: {}",
        out.combined
    );
}

#[test]
fn codex_substituted_model_used_verbatim() {
    let ctx = TestCtx::new("lr-codex-sub-model");
    let fixture = FixtureRoot::new();
    ctx.make_codex_stub();
    fixture.edit_json("adapters/compatibility/v0.4.1.json", |v| {
        if let Some(arr) = v["profiles"].as_array_mut() {
            for p in arr {
                if p["profile"] == "Economy" {
                    p["codex"]["model"] = json!("renamed-model");
                }
            }
        }
    });
    let out = ctx.launch_fixture_codex(&fixture, &["codex", "researcher"]);
    assert_status(&out, 0, "substituted matrix model used verbatim");
    let j = out.json();
    assert_eq!(j["codex"]["model"], "renamed-model");
    // Validated only by enumeration/regex in the launch schema:
    let schema_path = common::repo_root().join(SCHEMA_REL_PATH);
    assert!(
        common::validate_json_schema(&schema_path, &j).is_err(),
        "schema should reject renamed-model"
    );
}

#[test]
fn codex_missing_role_skill_fails_closed() {
    let ctx = TestCtx::new("lr-codex-no-skill");
    let fixture = FixtureRoot::new();
    ctx.make_codex_stub();
    fs::remove_file(fixture.path().join("skills/loom-researcher/SKILL.md")).expect("remove skill");
    let out = ctx.launch_fixture_codex(&fixture, &["codex", "researcher"]);
    assert_status(&out, 2, "missing codex role skill");
    assert!(
        out.combined.contains("codex role skill is missing"),
        "output: {}",
        out.combined
    );
}

#[test]
fn codex_missing_launch_descriptor_schema_fails_closed() {
    let ctx = TestCtx::new("lr-codex-no-schema");
    let fixture = FixtureRoot::new();
    ctx.make_codex_stub();
    fs::remove_file(
        fixture
            .path()
            .join("schemas/loom-role-launch-v1.schema.json"),
    )
    .expect("remove schema");
    let out = ctx.launch_fixture_codex(&fixture, &["codex", "researcher"]);
    assert_status(&out, 2, "missing launch descriptor schema");
    assert!(
        out.combined.contains("launch descriptor schema is missing"),
        "output: {}",
        out.combined
    );
    assert!(!ctx.codex_record.exists());
}

#[test]
fn codex_symlinked_launch_descriptor_schema_fails_closed() {
    let ctx = TestCtx::new("lr-codex-sym-schema");
    let fixture = FixtureRoot::new();
    ctx.make_codex_stub();
    let schema = fixture
        .path()
        .join("schemas/loom-role-launch-v1.schema.json");
    let real = fixture.path().join("schemas/real.json");
    fs::rename(&schema, &real).expect("rename schema");
    symlink("real.json", &schema).expect("symlink schema");
    let out = ctx.launch_fixture_codex(&fixture, &["codex", "researcher"]);
    assert_status(&out, 2, "symlinked launch descriptor schema");
    assert!(
        out.combined.contains("launch descriptor schema is missing"),
        "output: {}",
        out.combined
    );
    assert!(!ctx.codex_record.exists());
}

#[test]
fn red_green_matrix_schema_tampering_flips_valid_codex_to_reject() {
    let ctx = TestCtx::new("lr-rg-codex");
    let fixture = FixtureRoot::new();
    ctx.make_codex_stub();
    let ok = ctx.launch_fixture_codex(&fixture, &["codex", "researcher"]);
    assert_status(&ok, 0, "valid codex fixture before tamper");
    fixture.edit_json("adapters/compatibility/v0.4.1.json", |v| {
        v["schema"] = json!("bogus");
    });
    let bad = ctx.launch_fixture_codex(&fixture, &["codex", "researcher"]);
    assert_status(&bad, 2, "tampered codex matrix rejected");
}

// ---------------------------------------------------------------------------
// Release binding: --release is a pin to the product release (ADR 0032 E1)
// ---------------------------------------------------------------------------

#[test]
fn release_no_flag_and_pinned_release_emit_equivalent_descriptors() {
    let ctx = TestCtx::new("lr-rel-equiv");
    let fixture = FixtureRoot::new();
    ctx.make_codex_stub();
    let extra = [("LOOM_LAUNCH_ROLE_CODEX_BIN", Some(ctx.codex_stub_str()))];

    let shim_dir = fixture.path().join("bin");
    for client in ["claude", "codex", "antigravity"] {
        for role in ROLES {
            let default_out = ctx.run_direct_only(Some(&shim_dir), &[client, role], None, &extra);
            assert_status(&default_out, 0, &format!("default {client} {role}"));

            let pinned_out = ctx.run_direct_only(
                Some(&shim_dir),
                &[client, role, "--release", "0.4.1"],
                None,
                &extra,
            );
            assert_status(&pinned_out, 0, &format!("pinned {client} {role}"));

            let default_json = default_out.json();
            let pinned_json = pinned_out.json();
            assert_valid_schema(&default_json);
            assert_valid_schema(&pinned_json);

            assert_eq!(
                normalize_without_cold_id(&default_json),
                normalize_without_cold_id(&pinned_json),
                "normalized descriptor mismatch for {client} {role}"
            );

            let cid1 = default_json["coldId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .expect("default coldId");
            let cid2 = pinned_json["coldId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .expect("pinned coldId");
            assert_ne!(cid1, cid2, "coldId reused for {client} {role}");

            if client == "codex" {
                let (want_model, want_effort) = match role {
                    "researcher" => ("gpt-6.1-terra", "low"),
                    "developer" => ("gpt-6.1-terra", "medium"),
                    _ => ("gpt-6.1-sol", "high"),
                };
                assert_eq!(default_json["codex"]["model"], want_model);
                assert_eq!(default_json["codex"]["effort"], want_effort);
            }
        }
    }
}

#[test]
fn release_prior_releases_fail_closed_before_matrix_read() {
    let ctx = TestCtx::new("lr-rel-prior");
    let fixture = FixtureRoot::new();
    ctx.make_codex_stub();
    for prior in ["0.2.0", "0.3.0", "0.4.0"] {
        let out = ctx.run_with_parity(
            Some(&fixture.shim_path()),
            &["codex", "researcher", "--release", prior],
            None,
            &[("LOOM_LAUNCH_ROLE_CODEX_BIN", Some(ctx.codex_stub_str()))],
        );
        assert_status(&out, 2, &format!("prior release {prior}"));
        assert!(out.combined.contains("--release"), "{}", out.combined);
        assert!(out.combined.contains("0.4.1"), "{}", out.combined);
        assert!(
            !out.combined.contains("loom-role-launch/v1"),
            "{}",
            out.combined
        );
        assert!(!out.combined.contains("gpt-5.6"), "{}", out.combined);
        assert!(
            !out.combined.contains("compatibility matrix"),
            "{}",
            out.combined
        );
        assert!(!ctx.codex_record.exists());
    }
}

#[test]
fn release_loom_compatibility_release_env_is_ignored() {
    let ctx = TestCtx::new("lr-rel-env-ignored");
    ctx.make_codex_stub();
    let out = ctx.launch_env(
        &[
            ("LOOM_LAUNCH_ROLE_CODEX_BIN", Some(ctx.codex_stub_str())),
            ("LOOM_COMPATIBILITY_RELEASE", Some("0.2.0")),
        ],
        &["codex", "researcher"],
    );
    assert_status(&out, 0, "LOOM_COMPATIBILITY_RELEASE ignored");
    assert_eq!(out.json()["codex"]["model"], "gpt-6.1-terra");
}

#[test]
fn release_bound_release_equals_version_in_both_plugin_manifests() {
    let repo = common::repo_root();
    let shim_src = fs::read_to_string(repo.join(SHIM_REL_PATH)).expect("read shim");
    let re = Regex::new(r#"(?m)^DEFAULT_COMPATIBILITY_RELEASE="([^"]+)"$"#).unwrap();
    let bound = re
        .captures(&shim_src)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str())
        .expect("DEFAULT_COMPATIBILITY_RELEASE in shim");
    assert!(!bound.is_empty());

    let claude_manifest: Value = serde_json::from_str(
        &fs::read_to_string(repo.join("plugins/loom/.claude-plugin/plugin.json"))
            .expect("read claude manifest"),
    )
    .expect("parse claude manifest");
    let codex_manifest: Value = serde_json::from_str(
        &fs::read_to_string(repo.join("plugins/loom/.codex-plugin/plugin.json"))
            .expect("read codex manifest"),
    )
    .expect("parse codex manifest");

    let claude_v = claude_manifest["version"].as_str().expect("claude version");
    let codex_v = codex_manifest["version"].as_str().expect("codex version");
    assert_eq!(bound, claude_v);
    assert_eq!(bound, codex_v);
    assert_eq!(loom::launch_role::DEFAULT_COMPATIBILITY_RELEASE, claude_v);

    let ctx = TestCtx::new("lr-rel-manifest");
    let out = ctx.launch(&["claude", "researcher", "--release", claude_v]);
    assert_status(&out, 0, "pinned release equals manifest version");
}

#[test]
fn release_malformed_values_fail_closed_with_exit_2() {
    let ctx = TestCtx::new("lr-rel-malformed");
    for v in ["0.2", "v0.2.0", "../0.2.0", "0.2.0/../0.3.0", ""] {
        let out = ctx.launch(&["claude", "researcher", "--release", v]);
        assert_status(&out, 2, &format!("malformed --release {v:?}"));
        assert!(out.combined.contains("--release"), "{}", out.combined);
        assert!(
            !out.combined.contains("loom-role-launch/v1"),
            "{}",
            out.combined
        );
    }
}

#[test]
fn release_future_release_fails_closed_with_pin_message() {
    let ctx = TestCtx::new("lr-rel-future");
    let fixture = FixtureRoot::new();
    let out = ctx.launch_fixture(&fixture, &["claude", "researcher", "--release", "0.5.0"]);
    assert_status(&out, 2, "future --release 0.5.0");
    assert!(out.combined.contains("--release"), "{}", out.combined);
    assert!(out.combined.contains("0.4.1"), "{}", out.combined);
    assert!(
        !out.combined.contains("loom-role-launch/v1"),
        "{}",
        out.combined
    );
}

#[test]
fn release_matrix_version_mismatch_0_5_0_fails_closed() {
    let ctx = TestCtx::new("lr-rel-matrix-mismatch");
    let fixture = FixtureRoot::new();
    fixture.edit_json("adapters/compatibility/v0.4.1.json", |v| {
        v["version"] = json!("0.5.0");
    });
    let out = ctx.launch_fixture(&fixture, &["claude", "researcher"]);
    assert_status(&out, 2, "matrix version 0.5.0 mismatch");
    assert!(
        out.combined.contains("version mismatch"),
        "{}",
        out.combined
    );
}

#[test]
fn release_symlinked_matrix_fails_closed() {
    let ctx = TestCtx::new("lr-rel-sym-matrix");
    let fixture = FixtureRoot::new();
    let outside = ctx.path().join("outside-matrix.json");
    fs::copy(
        common::repo_root().join("plugins/loom/adapters/compatibility/v0.4.1.json"),
        &outside,
    )
    .expect("copy outside matrix");
    let matrix = fixture.path().join("adapters/compatibility/v0.4.1.json");
    fs::remove_file(&matrix).expect("remove matrix");
    symlink(&outside, &matrix).expect("symlink matrix");

    let out = ctx.launch_fixture(&fixture, &["claude", "researcher"]);
    assert_status(&out, 2, "symlinked matrix");
    assert!(out.combined.contains("symlink"), "{}", out.combined);
}

#[test]
fn release_missing_value_or_duplicate_flag_is_usage_error() {
    let ctx = TestCtx::new("lr-rel-usage");
    let out_missing = ctx.launch(&["claude", "researcher", "--release"]);
    assert_status(&out_missing, 1, "--release missing value");

    let out_dup = ctx.launch(&[
        "claude",
        "researcher",
        "--release",
        "0.4.1",
        "--release",
        "0.4.1",
    ]);
    assert_status(&out_dup, 1, "duplicate --release");
}

// ---------------------------------------------------------------------------
// No forbidden environment-only root/vendor guesses
// ---------------------------------------------------------------------------

#[test]
fn static_never_reads_plugin_root_or_codex_home() {
    let repo = common::repo_root();
    let shim_src = fs::read_to_string(repo.join(SHIM_REL_PATH)).expect("read shim");
    let rust_src =
        fs::read_to_string(repo.join("src/launch_role.rs")).expect("read launch_role.rs");
    let re = Regex::new(r"\b(CLAUDE_PLUGIN_ROOT|PLUGIN_ROOT|CODEX_HOME)\b").unwrap();
    assert!(
        !re.is_match(&shim_src),
        "shim must not reference CLAUDE_PLUGIN_ROOT/PLUGIN_ROOT/CODEX_HOME"
    );
    assert!(
        !re.is_match(&rust_src),
        "src/launch_role.rs must not reference CLAUDE_PLUGIN_ROOT/PLUGIN_ROOT/CODEX_HOME"
    );
}

#[test]
fn codex_never_consults_plugin_root_or_codex_home_when_set() {
    let ctx = TestCtx::new("lr-codex-ignore-roots");
    ctx.make_codex_stub();
    let out = ctx.launch_env(
        &[
            ("CLAUDE_PLUGIN_ROOT", Some("/nonexistent")),
            ("PLUGIN_ROOT", Some("/nonexistent")),
            ("CODEX_HOME", Some("/nonexistent")),
            ("LOOM_LAUNCH_ROLE_CODEX_BIN", Some(ctx.codex_stub_str())),
        ],
        &["codex", "researcher"],
    );
    assert_status(&out, 0, "ignores CLAUDE_PLUGIN_ROOT/PLUGIN_ROOT/CODEX_HOME");
}

// ---------------------------------------------------------------------------
// Working-directory independence
// ---------------------------------------------------------------------------

#[test]
fn claude_launch_independent_of_caller_cwd() {
    let ctx = TestCtx::new("lr-cwd-claude");
    let out = ctx.run_with_parity(
        None,
        &["claude", "researcher"],
        Some(Path::new("/tmp")),
        &[],
    );
    assert_status(&out, 0, "claude launch from /tmp");
    assert_eq!(out.json()["role"], "researcher");
}

#[test]
fn codex_launch_independent_of_caller_cwd() {
    let ctx = TestCtx::new("lr-cwd-codex");
    ctx.make_codex_stub();
    let out = ctx.run_with_parity(
        None,
        &["codex", "researcher"],
        Some(Path::new("/tmp")),
        &[("LOOM_LAUNCH_ROLE_CODEX_BIN", Some(ctx.codex_stub_str()))],
    );
    assert_status(&out, 0, "codex launch from /tmp");
    assert_eq!(out.json()["role"], "researcher");
}

// ---------------------------------------------------------------------------
// Antigravity positive & negative paths
// ---------------------------------------------------------------------------

#[test]
fn antigravity_researcher_launches_on_economy_flash_with_subagent_tools_disabled() {
    let ctx = TestCtx::new("lr-agy-res");
    let out = ctx.launch(&["antigravity", "researcher"]);
    assert_status(&out, 0, "antigravity researcher");
    let j = out.json();
    assert_valid_schema(&j);
    assert_eq!(j["client"], "antigravity");
    assert_eq!(j["role"], "researcher");
    assert_eq!(j["profile"], "Economy");
    assert_eq!(j["antigravity"]["model"], "flash");
    assert_eq!(j["antigravity"]["enableSubagentTools"], false);
    assert_eq!(j["antigravity"]["enableWriteTools"], true);
    assert_eq!(j["cold"], true);
    assert_eq!(j["delegation"], false);
    assert_eq!(j["antigravity"]["environment"]["LOOM_ROLE"], "researcher");

    let expected_role =
        fs::canonicalize(common::repo_root().join("plugins/loom/roles/researcher.md"))
            .expect("canonical role path");
    assert_eq!(
        j["antigravity"]["rolePromptPath"],
        expected_role.to_str().unwrap()
    );
    assert_eq!(
        j["antigravity"]["rolePromptSha256"],
        common::sha256_file(&expected_role)
    );
}

#[test]
fn antigravity_developer_launches_on_standard_inherit() {
    let ctx = TestCtx::new("lr-agy-dev");
    let out = ctx.launch(&["antigravity", "developer"]);
    assert_status(&out, 0, "antigravity developer");
    let j = out.json();
    assert_valid_schema(&j);
    assert_eq!(j["profile"], "Standard");
    assert_eq!(j["antigravity"]["model"], "inherit");
    let expected_role =
        fs::canonicalize(common::repo_root().join("plugins/loom/roles/developer.md"))
            .expect("canonical role path");
    assert_eq!(
        j["antigravity"]["rolePromptSha256"],
        common::sha256_file(&expected_role)
    );
}

#[test]
fn antigravity_planner_and_evaluators_launch_on_deep_review_pro() {
    let ctx = TestCtx::new("lr-agy-deep");
    for role in ["planner", "plan-evaluator", "code-evaluator"] {
        let out = ctx.launch(&["antigravity", role]);
        assert_status(&out, 0, &format!("antigravity {role}"));
        let j = out.json();
        assert_valid_schema(&j);
        assert_eq!(j["profile"], "Deep review");
        assert_eq!(j["antigravity"]["model"], "pro");
        let expected_role = fs::canonicalize(
            common::repo_root()
                .join("plugins/loom/roles")
                .join(format!("{role}.md")),
        )
        .expect("canonical role path");
        assert_eq!(
            j["antigravity"]["rolePromptSha256"],
            common::sha256_file(&expected_role)
        );
    }
}

#[test]
fn antigravity_missing_canonical_role_contract_fails_closed() {
    let ctx = TestCtx::new("lr-agy-missing-role");
    let fixture = FixtureRoot::new();

    // Verify prompt SHA-256 tracks content edits before tampering/removal.
    let before = ctx.launch_fixture(&fixture, &["antigravity", "researcher"]);
    assert_status(&before, 0, "antigravity valid role prompt");
    let sha_before = before.json()["antigravity"]["rolePromptSha256"]
        .as_str()
        .unwrap()
        .to_string();
    let role_file = fixture.path().join("roles/researcher.md");
    let orig = fs::read_to_string(&role_file).expect("read role file");
    common::write_file(&role_file, &format!("{orig}\n<!-- modified -->\n"));
    let after = ctx.launch_fixture(&fixture, &["antigravity", "researcher"]);
    assert_status(&after, 0, "antigravity edited role prompt");
    let sha_after = after.json()["antigravity"]["rolePromptSha256"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(sha_before, sha_after);
    assert_eq!(sha_after, common::sha256_file(&role_file));

    // Symlinked role prompt fails closed.
    let outside_role = ctx.path().join("outside-role.md");
    common::write_file(&outside_role, &orig);
    fs::remove_file(&role_file).expect("remove role file for symlink test");
    symlink(&outside_role, &role_file).expect("symlink role file");
    let sym_out = ctx.launch_fixture(&fixture, &["antigravity", "researcher"]);
    assert_status(&sym_out, 2, "symlinked canonical role contract");
    assert!(
        sym_out
            .combined
            .contains("canonical role contract is missing or symlinked"),
        "{}",
        sym_out.combined
    );

    // Missing role prompt fails closed.
    fs::remove_file(&role_file).expect("remove symlinked role file");
    let out = ctx.launch_fixture(&fixture, &["antigravity", "researcher"]);
    assert_status(&out, 2, "missing canonical role contract");
    assert!(
        out.combined.contains("canonical role contract is missing"),
        "{}",
        out.combined
    );
}

// ---------------------------------------------------------------------------
// Herdr retired (ADR 0031 §7): herdr is not a launchable client or author client
// ---------------------------------------------------------------------------

#[test]
fn herdr_retired_client_is_usage_error_and_author_client_rejected() {
    let ctx = TestCtx::new("lr-herdr");
    let out_client = ctx.launch(&["herdr", "researcher"]);
    assert_status(&out_client, 1, "retired herdr client");

    let out_author = ctx.launch(&["claude", "plan-evaluator", "--author-client", "herdr"]);
    assert_status(&out_author, 2, "retired herdr author-client");
}

// ---------------------------------------------------------------------------
// Cross-family evaluation guards & multi-client routing
// ---------------------------------------------------------------------------

#[test]
fn cross_family_author_client_same_family_rejection() {
    let ctx = TestCtx::new("lr-cf-same");
    let out_claude = ctx.launch(&["claude", "plan-evaluator", "--author-client", "claude"]);
    assert_status(&out_claude, 2, "claude same-family");
    assert!(
        out_claude.combined.contains(
            "cross-family evaluation violation: plan-evaluator client (claude) matches author client (claude)"
        ),
        "{}",
        out_claude.combined
    );

    ctx.make_codex_stub();
    let out_codex = ctx.launch_codex(&["codex", "code-evaluator", "--author-client", "codex"]);
    assert_status(&out_codex, 2, "codex same-family");
    assert!(
        out_codex.combined.contains(
            "cross-family evaluation violation: code-evaluator client (codex) matches author client (codex)"
        ),
        "{}",
        out_codex.combined
    );
    assert!(!ctx.codex_record.exists());

    let out_agy = ctx.launch(&[
        "antigravity",
        "plan-evaluator",
        "--author-client",
        "antigravity",
    ]);
    assert_status(&out_agy, 2, "antigravity same-family");
    assert!(
        out_agy.combined.contains(
            "cross-family evaluation violation: plan-evaluator client (antigravity) matches author client (antigravity)"
        ),
        "{}",
        out_agy.combined
    );
}

#[test]
fn cross_family_author_client_cross_family_acceptance() {
    let ctx = TestCtx::new("lr-cf-accept");
    ctx.make_codex_stub();
    let out_codex = ctx.launch_codex(&["codex", "plan-evaluator", "--author-client", "claude"]);
    assert_status(&out_codex, 0, "codex evaluating claude");
    let jc = out_codex.json();
    assert_valid_schema(&jc);
    assert_eq!(jc["client"], "codex");
    assert_eq!(jc["role"], "plan-evaluator");
    assert_eq!(jc["authorClient"], "claude");
    assert_eq!(jc["crossFamilyVerified"], true);

    let out_claude = ctx.launch(&["claude", "code-evaluator", "--author-client", "codex"]);
    assert_status(&out_claude, 0, "claude evaluating codex");
    let jl = out_claude.json();
    assert_valid_schema(&jl);
    assert_eq!(jl["client"], "claude");
    assert_eq!(jl["role"], "code-evaluator");
    assert_eq!(jl["authorClient"], "codex");
    assert_eq!(jl["crossFamilyVerified"], true);
}

#[test]
fn cross_family_require_cross_family_eval_without_author_client_fails_closed() {
    let ctx = TestCtx::new("lr-cf-req-no-author");
    let envs = [("LOOM_REQUIRE_CROSS_FAMILY_EVAL", Some("1"))];

    let out_claude = ctx.launch_env(&envs, &["claude", "plan-evaluator"]);
    assert_status(&out_claude, 2, "require cross-family claude");
    assert!(
        out_claude
            .combined
            .contains("cross-family evaluation required but no author client was supplied"),
        "{}",
        out_claude.combined
    );

    let out_agy = ctx.launch_env(&envs, &["antigravity", "code-evaluator"]);
    assert_status(&out_agy, 2, "require cross-family antigravity");
    assert!(
        out_agy
            .combined
            .contains("cross-family evaluation required but no author client was supplied"),
        "{}",
        out_agy.combined
    );
}

#[test]
fn cross_family_auto_rotation_is_exhaustive() {
    let ctx = TestCtx::new("lr-cf-auto-rot");
    ctx.make_codex_stub();
    let cases: [(&str, Option<&str>, &str); 5] = [
        ("claude", None, "codex"),
        ("codex", None, "claude"),
        ("antigravity", Some("gemini-4-argon-medium"), "codex"),
        ("antigravity", Some("claude-3-7-sonnet"), "codex"),
        ("antigravity", Some("gpt-6.1-terra"), "claude"),
    ];

    for role in ["plan-evaluator", "code-evaluator"] {
        for (author_client, author_model, want) in cases {
            let mut args = vec!["auto", role, "--author-client", author_client];
            if let Some(m) = author_model {
                args.push("--author-model");
                args.push(m);
            }
            let out = ctx.launch_codex(&args);
            assert_status(&out, 0, &format!("auto {role} {author_client} -> {want}"));
            let j = out.json();
            assert_valid_schema(&j);
            assert_eq!(j["client"], want);
            assert_eq!(j["role"], role);
            assert_eq!(j["authorClient"], author_client);
            assert_eq!(j["crossFamilyVerified"], true);
            assert_ne!(j["client"], "antigravity");
        }
    }

    let missing_author = ctx.launch(&["auto", "plan-evaluator"]);
    assert_status(&missing_author, 2, "auto without author client");
    assert!(
        missing_author
            .combined
            .contains("cross-family evaluation required but no author client was supplied"),
        "{}",
        missing_author.combined
    );
}

#[test]
fn cross_family_routing_file_positive_and_same_family_rejection() {
    let ctx = TestCtx::new("lr-cf-routing");
    let fixture = FixtureRoot::new();
    ctx.make_codex_stub();

    let routing_ok = fixture.path().join("routing-ok.json");
    common::write_file(
        &routing_ok,
        &serde_json::to_string_pretty(&json!({
            "schema": "loom-role-routing/v1",
            "requireCrossFamilyEval": true,
            "routes": {
                "researcher": "antigravity",
                "planner": "claude",
                "plan-evaluator": "codex",
                "developer": "claude",
                "code-evaluator": "codex"
            }
        }))
        .unwrap(),
    );
    let routing_ok_str = routing_ok.to_str().unwrap();

    let out_res = ctx.launch_fixture(
        &fixture,
        &["auto", "researcher", "--routing-file", routing_ok_str],
    );
    assert_status(&out_res, 0, "routed auto researcher");
    let jr = out_res.json();
    assert_valid_schema(&jr);
    assert_eq!(jr["client"], "antigravity");
    assert_eq!(jr["role"], "researcher");

    let out_eval = ctx.launch_fixture_codex(
        &fixture,
        &["auto", "plan-evaluator", "--routing-file", routing_ok_str],
    );
    assert_status(&out_eval, 0, "routed auto plan-evaluator");
    let je = out_eval.json();
    assert_valid_schema(&je);
    assert_eq!(je["client"], "codex");
    assert_eq!(je["authorClient"], "claude");
    assert_eq!(je["crossFamilyVerified"], true);

    let routing_bad_plan = fixture.path().join("routing-bad-plan.json");
    common::write_file(
        &routing_bad_plan,
        &serde_json::to_string_pretty(&json!({
            "schema": "loom-role-routing/v1",
            "requireCrossFamilyEval": true,
            "routes": {
                "researcher": "antigravity",
                "planner": "claude",
                "plan-evaluator": "claude",
                "developer": "claude",
                "code-evaluator": "codex"
            }
        }))
        .unwrap(),
    );
    let out_bad_plan = ctx.launch_fixture(
        &fixture,
        &[
            "auto",
            "plan-evaluator",
            "--routing-file",
            routing_bad_plan.to_str().unwrap(),
        ],
    );
    assert_status(&out_bad_plan, 2, "routing-bad-plan rejected");
    assert!(
        out_bad_plan.combined.contains(
            "cross-family evaluation violation: plan-evaluator client (claude) matches author client (claude)"
        ),
        "{}",
        out_bad_plan.combined
    );

    let routing_bad_code = fixture.path().join("routing-bad-code.json");
    common::write_file(
        &routing_bad_code,
        &serde_json::to_string_pretty(&json!({
            "schema": "loom-role-routing/v1",
            "requireCrossFamilyEval": true,
            "routes": {
                "researcher": "antigravity",
                "planner": "claude",
                "plan-evaluator": "codex",
                "developer": "codex",
                "code-evaluator": "codex"
            }
        }))
        .unwrap(),
    );
    let out_bad_code = ctx.launch_fixture_codex(
        &fixture,
        &[
            "auto",
            "code-evaluator",
            "--routing-file",
            routing_bad_code.to_str().unwrap(),
        ],
    );
    assert_status(&out_bad_code, 2, "routing-bad-code rejected");
    assert!(
        out_bad_code.combined.contains(
            "cross-family evaluation violation: code-evaluator client (codex) matches author client (codex)"
        ),
        "{}",
        out_bad_code.combined
    );
}

// ---------------------------------------------------------------------------
// Model/effort resolution (ADR 0027): flags > repo config > ambient > matrix
// ---------------------------------------------------------------------------

#[test]
fn model_codex_inherits_ambient_gpt_6_1_model_from_config_toml() {
    let ctx = TestCtx::new("lr-model-ambient");
    ctx.make_codex_stub();
    ctx.write_codex_config(&[
        "# user config",
        r#"model = "gpt-6.1-sol"  # pinned"#,
        r#"model_reasoning_effort = "low""#,
        "[profiles.x]",
        r#"model = "bogus""#,
    ]);
    let out = ctx.launch_codex(&["codex", "researcher"]);
    assert_status(&out, 0, "ambient codex config");
    let j = out.json();
    assert_valid_schema(&j);
    assert_eq!(j["codex"]["model"], "gpt-6.1-sol");
    assert_eq!(j["codex"]["effort"], "low");
}

#[test]
fn model_flags_override_ambient_config_and_are_emitted() {
    let ctx = TestCtx::new("lr-model-flags-override");
    ctx.make_codex_stub();
    ctx.write_codex_config(&[r#"model = "gpt-6.1-sol""#]);
    let out = ctx.launch_codex(&[
        "codex",
        "planner",
        "--model",
        "gpt-6.1-terra",
        "--effort",
        "low",
    ]);
    assert_status(&out, 0, "flags override ambient");
    let j = out.json();
    assert_valid_schema(&j);
    assert_eq!(j["codex"]["model"], "gpt-6.1-terra");
    assert_eq!(j["codex"]["effort"], "low");
    let rec = ctx.read_record();
    assert!(
        rec.contains("ARG:model_reasoning_effort=low"),
        "record:\n{rec}"
    );
}

#[test]
fn model_repo_config_outranks_ambient_and_flags_outrank_repo() {
    let ctx = TestCtx::new("lr-model-precedence");
    ctx.make_codex_stub();
    ctx.write_codex_config(&[r#"model = "gpt-6.1-sol""#]);
    let proj = ctx.path().join("proj");
    common::write_file(
        &proj.join(".docs/loom-models.json"),
        r#"{"codex":{"model":"gpt-6.1-terra","effort":"medium"}}"#,
    );
    let extra = [("LOOM_LAUNCH_ROLE_CODEX_BIN", Some(ctx.codex_stub_str()))];

    let out_repo = ctx.run_with_parity(None, &["codex", "planner"], Some(&proj), &extra);
    assert_status(&out_repo, 0, "repo config overrides ambient");
    let jr = out_repo.json();
    assert_valid_schema(&jr);
    assert_eq!(jr["codex"]["model"], "gpt-6.1-terra");
    assert_eq!(jr["codex"]["effort"], "medium");

    let out_flag = ctx.run_with_parity(
        None,
        &[
            "codex",
            "planner",
            "--model",
            "gpt-6.1-sol",
            "--effort",
            "high",
        ],
        Some(&proj),
        &extra,
    );
    assert_status(&out_flag, 0, "flags override repo config");
    let jf = out_flag.json();
    assert_valid_schema(&jf);
    assert_eq!(jf["codex"]["model"], "gpt-6.1-sol");
    assert_eq!(jf["codex"]["effort"], "high");
}

#[test]
fn model_corrupt_or_invalid_repo_config_fails_closed() {
    let ctx = TestCtx::new("lr-model-bad-repo");
    let proj = ctx.path().join("proj");
    let cfg = proj.join(".docs/loom-models.json");

    common::write_file(&cfg, "{not json");
    let out_corrupt = ctx.run_with_parity(None, &["codex", "planner"], Some(&proj), &[]);
    assert_status(&out_corrupt, 2, "corrupt repo config");

    common::write_file(&cfg, r#"{"codex":{"model":"bad@model"}}"#);
    let out_invalid = ctx.run_with_parity(None, &["codex", "planner"], Some(&proj), &[]);
    assert_status(&out_invalid, 2, "invalid model in repo config");
}

#[test]
fn model_emitted_launches_validate_against_launch_schema() {
    let ctx = TestCtx::new("lr-model-schema");
    ctx.make_codex_stub();
    let schema_path = common::repo_root().join(SCHEMA_REL_PATH);

    let codex_doc = ctx
        .launch_codex(&["codex", "planner", "--model", "gpt-6.1-sol"])
        .json();
    assert_valid_schema(&codex_doc);

    let agy_doc = ctx.launch(&["antigravity", "planner"]).json();
    assert_valid_schema(&agy_doc);

    let agy_cross_out = ctx.launch(&[
        "antigravity",
        "code-evaluator",
        "--author-client",
        "claude",
        "--model",
        "gemini-4-argon-high",
    ]);
    assert_status(&agy_cross_out, 0, "antigravity cross-family");
    let agy_cross_doc = agy_cross_out.json();
    assert_eq!(agy_cross_doc["crossFamilyVerified"], true);
    assert_eq!(agy_cross_doc["authorFamily"], "anthropic");
    assert_eq!(agy_cross_doc["evaluatorFamily"], "google");
    assert_valid_schema(&agy_cross_doc);

    let codex_cross_doc = ctx
        .launch_codex(&["codex", "plan-evaluator", "--author-client", "claude"])
        .json();
    assert_valid_schema(&codex_cross_doc);

    let claude_cross_doc = ctx
        .launch(&["claude", "code-evaluator", "--author-client", "codex"])
        .json();
    assert_valid_schema(&claude_cross_doc);

    // Confirm the validator rejects unknown fields (so passing above is meaningful).
    let mut bad_doc = agy_cross_doc;
    bad_doc["bogus"] = json!(1);
    assert!(
        common::validate_json_schema(&schema_path, &bad_doc).is_err(),
        "schema validator must reject unknown field 'bogus'"
    );
}

#[test]
fn model_ambient_reasoning_effort_honored() {
    let ctx = TestCtx::new("lr-model-ambient-effort");
    ctx.make_codex_stub();
    ctx.write_codex_config(&[r#"model_reasoning_effort = "low""#]);
    let out = ctx.launch_codex(&["codex", "planner"]);
    assert_status(&out, 0, "ambient reasoning effort");
    assert_eq!(out.json()["codex"]["effort"], "low");
    let rec = ctx.read_record();
    assert!(
        rec.contains("ARG:model_reasoning_effort=low"),
        "record:\n{rec}"
    );
}

#[test]
fn model_invalid_ambient_reasoning_effort_fails_closed() {
    let ctx = TestCtx::new("lr-model-bad-ambient-effort");
    ctx.make_codex_stub();
    ctx.write_codex_config(&[r#"model_reasoning_effort = "xhigh""#]);
    let out = ctx.launch_codex(&["codex", "planner"]);
    assert_status(&out, 2, "invalid ambient reasoning effort");
}

#[test]
fn model_explicit_empty_model_fails_closed() {
    let ctx = TestCtx::new("lr-model-empty");
    ctx.make_codex_stub();
    let out_codex = ctx.launch_codex(&["codex", "planner", "--model", ""]);
    assert_status(&out_codex, 2, "codex empty --model");
    let out_agy = ctx.launch(&["antigravity", "developer", "--model", ""]);
    assert_status(&out_agy, 2, "antigravity empty --model");
}

#[test]
fn model_explicit_empty_effort_fails_closed() {
    let ctx = TestCtx::new("lr-effort-empty");
    ctx.make_codex_stub();
    let out = ctx.launch_codex(&["codex", "planner", "--effort", ""]);
    assert_status(&out, 2, "codex empty --effort");
}

#[test]
fn model_antigravity_maps_deep_review_to_cached_opus_high_variant() {
    let ctx = TestCtx::new("lr-agy-cache-map");
    ctx.write_agy_cache(
        now_epoch(),
        &[
            "claude-opus-5-5-low",
            "claude-opus-5-5-high",
            "gemini-3.8-flash-high",
        ],
    );
    let out_high = ctx.launch(&["antigravity", "planner"]);
    assert_status(&out_high, 0, "antigravity cached opus high");
    let jh = out_high.json();
    assert_valid_schema(&jh);
    assert_eq!(jh["antigravity"]["model"], "claude-opus-5-5-high");

    let out_low = ctx.launch(&["antigravity", "planner", "--effort", "low"]);
    assert_status(&out_low, 0, "antigravity cached opus low");
    let jl = out_low.json();
    assert_valid_schema(&jl);
    assert_eq!(jl["antigravity"]["model"], "claude-opus-5-5-low");
}

#[test]
fn model_antigravity_explicit_model_verbatim_and_invalid_fails_closed() {
    let ctx = TestCtx::new("lr-agy-explicit");
    ctx.write_agy_cache(now_epoch(), &["claude-opus-5-5-high"]);

    let out_ok = ctx.launch(&["antigravity", "planner", "--model", "custom-model.1"]);
    assert_status(&out_ok, 0, "antigravity explicit custom model");
    let j = out_ok.json();
    assert_valid_schema(&j);
    assert_eq!(j["antigravity"]["model"], "custom-model.1");

    let out_empty = ctx.launch(&["antigravity", "planner", "--model", ""]);
    assert_status(&out_empty, 2, "antigravity empty --model");

    let out_bad = ctx.launch(&["antigravity", "planner", "--model", r#"bad"model"#]);
    assert_status(&out_bad, 2, "antigravity malformed --model");
}

#[test]
fn model_stale_cache_triggers_discovery_and_atomic_owner_only_rewrite() {
    let ctx = TestCtx::new("lr-agy-stale-cache");
    ctx.make_agy_stub();
    ctx.write_agy_cache(now_epoch() - 90_000, &["old-model-high"]);

    // Stateful: discovery refreshes the stale cache on first invocation.
    let out = ctx.run_shim_only(
        None,
        &["antigravity", "planner"],
        None,
        &[("LOOM_LAUNCH_ROLE_AGY_BIN", Some(ctx.agy_stub_str()))],
    );
    assert_status(&out, 0, "stale cache triggers agy discovery");
    let j = out.json();
    assert_valid_schema(&j);
    assert_eq!(j["antigravity"]["model"], "claude-opus-5-5-high");

    let cache_file = ctx.agy_cache_path();
    let meta = fs::symlink_metadata(&cache_file).expect("stat refreshed cache");
    assert!(!meta.file_type().is_symlink());
    assert_eq!(
        meta.mode() & 0o777,
        0o600,
        "cache file must be owner-only 0600"
    );
    let cache_json: Value =
        serde_json::from_str(&fs::read_to_string(&cache_file).expect("read cache"))
            .expect("parse refreshed cache");
    let models = cache_json["models"]
        .as_array()
        .expect("models array in cache");
    assert!(models.iter().any(|m| m == "claude-opus-5-5-high"));

    let file_count = fs::read_dir(cache_file.parent().unwrap())
        .expect("read cache dir")
        .filter_map(Result::ok)
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .count();
    assert_eq!(file_count, 1, "must leave no temporary files in cache dir");

    // Also verify direct `loom launch-role` performs identical atomic discovery.
    let direct_ctx = TestCtx::new("lr-agy-stale-direct");
    direct_ctx.make_agy_stub();
    direct_ctx.write_agy_cache(now_epoch() - 90_000, &["old-model-high"]);
    let d_out = direct_ctx.run_direct_only(
        None,
        &["antigravity", "planner"],
        None,
        &[("LOOM_LAUNCH_ROLE_AGY_BIN", Some(direct_ctx.agy_stub_str()))],
    );
    assert_status(&d_out, 0, "direct stale cache discovery");
    assert_eq!(d_out.json()["antigravity"]["model"], "claude-opus-5-5-high");
    let d_meta = fs::symlink_metadata(direct_ctx.agy_cache_path()).expect("stat direct cache");
    assert_eq!(d_meta.mode() & 0o777, 0o600);
}

#[test]
fn model_fresh_cache_used_without_invoking_agy() {
    let ctx = TestCtx::new("lr-agy-fresh-cache");
    ctx.make_agy_stub();
    ctx.write_agy_cache(now_epoch(), &["claude-opus-5-5-high"]);
    let bash = common::test_bash();
    common::write_cached_stub(&ctx.agy_stub, &format!("#!{}\nexit 1\n", bash.display()));
    let out = ctx.launch_env(
        &[("LOOM_LAUNCH_ROLE_AGY_BIN", Some(ctx.agy_stub_str()))],
        &["antigravity", "planner"],
    );
    assert_status(&out, 0, "fresh cache skips agy");
    let j = out.json();
    assert_valid_schema(&j);
    assert_eq!(j["antigravity"]["model"], "claude-opus-5-5-high");
}

#[test]
fn model_missing_corrupted_or_group_readable_agy_cache_falls_back() {
    let ctx = TestCtx::new("lr-agy-fallback");

    // 1. Missing cache
    let out_missing = ctx.launch(&["antigravity", "planner"]);
    assert_status(&out_missing, 0, "missing cache fallback");
    assert_eq!(out_missing.json()["antigravity"]["model"], "pro");

    // 2. Corrupted cache
    let cache_path = ctx.agy_cache_path();
    common::write_file(&cache_path, "garbage");
    fs::set_permissions(&cache_path, fs::Permissions::from_mode(0o600)).expect("chmod 600");
    let out_corrupt = ctx.launch(&["antigravity", "researcher"]);
    assert_status(&out_corrupt, 0, "corrupted cache fallback");
    assert_eq!(out_corrupt.json()["antigravity"]["model"], "flash");

    // 3. Group/world-readable cache
    ctx.write_agy_cache(now_epoch(), &["claude-opus-5-5-high"]);
    fs::set_permissions(&cache_path, fs::Permissions::from_mode(0o644)).expect("chmod 644");
    let out_perms = ctx.launch(&["antigravity", "planner"]);
    assert_status(&out_perms, 0, "group-readable cache fallback");
    assert_eq!(out_perms.json()["antigravity"]["model"], "pro");
}

#[test]
fn model_claude_model_selects_tier_selector_others_fail_closed() {
    let ctx = TestCtx::new("lr-model-claude");
    let out_ok = ctx.launch(&["claude", "researcher", "--model", "haiku"]);
    assert_status(&out_ok, 0, "claude --model haiku");
    assert_eq!(out_ok.json()["claude"]["selector"], "haiku");

    let out_bad = ctx.launch(&["claude", "researcher", "--model", "gpt-6.1-sol"]);
    assert_status(&out_bad, 2, "claude non-tier --model rejected");
}

#[test]
fn model_invalid_effort_fails_closed() {
    let ctx = TestCtx::new("lr-effort-invalid");
    let out_claude = ctx.launch(&["claude", "researcher", "--effort", "foo"]);
    assert_status(&out_claude, 2, "claude invalid --effort");

    ctx.make_codex_stub();
    let out_codex = ctx.launch_codex(&["codex", "researcher", "--effort", "foo"]);
    assert_status(&out_codex, 2, "codex invalid --effort");
    assert!(!ctx.codex_record.exists());
}

#[test]
fn model_invalid_model_for_codex_fails_closed() {
    let ctx = TestCtx::new("lr-codex-invalid-model");
    ctx.make_codex_stub();
    let out_at = ctx.launch_codex(&["codex", "researcher", "--model", "invalid@model"]);
    assert_status(&out_at, 2, "codex invalid@model");

    let out_4o = ctx.launch_codex(&["codex", "researcher", "--model", "gpt-4o"]);
    assert_status(&out_4o, 2, "codex unsupported gpt-4o");
    assert!(!ctx.codex_record.exists());
}

#[test]
fn model_unsupported_or_malformed_ambient_codex_model_fails_closed() {
    let ctx = TestCtx::new("lr-codex-bad-ambient");
    ctx.make_codex_stub();

    ctx.write_codex_config(&[r#"model = "gpt-4o""#]);
    let out_4o = ctx.launch_codex(&["codex", "researcher"]);
    assert_status(&out_4o, 2, "unsupported ambient gpt-4o");

    ctx.write_codex_config(&["model = gpt-6.1-sol"]);
    let out_unquoted = ctx.launch_codex(&["codex", "researcher"]);
    assert_status(&out_unquoted, 2, "malformed unquoted ambient model");
    assert!(!ctx.codex_record.exists());
}

#[test]
fn model_cross_family_evaluation_still_enforced_with_overrides() {
    let ctx = TestCtx::new("lr-model-cf-override");
    let out = ctx.launch(&[
        "codex",
        "code-evaluator",
        "--author-client",
        "codex",
        "--model",
        "gpt-6.1-sol",
    ]);
    assert_status(&out, 2, "same-family rejected even with --model");
    assert!(
        out.combined.contains("cross-family evaluation violation"),
        "{}",
        out.combined
    );
}

// ---------------------------------------------------------------------------
// Cross-family model family extraction & routing persistence
// ---------------------------------------------------------------------------

#[test]
fn cross_family_model_family_extraction_across_all_four_families() {
    let ctx = TestCtx::new("lr-cf-4-families");
    ctx.make_codex_stub();

    // 1. anthropic
    let out_anth = ctx.launch_codex(&[
        "codex",
        "plan-evaluator",
        "--author-client",
        "antigravity",
        "--author-model",
        "claude-3-7-sonnet",
    ]);
    assert_status(&out_anth, 0, "anthropic author family");
    let ja = out_anth.json();
    assert_valid_schema(&ja);
    assert_eq!(ja["authorFamily"], "anthropic");
    assert_eq!(ja["evaluatorFamily"], "openai");

    // 2. openai
    let out_oai = ctx.launch(&[
        "claude",
        "code-evaluator",
        "--author-client",
        "antigravity",
        "--author-model",
        "gpt-6.1-terra",
    ]);
    assert_status(&out_oai, 0, "openai author family");
    let jo = out_oai.json();
    assert_valid_schema(&jo);
    assert_eq!(jo["authorFamily"], "openai");
    assert_eq!(jo["evaluatorFamily"], "anthropic");

    // 3. google
    let out_goog = ctx.launch_codex(&[
        "codex",
        "plan-evaluator",
        "--author-client",
        "antigravity",
        "--author-model",
        "gemini-4-argon-medium",
    ]);
    assert_status(&out_goog, 0, "google author family");
    let jg = out_goog.json();
    assert_valid_schema(&jg);
    assert_eq!(jg["authorFamily"], "google");
    assert_eq!(jg["evaluatorFamily"], "openai");

    // 4. oss
    let out_oss = ctx.launch_codex(&[
        "codex",
        "plan-evaluator",
        "--author-client",
        "antigravity",
        "--author-model",
        "gpt-oss-12b",
    ]);
    assert_status(&out_oss, 0, "oss author family");
    let joss = out_oss.json();
    assert_valid_schema(&joss);
    assert_eq!(joss["authorFamily"], "oss");
    assert_eq!(joss["evaluatorFamily"], "openai");
}

#[test]
fn cross_family_backward_compatibility_for_single_family_authors() {
    let ctx = TestCtx::new("lr-cf-compat");
    ctx.make_codex_stub();

    let out1 = ctx.launch_codex(&["codex", "plan-evaluator", "--author-client", "claude"]);
    assert_status(&out1, 0, "claude author without --author-model");
    let j1 = out1.json();
    assert_valid_schema(&j1);
    assert_eq!(j1["authorFamily"], "anthropic");
    assert_eq!(j1["evaluatorFamily"], "openai");

    let out2 = ctx.launch(&["claude", "code-evaluator", "--author-client", "codex"]);
    assert_status(&out2, 0, "codex author without --author-model");
    let j2 = out2.json();
    assert_valid_schema(&j2);
    assert_eq!(j2["authorFamily"], "openai");
    assert_eq!(j2["evaluatorFamily"], "anthropic");
}

#[test]
fn cross_family_antigravity_claude_model_evaluating_claude_fails_closed() {
    let ctx = TestCtx::new("lr-cf-agy-claude-fail");
    let out = ctx.launch(&[
        "antigravity",
        "plan-evaluator",
        "--author-client",
        "claude",
        "--model",
        "claude-opus-5-5-high",
    ]);
    assert_status(&out, 2, "antigravity running claude evaluating claude");
    assert!(
        out.combined.contains(
            "cross-family evaluation violation: evaluator model family (anthropic) matches author model family (anthropic)"
        ),
        "{}",
        out.combined
    );
}

#[test]
fn cross_family_antigravity_gemini_model_evaluating_claude_succeeds() {
    let ctx = TestCtx::new("lr-cf-agy-gemini-ok");
    let out = ctx.launch(&[
        "antigravity",
        "plan-evaluator",
        "--author-client",
        "claude",
        "--model",
        "gemini-4-argon-high",
    ]);
    assert_status(&out, 0, "antigravity running gemini evaluating claude");
    let j = out.json();
    assert_valid_schema(&j);
    assert_eq!(j["authorClient"], "claude");
    assert_eq!(j["authorFamily"], "anthropic");
    assert_eq!(j["evaluatorFamily"], "google");
    assert_eq!(j["crossFamilyVerified"], true);
}

#[test]
fn cross_family_production_path_orchestrator_capture_persistence_and_handoff() {
    let ctx = TestCtx::new("lr-cf-prod-handoff");
    let fixture = FixtureRoot::new();
    ctx.make_codex_stub();

    let routing_file = fixture.path().join("routing.json");
    common::write_file(
        &routing_file,
        &serde_json::to_string_pretty(&json!({
            "schema": "loom-role-routing/v1",
            "requireCrossFamilyEval": true,
            "routes": {}
        }))
        .unwrap(),
    );
    common::write_file(
        &fixture.path().join(".docs/loom-models.json"),
        r#"{"antigravity":{"model":"gemini-4-argon-medium"}}"#,
    );
    let init = common::git(fixture.path(), &["init", "-q", "."]);
    assert_eq!(init.status, 0, "git init failed: {}", init.combined);

    let rf_str = routing_file.to_str().unwrap();

    // 1. Author launch production path (persists planner and planner-model)
    let out_author = ctx.run_shim_only(
        Some(&fixture.shim_path()),
        &["antigravity", "planner", "--routing-file", rf_str],
        Some(fixture.path()),
        &[],
    );
    assert_status(&out_author, 0, "author launch production path");

    // 2. Assert routing-file persistence
    let rf_val: Value =
        serde_json::from_str(&fs::read_to_string(&routing_file).expect("read routing.json"))
            .expect("parse routing.json");
    assert_eq!(rf_val["routes"]["planner"], "antigravity");
    assert_eq!(rf_val["routes"]["planner-model"], "gemini-4-argon-medium");

    // 3. Evaluator launch production path
    let out_eval = ctx.run_with_parity(
        Some(&fixture.shim_path()),
        &["auto", "plan-evaluator", "--routing-file", rf_str],
        Some(fixture.path()),
        &[("LOOM_LAUNCH_ROLE_CODEX_BIN", Some(ctx.codex_stub_str()))],
    );
    assert_status(&out_eval, 0, "evaluator handoff launch");

    // 4. Assert evaluator output
    let je = out_eval.json();
    assert_valid_schema(&je);
    assert_eq!(je["authorClient"], "antigravity");
    assert_eq!(je["authorFamily"], "google");
    assert_eq!(je["evaluatorFamily"], "openai");
    assert_eq!(je["crossFamilyVerified"], true);

    // 5. Routing-file same-family rejection
    fixture.edit_json("routing.json", |v| {
        v["routes"]["planner"] = json!("antigravity");
        v["routes"]["planner-model"] = json!("claude-3-7-sonnet");
        v["routes"]["plan-evaluator"] = json!("claude");
    });
    let out_same = ctx.run_with_parity(
        Some(&fixture.shim_path()),
        &["auto", "plan-evaluator", "--routing-file", rf_str],
        Some(fixture.path()),
        &[],
    );
    assert_status(&out_same, 2, "routing-file same-family rejection");
    assert!(
        out_same.combined.contains(
            "cross-family evaluation violation: evaluator model family (anthropic) matches author model family (anthropic)"
        ),
        "{}",
        out_same.combined
    );
}

#[test]
fn cross_family_researcher_routing_file_persistence_isolation() {
    let ctx = TestCtx::new("lr-cf-res-isolation");
    let fixture = FixtureRoot::new();
    let routing_file = fixture.path().join("routing.json");
    common::write_file(
        &routing_file,
        &serde_json::to_string_pretty(&json!({
            "schema": "loom-role-routing/v1",
            "requireCrossFamilyEval": true,
            "routes": {
                "planner": "claude",
                "planner-model": "sonnet",
                "developer": "codex",
                "developer-model": "gpt-6.1-terra"
            }
        }))
        .unwrap(),
    );
    common::write_file(
        &fixture.path().join(".docs/loom-models.json"),
        r#"{"antigravity":{"model":"gemini-4-argon-medium"}}"#,
    );
    let init = common::git(fixture.path(), &["init", "-q", "."]);
    assert_eq!(init.status, 0, "git init failed: {}", init.combined);

    let out = ctx.run_with_parity(
        Some(&fixture.shim_path()),
        &[
            "antigravity",
            "researcher",
            "--routing-file",
            routing_file.to_str().unwrap(),
        ],
        Some(fixture.path()),
        &[],
    );
    assert_status(&out, 0, "researcher routing-file persistence");

    let rf_val: Value =
        serde_json::from_str(&fs::read_to_string(&routing_file).expect("read routing.json"))
            .expect("parse routing.json");
    assert_eq!(rf_val["routes"]["researcher"], "antigravity");
    assert_eq!(
        rf_val["routes"]["researcher-model"],
        "gemini-4-argon-medium"
    );
    assert_eq!(rf_val["routes"]["planner"], "claude");
    assert_eq!(rf_val["routes"]["planner-model"], "sonnet");
    assert_eq!(rf_val["routes"]["developer"], "codex");
    assert_eq!(rf_val["routes"]["developer-model"], "gpt-6.1-terra");
}

#[test]
fn cross_family_antigravity_author_without_author_model_fails_closed() {
    let ctx = TestCtx::new("lr-cf-agy-no-author-model");
    let out = ctx.launch(&["codex", "plan-evaluator", "--author-client", "antigravity"]);
    assert_status(&out, 2, "antigravity author without --author-model");
    assert!(
        out.combined
            .contains("author model must be a concrete model identifier, not an alias"),
        "{}",
        out.combined
    );
}

#[test]
fn cross_family_alias_author_model_fails_closed() {
    let ctx = TestCtx::new("lr-cf-alias-author-model");
    for alias in ["inherit", "flash", "pro"] {
        let out = ctx.launch(&[
            "codex",
            "plan-evaluator",
            "--author-client",
            "antigravity",
            "--author-model",
            alias,
        ]);
        assert_status(&out, 2, &format!("alias --author-model {alias}"));
        assert!(
            out.combined
                .contains("author model must be a concrete model identifier, not an alias"),
            "{}",
            out.combined
        );
    }
}

#[test]
fn cross_family_unknown_author_model_fails_closed() {
    let ctx = TestCtx::new("lr-cf-unknown-author-model");
    let out = ctx.launch(&[
        "codex",
        "plan-evaluator",
        "--author-client",
        "antigravity",
        "--author-model",
        "unknown-model",
    ]);
    assert_status(&out, 2, "unknown --author-model");
    assert!(
        out.combined
            .contains("cannot deterministically resolve author model family: unknown-model"),
        "{}",
        out.combined
    );
}

// ---------------------------------------------------------------------------
// Agy version floor
// ---------------------------------------------------------------------------

#[test]
fn agy_below_floor_version_or_unknown_version_fails_closed() {
    let ctx = TestCtx::new("lr-agy-floor");
    let bad_agy = ctx.stub_dir.join("bad-agy");
    let bash = common::test_bash();

    common::write_executable(
        &bad_agy,
        &format!(
            "#!{}\nif [ \"$1\" = \"--version\" ]; then\n    printf '1.4.11\\n'\n    exit 0\nfi\nexit 1\n",
            bash.display()
        ),
    );
    let out_low = ctx.launch_env(
        &[("LOOM_LAUNCH_ROLE_AGY_BIN", Some(bad_agy.to_str().unwrap()))],
        &["antigravity", "researcher"],
    );
    assert_status(&out_low, 2, "agy below floor 1.4.11");
    assert!(
        out_low
            .combined
            .contains("Antigravity CLI version below floor 1.4.12: 1.4.11"),
        "{}",
        out_low.combined
    );

    common::write_executable(
        &bad_agy,
        &format!(
            "#!{}\nif [ \"$1\" = \"--version\" ]; then\n    printf 'unknown-version\\n'\n    exit 0\nfi\nexit 1\n",
            bash.display()
        ),
    );
    let out_unk = ctx.launch_env(
        &[("LOOM_LAUNCH_ROLE_AGY_BIN", Some(bad_agy.to_str().unwrap()))],
        &["antigravity", "researcher"],
    );
    assert_status(&out_unk, 2, "agy unknown-version");
    assert!(
        out_unk
            .combined
            .contains("Antigravity CLI version below floor 1.4.12: unknown-version"),
        "{}",
        out_unk.combined
    );
}
