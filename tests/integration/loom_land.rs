use crate::common;

use common::{CmdOutput, TempDir};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

const LAND_SHIM: &str = "plugins/loom/bin/loom-land";
const COORD_SHIM: &str = "plugins/loom/bin/loom-coord";

const CLEARED_ENVS: &[&str] = &[
    "LOOM_COORD_BIN",
    "LOOM_LOCK_RETRIES",
    "LOOM_INVOKED_AS",
    "LOOM_SHIM_DIR",
    "LOCKLOG",
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_AUTHOR_DATE",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
    "GIT_COMMITTER_DATE",
];

fn sh_quote(s: &str) -> String {
    let escaped = s.replace('\'', "'\\''");
    format!("'{escaped}'")
}

fn real_git_path() -> PathBuf {
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join("git");
        if cand.is_file()
            && let Ok(meta) = fs::metadata(&cand)
            && meta.permissions().mode() & 0o111 != 0
        {
            return fs::canonicalize(&cand).unwrap_or(cand);
        }
    }
    PathBuf::from("git")
}

fn git_must(repo: &Path, args: &[&str]) -> CmdOutput {
    let out = common::git(repo, args);
    assert_eq!(
        out.status,
        0,
        "git {} failed in {}: {}",
        args.join(" "),
        repo.display(),
        out.combined
    );
    out
}

fn git_commit_as_test(repo: &Path, args: &[&str]) {
    let out = common::git_env(
        repo,
        args,
        &[
            ("GIT_AUTHOR_NAME", Some("Test")),
            ("GIT_AUTHOR_EMAIL", Some("test@example.com")),
            ("GIT_COMMITTER_NAME", Some("Test")),
            ("GIT_COMMITTER_EMAIL", Some("test@example.com")),
        ],
    );
    assert_eq!(
        out.status,
        0,
        "git {} failed in {}: {}",
        args.join(" "),
        repo.display(),
        out.combined
    );
}

fn git_cfg(repo: &Path) {
    git_must(repo, &["config", "user.email", "test@example.com"]);
    git_must(repo, &["config", "user.name", "Test"]);
    git_must(repo, &["config", "commit.gpgsign", "false"]);
}

fn rev_parse(repo: &Path, rev: &str) -> String {
    git_must(repo, &["rev-parse", rev])
        .trimmed_stdout()
        .to_string()
}

fn read_json(path: &Path) -> Value {
    let raw = fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("failed to read JSON {}: {e}", path.display()));
    serde_json::from_str(&raw)
        .unwrap_or_else(|e| panic!("failed to parse JSON {}: {e}", path.display()))
}

fn json_str<'a>(val: &'a Value, key: &str) -> &'a str {
    val.get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("expected string key '{key}' in JSON: {val}"))
}

fn install_update_reject_hook(bare_repo: &Path) {
    let hook = bare_repo.join("hooks/update");
    common::write_cached_stub(&hook, "#!/bin/sh\nexit 1\n");
}

struct LandTarget<'a> {
    repo: &'a Path,
    slice: &'a str,
    session: &'a str,
    head: &'a str,
    gate: &'a str,
}

struct LandHarness {
    work: TempDir,
    remote: PathBuf,
    repo: PathBuf,
    other: PathBuf,
    sdir: PathBuf,
    ev_path: PathBuf,
    gate: String,
    head_sha: String,
    fin: Option<String>,
    coord_stub: Option<PathBuf>,
    locklog: Option<PathBuf>,
}

struct LandTemplate {
    tpl: common::InMemoryTemplate,
    remote_str: String,
    head_sha: String,
}

impl LandHarness {
    fn build_template() -> LandTemplate {
        let work = TempDir::new("tpl-loom-land");
        let remote = work.path().join("remote.git");
        let repo = work.path().join("repo");
        let other = work.path().join("other");

        let remote_s = remote.to_string_lossy().into_owned();
        let repo_s = repo.to_string_lossy().into_owned();
        let other_s = other.to_string_lossy().into_owned();

        git_must(
            work.path(),
            &["init", "-q", "--bare", "-b", "main", &remote_s],
        );
        git_must(work.path(), &["clone", "-q", &remote_s, &repo_s]);
        git_cfg(&repo);
        common::write_file(&repo.join("base.txt"), "base\n");
        git_must(&repo, &["add", "base.txt"]);
        git_commit_as_test(&repo, &["commit", "-q", "-m", "base"]);
        git_must(&repo, &["branch", "-M", "main"]);
        git_must(&repo, &["push", "-q", "origin", "main"]);

        git_must(work.path(), &["clone", "-q", &remote_s, &other_s]);
        git_cfg(&other);

        git_must(&repo, &["checkout", "-q", "-b", "slice-a"]);
        common::write_file(&repo.join("feature.txt"), "feature\n");
        git_must(&repo, &["add", "feature.txt"]);
        git_commit_as_test(&repo, &["commit", "-q", "-m", "feature"]);
        let head_sha = rev_parse(&repo, "HEAD");
        git_must(&repo, &["checkout", "-q", "main"]);

        let sdir = repo.join(".git/loom/session-s1");
        let ev_path = work.path().join("ev.json");

        let h = Self {
            work,
            remote,
            repo,
            other,
            sdir,
            ev_path,
            gate: "test -f feature.txt".to_string(),
            head_sha: head_sha.clone(),
            fin: None,
            coord_stub: None,
            locklog: None,
        };

        h.coordr(&["session-start", "--session", "s1"]);
        h.coordr(&["lock-acquire", "--session", "s1"]);
        h.coordr(&["claim", "slice-a", "--session", "s1"]);
        h.coordr(&["lock-release", "--session", "s1"]);

        let tpl = common::InMemoryTemplate::capture(h.work.path());
        LandTemplate {
            tpl,
            remote_str: remote_s,
            head_sha,
        }
    }

    fn new() -> Self {
        static LAND_TEMPLATE: OnceLock<LandTemplate> = OnceLock::new();
        let lt = LAND_TEMPLATE.get_or_init(Self::build_template);

        let work = TempDir::from_template("loom-land-test", &lt.tpl);
        let remote = work.path().join("remote.git");
        let repo = work.path().join("repo");
        let other = work.path().join("other");
        let sdir = repo.join(".git/loom/session-s1");
        let ev_path = work.path().join("ev.json");

        let new_remote_s = remote.to_string_lossy().into_owned();
        for cfg_rel in ["repo/.git/config", "other/.git/config"] {
            let cfg_path = work.path().join(cfg_rel);
            let raw = fs::read_to_string(&cfg_path)
                .unwrap_or_else(|e| panic!("failed to read {}: {e}", cfg_path.display()));
            assert!(
                raw.contains(&lt.remote_str),
                "expected template remote '{}' in {}",
                lt.remote_str,
                cfg_path.display()
            );
            let updated = raw.replace(&lt.remote_str, &new_remote_s);
            fs::write(&cfg_path, updated)
                .unwrap_or_else(|e| panic!("failed to write {}: {e}", cfg_path.display()));
        }

        Self {
            work,
            remote,
            repo,
            other,
            sdir,
            ev_path,
            gate: "test -f feature.txt".to_string(),
            head_sha: lt.head_sha.clone(),
            fin: None,
            coord_stub: None,
            locklog: None,
        }
    }

    fn build_envs(&self, extra: &[(&str, Option<&str>)]) -> Vec<(String, Option<String>)> {
        let mut envs: Vec<(String, Option<String>)> = CLEARED_ENVS
            .iter()
            .map(|&k| (k.to_string(), None))
            .collect();
        envs.push((
            "GIT_CONFIG_GLOBAL".to_string(),
            Some("/dev/null".to_string()),
        ));
        envs.push((
            "GIT_CONFIG_SYSTEM".to_string(),
            Some("/dev/null".to_string()),
        ));
        envs.push(("GIT_CONFIG_NOSYSTEM".to_string(), Some("1".to_string())));
        envs.push((
            "LOOM_TEST_BASH".to_string(),
            Some(common::test_bash().to_string_lossy().into_owned()),
        ));
        if let Some(stub) = &self.coord_stub {
            envs.push((
                "LOOM_COORD_BIN".to_string(),
                Some(stub.to_string_lossy().into_owned()),
            ));
        }
        if let Some(log) = &self.locklog {
            envs.push((
                "LOCKLOG".to_string(),
                Some(log.to_string_lossy().into_owned()),
            ));
        }
        for &(k, v) in extra {
            envs.push((k.to_string(), v.map(ToString::to_string)));
        }
        envs
    }

