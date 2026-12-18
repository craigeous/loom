use crate::common;

use common::{CmdOutput, TempDir};
use std::fs;
use std::path::{Path, PathBuf};

const BASE_CLEARED_ENVS: &[&str] = &[
    "ORCA_CLI_COMMAND",
    "LOOM_ORCA_BIN",
    "ORCA_AGENT_SESSION_ID",
    "ORCA_TERMINAL_HANDLE",
    "ORCA_APP_VERSION",
    "ORCA_STRUCTURED_SESSION",
    "ORCA_AGENT_SESSION_SPAWN_TOKEN",
    "ORCA_PAIRING_CODE",
    "HERDR_SESSION",
    "HC_TERMINAL_ID",
    "HC_SESSION",
    "LOOM_HC_BIN",
    "LOOM_CLAUDE_BIN",
    "LOOM_CODEX_BIN",
    "LOOM_AGY_BIN",
    "LOOM_LAUNCH_ROLE_AGY_BIN",
    "LOOM_ROLE",
    "LOOM_LAUNCH_ROLE_ACTIVE",
    "LOOM_EVAL_ISOLATED",
    "LOOM_INVOKED_AS",
    "LOOM_SHIM_DIR",
    "LOOM_SYSTEMONE_ENABLED",
    "LOOM_ALLOW_ORCHESTRATOR_GATE",
    "LOOM_REQUIRE_CROSS_FAMILY_EVAL",
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
];

struct RunHarness {
    work: TempDir,
    repo: PathBuf,
}

impl RunHarness {
    fn new() -> Self {
        let work = TempDir::new("loom-run-test");
        let repo = work.path().join("repo");
        fs::create_dir_all(&repo).expect("create repo dir");

        let init = common::git(&repo, &["init", "-q", "-b", "main", "."]);
        assert_eq!(init.status, 0, "git init failed: {}", init.combined);
        let email = common::git(&repo, &["config", "user.email", "test@example.com"]);
        assert_eq!(email.status, 0, "git config user.email: {}", email.combined);
        let name = common::git(&repo, &["config", "user.name", "Test"]);
        assert_eq!(name.status, 0, "git config user.name: {}", name.combined);
        let gpg = common::git(&repo, &["config", "commit.gpgsign", "false"]);
        assert_eq!(gpg.status, 0, "git config gpgsign: {}", gpg.combined);

        Self { work, repo }
    }

    fn write_repo_file(&self, rel: &str, content: &str) {
        common::write_file(&self.repo.join(rel), content);
    }

    fn commit_repo(&self, msg: &str) {
        let add = common::git(&self.repo, &["add", "-A"]);
        assert_eq!(add.status, 0, "git add failed: {}", add.combined);
        let commit = common::git_env(
            &self.repo,
            &["commit", "-q", "-m", msg],
            &[
                ("GIT_AUTHOR_NAME", Some("Test")),
                ("GIT_AUTHOR_EMAIL", Some("test@example.com")),
                ("GIT_COMMITTER_NAME", Some("Test")),
                ("GIT_COMMITTER_EMAIL", Some("test@example.com")),
            ],
        );
        assert_eq!(
            commit.status, 0,
            "git commit '{msg}' failed: {}",
            commit.combined
        );
    }

    fn head_sha(&self) -> String {
        let out = common::git(&self.repo, &["rev-parse", "HEAD"]);
        assert_eq!(out.status, 0, "git rev-parse HEAD failed: {}", out.combined);
        out.trimmed_stdout().to_string()
    }

    fn seed_initialized_repo(&self) -> String {
        for dir in [
            ".docs/spec",
            ".docs/ADR",
            ".docs/research",
            ".docs/slice-plans",
            ".docs/evaluations",
            ".docs/status",
        ] {
            fs::create_dir_all(self.repo.join(dir)).expect("create .docs subdir");
        }
        self.write_repo_file(".docs/spec/README.md", "# Spec Index\nStatus: Living\n");
        self.write_repo_file(".docs/status/progress.md", "# Progress\nStatus: Living\n");
        self.write_repo_file(".docs/status/handoff.md", "# Handoff\nStatus: Living\n");
        self.write_repo_file(".docs/status/roadmap.md", "# Roadmap\nStatus: Living\n");
        self.write_repo_file("app.sh", "base\n");
        self.commit_repo("init");
        self.head_sha()
    }

    fn build_envs(&self, extra: &[(&str, Option<&str>)]) -> Vec<(String, Option<String>)> {
        let mut envs: Vec<(String, Option<String>)> = Vec::new();
        for (k, _) in std::env::vars() {
            if k.starts_with("ORCA_")
                || k.starts_with("HC_")
                || k.starts_with("HERDR_")
                || k.starts_with("LOOM_LAUNCH_ROLE_")
            {
                envs.push((k, None));
            }
        }
        for &k in BASE_CLEARED_ENVS {
            envs.push((k.to_string(), None));
        }
        let bin_str = common::loom_bin().to_string_lossy().into_owned();
        envs.push(("LOOM_BIN".to_string(), Some(bin_str)));
        envs.push((
            "GIT_CONFIG_GLOBAL".to_string(),
            Some("/dev/null".to_string()),
        ));
        envs.push((
            "GIT_CONFIG_SYSTEM".to_string(),
            Some("/dev/null".to_string()),
        ));
        envs.push(("GIT_CONFIG_NOSYSTEM".to_string(), Some("1".to_string())));
        for (k, v) in extra {
            envs.push(((*k).to_string(), v.map(ToString::to_string)));
        }
        envs
    }

    fn run_loom_args(&self, args: &[&str], extra: &[(&str, Option<&str>)]) -> CmdOutput {
        let owned = self.build_envs(extra);
        let refs: Vec<(&str, Option<&str>)> = owned
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_deref()))
            .collect();
        common::run_loom(args, None, &refs, None)
    }

    fn run_shim_args(&self, args: &[&str], extra: &[(&str, Option<&str>)]) -> CmdOutput {
        let owned = self.build_envs(extra);
        let refs: Vec<(&str, Option<&str>)> = owned
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_deref()))
            .collect();
        common::run_shim("plugins/loom/bin/loom", args, None, &refs, None)
    }

    fn loom_run(&self, args: &[&str]) -> CmdOutput {
        self.loom_run_env(args, &[])
    }

    fn loom_run_env(&self, args: &[&str], extra: &[(&str, Option<&str>)]) -> CmdOutput {
        let repo_str = self.repo.to_string_lossy().into_owned();
        let mut full_args = Vec::with_capacity(args.len() + 3);
        full_args.push("run");
        full_args.push("--repo");
        full_args.push(repo_str.as_str());
        full_args.extend_from_slice(args);
        self.run_loom_args(&full_args, extra)
    }

    fn loom_run_shim_env(&self, args: &[&str], extra: &[(&str, Option<&str>)]) -> CmdOutput {
        let repo_str = self.repo.to_string_lossy().into_owned();
        let mut full_args = Vec::with_capacity(args.len() + 3);
        full_args.push("run");
        full_args.push("--repo");
        full_args.push(repo_str.as_str());
        full_args.extend_from_slice(args);
        self.run_shim_args(&full_args, extra)
    }
}

fn prepended_path(dir: &Path) -> String {
    let sys_path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string());
    format!("{}:{sys_path}", dir.display())
}

#[test]
fn usage_errors_exit_2_and_non_git_directory_exits_1() {
    let h = RunHarness::new();
    for bad in [
        vec!["--bogus"],
        vec!["--profile", "turbo"],
        vec!["--client", "bogus"],
        vec!["--scope", "nope"],
        vec!["--risk", "extreme"],
        vec!["--max-steps", "0"],
        vec!["--loop"],
    ] {
        let out = h.loom_run(&bad);
        assert_eq!(out.status, 2, "args={bad:?}: {}", out.combined);
    }

    let shim_bad = h.loom_run_shim_env(&["--bogus"], &[]);
    assert_eq!(shim_bad.status, 2, "shim bogus: {}", shim_bad.combined);

    let plain = h.work.path().join("plain");
    fs::create_dir_all(&plain).expect("create plain dir");
    let plain_str = plain.to_string_lossy().into_owned();
    let out = h.run_loom_args(&["run", "--repo", &plain_str, "--json"], &[]);
    assert_eq!(out.status, 1, "combined: {}", out.combined);
    assert!(
        out.stderr.contains("not a git repository"),
        "stderr: {}",
        out.stderr
    );
}

