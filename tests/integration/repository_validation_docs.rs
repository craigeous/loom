use crate::common;

use common::{CmdOutput, TempDir};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::OnceLock;

const RELATIVE_LINK_ALLOWLIST: &str = "scripts/validation/relative-link-allowlist.txt";
const V020_RELEASE_EVIDENCE_REL: &str = ".docs/evaluations/release-evidence/v0.2.0.json";
const V030_RELEASE_EVIDENCE_REL: &str = ".docs/evaluations/release-evidence/v0.3.0.json";
const V040_RELEASE_EVIDENCE_REL: &str = ".docs/evaluations/release-evidence/v0.4.0.json";
const V041_RELEASE_EVIDENCE_REL: &str = ".docs/evaluations/release-evidence/v0.4.1.json";
const RELEASE_EVIDENCE_SCHEMA_REL: &str =
    "plugins/loom/schemas/loom-release-evidence-v1.schema.json";

struct MetadataFixture {
    root: TempDir,
}

impl MetadataFixture {
    fn new() -> Self {
        let root = TempDir::from_template("metadata", common::metadata_root_template());
        Self { root }
    }

    fn path(&self) -> &Path {
        self.root.path()
    }

    fn root_str(&self) -> &str {
        self.root
            .path()
            .to_str()
            .expect("temp root must be valid UTF-8")
    }

    fn validate(&self, extra_args: &[&str]) -> CmdOutput {
        let mut args = vec!["--root", self.root_str()];
        args.extend_from_slice(extra_args);
        common::run_validate_in_process(&args)
    }

    fn validate_shim(&self, extra_args: &[&str]) -> CmdOutput {
        let mut args = vec!["--root", self.root_str()];
        args.extend_from_slice(extra_args);
        common::run_shim("scripts/validate-repository", &args, None, &[], None)
    }

    fn metadata(&self) -> CmdOutput {
        self.validate(&["--metadata"])
    }

    fn links(&self) -> CmdOutput {
        self.validate(&["--links"])
    }

    fn put(&self, rel: &str, content: &str) {
        common::write_file(&self.path().join(rel), content);
    }

    fn append(&self, rel: &str, suffix: &str) {
        let path = self.path().join(rel);
        let mut existing = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        existing.push_str(suffix);
        common::write_file(&path, &existing);
    }

    fn read(&self, rel: &str) -> String {
        let path = self.path().join(rel);
        fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()))
    }

    fn remove(&self, rel: &str) {
        let path = self.path().join(rel);
        fs::remove_file(&path)
            .unwrap_or_else(|e| panic!("failed to remove {}: {e}", path.display()));
    }

    fn copy_from_repo(&self, repo_rel: &str, dst_rel: &str) {
        let src = common::repo_root().join(repo_rel);
        let dst = self.path().join(dst_rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::copy(&src, &dst).unwrap_or_else(|e| {
            panic!("failed to copy {} -> {}: {e}", src.display(), dst.display())
        });
    }

    fn copy_rel(&self, src_rel: &str, dst_rel: &str) {
        let src = self.path().join(src_rel);
        let dst = self.path().join(dst_rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::copy(&src, &dst).unwrap_or_else(|e| {
            panic!("failed to copy {} -> {}: {e}", src.display(), dst.display())
        });
    }

    fn mutate_json(&self, rel: &str, mutator: impl FnOnce(&mut Value)) {
        let path = self.path().join(rel);
        let raw = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        let mut val: Value = serde_json::from_str(&raw)
            .unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()));
        mutator(&mut val);
        let rendered = format!(
            "{}\n",
            serde_json::to_string_pretty(&val)
                .unwrap_or_else(|e| panic!("failed to serialize {}: {e}", path.display()))
        );
        common::write_file(&path, &rendered);
    }

    fn replace_in_file(&self, rel: &str, from: &str, to: &str) {
        let content = self.read(rel);
        let updated = content.replace(from, to);
        assert_ne!(
            content, updated,
            "expected '{from}' in {rel} for replacement"
        );
        self.put(rel, &updated);
    }

    fn replace_regex_in_file(&self, rel: &str, pattern: &str, replacement: &str) {
        let content = self.read(rel);
        let re = Regex::new(pattern).unwrap();
        assert!(
            re.is_match(&content),
            "expected pattern /{pattern}/ to match in {rel}"
        );
        let updated = re.replace_all(&content, replacement).into_owned();
        self.put(rel, &updated);
    }

    fn delete_lines_matching(&self, rel: &str, pattern: &str) {
        let content = self.read(rel);
        let re = Regex::new(pattern).unwrap();
        let mut kept: Vec<&str> = content.lines().filter(|line| !re.is_match(line)).collect();
        let mut rendered = kept.join("\n");
        if content.ends_with('\n') && !kept.is_empty() {
            rendered.push('\n');
        }
        kept.clear();
        self.put(rel, &rendered);
    }

    fn install_release_evidence(&self) {
        self.copy_from_repo(
            "scripts/tests/fixtures/release-evidence/v0.2.0-valid.json.in",
            V020_RELEASE_EVIDENCE_REL,
        );
    }

    fn install_correction(&self, n: usize, prior: &str) {
        let dir = self.path().join(".docs/evaluations/release-evidence");
        let sha = common::sha256_file(&dir.join(prior));
        let base_raw = self.read(V020_RELEASE_EVIDENCE_REL);
        let mut val: Value = serde_json::from_str(&base_raw).unwrap();
        val["supersedes"] = json!({
            "path": format!(".docs/evaluations/release-evidence/{prior}"),
            "sha256": sha,
        });
        let out_rel = format!(".docs/evaluations/release-evidence/v0.2.0.corr{n}.json");
        self.put(
            &out_rel,
            &format!("{}\n", serde_json::to_string_pretty(&val).unwrap()),
        );
    }

    fn install_five_harness_release_evidence(
        &self,
        release: &str,
        tag: &str,
        matrix: &str,
        dest_rel: &str,
    ) {
        let raw = fs::read_to_string(
            common::repo_root()
                .join("scripts/tests/fixtures/release-evidence/v0.2.0-valid.json.in"),
        )
        .unwrap();
        let mut val: Value = serde_json::from_str(&raw).unwrap();
        val["release"] = json!(release);
        val["tag"] = json!(tag);
        val["matrix"] = json!(matrix);
        val["pairs"][0]["e1"]["matrix"] = json!(matrix);
        val["pairs"][1]["e1"]["matrix"] = json!(matrix);

        let template = val["pairs"][0].clone();

        let mut antigravity = template.clone();
        antigravity["harness"] = json!("antigravity-cli");
        antigravity["client"] = json!("antigravity");
        antigravity["floor"] = json!("1.4.12");
        antigravity["e1"]["entry"] = json!("antigravity");
        antigravity["e2"]["binding"] = json!("antigravity-plugin-root/v1");
        antigravity["authSource"] = json!("host-account-isolated");

        let mut orca = template.clone();
        orca["harness"] = json!("orca-host");
        orca["client"] = json!("orca");
        orca["floor"] = json!("1.4.250");
        orca["e1"]["entry"] = json!("orca");
        orca["e2"]["binding"] = json!("orca-host/v1");
        orca["authSource"] = json!("host-session-isolated");
        orca["evaluatorDelegation"] = json!({
            "evaluatorHarness": "codex-cli",
            "evaluatorFamily": "openai",
            "workspace": "isolated-posix",
            "verified": true,
        });

        let mut hc = template;
        hc["harness"] = json!("hc-host");
        hc["client"] = json!("hc");
        hc["floor"] = json!("0.1.16");
        hc["e1"]["entry"] = json!("hc");
        hc["e2"]["binding"] = json!("hc-host/v1");
        hc["authSource"] = json!("host-session-isolated");
        hc["evaluatorDelegation"] = json!({
            "evaluatorHarness": "claude-code-cli",
            "evaluatorFamily": "anthropic",
            "workspace": "isolated-posix",
            "verified": true,
        });

        let pairs = val["pairs"].as_array_mut().unwrap();
        pairs.push(antigravity);
        pairs.push(orca);
        pairs.push(hc);
        val["ownerAck"]["pairs"] = json!([
            "claude-code-cli",
            "codex-cli",
            "antigravity-cli",
            "orca-host",
            "hc-host"
        ]);

        self.put(
            dest_rel,
            &format!("{}\n", serde_json::to_string_pretty(&val).unwrap()),
        );
    }
}

struct DocsFixture {
    inner: MetadataFixture,
}

impl DocsFixture {
    fn build_uncached() -> Self {
        let inner = MetadataFixture::new();
        inner.replace_regex_in_file(
            "README.md",
            r"(?m)^Current milestone: M[0-9]+$",
            "Current milestone: M6",
        );
        inner.put(
            ".docs/status/handoff.md",
            "# Session Handoff\nStatus: Living\n\nCurrent milestone: M6\n\n## Start here each session\nRead.\n\n## Where things stand\nFine.\n",
        );
        inner.put(
            ".docs/status/progress.md",
            "# Progress\nStatus: Living\n\nCurrent milestone: M6\n\n## Action history\n\n- 2026-10-31 — Did a thing.\n",
        );
        inner.put(
            ".docs/status/roadmap.md",
            "# Roadmap\nStatus: Living\n\nCurrent milestone: M6\n\n## Repository improvement program (2026)\n\n- [x] **M5 — Done** (complete):\n- [ ] **M6 — Current** (in progress):\n- [ ] **M7 — Later**:\n",
        );

        let fixture = Self { inner };
        fixture.inventory_plugin_links();

        fixture.git_ok(&["init", "-q"]);
        fixture.git_ok(&["config", "user.name", "Fixture"]);
        fixture.git_ok(&["config", "user.email", "fixture@example.invalid"]);
        fixture.git_ok(&["config", "commit.gpgsign", "false"]);
        fixture.git_ok(&["config", "core.hooksPath", "/dev/null"]);

        fixture
            .inner
            .put(".docs/research/r.md", "# Research\nStatus: Approved\n");
        fixture.inner.put(
            ".docs/ADR/0001-a.md",
            "# ADR 0001: A\nStatus: Accepted\n\n## Context\nGrounded in [research](../research/r.md); prior authority [spec](../spec/00-a.md).\n\n## Decision\nDecide.\n\n## Consequences\nConsequences.\n",
        );
        fixture.inner.put(
            ".docs/spec/00-a.md",
            "# Spec A\nStatus: Approved\n\n## Authority\nDerived from [ADR 0001](../ADR/0001-a.md).\n",
        );
        fixture.inner.put(
            ".docs/slice-plans/p.md",
            "# Plan P\nStatus: Approved\nTarget specs: 00-a.md\n\n## Context\n## Out of Scope & Threat-Model Boundary\n## Steps\n## Verification\n## Revision Log\n",
        );
        fixture.inner.put(
            ".docs/evaluations/p-plan-eval.md",
            "# Evaluation: P\nVerdict: PASS\nRound: 0\nReviewed against: [spec](../spec/00-a.md)\n\n## Summary\nFine.\n\n## Findings\nNone.\n",
        );
        fixture.commit("initial");
        fixture
    }

    fn new() -> Self {
        static DOCS_FIXTURE_TEMPLATE: OnceLock<common::InMemoryTemplate> = OnceLock::new();
        let tpl = DOCS_FIXTURE_TEMPLATE.get_or_init(|| {
            let fixture = Self::build_uncached();
            common::InMemoryTemplate::capture(fixture.inner.path())
        });
        let root = TempDir::from_template("metadata", tpl);
        Self {
            inner: MetadataFixture { root },
        }
    }

    fn inventory_plugin_links(&self) {
        self.inner.put(RELATIVE_LINK_ALLOWLIST, "");
        let out = self.inner.links();
        let re = Regex::new(
            r"^([^:]+): (missing or unsafe relative-link target|missing Markdown fragment): (.*)$",
        )
        .unwrap();
        let mut entries = BTreeSet::new();
        for line in out.combined.lines() {
            if let Some(caps) = re.captures(line) {
                entries.insert(format!("{}\t{}\tfixture", &caps[1], &caps[3]));
            }
        }
        let mut allowlist = String::new();
        for entry in entries {
            allowlist.push_str(&entry);
            allowlist.push('\n');
        }
        self.inner.put(RELATIVE_LINK_ALLOWLIST, &allowlist);
    }