    fn coord(&self, dir: &Path, args: &[&str]) -> CmdOutput {
        let shim_dir = common::repo_root()
            .join("plugins/loom/bin")
            .to_string_lossy()
            .into_owned();
        let bin_s = common::loom_bin().to_string_lossy().into_owned();
        let mut owned = self.build_envs(&[]);
        owned.push(("LOOM_SHIM_DIR".to_string(), Some(shim_dir)));
        owned.push(("LOOM_BIN".to_string(), Some(bin_s)));
        let refs: Vec<(&str, Option<&str>)> = owned
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_deref()))
            .collect();
        let mut full_args = Vec::with_capacity(args.len() + 1);
        full_args.push("coord");
        full_args.extend_from_slice(args);
        common::run_loom(&full_args, Some(dir), &refs, None)
    }

    fn coord_in_must(&self, dir: &Path, args: &[&str]) -> String {
        let out = self.coord(dir, args);
        assert_eq!(
            out.status,
            0,
            "loom-coord {} failed: {}",
            args.join(" "),
            out.combined
        );
        out.trimmed_stdout().to_string()
    }

    fn coordr(&self, args: &[&str]) -> String {
        self.coord_in_must(&self.repo, args)
    }

    fn land_with(
        &self,
        target: LandTarget<'_>,
        args: &[&str],
        extra: &[(&str, Option<&str>)],
    ) -> CmdOutput {
        let repo_s = target.repo.to_string_lossy().into_owned();
        let mut full = vec![
            "--repo",
            &repo_s,
            "--remote",
            "origin",
            "--target-ref",
            "refs/heads/main",
            "--mode",
            "remote-direct",
            "--slice",
            target.slice,
            "--session",
            target.session,
            "--head",
            target.head,
            "--gate",
            target.gate,
        ];
        full.extend_from_slice(args);

        let shim_dir = common::repo_root().join("plugins/loom/bin");
        let shim_dir_s = shim_dir.to_string_lossy().into_owned();
        let invoked_s = shim_dir.join("loom-land").to_string_lossy().into_owned();
        let bin_s = common::loom_bin().to_string_lossy().into_owned();
        let mut merged_extra = vec![
            ("LOOM_SHIM_DIR", Some(shim_dir_s.as_str())),
            ("LOOM_INVOKED_AS", Some(invoked_s.as_str())),
            ("LOOM_BIN", Some(bin_s.as_str())),
        ];
        merged_extra.extend_from_slice(extra);
        let owned = self.build_envs(&merged_extra);
        let refs: Vec<(&str, Option<&str>)> = owned
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_deref()))
            .collect();
        let mut loom_args = Vec::with_capacity(full.len() + 1);
        loom_args.push("land");
        loom_args.extend_from_slice(&full);
        common::run_loom(&loom_args, None, &refs, None)
    }

    fn default_target(&self) -> LandTarget<'_> {
        LandTarget {
            repo: &self.repo,
            slice: "slice-a",
            session: "s1",
            head: &self.head_sha,
            gate: &self.gate,
        }
    }

    fn land(&self, args: &[&str]) -> CmdOutput {
        self.land_with(self.default_target(), args, &[])
    }

    fn land_env(&self, args: &[&str], extra: &[(&str, Option<&str>)]) -> CmdOutput {
        self.land_with(self.default_target(), args, extra)
    }

    fn landf(&self, args: &[&str]) -> CmdOutput {
        self.landf_env(args, &[])
    }

    fn landf_env(&self, args: &[&str], extra: &[(&str, Option<&str>)]) -> CmdOutput {
        let fin = self
            .fin
            .as_deref()
            .expect("setup_mkfin/setup_managed must run before landf");
        let mut full = vec!["--finalize", fin];
        full.extend_from_slice(args);
        self.land_env(&full, extra)
    }

    fn write_evidence_to(&self, path: &Path, cand: &str, gate: &str, review_hash: &str) {
        let ev = json!({
            "schema": "loom-evidence/v1",
            "candidateSha": cand,
            "gate": gate,
            "gateEvidenceSha256": "a".repeat(64),
            "reviewEvidenceSha256": review_hash,
        });
        common::write_file(path, &format!("{ev}\n"));
    }

    fn write_evidence(&self, cand: &str, gate: Option<&str>, review_hash: Option<&str>) {
        let gate_val = gate.unwrap_or(&self.gate);
        let default_rh = "b".repeat(64);
        let rh_val = review_hash.unwrap_or(&default_rh);
        self.write_evidence_to(&self.ev_path, cand, gate_val, rh_val);
    }

    fn prepare(&self) -> String {
        let out = self.land(&["--candidate-only"]);
        assert_eq!(out.status, 0, "prepare failed: {}", out.combined);
        let cand = out.trimmed_stdout().to_string();
        self.write_evidence(&cand, None, None);
        cand
    }

    fn preparef(&self) -> String {
        let out = self.landf(&["--candidate-only"]);
        assert_eq!(out.status, 0, "preparef failed: {}", out.combined);
        let cand = out.trimmed_stdout().to_string();
        self.write_evidence(&cand, None, None);
        cand
    }

    fn ev_str(&self) -> String {
        self.ev_path.to_string_lossy().into_owned()
    }

    fn other_push(&self, file: &str) {
        git_must(&self.other, &["pull", "-q", "origin", "main"]);
        common::write_file(&self.other.join(file), &format!("{file}\n"));
        git_must(&self.other, &["add", file]);
        git_commit_as_test(
            &self.other,
            &["commit", "-q", "-m", &format!("other {file}")],
        );
        git_must(&self.other, &["push", "-q", "origin", "main"]);
    }

    fn remote_main(&self) -> String {
        rev_parse(&self.remote, "refs/heads/main")
    }

    fn claims(&self) -> String {
        self.coordr(&["list-claims"])
    }

    fn lock_holder(&self) -> String {
        self.coordr(&["lock-holder"])
    }

    fn set_coord_stub(&mut self, body: &str) {
        let stub = self.work.path().join("coord-stub");
        let coord_abs = common::repo_root().join(COORD_SHIM);
        let script = format!(
            "#!/bin/sh\n{body}\nexec {} {} \"$@\"\n",
            sh_quote(&common::test_bash().to_string_lossy()),
            sh_quote(&coord_abs.to_string_lossy()),
        );
        common::write_executable(&stub, &script);
        self.coord_stub = Some(stub);
    }

    fn clear_coord_stub(&mut self) {
        self.coord_stub = None;
    }

    fn install_count_hook(&self) {
        let pushes_file = self.work.path().join("pushes");
        let done_file = self.work.path().join("push-done");
        let hook = self.remote.join("hooks/post-receive");
        let script = format!(
            "#!/bin/sh\necho x >>{}\ntouch {}\n",
            sh_quote(&pushes_file.to_string_lossy()),
            sh_quote(&done_file.to_string_lossy()),
        );
        common::write_cached_stub(&hook, &script);
    }

    fn pushes(&self) -> usize {
        let path = self.work.path().join("pushes");
        fs::read_to_string(path)
            .map(|s| s.lines().count())
            .unwrap_or(0)
    }

    fn install_fake_git(&self, body: &str) -> String {
        let fakebin = self.work.path().join("fakebin");
        fs::create_dir_all(&fakebin).expect("create fakebin");
        let fake_git = fakebin.join("git");
        common::write_cached_stub(&fake_git, body);
        let orig_path = std::env::var("PATH").unwrap_or_default();
        format!("{}:{orig_path}", fakebin.display())
    }

    fn slice_commit(&self, clone: &Path, name: &str) -> String {
        git_must(clone, &["checkout", "-q", "main"]);
        git_must(clone, &["pull", "-q", "origin", "main"]);
        if common::git(clone, &["cat-file", "-e", "main:.docs/status/progress.md"]).status != 0 {
            common::write_file(
                &clone.join(".docs/slice-plans/README.md"),
                "# Slice Plans\n",
            );
            common::write_file(&clone.join(".docs/status/progress.md"), "# Progress\n");
            common::write_file(&clone.join(".docs/status/handoff.md"), "# Handoff\n");
            common::write_file(&clone.join(".docs/status/roadmap.md"), "# Roadmap\n");
            common::write_file(&clone.join(".docs/slice-plans/archive/.gitkeep"), "");
            git_must(clone, &["add", ".docs"]);
            git_commit_as_test(clone, &["commit", "-q", "-m", "status docs"]);
            git_must(clone, &["push", "-q", "origin", "main"]);
        }
        let branch = format!("br-{name}");
        git_must(clone, &["checkout", "-q", "-b", &branch]);
        common::write_file(
            &clone.join(format!(".docs/slice-plans/{name}.md")),
            &format!("# {name}\n\nStatus: Ready to Publish\n"),
        );
        common::write_file(&clone.join(format!("{name}.txt")), &format!("{name}\n"));
        git_must(clone, &["add", "."]);
        git_commit_as_test(clone, &["commit", "-q", "-m", &format!("slice {name}")]);
        let head = rev_parse(clone, "HEAD");
        git_must(clone, &["checkout", "-q", "main"]);
        head
    }

    fn setup_mkfin(&mut self) {
        let locklog = self.work.path().join("lockseen");
        let fin_sh = self.work.path().join("fin.sh");
        let script = r#"set -e
if git show-ref --verify --quiet refs/loom/lock; then echo x >>"${LOCKLOG:-/dev/null}"; fi
mkdir -p .docs/slice-plans/archive
git mv ".docs/slice-plans/$LOOM_SLICE.md" ".docs/slice-plans/archive/$LOOM_SLICE.md"
for f in .docs/slice-plans/README.md .docs/status/progress.md .docs/status/handoff.md .docs/status/roadmap.md; do
    case "$f" in *"${SKIP:-none-skip}"*) continue ;; esac
    printf -- '- %s\n' "$LOOM_SLICE" >>"$f"
done
"#;
        common::write_file(&fin_sh, script);
        self.locklog = Some(locklog);
        self.fin = Some(format!(
            "{} {}",
            sh_quote(&common::test_bash().to_string_lossy()),
            sh_quote(&fin_sh.to_string_lossy()),
        ));
    }

    fn setup_managed(&mut self) {
        self.head_sha = self.slice_commit(&self.repo, "slice-a");
        self.gate = "test -f slice-a.txt".to_string();
        self.setup_mkfin();
    }
}

// ---- usage / input validation -------------------------------------------

#[test]
fn no_arguments_is_a_usage_error() {
    let h = LandHarness::new();
    let owned = h.build_envs(&[]);
    let refs: Vec<(&str, Option<&str>)> = owned
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_deref()))
        .collect();
    let out = common::run_shim(LAND_SHIM, &[], None, &refs, None);
    assert_eq!(out.status, 1, "expected exit 1: {}", out.combined);
}

#[test]
fn relative_invocation_is_rejected() {
    let h = LandHarness::new();
    let bin_dir = common::repo_root().join("plugins/loom/bin");
    let repo_s = h.repo.to_string_lossy().into_owned();
    let loom_bin = common::loom_bin().to_string_lossy().into_owned();
    let owned = h.build_envs(&[("LOOM_BIN", Some(&loom_bin))]);
    let refs: Vec<(&str, Option<&str>)> = owned
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_deref()))
        .collect();
    let out = common::run_cmd(
        &common::test_bash(),
        &["./loom-land", "--repo", &repo_s],
        Some(&bin_dir),
        &refs,
        None,
    );
    assert_eq!(out.status, 1, "expected exit 1: {}", out.combined);
    assert!(
        out.stderr.contains("absolute path"),
        "expected 'absolute path' in stderr: {}",
        out.stderr
    );
}

#[test]
fn unsupported_mode_bad_ref_bad_ids_and_bad_head_fail_before_mutation() {
    let h = LandHarness::new();
    let cases: &[&[&str]] = &[
        &["--mode", "pr", "--candidate-only"],
        &["--target-ref", "main", "--candidate-only"],
        &["--slice", "../x", "--candidate-only"],
        &[
            "--head",
            "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
            "--candidate-only",
        ],
        &["--remote", "nosuch", "--candidate-only"],
        &["--bogus"],
    ];
    for args in cases {
        let out = h.land(args);
        assert_eq!(
            out.status,
            1,
            "expected exit 1 for {}: {}",
            args.join(" "),
            out.combined
        );
    }
    assert!(!h.sdir.join("candidate.json").exists());
}

#[test]
fn publication_without_evidence_is_rejected() {
    let h = LandHarness::new();
    let out = h.land(&[]);
    assert_eq!(out.status, 1, "expected exit 1: {}", out.combined);
    assert!(
        out.stderr.contains("--evidence"),
        "expected '--evidence' in stderr: {}",
        out.stderr
    );
}

#[test]
fn session_without_the_claim_is_an_ownership_failure() {
    let h = LandHarness::new();
    let out = h.land(&["--session", "s2", "--candidate-only"]);
    assert_eq!(out.status, 5, "expected exit 5: {}", out.combined);
}