#[test]
fn loom_decide_skeleton_doc_dispatches_through_loom_cli() {
    let h = RunHarness::new();
    let plan = h.work.path().join("plan.md");
    common::write_file(
        &plan,
        "# Plan\n\n## Narrative\nIgnore.\n\n## Steps\n1. Fix bug.\n",
    );
    let plan_str = plan.to_string_lossy().into_owned();

    let out = h.run_shim_args(&["decide", "skeleton-doc", &plan_str], &[]);
    assert_eq!(out.status, 0, "combined: {}", out.combined);
    assert!(
        out.combined.contains("## Steps"),
        "output: {}",
        out.combined
    );
    assert!(
        !out.combined.contains("Ignore."),
        "output should exclude Narrative: {}",
        out.combined
    );

    let direct = h.run_loom_args(&["decide", "skeleton-doc", &plan_str], &[]);
    assert_eq!(direct.status, 0, "combined: {}", direct.combined);
    assert_eq!(direct.stdout, out.stdout);
}

#[test]
fn init_mode_classification_detects_greenfield_and_unaligned_repositories() {
    let h = RunHarness::new();
    h.write_repo_file("README.md", "# Empty\n");
    h.commit_repo("readme");

    let out1 = h.loom_run_shim_env(&["--json"], &[]);
    assert_eq!(out1.status, 0, "stderr: {}", out1.stderr);
    let j1 = out1.json();
    assert_eq!(
        format!(
            "{}|{}",
            j1["initMode"].as_str().unwrap_or(""),
            j1["decision"]["action"].as_str().unwrap_or("")
        ),
        "greenfield|init"
    );

    h.write_repo_file("src.js", "code\n");
    h.commit_repo("add source");

    let out2 = h.loom_run(&["--json"]);
    assert_eq!(out2.status, 0, "stderr: {}", out2.stderr);
    let j2 = out2.json();
    assert_eq!(
        format!(
            "{}|{}",
            j2["initMode"].as_str().unwrap_or(""),
            j2["decision"]["action"].as_str().unwrap_or("")
        ),
        "unaligned|init"
    );
}

#[test]
fn light_fast_lane_draft_and_plan_review_slices_dispatch_developer_directly() {
    let h = RunHarness::new();
    h.seed_initialized_repo();

    h.write_repo_file(".docs/slice-plans/fix-a.md", "# Fix\nStatus: Draft\n");
    h.commit_repo("draft slice");
    let out1 = h.loom_run(&["--profile", "light", "--json"]);
    assert_eq!(out1.status, 0, "stderr: {}", out1.stderr);
    let j1 = out1.json();
    assert_eq!(
        format!(
            "{}|{}|{}",
            j1["profile"]["selected"].as_str().unwrap_or(""),
            j1["decision"]["action"].as_str().unwrap_or(""),
            j1["decision"]["role"].as_str().unwrap_or("")
        ),
        "light|dispatch|developer"
    );

    h.write_repo_file(".docs/slice-plans/fix-a.md", "# Fix\nStatus: Plan Review\n");
    h.commit_repo("plan review slice");
    let out2 = h.loom_run(&["--profile", "light", "--json"]);
    assert_eq!(out2.status, 0, "stderr: {}", out2.stderr);
    let j2 = out2.json();
    assert_eq!(
        format!(
            "{}|{}",
            j2["decision"]["action"].as_str().unwrap_or(""),
            j2["decision"]["role"].as_str().unwrap_or("")
        ),
        "dispatch|developer"
    );
}

#[test]
fn light_fast_lane_implemented_code_slice_dispatches_code_evaluator_with_profile_light() {
    let h = RunHarness::new();
    let base_sha = h.seed_initialized_repo();
    h.write_repo_file(".docs/slice-plans/fix-b.md", "# Fix\nStatus: Implemented\n");
    h.write_repo_file("fix.txt", "fix line\n");
    h.commit_repo("implemented fix");

    let out = h.loom_run(&["--profile", "light", "--base", &base_sha, "--json"]);
    assert_eq!(out.status, 0, "stderr: {}", out.stderr);
    let j = out.json();
    assert_eq!(
        format!(
            "{}|{}|{}|{}",
            j["decision"]["action"].as_str().unwrap_or(""),
            j["decision"]["role"].as_str().unwrap_or(""),
            j["decision"]["reviewMode"].as_str().unwrap_or(""),
            j["decision"]["lightCheck"]["eligible"]
                .as_bool()
                .map(|b| b.to_string())
                .unwrap_or_default()
        ),
        "dispatch|code-evaluator|profile-light|true"
    );
}

#[test]
fn light_fast_lane_implemented_slice_touching_spec_or_adr_escalates_fail_closed() {
    let h = RunHarness::new();
    let base_sha = h.seed_initialized_repo();

    h.write_repo_file(
        ".docs/slice-plans/fix-spec.md",
        "# Spec Fix\nStatus: Implemented\n",
    );
    h.write_repo_file(".docs/spec/01-change.md", "# Spec Change\n");
    h.commit_repo("implemented touching spec");

    let out1 = h.loom_run(&["--profile", "light", "--base", &base_sha, "--json"]);
    assert_eq!(out1.status, 3, "stderr: {}", out1.stderr);
    let j1 = out1.json();
    assert_eq!(
        format!(
            "{}|{}",
            j1["decision"]["action"].as_str().unwrap_or(""),
            j1["decision"]["reason"].as_str().unwrap_or("")
        ),
        "escalate|light-profile-disallowed-paths"
    );

    let reset = common::git(&h.repo, &["reset", "--hard", "-q", &base_sha]);
    assert_eq!(reset.status, 0, "git reset failed: {}", reset.combined);
    fs::create_dir_all(h.repo.join(".docs/slice-plans")).expect("mkdir slice-plans");
    fs::create_dir_all(h.repo.join(".docs/ADR")).expect("mkdir ADR");
    h.write_repo_file(
        ".docs/slice-plans/fix-adr.md",
        "# ADR Fix\nStatus: Implemented\n",
    );
    h.write_repo_file(".docs/ADR/0099-change.md", "# ADR Change\n");
    h.commit_repo("implemented touching adr");

    let out2 = h.loom_run(&["--profile", "light", "--base", &base_sha, "--json"]);
    assert_eq!(out2.status, 3, "stderr: {}", out2.stderr);
    let j2 = out2.json();
    assert_eq!(
        format!(
            "{}|{}",
            j2["decision"]["action"].as_str().unwrap_or(""),
            j2["decision"]["reason"].as_str().unwrap_or("")
        ),
        "escalate|light-profile-disallowed-paths"
    );
}