    fn git_ok(&self, args: &[&str]) -> CmdOutput {
        let out = common::git_env(
            self.inner.path(),
            args,
            &[
                ("GIT_AUTHOR_NAME", Some("Fixture")),
                ("GIT_AUTHOR_EMAIL", Some("fixture@example.invalid")),
                ("GIT_COMMITTER_NAME", Some("Fixture")),
                ("GIT_COMMITTER_EMAIL", Some("fixture@example.invalid")),
            ],
        );
        assert_eq!(
            out.status, 0,
            "git {:?} failed (exit {}):\n{}",
            args, out.status, out.combined
        );
        out
    }

    fn head_sha(&self) -> String {
        self.git_ok(&["rev-parse", "HEAD"])
            .trimmed_stdout()
            .to_string()
    }

    fn commit(&self, msg: &str) -> String {
        self.git_ok(&["add", "-A"]);
        self.git_ok(&["commit", "-q", "-m", msg]);
        self.head_sha()
    }

    fn docs_all(&self) -> CmdOutput {
        self.docs_all_args(&[])
    }

    fn docs_all_args(&self, extra: &[&str]) -> CmdOutput {
        self.git_ok(&["add", "-A"]);
        let mut args = Vec::with_capacity(1 + extra.len());
        args.push("--all");
        args.extend_from_slice(extra);
        self.inner.validate(&args)
    }

    fn set_status(&self, rel: &str, status: &str) {
        self.inner
            .replace_regex_in_file(rel, r"(?m)^Status: .*$", &format!("Status: {status}"));
    }

    fn put_eval(&self, name: &str, verdict: &str, round: usize, extra_headers: &[&str]) {
        let mut text = format!(
            "# Evaluation: P\nVerdict: {verdict}\nRound: {round}\nReviewed against: [spec](../spec/00-a.md)\n"
        );
        for line in extra_headers {
            text.push_str(line);
            text.push('\n');
        }
        text.push_str("\n## Summary\nx\n\n## Findings\nNone.\n");
        self.inner.put(&format!(".docs/evaluations/{name}"), &text);
    }

    fn living_fail(&self, expected: &str) {
        let out = self.docs_all();
        assert_eq!(out.status, 1, "expected exit 1, got:\n{}", out.combined);
        assert!(
            out.combined.contains(expected),
            "expected '{expected}' in:\n{}",
            out.combined
        );
    }
}

fn assert_release_evidence_rejected(mutator: impl FnOnce(&mut Value), expected: &str) {
    let fixture = MetadataFixture::new();
    fixture.install_release_evidence();
    fixture.mutate_json(V020_RELEASE_EVIDENCE_REL, mutator);
    let out = fixture.metadata();
    assert_eq!(out.status, 1, "expected exit 1, got:\n{}", out.combined);
    let prefix = format!("{V020_RELEASE_EVIDENCE_REL}: ");
    assert!(
        out.combined.contains(&prefix) && out.combined.contains(expected),
        "expected '{prefix}...{expected}' in:\n{}",
        out.combined
    );
}

fn collect_files_under(dir: &Path, skip_bats: bool, out: &mut Vec<std::path::PathBuf>) {
    if !dir.exists() {
        return;
    }
    if dir.is_file() {
        if !(skip_bats && dir.extension().and_then(|s| s.to_str()) == Some("bats")) {
            out.push(dir.to_path_buf());
        }
        return;
    }
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_files_under(&path, skip_bats, out);
        } else if !(skip_bats && path.extension().and_then(|s| s.to_str()) == Some("bats")) {
            out.push(path);
        }
    }
}

// ---- documentation-state validation (--all) ----

#[test]
fn docs_state_valid_fixture_passes_and_reports_transitions_unverified() {
    let f = DocsFixture::new();
    let out = f.docs_all();
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);
    assert!(
        out.combined.contains("Repository all validation passed"),
        "unexpected output:\n{}",
        out.combined
    );
    assert!(
        out.combined
            .contains("status transitions were not verified"),
        "unexpected output:\n{}",
        out.combined
    );
}

#[test]
fn docs_state_illegal_and_duplicate_status_fields_name_the_file() {
    let f = DocsFixture::new();
    f.set_status(".docs/spec/00-a.md", "Done");
    f.inner.replace_regex_in_file(
        ".docs/ADR/0001-a.md",
        r"(?m)^Status: Accepted$",
        "Status: Accepted\nStatus: Draft",
    );
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains(".docs/spec/00-a.md: illegal spec status 'Done'"),
        "{}",
        out.combined
    );
    assert!(
        out.combined
            .contains(".docs/ADR/0001-a.md: expected exactly one 'Status:' field, found 2"),
        "{}",
        out.combined
    );

    f.set_status(".docs/slice-plans/p.md", "Accepted");
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains(".docs/slice-plans/p.md: illegal plan status 'Accepted'"),
        "{}",
        out.combined
    );
}

#[test]
fn docs_state_archived_plans_must_be_landed_or_archived_and_plan_identity_is_unique() {
    let f = DocsFixture::new();
    fs::create_dir_all(f.inner.path().join(".docs/slice-plans/archive")).unwrap();
    f.inner
        .copy_rel(".docs/slice-plans/p.md", ".docs/slice-plans/archive/q.md");
    f.inner
        .copy_rel(".docs/slice-plans/p.md", ".docs/slice-plans/p-plan.md");
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("archive/q.md: archived plan must be Landed or Archived, found 'Approved'"),
        "{}",
        out.combined
    );
    assert!(
        out.combined
            .contains("slice-plans/p.md: slice 'p' has more than one active plan"),
        "{}",
        out.combined
    );
    assert!(
        out.combined
            .contains("slice-plans/p-plan.md: slice 'p' has more than one active plan"),
        "{}",
        out.combined
    );
}

#[test]
fn repository_preserved_dogfood_evidence_validates_against_its_schema() {
    let f = MetadataFixture::new();
    f.copy_from_repo(
        ".docs/evaluations/macos-dual-client-dogfood-evidence.json",
        ".docs/evaluations/macos-dual-client-dogfood-evidence.json",
    );
    let schema =
        common::repo_root().join("plugins/loom/schemas/loom-dogfood-evidence-v1.schema.json");
    let valid_doc: Value =
        serde_json::from_str(&f.read(".docs/evaluations/macos-dual-client-dogfood-evidence.json"))
            .unwrap();
    common::validate_json_schema(&schema, &valid_doc)
        .expect("dogfood evidence should match schema");

    let out = f.metadata();
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);

    f.mutate_json(
        ".docs/evaluations/macos-dual-client-dogfood-evidence.json",
        |v| {
            v["state"] = json!("bogus");
        },
    );
    let invalid_doc: Value =
        serde_json::from_str(&f.read(".docs/evaluations/macos-dual-client-dogfood-evidence.json"))
            .unwrap();
    assert!(common::validate_json_schema(&schema, &invalid_doc).is_err());

    let out = f.metadata();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains(".docs/evaluations/macos-dual-client-dogfood-evidence.json: schema /state"),
        "{}",
        out.combined
    );
}

#[test]
fn docs_state_evaluation_names_accept_every_legal_form_and_reject_others() {
    let f = DocsFixture::new();
    f.inner
        .put(".docs/evaluations/p-review-findings.md", "findings\n");
    f.inner
        .put(".docs/evaluations/p-acceptance.md", "acceptance\n");
    f.inner.copy_from_repo(
        ".docs/evaluations/macos-dual-client-dogfood-evidence.json",
        ".docs/evaluations/macos-dual-client-dogfood-evidence.json",
    );
    f.inner
        .delete_lines_matching(RELATIVE_LINK_ALLOWLIST, "dogfood-evidence\\.json");
    f.put_eval(
        "2026-01-02-r-eval.md",
        "PASS",
        0,
        &["Artifact: [r](../research/r.md)"],
    );
    let out = f.docs_all();
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);

    f.inner.put(".docs/evaluations/notes.md", "notes\n");
    f.inner.copy_rel(
        ".docs/evaluations/p-plan-eval.md",
        ".docs/evaluations/2026-13-40-r-eval.md",
    );
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains(".docs/evaluations/notes.md: name is not"),
        "{}",
        out.combined
    );
    assert!(
        out.combined
            .contains("2026-13-40-r-eval.md: invalid date prefix"),
        "{}",
        out.combined
    );
}

#[test]
fn docs_state_round_verdict_and_status_fields_on_evaluations_are_validated() {
    let f = DocsFixture::new();
    f.inner.replace_regex_in_file(
        ".docs/evaluations/p-plan-eval.md",
        r"(?m)^Round: 0$",
        "Status: Evaluated\nRound: -1",
    );
    f.inner.replace_regex_in_file(
        ".docs/evaluations/p-plan-eval.md",
        r"(?m)^Verdict: PASS$",
        "Verdict: MAYBE",
    );
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("p-plan-eval.md: Round must be a nonnegative decimal integer"),
        "{}",
        out.combined
    );
    assert!(
        out.combined
            .contains("p-plan-eval.md: Verdict must be PASS or FAIL"),
        "{}",
        out.combined
    );
    assert!(
        out.combined
            .contains("p-plan-eval.md: evaluation must not carry a 'Status:' field"),
        "{}",
        out.combined
    );
}

#[test]
fn docs_state_round_sequence_follows_commit_ancestry_and_rejects_unrecorded_resets() {
    let f = DocsFixture::new();
    let first = f.head_sha();
    let first_commit = format!("Commit: {first}");
    f.put_eval("p-plan-eval.md", "FAIL", 0, &[&first_commit]);
    let second = f.commit("plan fail");
    let second_commit = format!("Commit: {second}");

    f.put_eval("p-eval.md", "PASS", 0, &[&second_commit]);
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined.contains("p-eval.md: round 0 follows")
            && out.combined.contains("expected exactly 1"),
        "{}",
        out.combined
    );

    f.put_eval("p-eval.md", "PASS", 3, &[&second_commit]);
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined.contains("p-eval.md: round 3 follows")
            && out.combined.contains("expected exactly 1"),
        "{}",
        out.combined
    );

    f.put_eval("p-eval.md", "PASS", 1, &[&second_commit]);
    let out = f.docs_all();
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);

    f.put_eval("p-eval.md", "FAIL", 2, &[&second_commit]);
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
}

#[test]
fn docs_state_first_evaluation_must_be_round_0_and_ordering_needs_a_recorded_commit() {
    let f = DocsFixture::new();
    f.put_eval("p-plan-eval.md", "PASS", 2, &[]);
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("p-plan-eval.md: first evaluation of 'p' must be Round: 0, found 2"),
        "{}",
        out.combined
    );

    f.put_eval("p-plan-eval.md", "FAIL", 0, &[]);
    f.put_eval("p-eval.md", "PASS", 1, &[]);
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined.contains(
            "p-eval.md: cannot order evaluations: the recorded reviewed 'Commit:' is missing"
        ),
        "{}",
        out.combined
    );
    assert!(
        out.combined
            .contains("p-plan-eval.md: cannot order evaluations"),
        "{}",
        out.combined
    );
}

#[test]
fn docs_state_non_merits_fail_does_not_advance_and_owner_reset_must_be_a_recorded_decision() {
    let f = DocsFixture::new();
    let first = f.head_sha();
    let first_commit = format!("Commit: {first}");
    f.put_eval(
        "p-plan-eval.md",
        "FAIL",
        0,
        &[&first_commit, "Run-Status: infrastructure-blocked"],
    );
    let second = f.commit("blocked");
    let second_commit = format!("Commit: {second}");
    f.put_eval("p-eval.md", "PASS", 0, &[&second_commit]);
    let out = f.docs_all();
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);

    f.put_eval(
        "p-plan-eval.md",
        "FAIL",
        0,
        &[&first_commit, "Run-Status: flaky"],
    );
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("p-plan-eval.md: Run-Status must be one of invalid, infrastructure-blocked"),
        "{}",
        out.combined
    );

    f.put_eval("p-plan-eval.md", "FAIL", 4, &[&first_commit]);
    f.put_eval(
        "p-eval.md",
        "FAIL",
        0,
        &[&second_commit, "Owner-Reset: yes"],
    );
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("p-eval.md: Owner-Reset must record an owner decision naming 'p'"),
        "{}",
        out.combined
    );

    f.put_eval(
        "p-eval.md",
        "FAIL",
        0,
        &[
            &second_commit,
            "Owner-Reset: owner decision for p: materially new direction, reset to 0",
        ],
    );
    let out = f.docs_all();
    assert!(
        !out.combined.contains("p-eval.md:"),
        "did not expect p-eval.md errors:\n{}",
        out.combined
    );
}