// ---- evidence validation ---------------------------------------------------

#[test]
fn evidence_mismatches_fail_closed_with_exit_1_and_leave_the_remote_untouched() {
    let h = LandHarness::new();
    let cand = h.prepare();
    let before = h.remote_main();
    let ev = h.ev_str();

    h.write_evidence(&"c".repeat(40), None, None);
    let out = h.land(&["--evidence", &ev]);
    assert_eq!(out.status, 1, "expected exit 1: {}", out.combined);
    assert!(
        out.stderr.contains("does not match candidate"),
        "expected 'does not match candidate' in stderr: {}",
        out.stderr
    );

    h.write_evidence(&cand, Some("other-gate"), None);
    let out = h.land(&["--evidence", &ev]);
    assert_eq!(out.status, 1, "expected exit 1: {}", out.combined);

    h.write_evidence(&cand, None, Some("not-hex"));
    let out = h.land(&["--evidence", &ev]);
    assert_eq!(out.status, 1, "expected exit 1: {}", out.combined);

    common::write_file(&h.ev_path, "{\"schema\":\"loom-evidence/v0\"}\n");
    let out = h.land(&["--evidence", &ev]);
    assert_eq!(out.status, 1, "expected exit 1: {}", out.combined);

    assert_eq!(h.remote_main(), before);
    assert!(!h.claims().is_empty());
}

// ---- candidate-only ----------------------------------------------------------

#[test]
fn candidate_only_builds_gates_records_state_cleans_up_and_does_not_publish() {
    let h = LandHarness::new();
    let before = h.remote_main();
    let out = h.land(&["--candidate-only"]);
    assert_eq!(out.status, 0, "expected exit 0: {}", out.combined);
    let cand = out.trimmed_stdout();

    assert_eq!(h.remote_main(), before);
    let state = read_json(&h.sdir.join("candidate.json"));
    assert_eq!(json_str(&state, "candidateSha"), cand);
    assert_eq!(json_str(&state, "baseCommit"), before);
    assert_eq!(json_str(&state, "sliceHead"), h.head_sha);

    git_must(&h.repo, &["cat-file", "-e", &format!("{cand}:feature.txt")]);

    let manifest = read_json(&h.sdir.join("candidate-manifest.json"));
    assert_eq!(json_str(&manifest, "slice"), "slice-a");
    assert_eq!(json_str(&manifest, "mode"), "remote-direct");

    let tree_files = git_must(&h.repo, &["ls-tree", "-r", "--name-only", cand]);
    assert!(
        !tree_files
            .stdout
            .lines()
            .any(|line| line.starts_with(".loom/")),
        "candidate tree must not contain .loom/: {}",
        tree_files.stdout
    );

    let branches = git_must(&h.repo, &["branch", "--list", "loom-land/*"]);
    assert!(branches.trimmed_stdout().is_empty());
    assert!(!h.repo.join(".git/loom/land-s1/wt").is_dir());
    assert!(!h.claims().is_empty());
}

#[test]
fn candidate_only_twice_reuses_the_exact_candidate_commit() {
    let h = LandHarness::new();
    let first = h.land(&["--candidate-only"]);
    assert_eq!(first.status, 0, "first failed: {}", first.combined);
    let second = h.land(&["--candidate-only"]);
    assert_eq!(second.status, 0, "second failed: {}", second.combined);
    assert_eq!(second.trimmed_stdout(), first.trimmed_stdout());
}

#[test]
fn gate_failure_exits_10_preserves_state_and_claim() {
    let h = LandHarness::new();
    let out = h.land(&["--candidate-only", "--gate", "false"]);
    assert_eq!(out.status, 10, "expected exit 10: {}", out.combined);
    assert!(h.sdir.join("candidate.json").is_file());
    assert!(!h.claims().is_empty());
}

#[test]
fn a_gate_that_dirties_the_candidate_exits_10() {
    let h = LandHarness::new();
    let out = h.land(&["--candidate-only", "--gate", "touch junk.txt"]);
    assert_eq!(out.status, 10, "expected exit 10: {}", out.combined);
    assert!(!h.claims().is_empty());
}

#[test]
fn stale_disposable_branch_is_cleaned_idempotently() {
    let h = LandHarness::new();
    git_must(&h.repo, &["branch", "loom-land/s1-slice-a", "main"]);
    let first = h.land(&["--candidate-only"]);
    assert_eq!(first.status, 0, "first failed: {}", first.combined);
    let second = h.land(&["--candidate-only"]);
    assert_eq!(second.status, 0, "second failed: {}", second.combined);
}

// ---- publication ---------------------------------------------------------------

#[test]
fn clean_publication_pushes_verifies_receipts_releases_the_claim_and_updates_the_mirror() {
    let h = LandHarness::new();
    h.install_count_hook();
    let cand = h.prepare();
    let ev = h.ev_str();

    let out = h.land(&["--evidence", &ev]);
    assert_eq!(out.status, 0, "expected exit 0: {}", out.combined);
    assert_eq!(out.trimmed_stdout(), format!("landed {cand}"));
    assert_eq!(h.remote_main(), cand);
    assert_eq!(h.pushes(), 1);

    let receipt = read_json(&h.sdir.join("publication-receipt.json"));
    let ev_json = read_json(&h.ev_path);
    assert_eq!(json_str(&receipt, "candidateSha"), cand);
    assert_eq!(json_str(&receipt, "resultSha"), cand);
    assert_eq!(json_str(&receipt, "verification"), "verified");
    assert_eq!(json_str(&receipt, "sliceHead"), h.head_sha);
    assert_eq!(json_str(&receipt, "schema"), "loom-receipt/v1");
    assert_eq!(
        json_str(&receipt, "reviewEvidenceSha256"),
        json_str(&ev_json, "reviewEvidenceSha256")
    );
    assert!(h.claims().is_empty());
    assert!(h.lock_holder().is_empty());
    let branches = git_must(&h.repo, &["branch", "--list", "loom-land/*"]);
    assert!(branches.trimmed_stdout().is_empty());
    assert_eq!(rev_parse(&h.repo, "main"), cand);
}

#[test]
fn dirty_ahead_and_stale_local_main_cannot_enter_the_candidate() {
    let h = LandHarness::new();
    h.other_push("stale.txt");
    common::write_file(&h.repo.join("local.txt"), "local\n");
    git_must(&h.repo, &["add", "local.txt"]);
    git_commit_as_test(&h.repo, &["commit", "-q", "-m", "local only"]);
    let mut base_content = fs::read_to_string(h.repo.join("base.txt")).expect("read base.txt");
    base_content.push_str("dirty\n");
    common::write_file(&h.repo.join("base.txt"), &base_content);

    let cand = h.prepare();
    assert_ne!(
        common::git(&h.repo, &["cat-file", "-e", &format!("{cand}:local.txt")]).status,
        0
    );
    assert_eq!(
        git_must(&h.repo, &["show", &format!("{cand}:base.txt")]).trimmed_stdout(),
        "base"
    );
    git_must(&h.repo, &["cat-file", "-e", &format!("{cand}:stale.txt")]);

    let ev = h.ev_str();
    let out = h.land(&["--evidence", &ev]);
    assert_eq!(out.status, 0, "expected exit 0: {}", out.combined);
    assert_eq!(h.remote_main(), cand);

    git_must(&h.repo, &["cat-file", "-e", "main:local.txt"]);
    let after_base = fs::read_to_string(h.repo.join("base.txt")).expect("read base.txt");
    assert!(after_base.contains("dirty"));
}

#[test]
fn target_movement_before_publication_rebuilds_exits_3_and_needs_fresh_evidence() {
    let h = LandHarness::new();
    let cand = h.prepare();
    h.other_push("moved.txt");
    let moved = h.remote_main();
    let ev = h.ev_str();

    let out = h.land(&["--evidence", &ev]);
    assert_eq!(out.status, 3, "expected exit 3: {}", out.combined);
    assert!(
        out.stderr.contains("fresh review evidence"),
        "expected 'fresh review evidence' in stderr: {}",
        out.stderr
    );
    assert_eq!(h.remote_main(), moved);

    let state = read_json(&h.sdir.join("candidate.json"));
    let new_cand = json_str(&state, "candidateSha").to_string();
    assert_ne!(new_cand, cand);
    assert_eq!(json_str(&state, "baseCommit"), moved);
    assert!(!h.claims().is_empty());
    assert!(h.lock_holder().is_empty());

    h.write_evidence(&new_cand, None, None);
    let out = h.land(&["--evidence", &ev]);
    assert_eq!(out.status, 0, "expected exit 0: {}", out.combined);
    assert_eq!(h.remote_main(), new_cand);
    git_must(
        &h.remote,
        &["cat-file", "-e", &format!("{new_cand}:moved.txt")],
    );
}

#[test]
fn target_movement_while_acquiring_the_lock_releases_the_lock_exits_3_and_rebuilds_on_the_next_run()
{
    let mut h = LandHarness::new();
    let cand = h.prepare();
    let moved_marker = h.work.path().join("moved");
    let stub_body = format!(
        "if [ \"$1\" = lock-acquire ] && [ ! -e {marker} ]; then touch {marker}; ( cd {other} && git pull -q origin main && echo m >m.txt && git add m.txt && git commit -q -m m && git push -q origin main ) >/dev/null 2>&1; fi",
        marker = sh_quote(&moved_marker.to_string_lossy()),
        other = sh_quote(&h.other.to_string_lossy()),
    );
    h.set_coord_stub(&stub_body);

    let ev = h.ev_str();
    let out = h.land(&["--evidence", &ev]);
    assert_eq!(out.status, 3, "expected exit 3: {}", out.combined);
    assert!(
        out.stderr.contains("will rebuild next run"),
        "expected 'will rebuild next run' in stderr: {}",
        out.stderr
    );
    let state = read_json(&h.sdir.join("candidate.json"));
    assert_eq!(json_str(&state, "candidateSha"), cand);
    assert_ne!(h.remote_main(), cand);
    assert!(!h.claims().is_empty());
    assert!(h.lock_holder().is_empty());

    h.clear_coord_stub();
    let out = h.land(&["--evidence", &ev]);
    assert_eq!(out.status, 3, "expected exit 3: {}", out.combined);
    let state2 = read_json(&h.sdir.join("candidate.json"));
    assert_ne!(json_str(&state2, "candidateSha"), cand);
    assert_eq!(json_str(&state2, "baseCommit"), h.remote_main());
}