#[test]
fn light_fast_lane_adr_spec_still_dispatch_plan_evaluator_and_light_slice_works_without_plan_file()
{
    let h = RunHarness::new();
    h.seed_initialized_repo();

    h.write_repo_file(".docs/ADR/0099-test.md", "# ADR 99\nStatus: Plan Review\n");
    h.commit_repo("adr in plan review");
    let out1 = h.loom_run(&["--profile", "light", "--json"]);
    assert_eq!(out1.status, 0, "stderr: {}", out1.stderr);
    let j1 = out1.json();
    assert_eq!(
        format!(
            "{}|{}|{}",
            j1["decision"]["action"].as_str().unwrap_or(""),
            j1["decision"]["role"].as_str().unwrap_or(""),
            j1["decision"]["target"]["kind"].as_str().unwrap_or("")
        ),
        "dispatch|plan-evaluator|adr"
    );

    let out2 = h.loom_run(&["--profile", "light", "--slice", "quick-fix", "--json"]);
    assert_eq!(out2.status, 0, "stderr: {}", out2.stderr);
    let j2 = out2.json();
    assert_eq!(
        format!(
            "{}|{}|{}|{}",
            j2["decision"]["action"].as_str().unwrap_or(""),
            j2["decision"]["role"].as_str().unwrap_or(""),
            j2["decision"]["target"]["stem"].as_str().unwrap_or(""),
            j2["decision"]["target"]["synthetic"]
                .as_bool()
                .map(|b| b.to_string())
                .unwrap_or_default()
        ),
        "dispatch|developer|quick-fix|true"
    );
}

#[test]
fn standard_profile_full_lifecycle_transitions_from_draft_through_done() {
    let h = RunHarness::new();
    let base_sha = h.seed_initialized_repo();

    h.write_repo_file(".docs/slice-plans/feat.md", "# Feature\nStatus: Draft\n");
    h.commit_repo("draft");
    let out_draft = h.loom_run(&["--json"]);
    assert_eq!(out_draft.status, 0, "stderr: {}", out_draft.stderr);
    let jd = out_draft.json();
    assert_eq!(
        format!(
            "{}|{}",
            jd["decision"]["action"].as_str().unwrap_or(""),
            jd["decision"]["role"].as_str().unwrap_or("")
        ),
        "dispatch|planner"
    );

    h.write_repo_file(
        ".docs/slice-plans/feat.md",
        "# Feature\nStatus: Plan Review\n",
    );
    h.commit_repo("plan review");
    let out_pr = h.loom_run(&["--json"]);
    assert_eq!(out_pr.status, 0, "stderr: {}", out_pr.stderr);
    let jpr = out_pr.json();
    assert_eq!(
        format!(
            "{}|{}",
            jpr["decision"]["action"].as_str().unwrap_or(""),
            jpr["decision"]["role"].as_str().unwrap_or("")
        ),
        "dispatch|plan-evaluator"
    );

    h.write_repo_file(
        ".docs/slice-plans/feat.md",
        "# Feature\nStatus: Implemented\n",
    );
    h.write_repo_file("feat.js", "feature code\n");
    h.commit_repo("implemented without findings");
    let out_impl = h.loom_run(&["--base", &base_sha, "--json"]);
    assert_eq!(out_impl.status, 0, "stderr: {}", out_impl.stderr);
    assert_eq!(out_impl.json()["decision"]["action"], "local-review");

    h.write_repo_file(
        ".docs/evaluations/feat-review-findings.md",
        "# Review\nAggregate: ran-clean\n",
    );
    h.commit_repo("add findings");
    let out_eval = h.loom_run(&["--base", &base_sha, "--json"]);
    assert_eq!(out_eval.status, 0, "stderr: {}", out_eval.stderr);
    let je = out_eval.json();
    assert_eq!(
        format!(
            "{}|{}|{}",
            je["decision"]["action"].as_str().unwrap_or(""),
            je["decision"]["role"].as_str().unwrap_or(""),
            je["decision"]["reviewMode"].as_str().unwrap_or("")
        ),
        "dispatch|code-evaluator|assembled"
    );

    h.write_repo_file(
        ".docs/slice-plans/feat.md",
        "# Feature\nStatus: Ready to Publish\n",
    );
    h.commit_repo("ready to publish");
    let out_ready = h.loom_run(&["--json"]);
    assert_eq!(out_ready.status, 0, "stderr: {}", out_ready.stderr);
    let jr = out_ready.json();
    assert_eq!(
        format!(
            "{}|{}",
            jr["decision"]["action"].as_str().unwrap_or(""),
            jr["decision"]["history"].as_str().unwrap_or("")
        ),
        "land|squash"
    );

    h.write_repo_file(".docs/slice-plans/feat.md", "# Feature\nStatus: Landed\n");
    h.commit_repo("landed");
    let out_landed = h.loom_run(&["--json"]);
    assert_eq!(out_landed.status, 0, "stderr: {}", out_landed.stderr);
    let jl = out_landed.json();
    assert_eq!(
        format!(
            "{}|{}|{}",
            jl["decision"]["action"].as_str().unwrap_or(""),
            jl["decision"]["role"].as_str().unwrap_or(""),
            jl["decision"]["verifyIntegrated"]
                .as_bool()
                .map(|b| b.to_string())
                .unwrap_or_default()
        ),
        "finalize|developer|true"
    );

    h.write_repo_file(".docs/slice-plans/feat.md", "# Feature\nStatus: Archived\n");
    h.commit_repo("archived");
    let out_arch = h.loom_run(&["--json"]);
    assert_eq!(out_arch.status, 0, "stderr: {}", out_arch.stderr);
    assert_eq!(out_arch.json()["decision"]["action"], "done");
}

#[test]
fn strict_profile_pauses_at_approved_and_ready_to_publish_until_approve_pause() {
    let h = RunHarness::new();
    h.seed_initialized_repo();

    h.write_repo_file(".docs/slice-plans/s1.md", "# Strict\nStatus: Approved\n");
    h.commit_repo("approved");

    let p1 = h.loom_run(&["--profile", "strict", "--json"]);
    assert_eq!(p1.status, 3, "stderr: {}", p1.stderr);
    let j1 = p1.json();
    assert_eq!(
        format!(
            "{}|{}",
            j1["decision"]["action"].as_str().unwrap_or(""),
            j1["decision"]["reason"].as_str().unwrap_or("")
        ),
        "pause|advisory-pause:before-develop"
    );

    let a1 = h.loom_run(&["--profile", "strict", "--approve-pause", "--json"]);
    assert_eq!(a1.status, 0, "stderr: {}", a1.stderr);
    let ja1 = a1.json();
    assert_eq!(
        format!(
            "{}|{}",
            ja1["decision"]["action"].as_str().unwrap_or(""),
            ja1["decision"]["role"].as_str().unwrap_or("")
        ),
        "dispatch|developer"
    );

    h.write_repo_file(
        ".docs/slice-plans/s1.md",
        "# Strict\nStatus: Ready to Publish\n",
    );
    h.commit_repo("ready");

    let p2 = h.loom_run(&["--profile", "strict", "--json"]);
    assert_eq!(p2.status, 3, "stderr: {}", p2.stderr);
    let j2 = p2.json();
    assert_eq!(
        format!(
            "{}|{}",
            j2["decision"]["action"].as_str().unwrap_or(""),
            j2["decision"]["reason"].as_str().unwrap_or("")
        ),
        "pause|advisory-pause:before-publish"
    );

    let a2 = h.loom_run(&["--profile", "strict", "--approve-pause", "--json"]);
    assert_eq!(a2.status, 0, "stderr: {}", a2.stderr);
    assert_eq!(a2.json()["decision"]["action"], "land");
}