#[test]
fn docs_state_required_headings_and_authority_references_are_enforced() {
    let f = DocsFixture::new();
    f.inner.put(
        ".docs/spec/00-a.md",
        "# Spec\nStatus: Approved\n\n## Authority\nSee ADR 0001 by name only.\n",
    );
    f.inner.put(
        ".docs/ADR/0001-a.md",
        "# ADR\nStatus: Accepted\n\n## Context\nNo links.\n",
    );
    f.inner.put(
        ".docs/slice-plans/p.md",
        "# Plan\nStatus: Approved\n\n## Context\nNothing.\n",
    );
    f.inner.put(
        ".docs/evaluations/p-plan-eval.md",
        "# Eval\nVerdict: PASS\nRound: 0\n\n## Summary\nx\n",
    );
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("spec/00-a.md: Authority section must link at least one existing ADR"),
        "{}",
        out.combined
    );
    assert!(
        out.combined
            .contains("ADR/0001-a.md: missing required heading 'Decision'"),
        "{}",
        out.combined
    );
    assert!(
        out.combined
            .contains("ADR/0001-a.md: body must link existing approved research"),
        "{}",
        out.combined
    );
    assert!(
        out.combined
            .contains("slice-plans/p.md: missing required heading 'Steps'"),
        "{}",
        out.combined
    );
    assert!(
        out.combined
            .contains("slice-plans/p.md: plan must identify target specs"),
        "{}",
        out.combined
    );
    assert!(
        out.combined
            .contains("p-plan-eval.md: missing required heading 'Findings'"),
        "{}",
        out.combined
    );
    assert!(
        out.combined
            .contains("p-plan-eval.md: evaluation header must identify"),
        "{}",
        out.combined
    );
}

#[test]
fn docs_state_historical_links_are_checked_under_all_but_not_links_mode() {
    let f = DocsFixture::new();
    f.inner
        .append(".docs/evaluations/p-plan-eval.md", "[gone](missing.md)\n");
    f.git_ok(&["add", "-A"]);

    let out = f.inner.links();
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);

    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined.contains(
            ".docs/evaluations/p-plan-eval.md: missing or unsafe relative-link target: missing.md"
        ),
        "{}",
        out.combined
    );

    f.inner.append(
        RELATIVE_LINK_ALLOWLIST,
        ".docs/evaluations/p-plan-eval.md\tmissing.md\thistorical pointer\n",
    );
    let out = f.docs_all();
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);
}

#[test]
fn docs_state_rule_exceptions_are_exact_and_stale_ones_fail() {
    let f = DocsFixture::new();
    f.inner.put(
        ".docs/evaluations/old-eval.md",
        "# Old\nVerdict: PASS\nRound: 0\nReviewed against: x\n\n## Findings\nnone\n",
    );
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("old-eval.md: missing required heading 'Summary' [heading-summary]"),
        "{}",
        out.combined
    );

    f.inner.append(
        RELATIVE_LINK_ALLOWLIST,
        ".docs/evaluations/old-eval.md\trule:heading-summary\tpre-template\n.docs/evaluations/p-plan-eval.md\trule:heading-summary\tnot needed\n",
    );
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        !out.combined
            .contains("old-eval.md: missing required heading"),
        "{}",
        out.combined
    );
    assert!(
        out.combined.contains(
            "stale rule exception: .docs/evaluations/p-plan-eval.md\trule:heading-summary"
        ),
        "{}",
        out.combined
    );
}

#[test]
fn baseline_legal_transition() {
    let f = DocsFixture::new();
    let base = f.head_sha();
    f.set_status(".docs/slice-plans/p.md", "In Progress");
    f.commit("progress");
    f.set_status(".docs/slice-plans/p.md", "Implemented");
    let out = f.docs_all_args(&["--baseline", &base]);
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);
    assert!(
        !out.combined.contains("were not verified"),
        "{}",
        out.combined
    );

    f.set_status(".docs/slice-plans/p.md", "In Progress");
    let out = f.docs_all_args(&["--baseline", "HEAD"]);
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);
}

#[test]
fn baseline_illegal_transition() {
    let f = DocsFixture::new();
    f.set_status(".docs/slice-plans/p.md", "Implemented");
    let base = f.commit("implemented");
    f.set_status(".docs/ADR/0001-a.md", "Draft");
    f.set_status(".docs/slice-plans/p.md", "Approved");
    f.set_status(".docs/spec/00-a.md", "Abandoned");
    let out = f.docs_all_args(&["--baseline", &base]);
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains(".docs/ADR/0001-a.md: baseline: illegal status transition"),
        "{}",
        out.combined
    );
    assert!(
        out.combined.contains(
            ".docs/slice-plans/p.md: baseline: illegal status transition (.docs/slice-plans/p.md 'Implemented' -> .docs/slice-plans/p.md 'Approved')"
        ),
        "{}",
        out.combined
    );
    assert!(
        !out.combined.contains("spec/00-a.md: baseline"),
        "{}",
        out.combined
    );
}

#[test]
fn baseline_archive_rename() {
    let f = DocsFixture::new();
    f.set_status(".docs/slice-plans/p.md", "Landed");
    let base = f.commit("landed");
    fs::create_dir_all(f.inner.path().join(".docs/slice-plans/archive")).unwrap();
    f.git_ok(&[
        "mv",
        ".docs/slice-plans/p.md",
        ".docs/slice-plans/archive/p.md",
    ]);
    f.set_status(".docs/slice-plans/archive/p.md", "Archived");
    let out = f.docs_all_args(&["--baseline", &base]);
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);

    f.set_status(".docs/slice-plans/archive/p.md", "Landed");
    let out = f.docs_all_args(&["--baseline", &base]);
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);

    f.commit("archive");
    f.git_ok(&[
        "mv",
        ".docs/slice-plans/archive/p.md",
        ".docs/slice-plans/p.md",
    ]);
    let out = f.docs_all_args(&["--baseline", "HEAD"]);
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("baseline: archived plan was reactivated"),
        "{}",
        out.combined
    );
}

#[test]
fn baseline_archive_rename_before_landing_is_rejected() {
    let f = DocsFixture::new();
    let base = f.head_sha();
    fs::create_dir_all(f.inner.path().join(".docs/slice-plans/archive")).unwrap();
    f.git_ok(&[
        "mv",
        ".docs/slice-plans/p.md",
        ".docs/slice-plans/archive/p.md",
    ]);
    f.set_status(".docs/slice-plans/archive/p.md", "Landed");
    let out = f.docs_all_args(&["--baseline", &base]);
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("archive/p.md: baseline: archive rename before landing"),
        "{}",
        out.combined
    );
}

#[test]
fn baseline_invalid_ref() {
    let f = DocsFixture::new();
    let out = f.docs_all_args(&["--baseline", "no-such-ref"]);
    assert_eq!(out.status, 2, "expected exit 2:\n{}", out.combined);
    assert!(
        out.combined
            .contains("baseline ref is unavailable: no-such-ref"),
        "{}",
        out.combined
    );

    f.git_ok(&["branch", "dup"]);
    f.git_ok(&["tag", "dup"]);
    let out = f.docs_all_args(&["--baseline", "dup"]);
    assert_eq!(out.status, 2, "expected exit 2:\n{}", out.combined);
    assert!(
        out.combined.contains("ambiguous baseline ref: dup"),
        "{}",
        out.combined
    );

    let out = f.docs_all_args(&["--baseline", "--root"]);
    assert_eq!(out.status, 2, "expected exit 2:\n{}", out.combined);

    let nogit = TempDir::new("nogit");
    let nogit_str = nogit.path().to_str().unwrap();
    let out = common::run_loom(
        &[
            "validate",
            "--root",
            nogit_str,
            "--all",
            "--baseline",
            "HEAD",
        ],
        None,
        &[],
        None,
    );
    assert_eq!(out.status, 2, "expected exit 2:\n{}", out.combined);
}

#[test]
fn baseline_usage_errors() {
    let f = DocsFixture::new();

    for runner in [
        MetadataFixture::validate as fn(&MetadataFixture, &[&str]) -> CmdOutput,
        MetadataFixture::validate_shim,
    ] {
        let out = runner(&f.inner, &["--links", "--baseline", "HEAD"]);
        assert_eq!(out.status, 2, "expected exit 2:\n{}", out.combined);
        assert!(
            out.combined.contains("--baseline is only valid with --all"),
            "{}",
            out.combined
        );

        let out = runner(&f.inner, &["--metadata", "--baseline", "HEAD"]);
        assert_eq!(out.status, 2, "expected exit 2:\n{}", out.combined);

        let out = runner(&f.inner, &["--baseline", "HEAD"]);
        assert_eq!(out.status, 2, "expected exit 2:\n{}", out.combined);

        let out = runner(&f.inner, &["--all", "--baseline"]);
        assert_eq!(out.status, 2, "expected exit 2:\n{}", out.combined);
        assert!(
            out.combined.contains("--baseline requires a Git ref"),
            "{}",
            out.combined
        );

        let out = runner(
            &f.inner,
            &["--all", "--baseline", "HEAD", "--baseline", "HEAD"],
        );
        assert_eq!(out.status, 2, "expected exit 2:\n{}", out.combined);
        assert!(
            out.combined.contains(
                "usage: validate-repository [--root PATH] (--metadata|--links|--all) [--baseline REF]"
            ),
            "unexpected usage output:\n{}",
            out.combined
        );
    }
}

#[test]
fn baseline_transitive_jump_without_intermediate_evidence_is_rejected() {
    let f = DocsFixture::new();
    let base = f.head_sha();
    f.set_status(".docs/slice-plans/p.md", "Implemented");
    let out = f.docs_all_args(&["--baseline", &base]);
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined.contains(
            "p.md: baseline: illegal status transition (.docs/slice-plans/p.md 'Approved' -> .docs/slice-plans/p.md 'Implemented')"
        ),
        "{}",
        out.combined
    );
}

#[test]
fn baseline_ready_to_publish_cannot_move_directly_into_the_archive() {
    let f = DocsFixture::new();
    f.set_status(".docs/slice-plans/p.md", "Ready to Publish");
    let base = f.commit("ready");
    fs::create_dir_all(f.inner.path().join(".docs/slice-plans/archive")).unwrap();
    f.git_ok(&[
        "mv",
        ".docs/slice-plans/p.md",
        ".docs/slice-plans/archive/p.md",
    ]);
    f.set_status(".docs/slice-plans/archive/p.md", "Archived");
    let out = f.docs_all_args(&["--baseline", &base]);
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("archive/p.md: baseline: archive rename before landing"),
        "{}",
        out.combined
    );
}

#[test]
fn baseline_needs_clarification_restores_only_the_prior_status() {
    let f = DocsFixture::new();
    f.set_status(".docs/slice-plans/p.md", "In Progress");
    f.commit("progress");
    f.set_status(".docs/slice-plans/p.md", "Needs Clarification");
    let base = f.commit("paused");

    f.set_status(".docs/slice-plans/p.md", "In Progress");
    let out = f.docs_all_args(&["--baseline", &base]);
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);

    f.set_status(".docs/slice-plans/p.md", "Plan Review");
    let out = f.docs_all_args(&["--baseline", &base]);
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("p.md: baseline: illegal status transition"),
        "{}",
        out.combined
    );

    // A clarification with no earlier status in history is ambiguous, not assumed.
    f.set_status(".docs/slice-plans/p.md", "Needs Clarification");
    f.git_ok(&["checkout", "-q", "--orphan", "fresh"]);
    f.git_ok(&["rm", "-rqf", "--cached", "."]);
    let base = f.commit("squashed");
    f.set_status(".docs/slice-plans/p.md", "In Progress");
    let out = f.docs_all_args(&["--baseline", &base]);
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("p.md: baseline: ambiguous clarification restoration"),
        "{}",
        out.combined
    );
}

