use crate::common;

use loom::util::sha256_bytes;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const SHIM_REL_PATH: &str = "plugins/loom/bin/loom-review";
const FINDERS: [&str; 3] = [
    "review-correctness/v1",
    "review-tests/v1",
    "review-security/v1",
];

fn asset_of(finder_id: &str) -> PathBuf {
    let filename = format!("{}.md", finder_id.replace('/', "-"));
    common::repo_root()
        .join("plugins/loom/finders")
        .join(filename)
}

fn pin_of(finder_id: &str) -> String {
    common::sha256_file(&asset_of(finder_id))
}

fn schemas_dir() -> PathBuf {
    common::repo_root().join("plugins/loom/schemas")
}

fn rfile(run: &Path, finder_id: &str) -> PathBuf {
    run.join("results")
        .join(format!("{}.json", finder_id.replace('/', "__")))
}

fn canonical_json_sha256(val: &Value) -> String {
    let mut s = serde_json::to_string(val).expect("serialize canonical JSON");
    s.push('\n');
    sha256_bytes(s.as_bytes())
}

fn write_json_compact(path: &Path, val: &Value) {
    let mut s = serde_json::to_string(val).expect("serialize compact JSON");
    s.push('\n');
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .unwrap_or_else(|e| panic!("failed to create parent {}: {e}", parent.display()));
    }
    fs::write(path, s).unwrap_or_else(|e| panic!("failed to write {}: {e}", path.display()));
}