#[test]
fn escalations_and_claimed_gates_round_limit_needs_clarification_and_claimed_gate_pause() {
    let h = RunHarness::new();
    h.seed_initialized_repo();

    h.write_repo_file(".docs/slice-plans/rl.md", "# RoundLimit\nStatus: Draft\n");
    h.write_repo_file(
        ".docs/evaluations/rl-plan-eval.md",
        "# Eval\nRound: 5\nVerdict: FAIL\n",
    );
    h.commit_repo("round 5 fail");

    let out1 = h.loom_run(&["--json"]);
    assert_eq!(out1.status, 3, "stderr: {}", out1.stderr);
    let j1 = out1.json();
    assert_eq!(
        format!(
            "{}|{}|{}",
            j1["decision"]["action"].as_str().unwrap_or(""),
            j1["decision"]["reason"].as_str().unwrap_or(""),
            j1["decision"]["round"]
                .as_u64()
                .map(|n| n.to_string())
                .unwrap_or_default()
        ),
        "escalate|round-limit-reached|5"
    );

    fs::remove_file(h.repo.join(".docs/evaluations/rl-plan-eval.md"))
        .expect("remove rl-plan-eval.md");
    h.write_repo_file(
        ".docs/slice-plans/rl.md",
        "# Clarify\nStatus: Needs Clarification\n",
    );
    h.commit_repo("needs clarification");

    let out2 = h.loom_run(&["--json"]);
    assert_eq!(out2.status, 3, "stderr: {}", out2.stderr);
    let j2 = out2.json();
    assert_eq!(
        format!(
            "{}|{}",
            j2["decision"]["action"].as_str().unwrap_or(""),
            j2["decision"]["reason"].as_str().unwrap_or("")
        ),
        "escalate|needs-clarification"
    );

    h.write_repo_file(
        ".docs/slice-plans/rl.md",
        "# Ready\nStatus: Ready to Publish\n",
    );
    h.commit_repo("ready");

    let out3 = h.loom_run(&["--claimed-gate", "publish", "--json"]);
    assert_eq!(out3.status, 3, "stderr: {}", out3.stderr);
    let j3 = out3.json();
    assert_eq!(
        format!(
            "{}|{}",
            j3["decision"]["action"].as_str().unwrap_or(""),
            j3["decision"]["reason"].as_str().unwrap_or("")
        ),
        "pause|claimed-gate:publish"
    );
}

#[test]
fn state_persistence_writes_run_json_and_resumes_recorded_profile_and_risk() {
    let h = RunHarness::new();
    h.seed_initialized_repo();
    h.write_repo_file(".docs/slice-plans/res.md", "# Resume\nStatus: Draft\n");
    h.commit_repo("draft");

    let out1 = h.loom_run(&["--profile", "light", "--risk", "low", "--json"]);
    assert_eq!(out1.status, 0, "stderr: {}", out1.stderr);
    let state_file = h.repo.join(".git/loom/run.json");
    assert!(state_file.is_file(), "expected run.json to exist");
    let state_raw = fs::read_to_string(&state_file).expect("read run.json");
    let sj: serde_json::Value = serde_json::from_str(&state_raw).expect("parse run.json");
    assert_eq!(
        format!(
            "{}|{}|{}|{}|{}",
            sj["schema"].as_str().unwrap_or(""),
            sj["profile"].as_str().unwrap_or(""),
            sj["risk"].as_str().unwrap_or(""),
            sj["lastAction"].as_str().unwrap_or(""),
            sj["lastRole"].as_str().unwrap_or("")
        ),
        "loom-run-state/v1|light|low|dispatch|developer"
    );

    let out2 = h.loom_run(&["--json"]);
    assert_eq!(out2.status, 0, "stderr: {}", out2.stderr);
    let j2 = out2.json();
    assert_eq!(
        format!(
            "{}|{}|{}|{}",
            j2["profile"]["selected"].as_str().unwrap_or(""),
            j2["profile"]["source"].as_str().unwrap_or(""),
            j2["profile"]["recommended"].as_str().unwrap_or(""),
            j2["decision"]["role"].as_str().unwrap_or("")
        ),
        "light|resumed|light|developer"
    );
}

#[test]
fn execute_loop_drives_light_slice_through_developer_gate_and_code_evaluator_to_awaiting_landing_inputs()
 {
    let h = RunHarness::new();
    let base_sha = h.seed_initialized_repo();
    h.write_repo_file(".docs/slice-plans/auto.md", "# Auto\nStatus: Draft\n");
    h.commit_repo("draft auto");

    let worker = h.work.path().join("worker.sh");
    common::write_executable(
        &worker,
        r#"#!/bin/sh
set -e
if [ "$LOOM_ROLE" = "developer" ]; then
    printf '# Auto\nStatus: Implemented\n' >"$LOOM_REPO/.docs/slice-plans/auto.md"
    printf 'ok\n' >"$LOOM_REPO/fix.txt"
    git -C "$LOOM_REPO" add -A
    git -C "$LOOM_REPO" commit -q -m "implement auto"
elif [ "$LOOM_ROLE" = "code-evaluator" ]; then
    [ "$LOOM_REVIEW_MODE" = "profile-light" ]
    printf '# Auto\nStatus: Ready to Publish\n' >"$LOOM_REPO/.docs/slice-plans/auto.md"
    git -C "$LOOM_REPO" add -A
    git -C "$LOOM_REPO" commit -q -m "eval pass auto"
else
    exit 1
fi
"#,
    );
    let worker_cmd = format!("sh {}", worker.display());
    let out = h.loom_run(&[
        "--profile",
        "light",
        "--base",
        &base_sha,
        "--execute",
        "--loop",
        "--max-steps",
        "5",
        "--worker-cmd",
        &worker_cmd,
        "--gate",
        "test -f fix.txt",
        "--json",
    ]);
    assert_eq!(out.status, 3, "stderr: {}", out.stderr);
    let j = out.json();
    assert_eq!(
        format!(
            "{}|{}|{}",
            j["executionStatus"].as_str().unwrap_or(""),
            j["decision"]["action"].as_str().unwrap_or(""),
            j["stepsExecuted"]
                .as_array()
                .map(|a| a.len().to_string())
                .unwrap_or_default()
        ),
        "awaiting-landing-inputs|land|2"
    );
    let attempts_path = h.repo.join(".git/loom/run-attempts.jsonl");
    assert!(attempts_path.is_file());
    let attempts_raw = fs::read_to_string(&attempts_path).expect("read run-attempts.jsonl");
    assert_eq!(attempts_raw.lines().count(), 2);

    h.write_repo_file(".docs/slice-plans/failgate.md", "# Fail\nStatus: Draft\n");
    h.commit_repo("draft failgate");
    let fail_out = h.loom_run(&[
        "--profile",
        "light",
        "--slice",
        "failgate",
        "--execute",
        "--worker-cmd",
        "true",
        "--gate",
        "false",
        "--json",
    ]);
    assert_eq!(fail_out.status, 1, "stderr: {}", fail_out.stderr);
    assert_eq!(fail_out.json()["executionStatus"], "gate-failed");
}

#[test]
fn loom_decide_wiring_default_skips_decide_skips_when_disabled_and_require_decide_fails_closed() {
    let h = RunHarness::new();
    h.seed_initialized_repo();
    h.write_repo_file(".docs/slice-plans/dec.md", "# Decide\nStatus: Draft\n");
    h.commit_repo("draft dec");

    let out1 = h.loom_run(&["--json"]);
    assert_eq!(out1.status, 0, "stderr: {}", out1.stderr);
    assert_eq!(out1.json()["decide"]["status"], "skipped");

    let out2 = h.loom_run_env(
        &["--decide", "--json"],
        &[("LOOM_SYSTEMONE_ENABLED", Some("0"))],
    );
    assert_eq!(out2.status, 0, "stderr: {}", out2.stderr);
    assert_eq!(out2.json()["decide"]["status"], "skipped");

    let out3 = h.loom_run_env(
        &["--require-decide", "--json"],
        &[("LOOM_SYSTEMONE_ENABLED", Some("0"))],
    );
    assert_eq!(out3.status, 1, "stderr: {}", out3.stderr);
    assert_eq!(out3.json()["executionStatus"], "decide-failed");
}

