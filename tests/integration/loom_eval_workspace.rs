use crate::common;

use chrono::{DateTime, Local};
use loom::util::sha256_bytes;
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

const EW_SHIM: &str = "plugins/loom/bin/loom-eval-workspace";
const PINPATH: &str = "/usr/bin:/bin";
const FINDERS: [&str; 3] = [
    "review-correctness/v1",
    "review-tests/v1",
    "review-security/v1",
];
const PLAN_REL_DEFAULT: &str = ".docs/slice-plans/ci-baseline.md";
const ADR23_REL: &str = ".docs/ADR/0023-repository-self-hosting-bootstrap-transition.md";
const ADR23_ROOT_COMMIT: &str = "523cc0138fa671c194104d03523fed613ec6fe5b";
const ADR23_BLOB_SHA: &str = "ae4bdb4ae51093e6314e961ac0124622c20e3d20";

const BIND_ERR: &str =
    "verdict does not match the run, manifest, artifact, revisions or authority bindings";
const RERUN_ERR: &str = "verdict gate rerun reference does not match the latest attempt";

fn schemas_dir() -> PathBuf {
    common::repo_root().join("plugins/loom/schemas")
}

fn manifest_schema() -> PathBuf {
    schemas_dir().join("loom-eval-workspace-manifest-v1.schema.json")
}

fn gate_rerun_schema() -> PathBuf {
    schemas_dir().join("loom-eval-gate-rerun-v1.schema.json")
}

fn verdict_schema() -> PathBuf {
    schemas_dir().join("loom-eval-verdict-v1.schema.json")
}

fn assert_schema_valid(schema_path: &Path, doc: &Value, label: &str) {
    if let Err(errs) = common::validate_json_schema(schema_path, doc) {
        panic!(
            "{label}: JSON schema validation failed ({}):\n{}",
            schema_path.display(),
            errs.join("\n")
        );
    }
}

fn assert_parity(label: &str, shim: &common::CmdOutput, direct: &common::CmdOutput) {
    assert_eq!(
        shim.status, direct.status,
        "{label}: shim status {} != direct status {}\n--- shim ---\n{}\n--- direct ---\n{}",
        shim.status, direct.status, shim.combined, direct.combined
    );
    assert_eq!(
        shim.stdout, direct.stdout,
        "{label}: shim stdout != direct stdout"
    );
    assert_eq!(
        shim.stderr, direct.stderr,
        "{label}: shim stderr != direct stderr"
    );
}

fn pin_of(finder_id: &str) -> String {
    let filename = format!("{}.md", finder_id.replace('/', "-"));
    let p = common::repo_root()
        .join("plugins/loom/finders")
        .join(filename);
    common::sha256_file(&p)
}

fn canonical_json_compact(val: &Value) -> String {
    serde_json::to_string(val).expect("serialize canonical JSON")
}

fn canonical_json_sha256(val: &Value) -> String {
    let mut s = canonical_json_compact(val);
    s.push('\n');
    sha256_bytes(s.as_bytes())
}

fn read_json(path: &Path) -> Value {
    let raw = fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("failed to read JSON {}: {e}", path.display()));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("invalid JSON in {}: {e}", path.display()))
}

fn make_writable_recursive(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() {
        return;
    }
    if meta.is_dir() {
        let mut perms = meta.permissions();
        perms.set_mode(perms.mode() | 0o700);
        let _ = fs::set_permissions(path, perms);
        if let Ok(entries) = fs::read_dir(path) {
            for ent in entries.flatten() {
                make_writable_recursive(&ent.path());
            }
        }
    } else if meta.is_file() {
        let mut perms = meta.permissions();
        perms.set_mode(perms.mode() | 0o600);
        let _ = fs::set_permissions(path, perms);
    }
}

fn set_mode(path: &Path, mode: u32) {
    let mut perms = fs::symlink_metadata(path)
        .unwrap_or_else(|e| panic!("stat {} failed: {e}", path.display()))
        .permissions();
    perms.set_mode(mode);
    fs::set_permissions(path, perms)
        .unwrap_or_else(|e| panic!("chmod {mode:o} {} failed: {e}", path.display()));
}

fn mode_bits(path: &Path) -> u32 {
    fs::symlink_metadata(path)
        .unwrap_or_else(|e| panic!("stat {} failed: {e}", path.display()))
        .permissions()
        .mode()
        & 0o777
}

fn rm_run(path: &Path) {
    if fs::symlink_metadata(path).is_ok() {
        make_writable_recursive(path);
        fs::remove_dir_all(path)
            .unwrap_or_else(|e| panic!("failed to remove {}: {e}", path.display()));
    }
}

fn mkfifo(path: &Path) {
    let s = path.to_str().expect("UTF-8 fifo path");
    let out = common::run_cmd(Path::new("mkfifo"), &[s], None, &[], None);
    assert_eq!(out.status, 0, "mkfifo failed: {}", out.combined);
}

fn git_commit(repo: &Path, msg: &str) {
    let out = common::git_env(
        repo,
        &["commit", "-q", "-m", msg],
        &[
            ("GIT_AUTHOR_NAME", Some("Test")),
            ("GIT_AUTHOR_EMAIL", Some("test@example.com")),
            ("GIT_COMMITTER_NAME", Some("Test")),
            ("GIT_COMMITTER_EMAIL", Some("test@example.com")),
        ],
    );
    assert_eq!(out.status, 0, "git commit '{msg}' failed: {}", out.combined);
}

fn rev_parse(repo: &Path, rev: &str) -> String {
    let out = common::git(repo, &["rev-parse", rev]);
    assert_eq!(out.status, 0, "rev-parse {rev} failed: {}", out.combined);
    out.trimmed_stdout().to_string()
}

fn git_diff_bytes(repo: &Path, base: &str, head: &str) -> Vec<u8> {
    let repo_s = repo.to_string_lossy().into_owned();
    let out = Command::new("git")
        .args([
            "-C",
            &repo_s,
            "diff",
            "--binary",
            "--full-index",
            "-M",
            "-C",
            "--no-ext-diff",
            "--no-color",
            base,
            head,
        ])
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::null())
        .output()
        .expect("git diff failed to spawn");
    assert!(
        out.status.success(),
        "git diff {base}..{head} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn git_cat_file_blob(repo: &Path, spec: &str) -> Vec<u8> {
    let repo_s = repo.to_string_lossy().into_owned();
    let out = Command::new("git")
        .args(["-C", &repo_s, "cat-file", "blob", spec])
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::null())
        .output()
        .expect("git cat-file failed to spawn");
    assert!(
        out.status.success(),
        "git cat-file blob {spec} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn any_file_contains(root: &Path, needle: &str) -> bool {
    let Ok(meta) = fs::symlink_metadata(root) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return false;
    }
    if meta.is_file() {
        let bytes = fs::read(root).unwrap_or_default();
        return String::from_utf8_lossy(&bytes).contains(needle);
    }
    if meta.is_dir()
        && let Ok(entries) = fs::read_dir(root)
    {
        for ent in entries.flatten() {
            if any_file_contains(&ent.path(), needle) {
                return true;
            }
        }
    }
    false
}

fn collect_writable_entries(root: &Path, out: &mut Vec<PathBuf>) {
    let Ok(meta) = fs::symlink_metadata(root) else {
        return;
    };
    if meta.permissions().mode() & 0o222 != 0 {
        out.push(root.to_path_buf());
    }
    if !meta.file_type().is_symlink()
        && meta.is_dir()
        && let Ok(entries) = fs::read_dir(root)
    {
        for ent in entries.flatten() {
            collect_writable_entries(&ent.path(), out);
        }
    }
}

fn wait_for_file(path: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if path.exists() {
            return true;
        }
        thread::sleep(Duration::from_millis(50));
    }
    path.exists()
}

fn find_child_pgid(parent_pid: u32) -> Option<i32> {
    let out = Command::new("ps")
        .args(["-axo", "pid=,ppid=,pgid="])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let target = parent_pid.to_string();
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() >= 3
            && cols[1] == target
            && let Ok(pgid) = cols[2].parse::<i32>()
        {
            return Some(pgid);
        }
    }
    None
}