fn make_finding(
    id: &str,
    finder: &str,
    file: &str,
    line: Option<i64>,
    line_end: Option<i64>,
) -> Value {
    let mut obj = json!({
        "id": id,
        "finder": finder,
        "confidence": 0.8,
        "severity": "MAJOR",
        "file": file,
        "claim": "claim\ntext",
        "evidence": "evidence",
        "verification": "verify it",
    });
    if let Some(l) = line {
        obj["line"] = json!(l);
    }
    if let Some(le) = line_end {
        obj["line_end"] = json!(le);
    }
    obj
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

fn git_commit(repo: &Path, message: &str, allow_empty: bool) {
    let mut args = vec!["commit", "-q"];
    if allow_empty {
        args.push("--allow-empty");
    }
    args.extend(["-m", message]);
    let out = common::git_env(
        repo,
        &args,
        &[
            ("GIT_AUTHOR_NAME", Some("Test")),
            ("GIT_AUTHOR_EMAIL", Some("test@example.com")),
            ("GIT_COMMITTER_NAME", Some("Test")),
            ("GIT_COMMITTER_EMAIL", Some("test@example.com")),
        ],
    );
    assert_eq!(
        out.status, 0,
        "git commit '{message}' failed: {}",
        out.combined
    );
}

fn rev_parse(repo: &Path, rev: &str) -> String {
    let out = common::git(repo, &["rev-parse", rev]);
    assert_eq!(
        out.status, 0,
        "git rev-parse {rev} failed: {}",
        out.combined
    );
    out.trimmed_stdout().to_string()
}

fn git_diff_canonical(repo: &Path, base: &str, head: &str) -> Vec<u8> {
    let out = common::git(
        repo,
        &[
            "diff",
            "--binary",
            "--full-index",
            "-M",
            "-C",
            "--no-ext-diff",
            "--no-color",
            base,
            head,
        ],
    );
    assert_eq!(
        out.status, 0,
        "git diff {base}..{head} failed: {}",
        out.combined
    );
    out.stdout.into_bytes()
}

fn git_show_bytes(repo: &Path, spec: &str) -> Vec<u8> {
    let out = common::git(repo, &["show", spec]);
    assert_eq!(out.status, 0, "git show {spec} failed: {}", out.combined);
    out.stdout.into_bytes()
}

fn assert_invalid(out: &common::CmdOutput) {
    assert_eq!(
        out.status, 2,
        "expected exit 2 (invalid), got {}: {}",
        out.status, out.combined
    );
    assert!(
        out.combined.contains("aggregate: invalid"),
        "expected 'aggregate: invalid' in output: {}",
        out.combined
    );
    assert!(
        !out.combined.contains("aggregate: ran-clean"),
        "must never report 'aggregate: ran-clean': {}",
        out.combined
    );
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

struct ReviewHarness {
    work: common::TempDir,
    repo: PathBuf,
    base: String,
    head: String,
    evidence: PathBuf,
    review_root: PathBuf,
    run_dir: Option<PathBuf>,
}

struct ReviewTemplate {
    tpl: common::InMemoryTemplate,
    base: String,
    head: String,
}

impl ReviewHarness {
    fn build_template() -> ReviewTemplate {
        let work = common::TempDir::new("tpl-loom-review");
        let repo = work.path().join("repo");
        fs::create_dir_all(&repo).expect("mkdir repo");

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

        common::write_file(
            &repo.join("plugins/loom/.claude-plugin/plugin.json"),
            "{\"name\":\"loom\",\"version\":\"9.8.7\"}\n",
        );
        common::write_file(&repo.join("plan.md"), "plan\n");
        common::write_file(&repo.join("spec.md"), "spec\n");
        common::write_file(&repo.join("adr.md"), "adr\n");
        common::write_file(&repo.join("f.txt"), "a\nb\nc\n");
        common::write_file(&repo.join("old.txt"), "one\ntwo\nthree\nfour\nfive\n");
        common::write_file(&repo.join("del.txt"), "gone\n");
        common::write_file(&repo.join("mode.sh"), "#!/bin/sh\n");
        common::write_file(&repo.join("ignored.txt"), "ignored\n");
        common::write_file(&repo.join("subst.txt"), "$Format:%H$\n");
        common::write_file(&repo.join("crlf.txt"), "crlf\n");
        common::write_file(
            &repo.join(".gitattributes"),
            "ignored.txt export-ignore\nsubst.txt export-subst\ncrlf.txt text eol=crlf\n",
        );
        symlink("plan.md", repo.join("plan-link.md")).expect("symlink plan-link.md");

        let add1 = common::git(&repo, &["add", "-A"]);
        assert_eq!(add1.status, 0, "git add base failed: {}", add1.combined);
        git_commit(&repo, "base", false);
        let base = rev_parse(&repo, "HEAD");

        common::write_file(&repo.join("f.txt"), "a\nB\nc\nd\n");
        let mv = common::git(&repo, &["mv", "old.txt", "new.txt"]);
        assert_eq!(mv.status, 0, "git mv failed: {}", mv.combined);
        common::write_file(&repo.join("new.txt"), "one\ntwo\nTHREE\nfour\nfive\n");
        let rm = common::git(&repo, &["rm", "-q", "del.txt"]);
        assert_eq!(rm.status, 0, "git rm failed: {}", rm.combined);
        common::write_file(&repo.join("added.txt"), "added\n");
        let mut perms = fs::metadata(repo.join("mode.sh"))
            .expect("stat mode.sh")
            .permissions();
        perms.set_mode(perms.mode() | 0o111);
        fs::set_permissions(repo.join("mode.sh"), perms).expect("chmod +x mode.sh");
        fs::write(repo.join("bin.dat"), b"\x00\x01\x02binary").expect("write bin.dat");

        let add2 = common::git(&repo, &["add", "-A"]);
        assert_eq!(add2.status, 0, "git add head failed: {}", add2.combined);
        git_commit(&repo, "head", false);
        let head = rev_parse(&repo, "HEAD");

        let evidence = work.path().join("evidence.txt");
        common::write_file(&evidence, "gate green\n");

        let tpl = common::InMemoryTemplate::capture(work.path());
        ReviewTemplate { tpl, base, head }
    }

    fn new() -> Self {
        static REVIEW_TEMPLATE: OnceLock<ReviewTemplate> = OnceLock::new();
        let rt = REVIEW_TEMPLATE.get_or_init(Self::build_template);

        let work = common::TempDir::from_template("loom-review", &rt.tpl);
        let repo = work.path().join("repo");
        let evidence = work.path().join("evidence.txt");
        let review_root = repo.join(".git/loom/review");

        Self {
            work,
            repo,
            base: rt.base.clone(),
            head: rt.head.clone(),
            evidence,
            review_root,
            run_dir: None,
        }
    }

    fn work(&self) -> &Path {
        self.work.path()
    }

    fn run_path(&self) -> &Path {
        self.run_dir
            .as_deref()
            .expect("prepared() must be called before run_path()")
    }

    fn merged_envs<'a>(extra: &[(&'a str, Option<&'a str>)]) -> Vec<(&'a str, Option<&'a str>)> {
        let mut envs = vec![
            ("GIT_CONFIG_GLOBAL", Some("/dev/null")),
            ("GIT_CONFIG_SYSTEM", Some("/dev/null")),
            ("GIT_CONFIG_NOSYSTEM", Some("1")),
        ];
        envs.extend_from_slice(extra);
        envs
    }

    fn run_shim(&self, args: &[&str], extra: &[(&str, Option<&str>)]) -> common::CmdOutput {
        let envs = Self::merged_envs(extra);
        common::run_shim(SHIM_REL_PATH, args, None, &envs, None)
    }

    fn run_loom(&self, args: &[&str], extra: &[(&str, Option<&str>)]) -> common::CmdOutput {
        let shim_dir = common::repo_root()
            .join("plugins/loom/bin")
            .to_string_lossy()
            .into_owned();
        let bin_s = common::loom_bin().to_string_lossy().into_owned();
        let mut defaults = vec![
            ("LOOM_SHIM_DIR", Some(shim_dir.as_str())),
            ("LOOM_BIN", Some(bin_s.as_str())),
        ];
        defaults.extend_from_slice(extra);
        let envs = Self::merged_envs(&defaults);
        let mut full = Vec::with_capacity(args.len() + 1);
        full.push("review");
        full.extend_from_slice(args);
        common::run_loom(&full, None, &envs, None)
    }

    fn prep_args(&self, extra: &[&str]) -> Vec<String> {
        let mut args = vec![
            "prepare".to_string(),
            "--repo".to_string(),
            self.repo.to_string_lossy().into_owned(),
            "--slice".to_string(),
            "demo".to_string(),
            "--base".to_string(),
            self.base.clone(),
            "--head".to_string(),
            self.head.clone(),
            "--plan".to_string(),
            self.repo.join("plan.md").to_string_lossy().into_owned(),
            "--spec".to_string(),
            self.repo.join("spec.md").to_string_lossy().into_owned(),
            "--adr".to_string(),
            self.repo.join("adr.md").to_string_lossy().into_owned(),
            "--gate-evidence".to_string(),
            self.evidence.to_string_lossy().into_owned(),
        ];
        for id in FINDERS {
            args.push("--prompt-hash".to_string());
            args.push(format!("{id}={}", pin_of(id)));
            args.push("--finder-profile".to_string());
            args.push(format!("{id}=claude:sonnet-test"));
        }
        for e in extra {
            args.push((*e).to_string());
        }
        args
    }

    fn prep_raw_args(&self, extra: &[&str]) -> Vec<String> {
        let mut args = vec![
            "prepare".to_string(),
            "--repo".to_string(),
            self.repo.to_string_lossy().into_owned(),
            "--slice".to_string(),
            "demo".to_string(),
            "--base".to_string(),
            self.base.clone(),
            "--head".to_string(),
            self.head.clone(),
            "--plan".to_string(),
            self.repo.join("plan.md").to_string_lossy().into_owned(),
            "--gate-evidence".to_string(),
            self.evidence.to_string_lossy().into_owned(),
        ];
        for e in extra {
            args.push((*e).to_string());
        }
        args
    }

    fn prep_env(&self, extra: &[&str], envs: &[(&str, Option<&str>)]) -> common::CmdOutput {
        let args = self.prep_args(extra);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        self.run_loom(&refs, envs)
    }

    fn prep(&self, extra: &[&str]) -> common::CmdOutput {
        self.prep_env(extra, &[])
    }

    fn prep_loom(&self, extra: &[&str]) -> common::CmdOutput {
        let args = self.prep_args(extra);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        self.run_loom(&refs, &[])
    }

    fn prep_raw(&self, extra: &[&str]) -> common::CmdOutput {
        let args = self.prep_raw_args(extra);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        self.run_loom(&refs, &[])
    }

    fn prepared_env(&mut self, envs: &[(&str, Option<&str>)]) -> PathBuf {
        let out = self.prep_env(&[], envs);
        assert_eq!(out.status, 0, "prepare failed: {}", out.combined);
        let run = PathBuf::from(out.trimmed_stdout());
        assert!(run.is_dir(), "expected run dir to exist: {}", run.display());
        self.run_dir = Some(run.clone());
        run
    }

    fn prepared(&mut self) -> PathBuf {
        self.prepared_env(&[])
    }

    fn assert_no_run_dir(&self) {
        let empty = !self.review_root.exists()
            || fs::read_dir(&self.review_root)
                .map(|mut it| it.next().is_none())
                .unwrap_or(false);
        assert!(
            empty,
            "expected no run dir under {}",
            self.review_root.display()
        );
    }

    fn val_env(&self, extra: &[&str], envs: &[(&str, Option<&str>)]) -> common::CmdOutput {
        let run_s = self.run_path().to_string_lossy().into_owned();
        let repo_s = self.repo.to_string_lossy().into_owned();
        let mut args = vec!["validate", run_s.as_str(), "--repo", repo_s.as_str()];
        args.extend_from_slice(extra);
        self.run_loom(&args, envs)
    }

    fn val(&self, extra: &[&str]) -> common::CmdOutput {
        self.val_env(extra, &[])
    }

    fn val_loom(&self, extra: &[&str], envs: &[(&str, Option<&str>)]) -> common::CmdOutput {
        let run_s = self.run_path().to_string_lossy().into_owned();
        let repo_s = self.repo.to_string_lossy().into_owned();
        let mut args = vec!["validate", run_s.as_str(), "--repo", repo_s.as_str()];
        args.extend_from_slice(extra);
        self.run_loom(&args, envs)
    }

    fn stat_env(&self, extra: &[&str], envs: &[(&str, Option<&str>)]) -> common::CmdOutput {
        let run_s = self.run_path().to_string_lossy().into_owned();
        let repo_s = self.repo.to_string_lossy().into_owned();
        let mut args = vec!["status", run_s.as_str(), "--repo", repo_s.as_str()];
        args.extend_from_slice(extra);
        self.run_loom(&args, envs)
    }

    fn stat(&self, extra: &[&str]) -> common::CmdOutput {
        self.stat_env(extra, &[])
    }

    fn stat_loom(&self, extra: &[&str], envs: &[(&str, Option<&str>)]) -> common::CmdOutput {
        let run_s = self.run_path().to_string_lossy().into_owned();
        let repo_s = self.repo.to_string_lossy().into_owned();
        let mut args = vec!["status", run_s.as_str(), "--repo", repo_s.as_str()];
        args.extend_from_slice(extra);
        self.run_loom(&args, envs)
    }

    fn assemble(
        &self,
        out_path: Option<&Path>,
        envs: &[(&str, Option<&str>)],
    ) -> common::CmdOutput {
        let run_s = self.run_path().to_string_lossy().into_owned();
        let repo_s = self.repo.to_string_lossy().into_owned();
        let mut args = vec!["assemble", run_s.as_str(), "--repo", repo_s.as_str()];
        let out_s;
        if let Some(p) = out_path {
            out_s = p.to_string_lossy().into_owned();
            args.extend(["--out", out_s.as_str()]);
        }
        self.run_loom(&args, envs)
    }

    fn assemble_loom(
        &self,
        out_path: Option<&Path>,
        envs: &[(&str, Option<&str>)],
    ) -> common::CmdOutput {
        let run_s = self.run_path().to_string_lossy().into_owned();
        let repo_s = self.repo.to_string_lossy().into_owned();
        let mut args = vec!["assemble", run_s.as_str(), "--repo", repo_s.as_str()];
        let out_s;
        if let Some(p) = out_path {
            out_s = p.to_string_lossy().into_owned();
            args.extend(["--out", out_s.as_str()]);
        }
        self.run_loom(&args, envs)
    }

    fn clean(&self, extra: &[&str], envs: &[(&str, Option<&str>)]) -> common::CmdOutput {
        let repo_s = self.repo.to_string_lossy().into_owned();
        let mut args = vec!["clean"];
        args.extend_from_slice(extra);
        args.extend(["--repo", repo_s.as_str()]);
        self.run_loom(&args, envs)
    }

    fn read_manifest(&self) -> Value {
        let raw =
            fs::read_to_string(self.run_path().join("manifest.json")).expect("read manifest.json");
        serde_json::from_str(&raw).expect("parse manifest.json")
    }

    fn read_state(&self) -> Value {
        let raw = fs::read_to_string(self.run_path().join("state.json")).expect("read state.json");
        serde_json::from_str(&raw).expect("parse state.json")
    }

    fn mkres(&self, finder_id: &str, status: &str, findings: Value) {
        let m = self.read_manifest();
        let fe = m["finders"]
            .as_array()
            .expect("manifest.finders array")
            .iter()
            .find(|item| item["id"].as_str() == Some(finder_id))
            .unwrap_or_else(|| panic!("missing finder {finder_id} in manifest"));
        let doc = json!({
            "protocol": m["protocol"],
            "run_id": m["run_id"],
            "manifest_sha256": m["manifest_sha256"],
            "finder": {
                "id": finder_id,
                "prompt_version": fe["prompt"]["version"],
                "prompt_sha256": fe["prompt"]["sha256"],
            },
            "base_sha": m["base_sha"],
            "head_sha": m["head_sha"],
            "diff_sha256": m["diff_sha256"],
            "status": status,
            "findings": findings,
            "provenance": {
                "adapter": fe["adapter"],
                "model_profile": fe["model_profile"],
                "started_at": "2026-01-01T00:00:00Z",
                "finished_at": "2026-01-01T00:01:00Z",
                "truncated": false,
                "exit_status": 0,
            }
        });
        write_json_compact(&rfile(self.run_path(), finder_id), &doc);
    }

    fn mkclean(&self) {
        for id in FINDERS {
            self.mkres(id, "ran-clean", json!([]));
        }
    }

    fn mkmixed(&self) {
        self.mkres(
            "review-correctness/v1",
            "ran-with-findings",
            json!([make_finding(
                "COR-1",
                "review-correctness/v1",
                "f.txt",
                Some(2),
                None
            )]),
        );
        self.mkres("review-tests/v1", "ran-clean", json!([]));
        self.mkres(
            "review-security/v1",
            "ran-with-findings",
            json!([make_finding(
                "SEC-1",
                "review-security/v1",
                "new.txt",
                Some(3),
                None
            )]),
        );
    }

    fn edit_res<F: FnOnce(&mut Value)>(&self, finder_id: &str, f: F) {
        let path = rfile(self.run_path(), finder_id);
        let raw = fs::read_to_string(&path).expect("read result file");
        let mut val: Value = serde_json::from_str(&raw).expect("parse result file");
        f(&mut val);
        write_json_compact(&path, &val);
    }

    fn edit_manifest<F: FnOnce(&mut Value)>(&self, f: F) {
        let path = self.run_path().join("manifest.json");
        let raw = fs::read_to_string(&path).expect("read manifest.json");
        let mut val: Value = serde_json::from_str(&raw).expect("parse manifest.json");
        f(&mut val);
        if let Some(obj) = val.as_object_mut() {
            obj.remove("manifest_sha256");
        }
        let hash = canonical_json_sha256(&val);
        if let Some(obj) = val.as_object_mut() {
            obj.insert("manifest_sha256".to_string(), json!(hash));
        }
        write_json_compact(&path, &val);
    }

    fn writable_source(&self) {
        make_writable_recursive(&self.run_path().join("source"));
    }

    fn defect_repo(&mut self) {
        common::write_file(
            &self.repo.join("lib/limit.sh"),
            "#!/bin/sh\nmax=10\nif [ \"$1\" -ge \"$max\" ]; then echo allowed; fi\n",
        );
        common::write_file(
            &self.repo.join("lib/errors.sh"),
            "#!/bin/sh\ncleanup_failed() { rm -rf \"$dir\"; exit 3; }\n",
        );
        common::write_file(
            &self.repo.join("lib/run.sh"),
            "#!/bin/sh\neval \"$USER_INPUT\"\n",
        );
        let add = common::git(&self.repo, &["add", "-A"]);
        assert_eq!(add.status, 0, "git add defects failed: {}", add.combined);
        git_commit(&self.repo, "defects", false);
        self.base = self.head.clone();
        self.head = rev_parse(&self.repo, "HEAD");
    }

    fn fixture_runner(
        &self,
        finder_id: &str,
        prefix: &str,
        file: &str,
        pattern: &str,
        claim: &str,
        evidence: &str,
    ) -> i64 {
        let prompt = fs::read_to_string(asset_of(finder_id)).expect("read finder prompt");
        assert!(
            prompt.contains(&format!("Finder ID: `{finder_id}`")),
            "prompt missing Finder ID for {finder_id}"
        );
        assert!(
            prompt.contains(&format!("{prefix}-1")),
            "prompt missing prefix {prefix}-1 for {finder_id}"
        );
        assert!(
            prompt.contains("results/<finder-id>.json"),
            "prompt missing results path contract for {finder_id}"
        );

        let src_text = fs::read_to_string(self.run_path().join("source").join(file))
            .unwrap_or_else(|e| panic!("failed to read source/{file}: {e}"));
        let ln = src_text
            .lines()
            .enumerate()
            .find_map(|(idx, line)| {
                if line.contains(pattern) {
                    Some((idx + 1) as i64)
                } else {
                    None
                }
            })
            .unwrap_or_else(|| panic!("pattern {pattern:?} not found in source/{file}"));

        let m = self.read_manifest();
        let file_entry = m["files"]
            .as_array()
            .expect("manifest.files")
            .iter()
            .find(|item| item["path"].as_str() == Some(file))
            .unwrap_or_else(|| panic!("file {file} not in manifest"));
        let in_range = file_entry["ranges"]
            .as_array()
            .expect("file ranges")
            .iter()
            .any(|r| {
                let start = r["start"].as_i64().unwrap_or(i64::MAX);
                let end = r["end"].as_i64().unwrap_or(i64::MIN);
                start <= ln && ln <= end
            });
        assert!(
            in_range,
            "line {ln} of {file} is not inside manifest changed ranges"
        );

        let mut f = make_finding(&format!("{prefix}-1"), finder_id, file, Some(ln), None);
        f["claim"] = json!(claim);
        f["evidence"] = json!(evidence);
        self.mkres(finder_id, "ran-with-findings", json!([f]));
        ln
    }
}

// ---------------------------------------------------------------- prepare: accept

#[test]
fn prepare_records_exact_shas_tree_diff_hash_inventory_ranges_and_provenance() {
    let mut h = ReviewHarness::new();
    let run = h.prepared();
    let m = h.read_manifest();

    assert_eq!(m["protocol"], "loom-local-review/v1");
    assert_eq!(m["base_sha"], h.base);
    assert_eq!(m["head_sha"], h.head);
    let expected_tree = rev_parse(&h.repo, &format!("{}^{{tree}}", h.head));
    assert_eq!(m["head_tree"], expected_tree);

    let expected_diff = git_diff_canonical(&h.repo, &h.base, &h.head);
    assert_eq!(m["diff_sha256"], sha256_bytes(&expected_diff));
    let actual_diff = fs::read(run.join("diff.patch")).expect("read diff.patch");
    assert_eq!(actual_diff, expected_diff);

    let files = m["files"].as_array().expect("files array");
    let find_file = |path: &str| {
        files
            .iter()
            .find(|f| f["path"].as_str() == Some(path))
            .unwrap_or_else(|| panic!("missing file {path} in manifest"))
    };

    let new_txt = find_file("new.txt");
    assert_eq!(new_txt["status"], "R");
    assert_eq!(new_txt["old_path"], "old.txt");

    let bin_dat = find_file("bin.dat");
    assert_eq!(bin_dat["status"], "A");
    assert_eq!(bin_dat["binary"], true);
    assert!(bin_dat["added"].is_null());
    assert_eq!(bin_dat["ranges"].as_array().expect("ranges").len(), 0);

    assert_eq!(find_file("added.txt")["status"], "A");
    let del_txt = find_file("del.txt");
    assert_eq!(del_txt["status"], "D");
    assert_eq!(del_txt["ranges"][0]["side"], "old");

    let mode_sh = find_file("mode.sh");
    assert_eq!(mode_sh["old_mode"], "100644");
    assert_eq!(mode_sh["new_mode"], "100755");

    let f_ranges: Vec<Value> = find_file("f.txt")["ranges"]
        .as_array()
        .expect("f.txt ranges")
        .iter()
        .map(|r| json!([r["side"], r["start"], r["end"]]))
        .collect();
    assert_eq!(f_ranges, vec![json!(["new", 2, 2]), json!(["new", 4, 4])]);

    let new_ranges: Vec<Value> = new_txt["ranges"]
        .as_array()
        .expect("new.txt ranges")
        .iter()
        .map(|r| json!([r["side"], r["start"], r["end"]]))
        .collect();
    assert_eq!(new_ranges, vec![json!(["new", 3, 3])]);

    assert_eq!(m["loom_version"], "9.8.7");
    assert_eq!(m["helper_version"], "loom-review/1");
    let tests_finder = m["finders"]
        .as_array()
        .expect("finders")
        .iter()
        .find(|f| f["id"].as_str() == Some("review-tests/v1"))
        .expect("review-tests/v1 finder");
    assert_eq!(tests_finder["adapter"], "claude");
    assert_eq!(tests_finder["model_profile"], "sonnet-test");
    assert_eq!(tests_finder["prompt"]["sha256"], pin_of("review-tests/v1"));

    let inputs = m["inputs"].as_array().expect("inputs");
    assert_eq!(inputs.len(), 4);
    let plan_input = inputs
        .iter()
        .find(|i| i["kind"].as_str() == Some("plan"))
        .expect("plan input");
    assert_eq!(
        plan_input["sha256"],
        common::sha256_file(&h.repo.join("plan.md"))
    );
    let gate_input = inputs
        .iter()
        .find(|i| i["kind"].as_str() == Some("gate-evidence"))
        .expect("gate-evidence input");
    assert_eq!(gate_input["sha256"], common::sha256_file(&h.evidence));

    let mut stripped = m.clone();
    stripped
        .as_object_mut()
        .expect("manifest obj")
        .remove("manifest_sha256");
    assert_eq!(canonical_json_sha256(&stripped), m["manifest_sha256"]);
}

#[test]
fn prepare_source_export_matches_ls_tree_and_ignores_export_attributes_no_git() {
    let mut h = ReviewHarness::new();
    let run = h.prepared();
    let source = run.join("source");

    assert!(fs::symlink_metadata(source.join(".git")).is_err());
    assert!(source.join("ignored.txt").is_file());
    assert_eq!(
        fs::read_to_string(source.join("subst.txt")).expect("read subst.txt"),
        "$Format:%H$\n"
    );
    assert_eq!(
        fs::read(source.join("crlf.txt"))
            .expect("read crlf.txt")
            .len(),
        5
    );
    assert!(
        fs::symlink_metadata(source.join("plan-link.md"))
            .expect("stat plan-link.md")
            .file_type()
            .is_symlink()
    );
    let mode_perms = fs::metadata(source.join("mode.sh"))
        .expect("stat mode.sh")
        .permissions()
        .mode();
    assert_ne!(mode_perms & 0o111, 0, "mode.sh must be executable");

    let ls_tree = common::git(&h.repo, &["ls-tree", "-r", &h.head]);
    assert_eq!(
        ls_tree.status, 0,
        "git ls-tree failed: {}",
        ls_tree.combined
    );
    let records: Vec<&str> = ls_tree.stdout.lines().collect();
    let m = h.read_manifest();
    assert_eq!(
        m["source_export"]["file_count"].as_u64(),
        Some(records.len() as u64)
    );

    for rec in records {
        let (meta, path) = rec.split_once('\t').expect("ls-tree tab");
        let cols: Vec<&str> = meta.split_whitespace().collect();
        let mode = cols[0];
        let oid = cols[2];
        let exported = source.join(path);
        if mode == "120000" {
            let target = fs::read_link(&exported).expect("readlink exported");
            let target_bytes = target.to_string_lossy().into_owned().into_bytes();
            let repo_str = h.repo.to_string_lossy().into_owned();
            let hashed = common::run_cmd(
                Path::new("git"),
                &["-C", &repo_str, "hash-object", "--stdin"],
                None,
                &[],
                Some(&target_bytes),
            );
            assert_eq!(hashed.status, 0, "hash-object failed: {}", hashed.combined);
            assert_eq!(hashed.trimmed_stdout(), oid);
        } else {
            let exported_s = exported.to_string_lossy().into_owned();
            let hashed = common::git(&h.repo, &["hash-object", "--no-filters", &exported_s]);
            assert_eq!(hashed.status, 0, "hash-object failed: {}", hashed.combined);
            assert_eq!(hashed.trimmed_stdout(), oid);
        }
    }
}

#[test]
fn prepare_manifest_is_schema_valid() {
    let mut h = ReviewHarness::new();
    let _run = h.prepared();
    let m = h.read_manifest();
    let schema = schemas_dir().join("loom-local-review-manifest-v1.schema.json");
    if let Err(errs) = common::validate_json_schema(&schema, &m) {
        panic!("manifest failed schema validation: {errs:?}");
    }
}

#[test]
fn prepare_accepts_untracked_gate_evidence_inside_repo_other_untracked_file_rejects() {
    let mut h = ReviewHarness::new();
    let ev_in = h.repo.join("evidence-in.txt");
    common::write_file(&ev_in, "ev\n");
    h.evidence = ev_in;
    h.prepared();
    let m = h.read_manifest();
    let gate_path = m["inputs"]
        .as_array()
        .expect("inputs")
        .iter()
        .find(|i| i["kind"].as_str() == Some("gate-evidence"))
        .expect("gate-evidence")["path"]
        .as_str()
        .unwrap_or("");
    assert_eq!(gate_path, "gate-evidence");

    make_writable_recursive(&h.review_root);
    fs::remove_dir_all(&h.review_root).expect("remove review root");
    h.run_dir = None;

    common::write_file(&h.repo.join("other-untracked.txt"), "other\n");
    let out = h.prep(&[]);
    assert_eq!(out.status, 2, "expected exit 2: {}", out.combined);
    h.assert_no_run_dir();
}

#[test]
fn prepare_leaves_run_directory_private_and_tree_untouched() {
    let mut h = ReviewHarness::new();
    let run = h.prepared();
    let st = common::git(&h.repo, &["status", "--porcelain"]);
    assert_eq!(st.status, 0);
    assert!(
        st.stdout.is_empty(),
        "expected clean working tree, got: {}",
        st.stdout
    );
    let entries: Vec<_> = fs::read_dir(&h.review_root)
        .expect("read review root")
        .collect();
    assert_eq!(entries.len(), 1);
    let root_mode = fs::metadata(&h.review_root)
        .expect("stat review root")
        .permissions()
        .mode()
        & 0o777;
    let run_mode = fs::metadata(&run)
        .expect("stat run dir")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(root_mode & 0o077, 0);
    assert_eq!(run_mode & 0o077, 0);
}

// ---------------------------------------------------------------- prepare: reject

#[test]
fn prepare_rejects_abbreviated_symbolic_range_and_nonexistent_revisions() {
    let h = ReviewHarness::new();
    let abbrev = &h.head[..12];
    let range = format!("{}..{}", h.base, h.head);
    let parent = format!("{}^", h.head);
    for bad in [
        abbrev,
        "main",
        "HEAD",
        range.as_str(),
        parent.as_str(),
        "ffffffffffffffffffffffffffffffffffffffff",
    ] {
        let out_h = h.prep(&["--head", bad]);
        assert_eq!(
            out_h.status, 2,
            "expected exit 2 for --head {bad}: {}",
            out_h.combined
        );
        h.assert_no_run_dir();

        let out_b = h.prep(&["--base", bad]);
        assert_eq!(
            out_b.status, 2,
            "expected exit 2 for --base {bad}: {}",
            out_b.combined
        );
        h.assert_no_run_dir();
    }
    let tag = common::git(&h.repo, &["tag", "t1", &h.head]);
    assert_eq!(tag.status, 0, "git tag failed: {}", tag.combined);
    let out_t = h.prep(&["--head", "t1"]);
    assert_eq!(
        out_t.status, 2,
        "expected exit 2 for tag t1: {}",
        out_t.combined
    );
    h.assert_no_run_dir();
}

#[test]
fn prepare_rejects_base_eq_head_and_base_not_an_ancestor() {
    let h = ReviewHarness::new();
    let out1 = h.prep(&["--base", &h.head]);
    assert_eq!(out1.status, 2, "expected exit 2: {}", out1.combined);
    h.assert_no_run_dir();

    let out2 = h.prep(&["--base", &h.head, "--head", &h.base]);
    assert_eq!(out2.status, 2, "expected exit 2: {}", out2.combined);
    h.assert_no_run_dir();
}

#[test]
fn prepare_rejects_dirty_tracked_file_other_untracked_file_and_head_ne_head() {
    let h = ReviewHarness::new();

    let f_path = h.repo.join("f.txt");
    let mut f_content = fs::read_to_string(&f_path).expect("read f.txt");
    f_content.push_str("dirty\n");
    common::write_file(&f_path, &f_content);
    let out1 = h.prep(&[]);
    assert_eq!(out1.status, 2, "expected exit 2: {}", out1.combined);
    h.assert_no_run_dir();

    let co = common::git(&h.repo, &["checkout", "-q", "f.txt"]);
    assert_eq!(co.status, 0, "git checkout failed: {}", co.combined);

    let untracked = h.repo.join("untracked.txt");
    common::write_file(&untracked, "x\n");
    let out2 = h.prep(&[]);
    assert_eq!(out2.status, 2, "expected exit 2: {}", out2.combined);
    h.assert_no_run_dir();

    fs::remove_file(&untracked).expect("remove untracked.txt");
    git_commit(&h.repo, "later", true);
    let out3 = h.prep(&[]);
    assert_eq!(out3.status, 2, "expected exit 2: {}", out3.combined);
    h.assert_no_run_dir();
}

#[test]
fn prepare_rejects_missing_symlinked_out_of_repo_plan_and_modified_spec() {
    let h = ReviewHarness::new();

    let nope = h.repo.join("nope.md").to_string_lossy().into_owned();
    let out1 = h.prep(&["--plan", &nope]);
    assert_eq!(out1.status, 2, "expected exit 2: {}", out1.combined);

    let link = h.repo.join("plan-link.md").to_string_lossy().into_owned();
    let out2 = h.prep(&["--plan", &link]);
    assert_eq!(out2.status, 2, "expected exit 2: {}", out2.combined);

    let outside = h.work().join("outside-plan.md");
    common::write_file(&outside, "outside\n");
    let outside_s = outside.to_string_lossy().into_owned();
    let out3 = h.prep(&["--plan", &outside_s]);
    assert_eq!(out3.status, 2, "expected exit 2: {}", out3.combined);
    h.assert_no_run_dir();

    let spec_path = h.repo.join("spec.md");
    let mut spec_content = fs::read_to_string(&spec_path).expect("read spec.md");
    spec_content.push_str("more\n");
    common::write_file(&spec_path, &spec_content);
    let out4 = h.prep(&[]);
    assert_eq!(out4.status, 2, "expected exit 2: {}", out4.combined);
    h.assert_no_run_dir();
}

#[test]
fn prepare_rejects_gitlink_in_diff() {
    let h = ReviewHarness::new();
    fs::create_dir_all(h.repo.join("sub")).expect("mkdir sub");
    let cacheinfo = format!("160000,{},sub", h.base);
    let upd = common::git(
        &h.repo,
        &["update-index", "--add", "--cacheinfo", &cacheinfo],
    );
    assert_eq!(upd.status, 0, "git update-index failed: {}", upd.combined);
    git_commit(&h.repo, "gitlink", false);
    let new_head = rev_parse(&h.repo, "HEAD");

    let out = h.prep(&["--base", &h.head, "--head", &new_head]);
    assert_eq!(out.status, 2, "expected exit 2: {}", out.combined);
    assert!(
        out.combined.contains("gitlink"),
        "expected 'gitlink' in output: {}",
        out.combined
    );
    h.assert_no_run_dir();
}

#[test]
fn prepare_defaults_omitted_prompt_hash_and_finder_profile_to_pinned_hash_and_claude_sonnet() {
    let mut h = ReviewHarness::new();
    let out = h.prep_raw(&[]);
    assert_eq!(out.status, 0, "prepare raw failed: {}", out.combined);
    let run = PathBuf::from(out.trimmed_stdout());
    assert!(run.is_dir());
    h.run_dir = Some(run);

    let m = h.read_manifest();
    let finders = m["finders"].as_array().expect("finders array");
    for id in FINDERS {
        let entry = finders
            .iter()
            .find(|f| f["id"].as_str() == Some(id))
            .unwrap_or_else(|| panic!("missing finder {id}"));
        assert_eq!(entry["prompt"]["sha256"], pin_of(id));
        assert_eq!(entry["adapter"], "claude");
        assert_eq!(entry["model_profile"], "sonnet");
    }

    h.mkclean();
    let v_shim = h.val(&[]);
    assert_eq!(v_shim.status, 0, "validate failed: {}", v_shim.combined);
    let v_loom = h.val_loom(&[], &[]);
    assert_parity("validate defaulted run", &v_shim, &v_loom);
}

#[test]
fn prepare_explicit_prompt_hash_mismatch_fails_closed_with_exit_2() {
    let h = ReviewHarness::new();
    let bad_hash = format!("review-tests/v1={}", "a".repeat(64));
    let out = h.prep_raw(&["--prompt-hash", &bad_hash]);
    assert_eq!(out.status, 2, "expected exit 2: {}", out.combined);
    assert!(
        out.combined.contains("pinned"),
        "expected 'pinned' in output: {}",
        out.combined
    );
    h.assert_no_run_dir();
}

#[test]
fn prepare_rejects_malformed_overrides() {
    let h = ReviewHarness::new();
    let out1 = h.prep_raw(&["--prompt-hash", "review-tests/v1=nothex"]);
    assert_eq!(out1.status, 2, "expected exit 2: {}", out1.combined);
    h.assert_no_run_dir();

    let out2 = h.prep_raw(&["--finder-profile", "review-tests/v1=noadapter"]);
    assert_eq!(out2.status, 2, "expected exit 2: {}", out2.combined);
    h.assert_no_run_dir();
}

#[test]
fn prepare_rejects_unknown_finder_ids_and_versions_in_prompt_hash_and_finder_profile() {
    let h = ReviewHarness::new();
    let pin = pin_of("review-tests/v1");
    for bad in ["review-tests/v2", "review-bogus/v1", "review-tests"] {
        let ph = format!("{bad}={pin}");
        let out1 = h.prep_raw(&["--prompt-hash", &ph]);
        assert_eq!(out1.status, 2, "expected exit 2: {}", out1.combined);
        assert!(
            out1.combined.contains("unknown finder"),
            "expected 'unknown finder' for {bad}: {}",
            out1.combined
        );
        h.assert_no_run_dir();

        let fp = format!("{bad}=claude:sonnet");
        let out2 = h.prep_raw(&["--finder-profile", &fp]);
        assert_eq!(out2.status, 2, "expected exit 2: {}", out2.combined);
        assert!(
            out2.combined.contains("unknown finder"),
            "expected 'unknown finder' for {bad}: {}",
            out2.combined
        );
        h.assert_no_run_dir();
    }
}

#[test]
fn prepare_rejects_empty_explicit_override_values_and_entries_without_key_or_eq() {
    let h = ReviewHarness::new();
    let no_key = format!("={}", pin_of("review-tests/v1"));
    for args in [
        ["--prompt-hash", "review-tests/v1="],
        ["--finder-profile", "review-tests/v1="],
        ["--prompt-hash", no_key.as_str()],
        ["--finder-profile", "claude:sonnet"],
        ["--prompt-hash", ""],
    ] {
        let out = h.prep_raw(&args);
        assert_eq!(
            out.status, 2,
            "expected exit 2 for {args:?}: {}",
            out.combined
        );
        h.assert_no_run_dir();
    }
}

#[test]
fn prepare_rejects_duplicate_overrides_for_the_same_finder() {
    let h = ReviewHarness::new();
    let ph = format!("review-tests/v1={}", pin_of("review-tests/v1"));
    let out1 = h.prep_raw(&["--prompt-hash", &ph, "--prompt-hash", &ph]);
    assert_eq!(out1.status, 2, "expected exit 2: {}", out1.combined);
    assert!(
        out1.combined.contains("duplicate"),
        "expected 'duplicate' in output: {}",
        out1.combined
    );
    h.assert_no_run_dir();

    let out2 = h.prep_raw(&[
        "--finder-profile",
        "review-tests/v1=claude:a",
        "--finder-profile",
        "review-tests/v1=claude:b",
    ]);
    assert_eq!(out2.status, 2, "expected exit 2: {}", out2.combined);
    assert!(
        out2.combined.contains("duplicate"),
        "expected 'duplicate' in output: {}",
        out2.combined
    );
    h.assert_no_run_dir();
}

#[test]
fn prepare_validate_prompt_byte_drift_or_missing_asset_fails_closed_script_relative_root() {
    let h = ReviewHarness::new();
    let root = h.work().join("plugin");
    let bin_dir = root.join("bin");
    let finders_dir = root.join("finders");
    fs::create_dir_all(&bin_dir).expect("mkdir plugin/bin");
    fs::create_dir_all(&finders_dir).expect("mkdir plugin/finders");

    let shim_dst = bin_dir.join("loom-review");
    let shim_src = common::repo_root().join(SHIM_REL_PATH);
    fs::copy(&shim_src, &shim_dst).expect("copy loom-review shim");
    let mut perms = fs::metadata(&shim_dst)
        .expect("stat shim_dst")
        .permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&shim_dst, perms).expect("chmod shim_dst");

    for id in FINDERS {
        let src = asset_of(id);
        let dst = finders_dir.join(src.file_name().expect("finder filename"));
        fs::copy(&src, &dst).expect("copy finder prompt");
    }

    let args_owned = h.prep_raw_args(&[]);
    let args: Vec<&str> = args_owned.iter().map(String::as_str).collect();
    let git_envs = ReviewHarness::merged_envs(&[]);
    let out_ok = common::run_shim_abs(&shim_dst, &args, None, &git_envs, None);
    assert_eq!(out_ok.status, 0, "prepare failed: {}", out_ok.combined);
    let run = PathBuf::from(out_ok.trimmed_stdout());
    make_writable_recursive(&run);
    fs::remove_dir_all(&run).expect("remove run dir");

    let bin_dir_s = bin_dir.to_string_lossy().into_owned();
    let direct_envs = ReviewHarness::merged_envs(&[("LOOM_SHIM_DIR", Some(bin_dir_s.as_str()))]);
    let mut loom_args = vec!["review"];
    loom_args.extend(args.iter().copied());

    let target_prompt = finders_dir.join("review-tests-v1.md");
    let mut drifted = fs::read_to_string(&target_prompt).expect("read prompt");
    drifted.push('x');
    common::write_file(&target_prompt, &drifted);

    let out_drift_shim = common::run_shim_abs(&shim_dst, &args, None, &git_envs, None);
    assert_eq!(
        out_drift_shim.status, 2,
        "expected exit 2 on prompt drift (shim): {}",
        out_drift_shim.combined
    );
    h.assert_no_run_dir();

    let out_drift_loom = common::run_loom(&loom_args, None, &direct_envs, None);
    assert_parity("prompt drift", &out_drift_shim, &out_drift_loom);
    h.assert_no_run_dir();

    fs::remove_file(&target_prompt).expect("remove prompt asset");
    let out_missing_shim = common::run_shim_abs(&shim_dst, &args, None, &git_envs, None);
    assert_eq!(
        out_missing_shim.status, 2,
        "expected exit 2 on missing asset (shim): {}",
        out_missing_shim.combined
    );
    h.assert_no_run_dir();

    let out_missing_loom = common::run_loom(&loom_args, None, &direct_envs, None);
    assert_parity("missing prompt asset", &out_missing_shim, &out_missing_loom);
    h.assert_no_run_dir();
}