#[test]
fn loom_host_detect_and_status_report_host_context_without_leaking_secret_env_vars() {
    let h = RunHarness::new();

    let det_direct = h.run_shim_args(&["host", "detect", "--json"], &[]);
    assert_eq!(det_direct.status, 0, "combined: {}", det_direct.combined);
    let jd = det_direct.json();
    assert_eq!(
        format!(
            "{}|{}|{}|{}",
            jd["schema"].as_str().unwrap_or(""),
            jd["activeHost"].as_str().unwrap_or(""),
            jd["detectionSource"].as_str().unwrap_or(""),
            jd["evaluatorIsolation"].as_str().unwrap_or("")
        ),
        "loom-host-detect/v1|direct|default|isolated-posix"
    );

    let det_orca = h.run_shim_args(
        &["host", "detect", "--json"],
        &[
            ("ORCA_AGENT_SESSION_ID", Some("sess-123")),
            ("ORCA_APP_VERSION", Some("1.4.311")),
        ],
    );
    assert_eq!(det_orca.status, 0, "combined: {}", det_orca.combined);
    let jo = det_orca.json();
    assert_eq!(
        format!(
            "{}|{}",
            jo["activeHost"].as_str().unwrap_or(""),
            jo["detectionSource"].as_str().unwrap_or("")
        ),
        "orca|env:orca"
    );

    let det_hc = h.run_shim_args(
        &["host", "detect", "--json"],
        &[("HC_TERMINAL_ID", Some("t7"))],
    );
    assert_eq!(det_hc.status, 0, "combined: {}", det_hc.combined);
    let jh = det_hc.json();
    assert_eq!(
        format!(
            "{}|{}",
            jh["activeHost"].as_str().unwrap_or(""),
            jh["detectionSource"].as_str().unwrap_or("")
        ),
        "hc|env:hc"
    );

    let stub_bin = h.work.path().join("stub-bin");
    fs::create_dir_all(&stub_bin).expect("mkdir stub-bin");
    common::write_executable(
        &stub_bin.join("orca"),
        r#"#!/bin/sh
case "$1" in
    --version) echo "1.4.311" ;;
    status) echo '{"ok":true,"result":{"runtime":{"reachable":true}}}' ;;
    worktree) echo '{"ok":true,"result":{"worktree":{"id":"wt-1","identity":{"key":"k1"},"path":"/tmp/wt","branch":"refs/heads/main","workspaceStatus":"in-progress","comment":""}}}' ;;
    *) exit 1 ;;
esac
"#,
    );
    common::write_executable(
        &stub_bin.join("hc"),
        r#"#!/bin/sh
case "$1" in
    --version) echo "hc 0.1.16" ;;
    server) echo '{"live":2,"version":"0.1.16"}' ;;
    *) exit 1 ;;
esac
"#,
    );

    let repo_str = h.repo.to_string_lossy().into_owned();
    let orca_str = stub_bin.join("orca").to_string_lossy().into_owned();
    let hc_str = stub_bin.join("hc").to_string_lossy().into_owned();
    let path_env = prepended_path(&stub_bin);

    let st_out = h.run_shim_args(
        &["host", "status", "--repo", &repo_str, "--json"],
        &[
            ("ORCA_AGENT_SESSION_ID", Some("sess-1")),
            ("ORCA_AGENT_SESSION_SPAWN_TOKEN", Some("secret-tok")),
            ("ORCA_PAIRING_CODE", Some("secret-pair")),
            ("LOOM_ORCA_BIN", Some(&orca_str)),
            ("LOOM_HC_BIN", Some(&hc_str)),
            ("PATH", Some(&path_env)),
        ],
    );
    assert_eq!(st_out.status, 0, "combined: {}", st_out.combined);
    let js = st_out.json();
    assert_eq!(
        format!(
            "{}|{}|{}|{}|{}|{}|{}",
            js["schema"].as_str().unwrap_or(""),
            js["activeHost"].as_str().unwrap_or(""),
            js["hosts"]["orca"]["meetsFloor"]
                .as_bool()
                .map(|b| b.to_string())
                .unwrap_or_default(),
            js["hosts"]["orca"]["reachable"]
                .as_bool()
                .map(|b| b.to_string())
                .unwrap_or_default(),
            js["hosts"]["hc"]["meetsFloor"]
                .as_bool()
                .map(|b| b.to_string())
                .unwrap_or_default(),
            js["hosts"]["hc"]["reachable"]
                .as_bool()
                .map(|b| b.to_string())
                .unwrap_or_default(),
            js["hosts"]["hc"]["liveTerminals"]
                .as_u64()
                .map(|n| n.to_string())
                .unwrap_or_default()
        ),
        "loom-host-status/v1|orca|true|true|true|true|2"
    );
    assert!(
        !st_out.combined.contains("secret-tok"),
        "secret-tok leaked in: {}",
        st_out.combined
    );
    assert!(
        !st_out.combined.contains("secret-pair"),
        "secret-pair leaked in: {}",
        st_out.combined
    );
}

#[test]
fn loom_run_execute_host_orca_routes_developer_via_orca_and_code_evaluator_via_env_scrubbed_isolated_posix()
 {
    let h = RunHarness::new();
    let base_sha = h.seed_initialized_repo();
    h.write_repo_file(
        ".docs/slice-plans/oslice.md",
        "# Orca Slice\nStatus: Draft\n",
    );
    h.commit_repo("draft oslice");

    let stub_bin = h.work.path().join("stub-orca-bin");
    let orca_calls = h.work.path().join("orca-calls.log");
    common::write_file(&orca_calls, "");
    fs::create_dir_all(&stub_bin).expect("mkdir stub-orca-bin");
    common::write_executable(
        &stub_bin.join("orca"),
        r#"#!/bin/bash
printf '%s %s\n' "${1:-}" "${2:-}" >>"${ORCA_CALLS:?}"
case "${1:-}:${2:-}" in
    --version:*) echo "1.4.311" ;;
    terminal:create)
        cmd=""
        prev=""
        for a in "$@"; do
            if [ "$prev" = "--command" ]; then cmd="$a"; fi
            prev="$a"
        done
        /bin/sh -c "$cmd"
        echo '{"ok":true,"result":{"terminal":{"handle":"term_orca_1"}}}'
        ;;
    terminal:wait)
        echo '{"ok":true,"result":{"wait":{"handle":"term_orca_1","satisfied":true,"exitCode":0}}}'
        ;;
    terminal:close)
        echo '{"ok":true,"result":{"close":{"handle":"term_orca_1","tabId":"tab-1","ptyKilled":true}}}'
        ;;
    terminal:show)
        echo '{"ok":false,"error":{"code":"terminal_handle_stale"}}'
        exit 1
        ;;
    worktree:set)
        echo '{"ok":true}'
        ;;
    *) exit 99 ;;