#[test]
fn non_fast_forward_push_race_is_rejected_without_force_and_keeps_the_claim() {
    let mut h = LandHarness::new();
    let cand = h.prepare();
    let raced_marker = h.work.path().join("raced");
    let stub_body = format!(
        "if [ \"$1\" = lock-verify ] && [ ! -e {marker} ]; then touch {marker}; ( cd {other} && git pull -q origin main && echo r >r.txt && git add r.txt && git commit -q -m r && git push -q origin main ) >/dev/null 2>&1; fi",
        marker = sh_quote(&raced_marker.to_string_lossy()),
        other = sh_quote(&h.other.to_string_lossy()),
    );
    h.set_coord_stub(&stub_body);

    let ev = h.ev_str();
    let out = h.land(&["--evidence", &ev]);
    assert_eq!(out.status, 3, "expected exit 3: {}", out.combined);
    assert!(
        out.stderr.contains("push rejected"),
        "expected 'push rejected' in stderr: {}",
        out.stderr
    );
    git_must(&h.remote, &["cat-file", "-e", "main:r.txt"]);
    assert_ne!(
        common::git(&h.remote, &["merge-base", "--is-ancestor", &cand, "main"]).status,
        0
    );
    assert!(!h.claims().is_empty());
    assert!(h.lock_holder().is_empty());
}

#[test]
fn merge_conflict_exits_3_and_keeps_the_claim() {
    let mut h = LandHarness::new();
    git_must(&h.repo, &["checkout", "-q", "slice-a"]);
    common::write_file(&h.repo.join("base.txt"), "slice change\n");
    git_commit_as_test(&h.repo, &["commit", "-q", "-am", "slice edits base"]);
    h.head_sha = rev_parse(&h.repo, "HEAD");
    git_must(&h.repo, &["checkout", "-q", "main"]);

    git_must(&h.other, &["pull", "-q", "origin", "main"]);
    common::write_file(&h.other.join("base.txt"), "other change\n");
    git_commit_as_test(&h.other, &["commit", "-q", "-am", "other edits base"]);
    git_must(&h.other, &["push", "-q", "origin", "main"]);

    let out = h.land(&["--candidate-only"]);
    assert_eq!(out.status, 3, "expected exit 3: {}", out.combined);
    assert!(!h.claims().is_empty());
    let branches = git_must(&h.repo, &["branch", "--list", "loom-land/*"]);
    assert!(branches.trimmed_stdout().is_empty());
}

#[test]
fn lock_contention_exits_3_and_keeps_the_claim() {
    let h = LandHarness::new();
    let cand = h.prepare();
    h.coordr(&["session-start", "--session", "s2"]);
    h.coordr(&["lock-acquire", "--session", "s2"]);

    let ev = h.ev_str();
    let out = h.land_env(&["--evidence", &ev], &[("LOOM_LOCK_RETRIES", Some("1"))]);
    assert_eq!(out.status, 3, "expected exit 3: {}", out.combined);
    assert_ne!(h.remote_main(), cand);
    assert!(!h.claims().is_empty());
    assert_eq!(h.lock_holder().split('\t').next(), Some("s2"));
}

#[test]
fn lock_loss_after_a_verified_push_is_recovered_without_a_second_push() {
    let mut h = LandHarness::new();
    h.install_count_hook();
    let cand = h.prepare();
    let done_marker = h.work.path().join("push-done");
    let stub_body = format!(
        "if [ \"$1\" = lock-verify ] && [ -e {marker} ]; then exit 5; fi",
        marker = sh_quote(&done_marker.to_string_lossy()),
    );
    h.set_coord_stub(&stub_body);

    let ev = h.ev_str();
    let out = h.land(&["--evidence", &ev]);
    assert_eq!(out.status, 10, "expected exit 10: {}", out.combined);
    assert_eq!(h.remote_main(), cand);
    assert!(h.sdir.join("publication-receipt.json").is_file());
    assert!(!h.claims().is_empty());

    h.clear_coord_stub();
    let out = h.land(&["--evidence", &ev]);
    assert_eq!(out.status, 0, "expected exit 0: {}", out.combined);
    assert_eq!(h.pushes(), 1);
    assert!(h.claims().is_empty());
}

#[test]
fn recovery_reconstructs_a_missing_receipt_when_the_candidate_is_already_on_the_remote() {
    let h = LandHarness::new();
    let cand = h.prepare();
    git_must(
        &h.repo,
        &["push", "-q", "origin", &format!("{cand}:refs/heads/main")],
    );

    let ev = h.ev_str();
    let out = h.land(&["--evidence", &ev]);
    assert_eq!(out.status, 0, "expected exit 0: {}", out.combined);
    let receipt = read_json(&h.sdir.join("publication-receipt.json"));
    assert_eq!(json_str(&receipt, "push"), "recovered");
    assert!(h.claims().is_empty());
}

#[test]
fn re_running_after_success_is_idempotent() {
    let h = LandHarness::new();
    h.install_count_hook();
    let _cand = h.prepare();
    let ev = h.ev_str();

    let first = h.land(&["--evidence", &ev]);
    assert_eq!(first.status, 0, "first failed: {}", first.combined);
    let second = h.land(&["--evidence", &ev]);
    assert_eq!(second.status, 0, "second failed: {}", second.combined);

    assert_eq!(h.pushes(), 1);
    assert!(h.claims().is_empty());
    let branches = git_must(&h.repo, &["branch", "--list", "loom-land/*"]);
    assert!(branches.trimmed_stdout().is_empty());
}

#[test]
fn unverifiable_push_remote_rewrites_the_ref_exits_10_and_keeps_the_claim() {
    let h = LandHarness::new();
    let cand = h.prepare();
    install_update_reject_hook(&h.remote);

    let ev = h.ev_str();
    let out = h.land(&["--evidence", &ev]);
    assert_eq!(out.status, 10, "expected exit 10: {}", out.combined);
    assert_ne!(h.remote_main(), cand);
    assert!(!h.claims().is_empty());
    assert!(!h.sdir.join("publication-receipt.json").exists());
}

#[test]
fn recovery_rejects_a_receipt_left_by_a_different_slice_and_writes_a_current_one() {
    let h = LandHarness::new();
    let cand = h.prepare();
    git_must(
        &h.repo,
        &["push", "-q", "origin", &format!("{cand}:refs/heads/main")],
    );
    common::write_file(
        &h.sdir.join("publication-receipt.json"),
        &format!(
            "{}\n",
            json!({
                "schema": "loom-receipt/v1",
                "slice": "slice-old",
                "session": "s1",
                "candidateSha": "deadbeef"
            })
        ),
    );

    let ev = h.ev_str();
    let out = h.land(&["--evidence", &ev]);
    assert_eq!(out.status, 0, "expected exit 0: {}", out.combined);
    let receipt = read_json(&h.sdir.join("publication-receipt.json"));
    assert_eq!(json_str(&receipt, "slice"), "slice-a");
    assert_eq!(json_str(&receipt, "candidateSha"), cand);
    assert!(h.claims().is_empty());
}

#[test]
fn stale_receipt_from_another_slice_cannot_release_a_claim_without_the_claim() {
    let h = LandHarness::new();
    let cand = h.prepare();
    git_must(
        &h.repo,
        &["push", "-q", "origin", &format!("{cand}:refs/heads/main")],
    );
    h.coordr(&["lock-acquire", "--session", "s1"]);
    h.coordr(&["release-claim", "slice-a", "--session", "s1"]);
    h.coordr(&["lock-release", "--session", "s1"]);
    common::write_file(
        &h.sdir.join("publication-receipt.json"),
        &format!(
            "{}\n",
            json!({
                "slice": "slice-old",
                "session": "s1",
                "candidateSha": "deadbeef"
            })
        ),
    );

    let ev = h.ev_str();
    let out = h.land(&["--evidence", &ev]);
    assert_eq!(out.status, 5, "expected exit 5: {}", out.combined);
    let receipt = read_json(&h.sdir.join("publication-receipt.json"));
    assert_eq!(json_str(&receipt, "slice"), "slice-old");
}

#[test]
fn recovery_after_remote_advancement_records_the_observed_target_as_result_sha() {
    let h = LandHarness::new();
    let cand = h.prepare();
    git_must(
        &h.repo,
        &["push", "-q", "origin", &format!("{cand}:refs/heads/main")],
    );
    h.other_push("later.txt");

    let ev = h.ev_str();
    let out = h.land(&["--evidence", &ev]);
    assert_eq!(out.status, 0, "expected exit 0: {}", out.combined);
    let receipt = read_json(&h.sdir.join("publication-receipt.json"));
    assert_eq!(json_str(&receipt, "resultSha"), h.remote_main());
    assert_ne!(h.remote_main(), cand);
    assert!(h.claims().is_empty());
}

#[test]
fn recovery_receipt_write_requires_the_publish_lock() {
    let h = LandHarness::new();
    let cand = h.prepare();
    git_must(
        &h.repo,
        &["push", "-q", "origin", &format!("{cand}:refs/heads/main")],
    );
    h.coordr(&["session-start", "--session", "s2"]);
    h.coordr(&["lock-acquire", "--session", "s2"]);

    let ev = h.ev_str();
    let out = h.land_env(&["--evidence", &ev], &[("LOOM_LOCK_RETRIES", Some("1"))]);
    assert_eq!(out.status, 3, "expected exit 3: {}", out.combined);
    assert!(!h.sdir.join("publication-receipt.json").exists());
    assert!(!h.claims().is_empty());
}

#[test]
fn uncertain_prior_push_not_contained_in_the_target_stops_for_owner_action() {
    let h = LandHarness::new();
    let cand = h.prepare();
    install_update_reject_hook(&h.remote);

    let ev = h.ev_str();
    let first = h.land(&["--evidence", &ev]);
    assert_eq!(first.status, 10, "expected exit 10: {}", first.combined);
    let state = read_json(&h.sdir.join("candidate.json"));
    assert_eq!(state.get("publishAttempt"), Some(&Value::Bool(true)));

    fs::remove_file(h.remote.join("hooks/update")).expect("remove update hook");
    h.other_push("moved.txt");
    let second = h.land(&["--evidence", &ev]);
    assert_eq!(second.status, 10, "expected exit 10: {}", second.combined);

    let state2 = read_json(&h.sdir.join("candidate.json"));
    assert_eq!(json_str(&state2, "candidateSha"), cand);
    assert_eq!(rev_parse(&h.repo, "refs/loom/land/s1/candidate"), cand);
    assert!(!h.claims().is_empty());
}