fn pgid_alive(pgid: i32) -> bool {
    Command::new("kill")
        .args(["-0", &format!("-{pgid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

struct ProcessGroupGuard {
    pgid: Option<i32>,
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        if let Some(pg) = self.pgid.take() {
            let _ = Command::new("kill")
                .args(["-KILL", &format!("-{pg}")])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

struct EvalHarness {
    work: common::TempDir,
    repo: PathBuf,
    tmp: PathBuf,
    home: PathBuf,
    out_parent: PathBuf,
    out: PathBuf,
    evidence: PathBuf,
    dep: PathBuf,
    base: String,
    head_sha: String,
    docs_sha: String,
    rrev: Option<PathBuf>,
    rfindings: Option<PathBuf>,
    plan_rel: String,
}

struct EwTemplate {
    tpl: common::InMemoryTemplate,
    base: String,
    head_sha: String,
    docs_sha: String,
}

impl EvalHarness {
    fn build_template() -> EwTemplate {
        let work = common::TempDir::new("tpl-loom-eval-ws");
        let root = work.path();
        let repo = root.join("repo");
        let tmp = root.join("tmp");
        let home = root.join("home");
        let out_parent = root.join("out");

        fs::create_dir_all(&repo).expect("mkdir repo");
        fs::create_dir_all(&tmp).expect("mkdir tmp");
        fs::create_dir_all(&home).expect("mkdir home");
        fs::create_dir_all(&out_parent).expect("mkdir out");
        set_mode(&tmp, 0o700);
        set_mode(&home, 0o700);

        let init = common::git(&repo, &["init", "-q", "-b", "main", "."]);
        assert_eq!(init.status, 0, "git init failed: {}", init.combined);
        for cfg in [
            ["config", "user.email", "test@example.com"],
            ["config", "user.name", "Test"],
            ["config", "commit.gpgsign", "false"],
        ] {
            let res = common::git(&repo, &cfg);
            assert_eq!(res.status, 0, "git {cfg:?} failed: {}", res.combined);
        }

        for dir in [
            "plugins/loom/.claude-plugin",
            ".docs/spec",
            ".docs/ADR",
            ".docs/status",
            ".docs/evaluations",
            ".claude",
            "transcripts",
            "scripts",
        ] {
            fs::create_dir_all(repo.join(dir)).expect("mkdir repo sub");
        }

        common::write_file(
            &repo.join("plugins/loom/.claude-plugin/plugin.json"),
            "{\"name\":\"loom\",\"version\":\"9.8.7\"}\n",
        );
        common::write_file(&repo.join(".docs/plan.md"), "plan v1\n");
        common::write_file(&repo.join(".docs/spec/s.md"), "spec\n");
        common::write_file(&repo.join(".docs/ADR/a.md"), "adr\n");
        common::write_file(&repo.join(".docs/rubric.md"), "rubric\n");
        common::write_file(&repo.join(".docs/status/progress.md"), "status history\n");
        common::write_file(
            &repo.join(".docs/evaluations/prior-eval.md"),
            "prior verdict\n",
        );
        common::write_file(
            &repo.join(".docs/evaluations/other-eval.md"),
            "unrelated evaluation CANARY-EVAL\n",
        );
        common::write_file(&repo.join(".env"), "SECRET=CANARY-CRED\n");
        common::write_file(
            &repo.join(".claude/session.json"),
            "{\"session\":\"CANARY-SESSION\"}\n",
        );
        common::write_file(&repo.join("transcripts/t.txt"), "CANARY-TRANSCRIPT\n");
        common::write_file(&repo.join("f.txt"), "a\nb\nc\n");
        common::write_file(&repo.join("old.txt"), "one\ntwo\nthree\nfour\nfive\n");
        common::write_file(&repo.join("mode.sh"), "#!/bin/sh\n");
        common::write_executable(
            &repo.join("scripts/gate"),
            r#"#!/bin/sh
# test gate: behaviour is selected by the pinned environment
echo "gate stdout"
echo "gate stderr" >&2
[ -z "${MARKER:-}" ] || : >"$MARKER"
echo x >written-beside-source.txt
echo x >"$HOME/home.txt"
echo x >"$TMPDIR/tmp.txt"
echo x >"$XDG_CACHE_HOME/cache.txt"
echo x >"$LOOM_EVAL_BUILD/build.txt"
[ -z "${DEP_CHECK:-}" ] || cat "$LOOM_EVAL_DEPS/dep.txt"
[ -z "${TOUCH_SOURCE:-}" ] || { chmod u+w "$TOUCH_SOURCE" "$(dirname "$TOUCH_SOURCE")" && echo tamper >>"$TOUCH_SOURCE"; }
[ -z "${TOUCH_REPO:-}" ] || echo tamper >"$TOUCH_REPO"
[ "${SLEEP:-0}" = 0 ] || sleep "$SLEEP"
exit "${GATE_EXIT:-0}"
"#,
        );

        let add1 = common::git(&repo, &["add", "-A"]);
        assert_eq!(add1.status, 0, "git add base failed: {}", add1.combined);
        git_commit(&repo, "base");
        let base = rev_parse(&repo, "HEAD");

        common::write_file(&repo.join("f.txt"), "a\nB\nc\nd\n");
        let mv = common::git(&repo, &["mv", "old.txt", "new.txt"]);
        assert_eq!(mv.status, 0, "git mv failed: {}", mv.combined);
        common::write_file(&repo.join("new.txt"), "one\ntwo\nTHREE\nfour\nfive\n");
        fs::write(repo.join("bin.dat"), b"\x00\x01\x02binary").expect("write bin.dat");
        set_mode(&repo.join("mode.sh"), 0o755);
        common::write_file(&repo.join(".docs/plan.md"), "plan v2\n");
        let add2 = common::git(&repo, &["add", "-A"]);
        assert_eq!(add2.status, 0, "git add head failed: {}", add2.combined);
        git_commit(&repo, "head");
        let head_sha = rev_parse(&repo, "HEAD");

        common::write_file(&repo.join(".docs/note.md"), "docs only\n");
        let add3 = common::git(&repo, &["add", "-A"]);
        assert_eq!(add3.status, 0, "git add docs failed: {}", add3.combined);
        git_commit(&repo, "docs");
        let docs_sha = rev_parse(&repo, "HEAD");

        let evidence = root.join("evidence.txt");
        let dep = root.join("dep.txt");
        common::write_file(&evidence, "gate green\n");
        common::write_file(&dep, "dependency payload\n");

        let tpl = common::InMemoryTemplate::capture(root);
        EwTemplate {
            tpl,
            base,
            head_sha,
            docs_sha,
        }
    }

    fn new() -> Self {
        static EW_TEMPLATE: OnceLock<EwTemplate> = OnceLock::new();
        let ewt = EW_TEMPLATE.get_or_init(Self::build_template);

        let work = common::TempDir::from_template("loom-eval-ws", &ewt.tpl);
        let root = work.path();

        let repo = root.join("repo");
        let tmp = root.join("tmp");
        let home = root.join("home");
        let out_parent = root.join("out");
        let out = out_parent.join("run1");
        let evidence = root.join("evidence.txt");
        let dep = root.join("dep.txt");

        Self {
            work,
            repo,
            tmp,
            home,
            out_parent,
            out,
            evidence,
            dep,
            base: ewt.base.clone(),
            head_sha: ewt.head_sha.clone(),
            docs_sha: ewt.docs_sha.clone(),
            rrev: None,
            rfindings: None,
            plan_rel: PLAN_REL_DEFAULT.to_string(),
        }
    }

    fn repo_s(&self) -> String {
        self.repo.to_string_lossy().into_owned()
    }

    fn out_s(&self) -> String {
        self.out.to_string_lossy().into_owned()
    }

    fn tmp_s(&self) -> String {
        self.tmp.to_string_lossy().into_owned()
    }

    fn home_s(&self) -> String {
        self.home.to_string_lossy().into_owned()
    }

    fn ew_with(
        &self,
        args: &[&str],
        cwd: Option<&Path>,
        extra_envs: &[(&str, Option<&str>)],
    ) -> common::CmdOutput {
        let tmp = self.tmp_s();
        let home = self.home_s();
        let shim_dir = common::repo_root()
            .join("plugins/loom/bin")
            .to_string_lossy()
            .into_owned();
        let bin_s = common::loom_bin().to_string_lossy().into_owned();
        let mut envs: Vec<(&str, Option<&str>)> = vec![
            ("TMPDIR", Some(tmp.as_str())),
            ("HOME", Some(home.as_str())),
            ("GIT_CONFIG_GLOBAL", Some("/dev/null")),
            ("GIT_CONFIG_SYSTEM", Some("/dev/null")),
            ("GIT_CONFIG_NOSYSTEM", Some("1")),
            ("LOOM_SHIM_DIR", Some(shim_dir.as_str())),
            ("LOOM_BIN", Some(bin_s.as_str())),
        ];
        envs.extend_from_slice(extra_envs);
        let mut full = Vec::with_capacity(args.len() + 1);
        full.push("eval-workspace");
        full.extend_from_slice(args);
        common::run_loom(&full, cwd, &envs, None)
    }

    fn ew(&self, args: &[&str]) -> common::CmdOutput {
        self.ew_with(args, None, &[])
    }

    fn ew_direct(
        &self,
        args: &[&str],
        cwd: Option<&Path>,
        extra_envs: &[(&str, Option<&str>)],
    ) -> common::CmdOutput {
        let tmp = self.tmp_s();
        let home = self.home_s();
        let mut envs: Vec<(&str, Option<&str>)> = vec![
            ("TMPDIR", Some(tmp.as_str())),
            ("HOME", Some(home.as_str())),
            ("GIT_CONFIG_GLOBAL", Some("/dev/null")),
            ("GIT_CONFIG_SYSTEM", Some("/dev/null")),
            ("GIT_CONFIG_NOSYSTEM", Some("1")),
        ];
        envs.extend_from_slice(extra_envs);
        let mut full = Vec::with_capacity(args.len() + 1);
        full.push("eval-workspace");
        full.extend_from_slice(args);
        common::run_loom(&full, cwd, &envs, None)
    }

    fn spawn_ew_gate_rerun(&self, out: &Path, log_path: &Path) -> Child {
        let script = common::repo_root().join(EW_SHIM);
        let bin = common::loom_bin();
        let out_s = out.to_string_lossy().into_owned();
        let repo_s = self.repo_s();
        let log_file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(log_path)
            .expect("open log file");
        let err_file = log_file.try_clone().expect("clone log file");
        Command::new(common::test_bash())
            .arg(&script)
            .args(["gate-rerun", &out_s, "--repo", &repo_s])
            .env("LOOM_BIN", &bin)
            .env("TMPDIR", &self.tmp)
            .env("HOME", &self.home)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(err_file))
            .spawn()
            .expect("spawn loom-eval-workspace gate-rerun")
    }

    fn rv(&self, args: &[&str]) -> common::CmdOutput {
        let tmp = self.tmp_s();
        let home = self.home_s();
        let shim_dir = common::repo_root()
            .join("plugins/loom/bin")
            .to_string_lossy()
            .into_owned();
        let bin_s = common::loom_bin().to_string_lossy().into_owned();
        let envs = [
            ("TMPDIR", Some(tmp.as_str())),
            ("HOME", Some(home.as_str())),
            ("GIT_CONFIG_GLOBAL", Some("/dev/null")),
            ("GIT_CONFIG_SYSTEM", Some("/dev/null")),
            ("GIT_CONFIG_NOSYSTEM", Some("1")),
            ("LOOM_SHIM_DIR", Some(shim_dir.as_str())),
            ("LOOM_BIN", Some(bin_s.as_str())),
        ];
        let mut full = Vec::with_capacity(args.len() + 1);
        full.push("review");
        full.extend_from_slice(args);
        common::run_loom(&full, None, &envs, None)
    }

    fn prep_plan(&self, extra: &[&str]) -> common::CmdOutput {
        let repo_s = self.repo_s();
        let out_s = self.out_s();
        let mut args = vec![
            "prepare",
            "--repo",
            &repo_s,
            "--type",
            "plan",
            "--head",
            &self.head_sha,
            "--artifact",
            ".docs/plan.md",
            "--authority",
            ".docs/spec/s.md",
            "--authority",
            ".docs/ADR/a.md",
            "--rubric",
            ".docs/rubric.md",
            "--evidence-sha",
            &self.head_sha,
            "--out",
            &out_s,
        ];
        args.extend_from_slice(extra);
        self.ew(&args)
    }

    fn code_args(&self, head: &str, base: &str) -> Vec<String> {
        vec![
            "--repo".to_string(),
            self.repo_s(),
            "--type".to_string(),
            "code".to_string(),
            "--head".to_string(),
            head.to_string(),
            "--base".to_string(),
            base.to_string(),
            "--artifact".to_string(),
            ".docs/plan.md".to_string(),
            "--authority".to_string(),
            ".docs/spec/s.md".to_string(),
            "--gate-evidence".to_string(),
            self.evidence.to_string_lossy().into_owned(),
            "--gate-arg".to_string(),
            "scripts/gate".to_string(),
            "--gate-env".to_string(),
            format!("PATH={PINPATH}"),
            "--out".to_string(),
            self.out_s(),
        ]
    }

    fn prep_with_code_args(&self, base_args: &[String], extra: &[&str]) -> common::CmdOutput {
        let mut args = Vec::with_capacity(1 + base_args.len() + extra.len());
        args.push("prepare");
        for a in base_args {
            args.push(a.as_str());
        }
        args.extend_from_slice(extra);
        self.ew(&args)
    }

    fn prep_docs_code(&self, extra: &[&str]) -> common::CmdOutput {
        let base_args = self.code_args(&self.docs_sha, &self.head_sha);
        let mut full = Vec::with_capacity(extra.len() + 1);
        full.push("--docs-only");
        full.extend_from_slice(extra);
        self.prep_with_code_args(&base_args, &full)
    }

    fn prep_run(&self, extra: &[&str]) -> common::CmdOutput {
        let out = self.prep_docs_code(extra);
        assert_eq!(out.status, 0, "prep_run failed: {}", out.combined);
        out
    }

    fn mk_review_run(&mut self) {
        let co = common::git(&self.repo, &["checkout", "-q", &self.head_sha]);
        assert_eq!(co.status, 0, "checkout head_sha failed: {}", co.combined);
        let repo_s = self.repo_s();
        let plan_s = self
            .repo
            .join(".docs/plan.md")
            .to_string_lossy()
            .into_owned();
        let spec_s = self
            .repo
            .join(".docs/spec/s.md")
            .to_string_lossy()
            .into_owned();
        let adr_s = self
            .repo
            .join(".docs/ADR/a.md")
            .to_string_lossy()
            .into_owned();
        let ev_s = self.evidence.to_string_lossy().into_owned();
        let rv_dir = self.out_parent.join("rv");
        let rv_s = rv_dir.to_string_lossy().into_owned();

        let ph_args: Vec<String> = FINDERS
            .iter()
            .map(|id| format!("{id}={}", pin_of(id)))
            .collect();
        let mut args = vec![
            "prepare",
            "--repo",
            &repo_s,
            "--slice",
            "demo",
            "--base",
            &self.base,
            "--head",
            &self.head_sha,
            "--plan",
            &plan_s,
            "--spec",
            &spec_s,
            "--adr",
            &adr_s,
            "--gate-evidence",
            &ev_s,
            "--run-dir",
            &rv_s,
        ];
        for ph in &ph_args {
            args.push("--prompt-hash");
            args.push(ph.as_str());
        }
        let prep = self.rv(&args);
        assert_eq!(prep.status, 0, "rv prepare failed: {}", prep.combined);

        let m = read_json(&rv_dir.join("manifest.json"));
        for id in FINDERS {
            let fe = m["finders"]
                .as_array()
                .expect("manifest finders array")
                .iter()
                .find(|f| f["id"].as_str() == Some(id))
                .expect("finder entry");
            let doc = json!({
                "protocol": m["protocol"],
                "run_id": m["run_id"],
                "manifest_sha256": m["manifest_sha256"],
                "finder": {
                    "id": id,
                    "prompt_version": fe["prompt"]["version"],
                    "prompt_sha256": fe["prompt"]["sha256"],
                },
                "base_sha": m["base_sha"],
                "head_sha": m["head_sha"],
                "diff_sha256": m["diff_sha256"],
                "status": "ran-clean",
                "findings": [],
                "provenance": {
                    "adapter": fe["adapter"],
                    "model_profile": fe["model_profile"],
                    "started_at": "2026-01-01T00:00:00Z",
                    "finished_at": "2026-01-01T00:01:00Z",
                    "truncated": false,
                    "exit_status": 0,
                }
            });
            let rfile = rv_dir
                .join("results")
                .join(format!("{}.json", id.replace('/', "__")));
            common::write_file(&rfile, &format!("{}\n", canonical_json_compact(&doc)));
        }

        let co_main = common::git(&self.repo, &["checkout", "-q", "main"]);
        assert_eq!(
            co_main.status, 0,
            "checkout main failed: {}",
            co_main.combined
        );
        self.rrev = Some(rv_dir);
    }

    fn assemble_review(&mut self) {
        self.mk_review_run();
        let co = common::git(&self.repo, &["checkout", "-q", &self.head_sha]);
        assert_eq!(co.status, 0, "checkout head_sha failed: {}", co.combined);

        let rv_dir = self.rrev.as_ref().expect("rrev set").clone();
        let rv_s = rv_dir.to_string_lossy().into_owned();
        let repo_s = self.repo_s();
        let findings_path = self.out_parent.join("review-findings.md");
        let findings_s = findings_path.to_string_lossy().into_owned();
        let asm = self.rv(&["assemble", &rv_s, "--repo", &repo_s, "--out", &findings_s]);
        assert_eq!(asm.status, 0, "rv assemble failed: {}", asm.combined);

        let co_main = common::git(&self.repo, &["checkout", "-q", "main"]);
        assert_eq!(
            co_main.status, 0,
            "checkout main failed: {}",
            co_main.combined
        );
        self.rfindings = Some(findings_path);
    }

    fn prep_code_review(&mut self, extra: &[&str]) -> common::CmdOutput {
        self.assemble_review();
        let rv_s = self
            .rrev
            .as_ref()
            .expect("rrev set")
            .to_string_lossy()
            .into_owned();
        let base_args = self.code_args(&self.head_sha, &self.base);
        let mut args = vec!["--review-run", rv_s.as_str()];
        args.extend_from_slice(extra);
        self.prep_with_code_args(&base_args, &args)
    }

    fn edit_manifest(&self, mutate: impl FnOnce(&mut Value)) {
        let mpath = self.out.join("manifest.json");
        set_mode(&mpath, 0o644);
        let mut val = read_json(&mpath);
        mutate(&mut val);
        if let Some(obj) = val.as_object_mut() {
            obj.remove("manifest_sha256");
        }
        let h = canonical_json_sha256(&val);
        if let Some(obj) = val.as_object_mut() {
            obj.insert("manifest_sha256".to_string(), json!(h));
        }
        fs::write(&mpath, format!("{}\n", canonical_json_compact(&val)))
            .expect("write edited manifest.json");
    }

    fn verify(&self) -> common::CmdOutput {
        let out_s = self.out_s();
        let repo_s = self.repo_s();
        self.ew(&["verify", &out_s, "--repo", &repo_s])
    }

    fn status(&self, extra: &[&str]) -> common::CmdOutput {
        let out_s = self.out_s();
        let repo_s = self.repo_s();
        let mut args = vec!["status", &out_s, "--repo", &repo_s];
        args.extend_from_slice(extra);
        self.ew(&args)
    }

    fn gr(&self) -> common::CmdOutput {
        self.gr_env(&[])
    }

    fn gr_env(&self, extra_envs: &[(&str, Option<&str>)]) -> common::CmdOutput {
        let out_s = self.out_s();
        let repo_s = self.repo_s();
        self.ew_with(&["gate-rerun", &out_s, "--repo", &repo_s], None, extra_envs)
    }

    fn att(&self, seq: usize) -> PathBuf {
        self.out.join("reruns").join(format!("attempt-{seq}"))
    }

    fn ev(&self, seq: usize) -> Value {
        read_json(&self.att(seq).join("gate-rerun.json"))
    }

    fn no_exec(&self) {
        let scratch = self.out.join("scratch");
        let count = fs::read_dir(&scratch)
            .unwrap_or_else(|e| panic!("read_dir {} failed: {e}", scratch.display()))
            .count();
        assert_eq!(count, 0, "expected empty scratch dir {}", scratch.display());
    }

    fn no_partial(&self) {
        if let Ok(entries) = fs::read_dir(&self.out_parent) {
            for ent in entries.flatten() {
                let name = ent.file_name().to_string_lossy().into_owned();
                assert!(
                    !name.starts_with(".tmp-"),
                    "unexpected partial temp entry: {}",
                    ent.path().display()
                );
            }
        }
        assert!(
            fs::symlink_metadata(&self.out).is_err(),
            "expected no run at {}",
            self.out.display()
        );
    }

    fn repo_hash(&self) -> String {
        let out = common::git(
            &self.repo,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        );
        assert_eq!(out.status, 0, "git-common-dir failed: {}", out.combined);
        let common_dir = out.trimmed_stdout();
        sha256_bytes(common_dir.as_bytes())[..16].to_string()
    }

    fn mk_captures(&self, fresh_until: &str) -> PathBuf {
        let cap_dir = self.work.path().join("cap");
        fs::create_dir_all(&cap_dir).expect("mkdir cap");
        let page = cap_dir.join("page1.txt");
        common::write_file(&page, "captured page\n");
        let sha = common::sha256_file(&page);
        let index = cap_dir.join("index.json");
        let doc = json!([{
            "locator": "https://example.test/page",
            "file": "page1.txt",
            "retrieved_at": "2020-01-01T00:00:00Z",
            "fresh_until": fresh_until,
            "status": 200,
            "content_type": "text/html",
            "tool": "fetcher/1",
            "sha256": sha,
        }]);
        common::write_file(&index, &format!("{}\n", canonical_json_compact(&doc)));
        index
    }

    fn mk_tool(&self, name: &str, version_line: &str) -> PathBuf {
        let tools_dir = self.work.path().join("tools");
        fs::create_dir_all(&tools_dir).expect("mkdir tools");
        let tool = tools_dir.join(name);
        common::write_executable(&tool, &format!("#!/bin/sh\necho \"{version_line}\"\n"));
        tools_dir
    }

    fn excluded_commit(&self, rel: &str) -> String {
        common::write_file(&self.repo.join(rel), "changed CANARY-DIFF\n");
        let add = common::git(&self.repo, &["add", "-A"]);
        assert_eq!(add.status, 0, "git add failed: {}", add.combined);
        git_commit(&self.repo, "excluded");
        rev_parse(&self.repo, "HEAD")
    }

    fn rec_commit(&self, rel: &str, content: &str) {
        fs::create_dir_all(self.repo.join(".docs/ADR")).expect("mkdir .docs/ADR");
        fs::create_dir_all(self.repo.join(".git/loom")).expect("mkdir .git/loom");
        let real_common = common::git(
            &common::repo_root(),
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        );
        assert_eq!(
            real_common.status, 0,
            "real git-common-dir failed: {}",
            real_common.combined
        );
        let alt_path = self.repo.join(".git/objects/info/alternates");
        common::write_file(
            &alt_path,
            &format!("{}/objects\n", real_common.trimmed_stdout()),
        );

        let adr23_path = self.repo.join(ADR23_REL);
        if fs::symlink_metadata(&adr23_path).is_err() {
            let blob = git_cat_file_blob(&self.repo, ADR23_BLOB_SHA);
            if let Some(p) = adr23_path.parent() {
                fs::create_dir_all(p).expect("mkdir adr parent");
            }
            fs::write(&adr23_path, blob).expect("write ADR 0023 blob");
        }
        let phase_path = self.repo.join(".git/loom/bootstrap-phase");
        if fs::symlink_metadata(&phase_path).is_err() {
            common::write_file(&phase_path, "active\n");
        }

        common::write_file(&self.repo.join(rel), &format!("{content}\n"));
        let add = common::git(&self.repo, &["add", "-A"]);
        assert_eq!(add.status, 0, "git add failed: {}", add.combined);

        let is_anc = common::git(
            &self.repo,
            &["merge-base", "--is-ancestor", ADR23_ROOT_COMMIT, "HEAD"],
        );
        if is_anc.status == 0 {
            git_commit(&self.repo, rel);
        } else {
            let head_check = common::git(&self.repo, &["rev-parse", "-q", "--verify", "HEAD"]);
            let tree = common::git(&self.repo, &["write-tree"]);
            assert_eq!(tree.status, 0, "git write-tree failed: {}", tree.combined);
            let tree_sha = tree.trimmed_stdout();
            let mut args = vec!["commit-tree", tree_sha];
            let head_oid = head_check.trimmed_stdout().to_string();
            if head_check.status == 0 {
                args.push("-p");
                args.push(&head_oid);
            }
            args.extend(["-p", ADR23_ROOT_COMMIT, "-m", rel]);
            let ct = common::git_env(
                &self.repo,
                &args,
                &[
                    ("GIT_AUTHOR_NAME", Some("Test")),
                    ("GIT_AUTHOR_EMAIL", Some("test@example.com")),
                    ("GIT_COMMITTER_NAME", Some("Test")),
                    ("GIT_COMMITTER_EMAIL", Some("test@example.com")),
                ],
            );
            assert_eq!(ct.status, 0, "git commit-tree failed: {}", ct.combined);
            let commit_sha = ct.trimmed_stdout();
            let upd = common::git(&self.repo, &["update-ref", "HEAD", commit_sha]);
            assert_eq!(upd.status, 0, "git update-ref failed: {}", upd.combined);
        }
    }

    fn rec_head(&self) -> String {
        rev_parse(&self.repo, "HEAD")
    }

    fn art_status(&self, rel: Option<&str>) -> String {
        let path = self.repo.join(rel.unwrap_or(&self.plan_rel));
        let text = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        text.lines()
            .find_map(|l| l.strip_prefix("Status: "))
            .unwrap_or("")
            .to_string()
    }

    fn rec_plan(&self, st: &str, extra: &[&str]) {
        self.rec_commit(
            &self.plan_rel,
            &format!("# Demo\n\nStatus: {st}\n\n## Content\n"),
        );
        let repo_s = self.repo_s();
        let head = self.rec_head();
        let out_s = self.out_s();
        let mut args = vec![
            "prepare",
            "--repo",
            &repo_s,
            "--type",
            "plan",
            "--head",
            &head,
            "--artifact",
            &self.plan_rel,
            "--authority",
            ".docs/spec/s.md",
            "--out",
            &out_s,
        ];
        args.extend_from_slice(extra);
        let res = self.ew(&args);
        assert_eq!(res.status, 0, "rec_plan prepare failed: {}", res.combined);
    }

    fn rec_code(&self, gate_args: &[&str]) {
        self.rec_commit(
            &self.plan_rel,
            "# Demo\n\nStatus: In Progress\n\n## Content\n",
        );
        let base = self.rec_head();
        self.rec_commit(
            &self.plan_rel,
            "# Demo\n\nStatus: Implemented\n\n## Content\n",
        );
        let head = self.rec_head();
        let repo_s = self.repo_s();
        let ev_s = self.evidence.to_string_lossy().into_owned();
        let path_env = format!("PATH={PINPATH}");
        let out_s = self.out_s();
        let mut args = vec![
            "prepare",
            "--repo",
            &repo_s,
            "--type",
            "code",
            "--head",
            &head,
            "--base",
            &base,
            "--artifact",
            &self.plan_rel,
            "--authority",
            ".docs/spec/s.md",
            "--docs-only",
            "--gate-evidence",
            &ev_s,
            "--gate-env",
            &path_env,
        ];
        if gate_args.is_empty() {
            args.extend(["--gate-arg", "/usr/bin/true"]);
        } else {
            args.extend_from_slice(gate_args);
        }
        args.extend(["--out", &out_s]);
        let prep = self.ew(&args);
        assert_eq!(prep.status, 0, "CODE PREP FAILED: {}", prep.combined);
        let _ = self.ew(&["gate-rerun", &out_s, "--repo", &repo_s]);
    }

    fn mk_verdict(&self) {
        self.mk_verdict_with(|_| {});
    }

    fn mk_verdict_with(&self, mutate: impl FnOnce(&mut Value)) {
        let m = read_json(&self.out.join("manifest.json"));
        let rtype = m["evaluation_type"].as_str().expect("evaluation_type");
        let run_id = m["run_id"].as_str().expect("run_id");
        let m_sha = m["manifest_sha256"].as_str().expect("manifest_sha256");
        let h_sha = m["head_sha"].as_str().expect("head_sha");
        let b_sha = m.get("base_sha").and_then(|v| v.as_str());

        let files = m["files"].as_array().expect("manifest files");
        let art = files
            .iter()
            .find(|f| f["role"].as_str() == Some("artifact"))
            .and_then(|f| f["path"].as_str())
            .and_then(|p| p.strip_prefix("inputs/artifact/"))
            .expect("manifest artifact");
        let auth: Vec<&str> = files
            .iter()
            .filter(|f| f["role"].as_str() == Some("authority"))
            .filter_map(|f| {
                f["path"]
                    .as_str()
                    .and_then(|p| p.strip_prefix("inputs/authority/"))
            })
            .collect();

        let mut verdict = json!({
            "protocol": "loom-eval-verdict/v1",
            "run_id": run_id,
            "manifest_sha256": m_sha,
            "evaluation_type": rtype,
            "artifact": art,
            "head_sha": h_sha,
            "verdict": "PASS",
            "round": 0,
            "title": "Demo Review",
            "authority": auth,
            "findings": [],
            "required_changes": [],
            "notes": ["all checks passed"],
        });

        if let Some(b) = b_sha {
            verdict["base_sha"] = json!(b);
        }

        if rtype == "code" {
            let mut max_seq: usize = 0;
            let reruns = self.out.join("reruns");
            if let Ok(entries) = fs::read_dir(&reruns) {
                for ent in entries.flatten() {
                    let name = ent.file_name().to_string_lossy().into_owned();
                    if let Some(num_s) = name.strip_prefix("attempt-")
                        && let Ok(num) = num_s.parse::<usize>()
                        && num > max_seq
                    {
                        max_seq = num;
                    }
                }
            }
            assert!(max_seq > 0, "expected rerun attempt dir");
            let ev_path = self.att(max_seq).join("gate-rerun.json");
            let ev_sha = common::sha256_file(&ev_path);
            let ev_val = read_json(&ev_path);
            let ev_res = ev_val["result"].as_str().expect("rerun result");
            verdict["rerun_attempt"] = json!({
                "seq": max_seq,
                "result": ev_res,
                "evidence_sha256": ev_sha,
            });
            verdict["local_review"] = json!([{
                "finding_id": "COR-1",
                "disposition": "resolved",
                "rationale": "verified",
            }]);
        }

        mutate(&mut verdict);
        common::write_file(
            &self.out.join("output/verdict.json"),
            &format!("{}\n", canonical_json_compact(&verdict)),
        );
    }

    fn neg_plan(&self, expected_err: &str, mutate: impl FnOnce(&mut Value)) {
        self.rec_plan("Plan Review", &[]);
        self.mk_verdict_with(mutate);
        let out_s = self.out_s();
        let repo_s = self.repo_s();
        let res = self.ew(&["record", &out_s, "--repo", &repo_s]);
        assert_eq!(res.status, 2, "expected exit 2: {}", res.combined);
        assert!(
            res.combined.contains(expected_err),
            "expected '{expected_err}' in output: {}",
            res.combined
        );
        assert_eq!(self.art_status(None), "Plan Review");
        assert!(
            !self
                .repo
                .join(".docs/evaluations/ci-baseline-plan-eval.md")
                .exists()
        );
    }

    fn neg_code(&self, expected_err: &str, mutate: impl FnOnce(&mut Value)) {
        self.rec_code(&[]);
        self.mk_verdict_with(mutate);
        let out_s = self.out_s();
        let repo_s = self.repo_s();
        let res = self.ew(&["record", &out_s, "--repo", &repo_s]);
        assert_eq!(res.status, 2, "expected exit 2: {}", res.combined);
        assert!(
            res.combined.contains(expected_err),
            "expected '{expected_err}' in output: {}",
            res.combined
        );
        assert_eq!(self.art_status(None), "Implemented");
        assert!(
            !self
                .repo
                .join(".docs/evaluations/ci-baseline-eval.md")
                .exists()
        );
    }
}

// ---------------------------------------------------------------- plan runs

#[test]
fn plan_exports_exact_objects_canonical_schema_valid_manifest_exclusions_and_permissions() {
    let h = EvalHarness::new();
    let prep = h.prep_plan(&[]);
    assert_eq!(prep.status, 0, "prep_plan failed: {}", prep.combined);
    assert_eq!(prep.trimmed_stdout(), h.out_s());

    let mpath = h.out.join("manifest.json");
    let raw = fs::read_to_string(&mpath).expect("read manifest.json");
    let m: Value = serde_json::from_str(&raw).expect("parse manifest.json");
    assert_eq!(
        format!("{}\n", canonical_json_compact(&m)),
        raw,
        "manifest must be canonical sorted compact JSON"
    );
    assert_eq!(m["protocol"].as_str(), Some("loom-eval-workspace/v1"));
    assert_eq!(m["evaluation_type"].as_str(), Some("plan"));
    assert_eq!(m["head_sha"].as_str(), Some(h.head_sha.as_str()));
    assert_eq!(
        m["head_tree"].as_str(),
        Some(rev_parse(&h.repo, &format!("{}^{{tree}}", h.head_sha)).as_str())
    );
    assert_eq!(m["evidence_sha"].as_str(), Some(h.head_sha.as_str()));

    let mut stripped = m.clone();
    stripped
        .as_object_mut()
        .expect("manifest obj")
        .remove("manifest_sha256");
    assert_eq!(
        Some(canonical_json_sha256(&stripped).as_str()),
        m["manifest_sha256"].as_str()
    );
    assert_schema_valid(&manifest_schema(), &m, "plan manifest");

    // exact object content, not the live checkout
    assert_eq!(
        fs::read_to_string(h.out.join("inputs/artifact/.docs/plan.md")).expect("read artifact"),
        "plan v2\n"
    );
    assert_eq!(
        fs::read(h.out.join("source/f.txt")).expect("read source/f.txt"),
        git_cat_file_blob(&h.repo, &format!("{}:f.txt", h.head_sha))
    );
    assert_ne!(
        mode_bits(&h.out.join("source/mode.sh")) & 0o111,
        0,
        "mode.sh must remain executable"
    );

    // sanitized: policy exclusions recorded, canaries and history absent
    let mut reasons: Vec<&str> = m["exclusions"]
        .as_array()
        .expect("exclusions array")
        .iter()
        .filter_map(|e| e["reason"].as_str())
        .collect();
    reasons.sort();
    assert_eq!(
        reasons,
        vec![
            "credentials",
            "prior-evaluation",
            "prior-evaluation",
            "session-store",
            "status-history",
            "transcript",
        ]
    );
    assert!(!h.out.join("source/.git").exists());
    assert!(!h.out.join("source/.env").exists());
    assert!(!h.out.join("source/.docs/status").exists());
    assert!(!any_file_contains(&h.out.join("source"), "CANARY"));
    assert!(!any_file_contains(&h.out.join("inputs"), "CANARY"));
    for needle in ["Test <test@example.com>", "test@example.com"] {
        assert!(!any_file_contains(&h.out.join("source"), needle));
        assert!(!any_file_contains(&h.out.join("inputs"), needle));
        assert!(!any_file_contains(&mpath, needle));
    }

    // permissions: private root, read-only judgment inputs, private writable output/scratch
    assert_eq!(mode_bits(&h.out), 0o700);
    let mut writable = Vec::new();
    collect_writable_entries(&h.out.join("source"), &mut writable);
    collect_writable_entries(&h.out.join("inputs"), &mut writable);
    assert!(
        writable.is_empty(),
        "unexpected writable immutable paths: {writable:?}"
    );
    for d in ["output", "scratch"] {
        let dir = h.out.join(d);
        assert_eq!(mode_bits(&dir), 0o700);
        common::write_file(&dir.join("probe"), "");
    }

    // normalized filesystem metadata
    let mtime = fs::metadata(h.out.join("source/f.txt"))
        .expect("stat f.txt")
        .modified()
        .expect("mtime");
    let year = DateTime::<Local>::from(mtime).format("%Y").to_string();
    assert_eq!(year, "2000");

    let v = h.verify();
    assert_eq!(v.status, 0, "verify failed: {}", v.combined);
    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let v_direct = h.ew_direct(&["verify", &out_s, "--repo", &repo_s], None, &[]);
    assert_parity("plan verify", &v, &v_direct);

    let st = h.status(&[]);
    assert_eq!(st.status, 0, "status failed: {}", st.combined);
    assert_eq!(st.trimmed_stdout(), "status: prepared");
    let st_direct = h.ew_direct(&["status", &out_s, "--repo", &repo_s], None, &[]);
    assert_parity("plan status", &st, &st_direct);
}

#[test]
fn plan_without_an_evidence_snapshot_has_empty_source_directory() {
    let h = EvalHarness::new();
    let repo_s = h.repo_s();
    let out_s = h.out_s();
    let prep = h.ew(&[
        "prepare",
        "--repo",
        &repo_s,
        "--type",
        "plan",
        "--head",
        &h.head_sha,
        "--artifact",
        ".docs/plan.md",
        "--out",
        &out_s,
    ]);
    assert_eq!(prep.status, 0, "prepare failed: {}", prep.combined);
    assert_eq!(
        fs::read_dir(h.out.join("source"))
            .expect("read_dir source")
            .count(),
        0
    );
    let m = read_json(&h.out.join("manifest.json"));
    assert_eq!(m["source_export"]["file_count"].as_i64(), Some(0));
    let v = h.verify();
    assert_eq!(v.status, 0, "verify failed: {}", v.combined);
}

#[test]
fn plan_evidence_snapshot_is_complete_tree_at_declared_evidence_sha() {
    let h = EvalHarness::new();
    let _ = h.prep_plan(&["--run-id", "run1"]);
    rm_run(&h.out);

    let repo_s = h.repo_s();
    let out_s = h.out_s();
    let prep = h.ew(&[
        "prepare",
        "--repo",
        &repo_s,
        "--type",
        "plan",
        "--head",
        &h.head_sha,
        "--artifact",
        ".docs/plan.md",
        "--evidence-sha",
        &h.base,
        "--out",
        &out_s,
    ]);
    assert_eq!(prep.status, 0, "prepare failed: {}", prep.combined);
    assert_eq!(
        fs::read_to_string(h.out.join("source/f.txt")).expect("read f.txt"),
        "a\nb\nc\n"
    );
    assert!(h.out.join("source/old.txt").exists());
    assert!(!h.out.join("source/new.txt").exists());
    let m = read_json(&h.out.join("manifest.json"));
    assert_eq!(
        m["evidence_tree"].as_str(),
        Some(rev_parse(&h.repo, &format!("{}^{{tree}}", h.base)).as_str())
    );

    rm_run(&h.out);
    let missing = h.ew(&[
        "prepare",
        "--repo",
        &repo_s,
        "--type",
        "plan",
        "--head",
        &h.head_sha,
        "--artifact",
        ".docs/plan.md",
        "--evidence-sha",
        "0123456789012345678901234567890123456789",
        "--out",
        &out_s,
    ]);
    assert_eq!(missing.status, 4, "expected status 4: {}", missing.combined);
    h.no_partial();
}

#[test]
fn plan_default_root_is_private_0700_directory_outside_repository() {
    let h = EvalHarness::new();
    let repo_s = h.repo_s();
    let prep = h.ew(&[
        "prepare",
        "--repo",
        &repo_s,
        "--type",
        "plan",
        "--head",
        &h.head_sha,
        "--artifact",
        ".docs/plan.md",
        "--run-id",
        "dflt",
    ]);
    assert_eq!(prep.status, 0, "prepare failed: {}", prep.combined);

    let root_dir = h.tmp.join(format!("loom-eval-{}", h.repo_hash()));
    let expected_run_dir = root_dir.join("dflt");
    assert_eq!(prep.trimmed_stdout(), expected_run_dir.to_string_lossy());
    assert_eq!(mode_bits(&root_dir), 0o700);
    assert_eq!(mode_bits(&expected_run_dir), 0o700);

    let st = h.ew(&["status", "dflt", "--repo", &repo_s]);
    assert_eq!(st.status, 0, "status dflt failed: {}", st.combined);
    let st_direct = h.ew_direct(&["status", "dflt", "--repo", &repo_s], None, &[]);
    assert_parity("status dflt", &st, &st_direct);

    // a default root that would land inside the repository is rejected
    let inside_tmp = h.repo.join("tmp-inside");
    fs::create_dir_all(&inside_tmp).expect("mkdir tmp-inside");
    set_mode(&inside_tmp, 0o700);
    let inside_s = inside_tmp.to_string_lossy().into_owned();
    let inside = h.ew_with(
        &[
            "prepare",
            "--repo",
            &repo_s,
            "--type",
            "plan",
            "--head",
            &h.head_sha,
            "--artifact",
            ".docs/plan.md",
            "--run-id",
            "inside",
        ],
        None,
        &[("TMPDIR", Some(&inside_s))],
    );
    assert_eq!(inside.status, 2, "expected status 2: {}", inside.combined);
    assert!(
        inside.combined.contains("overlaps"),
        "expected 'overlaps' in {}",
        inside.combined
    );
}

#[test]
fn plan_independent_runs_do_not_share_writable_paths() {
    let h = EvalHarness::new();
    let prep1 = h.prep_plan(&[]);
    assert_eq!(prep1.status, 0, "prep1 failed: {}", prep1.combined);

    let out2 = h.out_parent.join("run2");
    let out2_s = out2.to_string_lossy().into_owned();
    let repo_s = h.repo_s();
    let prep2 = h.ew(&[
        "prepare",
        "--repo",
        &repo_s,
        "--type",
        "plan",
        "--head",
        &h.head_sha,
        "--artifact",
        ".docs/plan.md",
        "--out",
        &out2_s,
    ]);
    assert_eq!(prep2.status, 0, "prep2 failed: {}", prep2.combined);

    common::write_file(&h.out.join("output/only-here"), "");
    assert!(!out2.join("output/only-here").exists());
    let ino1 = fs::metadata(h.out.join("output")).expect("stat out1").ino();
    let ino2 = fs::metadata(out2.join("output")).expect("stat out2").ino();
    assert_ne!(ino1, ino2);

    let out3 = h.out_parent.join("run3");
    let out3_s = out3.to_string_lossy().into_owned();
    let prep3 = h.ew_direct(
        &[
            "prepare",
            "--repo",
            &repo_s,
            "--type",
            "plan",
            "--head",
            &h.head_sha,
            "--artifact",
            ".docs/plan.md",
            "--out",
            &out3_s,
        ],
        None,
        &[],
    );
    assert_eq!(prep3.status, 0, "direct prepare failed: {}", prep3.combined);
    assert_eq!(prep3.trimmed_stdout(), out3_s);
    assert_eq!(
        read_json(&out3.join("manifest.json"))["files"],
        read_json(&out2.join("manifest.json"))["files"]
    );
}

#[test]
fn plan_re_review_binds_prior_verdict_and_exact_revision_diff() {
    let h = EvalHarness::new();
    let repo_s = h.repo_s();
    let out_s = h.out_s();
    let prep = h.ew(&[
        "prepare",
        "--repo",
        &repo_s,
        "--type",
        "plan",
        "--head",
        &h.head_sha,
        "--artifact",
        ".docs/plan.md",
        "--prior-verdict",
        ".docs/evaluations/prior-eval.md",
        "--prior-sha",
        &h.base,
        "--out",
        &out_s,
    ]);
    assert_eq!(prep.status, 0, "prepare failed: {}", prep.combined);

    let m = read_json(&h.out.join("manifest.json"));
    assert_eq!(m["revision"]["prior_sha"].as_str(), Some(h.base.as_str()));
    let rev_patch = h.out.join("revision.patch");
    assert_eq!(
        fs::read(&rev_patch).expect("read revision.patch"),
        git_diff_bytes(&h.repo, &h.base, &h.head_sha)
    );
    assert_eq!(
        m["revision"]["diff_sha256"].as_str(),
        Some(common::sha256_file(&rev_patch).as_str())
    );
    assert_eq!(
        fs::read_to_string(
            h.out
                .join("inputs/prior-verdict/.docs/evaluations/prior-eval.md")
        )
        .expect("read prior-verdict"),
        "prior verdict\n"
    );
    assert_schema_valid(&manifest_schema(), &m, "re-review manifest");
    assert_eq!(h.verify().status, 0);

    set_mode(&rev_patch, 0o644);
    let mut f = OpenOptions::new()
        .append(true)
        .open(&rev_patch)
        .expect("open revision.patch");
    f.write_all(b"x").expect("append x");
    set_mode(&rev_patch, 0o444);
    assert_eq!(h.verify().status, 2);

    // prior verdict without prior SHA, or non-ancestor, is rejected
    rm_run(&h.out);
    let missing_sha = h.ew(&[
        "prepare",
        "--repo",
        &repo_s,
        "--type",
        "plan",
        "--head",
        &h.head_sha,
        "--artifact",
        ".docs/plan.md",
        "--prior-verdict",
        ".docs/evaluations/prior-eval.md",
        "--out",
        &out_s,
    ]);
    assert_eq!(missing_sha.status, 1);

    let non_anc = h.ew(&[
        "prepare",
        "--repo",
        &repo_s,
        "--type",
        "plan",
        "--head",
        &h.base,
        "--artifact",
        ".docs/plan.md",
        "--prior-verdict",
        ".docs/evaluations/prior-eval.md",
        "--prior-sha",
        &h.head_sha,
        "--out",
        &out_s,
    ]);
    assert_eq!(non_anc.status, 2);
    h.no_partial();
}

// ---------------------------------------------------------------- research runs

#[test]
fn research_complete_fresh_captures_with_provenance_are_required_and_bound() {
    let h = EvalHarness::new();
    let repo_s = h.repo_s();
    let out_s = h.out_s();
    let missing_cap = h.ew(&[
        "prepare",
        "--repo",
        &repo_s,
        "--type",
        "research",
        "--head",
        &h.head_sha,
        "--artifact",
        ".docs/plan.md",
        "--out",
        &out_s,
    ]);
    assert_eq!(missing_cap.status, 2);
    assert!(missing_cap.combined.contains("captures"));
    h.no_partial();

    let cap = h.mk_captures("2099-01-01T00:00:00Z");
    let cap_s = cap.to_string_lossy().into_owned();
    let prep = h.ew(&[
        "prepare",
        "--repo",
        &repo_s,
        "--type",
        "research",
        "--head",
        &h.head_sha,
        "--artifact",
        ".docs/plan.md",
        "--captures",
        &cap_s,
        "--out",
        &out_s,
    ]);
    assert_eq!(prep.status, 0, "research prepare failed: {}", prep.combined);

    let m = read_json(&h.out.join("manifest.json"));
    let c0 = &m["captures"][0];
    assert_eq!(c0["locator"].as_str(), Some("https://example.test/page"));
    assert_eq!(c0["status"].as_i64(), Some(200));
    assert_eq!(c0["content_type"].as_str(), Some("text/html"));
    assert_eq!(c0["tool"].as_str(), Some("fetcher/1"));
    assert_eq!(
        fs::read_to_string(h.out.join("inputs/captures/files/page1.txt"))
            .expect("read captured file"),
        "captured page\n"
    );
    assert_schema_valid(&manifest_schema(), &m, "research manifest");
    assert_eq!(h.verify().status, 0);
}

#[test]
fn research_stale_hash_mismatched_incomplete_and_unsafe_captures_fail_closed() {
    let h = EvalHarness::new();
    let repo_s = h.repo_s();
    let out_s = h.out_s();

    let cap_stale = h.mk_captures("2021-01-01T00:00:00Z");
    let cap_stale_s = cap_stale.to_string_lossy().into_owned();
    let r1 = h.ew(&[
        "prepare",
        "--repo",
        &repo_s,
        "--type",
        "research",
        "--head",
        &h.head_sha,
        "--artifact",
        ".docs/plan.md",
        "--captures",
        &cap_stale_s,
        "--out",
        &out_s,
    ]);
    assert_eq!(r1.status, 2);
    assert!(r1.combined.contains("stale"));

    let cap_fresh = h.mk_captures("2099-01-01T00:00:00Z");
    let cap_fresh_s = cap_fresh.to_string_lossy().into_owned();
    common::write_file(&h.work.path().join("cap/page1.txt"), "tampered\n");
    let r2 = h.ew(&[
        "prepare",
        "--repo",
        &repo_s,
        "--type",
        "research",
        "--head",
        &h.head_sha,
        "--artifact",
        ".docs/plan.md",
        "--captures",
        &cap_fresh_s,
        "--out",
        &out_s,
    ]);
    assert_eq!(r2.status, 2);
    assert!(r2.combined.contains("hash mismatch"));

    let cap_ok = h.mk_captures("2099-01-01T00:00:00Z");
    let base_arr = read_json(&cap_ok);

    let mut i2 = base_arr.clone();
    i2[0].as_object_mut().expect("obj").remove("tool");
    let i2_p = h.work.path().join("cap/i2.json");
    common::write_file(&i2_p, &canonical_json_compact(&i2));
    let i2_s = i2_p.to_string_lossy().into_owned();
    assert_eq!(
        h.ew(&[
            "prepare",
            "--repo",
            &repo_s,
            "--type",
            "research",
            "--head",
            &h.head_sha,
            "--artifact",
            ".docs/plan.md",
            "--captures",
            &i2_s,
            "--out",
            &out_s,
        ])
        .status,
        2
    );

    let mut i3 = base_arr.clone();
    i3[0]["status"] = json!(404);
    let i3_p = h.work.path().join("cap/i3.json");
    common::write_file(&i3_p, &canonical_json_compact(&i3));
    let i3_s = i3_p.to_string_lossy().into_owned();
    assert_eq!(
        h.ew(&[
            "prepare",
            "--repo",
            &repo_s,
            "--type",
            "research",
            "--head",
            &h.head_sha,
            "--artifact",
            ".docs/plan.md",
            "--captures",
            &i3_s,
            "--out",
            &out_s,
        ])
        .status,
        2
    );

    let mut i4 = base_arr;
    i4[0]["file"] = json!("../page1.txt");
    let i4_p = h.work.path().join("cap/i4.json");
    common::write_file(&i4_p, &canonical_json_compact(&i4));
    let i4_s = i4_p.to_string_lossy().into_owned();
    assert_eq!(
        h.ew(&[
            "prepare",
            "--repo",
            &repo_s,
            "--type",
            "research",
            "--head",
            &h.head_sha,
            "--artifact",
            ".docs/plan.md",
            "--captures",
            &i4_s,
            "--out",
            &out_s,
        ])
        .status,
        2
    );

    assert_eq!(
        h.ew(&[
            "prepare",
            "--repo",
            &repo_s,
            "--type",
            "plan",
            "--head",
            &h.head_sha,
            "--artifact",
            ".docs/plan.md",
            "--captures",
            &cap_fresh_s,
            "--out",
            &out_s,
        ])
        .status,
        1
    );
    h.no_partial();
}

// ---------------------------------------------------------------- code runs

#[test]
fn code_exact_diff_with_rename_binary_and_mode_metadata_pinned_gate_schema_valid() {
    let mut h = EvalHarness::new();
    let git_ver_out = Command::new("/usr/bin/git")
        .arg("--version")
        .env_clear()
        .env("PATH", PINPATH)
        .stdin(Stdio::null())
        .output()
        .expect("git --version");
    assert!(git_ver_out.status.success());
    let git_ver = String::from_utf8_lossy(&git_ver_out.stdout)
        .split_whitespace()
        .nth(2)
        .expect("git version token")
        .to_string();

    let tool_arg = format!("git={git_ver}");
    let dep_s = h.dep.to_string_lossy().into_owned();
    let prep = h.prep_code_review(&[
        "--tool-version",
        &tool_arg,
        "--dependency",
        &dep_s,
        "--gate-env",
        "FOO=bar",
    ]);
    assert_eq!(prep.status, 0, "prep_code_review failed: {}", prep.combined);

    let m = read_json(&h.out.join("manifest.json"));
    let diff_path = h.out.join("diff.patch");
    let diff_bytes = fs::read(&diff_path).expect("read diff.patch");
    assert_eq!(diff_bytes, git_diff_bytes(&h.repo, &h.base, &h.head_sha));
    assert_eq!(
        m["diff_sha256"].as_str(),
        Some(common::sha256_file(&diff_path).as_str())
    );
    let diff_txt = String::from_utf8_lossy(&diff_bytes);
    assert!(diff_txt.contains("\nrename from old.txt"));
    assert!(diff_txt.contains("\nGIT binary patch"));
    assert!(diff_txt.contains("\nold mode 100644"));

    assert_eq!(m["base_sha"].as_str(), Some(h.base.as_str()));
    assert_eq!(m["gate"]["argv"], json!(["scripts/gate"]));
    assert_eq!(m["gate"]["env"]["FOO"].as_str(), Some("bar"));
    assert_eq!(
        m["gate"]["dependencies"][0]["path"].as_str(),
        Some("inputs/deps/dep.txt")
    );
    assert_eq!(m["review"]["status"].as_str(), Some("assembled"));
    assert_eq!(
        fs::read(h.out.join("inputs/review-findings.md")).expect("read inputs findings"),
        fs::read(h.rfindings.as_ref().expect("rfindings")).expect("read assembled findings")
    );
    assert!(h.out.join("inputs/gate-evidence").is_file());
    // code source keeps the non-excluded tree and omits status/evaluations/credentials/session/transcripts
    assert!(h.out.join("source/f.txt").is_file());
    assert!(!h.out.join("source/.docs/status").exists());
    assert!(!h.out.join("source/.docs/evaluations").exists());
    assert!(!h.out.join("source/.env").exists());
    assert!(!h.out.join("source/.claude").exists());
    assert!(!h.out.join("source/transcripts").exists());
    assert_schema_valid(&manifest_schema(), &m, "code manifest");
    assert_eq!(h.verify().status, 0);
}

#[test]
fn code_base_not_ancestor_equal_ids_bad_options_and_unavailable_objects_are_rejected() {
    let h = EvalHarness::new();

    let r1 = h.prep_with_code_args(&h.code_args(&h.base, &h.head_sha), &["--docs-only"]);
    assert_eq!(r1.status, 2);
    assert!(r1.combined.contains("ancestor"));

    let r2 = h.prep_with_code_args(&h.code_args(&h.head_sha, &h.head_sha), &["--docs-only"]);
    assert_eq!(r2.status, 2);

    let docs_args = h.code_args(&h.docs_sha, &h.head_sha);
    assert_eq!(h.prep_with_code_args(&docs_args, &[]).status, 1);

    let work_s = h.work.path().to_string_lossy().into_owned();
    assert_eq!(
        h.prep_with_code_args(&docs_args, &["--docs-only", "--review-run", &work_s])
            .status,
        1
    );
    assert_eq!(
        h.prep_with_code_args(&docs_args, &["--docs-only", "--bogus", "x"])
            .status,
        1
    );
    assert_eq!(
        h.prep_with_code_args(&docs_args, &["--docs-only", "--head", &h.head_sha])
            .status,
        1
    );
    assert_eq!(
        h.prep_with_code_args(&docs_args, &["--docs-only", "--gate-env", "HOME=/x"])
            .status,
        2
    );
    assert_eq!(
        h.prep_with_code_args(&docs_args, &["--docs-only", "--gate-env", "NOPATH"])
            .status,
        2
    );

    let missing_base = h.code_args(&h.docs_sha, "0123456789012345678901234567890123456789");
    assert_eq!(
        h.prep_with_code_args(&missing_base, &["--docs-only"])
            .status,
        4
    );

    // the docs-only skip is invalid when the diff touches code
    let r_code = h.prep_with_code_args(&h.code_args(&h.head_sha, &h.base), &["--docs-only"]);
    assert_eq!(r_code.status, 2);
    assert!(r_code.combined.contains("docs-only"));

    // a pinned environment must define PATH
    let no_path_args: Vec<String> = docs_args
        .into_iter()
        .map(|s| {
            if s == format!("PATH={PINPATH}") {
                "FOO=1".to_string()
            } else {
                s
            }
        })
        .collect();
    assert_eq!(
        h.prep_with_code_args(&no_path_args, &["--docs-only"])
            .status,
        2
    );
    h.no_partial();
}

#[test]
fn code_docs_only_status_is_recorded_explicitly_and_no_review_findings_included() {
    let h = EvalHarness::new();
    let prep = h.prep_docs_code(&[]);
    assert_eq!(prep.status, 0, "prep_docs_code failed: {}", prep.combined);
    let m = read_json(&h.out.join("manifest.json"));
    assert_eq!(m["review"]["status"].as_str(), Some("skipped: docs-only"));
    assert!(!h.out.join("inputs/review-findings.md").exists());
    assert_schema_valid(&manifest_schema(), &m, "docs-only manifest");
    assert_eq!(h.verify().status, 0);
}

#[test]
fn code_profile_light_skips_local_review_passes_schema_verify_and_gate_rerun() {
    let h = EvalHarness::new();
    let prep = h.prep_with_code_args(&h.code_args(&h.head_sha, &h.base), &["--profile-light"]);
    assert_eq!(
        prep.status, 0,
        "profile-light prep failed: {}",
        prep.combined
    );
    let m = read_json(&h.out.join("manifest.json"));
    assert_eq!(
        m["review"]["status"].as_str(),
        Some("skipped: profile-light")
    );
    assert!(!h.out.join("inputs/review-findings.md").exists());
    assert_schema_valid(&manifest_schema(), &m, "profile-light manifest");
    assert_eq!(h.verify().status, 0);

    let gr = h.gr();
    assert_eq!(gr.status, 0, "gate-rerun failed: {}", gr.combined);
    assert!(gr.combined.contains("status: rerun-passed"));
}

#[test]
fn code_profile_light_rejects_spec_adr_diffs_and_conflicts_with_docs_only_or_review_run() {
    let h = EvalHarness::new();
    let code = h.code_args(&h.head_sha, &h.base);
    assert_eq!(
        h.prep_with_code_args(&code, &["--profile-light", "--docs-only"])
            .status,
        1
    );
    let work_s = h.work.path().to_string_lossy().into_owned();
    assert_eq!(
        h.prep_with_code_args(&code, &["--profile-light", "--review-run", &work_s])
            .status,
        1
    );
    assert_eq!(
        h.prep_with_code_args(&code, &["--profile-light", "--profile-light"])
            .status,
        1
    );

    assert_eq!(
        common::git(&h.repo, &["checkout", "-q", &h.head_sha]).status,
        0
    );
    common::write_file(&h.repo.join(".docs/spec/new.md"), "new spec\n");
    assert_eq!(
        common::git(&h.repo, &["add", ".docs/spec/new.md"]).status,
        0
    );
    git_commit(&h.repo, "touch spec");
    let spec_sha = rev_parse(&h.repo, "HEAD");

    assert_eq!(
        common::git(&h.repo, &["checkout", "-q", &h.head_sha]).status,
        0
    );
    common::write_file(&h.repo.join(".docs/ADR/0099-new.md"), "new adr\n");
    assert_eq!(
        common::git(&h.repo, &["add", ".docs/ADR/0099-new.md"]).status,
        0
    );
    git_commit(&h.repo, "touch adr");
    let adr_sha = rev_parse(&h.repo, "HEAD");
    assert_eq!(common::git(&h.repo, &["checkout", "-q", "main"]).status, 0);

    let spec_res = h.prep_with_code_args(&h.code_args(&spec_sha, &h.base), &["--profile-light"]);
    assert_eq!(spec_res.status, 2);
    assert!(spec_res.combined.contains("profile-light"));
    h.no_partial();

    let adr_res = h.prep_with_code_args(&h.code_args(&adr_sha, &h.base), &["--profile-light"]);
    assert_eq!(adr_res.status, 2);
    assert!(adr_res.combined.contains("profile-light"));
    h.no_partial();

    let docs_prep = h.prep_with_code_args(&h.code_args(&spec_sha, &h.head_sha), &["--docs-only"]);
    assert_eq!(
        docs_prep.status, 0,
        "docs prep failed: {}",
        docs_prep.combined
    );
    h.edit_manifest(|m| {
        m["review"] = json!({"status": "skipped: profile-light"});
    });
    let v = h.verify();
    assert_eq!(v.status, 2);
    assert!(v.combined.contains("spec or ADR"));
}

#[test]
fn code_unassembled_invalid_mismatched_and_bootstrap_review_findings_are_rejected() {
    let mut h = EvalHarness::new();
    h.mk_review_run();
    let rv_s = h
        .rrev
        .as_ref()
        .expect("rrev set")
        .to_string_lossy()
        .into_owned();
    let base_code = h.code_args(&h.head_sha, &h.base);

    // validated but never assembled
    let unassembled = h.prep_with_code_args(&base_code, &["--review-run", &rv_s]);
    assert_eq!(unassembled.status, 2);
    assert!(unassembled.combined.contains("unassembled"));
    h.no_partial();

    // a run missing finder results fails the named validator
    fs::remove_file(
        h.rrev
            .as_ref()
            .expect("rrev")
            .join("results/review-tests__v1.json"),
    )
    .expect("rm finder result");
    let missing_res = h.prep_with_code_args(&base_code, &["--review-run", &rv_s]);
    assert_eq!(missing_res.status, 2);
    assert!(missing_res.combined.contains("validate"));
    rm_run(h.rrev.as_ref().expect("rrev"));

    // assembled, then findings file edited (bootstrap-style text) after assembly
    h.assemble_review();
    let rv_s2 = h
        .rrev
        .as_ref()
        .expect("rrev")
        .to_string_lossy()
        .into_owned();
    common::write_file(
        h.rfindings.as_ref().expect("rfindings"),
        "# bootstrap review\n- Protocol: loom-repository-bootstrap/v1\n",
    );
    let bootstrap = h.prep_with_code_args(&base_code, &["--review-run", &rv_s2]);
    assert_eq!(bootstrap.status, 2);
    h.no_partial();

    // a review run bound to different commits is rejected
    rm_run(h.rrev.as_ref().expect("rrev"));
    fs::remove_file(h.rfindings.as_ref().expect("rfindings")).expect("rm findings");
    h.assemble_review();
    let rv_s3 = h
        .rrev
        .as_ref()
        .expect("rrev")
        .to_string_lossy()
        .into_owned();
    let mismatch = h.prep_with_code_args(
        &h.code_args(&h.docs_sha, &h.head_sha),
        &["--review-run", &rv_s3],
    );
    assert_eq!(mismatch.status, 2);
    h.no_partial();
}

// ---------------------------------------------------------------- verify / status fail closed

fn setup_verified_plan(h: &EvalHarness) {
    let p = h.prep_plan(&[]);
    assert_eq!(p.status, 0, "prep_plan failed: {}", p.combined);
    let v = h.verify();
    assert_eq!(v.status, 0, "verify failed: {}", v.combined);
}

#[test]
fn verify_altered_source_input_mode_extra_and_missing_files_fail_closed() {
    let h = EvalHarness::new();

    setup_verified_plan(&h);
    set_mode(&h.out.join("source"), 0o755);
    set_mode(&h.out.join("source/f.txt"), 0o644);
    let mut f = OpenOptions::new()
        .append(true)
        .open(h.out.join("source/f.txt"))
        .expect("open f.txt");
    f.write_all(b"x").expect("append x");
    assert_eq!(h.verify().status, 2);
    let st = h.status(&[]);
    assert_eq!(st.status, 2);
    assert!(st.combined.starts_with("status: invalid"));
    rm_run(&h.out);

    setup_verified_plan(&h);
    set_mode(&h.out.join("inputs/artifact/.docs"), 0o755);
    set_mode(&h.out.join("inputs/artifact/.docs/plan.md"), 0o644);
    common::write_file(&h.out.join("inputs/artifact/.docs/plan.md"), "plan v3\n");
    assert_eq!(h.verify().status, 2);
    rm_run(&h.out);

    setup_verified_plan(&h);
    set_mode(&h.out.join("source/mode.sh"), 0o644);
    set_mode(&h.out.join("source/mode.sh"), 0o444);
    assert_eq!(h.verify().status, 2);
    rm_run(&h.out);

    setup_verified_plan(&h);
    set_mode(&h.out.join("source"), 0o755);
    common::write_file(&h.out.join("source/extra.txt"), "");
    set_mode(&h.out.join("source/extra.txt"), 0o444);
    set_mode(&h.out.join("source"), 0o555);
    assert_eq!(h.verify().status, 2);
    set_mode(&h.out.join("source"), 0o755);
    fs::remove_file(h.out.join("source/extra.txt")).expect("rm extra.txt");
    set_mode(&h.out.join("source/f.txt"), 0o644);
    fs::remove_file(h.out.join("source/f.txt")).expect("rm f.txt");
    assert_eq!(h.verify().status, 2);
    rm_run(&h.out);

    setup_verified_plan(&h);
    let _ = OpenOptions::new()
        .create(true)
        .append(true)
        .open(h.out.join("inputs/gate-evidence"));
    make_writable_recursive(&h.out.join("source"));
    assert_eq!(h.verify().status, 2);
}

#[test]
fn verify_manifest_edits_bad_self_hash_unknown_versions_and_top_level_extras_rejected() {
    let h = EvalHarness::new();
    setup_verified_plan(&h);
    let mpath = h.out.join("manifest.json");
    let m_good = h.work.path().join("m.good");
    fs::copy(&mpath, &m_good).expect("backup manifest");

    let mut bad_hash = read_json(&m_good);
    bad_hash["head_sha"] = json!("0000000000000000000000000000000000000000");
    common::write_file(&mpath, &format!("{}\n", canonical_json_compact(&bad_hash)));
    let v_bad = h.verify();
    assert_eq!(v_bad.status, 2);
    assert!(
        v_bad.combined.contains("self-hash") || v_bad.combined.contains("manifest_sha256"),
        "unexpected output: {}",
        v_bad.combined
    );

    fs::copy(&m_good, &mpath).expect("restore manifest");
    h.edit_manifest(|m| {
        m["protocol"] = json!("loom-eval-workspace/v2");
    });
    let v_proto = h.verify();
    assert_eq!(v_proto.status, 2);
    assert!(v_proto.combined.contains("unknown protocol"));

    fs::copy(&m_good, &mpath).expect("restore manifest");
    h.edit_manifest(|m| {
        m["surprise"] = json!(1);
    });
    assert_eq!(h.verify().status, 2);

    fs::copy(&m_good, &mpath).expect("restore manifest");
    h.edit_manifest(|m| {
        let first = m["files"][0].clone();
        m["files"].as_array_mut().expect("files").push(first);
    });
    let v_dup = h.verify();
    assert_eq!(v_dup.status, 2);
    assert!(v_dup.combined.contains("duplicate"));

    fs::copy(&m_good, &mpath).expect("restore manifest");
    h.edit_manifest(|m| {
        m["files"][0]["path"] = json!("../escape");
    });
    assert_eq!(h.verify().status, 2);

    fs::copy(&m_good, &mpath).expect("restore manifest");
    h.edit_manifest(|m| {
        m["head_tree"] = m["head_sha"].clone();
    });
    assert_eq!(h.verify().status, 2);

    fs::copy(&m_good, &mpath).expect("restore manifest");
    assert_eq!(h.verify().status, 0);

    common::write_file(&h.out.join("stray"), "");
    let v_stray = h.verify();
    assert_eq!(v_stray.status, 2);
    assert!(v_stray.combined.contains("unexpected top-level"));
    fs::remove_file(h.out.join("stray")).expect("rm stray");

    set_mode(&h.out.join("output"), 0o755);
    assert_eq!(h.verify().status, 2);
}

#[test]
fn verify_symlinks_hardlinks_and_special_files_inside_run_are_rejected() {
    let h = EvalHarness::new();
    setup_verified_plan(&h);
    set_mode(&h.out.join("source"), 0o755);

    let sym = h.out.join("source/link");
    symlink("f.txt", &sym).expect("symlink");
    assert_eq!(h.verify().status, 2);
    fs::remove_file(&sym).expect("rm sym");

    let hard = h.out.join("source/hard");
    fs::hard_link(h.out.join("source/f.txt"), &hard).expect("hardlink");
    assert_eq!(h.verify().status, 2);
    fs::remove_file(&hard).expect("rm hardlink");

    let fifo = h.out.join("source/fifo");
    mkfifo(&fifo);
    assert_eq!(h.verify().status, 2);
    fs::remove_file(&fifo).expect("rm fifo");

    set_mode(&h.out.join("source"), 0o555);
    assert_eq!(h.verify().status, 0);
}

#[test]
fn verify_unavailable_git_objects_are_infrastructure_blocked_never_valid() {
    let h = EvalHarness::new();
    setup_verified_plan(&h);
    let empty = h.work.path().join("empty");
    fs::create_dir_all(&empty).expect("mkdir empty");
    let init = common::git(&empty, &["init", "-q", "-b", "main", "."]);
    assert_eq!(init.status, 0);

    let out_s = h.out_s();
    let empty_s = empty.to_string_lossy().into_owned();
    let work_s = h.work.path().to_string_lossy().into_owned();

    assert_eq!(h.ew(&["verify", &out_s, "--repo", &empty_s]).status, 4);
    let st = h.ew(&["status", &out_s, "--repo", &empty_s]);
    assert_eq!(st.status, 4);
    assert!(st.combined.starts_with("status: infrastructure-blocked"));
    assert_eq!(h.ew(&["verify", &out_s, "--repo", &work_s]).status, 4);
}

#[test]
fn verify_diff_base_and_dependency_bindings_are_rechecked_for_code_runs() {
    let h = EvalHarness::new();
    let dep_s = h.dep.to_string_lossy().into_owned();
    let prep1 = h.prep_docs_code(&["--dependency", &dep_s]);
    assert_eq!(prep1.status, 0);
    assert_eq!(h.verify().status, 0);

    set_mode(&h.out.join("inputs/deps"), 0o755);
    set_mode(&h.out.join("inputs/deps/dep.txt"), 0o644);
    common::write_file(&h.out.join("inputs/deps/dep.txt"), "evil\n");
    assert_eq!(h.verify().status, 2);

    rm_run(&h.out);
    assert_eq!(h.prep_docs_code(&[]).status, 0);
    let diff_p = h.out.join("diff.patch");
    set_mode(&diff_p, 0o644);
    let mut f = OpenOptions::new()
        .append(true)
        .open(&diff_p)
        .expect("open diff.patch");
    f.write_all(b"x").expect("append x");
    assert_eq!(h.verify().status, 2);

    h.edit_manifest(|m| {
        m["base_sha"] = m["head_sha"].clone();
    });
    assert_eq!(h.verify().status, 2);
}

#[test]
fn status_incomplete_runs_exit_3_and_changed_run_is_never_valid() {
    let h = EvalHarness::new();
    let partial = h.out_parent.join("partial");
    fs::create_dir_all(&partial).expect("mkdir partial");
    set_mode(&partial, 0o700);
    let partial_s = partial.to_string_lossy().into_owned();
    let repo_s = h.repo_s();
    assert_eq!(h.ew(&["status", &partial_s, "--repo", &repo_s]).status, 3);

    assert_eq!(h.prep_plan(&[]).status, 0);
    let tmp_inflight = h.out_parent.join(".tmp-run1.99");
    fs::create_dir_all(&tmp_inflight).expect("mkdir .tmp-run1.99");
    let st_inf = h.status(&[]);
    assert_eq!(st_inf.status, 3);
    assert!(st_inf.combined.contains("in flight"));
    fs::remove_dir(&tmp_inflight).expect("rmdir .tmp-run1.99");

    let st_json = h.status(&["--json"]);
    assert_eq!(st_json.status, 0);
    assert_eq!(st_json.json()["status"].as_str(), Some("prepared"));
    let out_s = h.out_s();
    let st_json_direct = h.ew_direct(&["status", &out_s, "--repo", &repo_s, "--json"], None, &[]);
    assert_parity("status --json", &st_json, &st_json_direct);

    set_mode(&h.out.join("source"), 0o755);
    common::write_file(&h.out.join("source/new-file"), "");
    assert_eq!(h.status(&[]).status, 2);
    assert_eq!(h.ew(&["status", "nosuchrun", "--repo", &repo_s]).status, 1);
    assert_eq!(
        h.ew(&["status", &out_s, "--repo", &repo_s, "--bogus"])
            .status,
        1
    );
}

// ---------------------------------------------------------------- unsafe locations and inputs

#[test]
fn prepare_unsafe_output_roots_duplicate_and_extra_inputs_rejected_with_no_partial_run() {
    let h = EvalHarness::new();
    let repo_s = h.repo_s();
    let out_s = h.out_s();

    let inside1 = h.repo.join("out-inside").to_string_lossy().into_owned();
    let inside2 = h
        .repo
        .join(".git/out-inside")
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        h.ew(&[
            "prepare",
            "--repo",
            &repo_s,
            "--type",
            "plan",
            "--head",
            &h.head_sha,
            "--artifact",
            ".docs/plan.md",
            "--out",
            &inside1,
        ])
        .status,
        2
    );
    assert_eq!(
        h.ew(&[
            "prepare",
            "--repo",
            &repo_s,
            "--type",
            "plan",
            "--head",
            &h.head_sha,
            "--artifact",
            ".docs/plan.md",
            "--out",
            &inside2,
        ])
        .status,
        2
    );
    assert!(!h.repo.join("out-inside").exists());
    assert!(!h.repo.join(".git/out-inside").exists());

    assert_eq!(
        h.ew(&[
            "prepare",
            "--repo",
            &repo_s,
            "--type",
            "plan",
            "--head",
            &h.head_sha,
            "--artifact",
            ".docs/plan.md",
            "--out",
            "relative/dir",
        ])
        .status,
        1
    );

    let exists = h.out_parent.join("exists");
    fs::create_dir_all(&exists).expect("mkdir exists");
    let exists_s = exists.to_string_lossy().into_owned();
    assert_eq!(
        h.ew(&[
            "prepare",
            "--repo",
            &repo_s,
            "--type",
            "plan",
            "--head",
            &h.head_sha,
            "--artifact",
            ".docs/plan.md",
            "--out",
            &exists_s,
        ])
        .status,
        2
    );

    let viarepo = h.out_parent.join("viarepo");
    symlink(&h.repo, &viarepo).expect("symlink viarepo");
    let viarepo_inside = viarepo.join("inside").to_string_lossy().into_owned();
    assert_eq!(
        h.ew(&[
            "prepare",
            "--repo",
            &repo_s,
            "--type",
            "plan",
            "--head",
            &h.head_sha,
            "--artifact",
            ".docs/plan.md",
            "--out",
            &viarepo_inside,
        ])
        .status,
        2
    );

    let dotdot = format!("{}/a/../b", h.out_parent.display());
    assert_eq!(
        h.ew(&[
            "prepare",
            "--repo",
            &repo_s,
            "--type",
            "plan",
            "--head",
            &h.head_sha,
            "--artifact",
            ".docs/plan.md",
            "--out",
            &dotdot,
        ])
        .status,
        2
    );

    let dup = h.ew(&[
        "prepare",
        "--repo",
        &repo_s,
        "--type",
        "plan",
        "--head",
        &h.head_sha,
        "--artifact",
        ".docs/plan.md",
        "--artifact",
        ".docs/plan.md",
        "--out",
        &out_s,
    ]);
    assert_eq!(dup.status, 2);
    assert!(dup.combined.contains("duplicate"));

    for (flag1, val1, flag2, val2, expect_rc) in [
        (
            "--artifact",
            ".docs/plan.md",
            "--authority",
            ".docs/plan.md",
            2,
        ),
        ("--artifact", ".docs/nosuch.md", "--out", &out_s, 2),
        ("--artifact", "../escape.md", "--out", &out_s, 2),
        ("--artifact", "/etc/passwd", "--out", &out_s, 2),
        ("--artifact", ".docs", "--out", &out_s, 2),
        ("--artifact", ".docs/plan.md", "--type", "code", 1),
        ("--artifact", ".docs/plan.md", "--gate-arg", "x", 1),
    ] {
        let mut args = vec![
            "prepare",
            "--repo",
            &repo_s,
            "--type",
            "plan",
            "--head",
            &h.head_sha,
            flag1,
            val1,
            flag2,
            val2,
        ];
        if flag2 != "--out" {
            args.extend(["--out", &out_s]);
        }
        assert_eq!(
            h.ew(&args).status,
            expect_rc,
            "failed for {flag1} {val1} {flag2} {val2}"
        );
    }

    assert_eq!(
        h.ew(&[
            "prepare",
            "--repo",
            &repo_s,
            "--type",
            "bogus",
            "--head",
            &h.head_sha,
            "--artifact",
            ".docs/plan.md",
            "--out",
            &out_s,
        ])
        .status,
        1
    );
    assert_eq!(
        h.ew(&[
            "prepare",
            "--repo",
            &repo_s,
            "--type",
            "plan",
            "--head",
            "abc123",
            "--artifact",
            ".docs/plan.md",
            "--out",
            &out_s,
        ])
        .status,
        2
    );
    h.no_partial();
}

#[test]
fn prepare_tracked_symlinks_and_gitlinks_in_exported_tree_are_rejected_not_omitted() {
    let h = EvalHarness::new();
    let repo_s = h.repo_s();
    let out_s = h.out_s();

    symlink("f.txt", h.repo.join("linked")).expect("symlink linked");
    assert_eq!(common::git(&h.repo, &["add", "linked"]).status, 0);
    git_commit(&h.repo, "link");
    let sha1 = rev_parse(&h.repo, "HEAD");
    let r1 = h.ew(&[
        "prepare",
        "--repo",
        &repo_s,
        "--type",
        "plan",
        "--head",
        &sha1,
        "--artifact",
        ".docs/plan.md",
        "--evidence-sha",
        &sha1,
        "--out",
        &out_s,
    ]);
    assert_eq!(r1.status, 2);
    assert!(r1.combined.contains("symlink"));
    h.no_partial();

    assert_eq!(
        common::git(&h.repo, &["rm", "-q", "--cached", "linked"]).status,
        0
    );
    let cacheinfo = format!("160000,{},sub", h.base);
    assert_eq!(
        common::git(
            &h.repo,
            &["update-index", "--add", "--cacheinfo", &cacheinfo]
        )
        .status,
        0
    );
    git_commit(&h.repo, "gitlink");
    let sha2 = rev_parse(&h.repo, "HEAD");
    let r2 = h.ew(&[
        "prepare",
        "--repo",
        &repo_s,
        "--type",
        "plan",
        "--head",
        &sha2,
        "--artifact",
        ".docs/plan.md",
        "--evidence-sha",
        &sha2,
        "--out",
        &out_s,
    ]);
    assert_eq!(r2.status, 2);
    assert!(r2.combined.contains("gitlink"));
    h.no_partial();
}

#[test]
fn prepare_external_evidence_must_be_regular_single_link_non_symlink_file() {
    let h = EvalHarness::new();
    let base_args = h.code_args(&h.docs_sha, &h.head_sha);
    let ev_s = h.evidence.to_string_lossy().into_owned();
    let with_ev = |new_ev: &Path| -> Vec<String> {
        let new_s = new_ev.to_string_lossy().into_owned();
        base_args
            .iter()
            .map(|a| if a == &ev_s { new_s.clone() } else { a.clone() })
            .collect()
    };

    let ev_link = h.work.path().join("ev-link");
    symlink(&h.evidence, &ev_link).expect("symlink ev-link");
    assert_eq!(
        h.prep_with_code_args(&with_ev(&ev_link), &["--docs-only"])
            .status,
        2
    );

    let ev_hard = h.work.path().join("ev-hard");
    fs::hard_link(&h.evidence, &ev_hard).expect("hardlink ev-hard");
    assert_eq!(
        h.prep_with_code_args(&with_ev(&ev_hard), &["--docs-only"])
            .status,
        2
    );
    fs::remove_file(&ev_hard).expect("rm ev-hard");

    let ev_fifo = h.work.path().join("ev-fifo");
    mkfifo(&ev_fifo);
    assert_eq!(
        h.prep_with_code_args(&with_ev(&ev_fifo), &["--docs-only"])
            .status,
        2
    );

    let missing = h.work.path().join("missing");
    assert_eq!(
        h.prep_with_code_args(&with_ev(&missing), &["--docs-only"])
            .status,
        2
    );

    let ev_link_s = ev_link.to_string_lossy().into_owned();
    assert_eq!(
        h.prep_with_code_args(&base_args, &["--docs-only", "--dependency", &ev_link_s])
            .status,
        2
    );
    h.no_partial();
}

// ---------------------------------------------------------------- clean

#[test]
fn clean_removes_only_the_selected_recognized_run() {
    let h = EvalHarness::new();
    assert_eq!(h.prep_plan(&[]).status, 0);
    let out2 = h.out_parent.join("run2");
    let out2_s = out2.to_string_lossy().into_owned();
    let repo_s = h.repo_s();
    let out_s = h.out_s();
    assert_eq!(
        h.ew(&[
            "prepare",
            "--repo",
            &repo_s,
            "--type",
            "plan",
            "--head",
            &h.head_sha,
            "--artifact",
            ".docs/plan.md",
            "--out",
            &out2_s,
        ])
        .status,
        0
    );

    assert_eq!(h.ew(&["clean", &out_s, "--repo", &repo_s]).status, 0);
    assert!(!h.out.exists() && out2.is_dir() && h.out_parent.is_dir());

    assert_eq!(
        h.ew(&["clean", &out2_s, "--repo", &repo_s, "--json"])
            .status,
        1
    );
    assert_eq!(h.ew(&["clean", &out2_s]).status, 0);
    assert!(!out2.exists() && h.out_parent.is_dir() && h.repo.join(".git").is_dir());
}

#[test]
fn clean_rejects_foreign_dirs_symlinked_roots_malformed_manifests_links_and_repo() {
    let h = EvalHarness::new();
    let repo_s = h.repo_s();
    let out_s = h.out_s();

    let foreign = h.out_parent.join("foreign");
    common::write_file(&foreign.join("file"), "keep\n");
    let foreign_s = foreign.to_string_lossy().into_owned();
    assert_eq!(h.ew(&["clean", &foreign_s, "--repo", &repo_s]).status, 2);
    assert!(foreign.join("file").is_file());

    assert_eq!(h.ew(&["clean", &repo_s, "--repo", &repo_s]).status, 2);
    assert!(h.repo.join(".git").is_dir());
    let repo_git_s = h.repo.join(".git").to_string_lossy().into_owned();
    assert_eq!(h.ew(&["clean", &repo_git_s, "--repo", &repo_s]).status, 2);

    assert_eq!(h.prep_plan(&[]).status, 0);
    let symroot = h.out_parent.join("symroot");
    symlink(&h.out, &symroot).expect("symlink symroot");
    let symroot_s = symroot.to_string_lossy().into_owned();
    assert_eq!(h.ew(&["clean", &symroot_s, "--repo", &repo_s]).status, 2);
    assert!(h.out.is_dir());

    let mpath = h.out.join("manifest.json");
    let m_good = h.work.path().join("m.good");
    fs::copy(&mpath, &m_good).expect("copy m.good");
    set_mode(&mpath, 0o644);
    common::write_file(&mpath, "{\"protocol\":\"loom-eval-workspace/v1\"}\n");
    assert_eq!(h.ew(&["clean", &out_s, "--repo", &repo_s]).status, 2);
    assert!(h.out.is_dir());

    fs::copy(&m_good, &mpath).expect("restore m.good");
    let precious = h.work.path().join("precious");
    common::write_file(&precious.join("data"), "");
    let escape_link = h.out.join("scratch/escape");
    symlink(&precious, &escape_link).expect("symlink escape");
    assert_eq!(h.ew(&["clean", &out_s, "--repo", &repo_s]).status, 2);
    assert!(precious.join("data").exists() && h.out.is_dir());
    fs::remove_file(&escape_link).expect("rm escape link");

    let extra_entry = h.out.join("extra-entry");
    common::write_file(&extra_entry, "");
    assert_eq!(h.ew(&["clean", &out_s, "--repo", &repo_s]).status, 2);
    fs::remove_file(&extra_entry).expect("rm extra-entry");

    let clean_ok = h.ew(&["clean", &out_s, "--repo", &repo_s]);
    assert_eq!(clean_ok.status, 0);
    assert!(precious.join("data").exists());
}

// ---------------------------------------------------------------- Round 0 regressions

#[test]
fn diff_code_or_revision_diff_touching_excluded_content_is_rejected_with_no_partial_run() {
    let h = EvalHarness::new();
    let repo_s = h.repo_s();
    let out_s = h.out_s();

    let excl_env = h.excluded_commit(".env");
    let r1 = h.prep_with_code_args(&h.code_args(&excl_env, &h.docs_sha), &["--docs-only"]);
    assert_eq!(r1.status, 2);
    assert!(r1.combined.contains("excluded content: .env"));
    h.no_partial();

    let r2 = h.ew(&[
        "prepare",
        "--repo",
        &repo_s,
        "--type",
        "plan",
        "--head",
        &excl_env,
        "--artifact",
        ".docs/plan.md",
        "--prior-verdict",
        ".docs/evaluations/prior-eval.md",
        "--prior-sha",
        &h.docs_sha,
        "--out",
        &out_s,
    ]);
    assert_eq!(r2.status, 2);
    assert!(r2.combined.contains("excluded content: .env"));
    h.no_partial();

    let excl_status = h.excluded_commit(".docs/status/progress.md");
    let r3 = h.prep_with_code_args(&h.code_args(&excl_status, &h.docs_sha), &["--docs-only"]);
    assert_eq!(r3.status, 2);
    assert!(
        r3.combined
            .contains("excluded content: .docs/status/progress.md")
    );
    h.no_partial();
}

#[test]
fn diff_changed_excluded_path_that_is_explicit_input_is_allowed_and_rechecked_by_verify() {
    let h = EvalHarness::new();
    let repo_s = h.repo_s();
    let out_s = h.out_s();
    let excl_prior = h.excluded_commit(".docs/evaluations/prior-eval.md");
    let prep = h.ew(&[
        "prepare",
        "--repo",
        &repo_s,
        "--type",
        "plan",
        "--head",
        &excl_prior,
        "--artifact",
        ".docs/plan.md",
        "--prior-verdict",
        ".docs/evaluations/prior-eval.md",
        "--prior-sha",
        &h.docs_sha,
        "--out",
        &out_s,
    ]);
    assert_eq!(prep.status, 0, "prepare failed: {}", prep.combined);
    assert_eq!(h.verify().status, 0);
}

#[test]
fn exclusions_plan_research_and_code_snapshots_omit_status_history_and_unrelated_evals() {
    let h = EvalHarness::new();
    let repo_s = h.repo_s();
    let out_s = h.out_s();
    let cap = h.mk_captures("2099-01-01T00:00:00Z");
    let cap_s = cap.to_string_lossy().into_owned();

    let res = h.ew(&[
        "prepare",
        "--repo",
        &repo_s,
        "--type",
        "research",
        "--head",
        &h.head_sha,
        "--artifact",
        ".docs/plan.md",
        "--evidence-sha",
        &h.head_sha,
        "--captures",
        &cap_s,
        "--out",
        &out_s,
    ]);
    assert_eq!(res.status, 0, "research prep failed: {}", res.combined);
    assert!(!h.out.join("source/.docs/status").exists());
    assert!(!h.out.join("source/.docs/evaluations").exists());
    assert!(!any_file_contains(&h.out.join("source"), "CANARY"));
    assert!(!any_file_contains(&h.out.join("inputs"), "CANARY"));

    let m = read_json(&h.out.join("manifest.json"));
    let mut reasons: Vec<&str> = m["exclusions"]
        .as_array()
        .expect("exclusions")
        .iter()
        .filter_map(|e| e["reason"].as_str())
        .collect();
    reasons.sort();
    reasons.dedup();
    assert_eq!(
        reasons,
        vec![
            "credentials",
            "prior-evaluation",
            "session-store",
            "status-history",
            "transcript",
        ]
    );
    assert_eq!(h.verify().status, 0);

    rm_run(&h.out);
    assert_eq!(h.prep_docs_code(&[]).status, 0);
    assert!(!h.out.join("source/.docs/status").exists());
    assert!(!h.out.join("source/.docs/evaluations").exists());
    assert_eq!(h.verify().status, 0);
}

#[test]
fn verify_nested_unknown_manifest_properties_are_rejected() {
    let h = EvalHarness::new();
    assert_eq!(h.prep_plan(&[]).status, 0);
    let mpath = h.out.join("manifest.json");
    let m_keep = h.work.path().join("manifest.keep");

    for mutator in [
        (|m: &mut Value| {
            m["source_export"]["extra"] = json!(1);
        }) as fn(&mut Value),
        |m: &mut Value| {
            m["exclusions"][0]["extra"] = json!(1);
        },
        |m: &mut Value| {
            m["files"][0]["extra"] = json!(1);
        },
    ] {
        fs::copy(&mpath, &m_keep).expect("copy manifest.keep");
        set_mode(&mpath, 0o644);
        h.edit_manifest(mutator);
        let v = h.verify();
        assert_eq!(v.status, 2);
        assert!(v.combined.contains("manifest:"));
        fs::copy(&m_keep, &mpath).expect("restore manifest.keep");
    }
    assert_eq!(h.verify().status, 0);

    rm_run(&h.out);
    assert_eq!(h.prep_docs_code(&[]).status, 0);
    for mutator in [
        (|m: &mut Value| {
            m["gate"]["extra"] = json!(1);
        }) as fn(&mut Value),
        |m: &mut Value| {
            m["review"]["extra"] = json!(1);
        },
        |m: &mut Value| {
            m["gate"]["tools"] = json!([{"name": "git", "version": "2", "extra": 1}]);
        },
    ] {
        fs::copy(&mpath, &m_keep).expect("copy manifest.keep");
        h.edit_manifest(mutator);
        assert_eq!(h.verify().status, 2);
        fs::copy(&m_keep, &mpath).expect("restore manifest.keep");
    }

    rm_run(&h.out);
    let cap = h.mk_captures("2099-01-01T00:00:00Z");
    let cap_s = cap.to_string_lossy().into_owned();
    let repo_s = h.repo_s();
    let out_s = h.out_s();
    assert_eq!(
        h.ew(&[
            "prepare",
            "--repo",
            &repo_s,
            "--type",
            "research",
            "--head",
            &h.head_sha,
            "--artifact",
            ".docs/plan.md",
            "--captures",
            &cap_s,
            "--out",
            &out_s,
        ])
        .status,
        0
    );
    h.edit_manifest(|m| {
        m["captures"][0]["extra"] = json!(1);
    });
    assert_eq!(h.verify().status, 2);
}

#[test]
fn verify_manifest_schema_validates_review_run_id_type_and_pattern() {
    let mut h = EvalHarness::new();
    assert_eq!(h.prep_code_review(&[]).status, 0);
    assert_eq!(h.verify().status, 0);
    let mpath = h.out.join("manifest.json");
    let m_keep = h.work.path().join("manifest.keep");
    fs::copy(&mpath, &m_keep).expect("copy manifest.keep");

    h.edit_manifest(|m| {
        m["review"]["run_id"] = json!(123);
    });
    let v1 = h.verify();
    assert_eq!(v1.status, 2);
    assert!(v1.combined.contains("manifest: /review/run_id"));

    fs::copy(&m_keep, &mpath).expect("restore manifest.keep");
    h.edit_manifest(|m| {
        m["review"]["run_id"] = json!("INVALID_UPPERCASE");
    });
    let v2 = h.verify();
    assert_eq!(v2.status, 2);
    assert!(v2.combined.contains("manifest: /review/run_id"));
}

#[test]
fn verify_expired_research_captures_are_infrastructure_blocked_in_verify_and_status() {
    let h = EvalHarness::new();
    let cap = h.mk_captures("2099-01-01T00:00:00Z");
    let cap_s = cap.to_string_lossy().into_owned();
    let repo_s = h.repo_s();
    let out_s = h.out_s();
    assert_eq!(
        h.ew(&[
            "prepare",
            "--repo",
            &repo_s,
            "--type",
            "research",
            "--head",
            &h.head_sha,
            "--artifact",
            ".docs/plan.md",
            "--captures",
            &cap_s,
            "--out",
            &out_s,
        ])
        .status,
        0
    );

    h.edit_manifest(|m| {
        m["captures"][0]["fresh_until"] = json!("2021-01-01T00:00:00Z");
    });
    let v = h.verify();
    assert_eq!(v.status, 4);
    assert!(v.combined.contains("expired"));
    let st = h.status(&[]);
    assert_eq!(st.status, 4);
    assert!(st.combined.starts_with("status: infrastructure-blocked"));
}

#[test]
fn verify_run_root_output_and_scratch_must_be_exact_mode_0700() {
    let h = EvalHarness::new();
    assert_eq!(h.prep_plan(&[]).status, 0);

    for d in ["output", "scratch"] {
        let dir = h.out.join(d);
        set_mode(&dir, 0o777);
        let v1 = h.verify();
        assert_eq!(v1.status, 2);
        assert!(v1.combined.contains(&format!("{d}/ is not mode 0700")));
        set_mode(&dir, 0o750);
        assert_eq!(h.verify().status, 2);
        set_mode(&dir, 0o700);
    }

    set_mode(&h.out, 0o777);
    let v_root = h.verify();
    assert_eq!(v_root.status, 2);
    assert!(v_root.combined.contains("run root is not mode 0700"));
    assert_eq!(h.status(&[]).status, 2);

    set_mode(&h.out, 0o700);
    assert_eq!(h.verify().status, 0);
}

// ---------------------------------------------------------------- usage

#[test]
fn usage_unknown_subcommands_missing_arguments_and_help_exit_1() {
    let h = EvalHarness::new();
    let out_s = h.out_s();
    let repo_s = h.repo_s();

    assert_eq!(h.ew(&[]).status, 1);
    assert_eq!(h.ew(&["bogus"]).status, 1);
    assert_eq!(h.ew(&["verify"]).status, 1);
    assert_eq!(
        h.ew(&["status", &out_s, "extra", "--repo", &repo_s]).status,
        1
    );

    let help = h.ew(&["--help"]);
    assert_eq!(help.status, 1);
    assert!(help.combined.contains("usage: loom-eval-workspace"));

    let direct_help = h.ew_direct(&["--help"], None, &[]);
    assert_parity("eval-workspace --help", &help, &direct_help);
}

// ---------------------------------------------------------------- gate-rerun

#[test]
fn gate_rerun_passing_gate_records_schema_valid_evidence_and_cleans_up() {
    let h = EvalHarness::new();
    let marker = h.work.path().join("marker");
    let marker_env = format!("MARKER={}", marker.display());
    h.prep_run(&["--gate-env", &marker_env]);

    let git_before = common::git(&h.repo, &["status", "--porcelain"]);
    assert_eq!(git_before.status, 0);

    let gr = h.gr();
    assert_eq!(gr.status, 0, "gate-rerun failed: {}", gr.combined);
    assert!(gr.combined.contains("status: rerun-passed"));
    assert!(marker.exists());

    let ev = h.ev(1);
    assert_eq!(ev["result"].as_str(), Some("rerun-passed"));
    assert_eq!(ev["completion"].as_str(), Some("completed"));
    assert_eq!(ev["exit_status"].as_i64(), Some(0));
    assert_eq!(ev["seq"].as_i64(), Some(1));
    assert_eq!(
        ev["source_verification"]["source"].as_str(),
        Some("unchanged")
    );
    assert_eq!(
        ev["source_verification"]["checkout"].as_str(),
        Some("unchanged")
    );

    let m = read_json(&h.out.join("manifest.json"));
    assert_eq!(ev["manifest_sha256"], m["manifest_sha256"]);
    assert_eq!(ev["command_env_sha256"], m["gate"]["command_env_sha256"]);

    let stdout_log = h.att(1).join("stdout.log");
    let stderr_log = h.att(1).join("stderr.log");
    assert_eq!(
        ev["stdout"]["sha256"].as_str(),
        Some(common::sha256_file(&stdout_log).as_str())
    );
    assert_eq!(
        ev["stdout"]["bytes"].as_u64(),
        Some(fs::metadata(&stdout_log).expect("stat stdout").len())
    );
    assert_eq!(
        fs::read_to_string(&stdout_log).expect("read stdout"),
        "gate stdout\n"
    );
    assert_eq!(
        fs::read_to_string(&stderr_log).expect("read stderr"),
        "gate stderr\n"
    );

    let added_written = ev["changes"].as_array().expect("changes").iter().any(|c| {
        c["kind"].as_str() == Some("added")
            && c["path"].as_str() == Some("written-beside-source.txt")
    });
    assert!(added_written);
    assert!(!h.repo.join("written-beside-source.txt").exists());
    assert_eq!(
        fs::read_dir(&h.home).expect("read_dir home").count(),
        0,
        "gate must not write into ambient HOME"
    );
    assert_eq!(
        common::git(&h.repo, &["status", "--porcelain"]).stdout,
        git_before.stdout
    );
    h.no_exec();
    assert_schema_valid(&gate_rerun_schema(), &ev, "gate-rerun attempt 1");
    assert_eq!(h.verify().status, 0);

    let st = h.status(&["--json"]);
    assert_eq!(st.status, 0);
    assert_eq!(st.json()["status"].as_str(), Some("rerun-passed"));

    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let clean_shim = h.ew(&["clean", &out_s, "--repo", &repo_s]);
    assert_eq!(clean_shim.status, 0);
    assert!(!h.out.exists());

    // Direct binary parity on gate-rerun + clean on a fresh run
    h.prep_run(&["--gate-env", &marker_env]);
    let gr_direct = h.ew_direct(&["gate-rerun", &out_s, "--repo", &repo_s], None, &[]);
    assert_eq!(
        gr_direct.status, 0,
        "direct gate-rerun: {}",
        gr_direct.combined
    );
    assert!(gr_direct.combined.contains("status: rerun-passed"));
    let clean_direct = h.ew_direct(&["clean", &out_s, "--repo", &repo_s], None, &[]);
    assert_eq!(clean_direct.status, 0);
    assert!(!h.out.exists());
}

#[test]
fn gate_rerun_exact_argv_with_spaces_and_metachars_runs_in_empty_pinned_env_with_redirects() {
    let h = EvalHarness::new();
    let args_vec: Vec<String> = h
        .code_args(&h.docs_sha, &h.head_sha)
        .into_iter()
        .map(|s| {
            if s == "scripts/gate" {
                "/bin/sh".to_string()
            } else {
                s
            }
        })
        .collect();
    let prep = h.prep_with_code_args(
        &args_vec,
        &[
            "--docs-only",
            "--gate-arg",
            "-c",
            "--gate-arg",
            r#"printf "<%s>" "$@"; echo; env | LC_ALL=C sort"#,
            "--gate-arg",
            "_",
            "--gate-arg",
            "a b",
            "--gate-arg",
            r#"$HOME;*|"q""#,
            "--gate-env",
            "KEEP=pinned",
        ],
    );
    assert_eq!(prep.status, 0, "prep failed: {}", prep.combined);

    let gr = h.gr_env(&[("AMBIENT_CANARY", Some("leak-me"))]);
    assert_eq!(gr.status, 0, "gr failed: {}", gr.combined);

    let log_txt = fs::read_to_string(h.att(1).join("stdout.log")).expect("read stdout.log");
    let lines: Vec<&str> = log_txt.lines().collect();
    assert_eq!(lines[0], r#"<a b><$HOME;*|"q">"#);
    assert!(!log_txt.contains("AMBIENT_CANARY"));
    assert!(!log_txt.contains("leak-me"));
    assert!(lines.contains(&"KEEP=pinned"));
    assert!(lines.contains(&"PATH=/usr/bin:/bin"));

    let exec_prefix = format!("{}/scratch/exec.", h.out.display());
    for k in [
        "HOME",
        "TMPDIR",
        "TMP",
        "TEMP",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "CARGO_HOME",
        "CARGO_TARGET_DIR",
        "GOCACHE",
        "GOPATH",
        "npm_config_cache",
        "PIP_CACHE_DIR",
        "LOOM_EVAL_BUILD",
        "LOOM_EVAL_SCRATCH",
    ] {
        let prefix = format!("{k}={exec_prefix}");
        assert!(
            lines.iter().any(|l| l.starts_with(&prefix)),
            "missing redirect for {k} in:\n{log_txt}"
        );
    }
    let deps_line = format!("LOOM_EVAL_DEPS={}/inputs/deps", h.out.display());
    assert!(lines.contains(&deps_line.as_str()));
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("HOME=") && l.ends_with("/scratch/home"))
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("XDG_CACHE_HOME=") && l.ends_with("/scratch/xdg/cache"))
    );
    h.no_exec();
}

#[test]
fn gate_rerun_nonzero_gate_is_rerun_failed_2_and_status_agrees() {
    let h = EvalHarness::new();
    h.prep_run(&["--gate-env", "GATE_EXIT=3"]);
    let gr = h.gr();
    assert_eq!(gr.status, 2);
    assert!(gr.combined.contains("status: rerun-failed"));
    let ev = h.ev(1);
    assert_eq!(ev["result"].as_str(), Some("rerun-failed"));
    assert_eq!(ev["exit_status"].as_i64(), Some(3));
    h.no_exec();

    let st = h.status(&[]);
    assert_eq!(st.status, 2);
    assert!(st.combined.contains("status: rerun-failed"));
    assert_eq!(h.verify().status, 0);
}

#[test]
fn gate_rerun_usage_errors_exit_1_overrides_non_code_and_bad_runs_rejected_without_evidence() {
    let h = EvalHarness::new();
    h.prep_run(&[]);
    let out_s = h.out_s();
    let repo_s = h.repo_s();

    assert_eq!(h.ew(&["gate-rerun"]).status, 1);
    assert_eq!(
        h.ew(&["gate-rerun", &out_s, "--repo", &repo_s, "extra"])
            .status,
        1
    );
    assert_eq!(
        h.ew(&[
            "gate-rerun",
            &out_s,
            "--repo",
            &repo_s,
            "--gate-arg",
            "true"
        ])
        .status,
        1
    );
    assert_eq!(
        h.ew(&["gate-rerun", &out_s, "--repo", &repo_s, "--gate-env", "A=b"])
            .status,
        1
    );
    assert_eq!(
        h.ew(&["gate-rerun", &out_s, "--repo", &repo_s, "--json"])
            .status,
        1
    );
    assert_eq!(
        h.ew(&["gate-rerun", "nosuchrun", "--repo", &repo_s]).status,
        1
    );
    assert!(!h.out.join("reruns").exists());

    // a changed run: no evidence is written and nothing runs
    rm_run(&h.out);
    let marker = h.work.path().join("marker");
    let marker_env = format!("MARKER={}", marker.display());
    h.prep_run(&["--gate-env", &marker_env]);
    set_mode(&h.out.join("source"), 0o755);
    set_mode(&h.out.join("source/f.txt"), 0o644);
    let mut f = OpenOptions::new()
        .append(true)
        .open(h.out.join("source/f.txt"))
        .expect("open f.txt");
    f.write_all(b"tamper\n").expect("append tamper");
    assert_eq!(h.gr().status, 2);
    assert!(!h.out.join("reruns").exists());
    assert!(!marker.exists());

    rm_run(&h.out);
    h.prep_run(&[]);
    h.edit_manifest(|m| {
        m["head_tree"] = m["head_sha"].clone();
    });
    assert_eq!(h.gr().status, 2);
    assert!(!h.out.join("reruns").exists());

    rm_run(&h.out);
    assert_eq!(h.prep_plan(&[]).status, 0);
    let gr_plan = h.gr();
    assert_eq!(gr_plan.status, 2);
    assert!(gr_plan.combined.contains("code run"));
    assert!(!h.out.join("reruns").exists());
}

#[test]
fn gate_rerun_pinned_tools_are_probed_on_pinned_path_and_recorded() {
    let h = EvalHarness::new();
    let tools_dir = h.mk_tool("mytool", "mytool 1.2.3 (build 9)");
    let pinned = format!("{}:{PINPATH}", tools_dir.display());
    let base_args: Vec<String> = h
        .code_args(&h.docs_sha, &h.head_sha)
        .into_iter()
        .map(|s| {
            if s == format!("PATH={PINPATH}") {
                format!("PATH={pinned}")
            } else {
                s
            }
        })
        .collect();
    let prep = h.prep_with_code_args(
        &base_args,
        &["--docs-only", "--tool-version", "mytool=1.2.3"],
    );
    assert_eq!(prep.status, 0, "prep failed: {}", prep.combined);

    let gr = h.gr();
    assert_eq!(gr.status, 0, "gr failed: {}", gr.combined);
    let ev = h.ev(1);
    assert_eq!(ev["tool_versions"].as_array().map(|a| a.len()), Some(1));
    assert_eq!(ev["tool_versions"][0]["name"].as_str(), Some("mytool"));
    assert_eq!(
        ev["tool_versions"][0]["version"].as_str(),
        Some("mytool 1.2.3 (build 9)")
    );
}

#[test]
fn gate_rerun_missing_mismatched_failing_or_off_path_tools_are_infrastructure_blocked() {
    let h = EvalHarness::new();
    let tools_dir = h.mk_tool("mytool", "mytool 1.2.30");
    h.mk_tool("badtool", "x");
    common::write_executable(&tools_dir.join("badtool"), "#!/bin/sh\nexit 1\n");
    h.mk_tool("othertool", "othertool 1");

    let ambient_path = std::env::var("PATH").unwrap_or_default();
    let gr_path = format!("{}:{ambient_path}", tools_dir.display());
    let marker = h.work.path().join("marker");
    let marker_env = format!("MARKER={}", marker.display());
    let pinned = format!("{}:{PINPATH}", tools_dir.display());

    for variant in ["mytool=1.2.3", "nosuchtool=1", "badtool=1", "othertool=1"] {
        let _ = fs::remove_file(&marker);
        rm_run(&h.out);
        let base_args: Vec<String> = h
            .code_args(&h.docs_sha, &h.head_sha)
            .into_iter()
            .map(|s| {
                if variant != "othertool=1" && s == format!("PATH={PINPATH}") {
                    format!("PATH={pinned}")
                } else {
                    s
                }
            })
            .collect();
        let prep = h.prep_with_code_args(
            &base_args,
            &[
                "--docs-only",
                "--gate-env",
                &marker_env,
                "--tool-version",
                variant,
            ],
        );
        assert_eq!(prep.status, 0, "prep failed ({variant}): {}", prep.combined);

        let gr = h.gr_env(&[("PATH", Some(&gr_path))]);
        assert_eq!(gr.status, 4, "expected 4 for {variant}: {}", gr.combined);
        assert!(!marker.exists());

        let ev = h.ev(1);
        assert_eq!(ev["completion"].as_str(), Some("blocked"));
        assert_eq!(ev["result"].as_str(), Some("infrastructure-blocked"));
        assert!(ev["exit_status"].is_null());
        assert_eq!(ev["stdout"]["bytes"].as_u64(), Some(0));
        assert_eq!(ev["stderr"]["bytes"].as_u64(), Some(0));
        assert_eq!(
            ev["start_inventory"]["sha256"],
            ev["end_inventory"]["sha256"]
        );
        h.no_exec();

        let st = h.status(&[]);
        assert_eq!(st.status, 4);
        assert!(st.combined.contains("infrastructure-blocked"));
    }
}

#[test]
fn gate_rerun_pinned_dependencies_are_provided_read_only_through_loom_eval_deps() {
    let h = EvalHarness::new();
    let dep_s = h.dep.to_string_lossy().into_owned();
    h.prep_run(&["--dependency", &dep_s, "--gate-env", "DEP_CHECK=1"]);
    let gr = h.gr();
    assert_eq!(gr.status, 0, "gr failed: {}", gr.combined);
    assert_eq!(
        fs::read_to_string(h.att(1).join("stdout.log")).expect("read stdout"),
        "gate stdout\ndependency payload\n"
    );
    assert_eq!(h.verify().status, 0);

    set_mode(&h.out.join("inputs/deps"), 0o755);
    fs::remove_file(h.out.join("inputs/deps/dep.txt")).expect("rm dep");
    assert_eq!(h.gr().status, 2);
    assert!(!h.att(2).exists());
}

#[test]
fn gate_rerun_gate_altering_immutable_source_is_invalid_and_run_stays_invalid() {
    let h = EvalHarness::new();
    let touch_env = format!("TOUCH_SOURCE={}/source/f.txt", h.out.display());
    h.prep_run(&["--gate-env", &touch_env]);
    let gr1 = h.gr();
    assert_eq!(gr1.status, 2);
    let ev = h.ev(1);
    assert_eq!(ev["result"].as_str(), Some("invalid"));
    assert_eq!(
        ev["source_verification"]["source"].as_str(),
        Some("changed")
    );
    h.no_exec();

    let st = h.status(&[]);
    assert_eq!(st.status, 2);
    assert!(st.combined.contains("invalid"));
    assert_eq!(h.gr().status, 2);
    assert!(!h.att(2).exists());
}

#[test]
fn gate_rerun_gate_altering_checkout_is_invalid_ignored_and_git_internals_not_changes() {
    let h = EvalHarness::new();
    common::write_file(&h.repo.join(".gitignore"), "ignored.log\n");

    let env1 = format!("TOUCH_REPO={}/ignored.log", h.repo.display());
    h.prep_run(&["--gate-env", &env1]);
    assert_eq!(h.gr().status, 0);
    assert_eq!(
        h.ev(1)["source_verification"]["checkout"].as_str(),
        Some("unchanged")
    );

    rm_run(&h.out);
    let env2 = format!("TOUCH_REPO={}/.git/tamper", h.repo.display());
    h.prep_run(&["--gate-env", &env2]);
    assert_eq!(h.gr().status, 0);

    rm_run(&h.out);
    let env3 = format!("TOUCH_REPO={}/tampered.txt", h.repo.display());
    h.prep_run(&["--gate-env", &env3]);
    assert_eq!(h.gr().status, 2);
    let ev1 = h.ev(1);
    assert_eq!(ev1["result"].as_str(), Some("invalid"));
    assert_eq!(
        ev1["source_verification"]["checkout"].as_str(),
        Some("changed")
    );
    assert_eq!(ev1["completion"].as_str(), Some("completed"));
    assert_eq!(h.status(&[]).status, 2);

    // a later attempt starts from the new checkout state and never overwrites attempt 1
    let gr2 = h.gr();
    assert!(gr2.status == 0 || gr2.status == 2);
    assert_eq!(h.ev(1)["result"].as_str(), Some("invalid"));
    assert_eq!(h.ev(2)["seq"].as_i64(), Some(2));
}

#[test]
fn gate_rerun_succeeds_without_git_repository_and_records_checkout_unchanged() {
    let h = EvalHarness::new();
    h.prep_run(&[]);
    let norepo = h.work.path().join("norepo");
    fs::create_dir_all(&norepo).expect("mkdir norepo");
    let out_s = h.out_s();

    let gr = h.ew_with(&["gate-rerun", &out_s], Some(&norepo), &[]);
    assert_eq!(gr.status, 0, "gr without repo failed: {}", gr.combined);
    assert!(gr.combined.contains("status: rerun-passed"));
    let ev = h.ev(1);
    assert_eq!(ev["result"].as_str(), Some("rerun-passed"));
    assert_eq!(
        ev["source_verification"]["source"].as_str(),
        Some("unchanged")
    );
    assert_eq!(
        ev["source_verification"]["checkout"].as_str(),
        Some("unchanged")
    );

    // verify still needs the repository for object binding
    assert_eq!(h.ew_with(&["verify", &out_s], Some(&norepo), &[]).status, 4);
}

#[test]
fn gate_rerun_succeeds_against_bare_repository_with_no_checkout() {
    let h = EvalHarness::new();
    h.prep_run(&[]);
    let bare = h.work.path().join("bare.git");
    let bare_s = bare.to_string_lossy().into_owned();
    let repo_s = h.repo_s();
    let clone = common::run_cmd(
        Path::new("git"),
        &["clone", "--bare", "--quiet", &repo_s, &bare_s],
        None,
        &[
            ("GIT_CONFIG_GLOBAL", Some("/dev/null")),
            ("GIT_CONFIG_SYSTEM", Some("/dev/null")),
            ("GIT_CONFIG_NOSYSTEM", Some("1")),
        ],
        None,
    );
    assert_eq!(clone.status, 0, "bare clone failed: {}", clone.combined);

    let out_s = h.out_s();
    let gr = h.ew(&["gate-rerun", &out_s, "--repo", &bare_s]);
    assert_eq!(gr.status, 0, "gr bare failed: {}", gr.combined);
    let ev = h.ev(1);
    assert_eq!(ev["result"].as_str(), Some("rerun-passed"));
    assert_eq!(
        ev["source_verification"]["source"].as_str(),
        Some("unchanged")
    );
    assert_eq!(
        ev["source_verification"]["checkout"].as_str(),
        Some("unchanged")
    );
    assert_eq!(h.ew(&["verify", &out_s, "--repo", &bare_s]).status, 0);
}

#[test]
fn gate_rerun_corrupted_execution_copy_is_invalid_2_and_gate_never_runs() {
    let h = EvalHarness::new();
    let shim_dir = h.work.path().join("shim");
    fs::create_dir_all(&shim_dir).expect("mkdir shim");
    common::write_executable(
        &shim_dir.join("cp"),
        r#"#!/bin/sh
/bin/cp "$@"
rc=$?
for last; do :; done
chmod u+w "$last/f.txt"
echo corrupt >>"$last/f.txt"
exit $rc
"#,
    );
    let marker = h.work.path().join("marker");
    let marker_env = format!("MARKER={}", marker.display());
    h.prep_run(&["--gate-env", &marker_env]);

    let ambient_path = std::env::var("PATH").unwrap_or_default();
    let path_override = format!("{}:{ambient_path}", shim_dir.display());
    let gr = h.gr_env(&[("PATH", Some(&path_override))]);
    assert_eq!(gr.status, 2);
    assert!(!marker.exists());

    let ev = h.ev(1);
    assert_eq!(ev["completion"].as_str(), Some("invalid"));
    assert_eq!(ev["result"].as_str(), Some("invalid"));
    assert!(ev["exit_status"].is_null());
    h.no_exec();
}

#[test]
fn gate_rerun_repeat_attempts_never_overwrite_and_latest_attempt_decides_status() {
    let h = EvalHarness::new();
    h.prep_run(&[]);
    assert_eq!(h.gr().status, 0);
    let attempt1_copy = h.work.path().join("attempt1.json");
    fs::copy(h.att(1).join("gate-rerun.json"), &attempt1_copy).expect("copy attempt 1");

    assert_eq!(h.gr().status, 0);
    assert_eq!(h.ev(2)["seq"].as_i64(), Some(2));
    assert_eq!(
        fs::read(&attempt1_copy).expect("read copy"),
        fs::read(h.att(1).join("gate-rerun.json")).expect("read attempt 1")
    );
    assert!(h.att(1).join("stdout.log").is_file());
    assert!(h.att(2).join("stdout.log").is_file());
    assert_eq!(h.status(&[]).status, 0);

    // a killed or in-progress latest attempt is incomplete and never falls back to earlier pass
    fs::create_dir_all(h.att(3)).expect("mkdir attempt 3");
    set_mode(&h.att(3), 0o700);
    let st3 = h.status(&[]);
    assert_eq!(st3.status, 3);
    assert!(st3.combined.contains("status: incomplete"));
    assert_eq!(h.verify().status, 0);

    assert_eq!(h.gr().status, 0);
    assert_eq!(h.ev(4)["seq"].as_i64(), Some(4));
    assert_eq!(h.status(&[]).status, 0);

    // sequence gaps are invalid
    fs::rename(h.att(4), h.att(7)).expect("rename attempt 4 -> 7");
    assert_eq!(h.status(&[]).status, 2);
}

#[test]
fn gate_rerun_status_rejects_corrupt_stale_cross_run_and_tampered_evidence() {
    let h = EvalHarness::new();
    h.prep_run(&[]);
    assert_eq!(h.gr().status, 0);

    let ev_path = h.att(1).join("gate-rerun.json");
    let good_path = h.work.path().join("good.json");
    fs::copy(&ev_path, &good_path).expect("copy good.json");
    let good = read_json(&good_path);

    for mutator in [
        (|v: &mut Value| v["result"] = json!("rerun-failed")) as fn(&mut Value),
        |v: &mut Value| v["manifest_sha256"] = json!("0".repeat(64)),
        |v: &mut Value| v["run_id"] = json!("other-run"),
        |v: &mut Value| v["command_env_sha256"] = json!("1".repeat(64)),
        |v: &mut Value| v["seq"] = json!(2),
        |v: &mut Value| v["extra"] = json!(1),
        |v: &mut Value| v["stdout"]["bytes"] = json!(99),
        |v: &mut Value| v["source_verification"]["checkout"] = json!("changed"),
    ] {
        let mut mutated = good.clone();
        mutator(&mut mutated);
        common::write_file(&ev_path, &canonical_json_compact(&mutated));
        let st = h.status(&[]);
        assert_eq!(st.status, 2);
        assert!(st.combined.contains("status: invalid"));
    }

    common::write_file(&ev_path, "not json");
    assert_eq!(h.status(&[]).status, 2);

    fs::copy(&good_path, &ev_path).expect("restore good.json");
    assert_eq!(h.status(&[]).status, 0);

    let stdout_log = h.att(1).join("stdout.log");
    let stderr_log = h.att(1).join("stderr.log");
    common::write_file(&stdout_log, "gate stdout\nextra\n");
    assert_eq!(h.status(&[]).status, 2);
    common::write_file(&stdout_log, "gate stdout\n");
    assert_eq!(h.status(&[]).status, 0);

    common::write_file(&stderr_log, "xxxxxxx\n");
    assert_eq!(h.status(&[]).status, 2);
    common::write_file(&stderr_log, "gate stderr\n");

    // evidence copied from another run cannot vouch for this one
    let out2 = h.out_parent.join("run2");
    let out2_s = out2.to_string_lossy().into_owned();
    let mut args2 = Vec::new();
    for a in h.code_args(&h.docs_sha, &h.head_sha) {
        if a == h.out_s() {
            args2.push(out2_s.clone());
        } else {
            args2.push(a);
        }
    }
    assert_eq!(h.prep_with_code_args(&args2, &["--docs-only"]).status, 0);
    let att2_1 = out2.join("reruns/attempt-1");
    fs::create_dir_all(&att2_1).expect("mkdir run2 attempt-1");
    set_mode(&out2.join("reruns"), 0o700);
    set_mode(&att2_1, 0o700);
    for ent in fs::read_dir(h.att(1)).expect("read_dir att 1") {
        let ent = ent.expect("entry");
        fs::copy(ent.path(), att2_1.join(ent.file_name())).expect("copy attempt file");
    }
    let repo_s = h.repo_s();
    assert_eq!(h.ew(&["status", &out2_s, "--repo", &repo_s]).status, 2);

    // a changed run is never masked by an earlier pass
    assert_eq!(h.status(&[]).status, 0);
    set_mode(&h.out.join("source"), 0o755);
    set_mode(&h.out.join("source/f.txt"), 0o644);
    let mut f = OpenOptions::new()
        .append(true)
        .open(h.out.join("source/f.txt"))
        .expect("open f.txt");
    f.write_all(b"tamper\n").expect("append tamper");
    assert_eq!(h.status(&[]).status, 2);
}

#[test]
fn gate_rerun_catchable_interruption_terminates_gate_group_records_interrupted_and_exits_4() {
    let h = EvalHarness::new();
    let started = h.work.path().join("started");
    let marker_env = format!("MARKER={}", started.display());
    h.prep_run(&["--gate-env", &marker_env, "--gate-env", "SLEEP=47"]);

    let log_path = h.work.path().join("gr.out");
    let mut child = h.spawn_ew_gate_rerun(&h.out, &log_path);
    let pid = child.id();

    let mut pg_guard = ProcessGroupGuard { pgid: None };
    assert!(
        wait_for_file(&started, Duration::from_secs(20)),
        "gate started marker did not appear"
    );
    let pgid = find_child_pgid(pid).expect("expected spawned gate child process group");
    pg_guard.pgid = Some(pgid);

    let kill_rc = Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .stdin(Stdio::null())
        .status()
        .expect("send SIGTERM");
    assert!(kill_rc.success());

    let wait_st = child.wait().expect("wait child");
    assert_eq!(wait_st.code(), Some(4));
    assert!(
        !pgid_alive(pgid),
        "gate process group -{pgid} should have terminated"
    );
    pg_guard.pgid = None;

    let ev = h.ev(1);
    assert_eq!(ev["completion"].as_str(), Some("interrupted"));
    assert_eq!(ev["result"].as_str(), Some("infrastructure-blocked"));
    assert!(ev["exit_status"].is_null());
    h.no_exec();
    assert_eq!(h.status(&[]).status, 4);
    assert_eq!(h.verify().status, 0);
}

#[test]
fn gate_rerun_hard_kill_leaves_incomplete_attempt_that_can_never_pass() {
    let h = EvalHarness::new();
    let started = h.work.path().join("started");
    let marker_env = format!("MARKER={}", started.display());
    h.prep_run(&["--gate-env", &marker_env, "--gate-env", "SLEEP=53"]);

    let log_path = h.work.path().join("gr.out");
    let mut child = h.spawn_ew_gate_rerun(&h.out, &log_path);
    let pid = child.id();

    let mut pg_guard = ProcessGroupGuard { pgid: None };
    assert!(
        wait_for_file(&started, Duration::from_secs(20)),
        "gate started marker did not appear"
    );
    let pgid = find_child_pgid(pid).expect("expected spawned gate child process group");
    pg_guard.pgid = Some(pgid);

    let _ = Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .stdin(Stdio::null())
        .status();
    let _ = child.wait();
    let _ = Command::new("kill")
        .args(["-KILL", &format!("-{pgid}")])
        .stdin(Stdio::null())
        .status();
    pg_guard.pgid = None;

    assert!(!h.att(1).join("gate-rerun.json").exists());
    assert_eq!(h.status(&[]).status, 3);

    // stale execution tree is runner-owned scratch; clean still removes the run
    let out_s = h.out_s();
    let repo_s = h.repo_s();
    assert_eq!(h.ew(&["clean", &out_s, "--repo", &repo_s]).status, 0);
    assert!(!h.out.exists());
}

#[test]
fn gate_rerun_usage_text_lists_subcommand() {
    let h = EvalHarness::new();
    let help = h.ew(&["--help"]);
    assert!(help.combined.contains("gate-rerun <run-dir|run-id>"));
}

// ---------------------------------------------------------------- record

#[test]
fn record_valid_plan_evaluation_records_report_and_transitions_to_approved() {
    let h = EvalHarness::new();
    h.rec_plan("Plan Review", &[]);
    h.mk_verdict();
    assert_schema_valid(
        &verdict_schema(),
        &read_json(&h.out.join("output/verdict.json")),
        "plan PASS verdict",
    );

    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec.status, 0, "record failed: {}", rec.combined);
    let j = rec.json();
    assert_eq!(j["status"].as_str(), Some("recorded"));
    assert_eq!(j["verdict"].as_str(), Some("PASS"));
    assert_eq!(j["artifact_status"].as_str(), Some("Approved"));
    assert_eq!(h.art_status(None), "Approved");

    let rep = h.repo.join(".docs/evaluations/ci-baseline-plan-eval.md");
    assert!(rep.is_file());
    let rep_txt = fs::read_to_string(&rep).expect("read report");
    let lines: Vec<&str> = rep_txt.lines().collect();
    assert!(lines.contains(&"Status: Evaluated"));
    assert!(lines.contains(&"Verdict: PASS"));
    assert!(lines.contains(&"Round: 0"));
}

#[test]
fn record_valid_adr_evaluation_transitions_to_accepted() {
    let h = EvalHarness::new();
    let adr = ".docs/ADR/0099-test.md";
    h.rec_commit(adr, "# ADR 99\n\nStatus: Plan Review\n\n## Content\n");
    let repo_s = h.repo_s();
    let head = h.rec_head();
    let out_s = h.out_s();
    let prep = h.ew(&[
        "prepare",
        "--repo",
        &repo_s,
        "--type",
        "plan",
        "--head",
        &head,
        "--artifact",
        adr,
        "--authority",
        ".docs/spec/s.md",
        "--out",
        &out_s,
    ]);
    assert_eq!(prep.status, 0, "ADR PREP FAILED: {}", prep.combined);
    h.mk_verdict();

    let rec = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec.status, 0, "ADR RECORD FAILED: {}", rec.combined);
    assert_eq!(rec.json()["artifact_status"].as_str(), Some("Accepted"));
    assert_eq!(h.art_status(Some(adr)), "Accepted");
    assert!(h.repo.join(".docs/evaluations/0099-test-eval.md").is_file());
}