#[test]
fn baseline_fail_returns_need_a_recorded_fail_evaluation() {
    let f = DocsFixture::new();
    f.set_status(".docs/slice-plans/p.md", "Plan Review");
    let base = f.commit("review");
    f.set_status(".docs/slice-plans/p.md", "Draft");
    let out = f.docs_all_args(&["--baseline", &base]);
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("p.md: baseline: FAIL return without a recorded FAIL evaluation"),
        "{}",
        out.combined
    );

    let commit_line = format!("Commit: {base}");
    f.put_eval("p-plan-eval.md", "FAIL", 0, &[&commit_line]);
    let out = f.docs_all_args(&["--baseline", &base]);
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);
}

#[test]
fn baseline_fail_return_evidence_must_match_the_phase_and_be_ordered_after_the_rejected_status() {
    let f = DocsFixture::new();
    let old = f.head_sha();
    f.set_status(".docs/slice-plans/p.md", "Plan Review");
    let base = f.commit("review");
    f.set_status(".docs/slice-plans/p.md", "Draft");

    // A code evaluation FAIL cannot justify a plan-review return.
    let base_commit = format!("Commit: {base}");
    f.put_eval("p-eval.md", "FAIL", 0, &[&base_commit]);
    let out = f.docs_all_args(&["--baseline", &base]);
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("p.md: baseline: FAIL return without a recorded FAIL evaluation"),
        "{}",
        out.combined
    );
    f.inner.remove(".docs/evaluations/p-eval.md");

    // A plan FAIL that reviewed a commit before the plan entered Plan Review is stale.
    let old_commit = format!("Commit: {old}");
    f.put_eval("p-plan-eval.md", "FAIL", 0, &[&old_commit]);
    let out = f.docs_all_args(&["--baseline", &base]);
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("p.md: baseline: FAIL return without a recorded FAIL evaluation"),
        "{}",
        out.combined
    );

    // Without a recorded reviewed commit the ordering is ambiguous, not assumed.
    f.put_eval("p-plan-eval.md", "FAIL", 0, &[]);
    let out = f.docs_all_args(&["--baseline", &base]);
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("p.md: baseline: FAIL return evidence cannot be ordered"),
        "{}",
        out.combined
    );

    f.put_eval("p-plan-eval.md", "FAIL", 0, &[&base_commit]);
    let out = f.docs_all_args(&["--baseline", &base]);
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);
}

#[test]
fn baseline_fail_return_evidence_is_bounded_to_the_rejected_status_interval() {
    let f = DocsFixture::new();
    f.set_status(".docs/slice-plans/p.md", "Plan Review");
    let base = f.commit("review");
    f.set_status(".docs/slice-plans/p.md", "Draft");
    f.commit("return");
    f.inner.put("note.txt", "later\n");
    let later = f.commit("later work");

    // A FAIL that reviewed a commit after the return belongs to a later cycle and cannot justify it.
    let later_commit = format!("Commit: {later}");
    f.put_eval("p-plan-eval.md", "FAIL", 0, &[&later_commit]);
    let out = f.docs_all_args(&["--baseline", &base]);
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("p.md: baseline: FAIL return without a recorded FAIL evaluation"),
        "{}",
        out.combined
    );

    // A FAIL reviewing a commit inside the interval justifies the return.
    let base_commit = format!("Commit: {base}");
    f.put_eval("p-plan-eval.md", "FAIL", 0, &[&base_commit]);
    let out = f.docs_all_args(&["--baseline", &base]);
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);
}

#[test]
fn docs_state_evaluation_bare_authority_names_must_resolve_to_applicable_files() {
    let f = DocsFixture::new();
    f.inner.put(
        ".docs/evaluations/p-plan-eval.md",
        "# E\nVerdict: PASS\nRound: 0\nReviewed against: spec 99\n\n## Summary\nx\n\n## Findings\nNone.\n",
    );
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined.contains(
            "p-plan-eval.md: evaluation authority names a file that does not exist: spec 99"
        ),
        "{}",
        out.combined
    );

    // Without a rubric file the bare word is not authority.
    let refs_dir = f
        .inner
        .path()
        .join("plugins/loom/skills/loom-playbook/references");
    for entry in fs::read_dir(&refs_dir).unwrap() {
        let path = entry.unwrap().path();
        if path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| n.contains("rubric"))
        {
            fs::remove_file(&path).unwrap();
        }
    }
    f.inner.put(
        ".docs/evaluations/p-plan-eval.md",
        "# E\nVerdict: PASS\nRound: 0\nReviewed against: the rubric\n\n## Summary\nx\n\n## Findings\nNone.\n",
    );
    let out = f.docs_all();
    assert!(
        out.combined
            .contains("p-plan-eval.md: evaluation authority must reference applicable specs"),
        "{}",
        out.combined
    );

    f.git_ok(&["checkout", "HEAD", "--", "plugins"]);
    // Broad roots such as scripts/ and .docs/status/ are not authority.
    f.inner.put("scripts/x.sh", "echo x\n");
    f.inner.put(".docs/status/s.md", "# S\n");
    f.inner.put(
        ".docs/evaluations/p-plan-eval.md",
        "# E\nVerdict: PASS\nRound: 0\nReviewed against: `scripts/x.sh` and [status](../status/s.md)\n\n## Summary\nx\n\n## Findings\nNone.\n",
    );
    let out = f.docs_all();
    assert!(
        out.combined
            .contains("p-plan-eval.md: evaluation authority must reference applicable specs"),
        "{}",
        out.combined
    );

    f.inner.put(
        ".docs/evaluations/p-plan-eval.md",
        "# E\nVerdict: PASS\nRound: 0\nReviewed against: spec 00 and `scripts/x.sh`\n\n## Summary\nx\n\n## Findings\nNone.\n",
    );
    let out = f.docs_all();
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);
}

#[test]
fn docs_state_generic_evaluation_authority_must_resolve_to_the_artifacts_applicable_file() {
    let f = DocsFixture::new();
    let ev = |name: &str, authority: &str| {
        f.inner.put(
            &format!(".docs/evaluations/{name}"),
            &format!(
                "# E\nVerdict: PASS\nRound: 0\nReviewed against: {authority}\n\n## Summary\nx\n\n## Findings\nNone.\n"
            ),
        );
    };

    // A slice plan for a different artifact does not satisfy a bare 'slice plan'.
    ev("q-plan-eval.md", "slice plan");
    f.inner
        .put(".docs/slice-plans/q-other.md", "# Plan\nStatus: Approved\n");
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("q-plan-eval.md: evaluation authority must reference applicable specs"),
        "{}",
        out.combined
    );
    assert!(
        out.combined
            .contains("generic slice plan reference does not resolve"),
        "{}",
        out.combined
    );
    f.inner.remove(".docs/slice-plans/q-other.md");
    f.inner.remove(".docs/evaluations/q-plan-eval.md");

    // The matching plan satisfies both the bare phrase and a direct link.
    ev("p-plan-eval.md", "slice plan");
    let out = f.docs_all();
    assert!(
        !out.combined
            .contains("p-plan-eval.md: evaluation authority"),
        "{}",
        out.combined
    );
    ev("p-plan-eval.md", "[slice plan](../slice-plans/p.md)");
    let out = f.docs_all();
    assert!(
        !out.combined
            .contains("p-plan-eval.md: evaluation authority"),
        "{}",
        out.combined
    );

    // Bare research notes need a note for this artifact; r.md is not p's research.
    ev("p-plan-eval.md", "research notes");
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("p-plan-eval.md: evaluation authority must reference applicable specs"),
        "{}",
        out.combined
    );
    f.inner
        .put(".docs/research/p.md", "# Research P\nStatus: Approved\n");
    let out = f.docs_all();
    assert!(
        !out.combined
            .contains("p-plan-eval.md: evaluation authority"),
        "{}",
        out.combined
    );

    // A plan evaluation needs the plan rubric; a code evaluation needs the code rubric.
    ev("p-plan-eval.md", "the rubric");
    let out = f.docs_all();
    assert!(
        !out.combined
            .contains("p-plan-eval.md: evaluation authority"),
        "{}",
        out.combined
    );
    f.inner
        .remove("plugins/loom/skills/loom-playbook/references/plan-eval-rubric.md");
    let out = f.docs_all();
    assert!(
        out.combined
            .contains("p-plan-eval.md: evaluation authority must reference applicable specs"),
        "{}",
        out.combined
    );
    assert!(
        out.combined
            .contains("generic rubric reference does not resolve"),
        "{}",
        out.combined
    );
    ev("p-eval.md", "the rubric");
    let out = f.docs_all();
    assert!(
        !out.combined.contains("p-eval.md: evaluation authority"),
        "{}",
        out.combined
    );
}

#[test]
fn docs_state_adr_problem_grounding_rejects_arbitrary_top_level_docs() {
    let f = DocsFixture::new();
    f.inner.put(".docs/other.md", "# Other\nStatus: Approved\n");
    f.inner.put(
        ".docs/ADR/0001-a.md",
        "# ADR\nStatus: Accepted\n\n## Context\nSee [other](../other.md) and [spec](../spec/00-a.md).\n\n## Decision\nd\n\n## Consequences\nc\n",
    );
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined.contains(
            "ADR/0001-a.md: body must link existing approved research or a problem statement"
        ),
        "{}",
        out.combined
    );
}

#[test]
fn docs_state_owner_reset_is_validated_on_the_first_event_and_requires_the_owner_decision_text() {
    let f = DocsFixture::new();
    let first = f.head_sha();
    let first_commit = format!("Commit: {first}");
    f.put_eval(
        "p-plan-eval.md",
        "FAIL",
        3,
        &[&first_commit, "Owner-Reset: yes"],
    );
    let second = f.commit("plan fail");
    let second_commit = format!("Commit: {second}");
    f.put_eval("p-eval.md", "PASS", 0, &[&second_commit]);
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("p-plan-eval.md: Owner-Reset must record an owner decision naming 'p'"),
        "{}",
        out.combined
    );

    // Mentioning the identity, 'direction' and a reset is not an owner decision.
    f.put_eval(
        "p-plan-eval.md",
        "FAIL",
        0,
        &[&first_commit, "Owner-Reset: p direction reset 0"],
    );
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("p-plan-eval.md: Owner-Reset must record an owner decision"),
        "{}",
        out.combined
    );

    f.put_eval(
        "p-plan-eval.md",
        "FAIL",
        0,
        &[
            &first_commit,
            "Owner-Reset: owner decision for p: materially new direction, reset to 0",
        ],
    );
    let out = f.docs_all();
    assert!(
        !out.combined.contains("must record an owner decision"),
        "{}",
        out.combined
    );
}

#[test]
fn docs_state_adr_problem_statement_must_be_approved_research_or_the_designated_problem_document() {
    let f = DocsFixture::new();
    fs::create_dir_all(f.inner.path().join(".docs/status")).unwrap();
    f.inner
        .put(".docs/status/notes.md", "# Notes\nStatus: Approved\n");
    f.inner.put(
        ".docs/ADR/0001-a.md",
        "# ADR\nStatus: Accepted\n\n## Context\n[notes](../status/notes.md) and [spec](../spec/00-a.md).\n\n## Decision\nd\n\n## Consequences\nc\n",
    );
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined.contains(
            "ADR/0001-a.md: body must link existing approved research or a problem statement"
        ),
        "{}",
        out.combined
    );

    f.inner
        .put(".docs/problem.md", "# Problem\nStatus: Draft\n");
    f.inner.put(
        ".docs/ADR/0001-a.md",
        "# ADR\nStatus: Accepted\n\n## Context\n[problem](../problem.md) and [spec](../spec/00-a.md).\n\n## Decision\nd\n\n## Consequences\nc\n",
    );
    let out = f.docs_all();
    assert!(
        out.combined.contains(
            "ADR/0001-a.md: body must link existing approved research or a problem statement"
        ),
        "{}",
        out.combined
    );

    // An arbitrary approved top-level document is still not a problem statement.
    f.inner
        .put(".docs/problem.md", "# Problem\nStatus: Approved\n");
    let out = f.docs_all();
    assert!(
        out.combined.contains(
            "ADR/0001-a.md: body must link existing approved research or a problem statement"
        ),
        "{}",
        out.combined
    );

    // The designated problem document grounds an ADR.
    f.inner.put(
        ".docs/repository-improvement-plan.md",
        "# Plan\nStatus: Approved\n",
    );
    f.inner.put(
        ".docs/ADR/0001-a.md",
        "# ADR\nStatus: Accepted\n\n## Context\n[plan](../repository-improvement-plan.md) and [spec](../spec/00-a.md).\n\n## Decision\nd\n\n## Consequences\nc\n",
    );
    let out = f.docs_all();
    assert!(
        !out.combined
            .contains("ADR/0001-a.md: body must link existing approved research"),
        "{}",
        out.combined
    );
}