#[test]
fn verification_reads_the_push_destination_not_the_fetch_url() {
    let h = LandHarness::new();
    let cand = h.prepare();
    let mirror = h.work.path().join("mirror.git");
    let mirror_s = mirror.to_string_lossy().into_owned();

    git_must(
        h.work.path(),
        &["init", "-q", "--bare", "-b", "main", &mirror_s],
    );
    git_must(&h.repo, &["push", "-q", &mirror_s, "main"]);
    git_must(&h.repo, &["config", "remote.origin.pushurl", &mirror_s]);

    let ev = h.ev_str();
    let out = h.land(&["--evidence", &ev]);
    assert_eq!(out.status, 0, "expected exit 0: {}", out.combined);
    assert_eq!(rev_parse(&mirror, "refs/heads/main"), cand);
    assert_ne!(h.remote_main(), cand);
}

#[test]
fn rejected_push_to_a_distinct_pushurl_is_not_verified_from_the_fetch_repository() {
    let h = LandHarness::new();
    let cand = h.prepare();
    git_must(
        &h.repo,
        &["push", "-q", "origin", &format!("{cand}:refs/heads/side")],
    );
    let mirror = h.work.path().join("mirror.git");
    let mirror_s = mirror.to_string_lossy().into_owned();

    git_must(
        h.work.path(),
        &["init", "-q", "--bare", "-b", "main", &mirror_s],
    );
    git_must(&h.repo, &["push", "-q", &mirror_s, "main"]);
    install_update_reject_hook(&mirror);
    git_must(&h.repo, &["config", "remote.origin.pushurl", &mirror_s]);

    let ev = h.ev_str();
    let out = h.land(&["--evidence", &ev]);
    assert_eq!(out.status, 10, "expected exit 10: {}", out.combined);
    assert!(!h.sdir.join("publication-receipt.json").exists());
    assert!(!h.claims().is_empty());
}

#[test]
fn operational_git_failure_while_building_the_candidate_exits_10_and_keeps_the_claim() {
    let h = LandHarness::new();
    let real_git = real_git_path();
    let body = format!(
        "#!/bin/sh\ncase \" $* \" in *\" worktree add \"*) exit 1 ;; esac\nexec {} \"$@\"\n",
        sh_quote(&real_git.to_string_lossy()),
    );
    let path_env = h.install_fake_git(&body);

    let out = h.land_env(&["--candidate-only"], &[("PATH", Some(&path_env))]);
    assert_eq!(out.status, 10, "expected exit 10: {}", out.combined);
    assert!(!h.claims().is_empty());
}

#[test]
fn recovery_verifies_containment_against_the_push_destination_not_the_fetch_url() {
    let h = LandHarness::new();
    let cand = h.prepare();
    let mirror = h.work.path().join("mirror.git");
    let mirror_s = mirror.to_string_lossy().into_owned();
    let remote_s = h.remote.to_string_lossy().into_owned();

    git_must(
        h.work.path(),
        &["init", "-q", "--bare", "-b", "main", &mirror_s],
    );
    git_must(&h.repo, &["push", "-q", &mirror_s, "main"]);
    git_must(&h.repo, &["config", "remote.origin.pushurl", &mirror_s]);
    git_must(
        &h.repo,
        &["push", "-q", &remote_s, &format!("{cand}:refs/heads/main")],
    );

    let ev = h.ev_str();
    let out = h.land(&["--evidence", &ev]);
    assert_eq!(out.status, 0, "expected exit 0: {}", out.combined);
    assert_eq!(rev_parse(&mirror, "refs/heads/main"), cand);
    let receipt = read_json(&h.sdir.join("publication-receipt.json"));
    assert_eq!(json_str(&receipt, "push"), "pushed");
}

#[test]
fn recovery_rejects_a_receipt_whose_bindings_differ_and_writes_a_current_one() {
    let h = LandHarness::new();
    let cand = h.prepare();
    git_must(
        &h.repo,
        &["push", "-q", "origin", &format!("{cand}:refs/heads/main")],
    );
    common::write_file(
        &h.sdir.join("publication-receipt.json"),
        &format!(
            "{}\n",
            json!({
                "schema": "loom-receipt/v1",
                "slice": "slice-a",
                "session": "s1",
                "remote": "origin",
                "targetRef": "refs/heads/main",
                "mode": "remote-direct",
                "candidateSha": cand,
                "sliceHead": h.head_sha,
                "gateEvidenceSha256": "0",
                "reviewEvidenceSha256": "0",
            })
        ),
    );

    let ev = h.ev_str();
    let out = h.land(&["--evidence", &ev]);
    assert_eq!(out.status, 0, "expected exit 0: {}", out.combined);
    let receipt = read_json(&h.sdir.join("publication-receipt.json"));
    assert_eq!(json_str(&receipt, "push"), "recovered");
    assert_eq!(json_str(&receipt, "gateEvidenceSha256"), "a".repeat(64));
    assert!(h.claims().is_empty());
}

#[test]
fn receipt_write_failure_exits_10_and_preserves_state_and_claim() {
    let h = LandHarness::new();
    let cand = h.prepare();
    let hook = h.remote.join("hooks/post-receive");
    let script = format!(
        "#!/bin/sh\nchmod a-w {}\n",
        sh_quote(&h.sdir.to_string_lossy()),
    );
    common::write_executable(&hook, &script);

    let ev = h.ev_str();
    let out = h.land(&["--evidence", &ev]);

    let mut perms = fs::metadata(&h.sdir).expect("stat sdir").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&h.sdir, perms).expect("restore sdir write bit");

    assert!(!h.sdir.join("publication-receipt.json").exists());
    assert_eq!(out.status, 10, "expected exit 10: {}", out.combined);
    let state = read_json(&h.sdir.join("candidate.json"));
    assert_eq!(json_str(&state, "candidateSha"), cand);
    assert_eq!(state.get("publishAttempt"), Some(&Value::Bool(true)));
    assert!(!h.claims().is_empty());
}

#[test]
fn unwritable_session_directory_exits_10() {
    let h = LandHarness::new();
    fs::remove_dir_all(&h.sdir).expect("remove sdir");
    common::write_file(&h.sdir, "x");
    let out = h.land(&["--candidate-only"]);
    assert_eq!(out.status, 10, "expected exit 10: {}", out.combined);
}

#[test]
fn separate_clone_publisher_wins_the_race_loser_is_rejected_resets_the_attempt_and_needs_fresh_evidence()
 {
    let mut h = LandHarness::new();
    let cand = h.prepare();
    let raced_marker = h.work.path().join("raced");
    let stub_body = format!(
        "if [ \"$1\" = lock-verify ] && [ ! -e {marker} ]; then touch {marker}; ( cd {other} && git pull -q origin main && echo c1 >c1.txt && git add c1.txt && git commit -q -m c1 && git push -q origin main ) >/dev/null 2>&1; fi",
        marker = sh_quote(&raced_marker.to_string_lossy()),
        other = sh_quote(&h.other.to_string_lossy()),
    );
    h.set_coord_stub(&stub_body);

    let ev = h.ev_str();
    let first = h.land(&["--evidence", &ev]);
    assert_eq!(first.status, 3, "expected exit 3: {}", first.combined);
    let winner = h.remote_main();
    assert_eq!(winner, rev_parse(&h.other, "HEAD"));
    let state = read_json(&h.sdir.join("candidate.json"));
    assert_eq!(state.get("publishAttempt"), Some(&Value::Bool(false)));
    assert_eq!(rev_parse(&h.repo, "refs/loom/land/s1/candidate"), cand);

    let second = h.land(&["--evidence", &ev]);
    assert_eq!(second.status, 3, "expected exit 3: {}", second.combined);
    assert_eq!(h.remote_main(), winner);
    assert!(!h.claims().is_empty());
}

#[test]
fn competing_publishers_in_separate_clones_winner_lands_loser_rebuilds_and_keeps_claim() {
    let h = LandHarness::new();
    let cand_a = h.prepare();
    let ev_a = h.work.path().join("ev-a.json");
    fs::copy(&h.ev_path, &ev_a).expect("copy ev-a");

    let gate_b = "test -f featureb.txt";
    git_must(&h.other, &["pull", "-q", "origin", "main"]);
    git_must(&h.other, &["checkout", "-q", "-b", "slice-b"]);
    common::write_file(&h.other.join("featureb.txt"), "featureb\n");
    git_must(&h.other, &["add", "featureb.txt"]);
    git_commit_as_test(&h.other, &["commit", "-q", "-m", "featureb"]);
    let head_b = rev_parse(&h.other, "HEAD");
    git_must(&h.other, &["checkout", "-q", "main"]);

    h.coord_in_must(&h.other, &["session-start", "--session", "s2"]);
    h.coord_in_must(&h.other, &["lock-acquire", "--session", "s2"]);
    h.coord_in_must(&h.other, &["claim", "slice-b", "--session", "s2"]);
    h.coord_in_must(&h.other, &["lock-release", "--session", "s2"]);

    let target_b = LandTarget {
        repo: &h.other,
        slice: "slice-b",
        session: "s2",
        head: &head_b,
        gate: gate_b,
    };
    let b_cand_out = h.land_with(target_b, &["--candidate-only"], &[]);
    assert_eq!(
        b_cand_out.status, 0,
        "land_b candidate failed: {}",
        b_cand_out.combined
    );
    let cand_b = b_cand_out.trimmed_stdout().to_string();
    let ev_b = h.work.path().join("ev-b.json");
    h.write_evidence_to(&ev_b, &cand_b, gate_b, &"b".repeat(64));

    let ev_a_s = ev_a.to_string_lossy().into_owned();
    let win_out = h.land(&["--evidence", &ev_a_s]);
    assert_eq!(win_out.status, 0, "winner failed: {}", win_out.combined);
    assert_eq!(h.remote_main(), cand_a);
    assert!(h.claims().is_empty());

    let ev_b_s = ev_b.to_string_lossy().into_owned();
    let target_b_pub = LandTarget {
        repo: &h.other,
        slice: "slice-b",
        session: "s2",
        head: &head_b,
        gate: gate_b,
    };
    let lose_out = h.land_with(target_b_pub, &["--evidence", &ev_b_s], &[]);
    assert_eq!(
        lose_out.status, 3,
        "loser expected 3: {}",
        lose_out.combined
    );
    assert_eq!(h.remote_main(), cand_a);

    let odir = h.other.join(".git/loom/session-s2");
    let ostate = read_json(&odir.join("candidate.json"));
    assert_eq!(json_str(&ostate, "baseCommit"), cand_a);
    assert_ne!(json_str(&ostate, "candidateSha"), cand_b);
    assert!(!h.coord_in_must(&h.other, &["list-claims"]).is_empty());
    assert!(h.coord_in_must(&h.other, &["lock-holder"]).is_empty());
}