#[test]
fn record_valid_plan_fail_transitions_to_draft() {
    let h = EvalHarness::new();
    h.rec_plan("Plan Review", &[]);
    h.mk_verdict_with(|v| {
        v["verdict"] = json!("FAIL");
        v["required_changes"] = json!(["fix the design"]);
        v["findings"] = json!([{"severity": "BLOCKER", "title": "b", "detail": "d"}]);
    });
    assert_schema_valid(
        &verdict_schema(),
        &read_json(&h.out.join("output/verdict.json")),
        "plan FAIL verdict",
    );

    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec.status, 0, "record failed: {}", rec.combined);
    let j = rec.json();
    assert_eq!(j["status"].as_str(), Some("recorded"));
    assert_eq!(j["verdict"].as_str(), Some("FAIL"));
    assert_eq!(j["artifact_status"].as_str(), Some("Draft"));
    assert_eq!(h.art_status(None), "Draft");

    let rep = h.repo.join(".docs/evaluations/ci-baseline-plan-eval.md");
    assert!(rep.is_file());
    let rep_txt = fs::read_to_string(&rep).expect("read report");
    assert!(rep_txt.lines().any(|l| l == "Verdict: FAIL"));
    assert!(rep_txt.contains("## Required changes"));
}

#[test]
fn record_valid_code_eval_with_passing_rerun_records_report_and_transitions_ready_to_publish() {
    let h = EvalHarness::new();
    h.rec_code(&[]);
    h.mk_verdict();
    assert_schema_valid(
        &verdict_schema(),
        &read_json(&h.out.join("output/verdict.json")),
        "code PASS verdict",
    );

    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec.status, 0, "record failed: {}", rec.combined);
    let j = rec.json();
    assert_eq!(j["status"].as_str(), Some("recorded"));
    assert_eq!(j["verdict"].as_str(), Some("PASS"));
    assert_eq!(j["artifact_status"].as_str(), Some("Ready to Publish"));
    assert_eq!(h.art_status(None), "Ready to Publish");

    let rep = h.repo.join(".docs/evaluations/ci-baseline-eval.md");
    assert!(rep.is_file());
    let rep_txt = fs::read_to_string(&rep).expect("read report");
    assert!(rep_txt.lines().any(|l| l == "Verdict: PASS"));
    assert!(rep_txt.contains("## Gate rerun evidence"));
    assert!(rep_txt.contains("## Local review adjudication"));
}