#[test]
fn docs_state_evaluation_artifact_and_authority_must_be_applicable_references() {
    let f = DocsFixture::new();
    // An artifact link to an unrelated existing file does not identify the reviewed artifact.
    f.put_eval(
        "q-eval.md",
        "PASS",
        0,
        &["Artifact: [other](../slice-plans/p.md)"],
    );
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("q-eval.md: evaluation does not identify a resolvable reviewed artifact"),
        "{}",
        out.combined
    );

    // A bare Artifact: value that names nothing real is not identification.
    f.put_eval("q-eval.md", "PASS", 0, &["Artifact: anything"]);
    let out = f.docs_all();
    assert!(
        out.combined
            .contains("q-eval.md: evaluation does not identify a resolvable reviewed artifact"),
        "{}",
        out.combined
    );

    // Authority that links only another evaluation, or names no authority, is not applicable.
    f.put_eval("p-eval.md", "PASS", 0, &[]);
    f.inner.put(
        ".docs/evaluations/p-plan-eval.md",
        "# E\nVerdict: PASS\nRound: 0\nReviewed against: [prior](p-eval.md)\n\n## Summary\nx\n\n## Findings\nNone.\n",
    );
    let out = f.docs_all();
    assert!(
        out.combined
            .contains("p-plan-eval.md: evaluation authority must reference applicable specs"),
        "{}",
        out.combined
    );

    f.inner.put(
        ".docs/evaluations/p-plan-eval.md",
        "# E\nVerdict: PASS\nRound: 0\nReviewed against: ADR 9999\n\n## Summary\nx\n\n## Findings\nNone.\n",
    );
    let out = f.docs_all();
    assert!(
        out.combined.contains(
            "p-plan-eval.md: evaluation authority names an ADR that does not exist: 9999"
        ),
        "{}",
        out.combined
    );
}

#[test]
fn docs_state_adr_authority_needs_approved_research_or_problem_and_accepted_prior_authority() {
    let f = DocsFixture::new();
    f.inner.put(
        ".docs/ADR/0001-a.md",
        "# ADR\nStatus: Accepted\n\n## Context\nOnly [research](../research/r.md).\n\n## Decision\nd\n\n## Consequences\nc\n",
    );
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("ADR/0001-a.md: body must link accepted prior authority"),
        "{}",
        out.combined
    );
    assert!(
        !out.combined
            .contains("approved research or a problem statement"),
        "{}",
        out.combined
    );

    f.set_status(".docs/research/r.md", "Draft");
    f.inner.put(
        ".docs/ADR/0001-a.md",
        "# ADR\nStatus: Accepted\n\n## Context\nOnly [spec](../spec/00-a.md).\n\n## Decision\nd\n\n## Consequences\nc\n",
    );
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined.contains(
            "ADR/0001-a.md: body must link existing approved research or a problem statement"
        ),
        "{}",
        out.combined
    );
}

#[test]
fn docs_state_plan_targets_must_be_approved_specs_and_accepted_adrs() {
    let f = DocsFixture::new();
    f.set_status(".docs/spec/00-a.md", "Draft");
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined.contains(
            "slice-plans/p.md: plan target .docs/spec/00-a.md must be Approved, found 'Draft'"
        ),
        "{}",
        out.combined
    );

    f.set_status(".docs/spec/00-a.md", "Approved");
    f.set_status(".docs/ADR/0001-a.md", "Draft");
    f.inner.replace_regex_in_file(
        ".docs/slice-plans/p.md",
        r"(?m)^Target specs: .*$",
        "Target specs: 00-a.md ADR 0001",
    );
    let out = f.docs_all();
    assert!(
        out.combined.contains(
            "slice-plans/p.md: plan target .docs/ADR/0001-a.md must be Accepted, found 'Draft'"
        ),
        "{}",
        out.combined
    );
}

#[test]
fn docs_state_evaluation_artifact_and_authority_identification_must_resolve() {
    let f = DocsFixture::new();
    f.put_eval("unknown-thing-eval.md", "PASS", 0, &[]);
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined.contains(
            "unknown-thing-eval.md: evaluation does not identify a resolvable reviewed artifact: unknown-thing"
        ),
        "{}",
        out.combined
    );

    f.put_eval(
        "unknown-thing-eval.md",
        "PASS",
        0,
        &["Artifact: [thing](../slice-plans/p.md)"],
    );
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);

    f.put_eval(
        "unknown-thing-eval.md",
        "PASS",
        0,
        &["Artifact: [thing](../research/r.md)"],
    );
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    f.inner.remove(".docs/evaluations/unknown-thing-eval.md");

    f.put_eval(
        "r-eval.md",
        "PASS",
        0,
        &["Artifact: [thing](../research/r.md)"],
    );
    let out = f.docs_all();
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);
    f.inner.remove(".docs/evaluations/r-eval.md");

    f.put_eval(
        "unknown-thing-eval.md",
        "PASS",
        0,
        &["Artifact: [thing](../slice-plans/nope.md)"],
    );
    let out = f.docs_all();
    assert!(
        out.combined.contains(
            "unknown-thing-eval.md: evaluation does not identify a resolvable reviewed artifact"
        ),
        "{}",
        out.combined
    );

    f.inner.put(
        ".docs/evaluations/p-plan-eval.md",
        "# E\nVerdict: PASS\nRound: 0\n\n## Summary\n**Reviewed against:** [spec](../spec/missing.md)\n\n## Findings\nNone.\n",
    );
    let out = f.docs_all();
    assert!(
        out.combined
            .contains("p-plan-eval.md: evaluation authority links must resolve to local files"),
        "{}",
        out.combined
    );
}

#[test]
fn docs_state_an_archived_historical_plan_does_not_block_the_one_active_plan() {
    let f = DocsFixture::new();
    fs::create_dir_all(f.inner.path().join(".docs/slice-plans/archive")).unwrap();
    f.inner
        .copy_rel(".docs/slice-plans/p.md", ".docs/slice-plans/archive/p.md");
    f.set_status(".docs/slice-plans/archive/p.md", "Landed");
    let out = f.docs_all();
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);
}

#[test]
fn docs_state_unused_historical_allowlist_records_fail_under_all_even_when_the_source_is_gone() {
    let f = DocsFixture::new();
    f.inner.append(
        RELATIVE_LINK_ALLOWLIST,
        ".docs/evaluations/deleted-eval.md\tgone.md\tdeleted historical source\n",
    );
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("stale allowlist record: .docs/evaluations/deleted-eval.md\tgone.md"),
        "{}",
        out.combined
    );

    let out = f.inner.links();
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);
}

#[test]
fn docs_state_living_docs_fixture_passes_and_metadata_links_ignore_living_rules() {
    let f = DocsFixture::new();
    let out = f.docs_all();
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);

    f.inner.append("README.md", "\nCurrent milestone: M9\n");
    let out = f.inner.metadata();
    assert!(!out.combined.contains("milestone"), "{}", out.combined);
    let out = f.inner.links();
    assert!(!out.combined.contains("milestone"), "{}", out.combined);
}

#[test]
fn docs_state_handoff_passes_at_150_lines_and_fails_at_151_with_or_without_final_newline() {
    let f = DocsFixture::new();
    let current = f.inner.read(".docs/status/handoff.md");
    let line_count = current.lines().count();
    let mut filler = String::new();
    for _ in 0..(150 - line_count) {
        filler.push_str("filler\n");
    }
    f.inner.append(".docs/status/handoff.md", &filler);
    let out = f.docs_all();
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);

    f.inner.append(".docs/status/handoff.md", "one more");
    f.living_fail("status/handoff.md: handoff has 151 lines; maximum is 150");

    f.inner.append(".docs/status/handoff.md", "\n");
    f.living_fail("handoff has 151 lines");
}

#[test]
fn docs_state_missing_living_documents_fail_naming_the_path() {
    for doc in [
        "README.md",
        ".docs/status/handoff.md",
        ".docs/status/progress.md",
        ".docs/status/roadmap.md",
    ] {
        let f = DocsFixture::new();
        f.inner.remove(doc);
        f.living_fail(&format!("{doc}: required living document is missing"));
    }
}

#[test]
fn docs_state_milestone_markers_must_be_single_well_formed_and_matching_in_all_four_documents() {
    for doc in [
        "README.md",
        ".docs/status/handoff.md",
        ".docs/status/progress.md",
        ".docs/status/roadmap.md",
    ] {
        let f = DocsFixture::new();
        f.inner
            .replace_regex_in_file(doc, r"(?m)^Current milestone: M6$", "Current milestone: M7");
        f.living_fail(&format!("{doc}: milestone marker 'M7' does not match"));

        let f = DocsFixture::new();
        f.inner
            .delete_lines_matching(doc, r"^Current milestone: M6$");
        f.living_fail(&format!(
            "{doc}: expected exactly one 'Current milestone: M<N>' line, found 0"
        ));

        let f = DocsFixture::new();
        f.inner.append(doc, "Current milestone: M6\n");
        f.living_fail(&format!(
            "{doc}: expected exactly one 'Current milestone: M<N>' line, found 2"
        ));

        let f = DocsFixture::new();
        f.inner.replace_regex_in_file(
            doc,
            r"(?m)^Current milestone: M6$",
            "Current milestone: six",
        );
        f.living_fail(&format!(
            "{doc}: expected exactly one 'Current milestone: M<N>' line, found malformed"
        ));
    }
}

#[test]
fn docs_state_handoff_progress_and_roadmap_required_headings_are_enforced() {
    let f = DocsFixture::new();
    f.inner.replace_regex_in_file(
        ".docs/status/handoff.md",
        r"(?m)^## Start here each session",
        "## Other",
    );
    f.inner.replace_regex_in_file(
        ".docs/status/handoff.md",
        r"(?m)^## Where things stand",
        "## Elsewhere",
    );
    f.inner.replace_regex_in_file(
        ".docs/status/progress.md",
        r"(?m)^## Action history",
        "## History",
    );
    f.inner.replace_regex_in_file(
        ".docs/status/roadmap.md",
        r"(?m)^## Repository improvement program \(2026\)",
        "## Program",
    );
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("handoff.md: missing required heading 'Start here each session'"),
        "{}",
        out.combined
    );
    assert!(
        out.combined
            .contains("handoff.md: missing required heading 'Where things stand'"),
        "{}",
        out.combined
    );
    assert!(
        out.combined
            .contains("progress.md: missing required heading 'Action history'"),
        "{}",
        out.combined
    );
    assert!(
        out.combined.contains(
            "roadmap.md: missing required heading 'Repository improvement program (2026)'"
        ),
        "{}",
        out.combined
    );
}

#[test]
fn docs_state_duplicate_required_living_headings_fail_naming_the_path() {
    let f = DocsFixture::new();
    f.inner
        .append(".docs/status/handoff.md", "\n## Start here each session\n");
    f.inner
        .append(".docs/status/handoff.md", "\n## Where things stand\n");
    f.inner
        .append(".docs/status/progress.md", "\n## Action history\n");
    f.inner.append(
        ".docs/status/roadmap.md",
        "\n## Repository improvement program (2026)\n",
    );
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("handoff.md: duplicate required heading 'Start here each session'"),
        "{}",
        out.combined
    );
    assert!(
        out.combined
            .contains("handoff.md: duplicate required heading 'Where things stand'"),
        "{}",
        out.combined
    );
    assert!(
        out.combined
            .contains("progress.md: duplicate required heading 'Action history'"),
        "{}",
        out.combined
    );
    assert!(
        out.combined.contains(
            "roadmap.md: duplicate required heading 'Repository improvement program (2026)'"
        ),
        "{}",
        out.combined
    );
}