#[test]
fn failed_push_preserves_publish_attempt_and_the_next_run_stops_with_exit_10() {
    let h = LandHarness::new();
    let _cand = h.prepare();
    install_update_reject_hook(&h.remote);
    let ev = h.ev_str();

    let first = h.land(&["--evidence", &ev]);
    assert_eq!(first.status, 10, "expected exit 10: {}", first.combined);
    let state = read_json(&h.sdir.join("candidate.json"));
    assert_eq!(state.get("publishAttempt"), Some(&Value::Bool(true)));

    fs::remove_file(h.remote.join("hooks/update")).expect("remove update hook");
    h.other_push("moved.txt");
    let moved = h.remote_main();

    let second = h.land(&["--evidence", &ev]);
    assert_eq!(second.status, 10, "expected exit 10: {}", second.combined);
    assert!(
        second.stderr.contains("owner action"),
        "expected 'owner action' in stderr: {}",
        second.stderr
    );
    assert_eq!(h.remote_main(), moved);
    let state2 = read_json(&h.sdir.join("candidate.json"));
    assert_eq!(state2.get("publishAttempt"), Some(&Value::Bool(true)));
    assert!(!h.claims().is_empty());
}

// ---- coordination-state separation -------------------------------------------

#[test]
fn coordination_state_claim_and_work_start_leave_tracked_main_untouched() {
    let h = LandHarness::new();
    let before = rev_parse(&h.repo, "main");
    h.coordr(&["lock-acquire", "--session", "s1"]);
    h.coordr(&["claim", "slice-x", "--session", "s1"]);
    h.coordr(&["lock-release", "--session", "s1"]);

    assert_eq!(rev_parse(&h.repo, "main"), before);
    let status = git_must(&h.repo, &["status", "--porcelain"]);
    assert!(status.trimmed_stdout().is_empty());
    assert!(h.claims().lines().any(|l| l.starts_with("slice-x")));
}

#[test]
fn coordination_state_publication_carries_exactly_one_slice_plus_finalization() {
    let mut h = LandHarness::new();
    h.setup_managed();
    let base = h.remote_main();
    let cand = h.preparef();
    let ev = h.ev_str();

    let out = h.landf(&["--evidence", &ev]);
    assert_eq!(out.status, 0, "expected exit 0: {}", out.combined);

    let diff = git_must(
        &h.remote,
        &["diff", "--no-renames", "--name-only", &base, "main"],
    );
    let mut names: Vec<&str> = diff.stdout.lines().filter(|l| !l.is_empty()).collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            ".docs/slice-plans/README.md",
            ".docs/slice-plans/archive/slice-a.md",
            ".docs/status/handoff.md",
            ".docs/status/progress.md",
            ".docs/status/roadmap.md",
            "slice-a.txt",
        ]
    );

    let merges = git_must(
        &h.remote,
        &["rev-list", "--merges", &format!("{base}..main")],
    );
    assert_eq!(merges.stdout.lines().filter(|l| !l.is_empty()).count(), 0);
    assert_eq!(
        git_must(
            &h.remote,
            &["rev-list", "--count", &format!("{base}..main")]
        )
        .trimmed_stdout(),
        "1"
    );
    assert_eq!(
        git_must(&h.remote, &["rev-list", "--parents", "-n", "1", "main"]).trimmed_stdout(),
        format!("{cand} {base}")
    );
    assert_ne!(
        common::git(
            &h.remote,
            &["merge-base", "--is-ancestor", &h.head_sha, "main"],
        )
        .status,
        0
    );
    assert_eq!(
        git_must(&h.remote, &["log", "-1", "--format=%s", "main"]).trimmed_stdout(),
        "Land slice slice-a"
    );

    let tree = rev_parse(&h.remote, "main^{tree}");
    let receipt = read_json(&h.sdir.join("publication-receipt.json"));
    assert_eq!(json_str(&receipt, "history"), "squash");
    assert_eq!(json_str(&receipt, "candidateTree"), tree);
    assert_eq!(json_str(&receipt, "resultTree"), tree);

    let ls_tree = git_must(&h.remote, &["ls-tree", "-r", "--name-only", "main"]);
    assert!(
        !ls_tree.stdout.lines().any(|l| l.starts_with(".loom/")),
        "remote tree must not contain .loom/: {}",
        ls_tree.stdout
    );
    assert!(h.claims().is_empty());
}

#[test]
fn coordination_state_unrelated_local_main_history_is_never_published_also_after_rebuild() {
    let mut h = LandHarness::new();
    h.setup_managed();
    common::write_file(&h.repo.join("local.txt"), "local\n");
    git_must(&h.repo, &["add", "local.txt"]);
    git_commit_as_test(&h.repo, &["commit", "-q", "-m", "local only"]);

    let cand = h.preparef();
    assert_ne!(
        common::git(&h.repo, &["cat-file", "-e", &format!("{cand}:local.txt")]).status,
        0
    );

    h.other_push("moved.txt");
    let ev = h.ev_str();
    let rebuild = h.landf(&["--evidence", &ev]);
    assert_eq!(rebuild.status, 3, "expected exit 3: {}", rebuild.combined);

    let state = read_json(&h.sdir.join("candidate.json"));
    h.write_evidence(json_str(&state, "candidateSha"), None, None);

    let pub_out = h.landf(&["--evidence", &ev]);
    assert_eq!(pub_out.status, 0, "expected exit 0: {}", pub_out.combined);
    assert_ne!(
        common::git(&h.remote, &["cat-file", "-e", "main:local.txt"]).status,
        0
    );
    git_must(&h.remote, &["cat-file", "-e", "main:moved.txt"]);
}

#[test]
fn coordination_state_missing_or_incomplete_finalize_is_rejected_on_a_ready_to_publish_slice() {
    let mut h = LandHarness::new();
    h.setup_managed();
    let before = h.remote_main();

    let missing = h.land(&["--candidate-only"]);
    assert_eq!(missing.status, 1, "expected exit 1: {}", missing.combined);
    assert!(
        missing.stderr.contains("--finalize"),
        "expected '--finalize' in stderr: {}",
        missing.stderr
    );

    let fin = h.fin.as_ref().expect("fin").clone();
    let incomplete_fin = format!("SKIP=handoff {fin}");
    let incomplete = h.land(&["--candidate-only", "--finalize", &incomplete_fin]);
    assert_eq!(
        incomplete.status, 1,
        "expected exit 1: {}",
        incomplete.combined
    );
    assert!(
        incomplete.stderr.contains("handoff.md"),
        "expected 'handoff.md' in stderr: {}",
        incomplete.stderr
    );

    assert_eq!(h.remote_main(), before);
    assert!(!h.claims().is_empty());
    assert!(!h.sdir.join("candidate.json").exists());
}

#[test]
fn coordination_state_a_plan_that_is_not_ready_to_publish_is_rejected() {
    let mut h = LandHarness::new();
    h.setup_managed();
    git_must(&h.repo, &["checkout", "-q", "br-slice-a"]);
    common::write_file(
        &h.repo.join(".docs/slice-plans/slice-a.md"),
        "# slice-a\n\nStatus: Implemented\n",
    );
    git_commit_as_test(&h.repo, &["commit", "-q", "-am", "not ready"]);
    h.head_sha = rev_parse(&h.repo, "HEAD");
    git_must(&h.repo, &["checkout", "-q", "main"]);

    let out = h.landf(&["--candidate-only"]);
    assert_eq!(out.status, 1, "expected exit 1: {}", out.combined);
    assert!(
        out.stderr.contains("Ready to Publish"),
        "expected 'Ready to Publish' in stderr: {}",
        out.stderr
    );
}

#[test]
fn coordination_state_finalize_is_repeatable_across_time_and_identity_and_a_failing_finalize_writes_nothing()
 {
    let mut h = LandHarness::new();
    h.setup_managed();
    let first = h.preparef();

    fs::remove_file(h.sdir.join("candidate.json")).expect("rm candidate.json");
    git_must(
        &h.repo,
        &["update-ref", "-d", "refs/loom/land/s1/candidate"],
    );
    std::thread::sleep(Duration::from_secs(2));

    let second = h.landf_env(
        &["--candidate-only"],
        &[
            ("GIT_AUTHOR_DATE", Some("2001-01-01T00:00:00Z")),
            ("GIT_COMMITTER_DATE", Some("2001-01-01T00:00:00Z")),
            ("GIT_AUTHOR_NAME", Some("Other")),
            ("GIT_COMMITTER_NAME", Some("Other")),
            ("GIT_AUTHOR_EMAIL", Some("o@example.com")),
            ("GIT_COMMITTER_EMAIL", Some("o@example.com")),
        ],
    );
    assert_eq!(second.status, 0, "expected exit 0: {}", second.combined);
    let second_cand = second.trimmed_stdout();
    assert_eq!(second_cand, first);
    assert_eq!(
        rev_parse(&h.repo, &format!("{first}^")),
        rev_parse(&h.repo, &format!("{second_cand}^"))
    );

    let before = h.remote_main();
    fs::remove_file(h.sdir.join("candidate.json")).expect("rm candidate.json");
    git_must(
        &h.repo,
        &["update-ref", "-d", "refs/loom/land/s1/candidate"],
    );
    let fail = h.landf(&["--candidate-only", "--finalize", "false"]);
    assert_eq!(fail.status, 10, "expected exit 10: {}", fail.combined);
    assert!(!h.sdir.join("candidate.json").exists());
    assert!(!h.claims().is_empty());
    assert_eq!(h.remote_main(), before);
}

#[test]
fn coordination_state_a_changed_finalize_command_invalidates_the_candidate_evidence() {
    let mut h = LandHarness::new();
    h.setup_managed();
    let old = h.preparef();
    let ev = h.ev_str();
    let modified_fin = format!(
        "{}; echo more >>.docs/status/progress.md",
        h.fin.as_ref().expect("fin")
    );

    let stale = h.landf(&["--finalize", &modified_fin, "--evidence", &ev]);
    assert_eq!(stale.status, 3, "expected exit 3: {}", stale.combined);
    assert!(
        stale.stderr.contains("fresh review evidence"),
        "expected 'fresh review evidence' in stderr: {}",
        stale.stderr
    );
    let state = read_json(&h.sdir.join("candidate.json"));
    let new_cand = json_str(&state, "candidateSha").to_string();
    assert_ne!(new_cand, old);

    h.write_evidence(&new_cand, None, None);
    let pub_out = h.landf(&["--finalize", &modified_fin, "--evidence", &ev]);
    assert_eq!(pub_out.status, 0, "expected exit 0: {}", pub_out.combined);
    assert_eq!(h.remote_main(), new_cand);
}