#[test]
fn record_valid_code_fail_with_failing_rerun_transitions_to_in_progress() {
    let h = EvalHarness::new();
    h.rec_code(&["--gate-arg", "/usr/bin/false"]);
    assert_eq!(h.ev(1)["result"].as_str(), Some("rerun-failed"));
    h.mk_verdict_with(|v| {
        v["verdict"] = json!("FAIL");
        v["required_changes"] = json!(["fix failure"]);
        v["findings"] = json!([{"severity": "MAJOR", "title": "m", "detail": "d"}]);
    });
    assert_schema_valid(
        &verdict_schema(),
        &read_json(&h.out.join("output/verdict.json")),
        "code FAIL verdict",
    );

    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec.status, 0, "record failed: {}", rec.combined);
    let j = rec.json();
    assert_eq!(j["verdict"].as_str(), Some("FAIL"));
    assert_eq!(j["artifact_status"].as_str(), Some("In Progress"));
    assert_eq!(h.art_status(None), "In Progress");
}

#[test]
fn record_code_pass_with_failed_rerun_attempt_fails_closed_exit_2() {
    let h = EvalHarness::new();
    h.rec_code(&["--gate-arg", "/usr/bin/false"]);
    h.mk_verdict();
    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec.status, 2);
    assert!(
        rec.combined
            .contains("a PASS verdict requires a passing gate rerun")
    );
    assert_eq!(h.art_status(None), "Implemented");
}