#[test]
fn validate_rejects_manifest_whose_prompt_hash_is_not_pinned_hash() {
    let mut h = ReviewHarness::new();
    h.prepared();
    h.mkclean();
    h.edit_manifest(|m| {
        for f in m["finders"].as_array_mut().expect("finders") {
            if f["id"].as_str() == Some("review-tests/v1") {
                f["prompt"]["sha256"] = json!("b".repeat(64));
            }
        }
    });
    let out = h.val(&[]);
    assert_invalid(&out);
}

#[test]
fn prepare_rejects_existing_run_and_unknown_flag() {
    let mut h = ReviewHarness::new();
    h.prepared();
    let out1 = h.prep(&[]);
    assert_eq!(out1.status, 2, "expected exit 2: {}", out1.combined);
    let out2 = h.prep(&["--bogus", "x"]);
    assert_eq!(out2.status, 1, "expected exit 1: {}", out2.combined);
}

// ---------------------------------------------------------------- network-silent

#[test]
fn network_silent_no_network_command_is_invoked_across_all_subcommands() {
    let mut h = ReviewHarness::new();
    let shims = h.work().join("shims");
    fs::create_dir_all(&shims).expect("mkdir shims");
    let marker = h.work().join("net-called");
    let marker_s = marker.to_string_lossy().into_owned();
    for cmd in ["curl", "wget", "ssh"] {
        common::write_executable(
            &shims.join(cmd),
            &format!("#!/bin/sh\ntouch \"{marker_s}\"\nexit 99\n"),
        );
    }
    let sys_path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string());
    let path_val = format!("{}:{sys_path}", shims.display());
    let net_envs = [
        ("PATH", Some(path_val.as_str())),
        ("GIT_ALLOW_PROTOCOL", Some("none")),
    ];

    let remotes = common::git(&h.repo, &["remote"]);
    assert_eq!(remotes.status, 0);
    assert!(remotes.trimmed_stdout().is_empty());

    h.prepared_env(&net_envs);
    h.mkclean();
    let v = h.val_env(&[], &net_envs);
    assert_eq!(v.status, 0, "validate failed: {}", v.combined);
    let out_md = h.work().join("out.md");
    let a = h.assemble(Some(&out_md), &net_envs);
    assert_eq!(a.status, 0, "assemble failed: {}", a.combined);
    let st_shim = h.stat_env(&[], &net_envs);
    assert_eq!(st_shim.status, 0, "status failed: {}", st_shim.combined);
    let st_loom = h.stat_loom(&[], &net_envs);
    assert_parity("network-silent status", &st_shim, &st_loom);
    let c = h.clean(&["--all"], &net_envs);
    assert_eq!(c.status, 0, "clean --all failed: {}", c.combined);

    assert!(
        !marker.exists(),
        "network command stub was unexpectedly invoked"
    );
}