#[test]
fn coordination_state_gate_and_finalize_never_run_under_the_publish_lock() {
    let mut h = LandHarness::new();
    h.setup_managed();
    let locklog = h.locklog.as_ref().expect("locklog").clone();
    h.gate = format!(
        "test -f slice-a.txt && {{ if git show-ref --verify --quiet refs/loom/lock; then echo x >>{}; fi; }}",
        sh_quote(&locklog.to_string_lossy()),
    );
    let cand = h.preparef();

    let moved_marker = h.work.path().join("moved");
    let stub_body = format!(
        "if [ \"$1\" = lock-acquire ] && [ ! -e {marker} ]; then touch {marker}; ( cd {other} && git pull -q origin main && echo m >m.txt && git add m.txt && git commit -q -m m && git push -q origin main ) >/dev/null 2>&1; fi",
        marker = sh_quote(&moved_marker.to_string_lossy()),
        other = sh_quote(&h.other.to_string_lossy()),
    );
    h.set_coord_stub(&stub_body);

    let ev = h.ev_str();
    let first = h.landf(&["--evidence", &ev]);
    assert_eq!(first.status, 3, "expected exit 3: {}", first.combined);
    assert!(!locklog.exists());
    assert!(!h.claims().is_empty());
    assert!(h.lock_holder().is_empty());
    let state = read_json(&h.sdir.join("candidate.json"));
    assert_eq!(json_str(&state, "candidateSha"), cand);

    h.clear_coord_stub();
    let second = h.landf(&["--evidence", &ev]);
    assert_eq!(second.status, 3, "expected exit 3: {}", second.combined);
    assert!(!locklog.exists());

    let state2 = read_json(&h.sdir.join("candidate.json"));
    h.write_evidence(json_str(&state2, "candidateSha"), None, None);
    let third = h.landf(&["--evidence", &ev]);
    assert_eq!(third.status, 0, "expected exit 0: {}", third.combined);
    assert!(!locklog.exists());
}

#[test]
fn coordination_state_a_positively_rejected_push_resets_the_attempt_and_the_loser_rebuilds_on_the_winner()
 {
    let mut h = LandHarness::new();
    h.setup_managed();
    let cand = h.preparef();
    let raced_marker = h.work.path().join("raced");
    let stub_body = format!(
        "if [ \"$1\" = lock-verify ] && [ ! -e {marker} ]; then touch {marker}; ( cd {other} && git pull -q origin main && echo '- winner' >>.docs/status/progress.md && git commit -q -am winner && git push -q origin main ) >/dev/null 2>&1; fi",
        marker = sh_quote(&raced_marker.to_string_lossy()),
        other = sh_quote(&h.other.to_string_lossy()),
    );
    h.set_coord_stub(&stub_body);

    let ev = h.ev_str();
    let first = h.landf(&["--evidence", &ev]);
    assert_eq!(first.status, 3, "expected exit 3: {}", first.combined);
    let winner = h.remote_main();
    let state = read_json(&h.sdir.join("candidate.json"));
    assert_eq!(state.get("publishAttempt"), Some(&Value::Bool(false)));

    let second = h.landf(&["--evidence", &ev]);
    assert_eq!(second.status, 3, "expected exit 3: {}", second.combined);
    assert_eq!(h.remote_main(), winner);
    let state2 = read_json(&h.sdir.join("candidate.json"));
    let new_cand = json_str(&state2, "candidateSha").to_string();
    assert_ne!(new_cand, cand);

    h.write_evidence(&new_cand, None, None);
    let third = h.landf(&["--evidence", &ev]);
    assert_eq!(third.status, 0, "expected exit 0: {}", third.combined);

    let progress = git_must(&h.remote, &["show", "main:.docs/status/progress.md"]);
    assert!(progress.stdout.contains("- winner"));
    assert!(progress.stdout.contains("- slice-a"));
    assert!(h.claims().is_empty());
}

#[test]
fn coordination_state_an_unreadable_remote_after_a_failed_push_stays_uncertain_with_exit_10() {
    let mut h = LandHarness::new();
    h.setup_managed();
    let _cand = h.preparef();
    let real_git = real_git_path();
    let body = format!(
        "#!/bin/sh\ncase \" $* \" in *\" push \"*|*\" ls-remote \"*) exit 1 ;; esac\nexec {} \"$@\"\n",
        sh_quote(&real_git.to_string_lossy()),
    );
    let path_env = h.install_fake_git(&body);

    let ev = h.ev_str();
    let first = h.landf_env(&["--evidence", &ev], &[("PATH", Some(&path_env))]);
    assert_eq!(first.status, 10, "expected exit 10: {}", first.combined);
    let state = read_json(&h.sdir.join("candidate.json"));
    assert_eq!(state.get("publishAttempt"), Some(&Value::Bool(true)));

    let second = h.landf(&["--evidence", &ev]);
    assert_eq!(second.status, 10, "expected exit 10: {}", second.combined);
    let state2 = read_json(&h.sdir.join("candidate.json"));
    assert_eq!(state2.get("publishAttempt"), Some(&Value::Bool(true)));
    assert!(!h.claims().is_empty());
}

#[test]
fn coordination_state_a_failed_push_the_server_accepted_and_another_publisher_advanced_is_contained_not_repushed()
 {
    let mut h = LandHarness::new();
    h.setup_managed();
    let cand = h.preparef();
    let real_git = real_git_path();
    let ourpushes = h.work.path().join("ourpushes");
    let body = format!(
        "#!/bin/sh\ncase \" $* \" in *\" push \"*)\n    echo x >>{ourpushes}\n    {real_git} \"$@\" || exit 1\n    ( cd {other} && {real_git} pull -q origin main && echo c >c.txt && {real_git} add c.txt && {real_git} commit -q -m c && {real_git} push -q origin main ) >/dev/null 2>&1\n    exit 1 ;;\nesac\nexec {real_git} \"$@\"\n",
        ourpushes = sh_quote(&ourpushes.to_string_lossy()),
        real_git = sh_quote(&real_git.to_string_lossy()),
        other = sh_quote(&h.other.to_string_lossy()),
    );
    let path_env = h.install_fake_git(&body);

    let ev = h.ev_str();
    let out = h.landf_env(&["--evidence", &ev], &[("PATH", Some(&path_env))]);
    assert_eq!(out.status, 0, "expected exit 0: {}", out.combined);
    let push_count = fs::read_to_string(&ourpushes)
        .expect("read ourpushes")
        .lines()
        .count();
    assert_eq!(push_count, 1);

    git_must(&h.remote, &["merge-base", "--is-ancestor", &cand, "main"]);
    assert_ne!(h.remote_main(), cand);
    let receipt = read_json(&h.sdir.join("publication-receipt.json"));
    assert_eq!(json_str(&receipt, "verification"), "contained");
    assert!(h.claims().is_empty());
}

#[test]
fn coordination_state_offline_publication_keeps_main_claim_and_ready_to_publish_plan() {
    let mut h = LandHarness::new();
    h.setup_managed();
    let _cand = h.preparef();
    let before = rev_parse(&h.repo, "main");
    let rmain = h.remote_main();
    let remote_off = h.work.path().join("remote.git.off");

    fs::rename(&h.remote, &remote_off).expect("move remote offline");
    let ev = h.ev_str();
    let out = h.landf(&["--evidence", &ev]);
    fs::rename(&remote_off, &h.remote).expect("restore remote");

    assert_eq!(out.status, 10, "expected exit 10: {}", out.combined);
    assert_eq!(rev_parse(&h.repo, "main"), before);
    assert_eq!(h.remote_main(), rmain);
    assert!(!h.claims().is_empty());
    assert!(!h.sdir.join("publication-receipt.json").exists());

    let plan = git_must(
        &h.repo,
        &[
            "show",
            &format!("{}:.docs/slice-plans/slice-a.md", h.head_sha),
        ],
    );
    assert!(
        plan.stdout
            .lines()
            .any(|l| l.starts_with("Status: Ready to Publish"))
    );
}

#[test]
fn coordination_state_post_publication_cleanup_crash_recovers_without_a_second_push() {
    let mut h = LandHarness::new();
    h.setup_managed();
    h.install_count_hook();
    let cand = h.preparef();

    let crashed_marker = h.work.path().join("crashed");
    let stub_body = format!(
        "if [ \"$1\" = release-claim ] && [ ! -e {marker} ]; then touch {marker}; exit 10; fi",
        marker = sh_quote(&crashed_marker.to_string_lossy()),
    );
    h.set_coord_stub(&stub_body);

    let ev = h.ev_str();
    let first = h.landf(&["--evidence", &ev]);
    assert_eq!(first.status, 10, "expected exit 10: {}", first.combined);
    assert_eq!(h.pushes(), 1);
    assert!(!h.claims().is_empty());

    h.clear_coord_stub();
    let second = h.landf(&["--evidence", &ev]);
    assert_eq!(second.status, 0, "expected exit 0: {}", second.combined);
    assert_eq!(h.pushes(), 1);
    assert!(h.claims().is_empty());
    assert_eq!(h.remote_main(), cand);
}

#[test]
fn coordination_state_a_push_reported_successful_whose_remote_tip_is_not_the_candidate_is_not_contained()
 {
    let mut h = LandHarness::new();
    h.setup_managed();
    let _cand = h.preparef();
    let real_git = real_git_path();
    let body = format!(
        "#!/bin/sh\ncase \" $* \" in *\" push \"*)\n    {real_git} \"$@\" || exit 1\n    ( cd {other} && {real_git} pull -q origin main && echo c >c.txt && {real_git} add c.txt && {real_git} commit -q -m c && {real_git} push -q origin main ) >/dev/null 2>&1\n    exit 0 ;;\nesac\nexec {real_git} \"$@\"\n",
        real_git = sh_quote(&real_git.to_string_lossy()),
        other = sh_quote(&h.other.to_string_lossy()),
    );
    let path_env = h.install_fake_git(&body);

    let ev = h.ev_str();
    let out = h.landf_env(&["--evidence", &ev], &[("PATH", Some(&path_env))]);
    assert_eq!(out.status, 10, "expected exit 10: {}", out.combined);
    let state = read_json(&h.sdir.join("candidate.json"));
    assert_eq!(state.get("publishAttempt"), Some(&Value::Bool(true)));
    assert!(!h.sdir.join("publication-receipt.json").exists());
    assert!(!h.claims().is_empty());
}

// ---- ADR 0028 squash landing history & tree-bound proof ----------------------