esac
"#,
    );

    let host_worker = h.work.path().join("host-worker.sh");
    common::write_executable(
        &host_worker,
        r#"#!/bin/sh
set -e
if [ "$LOOM_ROLE" = "developer" ]; then
    [ "$LOOM_HOST" = "orca" ]
    printf '# Orca Slice\nStatus: Implemented\n' >"$LOOM_REPO/.docs/slice-plans/oslice.md"
    printf 'ok\n' >"$LOOM_REPO/orca.txt"
    git -C "$LOOM_REPO" add -A
    git -C "$LOOM_REPO" commit -q -m "impl oslice"
elif [ "$LOOM_ROLE" = "code-evaluator" ]; then
    [ "$LOOM_HOST" = "direct" ]
    [ "$LOOM_EVAL_ISOLATED" = "1" ]
    [ -z "${ORCA_AGENT_SESSION_ID:-}" ]
    [ -z "${ORCA_CLI_COMMAND:-}" ]
    [ -z "${HC_TERMINAL_ID:-}" ]
    [ -z "${HERDR_SESSION:-}" ]
    printf '# Orca Slice\nStatus: Ready to Publish\n' >"$LOOM_REPO/.docs/slice-plans/oslice.md"
    git -C "$LOOM_REPO" add -A
    git -C "$LOOM_REPO" commit -q -m "eval oslice pass"
else
    exit 1
fi
"#,
    );

    let orca_calls_str = orca_calls.to_string_lossy().into_owned();
    let orca_bin_str = stub_bin.join("orca").to_string_lossy().into_owned();
    let path_env = prepended_path(&stub_bin);
    let worker_cmd = format!("sh {}", host_worker.display());

    let out = h.loom_run_env(
        &[
            "--profile",
            "light",
            "--base",
            &base_sha,
            "--host",
            "auto",
            "--execute",
            "--loop",
            "--max-steps",
            "5",
            "--worker-cmd",
            &worker_cmd,
            "--gate",
            "test -f orca.txt",
            "--json",
        ],
        &[
            ("ORCA_CALLS", Some(&orca_calls_str)),
            ("LOOM_ORCA_BIN", Some(&orca_bin_str)),
            ("ORCA_AGENT_SESSION_ID", Some("sess-99")),
            ("ORCA_CLI_COMMAND", Some(&orca_bin_str)),
            ("HC_TERMINAL_ID", Some("t9")),
            ("HERDR_SESSION", Some("hs1")),
            ("PATH", Some(&path_env)),
        ],
    );
    assert_eq!(out.status, 3, "stderr: {}", out.stderr);
    let j = out.json();
    assert_eq!(
        format!(
            "{}|{}|{}|{}|{}|{}",
            j["host"]["resolved"].as_str().unwrap_or(""),
            j["stepsExecuted"][0]["dispatchMode"].as_str().unwrap_or(""),
            j["stepsExecuted"][0]["hostHandle"].as_str().unwrap_or(""),
            j["stepsExecuted"][0]["hostCleanup"]
                .as_bool()
                .map(|b| b.to_string())
                .unwrap_or_default(),
            j["stepsExecuted"][1]["dispatchMode"].as_str().unwrap_or(""),
            j["stepsExecuted"][1]["hostEnvScrubbed"]
                .as_bool()
                .map(|b| b.to_string())
                .unwrap_or_default(),
        ),
        "orca|host-orca|term_orca_1|true|isolated-posix|true"
    );

    let logged = fs::read_to_string(&orca_calls).expect("read orca-calls.log");
    let lines: Vec<&str> = logged.lines().collect();
    assert!(
        lines.contains(&"terminal create"),
        "missing terminal create in:\n{logged}"
    );
    assert!(
        lines.contains(&"terminal close"),
        "missing terminal close in:\n{logged}"
    );
}

#[test]
fn loom_run_execute_host_hc_drives_developer_via_hc_and_keeps_evaluator_isolated_posix() {
    let h = RunHarness::new();
    let base_sha = h.seed_initialized_repo();
    h.write_repo_file(".docs/slice-plans/hslice.md", "# Hc Slice\nStatus: Draft\n");
    h.commit_repo("draft hslice");

    let stub_bin = h.work.path().join("stub-hc-bin");
    let hc_calls = h.work.path().join("hc-calls.log");
    let hc_ended = h.work.path().join("hc-ended");
    common::write_file(&hc_calls, "");
    fs::create_dir_all(&stub_bin).expect("mkdir stub-hc-bin");
    common::write_executable(
        &stub_bin.join("hc"),
        r#"#!/bin/bash
printf '%s\n' "${1:-}" >>"${HC_CALLS:?}"
case "${1:-}" in
    --version) echo "hc 0.1.16" ;;
    run)
        shift
        cwd=""
        prev=""
        cmd_start=0
        args=("$@")
        i=0
        while [ "$i" -lt "${#args[@]}" ]; do
            a="${args[$i]}"
            if [ "$a" = "env" ]; then
                cmd_start="$i"
                break
            fi
            if [ "$prev" = "--cwd" ]; then cwd="$a"; fi
            prev="$a"
            i=$((i + 1))
        done
        (cd "${cwd:-.}" && "${args[@]:$cmd_start}")
        echo '{"address":"t12","name":"loom-dev","state":"active"}'
        ;;
    wait) exit 0 ;;
    get)
        if [ -f "${HC_ENDED:?}" ]; then exit 3; fi
        echo '{"name":"loom-dev","state":"finished","status":"done","reported":true,"exit_code":0}'
        ;;
    kill) exit 0 ;;
    rm)
        : >"${HC_ENDED:?}"
        exit 0
        ;;
    *) exit 99 ;;
esac
"#,
    );

    let hc_worker = h.work.path().join("hc-worker.sh");
    common::write_executable(
        &hc_worker,
        r#"#!/bin/sh
set -e
if [ "$LOOM_ROLE" = "developer" ]; then
    [ "$LOOM_HOST" = "hc" ]
    printf '# Hc Slice\nStatus: Implemented\n' >"$LOOM_REPO/.docs/slice-plans/hslice.md"
    printf 'ok\n' >"$LOOM_REPO/hc.txt"
    git -C "$LOOM_REPO" add -A
    git -C "$LOOM_REPO" commit -q -m "impl hslice"
elif [ "$LOOM_ROLE" = "code-evaluator" ]; then
    [ "$LOOM_HOST" = "direct" ]
    [ "$LOOM_EVAL_ISOLATED" = "1" ]
    [ -z "${HC_TERMINAL_ID:-}" ]
    printf '# Hc Slice\nStatus: Ready to Publish\n' >"$LOOM_REPO/.docs/slice-plans/hslice.md"
    git -C "$LOOM_REPO" add -A
    git -C "$LOOM_REPO" commit -q -m "eval hslice pass"
else
    exit 1
fi
"#,
    );

    let hc_calls_str = hc_calls.to_string_lossy().into_owned();
    let hc_ended_str = hc_ended.to_string_lossy().into_owned();
    let hc_bin_str = stub_bin.join("hc").to_string_lossy().into_owned();
    let path_env = prepended_path(&stub_bin);
    let worker_cmd = format!("sh {}", hc_worker.display());

    let out = h.loom_run_env(
        &[
            "--profile",
            "light",
            "--base",
            &base_sha,
            "--host",
            "hc",
            "--execute",
            "--loop",
            "--max-steps",
            "5",
            "--worker-cmd",
            &worker_cmd,
            "--gate",
            "test -f hc.txt",
            "--json",
        ],
        &[
            ("HC_CALLS", Some(&hc_calls_str)),
            ("HC_ENDED", Some(&hc_ended_str)),
            ("LOOM_HC_BIN", Some(&hc_bin_str)),
            ("HC_TERMINAL_ID", Some("t1")),
            ("PATH", Some(&path_env)),
        ],
    );
    assert_eq!(out.status, 3, "stderr: {}", out.stderr);
    let j = out.json();
    assert_eq!(
        format!(
            "{}|{}|{}|{}|{}",
            j["host"]["resolved"].as_str().unwrap_or(""),
            j["stepsExecuted"][0]["dispatchMode"].as_str().unwrap_or(""),
            j["stepsExecuted"][0]["hostAddress"].as_str().unwrap_or(""),
            j["stepsExecuted"][0]["hostCleanup"]
                .as_bool()
                .map(|b| b.to_string())
                .unwrap_or_default(),
            j["stepsExecuted"][1]["dispatchMode"].as_str().unwrap_or(""),
        ),
        "hc|host-hc|t12|true|isolated-posix"
    );

    let logged = fs::read_to_string(&hc_calls).expect("read hc-calls.log");
    let lines: Vec<&str> = logged.lines().collect();
    assert!(lines.contains(&"kill"), "missing kill in:\n{logged}");
    assert!(lines.contains(&"rm"), "missing rm in:\n{logged}");
}