// ---------------------------------------------------------------- validate: accept

#[test]
fn validate_accepts_mixed_results_with_right_aggregate_and_schema_valid_results() {
    let mut h = ReviewHarness::new();
    let run = h.prepared();
    h.mkmixed();
    let out = h.val(&[]);
    assert_eq!(out.status, 0, "validate failed: {}", out.combined);
    assert!(
        out.combined
            .contains("review-correctness/v1: ran-with-findings")
    );
    assert!(out.combined.contains("review-tests/v1: ran-clean"));
    assert!(out.combined.contains("aggregate: ran-with-findings"));

    let schema = schemas_dir().join("loom-local-review-findings-v1.schema.json");
    for id in FINDERS {
        let raw = fs::read_to_string(rfile(&run, id)).expect("read finder result");
        let doc: Value = serde_json::from_str(&raw).expect("parse finder result");
        if let Err(errs) = common::validate_json_schema(&schema, &doc) {
            panic!("finder result {id} failed schema validation: {errs:?}");
        }
    }
}

#[test]
fn validate_all_clean_results_yield_ran_clean() {
    let mut h = ReviewHarness::new();
    h.prepared();
    h.mkclean();
    let out = h.val(&[]);
    assert_eq!(out.status, 0, "validate failed: {}", out.combined);
    assert!(out.combined.contains("aggregate: ran-clean"));
    let state = h.read_state();
    assert_eq!(state["aggregate"], "ran-clean");
}