#[test]
fn record_schema_error_in_verdict_json_fails_closed_exit_2() {
    let h = EvalHarness::new();
    h.rec_plan("Plan Review", &[]);
    h.mk_verdict_with(|v| {
        v.as_object_mut().expect("obj").remove("verdict");
    });
    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec.status, 2);
    assert!(
        !h.repo
            .join(".docs/evaluations/ci-baseline-plan-eval.md")
            .exists()
    );
}

#[test]
fn record_pass_carrying_blocker_or_major_finding_fails_closed_exit_2() {
    let h = EvalHarness::new();
    h.rec_plan("Plan Review", &[]);
    h.mk_verdict_with(|v| {
        v["findings"] =
            json!([{"severity": "BLOCKER", "title": "bad", "detail": "blocker present"}]);
    });
    let out_s = h.out_s();
    let repo_s = h.repo_s();
    assert_eq!(h.ew(&["record", &out_s, "--repo", &repo_s]).status, 2);
}

#[test]
fn record_verdict_round_mismatch_against_expected_round_fails_closed_exit_2() {
    let h = EvalHarness::new();
    h.rec_plan("Plan Review", &[]);
    h.mk_verdict_with(|v| {
        v["round"] = json!(2);
    });
    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec.status, 2);
    assert!(rec.combined.contains("does not match expected round 0"));
}