#[test]
fn loom_run_execute_without_worker_cmd_uses_built_in_cross_family_runners() {
    let h = RunHarness::new();
    let base_sha = h.seed_initialized_repo();
    h.write_repo_file(
        ".docs/slice-plans/nslice.md",
        "# Native Slice\nStatus: Draft\n",
    );
    h.commit_repo("draft nslice");

    let stub_bin = h.work.path().join("native-stubs");
    fs::create_dir_all(&stub_bin).expect("mkdir native-stubs");
    common::write_executable(
        &stub_bin.join("codex"),
        r#"#!/bin/sh
set -e
[ "$LOOM_ROLE" = "developer" ]
printf '# Native Slice\nStatus: Implemented\n' >"$LOOM_REPO/.docs/slice-plans/nslice.md"
printf 'native\n' >"$LOOM_REPO/nat.txt"
git -C "$LOOM_REPO" add -A
git -C "$LOOM_REPO" commit -q -m "impl native"
"#,
    );
    common::write_executable(
        &stub_bin.join("claude"),
        r#"#!/bin/sh
set -e
[ "$LOOM_ROLE" = "code-evaluator" ]
printf '# Native Slice\nStatus: Ready to Publish\n' >"$LOOM_REPO/.docs/slice-plans/nslice.md"
git -C "$LOOM_REPO" add -A
git -C "$LOOM_REPO" commit -q -m "eval native pass"
"#,
    );

    let codex_str = stub_bin.join("codex").to_string_lossy().into_owned();
    let claude_str = stub_bin.join("claude").to_string_lossy().into_owned();
    let path_env = prepended_path(&stub_bin);

    let out = h.loom_run_env(
        &[
            "--profile",
            "light",
            "--client",
            "codex",
            "--base",
            &base_sha,
            "--host",
            "direct",
            "--execute",
            "--loop",
            "--max-steps",
            "5",
            "--no-eval-workspace",
            "--gate",
            "test -f nat.txt",
            "--json",
        ],
        &[
            ("LOOM_CODEX_BIN", Some(&codex_str)),
            ("LOOM_CLAUDE_BIN", Some(&claude_str)),
            ("PATH", Some(&path_env)),
        ],
    );
    assert_eq!(out.status, 3, "stderr: {}", out.stderr);
    let j = out.json();
    assert_eq!(
        format!(
            "{}|{}|{}|{}|{}",
            j["stepsExecuted"][0]["client"].as_str().unwrap_or(""),
            j["stepsExecuted"][1]["client"].as_str().unwrap_or(""),
            j["stepsExecuted"][1]["authorFamily"].as_str().unwrap_or(""),
            j["stepsExecuted"][1]["evaluatorFamily"]
                .as_str()
                .unwrap_or(""),
            j["stepsExecuted"][1]["crossFamilyVerified"]
                .as_bool()
                .map(|b| b.to_string())
                .unwrap_or_default(),
        ),
        "codex|claude|openai|anthropic|true"
    );
}

#[test]
fn loom_run_execute_host_orca_worktree_creates_and_runs_in_an_orca_worktree() {
    let h = RunHarness::new();
    h.seed_initialized_repo();
    h.write_repo_file(".docs/slice-plans/wslice.md", "# Wt Slice\nStatus: Draft\n");
    h.commit_repo("draft wslice");

    let stub_bin = h.work.path().join("wt-stub");
    let wt_dir = h.work.path().join("orca-wt");
    fs::create_dir_all(&stub_bin).expect("mkdir wt-stub");
    common::write_executable(
        &stub_bin.join("orca"),
        r#"#!/bin/bash
case "${1:-}:${2:-}" in
    --version:*) echo "1.4.311" ;;
    worktree:create)
        git -C "${WT_MAIN:?}" worktree add -q -b loom/wslice "${WT_DIR:?}" main
        printf '{"ok":true,"result":{"worktree":{"id":"wt-id-1","path":"%s","branch":"refs/heads/loom/wslice"}}}\n' "${WT_DIR:?}"
        ;;
    worktree:set) echo '{"ok":true}' ;;
    terminal:create)
        cmd=""
        wt=""
        prev=""
        for a in "$@"; do
            if [ "$prev" = "--command" ]; then cmd="$a"; fi
            if [ "$prev" = "--worktree" ]; then wt="$a"; fi
            prev="$a"
        done
        wt_path="${wt#path:}"
        (cd "${wt_path:-.}" && /bin/sh -c "$cmd")
        echo '{"ok":true,"result":{"terminal":{"handle":"term_wt_1"}}}'
        ;;
    terminal:wait) echo '{"ok":true,"result":{"wait":{"handle":"term_wt_1","satisfied":true,"exitCode":0}}}' ;;
    terminal:close) echo '{"ok":true,"result":{"close":{"handle":"term_wt_1","tabId":"tab-1","ptyKilled":true}}}' ;;
    terminal:show) echo '{"ok":false,"error":{"code":"terminal_handle_stale"}}'; exit 1 ;;
    *) exit 99 ;;
esac
"#,
    );

    let wt_main_str = h.repo.to_string_lossy().into_owned();
    let wt_dir_str = wt_dir.to_string_lossy().into_owned();
    let orca_bin_str = stub_bin.join("orca").to_string_lossy().into_owned();
    let path_env = prepended_path(&stub_bin);
    let worker_cmd = format!(r#"test "$(pwd -P)" = "{wt_dir_str}""#);

    let out = h.loom_run_env(
        &[
            "--profile",
            "light",
            "--host",
            "orca",
            "--worktree",
            "--execute",
            "--max-steps",
            "1",
            "--worker-cmd",
            &worker_cmd,
            "--json",
        ],
        &[
            ("WT_MAIN", Some(&wt_main_str)),
            ("WT_DIR", Some(&wt_dir_str)),
            ("LOOM_ORCA_BIN", Some(&orca_bin_str)),
            ("PATH", Some(&path_env)),
        ],
    );
    assert_eq!(out.status, 0, "stderr: {}", out.stderr);
    let j = out.json();
    assert_eq!(
        format!(
            "{}|{}",
            j["host"]["worktreePath"].as_str().unwrap_or(""),
            j["stepsExecuted"][0]["workerExit"]
                .as_i64()
                .map(|n| n.to_string())
                .unwrap_or_default()
        ),
        format!("{wt_dir_str}|0")
    );
}