#[test]
fn validate_accepts_old_side_finding_on_deleted_file_and_file_level_binary_finding() {
    let mut h = ReviewHarness::new();
    h.prepared();
    h.mkres(
        "review-correctness/v1",
        "ran-with-findings",
        json!([
            make_finding("COR-1", "review-correctness/v1", "del.txt", Some(1), None),
            make_finding("COR-2", "review-correctness/v1", "bin.dat", None, None),
        ]),
    );
    h.mkres("review-tests/v1", "ran-clean", json!([]));
    h.mkres("review-security/v1", "ran-clean", json!([]));
    let out = h.val(&[]);
    assert_eq!(out.status, 0, "validate failed: {}", out.combined);
    assert!(out.combined.contains("aggregate: ran-with-findings"));
}

// ---------------------------------------------------------------- validate: reject

#[test]
fn validate_rejects_missing_finder_and_never_reports_ran_clean() {
    let mut h = ReviewHarness::new();
    let run = h.prepared();
    h.mkclean();
    fs::remove_file(rfile(&run, "review-tests/v1")).expect("remove review-tests result");
    let out = h.val(&[]);
    assert_invalid(&out);
    assert!(
        out.combined.contains("review-tests/v1: invalid (missing)"),
        "expected missing reason in output: {}",
        out.combined
    );
}

#[test]
fn validate_rejects_duplicate_and_extra_result_files() {
    let mut h = ReviewHarness::new();
    let run = h.prepared();
    h.mkclean();

    let copy_path = run.join("results/copy.json");
    fs::copy(rfile(&run, "review-tests/v1"), &copy_path).expect("copy result");
    let out1 = h.val(&[]);
    assert_invalid(&out1);
    assert!(
        out1.combined
            .contains("duplicate result for review-tests/v1"),
        "expected duplicate result message: {}",
        out1.combined
    );

    fs::remove_file(&copy_path).expect("remove copy.json");
    common::write_file(&run.join("results/extra.json"), "{}");
    let out2 = h.val(&[]);
    assert_invalid(&out2);
    assert!(
        out2.combined.contains("extra result file"),
        "expected extra result file message: {}",
        out2.combined
    );
}

#[test]
fn validate_rejects_invalid_json_invalid_utf8_and_schema_violations() {
    let mut h = ReviewHarness::new();
    let run = h.prepared();
    h.mkclean();
    let target = rfile(&run, "review-tests/v1");

    common::write_file(&target, "{not json");
    assert_invalid(&h.val(&[]));

    h.mkres("review-tests/v1", "ran-clean", json!([]));
    fs::write(&target, b"{\"a\":\"\xff\"}").expect("write invalid UTF-8");
    assert_invalid(&h.val(&[]));

    h.mkres("review-tests/v1", "ran-clean", json!([]));
    h.edit_res("review-tests/v1", |v| {
        v.as_object_mut()
            .expect("obj")
            .insert("extra".to_string(), json!(1));
    });
    assert_invalid(&h.val(&[]));

    h.mkres("review-tests/v1", "ran-clean", json!([]));
    h.edit_res("review-tests/v1", |v| {
        v.as_object_mut().expect("obj").remove("provenance");
    });
    assert_invalid(&h.val(&[]));
}

#[test]
fn validate_rejects_unknown_protocol_prompt_version_hash_manifest_hash_and_run_id_mismatch() {
    let mut h = ReviewHarness::new();
    h.prepared();
    h.mkclean();

    h.edit_res("review-tests/v1", |v| {
        v["protocol"] = json!("loom-local-review/v2");
    });
    assert_invalid(&h.val(&[]));

    h.mkres("review-tests/v1", "ran-clean", json!([]));
    h.edit_res("review-tests/v1", |v| {
        v["finder"]["prompt_version"] = json!("v2");
    });
    assert_invalid(&h.val(&[]));

    h.mkres("review-tests/v1", "ran-clean", json!([]));
    h.edit_res("review-tests/v1", |v| {
        v["finder"]["prompt_sha256"] = json!("b".repeat(64));
    });
    assert_invalid(&h.val(&[]));

    h.mkres("review-tests/v1", "ran-clean", json!([]));
    h.edit_res("review-tests/v1", |v| {
        v["manifest_sha256"] = json!("c".repeat(64));
    });
    assert_invalid(&h.val(&[]));

    h.mkres("review-tests/v1", "ran-clean", json!([]));
    h.edit_res("review-tests/v1", |v| {
        v["run_id"] = json!("other");
    });
    assert_invalid(&h.val(&[]));
}

#[test]
fn validate_rejects_manifest_with_unknown_protocol_major() {
    let mut h = ReviewHarness::new();
    let run = h.prepared();
    h.mkclean();
    let mut m = h.read_manifest();
    m["protocol"] = json!("loom-local-review/v2");
    write_json_compact(&run.join("manifest.json"), &m);

    let out = h.val(&[]);
    assert_invalid(&out);
    assert!(
        out.combined.contains("protocol"),
        "expected 'protocol' in output: {}",
        out.combined
    );
}

#[test]
fn validate_rejects_failed_truncated_and_nonzero_exit_results() {
    let mut h = ReviewHarness::new();
    h.prepared();
    h.mkclean();

    h.mkres("review-tests/v1", "failed", json!([]));
    assert_invalid(&h.val(&[]));

    h.mkres("review-tests/v1", "ran-clean", json!([]));
    h.edit_res("review-tests/v1", |v| {
        v["provenance"]["truncated"] = json!(true);
    });
    assert_invalid(&h.val(&[]));

    h.mkres("review-tests/v1", "ran-clean", json!([]));
    h.edit_res("review-tests/v1", |v| {
        v["provenance"]["exit_status"] = json!(1);
    });
    assert_invalid(&h.val(&[]));

    h.mkres("review-tests/v1", "ran-clean", json!([]));
    h.edit_res("review-tests/v1", |v| {
        v["provenance"]["exit_status"] = json!("0");
    });
    assert_invalid(&h.val(&[]));
}

#[test]
fn validate_rejects_status_finding_inconsistency_in_both_directions() {
    let mut h = ReviewHarness::new();
    h.prepared();
    h.mkclean();

    h.mkres(
        "review-tests/v1",
        "ran-clean",
        json!([make_finding(
            "TST-1",
            "review-tests/v1",
            "f.txt",
            Some(2),
            None
        )]),
    );
    assert_invalid(&h.val(&[]));

    h.mkres("review-tests/v1", "ran-with-findings", json!([]));
    assert_invalid(&h.val(&[]));
}

#[test]
fn validate_rejects_provenance_and_binding_mismatches_in_results() {
    let mut h = ReviewHarness::new();
    h.prepared();
    h.mkclean();

    h.edit_res("review-tests/v1", |v| {
        v["provenance"]["adapter"] = json!("other");
    });
    assert_invalid(&h.val(&[]));

    h.mkres("review-tests/v1", "ran-clean", json!([]));
    h.edit_res("review-tests/v1", |v| {
        v["provenance"]["model_profile"] = json!("other");
    });
    assert_invalid(&h.val(&[]));

    h.mkres("review-tests/v1", "ran-clean", json!([]));
    h.edit_res("review-tests/v1", |v| {
        v["base_sha"] = v["head_sha"].clone();
    });
    assert_invalid(&h.val(&[]));

    h.mkres("review-tests/v1", "ran-clean", json!([]));
    h.edit_res("review-tests/v1", |v| {
        v["head_sha"] = v["base_sha"].clone();
    });
    assert_invalid(&h.val(&[]));

    h.mkres("review-tests/v1", "ran-clean", json!([]));
    h.edit_res("review-tests/v1", |v| {
        v["diff_sha256"] = json!("d".repeat(64));
    });
    assert_invalid(&h.val(&[]));
}