#[test]
fn docs_state_action_history_needs_standard_dated_entries() {
    let f = DocsFixture::new();
    f.inner
        .delete_lines_matching(".docs/status/progress.md", r"^- 2026-10-31");
    f.living_fail("progress.md: Action history needs at least one");

    let f = DocsFixture::new();
    f.inner.append(
        ".docs/status/progress.md",
        "- 2026-10-31 - hyphen not em dash\n",
    );
    f.living_fail("progress.md: malformed Action history entry '- 2026-10-31 - hyphen");

    let f = DocsFixture::new();
    f.inner
        .append(".docs/status/progress.md", "- yesterday — undated\n");
    f.living_fail("malformed Action history entry '- yesterday");
}

#[test]
fn docs_state_roadmap_needs_exactly_one_in_progress_unchecked_milestone_matching_the_marker() {
    let f = DocsFixture::new();
    f.inner.replace_in_file(
        ".docs/status/roadmap.md",
        "- [ ] **M6 — Current** (in progress)",
        "- [ ] **M6 — Current**",
    );
    f.living_fail("roadmap.md: expected exactly one unchecked '(in progress)' milestone, found 0");

    let f = DocsFixture::new();
    f.inner.replace_in_file(
        ".docs/status/roadmap.md",
        "- [ ] **M7 — Later**",
        "- [ ] **M7 — Later** (in progress)",
    );
    f.living_fail("roadmap.md: expected exactly one unchecked '(in progress)' milestone, found 2");

    let f = DocsFixture::new();
    f.inner.replace_in_file(
        ".docs/status/roadmap.md",
        "- [ ] **M6 — Current** (in progress)",
        "- [ ] **M6 — Current**",
    );
    f.inner.replace_in_file(
        ".docs/status/roadmap.md",
        "- [ ] **M7 — Later**",
        "- [ ] **M7 — Later** (in progress)",
    );
    f.living_fail("roadmap.md: in-progress milestone 'M7' does not match marker 'M6'");

    let f = DocsFixture::new();
    f.inner.replace_in_file(
        ".docs/status/roadmap.md",
        "- [ ] **M6 — Current** (in progress)",
        "- [x] **M6 — Current** (in progress)",
    );
    f.living_fail("roadmap.md: expected exactly one unchecked '(in progress)' milestone, found 0");
}

// ---- Herdr retirement, hook-wire-v1, packaged skills, hooks.json ----

#[test]
fn herdr_retirement_retired_plugin_root_marketplace_binding_fixtures_and_suite_are_absent() {
    let repo = common::repo_root();
    for retired in [
        ".herdr-plugin",
        "plugins/loom/.herdr-plugin",
        "plugins/loom/adapters/roots/herdr-plugin-root-v1.json",
        "plugins/loom/hooks/fixtures/hook-wire-v1/herdr",
        "scripts/tests/herdr-verification.bats",
    ] {
        let p = repo.join(retired);
        assert!(
            fs::symlink_metadata(&p).is_err() && !p.exists(),
            "retired path should be absent: {}",
            p.display()
        );
    }
}

#[test]
fn herdr_retirement_no_loom_source_names_herdr_plugin_root_or_a_herdr_plugin_manifest() {
    let repo = common::repo_root();
    let mut files = Vec::new();
    for rel in [
        "plugins",
        ".claude-plugin",
        ".agents",
        "scripts/validate-repository",
        "src/validate",
    ] {
        collect_files_under(&repo.join(rel), true, &mut files);
    }

    let re = Regex::new(r"HERDR_PLUGIN_ROOT|herdr-plugin").unwrap();
    let mut hits = Vec::new();
    for file in files {
        let bytes =
            fs::read(&file).unwrap_or_else(|e| panic!("failed to read {}: {e}", file.display()));
        let text = String::from_utf8_lossy(&bytes);
        if re.is_match(&text) {
            hits.push(file.display().to_string());
        }
    }
    assert!(
        hits.is_empty(),
        "unexpected Herdr references in loom sources: {hits:?}"
    );
}

#[test]
fn hook_wire_v1_is_2_clients_x_2_events_x_3_outcomes_12_cases_48_files() {
    let fixtures = common::repo_root().join("plugins/loom/hooks/fixtures/hook-wire-v1");
    let mut depth1_dirs = 0usize;
    let mut depth2_dirs = 0usize;
    let mut exit_files = 0usize;
    let mut total_files = 0usize;

    for e1 in fs::read_dir(&fixtures).unwrap() {
        let p1 = e1.unwrap().path();
        if p1.is_dir() {
            depth1_dirs += 1;
            for e2 in fs::read_dir(&p1).unwrap() {
                let p2 = e2.unwrap().path();
                if p2.is_dir() {
                    depth2_dirs += 1;
                    for e3 in fs::read_dir(&p2).unwrap() {
                        let p3 = e3.unwrap().path();
                        if p3.is_file() {
                            total_files += 1;
                            if p3.extension().and_then(|s| s.to_str()) == Some("exit") {
                                exit_files += 1;
                            }
                        }
                    }
                } else if p2.is_file() {
                    total_files += 1;
                }
            }
        } else if p1.is_file() {
            total_files += 1;
        }
    }

    assert_eq!(depth1_dirs, 2, "expected 2 client dirs");
    assert_eq!(depth2_dirs, 4, "expected 4 client/event dirs");
    assert_eq!(exit_files, 12, "expected 12 .exit files");
    assert_eq!(total_files, 48, "expected 48 total fixture files");

    for client in ["claude", "codex"] {
        for event in ["pre-tool-use", "pre-compact"] {
            for outcome in ["allow", "block", "malformed"] {
                let exit_path = fixtures
                    .join(client)
                    .join(event)
                    .join(format!("{outcome}.exit"));
                let meta = fs::metadata(&exit_path)
                    .unwrap_or_else(|e| panic!("missing {}: {e}", exit_path.display()));
                assert!(
                    meta.is_file() && meta.len() > 0,
                    "empty: {}",
                    exit_path.display()
                );
            }
        }
    }
}

#[test]
fn packaged_skills_loom_run_and_the_five_role_skills_are_present_as_non_empty_skill_md() {
    let repo = common::repo_root();
    for skill in [
        "loom-run",
        "loom-researcher",
        "loom-planner",
        "loom-plan-evaluator",
        "loom-developer",
        "loom-code-evaluator",
    ] {
        let path = repo.join(format!("plugins/loom/skills/{skill}/SKILL.md"));
        let meta =
            fs::metadata(&path).unwrap_or_else(|e| panic!("missing {}: {e}", path.display()));
        assert!(
            meta.is_file() && meta.len() > 0,
            "empty: {}",
            path.display()
        );
    }
}

#[test]
fn hooks_json_wires_the_identity_role_governance_and_precompact_commands_in_order() {
    let hooks_path = common::repo_root().join("plugins/loom/hooks/hooks.json");
    let raw = fs::read_to_string(&hooks_path).unwrap();
    let hooks: Value = serde_json::from_str(&raw).unwrap();

    let pre_tool_use = hooks["hooks"]["PreToolUse"].as_array().unwrap();
    let pre_tool_hooks: Vec<&Value> = pre_tool_use
        .iter()
        .flat_map(|entry| entry["hooks"].as_array().into_iter().flatten())
        .collect();
    assert_eq!(pre_tool_hooks.len(), 2);

    let pre_compact = hooks["hooks"]["PreCompact"].as_array().unwrap();
    let pre_compact_hooks: Vec<&Value> = pre_compact
        .iter()
        .flat_map(|entry| entry["hooks"].as_array().into_iter().flatten())
        .collect();
    assert_eq!(pre_compact_hooks.len(), 1);

    let cmd0 = hooks["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    let cmd1 = hooks["hooks"]["PreToolUse"][0]["hooks"][1]["command"]
        .as_str()
        .unwrap();
    let cmd_compact = hooks["hooks"]["PreCompact"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();

    assert!(cmd0.contains("git-identity-guard.sh"), "got {cmd0}");
    assert!(cmd1.contains("role-governance-guard.sh"), "got {cmd1}");
    assert!(
        cmd_compact.contains("precompact-write-ahead-backstop.sh"),
        "got {cmd_compact}"
    );
    assert!(
        !raw.to_ascii_lowercase().contains("herdr"),
        "hooks.json must not mention herdr"
    );
}

// ---- release evidence & correction chains ----

#[test]
fn release_evidence_valid_record_passes_metadata_mode() {
    let f = MetadataFixture::new();
    f.install_release_evidence();
    let schema = common::repo_root().join(RELEASE_EVIDENCE_SCHEMA_REL);
    let doc: Value = serde_json::from_str(&f.read(V020_RELEASE_EVIDENCE_REL)).unwrap();
    common::validate_json_schema(&schema, &doc).expect("v0.2.0 release evidence matches schema");
    let out = f.metadata();
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);
}

#[test]
fn release_evidence_missing_role_key_fails() {
    assert_release_evidence_rejected(
        |v| {
            v["pairs"][0]["e4"]["a_roles"]
                .as_object_mut()
                .unwrap()
                .remove("planner");
        },
        "schema /pairs/0/e4/a_roles",
    );
}

#[test]
fn release_evidence_failed_role_result_fails() {
    assert_release_evidence_rejected(
        |v| {
            v["pairs"][1]["e4"]["a_roles"]["developer"]["result"] = json!("fail");
        },
        "schema /pairs/1/e4/a_roles/developer/result",
    );
}

#[test]
fn release_evidence_failed_gate_result_fails() {
    assert_release_evidence_rejected(
        |v| {
            v["pairs"][0]["e4"]["c_gate"]["result"] = json!("fail");
        },
        "schema /pairs/0/e4/c_gate/result",
    );
}

#[test]
fn release_evidence_codex_floor_0_144_5_fails() {
    assert_release_evidence_rejected(
        |v| {
            v["pairs"][1]["floor"] = json!("0.144.5");
        },
        "schema /pairs/1/floor",
    );
}

#[test]
fn release_evidence_third_pair_fails() {
    assert_release_evidence_rejected(
        |v| {
            let p0 = v["pairs"][0].clone();
            v["pairs"].as_array_mut().unwrap().push(p0);
        },
        "schema /pairs",
    );
}

#[test]
fn release_evidence_duplicate_claude_pair_in_place_of_codex_fails() {
    assert_release_evidence_rejected(
        |v| {
            let p0 = v["pairs"][0].clone();
            v["pairs"][1] = p0;
        },
        "schema /pairs",
    );
}

#[test]
fn release_evidence_codex_harness_with_claude_client_fails() {
    assert_release_evidence_rejected(
        |v| {
            v["pairs"][1]["client"] = json!("claude");
        },
        "schema /pairs/1",
    );
}

#[test]
fn release_evidence_39_character_candidate_fails() {
    assert_release_evidence_rejected(
        |v| {
            v["candidate"] = json!("a".repeat(39));
        },
        "schema /candidate",
    );
}

#[test]
fn release_evidence_absolute_log_path_fails() {
    assert_release_evidence_rejected(
        |v| {
            v["bashRuns"]["bash5"]["log"] = json!("/tmp/x.log");
        },
        "schema /bashRuns/bash5/log",
    );
}

#[test]
fn release_evidence_log_path_with_dot_dot_fails() {
    assert_release_evidence_rejected(
        |v| {
            v["pairs"][0]["e3"]["log"] = json!("logs/../x.log");
        },
        "schema /pairs/0/e3/log",
    );
}

#[test]
fn release_evidence_release_0_2_1_fails() {
    assert_release_evidence_rejected(
        |v| {
            v["release"] = json!("0.2.1");
        },
        "schema /release",
    );
}

#[test]
fn release_evidence_tag_v0_2_1_fails() {
    assert_release_evidence_rejected(
        |v| {
            v["tag"] = json!("v0.2.1");
        },
        "schema /tag",
    );
}

#[test]
fn release_evidence_top_level_matrix_naming_v0_3_0_fails() {
    assert_release_evidence_rejected(
        |v| {
            v["matrix"] = json!("plugins/loom/adapters/compatibility/v0.3.0.json");
        },
        "schema /matrix",
    );
}

#[test]
fn release_evidence_pair_e1_matrix_naming_v0_3_0_fails() {
    assert_release_evidence_rejected(
        |v| {
            v["pairs"][0]["e1"]["matrix"] =
                json!("plugins/loom/adapters/compatibility/v0.3.0.json");
        },
        "schema /pairs/0/e1/matrix",
    );
}

#[test]
fn release_evidence_owner_ack_candidate_differing_from_candidate_fails() {
    assert_release_evidence_rejected(
        |v| {
            v["ownerAck"]["candidate"] = json!("c".repeat(40));
        },
        "ownerAck.candidate must equal candidate",
    );
}

#[test]
fn release_evidence_prior_candidate_equal_to_candidate_fails() {
    assert_release_evidence_rejected(
        |v| {
            let cand = v["candidate"].clone();
            v["pairs"][0]["e4"]["d_lifecycle"]["priorCandidate"] = cand;
        },
        "priorCandidate must differ from candidate",
    );
}

#[test]
fn release_evidence_missing_bash5_run_fails() {
    assert_release_evidence_rejected(
        |v| {
            v["bashRuns"].as_object_mut().unwrap().remove("bash5");
        },
        "schema /bashRuns",
    );
}

#[test]
fn release_evidence_bash5_version_3_2_57_fails() {
    assert_release_evidence_rejected(
        |v| {
            v["bashRuns"]["bash5"]["bashVersion"] = json!("3.2.57");
        },
        "schema /bashRuns/bash5/bashVersion",
    );
}

#[test]
fn release_evidence_docs_state_accepts_only_release_evidence_v0_2_0_json_nested_path() {
    let f = DocsFixture::new();
    f.inner.install_release_evidence();
    let out = f.docs_all();
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);
    assert!(
        !out.combined.contains("unexpected nested path"),
        "{}",
        out.combined
    );

    f.inner.put(".docs/evaluations/other/x.json", "{}\n");
    f.inner.copy_rel(
        V020_RELEASE_EVIDENCE_REL,
        ".docs/evaluations/release-evidence/v0.2.1.json",
    );
    let out = f.docs_all();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined.contains(".docs/evaluations/other/x.json")
            && out.combined.contains("unexpected nested path"),
        "{}",
        out.combined
    );
    assert!(
        out.combined
            .contains(".docs/evaluations/release-evidence/v0.2.1.json")
            && out.combined.contains("unexpected nested path"),
        "{}",
        out.combined
    );
}