#[test]
fn standard_autopilot_drives_local_review_sanitized_eval_workspace_gate_rerun_and_record_to_ready_to_publish()
 {
    let h = RunHarness::new();
    h.seed_initialized_repo();
    h.write_repo_file(
        "plugins/loom/.claude-plugin/plugin.json",
        "{\"name\":\"loom\",\"version\":\"0.3.0\"}\n",
    );
    h.write_repo_file(
        ".docs/slice-plans/std.md",
        "# Std Slice\n\nStatus: Approved\n",
    );
    h.commit_repo("seed std slice");
    let base_sha = h.head_sha();

    let finder = h.work.path().join("finder.sh");
    common::write_executable(
        &finder,
        r#"#!/bin/sh
set -e
[ "$LOOM_ROLE" = "review-finder" ]
[ "$LOOM_EVAL_ISOLATED" = "1" ]
[ -d "$LOOM_REVIEW_RUN_DIR/source" ]
jq -n --slurpfile m "$LOOM_REVIEW_RUN_DIR/manifest.json" --arg id "$LOOM_FINDER_ID" '
    ($m[0]) as $m | ($m.finders[] | select(.id == $id)) as $fe |
    {
        protocol: $m.protocol,
        run_id: $m.run_id,
        manifest_sha256: $m.manifest_sha256,
        finder: {id: $id, prompt_version: $fe.prompt.version, prompt_sha256: $fe.prompt.sha256},
        base_sha: $m.base_sha,
        head_sha: $m.head_sha,
        diff_sha256: $m.diff_sha256,
        status: "ran-clean",
        findings: [],
        provenance: {
            adapter: $fe.adapter,
            model_profile: $fe.model_profile,
            started_at: "2026-01-01T00:00:00Z",
            finished_at: "2026-01-01T00:01:00Z",
            truncated: false,
            exit_status: 0
        }
    }' >"$LOOM_FINDER_OUTPUT"
"#,
    );

    let std_worker = h.work.path().join("std-worker.sh");
    common::write_executable(
        &std_worker,
        r#"#!/bin/sh
set -e
if [ "$LOOM_ROLE" = "developer" ]; then
    printf '# Std Slice\n\nStatus: Implemented\n' >"$LOOM_REPO/.docs/slice-plans/std.md"
    printf 'feature\n' >"$LOOM_REPO/feat.txt"
    git -C "$LOOM_REPO" add -A
    git -C "$LOOM_REPO" commit -q -m "implement std slice"
elif [ "$LOOM_ROLE" = "code-evaluator" ]; then
    [ "$LOOM_EVAL_ISOLATED" = "1" ]
    [ "$(pwd -P)" = "$LOOM_EVAL_SOURCE" ]
    [ ! -e "$LOOM_EVAL_SOURCE/.git" ]
    m="$LOOM_EVAL_RUN_DIR/manifest.json"
    ev_dir=$(ls "$LOOM_EVAL_RUN_DIR/reruns" | sort -V | tail -n 1)
    ev_seq="${ev_dir#attempt-}"
    ev_path="$LOOM_EVAL_RUN_DIR/reruns/$ev_dir/gate-rerun.json"
    ev_sha=$(shasum -a 256 <"$ev_path" | cut -d' ' -f1)
    ev_res=$(jq -r .result "$ev_path")
    jq -n -c \
        --slurpfile m "$m" \
        --argjson seq "$ev_seq" \
        --arg res "$ev_res" \
        --arg evsha "$ev_sha" '
        ($m[0]) as $m |
        {
            protocol: "loom-eval-verdict/v1",
            run_id: $m.run_id,
            manifest_sha256: $m.manifest_sha256,
            evaluation_type: $m.evaluation_type,
            artifact: ($m.files[] | select(.role == "artifact") | .path | sub("^inputs/artifact/"; "")),
            head_sha: $m.head_sha,
            base_sha: $m.base_sha,
            verdict: "PASS",
            round: 0,
            title: "Std Slice",
            authority: [],
            findings: [],
            required_changes: [],
            notes: ["verified cleanly"],
            rerun_attempt: {seq: $seq, result: $res, evidence_sha256: $evsha},
            local_review: []
        }' >"$LOOM_EVAL_OUTPUT"
else
    exit 1
fi
"#,
    );

    let finder_cmd = format!("sh {}", finder.display());
    let worker_cmd = format!("sh {}", std_worker.display());

    let out = h.loom_run(&[
        "--profile",
        "standard",
        "--base",
        &base_sha,
        "--host",
        "direct",
        "--execute",
        "--loop",
        "--max-steps",
        "8",
        "--eval-workspace",
        "on",
        "--finder-cmd",
        &finder_cmd,
        "--worker-cmd",
        &worker_cmd,
        "--gate",
        "test -f feat.txt",
        "--json",
    ]);
    assert_eq!(out.status, 3, "stderr: {}", out.stderr);
    let j = out.json();
    assert_eq!(
        format!(
            "{}|{}|{}|{}|{}|{}|{}|{}|{}",
            j["executionStatus"].as_str().unwrap_or(""),
            j["decision"]["action"].as_str().unwrap_or(""),
            j["stepsExecuted"]
                .as_array()
                .map(|a| a.len().to_string())
                .unwrap_or_default(),
            j["stepsExecuted"][0]["action"].as_str().unwrap_or(""),
            j["stepsExecuted"][1]["action"].as_str().unwrap_or(""),
            j["stepsExecuted"][2]["action"].as_str().unwrap_or(""),
            j["stepsExecuted"][2]["evalVerdict"].as_str().unwrap_or(""),
            j["stepsExecuted"][2]["evalGateRerun"]
                .as_bool()
                .map(|b| b.to_string())
                .unwrap_or_default(),
            j["stepsExecuted"][2]["hostEnvScrubbed"]
                .as_bool()
                .map(|b| b.to_string())
                .unwrap_or_default(),
        ),
        "awaiting-landing-inputs|land|3|dispatch|local-review|dispatch|PASS|true|true"
    );
    assert!(
        h.repo
            .join(".docs/evaluations/std-review-findings.md")
            .is_file()
    );
    assert!(h.repo.join(".docs/evaluations/std-eval.md").is_file());
    let plan_text =
        fs::read_to_string(h.repo.join(".docs/slice-plans/std.md")).expect("read std.md");
    assert!(
        plan_text.lines().any(|l| l == "Status: Ready to Publish"),
        "std.md:\n{plan_text}"
    );
}

#[test]
fn standard_autopilot_local_review_fails_closed_if_any_finder_fails_without_assembling_findings() {
    let h = RunHarness::new();
    let base_sha = h.seed_initialized_repo();
    h.write_repo_file(
        "plugins/loom/.claude-plugin/plugin.json",
        "{\"name\":\"loom\",\"version\":\"0.3.0\"}\n",
    );
    h.write_repo_file(
        ".docs/slice-plans/failrv.md",
        "# FailRv\n\nStatus: Implemented\n",
    );
    h.write_repo_file("code.txt", "code change\n");
    h.commit_repo("implemented failrv");

    let out = h.loom_run(&[
        "--profile",
        "standard",
        "--base",
        &base_sha,
        "--host",
        "direct",
        "--execute",
        "--finder-cmd",
        "exit 9",
        "--gate",
        "test -f code.txt",
        "--json",
    ]);
    assert_eq!(out.status, 1, "stderr: {}", out.stderr);
    let j = out.json();
    assert_eq!(
        format!(
            "{}|{}|{}",
            j["executionStatus"].as_str().unwrap_or(""),
            j["stepsExecuted"][0]["action"].as_str().unwrap_or(""),
            j["stepsExecuted"][0]["workerExit"]
                .as_i64()
                .map(|n| n.to_string())
                .unwrap_or_default(),
        ),
        "local-review-failed|local-review|9"
    );
    assert!(
        !h.repo
            .join(".docs/evaluations/failrv-review-findings.md")
            .exists()
    );
}

#[test]
fn autopilot_finalize_dispatches_developer_finalize_pass_on_landed_slice_to_done() {
    let h = RunHarness::new();
    h.seed_initialized_repo();
    h.write_repo_file(".docs/slice-plans/fin.md", "# Fin\n\nStatus: Landed\n");
    h.commit_repo("landed fin");

    let fin_worker = h.work.path().join("fin-worker.sh");
    common::write_executable(
        &fin_worker,
        r#"#!/bin/sh
set -e
[ "$LOOM_ROLE" = "developer" ]
[ "$LOOM_ACTION" = "finalize" ]
[ "$LOOM_VERIFY_INTEGRATED" = "1" ]
mkdir -p "$LOOM_REPO/.docs/slice-plans/archive"
printf '# Fin\n\nStatus: Archived\n' >"$LOOM_REPO/.docs/slice-plans/archive/fin.md"
rm -f "$LOOM_REPO/.docs/slice-plans/fin.md"
git -C "$LOOM_REPO" add -A
git -C "$LOOM_REPO" commit -q -m "finalize fin"
"#,
    );
    let worker_cmd = format!("sh {}", fin_worker.display());

    let out = h.loom_run(&[
        "--host",
        "direct",
        "--execute",
        "--loop",
        "--max-steps",
        "4",
        "--worker-cmd",
        &worker_cmd,
        "--json",
    ]);
    assert_eq!(out.status, 0, "stderr: {}", out.stderr);
    let j = out.json();
    assert_eq!(
        format!(
            "{}|{}|{}|{}|{}",
            j["executionStatus"].as_str().unwrap_or(""),
            j["decision"]["action"].as_str().unwrap_or(""),
            j["stepsExecuted"]
                .as_array()
                .map(|a| a.len().to_string())
                .unwrap_or_default(),
            j["stepsExecuted"][0]["action"].as_str().unwrap_or(""),
            j["stepsExecuted"][0]["workerExit"]
                .as_i64()
                .map(|n| n.to_string())
                .unwrap_or_default(),
        ),
        "done|done|1|finalize|0"
    );
    assert!(!h.repo.join(".docs/slice-plans/fin.md").exists());
    assert!(h.repo.join(".docs/slice-plans/archive/fin.md").is_file());
}