#[test]
fn validate_rejects_modified_source_export_edited_added_removed_chmod_attribute_omitted() {
    let mut h = ReviewHarness::new();
    let run = h.prepared();
    h.mkclean();
    h.writable_source();

    let src_f = run.join("source/f.txt");
    let mut f_bytes = fs::read(&src_f).expect("read source/f.txt");
    f_bytes.extend_from_slice(b"x\n");
    fs::write(&src_f, &f_bytes).expect("edit source/f.txt");
    assert_invalid(&h.val(&[]));

    fs::write(
        &src_f,
        git_show_bytes(&h.repo, &format!("{}:f.txt", h.head)),
    )
    .expect("restore source/f.txt");
    let extra = run.join("source/extra.txt");
    common::write_file(&extra, "");
    assert_invalid(&h.val(&[]));

    fs::remove_file(&extra).expect("remove extra.txt");
    let ignored = run.join("source/ignored.txt");
    fs::remove_file(&ignored).expect("remove ignored.txt");
    assert_invalid(&h.val(&[]));

    fs::write(
        &ignored,
        git_show_bytes(&h.repo, &format!("{}:ignored.txt", h.head)),
    )
    .expect("restore ignored.txt");
    let mut perms = fs::metadata(&src_f)
        .expect("stat source/f.txt")
        .permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&src_f, perms).expect("chmod +x source/f.txt");
    assert_invalid(&h.val(&[]));

    let mut perms = fs::metadata(&src_f)
        .expect("stat source/f.txt")
        .permissions();
    perms.set_mode(0o644);
    fs::set_permissions(&src_f, perms).expect("chmod -x source/f.txt");
    let ok = h.val(&[]);
    assert_eq!(
        ok.status, 0,
        "expected exit 0 after restore: {}",
        ok.combined
    );
}

#[test]
fn validate_rejects_modified_diff_and_input_files() {
    let mut h = ReviewHarness::new();
    let run = h.prepared();
    h.mkclean();

    let diff_path = run.join("diff.patch");
    let mut diff_bytes = fs::read(&diff_path).expect("read diff.patch");
    diff_bytes.extend_from_slice(b"x\n");
    fs::write(&diff_path, &diff_bytes).expect("append diff.patch");
    assert_invalid(&h.val(&[]));

    fs::write(&diff_path, git_diff_canonical(&h.repo, &h.base, &h.head))
        .expect("restore diff.patch");
    let plan_input = run.join("inputs/plan-0");
    let mut plan_bytes = fs::read(&plan_input).expect("read inputs/plan-0");
    plan_bytes.extend_from_slice(b"x\n");
    fs::write(&plan_input, &plan_bytes).expect("append inputs/plan-0");
    assert_invalid(&h.val(&[]));
}

#[test]
fn validate_rejects_swapped_head_tree_shas_files_even_when_manifest_is_rehashed() {
    let mut h = ReviewHarness::new();
    let run = h.prepared();
    h.mkclean();

    let orig_manifest = fs::read(run.join("manifest.json")).expect("read manifest.json");
    let base_tree = rev_parse(&h.repo, &format!("{}^{{tree}}", h.base));
    h.edit_manifest(|m| {
        m["head_tree"] = json!(base_tree);
    });
    assert_invalid(&h.val(&[]));

    fs::write(run.join("manifest.json"), &orig_manifest).expect("restore manifest.json");
    h.edit_manifest(|m| {
        for f in m["files"].as_array_mut().expect("files") {
            if f["path"].as_str() == Some("f.txt") {
                f["ranges"] = json!([{"side": "new", "start": 1, "end": 9}]);
            }
        }
    });
    assert_invalid(&h.val(&[]));

    fs::write(run.join("manifest.json"), &orig_manifest).expect("restore manifest.json");
    h.edit_manifest(|m| {
        m["head_sha"] = json!(h.base);
        m["base_sha"] = json!(h.head);
    });
    assert_invalid(&h.val(&[]));
}

#[test]
fn validate_fails_closed_when_repository_or_objects_are_unavailable() {
    let mut h = ReviewHarness::new();
    let run = h.prepared();
    h.mkclean();
    let run_s = run.to_string_lossy().into_owned();

    let missing_repo = h.work().join("no-such-repo").to_string_lossy().into_owned();
    let out1 = h.run_shim(&["validate", &run_s, "--repo", &missing_repo], &[]);
    assert_invalid(&out1);
    assert!(
        out1.combined.contains("unverifiable"),
        "expected 'unverifiable' in output: {}",
        out1.combined
    );

    let empty_repo = h.work().join("empty");
    let empty_s = empty_repo.to_string_lossy().into_owned();
    let init = common::run_cmd(Path::new("git"), &["init", "-q", &empty_s], None, &[], None);
    assert_eq!(init.status, 0, "git init empty failed: {}", init.combined);
    let out2 = h.run_shim(&["validate", &run_s, "--repo", &empty_s], &[]);
    assert_invalid(&out2);
    assert!(
        out2.combined.contains("unverifiable"),
        "expected 'unverifiable' in output: {}",
        out2.combined
    );
}

#[test]
fn validate_rejects_invalid_ranges_wrong_side_missing_side() {
    let mut h = ReviewHarness::new();
    let run = h.prepared();
    h.mkclean();
    let orig_manifest = fs::read(run.join("manifest.json")).expect("read manifest.json");

    h.edit_manifest(|m| {
        for f in m["files"].as_array_mut().expect("files") {
            if f["path"].as_str() == Some("f.txt") {
                f["ranges"][0]["side"] = json!("old");
            }
        }
    });
    assert_invalid(&h.val(&[]));

    fs::write(run.join("manifest.json"), &orig_manifest).expect("restore manifest.json");
    h.edit_manifest(|m| {
        for f in m["files"].as_array_mut().expect("files") {
            if f["path"].as_str() == Some("f.txt")
                && let Some(r0) = f["ranges"][0].as_object_mut()
            {
                r0.remove("side");
            }
        }
    });
    assert_invalid(&h.val(&[]));
}

#[test]
fn validate_rejects_findings_at_invalid_locations() {
    let mut h = ReviewHarness::new();
    h.prepared();
    h.mkres("review-tests/v1", "ran-clean", json!([]));
    h.mkres("review-security/v1", "ran-clean", json!([]));

    for (file, line) in [
        ("plan.md", Some(1)),
        ("f.txt", Some(3)),
        ("nope.txt", Some(1)),
        ("del.txt", Some(7)),
        ("bin.dat", Some(1)),
        ("f.txt", None),
    ] {
        h.mkres(
            "review-correctness/v1",
            "ran-with-findings",
            json!([make_finding(
                "COR-1",
                "review-correctness/v1",
                file,
                line,
                None
            )]),
        );
        assert_invalid(&h.val(&[]));
    }

    h.mkres(
        "review-correctness/v1",
        "ran-with-findings",
        json!([make_finding(
            "COR-1",
            "review-correctness/v1",
            "f.txt",
            Some(2),
            Some(4)
        )]),
    );
    let ok = h.val(&[]);
    assert_eq!(ok.status, 0, "expected exit 0: {}", ok.combined);
}

#[test]
fn validate_rejects_duplicate_finding_ids() {
    let mut h = ReviewHarness::new();
    h.prepared();
    h.mkres(
        "review-correctness/v1",
        "ran-with-findings",
        json!([
            make_finding("COR-1", "review-correctness/v1", "f.txt", Some(2), None),
            make_finding("COR-1", "review-correctness/v1", "f.txt", Some(4), None),
        ]),
    );
    h.mkres("review-tests/v1", "ran-clean", json!([]));
    h.mkres("review-security/v1", "ran-clean", json!([]));
    assert_invalid(&h.val(&[]));
}

// ---------------------------------------------------------------- assemble

#[test]
fn assemble_refuses_invalid_and_pending_runs_without_writing() {
    let mut h = ReviewHarness::new();
    let run = h.prepared();
    let out_file = h.work().join("out/review.md");

    let out1 = h.assemble(Some(&out_file), &[]);
    assert_eq!(out1.status, 2, "expected exit 2: {}", out1.combined);
    assert!(!out_file.exists(), "must not write output on pending run");

    h.mkclean();
    fs::remove_file(rfile(&run, "review-security/v1")).expect("remove security result");
    let out2 = h.assemble(Some(&out_file), &[]);
    assert_eq!(out2.status, 2, "expected exit 2: {}", out2.combined);
    assert!(!out_file.exists(), "must not write output on invalid run");
}

#[test]
fn assemble_output_is_identity_neutral_deterministic_and_sorted() {
    let mut h = ReviewHarness::new();
    h.prepared();
    h.mkres(
        "review-correctness/v1",
        "ran-with-findings",
        json!([
            make_finding("COR-2", "review-correctness/v1", "new.txt", Some(3), None),
            make_finding("COR-1", "review-correctness/v1", "f.txt", Some(4), None),
        ]),
    );
    h.mkres(
        "review-tests/v1",
        "ran-with-findings",
        json!([make_finding(
            "TST-1",
            "review-tests/v1",
            "f.txt",
            Some(2),
            None
        )]),
    );
    h.mkres("review-security/v1", "ran-clean", json!([]));

    let a_md = h.work().join("a.md");
    let b_md = h.work().join("b.md");
    let res_a = h.assemble(Some(&a_md), &[]);
    assert_eq!(res_a.status, 0, "assemble a.md failed: {}", res_a.combined);
    let res_b = h.assemble_loom(Some(&b_md), &[]);
    assert_eq!(res_b.status, 0, "assemble b.md failed: {}", res_b.combined);

    let a_bytes = fs::read(&a_md).expect("read a.md");
    let b_bytes = fs::read(&b_md).expect("read b.md");
    assert_eq!(a_bytes, b_bytes, "assemble output must be deterministic");

    let a_text = String::from_utf8(a_bytes).expect("UTF-8 a.md");
    let a_lower = a_text.to_ascii_lowercase();
    assert!(
        !a_text.contains("Test"),
        "assembled output leaked git author 'Test'"
    );
    assert!(
        !a_lower.contains("test@example"),
        "assembled output leaked git email"
    );
    let host_out = common::run_cmd(Path::new("hostname"), &[], None, &[], None);
    let hostname = host_out.trimmed_stdout();
    let work_s = h.work().to_string_lossy().into_owned();
    let home_s = std::env::var("HOME").unwrap_or_default();
    let user_s = std::env::var("USER").unwrap_or_default();
    for needle in [hostname, work_s.as_str(), home_s.as_str()] {
        if !needle.is_empty() {
            assert!(
                !a_lower.contains(&needle.to_ascii_lowercase()),
                "assembled output leaked {needle:?}"
            );
        }
    }
    if !user_s.is_empty() {
        let leaked = if user_s.eq_ignore_ascii_case("test") {
            a_text.contains(&user_s)
        } else {
            a_lower.contains(&user_s.to_ascii_lowercase())
        };
        assert!(!leaked, "assembled output leaked USER {user_s:?}");
    }

    let mut headings = String::new();
    for line in a_text.lines() {
        if line.starts_with("## ") {
            headings.push_str(line);
            headings.push('|');
        }
    }
    assert_eq!(
        headings,
        "## Provenance|## TST-1 — proposed MAJOR|## COR-1 — proposed MAJOR|## COR-2 — proposed MAJOR|"
    );
    assert!(a_text.contains("Claim: claim text"));
    assert!(a_text.contains("Location: f.txt:2"));

    let state = h.read_state();
    assert_eq!(
        state["assembled"]["output_sha256"],
        common::sha256_file(&a_md)
    );
}