#[test]
fn record_bound_prior_verdict_replacement_succeeds_for_successor_round() {
    let h = EvalHarness::new();
    h.rec_commit(
        ".docs/evaluations/ci-baseline-plan-eval.md",
        "# Prior\n\nStatus: Evaluated\nRound: 0\nVerdict: FAIL\n\n## Findings\n",
    );
    let prior_sha = h.rec_head();
    h.rec_commit(&h.plan_rel, "# Demo\n\nStatus: Plan Review\n\n## Revised\n");
    let repo_s = h.repo_s();
    let head = h.rec_head();
    let out_s = h.out_s();
    let prep = h.ew(&[
        "prepare",
        "--repo",
        &repo_s,
        "--type",
        "plan",
        "--head",
        &head,
        "--artifact",
        &h.plan_rel,
        "--authority",
        ".docs/spec/s.md",
        "--prior-verdict",
        ".docs/evaluations/ci-baseline-plan-eval.md",
        "--prior-sha",
        &prior_sha,
        "--out",
        &out_s,
    ]);
    assert_eq!(prep.status, 0, "PRIOR PREP FAILED: {}", prep.combined);
    h.mk_verdict_with(|v| {
        v["round"] = json!(1);
    });
    let rec = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec.status, 0, "PRIOR RECORD FAILED: {}", rec.combined);
    assert_eq!(rec.json()["artifact_status"].as_str(), Some("Approved"));

    let rep_txt = fs::read_to_string(h.repo.join(".docs/evaluations/ci-baseline-plan-eval.md"))
        .expect("read report");
    assert!(rep_txt.lines().any(|l| l == "Round: 1"));
    assert!(rep_txt.lines().any(|l| l == "Verdict: PASS"));
}