#[test]
fn release_evidence_pair_floor_drifting_from_the_matrix_fails() {
    let f = MetadataFixture::new();
    f.install_release_evidence();
    f.mutate_json("plugins/loom/adapters/compatibility/v0.2.0.json", |v| {
        v["clientFloors"]["claude"] = json!("2.1.217");
    });
    let out = f.metadata();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined.contains("release-evidence/v0.2.0.json")
            && out.combined.contains("floor '2.1.216' differs"),
        "{}",
        out.combined
    );
}

#[test]
fn release_evidence_pair_client_absent_from_the_matrix_fails() {
    let f = MetadataFixture::new();
    f.install_release_evidence();
    f.mutate_json("plugins/loom/adapters/compatibility/v0.2.0.json", |v| {
        v["clientFloors"].as_object_mut().unwrap().remove("claude");
    });
    let out = f.metadata();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined.contains("release-evidence/v0.2.0.json")
            && out.combined.contains("client 'claude' is not a client in"),
        "{}",
        out.combined
    );
}

#[test]
fn release_evidence_e2_binding_drifting_from_the_matrix_fails() {
    let f = MetadataFixture::new();
    f.install_release_evidence();
    f.mutate_json("plugins/loom/adapters/compatibility/v0.2.0.json", |v| {
        for item in v["rootBindings"].as_array_mut().unwrap() {
            if item["id"]
                .as_str()
                .is_some_and(|s| s.starts_with("claude-"))
            {
                item["id"] = json!("claude-other/v1");
            }
        }
    });
    let out = f.metadata();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined.contains("release-evidence/v0.2.0.json")
            && out
                .combined
                .contains("e2.binding 'claude-plugin-root/v1' differs"),
        "{}",
        out.combined
    );
}

#[test]
fn release_evidence_e1_entry_differing_from_client_fails() {
    assert_release_evidence_rejected(
        |v| {
            v["pairs"][0]["e1"]["entry"] = json!("codex");
        },
        "schema /pairs/0/e1/entry",
    );
}

#[test]
fn release_evidence_valid_correction_chain_passes() {
    let f = DocsFixture::new();
    f.inner.install_release_evidence();
    f.inner.install_correction(1, "v0.2.0.json");
    f.inner.install_correction(2, "v0.2.0.corr1.json");
    let out = f.docs_all();
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);
}

#[test]
fn release_evidence_correction_with_wrong_supersedes_sha256_fails() {
    let f = MetadataFixture::new();
    f.install_release_evidence();
    f.install_correction(1, "v0.2.0.json");
    f.mutate_json(
        ".docs/evaluations/release-evidence/v0.2.0.corr1.json",
        |v| {
            v["supersedes"]["sha256"] = json!("0".repeat(64));
        },
    );
    let out = f.metadata();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined.contains("v0.2.0.corr1.json")
            && out.combined.contains("supersedes.sha256 does not match"),
        "{}",
        out.combined
    );
}

#[test]
fn release_evidence_correction_naming_a_non_immediate_predecessor_fails() {
    let f = MetadataFixture::new();
    f.install_release_evidence();
    f.install_correction(1, "v0.2.0.json");
    f.install_correction(2, "v0.2.0.corr1.json");
    f.mutate_json(
        ".docs/evaluations/release-evidence/v0.2.0.corr2.json",
        |v| {
            v["supersedes"]["path"] = json!(V020_RELEASE_EVIDENCE_REL);
        },
    );
    let out = f.metadata();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined.contains("v0.2.0.corr2.json")
            && out.combined.contains("immediate predecessor"),
        "{}",
        out.combined
    );
}

#[test]
fn release_evidence_correction_changing_the_candidate_fails() {
    let f = MetadataFixture::new();
    f.install_release_evidence();
    f.install_correction(1, "v0.2.0.json");
    f.mutate_json(
        ".docs/evaluations/release-evidence/v0.2.0.corr1.json",
        |v| {
            let new_cand = "d".repeat(40);
            v["candidate"] = json!(new_cand);
            v["ownerAck"]["candidate"] = json!(new_cand);
        },
    );
    let out = f.metadata();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined.contains("v0.2.0.corr1.json")
            && out.combined.contains("never changes the candidate"),
        "{}",
        out.combined
    );
}

#[test]
fn release_evidence_gap_in_correction_numbers_fails() {
    let f = MetadataFixture::new();
    f.install_release_evidence();
    f.install_correction(1, "v0.2.0.json");
    f.install_correction(3, "v0.2.0.corr1.json");
    let out = f.metadata();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined.contains("v0.2.0.corr3.json") && out.combined.contains("without gaps"),
        "{}",
        out.combined
    );
}

#[test]
fn release_evidence_correction_without_supersedes_fails() {
    let f = MetadataFixture::new();
    f.install_release_evidence();
    f.install_correction(1, "v0.2.0.json");
    f.mutate_json(
        ".docs/evaluations/release-evidence/v0.2.0.corr1.json",
        |v| {
            v.as_object_mut().unwrap().remove("supersedes");
        },
    );
    let out = f.metadata();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined.contains("v0.2.0.corr1.json")
            && out.combined.contains("must carry supersedes"),
        "{}",
        out.combined
    );
}

// ---- host bindings, antigravity root, and 5-harness v0.3/v0.4 release evidence ----

#[test]
fn host_binding_valid_tree_passes_and_v0_2_0_fixtures_roots_are_byte_unchanged_against_head() {
    let f = MetadataFixture::new();
    let out = f.metadata();
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);

    let repo = common::repo_root();
    for path in [
        "plugins/loom/adapters/fixtures/v0.2.0/metadata/claude-manifest.json",
        "plugins/loom/adapters/fixtures/v0.2.0/metadata/claude-marketplace.json",
        "plugins/loom/adapters/fixtures/v0.2.0/metadata/codex-manifest.json",
        "plugins/loom/adapters/fixtures/v0.2.0/metadata/codex-marketplace.json",
        "plugins/loom/adapters/fixtures/v0.2.0/metadata/compatibility.json",
        "plugins/loom/adapters/fixtures/v0.2.0/metadata/claude-root.json",
        "plugins/loom/adapters/fixtures/v0.2.0/metadata/codex-root.json",
        "plugins/loom/adapters/compatibility/v0.2.0.json",
        "plugins/loom/adapters/roots/claude-plugin-root-v1.json",
        "plugins/loom/adapters/roots/codex-skill-source-v1.json",
    ] {
        let head_out = common::git(&repo, &["show", &format!("HEAD:{path}")]);
        assert_eq!(
            head_out.status, 0,
            "git show HEAD:{path} failed:\n{}",
            head_out.combined
        );
        let curr_bytes = fs::read_to_string(repo.join(path)).unwrap();
        assert_eq!(
            head_out.stdout, curr_bytes,
            "v0.2.0 artifact {path} drifted from HEAD"
        );
    }
}

#[test]
fn host_binding_missing_or_wrong_host_floors_in_v0_4_1_json_is_reported() {
    let f = MetadataFixture::new();
    f.mutate_json("plugins/loom/adapters/compatibility/v0.4.1.json", |v| {
        v.as_object_mut().unwrap().remove("hostFloors");
    });
    let out = f.metadata();
    assert_eq!(out.status, 1, "{}", out.combined);
    assert!(
        out.combined.contains("missing hostFloors.hc entry"),
        "{}",
        out.combined
    );

    let f = MetadataFixture::new();
    f.mutate_json("plugins/loom/adapters/compatibility/v0.4.1.json", |v| {
        v["hostFloors"].as_object_mut().unwrap().remove("orca");
    });
    let out = f.metadata();
    assert_eq!(out.status, 1, "{}", out.combined);
    assert!(
        out.combined.contains("missing hostFloors.orca entry"),
        "{}",
        out.combined
    );

    let f = MetadataFixture::new();
    f.mutate_json("plugins/loom/adapters/compatibility/v0.4.1.json", |v| {
        v["hostFloors"]["hc"]["floor"] = json!("0.1.15");
    });
    let out = f.metadata();
    assert_eq!(out.status, 1, "{}", out.combined);
    assert!(
        out.combined.contains("hostFloors.hc.floor"),
        "{}",
        out.combined
    );

    let f = MetadataFixture::new();
    f.mutate_json("plugins/loom/adapters/compatibility/v0.4.1.json", |v| {
        v["hostFloors"]["hc"]["helper"] = json!("wrong-helper");
    });
    let out = f.metadata();
    assert_eq!(out.status, 1, "{}", out.combined);
    assert!(
        out.combined.contains("hostFloors.hc.helper"),
        "{}",
        out.combined
    );

    let f = MetadataFixture::new();
    f.mutate_json("plugins/loom/adapters/compatibility/v0.4.1.json", |v| {
        v["hostFloors"]["orca"]["floor"] = json!("1.4.249");
    });
    let out = f.metadata();
    assert_eq!(out.status, 1, "{}", out.combined);
    assert!(
        out.combined.contains("hostFloors.orca.floor"),
        "{}",
        out.combined
    );

    let f = MetadataFixture::new();
    f.mutate_json("plugins/loom/adapters/compatibility/v0.4.1.json", |v| {
        v["hostFloors"]["orca"]["helper"] = json!("wrong-helper");
    });
    let out = f.metadata();
    assert_eq!(out.status, 1, "{}", out.combined);
    assert!(
        out.combined.contains("hostFloors.orca.helper"),
        "{}",
        out.combined
    );
}