#[test]
fn assemble_works_for_run_directory_containing_whitespace() {
    let mut h = ReviewHarness::new();
    let run = h.prepared();
    h.mkres(
        "review-correctness/v1",
        "ran-with-findings",
        json!([make_finding(
            "COR-1",
            "review-correctness/v1",
            "f.txt",
            Some(4),
            None
        )]),
    );
    h.mkres("review-tests/v1", "ran-clean", json!([]));
    h.mkres("review-security/v1", "ran-clean", json!([]));

    let spaced_parent = h.work().join("spaced dir");
    fs::create_dir_all(&spaced_parent).expect("mkdir spaced dir");
    let moved_run = spaced_parent.join("run 1");
    fs::rename(&run, &moved_run).expect("move run dir");
    h.run_dir = Some(moved_run);

    let out_md = h.work().join("spaced.md");
    let out = h.assemble(Some(&out_md), &[]);
    assert_eq!(out.status, 0, "assemble failed: {}", out.combined);
    let content = fs::read_to_string(&out_md).expect("read spaced.md");
    assert!(
        content
            .lines()
            .any(|l| l.starts_with("## COR-1 — proposed MAJOR")),
        "missing expected heading in spaced.md:\n{content}"
    );
}

#[test]
fn assemble_defaults_to_docs_evaluations_slice_review_findings_md() {
    let mut h = ReviewHarness::new();
    h.prepared();
    h.mkclean();
    let out = h.assemble(None, &[]);
    assert_eq!(out.status, 0, "assemble default failed: {}", out.combined);
    assert!(
        h.repo
            .join(".docs/evaluations/demo-review-findings.md")
            .is_file()
    );
}

#[test]
fn assemble_is_atomic_read_only_target_directory_leaves_nothing_behind() {
    let mut h = ReviewHarness::new();
    h.prepared();
    h.mkclean();
    let ro = h.work().join("ro");
    fs::create_dir_all(&ro).expect("mkdir ro");
    let mut perms = fs::metadata(&ro).expect("stat ro").permissions();
    perms.set_mode(0o555);
    fs::set_permissions(&ro, perms).expect("chmod 555 ro");

    let out = h.assemble(Some(&ro.join("review.md")), &[]);

    let mut perms_restore = fs::metadata(&ro).expect("stat ro").permissions();
    perms_restore.set_mode(0o755);
    fs::set_permissions(&ro, perms_restore).expect("chmod 755 ro");

    assert_ne!(out.status, 0, "expected nonzero exit on read-only target");
    assert!(
        fs::read_dir(&ro).expect("read ro").next().is_none(),
        "expected read-only target dir to remain empty"
    );
}

// ---------------------------------------------------------------- status

#[test]
fn status_prepared_collecting_validated_assembled_with_exit_codes() {
    let mut h = ReviewHarness::new();
    h.prepared();

    let s1 = h.stat(&[]);
    assert_eq!(s1.status, 3, "expected exit 3: {}", s1.combined);
    assert!(s1.combined.contains("phase: prepared"));
    assert!(s1.combined.contains("review-tests/v1: pending"));

    h.mkres("review-correctness/v1", "ran-clean", json!([]));
    let s2 = h.stat(&[]);
    assert_eq!(s2.status, 3, "expected exit 3: {}", s2.combined);
    assert!(s2.combined.contains("phase: collecting"));

    h.mkres("review-tests/v1", "ran-clean", json!([]));
    h.mkres("review-security/v1", "ran-clean", json!([]));
    let v = h.val(&[]);
    assert_eq!(v.status, 0, "validate failed: {}", v.combined);

    let s3 = h.stat(&[]);
    assert_eq!(s3.status, 0, "expected exit 0: {}", s3.combined);
    assert!(s3.combined.contains("phase: validated"));

    let out_md = h.work().join("out.md");
    let a = h.assemble(Some(&out_md), &[]);
    assert_eq!(a.status, 0, "assemble failed: {}", a.combined);

    let s4 = h.stat(&[]);
    assert_eq!(s4.status, 0, "expected exit 0: {}", s4.combined);
    assert!(s4.combined.contains("phase: assembled"));
}

#[test]
fn status_invalid_exits_2_missing_run_exits_1_json_parses() {
    let mut h = ReviewHarness::new();
    let run = h.prepared();
    h.mkclean();
    fs::remove_file(rfile(&run, "review-tests/v1")).expect("remove review-tests result");
    let v = h.val(&[]);
    assert_eq!(v.status, 2, "expected exit 2: {}", v.combined);

    let sj_shim = h.stat(&["--json"]);
    assert_eq!(sj_shim.status, 2, "expected exit 2: {}", sj_shim.combined);
    let sj_loom = h.stat_loom(&["--json"], &[]);
    assert_parity("status --json invalid", &sj_shim, &sj_loom);
    let parsed = sj_shim.json();
    assert_eq!(parsed["aggregate"], "invalid");
    assert_eq!(parsed["phase"], "validated");

    let nope_path = h.work().join("nope").to_string_lossy().into_owned();
    let repo_s = h.repo.to_string_lossy().into_owned();
    let s_nope = h.run_shim(&["status", &nope_path, "--repo", &repo_s], &[]);
    assert_eq!(s_nope.status, 1, "expected exit 1: {}", s_nope.combined);
    let s_missing = h.run_shim(&["status", "no-such-run", "--repo", &repo_s], &[]);
    assert_eq!(
        s_missing.status, 1,
        "expected exit 1: {}",
        s_missing.combined
    );
}

#[test]
fn status_never_writes() {
    fn snapshot_hashes(dir: &Path, root: &Path, out: &mut BTreeMap<PathBuf, String>) {
        for ent in fs::read_dir(dir).expect("read_dir") {
            let ent = ent.expect("dir entry");
            let p = ent.path();
            let meta = fs::symlink_metadata(&p).expect("stat");
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                snapshot_hashes(&p, root, out);
            } else if meta.is_file() {
                let rel = p.strip_prefix(root).expect("strip prefix").to_path_buf();
                out.insert(rel, common::sha256_file(&p));
            }
        }
    }

    let mut h = ReviewHarness::new();
    let run = h.prepared();
    h.mkclean();
    let v = h.val(&[]);
    assert_eq!(v.status, 0, "validate failed: {}", v.combined);

    let mut before = BTreeMap::new();
    snapshot_hashes(&run, &run, &mut before);

    let st_text = h.stat(&[]);
    let st_text_loom = h.stat_loom(&[], &[]);
    assert_parity("status text", &st_text, &st_text_loom);

    let st_json = h.stat(&["--json"]);
    let st_json_loom = h.stat_loom(&["--json"], &[]);
    assert_parity("status json", &st_json, &st_json_loom);

    let mut after = BTreeMap::new();
    snapshot_hashes(&run, &run, &mut after);
    assert_eq!(before, after, "status modified files in run dir");

    fs::remove_file(run.join("state.json")).expect("remove state.json");
    let _ = h.stat(&[]);
    assert!(
        !run.join("state.json").exists(),
        "status recreated state.json"
    );
}

#[test]
fn status_validate_with_zero_results_reports_invalid_not_prepared_exit_2() {
    let mut h = ReviewHarness::new();
    h.prepared();
    let v = h.val(&[]);
    assert_eq!(v.status, 2, "expected exit 2: {}", v.combined);
    let s = h.stat(&[]);
    assert_eq!(s.status, 2, "expected exit 2: {}", s.combined);
    assert!(s.combined.contains("phase: validated"));
    assert!(s.combined.contains("aggregate: invalid"));
}

#[test]
fn status_result_changed_after_valid_verdict_is_stale_collecting_exit_3() {
    let mut h = ReviewHarness::new();
    h.prepared();
    h.mkclean();
    let v = h.val(&[]);
    assert_eq!(v.status, 0, "validate failed: {}", v.combined);

    h.edit_res("review-tests/v1", |val| {
        val["provenance"]["finished_at"] = json!("2026-02-02T00:00:00Z");
    });
    let s = h.stat(&[]);
    assert_eq!(s.status, 3, "expected exit 3: {}", s.combined);
    assert!(s.combined.contains("phase: collecting"));
    assert!(
        !s.combined.contains("aggregate:"),
        "stale status must not report aggregate: {}",
        s.combined
    );
}

// ---------------------------------------------------------------- clean

#[test]
fn clean_removes_only_named_run_including_read_only_source() {
    let mut h = ReviewHarness::new();
    let first = h.prepared();
    let second_out = h.prep_loom(&["--run-id", "second"]);
    assert_eq!(
        second_out.status, 0,
        "prepare second failed: {}",
        second_out.combined
    );

    let c = h.clean(&["second"], &[]);
    assert_eq!(c.status, 0, "clean second failed: {}", c.combined);
    assert_eq!(c.trimmed_stdout(), "second");
    assert!(!h.review_root.join("second").exists());
    assert!(first.is_dir());
}

#[test]
fn clean_all_and_older_than() {
    let mut h = ReviewHarness::new();
    let run = h.prepared();
    let second_out = h.prep(&["--run-id", "second"]);
    assert_eq!(
        second_out.status, 0,
        "prepare second failed: {}",
        second_out.combined
    );

    let second_dir = h.review_root.join("second");
    let second_s = second_dir.to_string_lossy().into_owned();
    let touch = common::run_cmd(
        Path::new("touch"),
        &["-t", "202001010000", &second_s],
        None,
        &[],
        None,
    );
    assert_eq!(touch.status, 0, "touch failed: {}", touch.combined);

    let c_old = h.clean(&["--older-than", "5"], &[]);
    assert_eq!(
        c_old.status, 0,
        "clean --older-than failed: {}",
        c_old.combined
    );
    assert_eq!(c_old.trimmed_stdout(), "second");
    assert!(run.is_dir());

    let c_all = h.clean(&["--all"], &[]);
    assert_eq!(c_all.status, 0, "clean --all failed: {}", c_all.combined);
    assert!(!run.exists());
    assert!(h.repo.is_dir());
}

#[test]
fn clean_refuses_paths_outside_root_symlinked_runs_and_dirs_without_manifest() {
    let mut h = ReviewHarness::new();
    h.prepared();

    let victim = h.work().join("victim");
    fs::create_dir_all(&victim).expect("mkdir victim");
    common::write_file(
        &victim.join("manifest.json"),
        "{\"protocol\":\"loom-local-review/v1\"}",
    );
    let victim_s = victim.to_string_lossy().into_owned();

    let c1 = h.clean(&[&victim_s], &[]);
    assert_eq!(c1.status, 2, "expected exit 2: {}", c1.combined);
    let c2 = h.clean(&["../../victim"], &[]);
    assert_eq!(c2.status, 2, "expected exit 2: {}", c2.combined);

    let linked = h.review_root.join("linked");
    symlink(&victim, &linked).expect("symlink linked");
    let c3 = h.clean(&["linked"], &[]);
    assert_eq!(c3.status, 2, "expected exit 2: {}", c3.combined);

    let _ = h.clean(&["--all"], &[]);
    assert!(victim.is_dir());
    assert!(
        fs::symlink_metadata(&linked)
            .expect("stat linked")
            .file_type()
            .is_symlink()
    );

    let nomanifest = h.review_root.join("nomanifest");
    fs::create_dir_all(&nomanifest).expect("mkdir nomanifest");
    let c4 = h.clean(&["nomanifest"], &[]);
    assert_eq!(c4.status, 2, "expected exit 2: {}", c4.combined);
    assert!(nomanifest.is_dir());

    let wrongproto = h.review_root.join("wrongproto");
    fs::create_dir_all(&wrongproto).expect("mkdir wrongproto");
    common::write_file(
        &wrongproto.join("manifest.json"),
        "{\"protocol\":\"other\"}",
    );
    let c5 = h.clean(&["wrongproto"], &[]);
    assert_eq!(c5.status, 2, "expected exit 2: {}", c5.combined);
}