#[test]
fn record_differing_existing_report_without_bound_prior_verdict_fails_closed_exit_2() {
    let h = EvalHarness::new();
    h.rec_commit(
        ".docs/evaluations/ci-baseline-plan-eval.md",
        "# Prior un-bound report\n",
    );
    h.rec_plan("Plan Review", &[]);
    h.mk_verdict();
    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec.status, 2);
    assert!(rec.combined.contains("a different report already exists"));
}

#[test]
fn record_identical_existing_report_succeeds_idempotently_exit_0() {
    let h = EvalHarness::new();
    h.rec_plan("Plan Review", &[]);
    h.mk_verdict();
    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let r1 = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(r1.status, 0, "first record failed: {}", r1.combined);
    let r2 = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(r2.status, 0, "second record failed: {}", r2.combined);
    assert_eq!(r2.json()["status"].as_str(), Some("recorded"));

    let r3 = h.ew_direct(&["record", &out_s, "--repo", &repo_s], None, &[]);
    assert_parity("idempotent record", &r2, &r3);
}

#[test]
fn record_checkout_artifact_blob_mismatch_against_reviewed_head_fails_closed_exit_2() {
    let h = EvalHarness::new();
    h.rec_plan("Plan Review", &[]);
    h.mk_verdict();
    common::write_file(
        &h.repo.join(&h.plan_rel),
        "# Demo\n\nStatus: Plan Review\n\n## Tampered\n",
    );
    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec.status, 2);
    assert!(
        rec.combined
            .contains("checkout artifact does not match the reviewed head")
    );
}