#[test]
fn host_binding_unexpected_files_in_hosts_directory_or_wrong_floor_are_reported() {
    let f = MetadataFixture::new();
    f.copy_rel(
        "plugins/loom/adapters/hosts/hc-host-v1.json",
        "plugins/loom/adapters/hosts/extra.json",
    );
    let out = f.metadata();
    assert_eq!(out.status, 1, "{}", out.combined);
    assert!(
        out.combined.contains("hosts/ directory must hold exactly"),
        "{}",
        out.combined
    );

    let f = MetadataFixture::new();
    f.mutate_json("plugins/loom/adapters/hosts/hc-host-v1.json", |v| {
        v["floor"] = json!("0.1.15");
    });
    let out = f.metadata();
    assert_eq!(out.status, 1, "{}", out.combined);

    let f = MetadataFixture::new();
    f.mutate_json("plugins/loom/adapters/hosts/orca-host-v1.json", |v| {
        v["floor"] = json!("1.4.249");
    });
    let out = f.metadata();
    assert_eq!(out.status, 1, "{}", out.combined);
}

#[test]
fn host_binding_fixture_drifting_from_live_binding_or_missing_fixture_is_reported() {
    let f = MetadataFixture::new();
    f.mutate_json(
        "plugins/loom/adapters/fixtures/v0.4.1/metadata/host-hc.json",
        |v| {
            v["floor"] = json!("0.1.17");
        },
    );
    let out = f.metadata();
    assert_eq!(out.status, 1, "{}", out.combined);
    assert!(
        out.combined.contains("release fixture differs from"),
        "{}",
        out.combined
    );

    let f = MetadataFixture::new();
    f.remove("plugins/loom/adapters/fixtures/v0.4.1/metadata/host-hc.json");
    let out = f.metadata();
    assert_eq!(out.status, 1, "{}", out.combined);
    assert!(
        out.combined
            .contains("missing v0.4.1 host-hc metadata fixture"),
        "{}",
        out.combined
    );

    let f = MetadataFixture::new();
    f.mutate_json(
        "plugins/loom/adapters/fixtures/v0.4.1/metadata/host-orca.json",
        |v| {
            v["floor"] = json!("1.4.251");
        },
    );
    let out = f.metadata();
    assert_eq!(out.status, 1, "{}", out.combined);
    assert!(
        out.combined.contains("release fixture differs from"),
        "{}",
        out.combined
    );

    let f = MetadataFixture::new();
    f.remove("plugins/loom/adapters/fixtures/v0.4.1/metadata/host-orca.json");
    let out = f.metadata();
    assert_eq!(out.status, 1, "{}", out.combined);
    assert!(
        out.combined
            .contains("missing v0.4.1 host-orca metadata fixture"),
        "{}",
        out.combined
    );
}

#[test]
fn host_binding_missing_or_non_executable_loom_host_helpers_are_reported() {
    for helper in ["loom-host-hc", "loom-host-orca"] {
        let rel = format!("plugins/loom/bin/{helper}");

        let f = MetadataFixture::new();
        f.remove(&rel);
        let out = f.metadata();
        assert_eq!(out.status, 1, "{}", out.combined);
        assert!(
            out.combined
                .contains("missing regular executable helper file"),
            "{}",
            out.combined
        );

        let f = MetadataFixture::new();
        let abs = f.path().join(&rel);
        let mut perms = fs::metadata(&abs).unwrap().permissions();
        perms.set_mode(0o644);
        fs::set_permissions(&abs, perms).unwrap();
        let out = f.metadata();
        assert_eq!(out.status, 1, "{}", out.combined);
        assert!(
            out.combined.contains("helper is not executable"),
            "{}",
            out.combined
        );
    }
}

#[test]
fn host_binding_loom_host_helpers_in_allowed_helpers_or_root_allowed_helpers_are_reported() {
    for helper in ["loom-host-hc", "loom-host-orca"] {
        let f = MetadataFixture::new();
        f.replace_in_file(
            "plugins/loom/bin/loom-resolve-helper",
            "ALLOWED_HELPERS=(",
            &format!("ALLOWED_HELPERS=({helper} "),
        );
        let out = f.metadata();
        assert_eq!(out.status, 1, "{}", out.combined);
        assert!(
            out.combined
                .contains(&format!("{helper} must not appear in ALLOWED_HELPERS")),
            "{}",
            out.combined
        );

        let f = MetadataFixture::new();
        f.mutate_json(
            "plugins/loom/adapters/roots/claude-plugin-root-v1.json",
            |v| {
                v["allowedHelpers"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!(helper));
            },
        );
        let out = f.metadata();
        assert_eq!(out.status, 1, "{}", out.combined);
        assert!(
            out.combined
                .contains(&format!("{helper} must not appear in root allowedHelpers")),
            "{}",
            out.combined
        );
    }
}

#[test]
fn antigravity_root_antigravity_plugin_root_v1_validates_against_schema_and_rejects_unknown_fields()
{
    let schema =
        common::repo_root().join("plugins/loom/schemas/loom-installed-root-binding-v1.schema.json");

    let f = MetadataFixture::new();
    let valid_doc: Value = serde_json::from_str(
        &f.read("plugins/loom/adapters/roots/antigravity-plugin-root-v1.json"),
    )
    .unwrap();
    common::validate_json_schema(&schema, &valid_doc)
        .expect("antigravity-plugin-root-v1.json must match schema");
    let out = f.metadata();
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);

    let f = MetadataFixture::new();
    f.mutate_json(
        "plugins/loom/adapters/roots/antigravity-plugin-root-v1.json",
        |v| {
            v["unknownField"] = json!(true);
        },
    );
    let invalid_doc: Value = serde_json::from_str(
        &f.read("plugins/loom/adapters/roots/antigravity-plugin-root-v1.json"),
    )
    .unwrap();
    assert!(common::validate_json_schema(&schema, &invalid_doc).is_err());
    let out = f.metadata();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);

    let f = MetadataFixture::new();
    f.mutate_json(
        "plugins/loom/adapters/fixtures/v0.4.1/metadata/root-antigravity.json",
        |v| {
            v["expectedVersion"] = json!("0.4.0");
        },
    );
    let out = f.metadata();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined.contains("release fixture differs from"),
        "{}",
        out.combined
    );

    let f = MetadataFixture::new();
    f.remove("plugins/loom/adapters/fixtures/v0.4.1/metadata/root-antigravity.json");
    let out = f.metadata();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("missing v0.4.1 root-antigravity metadata fixture"),
        "{}",
        out.combined
    );
}

#[test]
fn antigravity_root_v0_4_1_matrix_client_floors_antigravity_drift_or_omission_is_reported() {
    let f = MetadataFixture::new();
    f.mutate_json("plugins/loom/adapters/compatibility/v0.4.1.json", |v| {
        v["clientFloors"]
            .as_object_mut()
            .unwrap()
            .remove("antigravity");
    });
    let out = f.metadata();
    assert_eq!(out.status, 1, "{}", out.combined);
    assert!(
        out.combined
            .contains("missing or invalid clientFloors.antigravity entry"),
        "{}",
        out.combined
    );

    let f = MetadataFixture::new();
    f.mutate_json("plugins/loom/adapters/compatibility/v0.4.1.json", |v| {
        v["clientFloors"]["antigravity"] = json!("1.4.11");
    });
    let out = f.metadata();
    assert_eq!(out.status, 1, "{}", out.combined);
    assert!(
        out.combined
            .contains("missing or invalid clientFloors.antigravity entry"),
        "{}",
        out.combined
    );
}

#[test]
fn release_evidence_release_0_3_0_fails_when_v0_3_0_json_is_absent() {
    let f = MetadataFixture::new();
    f.install_release_evidence();
    let out = f.validate(&["--release", "0.3.0"]);
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("release evidence record is required for --release 0.3.0"),
        "{}",
        out.combined
    );
}

#[test]
fn release_evidence_valid_v0_3_0_5_harness_record_passes_metadata_and_release_0_3_0() {
    let f = MetadataFixture::new();
    f.install_five_harness_release_evidence(
        "0.3.0",
        "v0.3.0",
        "plugins/loom/adapters/compatibility/v0.3.0.json",
        V030_RELEASE_EVIDENCE_REL,
    );
    let schema = common::repo_root().join(RELEASE_EVIDENCE_SCHEMA_REL);
    let doc: Value = serde_json::from_str(&f.read(V030_RELEASE_EVIDENCE_REL)).unwrap();
    common::validate_json_schema(&schema, &doc).expect("v0.3.0 5-harness record matches schema");

    let out = f.metadata();
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);
    let out = f.validate(&["--release", "0.3.0"]);
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);
}

#[test]
fn release_evidence_host_harness_omitting_evaluator_delegation_fails_schema_validation() {
    let f = MetadataFixture::new();
    f.install_five_harness_release_evidence(
        "0.3.0",
        "v0.3.0",
        "plugins/loom/adapters/compatibility/v0.3.0.json",
        V030_RELEASE_EVIDENCE_REL,
    );
    f.mutate_json(V030_RELEASE_EVIDENCE_REL, |v| {
        v["pairs"][3]
            .as_object_mut()
            .unwrap()
            .remove("evaluatorDelegation");
    });
    let schema = common::repo_root().join(RELEASE_EVIDENCE_SCHEMA_REL);
    let doc: Value = serde_json::from_str(&f.read(V030_RELEASE_EVIDENCE_REL)).unwrap();
    let errs = common::validate_json_schema(&schema, &doc)
        .expect_err("omitting evaluatorDelegation on host harness must fail schema");
    assert!(
        errs.iter().any(|e| e.contains("evaluatorDelegation")),
        "expected evaluatorDelegation error in {errs:?}"
    );

    let out = f.metadata();
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined.contains("evaluatorDelegation"),
        "{}",
        out.combined
    );
}

#[test]
fn release_evidence_release_0_4_0_fails_when_v0_4_0_json_is_absent() {
    let f = MetadataFixture::new();
    f.install_five_harness_release_evidence(
        "0.3.0",
        "v0.3.0",
        "plugins/loom/adapters/compatibility/v0.3.0.json",
        V030_RELEASE_EVIDENCE_REL,
    );
    let out = f.validate(&["--release", "0.4.0"]);
    assert_eq!(out.status, 1, "expected exit 1:\n{}", out.combined);
    assert!(
        out.combined
            .contains("release evidence record is required for --release 0.4.0"),
        "{}",
        out.combined
    );
}

#[test]
fn release_evidence_valid_v0_4_0_5_harness_record_passes_metadata_and_release_0_4_0() {
    let f = MetadataFixture::new();
    f.install_five_harness_release_evidence(
        "0.4.0",
        "v0.4.0",
        "plugins/loom/adapters/compatibility/v0.4.0.json",
        V040_RELEASE_EVIDENCE_REL,
    );
    let schema = common::repo_root().join(RELEASE_EVIDENCE_SCHEMA_REL);
    let doc: Value = serde_json::from_str(&f.read(V040_RELEASE_EVIDENCE_REL)).unwrap();
    common::validate_json_schema(&schema, &doc).expect("v0.4.0 5-harness record matches schema");

    let out = f.metadata();
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);
    let out = f.validate(&["--release", "0.4.0"]);
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);
}

#[test]
fn release_evidence_release_0_4_1_fails_when_v0_4_1_json_is_absent() {
    let f = MetadataFixture::new();
    let target = f.path().join(V041_RELEASE_EVIDENCE_REL);
    if target.exists() {
        fs::remove_file(&target).unwrap();
    }
    let out = f.validate(&["--release", "0.4.1"]);
    assert_eq!(out.status, 1, "{}", out.combined);
    assert!(
        out.combined
            .contains("release evidence record is required for --release 0.4.1"),
        "{}",
        out.combined
    );
}

#[test]
fn release_evidence_valid_v0_4_1_5_harness_record_passes_metadata_and_release_0_4_1() {
    let f = MetadataFixture::new();
    f.install_five_harness_release_evidence(
        "0.4.1",
        "v0.4.1",
        "plugins/loom/adapters/compatibility/v0.4.1.json",
        V041_RELEASE_EVIDENCE_REL,
    );
    let schema = common::repo_root().join(RELEASE_EVIDENCE_SCHEMA_REL);
    let doc: Value = serde_json::from_str(&f.read(V041_RELEASE_EVIDENCE_REL)).unwrap();
    common::validate_json_schema(&schema, &doc).expect("v0.4.1 5-harness record matches schema");

    let out = f.metadata();
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);
    let out = f.validate(&["--release", "0.4.1"]);
    assert_eq!(out.status, 0, "expected exit 0:\n{}", out.combined);
}