#[test]
fn squash_multi_commit_slice_collapses_to_one_sole_parent_commit_with_tree_bound_receipt() {
    let mut h = LandHarness::new();
    h.setup_managed();
    git_must(&h.repo, &["checkout", "-q", "br-slice-a"]);
    common::write_file(&h.repo.join("extra1.txt"), "one\n");
    git_must(&h.repo, &["add", "extra1.txt"]);
    git_commit_as_test(&h.repo, &["commit", "-q", "-m", "extra commit 1"]);
    common::write_file(&h.repo.join("extra2.txt"), "two\n");
    git_must(&h.repo, &["add", "extra2.txt"]);
    git_commit_as_test(&h.repo, &["commit", "-q", "-m", "extra commit 2"]);
    h.head_sha = rev_parse(&h.repo, "HEAD");
    git_must(&h.repo, &["checkout", "-q", "main"]);
    h.gate = "test -f slice-a.txt && test -f extra1.txt && test -f extra2.txt".to_string();

    let base = h.remote_main();
    let cand = h.preparef();
    let ev = h.ev_str();
    let out = h.landf(&["--evidence", &ev]);
    assert_eq!(out.status, 0, "expected exit 0: {}", out.combined);

    let merges = git_must(
        &h.remote,
        &["rev-list", "--merges", &format!("{base}..main")],
    );
    assert_eq!(merges.stdout.lines().filter(|l| !l.is_empty()).count(), 0);
    assert_eq!(
        git_must(
            &h.remote,
            &["rev-list", "--count", &format!("{base}..main")]
        )
        .trimmed_stdout(),
        "1"
    );
    assert_eq!(
        git_must(&h.remote, &["rev-list", "--parents", "-n", "1", "main"]).trimmed_stdout(),
        format!("{cand} {base}")
    );
    assert_ne!(
        common::git(
            &h.remote,
            &["merge-base", "--is-ancestor", &h.head_sha, "main"],
        )
        .status,
        0
    );

    let tree = rev_parse(&h.remote, "main^{tree}");
    let state = read_json(&h.sdir.join("candidate.json"));
    assert_eq!(json_str(&state, "history"), "squash");
    assert_eq!(json_str(&state, "candidateTree"), tree);

    let manifest = read_json(&h.sdir.join("candidate-manifest.json"));
    assert_eq!(json_str(&manifest, "history"), "squash");
    assert_eq!(json_str(&manifest, "candidateTree"), tree);

    let receipt = read_json(&h.sdir.join("publication-receipt.json"));
    assert_eq!(json_str(&receipt, "history"), "squash");
    assert_eq!(json_str(&receipt, "candidateTree"), tree);
    assert_eq!(json_str(&receipt, "resultTree"), tree);
}

#[test]
fn granular_history_granular_preserves_merge_and_separate_finalize_commit() {
    let mut h = LandHarness::new();
    h.setup_managed();
    let base = h.remote_main();

    let cand_out = h.landf(&["--history", "granular", "--candidate-only"]);
    assert_eq!(cand_out.status, 0, "expected exit 0: {}", cand_out.combined);
    let cand = cand_out.trimmed_stdout().to_string();
    h.write_evidence(&cand, None, None);

    let ev = h.ev_str();
    let pub_out = h.landf(&["--history", "granular", "--evidence", &ev]);
    assert_eq!(pub_out.status, 0, "expected exit 0: {}", pub_out.combined);

    let merges = git_must(
        &h.remote,
        &["rev-list", "--merges", &format!("{base}..main")],
    );
    assert_eq!(merges.stdout.lines().filter(|l| !l.is_empty()).count(), 1);
    assert_eq!(
        git_must(
            &h.remote,
            &["rev-list", "--count", &format!("{base}..main")]
        )
        .trimmed_stdout(),
        "3"
    );
    assert_eq!(rev_parse(&h.remote, "main^^2"), h.head_sha);
    assert_eq!(
        git_must(&h.remote, &["log", "-1", "--format=%s", "main"]).trimmed_stdout(),
        "Finalize slice slice-a"
    );
    let receipt = read_json(&h.sdir.join("publication-receipt.json"));
    assert_eq!(json_str(&receipt, "history"), "granular");
}

#[test]
fn squash_message_sets_author_neutral_commit_message_invalidates_stale_candidate_on_change_and_rejects_ai_attribution_or_empty()
 {
    let h = LandHarness::new();
    let empty_msg = h.land(&["--candidate-only", "--message", ""]);
    assert_eq!(
        empty_msg.status, 1,
        "expected exit 1: {}",
        empty_msg.combined
    );

    let ai_msg = h.land(&[
        "--candidate-only",
        "--message",
        "Land slice-a\n\nCo-Authored-By: Claude <noreply@anthropic.com>",
    ]);
    assert_eq!(ai_msg.status, 1, "expected exit 1: {}", ai_msg.combined);

    let ok = h.land(&["--candidate-only", "--message", "Ship feature slice-a"]);
    assert_eq!(ok.status, 0, "expected exit 0: {}", ok.combined);
    let cand = ok.trimmed_stdout().to_string();
    assert_eq!(
        git_must(&h.repo, &["log", "-1", "--format=%s", &cand]).trimmed_stdout(),
        "Ship feature slice-a"
    );

    h.write_evidence(&cand, None, None);
    let ev = h.ev_str();
    let stale = h.land(&["--message", "Different message", "--evidence", &ev]);
    assert_eq!(stale.status, 3, "expected exit 3: {}", stale.combined);
    assert!(
        stale.stderr.contains("fresh review evidence"),
        "expected 'fresh review evidence' in stderr: {}",
        stale.stderr
    );
    let state = read_json(&h.sdir.join("candidate.json"));
    let new_cand = json_str(&state, "candidateSha").to_string();
    assert_ne!(new_cand, cand);

    h.write_evidence(&new_cand, None, None);
    let pub_out = h.land(&["--message", "Different message", "--evidence", &ev]);
    assert_eq!(pub_out.status, 0, "expected exit 0: {}", pub_out.combined);
    assert_eq!(
        git_must(&h.remote, &["log", "-1", "--format=%s", "main"]).trimmed_stdout(),
        "Different message"
    );
}

#[test]
fn history_validation_and_unsupported_modes_pr_per_slice_merge_queue_fail_closed_without_switching_modes()
 {
    let h = LandHarness::new();
    let before = h.remote_main();

    let bad_hist = h.land(&["--history", "bogus", "--candidate-only"]);
    assert_eq!(bad_hist.status, 1, "expected exit 1: {}", bad_hist.combined);

    for mode in ["pr-per-slice", "merge-queue"] {
        let out = h.land(&["--mode", mode, "--candidate-only"]);
        assert_eq!(
            out.status, 1,
            "expected exit 1 for --mode {mode}: {}",
            out.combined
        );
        assert!(
            out.stderr
                .contains("failing closed without switching modes"),
            "expected fail-closed message in stderr for {mode}: {}",
            out.stderr
        );
    }

    assert_eq!(h.remote_main(), before);
    assert!(!h.sdir.join("candidate.json").exists());
}

#[test]
fn verify_integrated_proves_squash_integration_via_receipt_and_checked_tree_without_slice_head_ancestry_and_fails_closed_on_drift()
 {
    let mut h = LandHarness::new();
    h.setup_managed();
    let base = h.remote_main();
    let cand = h.preparef();
    let ev = h.ev_str();
    let pub_out = h.landf(&["--evidence", &ev]);
    assert_eq!(pub_out.status, 0, "expected exit 0: {}", pub_out.combined);

    assert_ne!(
        common::git(
            &h.remote,
            &["merge-base", "--is-ancestor", &h.head_sha, "main"],
        )
        .status,
        0
    );

    let v1 = h.land(&["--verify-integrated"]);
    assert_eq!(v1.status, 0, "expected exit 0: {}", v1.combined);
    assert!(
        v1.trimmed_stdout()
            .starts_with(&format!("integrated {cand} ")),
        "unexpected verify output: {}",
        v1.stdout
    );

    h.other_push("later.txt");
    let v2 = h.land(&["--verify-integrated"]);
    assert_eq!(v2.status, 0, "expected exit 0: {}", v2.combined);
    assert!(
        v2.trimmed_stdout()
            .starts_with(&format!("integrated {cand} ")),
        "unexpected verify output: {}",
        v2.stdout
    );

    git_must(&h.repo, &["checkout", "-q", "br-slice-a"]);
    common::write_file(&h.repo.join("unlanded.txt"), "unlanded\n");
    git_must(&h.repo, &["add", "unlanded.txt"]);
    git_commit_as_test(&h.repo, &["commit", "-q", "-m", "unlanded work"]);
    let head_new = rev_parse(&h.repo, "HEAD");
    git_must(&h.repo, &["checkout", "-q", "main"]);
    let bad_head = h.land(&["--head", &head_new, "--verify-integrated"]);
    assert_eq!(bad_head.status, 1, "expected exit 1: {}", bad_head.combined);

    let receipt_path = h.sdir.join("publication-receipt.json");
    let receipt_bak = h.work.path().join("receipt.bak");
    fs::copy(&receipt_path, &receipt_bak).expect("backup receipt");

    let mut receipt = read_json(&receipt_bak);
    receipt
        .as_object_mut()
        .expect("receipt object")
        .insert("candidateTree".to_string(), Value::String("0".repeat(40)));
    common::write_file(&receipt_path, &format!("{receipt}\n"));
    let tree_drift = h.land(&["--verify-integrated"]);
    assert_eq!(
        tree_drift.status, 10,
        "expected exit 10: {}",
        tree_drift.combined
    );

    fs::copy(&receipt_bak, &receipt_path).expect("restore receipt");
    git_must(&h.remote, &["update-ref", "refs/heads/main", &base]);
    let missing_on_remote = h.land(&["--verify-integrated"]);
    assert_eq!(
        missing_on_remote.status, 10,
        "expected exit 10: {}",
        missing_on_remote.combined
    );

    fs::remove_file(&receipt_path).expect("remove receipt");
    let missing_receipt = h.land(&["--verify-integrated"]);
    assert_eq!(
        missing_receipt.status, 1,
        "expected exit 1: {}",
        missing_receipt.combined
    );
}

#[test]
fn squash_switching_history_invalidates_cached_candidate_evidence() {
    let h = LandHarness::new();
    let _cand = h.prepare();
    let ev = h.ev_str();
    let out = h.land(&["--history", "granular", "--evidence", &ev]);
    assert_eq!(out.status, 3, "expected exit 3: {}", out.combined);
    assert!(
        out.stderr.contains("fresh review evidence"),
        "expected 'fresh review evidence' in stderr: {}",
        out.stderr
    );
}

#[test]
fn squash_empty_slice_matching_base_fails_closed_without_creating_an_empty_commit() {
    let h = LandHarness::new();
    let empty_head = rev_parse(&h.repo, "main");
    let out = h.land(&["--head", &empty_head, "--candidate-only"]);
    assert_eq!(out.status, 1, "expected exit 1: {}", out.combined);
    assert!(
        out.stderr.contains("nothing to integrate"),
        "expected 'nothing to integrate' in stderr: {}",
        out.stderr
    );
    assert!(!h.sdir.join("candidate.json").exists());
}