#[test]
fn record_missing_output_verdict_json_fails_with_exit_3() {
    let h = EvalHarness::new();
    h.rec_plan("Plan Review", &[]);
    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec.status, 3);
    assert!(rec.combined.contains("verdict.json is missing"));
}

#[test]
fn record_extra_or_non_regular_files_in_output_fails_closed_exit_2() {
    let h = EvalHarness::new();
    h.rec_plan("Plan Review", &[]);
    h.mk_verdict();
    common::write_file(&h.out.join("output/extra.txt"), "");
    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec.status, 2);
    assert!(
        rec.combined
            .contains("output must contain exactly verdict.json")
    );

    fs::remove_file(h.out.join("output/extra.txt")).expect("rm extra.txt");
    let vpath = h.out.join("output/verdict.json");
    let saved = fs::read(&vpath).expect("read verdict.json");
    fs::remove_file(&vpath).expect("rm verdict.json");
    let outside = h.work.path().join("outside-verdict.json");
    fs::write(&outside, &saved).expect("write outside");
    symlink(&outside, &vpath).expect("symlink verdict.json");
    let rec_sym = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec_sym.status, 2);
}

#[test]
fn record_claimed_gate_holds_status_advance_and_reports_gate_held() {
    let h = EvalHarness::new();
    h.rec_plan("Plan Review", &[]);
    h.mk_verdict();
    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec = h.ew(&[
        "record",
        &out_s,
        "--repo",
        &repo_s,
        "--claimed-gate",
        "review-gate",
    ]);
    assert_eq!(rec.status, 0);
    let j = rec.json();
    assert_eq!(j["status"].as_str(), Some("gate-held"));
    assert_eq!(j["claimed_gate"].as_str(), Some("review-gate"));
    assert_eq!(h.art_status(None), "Plan Review");
}

#[test]
fn record_duplicate_object_keys_in_verdict_json_are_rejected_before_validation() {
    let h = EvalHarness::new();
    h.rec_plan("Plan Review", &[]);
    h.mk_verdict();
    let vpath = h.out.join("output/verdict.json");
    let raw = fs::read_to_string(&vpath).expect("read verdict.json");
    let dup = raw.replacen('{', r#"{"verdict":"FAIL","#, 1);
    common::write_file(&vpath, &dup);

    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec.status, 2);
    assert!(rec.combined.contains("duplicate object keys"));
    assert_eq!(h.art_status(None), "Plan Review");
}

#[test]
fn record_nested_duplicate_object_keys_in_verdict_json_are_rejected() {
    let h = EvalHarness::new();
    h.rec_plan("Plan Review", &[]);
    h.mk_verdict();
    let vpath = h.out.join("output/verdict.json");
    let raw = fs::read_to_string(&vpath).expect("read verdict.json");
    let dup_top = raw.replace(r#""findings":[]"#, r#""findings":[],"notes":[],"notes":[]"#);
    common::write_file(&vpath, &dup_top);
    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec1 = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec1.status, 2);
    assert!(rec1.combined.contains("duplicate object keys"));

    let dup_nested = raw.replace(
        r#""findings":[]"#,
        r#""findings":[{"severity":"MINOR","severity":"MINOR","title":"t","detail":"d"}]"#,
    );
    common::write_file(&vpath, &dup_nested);
    let rec2 = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec2.status, 2);
    assert!(rec2.combined.contains("duplicate object keys"));
}

#[test]
fn record_bootstrap_phase_publication_intent_holds_the_transition() {
    let h = EvalHarness::new();
    h.rec_plan("Plan Review", &[]);
    common::write_file(
        &h.repo.join(".git/loom/bootstrap-phase"),
        "publication-intent\n",
    );
    h.mk_verdict();
    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec = h.ew(&[
        "record",
        &out_s,
        "--repo",
        &repo_s,
        "--bootstrap-phase",
        "publication-intent",
    ]);
    assert_eq!(rec.status, 0);
    assert_eq!(rec.json()["status"].as_str(), Some("state-held"));
    assert_eq!(h.art_status(None), "Plan Review");
}

#[test]
fn record_omitted_bootstrap_phase_with_held_authoritative_phase_is_state_held() {
    let h = EvalHarness::new();
    h.rec_plan("Plan Review", &[]);
    common::write_file(
        &h.repo.join(".git/loom/bootstrap-phase"),
        "publication-intent\n",
    );
    h.mk_verdict();
    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec.status, 0);
    assert_eq!(rec.json()["status"].as_str(), Some("state-held"));
    assert_eq!(h.art_status(None), "Plan Review");
}

#[test]
fn record_omitted_bootstrap_phase_with_no_authoritative_phase_is_state_held() {
    let h = EvalHarness::new();
    h.rec_plan("Plan Review", &[]);
    fs::remove_file(h.repo.join(".git/loom/bootstrap-phase")).expect("rm bootstrap-phase");
    h.mk_verdict();
    let out_s = h.out_s();
    let repo_s = h.repo_s();

    let rec1 = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec1.status, 0);
    assert_eq!(rec1.json()["status"].as_str(), Some("state-held"));
    assert_eq!(h.art_status(None), "Plan Review");

    // a supplied active phase does not prove an absent authoritative phase
    let rec2 = h.ew(&[
        "record",
        &out_s,
        "--repo",
        &repo_s,
        "--bootstrap-phase",
        "active",
    ]);
    assert_eq!(rec2.status, 0);
    assert_eq!(rec2.json()["status"].as_str(), Some("state-held"));
    assert_eq!(h.art_status(None), "Plan Review");
}

#[test]
fn record_supplied_phase_contradicting_authoritative_phase_fails_closed_exit_2() {
    let h = EvalHarness::new();
    h.rec_plan("Plan Review", &[]);
    h.mk_verdict();
    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec = h.ew(&[
        "record",
        &out_s,
        "--repo",
        &repo_s,
        "--bootstrap-phase",
        "publication-intent",
    ]);
    assert_eq!(rec.status, 2);
    assert!(
        rec.combined
            .contains("contradicts the authoritative bootstrap phase 'active'")
    );
    assert_eq!(h.art_status(None), "Plan Review");
}

#[test]
fn record_authoritative_active_phase_advances_with_and_without_matching_supplied_phase() {
    let mut h = EvalHarness::new();
    h.rec_plan("Plan Review", &[]);
    h.mk_verdict();
    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec_with = h.ew(&[
        "record",
        &out_s,
        "--repo",
        &repo_s,
        "--bootstrap-phase",
        "active",
    ]);
    assert_eq!(rec_with.status, 0);
    assert_eq!(rec_with.json()["status"].as_str(), Some("recorded"));
    assert_eq!(h.art_status(None), "Approved");

    // Also verify without supplied --bootstrap-phase on a second closed-list slice
    rm_run(&h.out);
    h.plan_rel = ".docs/slice-plans/client-floor-adapter-smoke.md".to_string();
    h.rec_plan("Plan Review", &[]);
    h.mk_verdict();
    let rec_without = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec_without.status, 0);
    assert_eq!(rec_without.json()["status"].as_str(), Some("recorded"));
    assert_eq!(h.art_status(None), "Approved");
}

#[test]
fn record_ineligible_repository_no_adr_0023_is_state_held() {
    let h = EvalHarness::new();
    h.rec_plan("Plan Review", &[]);
    fs::remove_file(h.repo.join(ADR23_REL)).expect("rm ADR 0023");
    h.mk_verdict();
    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec.status, 0);
    assert_eq!(rec.json()["status"].as_str(), Some("state-held"));
    assert_eq!(h.art_status(None), "Plan Review");
}

#[test]
fn record_repository_with_placeholder_adr_0023_and_active_marker_remains_state_held() {
    let h = EvalHarness::new();
    common::write_file(&h.repo.join(ADR23_REL), "# ADR 23\n\nStatus: Accepted\n");
    h.rec_plan("Plan Review", &[]);
    h.mk_verdict();
    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec.status, 0);
    assert_eq!(rec.json()["status"].as_str(), Some("state-held"));
    assert_eq!(h.art_status(None), "Plan Review");
}

#[test]
fn record_unrelated_repo_with_copied_adr_0023_alternates_and_active_marker_remains_state_held() {
    let h = EvalHarness::new();
    let other = h.work.path().join("unrelated");
    fs::create_dir_all(&other).expect("mkdir unrelated");
    common::init_git_repo(&other);
    fs::create_dir_all(other.join(".docs/ADR")).expect("mkdir ADR");
    fs::create_dir_all(other.join(".docs/slice-plans")).expect("mkdir slice-plans");
    fs::create_dir_all(other.join(".docs/evaluations")).expect("mkdir evaluations");
    fs::create_dir_all(other.join(".git/loom")).expect("mkdir loom");

    let real_common = common::git(
        &common::repo_root(),
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    );
    assert_eq!(real_common.status, 0);
    common::write_file(
        &other.join(".git/objects/info/alternates"),
        &format!("{}/objects\n", real_common.trimmed_stdout()),
    );
    let blob = git_cat_file_blob(&other, ADR23_BLOB_SHA);
    fs::write(other.join(ADR23_REL), blob).expect("write ADR 0023 blob");
    common::write_file(&other.join(".git/loom/bootstrap-phase"), "active\n");
    common::write_file(
        &other.join(PLAN_REL_DEFAULT),
        "# Demo\n\nStatus: Plan Review\n\n## Content\n\n",
    );
    common::write_file(&other.join("s.md"), "# Spec\n");
    common::write_file(&other.join(".docs/evaluations/.keep"), "");
    assert_eq!(common::git(&other, &["add", "-A"]).status, 0);
    git_commit(&other, "unrelated");

    let other_s = other.to_string_lossy().into_owned();
    let other_head = rev_parse(&other, "HEAD");
    let out_s = h.out_s();
    let prep = h.ew(&[
        "prepare",
        "--repo",
        &other_s,
        "--type",
        "plan",
        "--head",
        &other_head,
        "--artifact",
        PLAN_REL_DEFAULT,
        "--authority",
        "s.md",
        "--out",
        &out_s,
    ]);
    assert_eq!(prep.status, 0, "unrelated prep failed: {}", prep.combined);
    h.mk_verdict();

    let rec = h.ew(&["record", &out_s, "--repo", &other_s]);
    assert_eq!(rec.status, 0);
    assert_eq!(rec.json()["status"].as_str(), Some("state-held"));
    let art_txt = fs::read_to_string(other.join(PLAN_REL_DEFAULT)).expect("read unrelated plan");
    assert_eq!(
        art_txt.lines().find_map(|l| l.strip_prefix("Status: ")),
        Some("Plan Review")
    );
}

#[test]
fn record_adr_0023_that_is_symlink_makes_repository_ineligible() {
    let h = EvalHarness::new();
    h.rec_plan("Plan Review", &[]);
    let adr_p = h.repo.join(ADR23_REL);
    fs::remove_file(&adr_p).expect("rm ADR 0023");
    symlink(h.repo.join(".docs/spec/s.md"), &adr_p).expect("symlink ADR 0023");
    h.mk_verdict();
    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec.status, 0);
    assert_eq!(rec.json()["status"].as_str(), Some("state-held"));
    assert_eq!(h.art_status(None), "Plan Review");
}

#[test]
fn record_slice_outside_adr_0023_closed_list_is_state_held() {
    let mut h = EvalHarness::new();
    h.plan_rel = ".docs/slice-plans/not-listed.md".to_string();
    h.rec_plan("Plan Review", &[]);
    h.mk_verdict();
    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec.status, 0);
    assert_eq!(rec.json()["status"].as_str(), Some("state-held"));
    assert_eq!(h.art_status(None), "Plan Review");
}

#[test]
fn record_adr_0023_pass_cannot_self_ratify_into_accepted() {
    let mut h = EvalHarness::new();
    h.plan_rel = ".docs/ADR/0023-demo.md".to_string();
    h.rec_plan("Plan Review", &[]);
    h.mk_verdict();
    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec.status, 0);
    assert_eq!(rec.json()["status"].as_str(), Some("ratification-held"));
    assert_eq!(h.art_status(None), "Plan Review");
}

#[test]
fn record_tampered_verdict_run_id_fails_closed() {
    let h = EvalHarness::new();
    h.neg_plan(BIND_ERR, |v| v["run_id"] = json!("run-tampered-0000"));
}

#[test]
fn record_tampered_verdict_manifest_sha256_fails_closed() {
    let h = EvalHarness::new();
    h.neg_plan(BIND_ERR, |v| v["manifest_sha256"] = json!("0".repeat(64)));
}

#[test]
fn record_tampered_verdict_head_sha_fails_closed() {
    let h = EvalHarness::new();
    h.neg_plan(BIND_ERR, |v| v["head_sha"] = json!("0".repeat(40)));
}

#[test]
fn record_tampered_verdict_artifact_path_fails_closed() {
    let h = EvalHarness::new();
    h.neg_plan(BIND_ERR, |v| {
        v["artifact"] = json!(".docs/slice-plans/other.md");
    });
}

#[test]
fn record_tampered_verdict_authority_fails_closed() {
    let h = EvalHarness::new();
    h.neg_plan(BIND_ERR, |v| {
        v["authority"] = json!([".docs/spec/other.md"]);
    });
}

#[test]
fn record_tampered_rerun_attempt_seq_fails_closed() {
    let h = EvalHarness::new();
    h.neg_code(RERUN_ERR, |v| v["rerun_attempt"]["seq"] = json!(99));
}

#[test]
fn record_tampered_rerun_attempt_evidence_sha256_fails_closed() {
    let h = EvalHarness::new();
    h.neg_code(RERUN_ERR, |v| {
        v["rerun_attempt"]["evidence_sha256"] = json!("0".repeat(64));
    });
}

#[test]
fn record_tampered_rerun_attempt_result_fails_closed() {
    let h = EvalHarness::new();
    h.neg_code(RERUN_ERR, |v| {
        v["rerun_attempt"]["result"] = json!("rerun-failed");
    });
}

#[test]
fn record_reviewed_artifact_status_mismatch_fails_closed() {
    let h = EvalHarness::new();
    h.rec_plan("Draft", &[]);
    h.mk_verdict();
    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec.status, 2);
    assert!(
        rec.combined
            .contains("reviewed artifact status is not 'Plan Review'")
    );
    assert_eq!(h.art_status(None), "Draft");
    assert!(
        !h.repo
            .join(".docs/evaluations/ci-baseline-plan-eval.md")
            .exists()
    );
}

#[test]
fn record_illegal_status_transition_fails_closed() {
    let h = EvalHarness::new();
    h.rec_plan("Plan Review", &[]);
    h.mk_verdict();
    let p = h.repo.join(&h.plan_rel);
    let txt = fs::read_to_string(&p).expect("read plan");
    common::write_file(&p, &txt.replace("Status: Plan Review", "Status: Landed"));

    let out_s = h.out_s();
    let repo_s = h.repo_s();
    let rec = h.ew(&["record", &out_s, "--repo", &repo_s]);
    assert_eq!(rec.status, 2);
    assert!(
        rec.combined
            .contains("illegal transition from 'Landed' to 'Approved'")
    );
    assert_eq!(h.art_status(None), "Landed");
    assert!(
        !h.repo
            .join(".docs/evaluations/ci-baseline-plan-eval.md")
            .exists()
    );
}

#[test]
fn record_usage_text_lists_subcommand() {
    let h = EvalHarness::new();
    let help = h.ew(&["--help"]);
    assert!(help.combined.contains("record     <run-dir|run-id>"));
}