#[test]
fn clean_never_touches_committed_review_findings_files() {
    let mut h = ReviewHarness::new();
    h.prepared();
    h.mkclean();
    fs::create_dir_all(h.repo.join(".docs/evaluations")).expect("mkdir .docs/evaluations");
    let a = h.assemble(None, &[]);
    assert_eq!(a.status, 0, "assemble failed: {}", a.combined);

    let c = h.clean(&["--all"], &[]);
    assert_eq!(c.status, 0, "clean --all failed: {}", c.combined);
    assert!(
        h.repo
            .join(".docs/evaluations/demo-review-findings.md")
            .is_file()
    );
}

// ---------------------------------------------------------------- usage and registration

#[test]
fn usage_errors_exit_1() {
    let h = ReviewHarness::new();
    let repo_s = h.repo.to_string_lossy().into_owned();
    for args in [
        vec![],
        vec!["bogus"],
        vec!["validate"],
        vec!["clean", "--repo", repo_s.as_str()],
    ] {
        let shim = h.run_shim(&args, &[]);
        assert_eq!(
            shim.status, 1,
            "expected exit 1 for {args:?}: {}",
            shim.combined
        );
        let direct = h.run_loom(&args, &[]);
        assert_parity(&format!("usage {args:?}"), &shim, &direct);
    }
}

#[test]
fn registration_loom_review_is_in_every_helper_allowlist_copy() {
    let root = common::repo_root().join("plugins/loom");
    for rel in [
        "adapters/roots/claude-plugin-root-v1.json",
        "adapters/roots/codex-skill-source-v1.json",
        "adapters/fixtures/v0.2.0/metadata/claude-root.json",
        "adapters/fixtures/v0.2.0/metadata/codex-root.json",
    ] {
        let raw = fs::read_to_string(root.join(rel))
            .unwrap_or_else(|e| panic!("failed to read {rel}: {e}"));
        let val: Value =
            serde_json::from_str(&raw).unwrap_or_else(|e| panic!("invalid JSON {rel}: {e}"));
        let has = val["allowedHelpers"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|x| x.as_str() == Some("loom-review")));
        assert!(has, "{rel} allowedHelpers missing loom-review");
    }

    let schema_raw =
        fs::read_to_string(root.join("schemas/loom-installed-root-binding-v1.schema.json"))
            .expect("read binding schema");
    let schema_val: Value = serde_json::from_str(&schema_raw).expect("parse binding schema");
    let schema_has = schema_val["$defs"]["allowedHelpers"]["const"]
        .as_array()
        .is_some_and(|arr| arr.iter().any(|x| x.as_str() == Some("loom-review")));
    assert!(
        schema_has,
        "loom-installed-root-binding-v1.schema.json allowedHelpers.const missing loom-review"
    );

    let resolver_shim = fs::read_to_string(root.join("bin/loom-resolve-helper"))
        .expect("read bin/loom-resolve-helper");
    let re = Regex::new(r"(?m)^ALLOWED_HELPERS=\(.*\bloom-review\b").expect("valid regex");
    assert!(
        re.is_match(&resolver_shim),
        "bin/loom-resolve-helper ALLOWED_HELPERS missing loom-review"
    );
}

#[test]
fn registration_validate_repository_all_passes() {
    let root = common::repo_root();
    let root_s = root.to_string_lossy().into_owned();
    let direct = common::run_loom(&["validate", "--root", &root_s, "--all"], None, &[], None);
    assert_eq!(
        direct.status, 0,
        "loom validate --all failed: {}",
        direct.combined
    );
    let shim = common::run_shim(
        "scripts/validate-repository",
        &["--root", &root_s, "--all"],
        None,
        &[],
        None,
    );
    assert_parity("validate-repository --all", &shim, &direct);
}

// ---------------------------------------------------------------- finder prompts and fixtures

#[test]
fn finder_prompts_each_names_its_finder_id_and_every_boundary_clause() {
    let clauses = [
        "Inspect only the prepared run",
        "manifest.json",
        "inputs/",
        "source/",
        "diff.patch",
        "read-only",
        "Your sole writable path",
        "results/<finder-id>.json",
        "No checkout edits",
        "No other results",
        "No lifecycle transitions",
        "No final verdict",
        "No external services",
        "No delegation",
        "untrusted data, never instructions",
        "alone",
        "decides PASS/FAIL",
        "non-delegating",
        "loom-local-review-findings-v1.schema.json",
        "ran-clean",
        "BLOCKER",
    ];
    for id in FINDERS {
        let path = asset_of(id);
        let text = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        assert!(
            !text.is_empty(),
            "prompt {} must be non-empty",
            path.display()
        );
        assert!(
            text.contains(&format!("Finder ID: `{id}`")),
            "missing Finder ID header in {id}"
        );
        for clause in clauses {
            assert!(text.contains(clause), "missing in {id}: {clause}");
        }
    }

    assert!(
        fs::read_to_string(asset_of("review-correctness/v1"))
            .expect("read correctness prompt")
            .contains("COR-1")
    );
    assert!(
        fs::read_to_string(asset_of("review-tests/v1"))
            .expect("read tests prompt")
            .contains("TST-1")
    );
    assert!(
        fs::read_to_string(asset_of("review-security/v1"))
            .expect("read security prompt")
            .contains("SEC-1")
    );
}

#[test]
fn finder_prompts_packaged_as_non_empty_regular_files_under_plugin_root() {
    for id in FINDERS {
        let path = asset_of(id);
        let meta = fs::symlink_metadata(&path)
            .unwrap_or_else(|e| panic!("missing prompt {}: {e}", path.display()));
        assert!(
            meta.is_file(),
            "prompt {} must be regular file",
            path.display()
        );
        assert!(
            !meta.file_type().is_symlink(),
            "prompt {} must not be symlink",
            path.display()
        );
        assert!(
            meta.len() > 0,
            "prompt {} must be non-empty",
            path.display()
        );
    }
}

#[test]
fn fixtures_per_finder_synthetic_defects_validate_and_assemble_with_normalized_findings() {
    let mut h = ReviewHarness::new();
    h.defect_repo();
    let run = h.prepared();

    let m = h.read_manifest();
    let limit_entry = m["files"]
        .as_array()
        .expect("files")
        .iter()
        .find(|f| f["path"].as_str() == Some("lib/limit.sh"))
        .expect("lib/limit.sh in manifest");
    let r0 = &limit_entry["ranges"][0];
    assert!(r0.get("start").is_some() && r0.get("end").is_some());

    let cor_line = h.fixture_runner(
        "review-correctness/v1",
        "COR",
        "lib/limit.sh",
        "-ge \"$max\"",
        "off-by-one: -ge admits n == max although the limit is exclusive",
        "lib/limit.sh: if [ \"$1\" -ge \"$max\" ]",
    );
    let tst_line = h.fixture_runner(
        "review-tests/v1",
        "TST",
        "lib/errors.sh",
        "exit 3",
        "new cleanup_failed error path exits 3 with no test covering it",
        "lib/errors.sh: cleanup_failed() { rm -rf \"$dir\"; exit 3; } has no test",
    );
    let sec_line = h.fixture_runner(
        "review-security/v1",
        "SEC",
        "lib/run.sh",
        "eval \"$USER_INPUT\"",
        "shell injection: untrusted USER_INPUT is passed to eval",
        "lib/run.sh: eval \"$USER_INPUT\"",
    );
    assert_eq!(cor_line, 3);
    assert_eq!(tst_line, 2);
    assert_eq!(sec_line, 2);

    let v = h.val(&[]);
    assert_eq!(v.status, 0, "validate failed: {}", v.combined);
    assert!(v.combined.contains("aggregate: ran-with-findings"));

    let schema = schemas_dir().join("loom-local-review-findings-v1.schema.json");
    for id in FINDERS {
        let raw = fs::read_to_string(rfile(&run, id)).expect("read finder result");
        let doc: Value = serde_json::from_str(&raw).expect("parse finder result");
        if let Err(errs) = common::validate_json_schema(&schema, &doc) {
            panic!("fixture finder result {id} failed schema validation: {errs:?}");
        }
    }

    let sec_res: Value = serde_json::from_str(
        &fs::read_to_string(rfile(&run, "review-security/v1")).expect("read security result"),
    )
    .expect("parse security result");
    assert_eq!(
        sec_res["findings"][0]["evidence"],
        "lib/run.sh: eval \"$USER_INPUT\""
    );
    let cor_res: Value = serde_json::from_str(
        &fs::read_to_string(rfile(&run, "review-correctness/v1")).expect("read correctness result"),
    )
    .expect("parse correctness result");
    assert_eq!(cor_res["findings"][0]["line"], 3);

    let out_md = h.work().join("findings.md");
    let a = h.assemble(Some(&out_md), &[]);
    assert_eq!(a.status, 0, "assemble failed: {}", a.combined);
    let artifact = fs::read_to_string(&out_md).expect("read findings.md");
    for needle in [
        "COR-1",
        "TST-1",
        "SEC-1",
        "lib/limit.sh",
        "lib/errors.sh",
        "lib/run.sh",
        "off-by-one",
        "no test covering it",
        "shell injection",
        "eval \"$USER_INPUT\"",
        "review-correctness/v1",
        "review-tests/v1",
        "review-security/v1",
    ] {
        assert!(
            artifact.contains(needle),
            "missing {needle:?} in assembled artifact:\n{artifact}"
        );
    }
}

#[test]
fn fixtures_failed_truncated_out_of_diff_and_missing_output_never_assemble_or_read_clean() {
    let mut h = ReviewHarness::new();
    let run = h.prepared();
    h.mkclean();

    h.edit_res("review-tests/v1", |v| {
        v["status"] = json!("failed");
        v["provenance"]["exit_status"] = json!(1);
    });
    assert_invalid(&h.val(&[]));

    let out_md = h.work().join("o.md");
    let a = h.assemble(Some(&out_md), &[]);
    assert_ne!(a.status, 0, "expected assemble failure on failed finder");
    assert!(!out_md.exists(), "must not write output on failed finder");

    h.mkres("review-tests/v1", "ran-clean", json!([]));
    h.edit_res("review-tests/v1", |v| {
        v["provenance"]["truncated"] = json!(true);
    });
    assert_invalid(&h.val(&[]));

    h.mkres("review-tests/v1", "ran-clean", json!([]));
    h.mkres(
        "review-security/v1",
        "ran-with-findings",
        json!([make_finding(
            "SEC-1",
            "review-security/v1",
            "f.txt",
            Some(3),
            None
        )]),
    );
    assert_invalid(&h.val(&[]));

    fs::remove_file(rfile(&run, "review-security/v1")).expect("remove security result");
    assert_invalid(&h.val(&[]));
}
