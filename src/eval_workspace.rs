use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::util::{
    CmdResult, canonical_json_compact, canonical_json_sha256, has_duplicate_json_keys, kill_pid,
    setpgid_self, sha256_bytes, sha256_file,
};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_sig: i32) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

unsafe extern "C" {
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
}

const RESERVED_ENV: &[&str] = &[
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
    "LOOM_EVAL_DEPS",
    "LOOM_EVAL_BUILD",
    "LOOM_EVAL_SCRATCH",
];

const ADR23_ROOT_COMMIT: &str = "523cc0138fa671c194104d03523fed613ec6fe5b";
const ADR23_BLOB_SHA: &str = "ae4bdb4ae51093e6314e961ac0124622c20e3d20";
const BOOTSTRAP_CLOSED_SLICES: &[&str] = &[
    "ci-baseline",
    "client-floor-adapter-smoke",
    "coord-identifier-boundaries",
    "coord-lock-ownership",
    "coord-schema-cas",
    "remote-first-integration-candidate",
    "coordination-state-separation",
    "identity-guard-contract",
    "precompact-per-session",
    "local-review-helper",
    "local-review-agents",
    "local-review-orchestration",
    "local-review-defect-battery",
    "sanitized-evaluation-workspace",
    "evaluation-output-recorder",
];

fn run_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9._-]{0,63}$").expect("run_id regex"))
}

fn sha_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^([0-9a-f]{40}|[0-9a-f]{64})$").expect("sha regex"))
}

fn sha256_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[0-9a-f]{64}$").expect("sha256 regex"))
}

fn utc_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$").expect("utc regex")
    })
}

fn env_name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").expect("env_name regex"))
}

fn tool_name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9._+-]+$").expect("tool_name regex"))
}

fn safe_stem_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]*$").expect("safe_stem regex"))
}

fn attempt_name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^attempt-[1-9][0-9]*$").expect("attempt regex"))
}

fn finding_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Z]{2,5}-[0-9]+$").expect("finding_id regex"))
}

fn utc_now() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn safe_rel(p: &str) -> bool {
    if p.is_empty()
        || p.starts_with('/')
        || p.ends_with('/')
        || p.contains("//")
        || p.contains('\\')
        || p.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return false;
    }
    for seg in p.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg == ".git" {
            return false;
        }
    }
    true
}

fn nocntrl(label: &str, v: &str) -> Result<(), i32> {
    if v.bytes().any(|b| b < 0x20 || b == 0x7f) {
        eprintln!("loom-eval-workspace: control byte in {label}");
        return Err(2);
    }
    Ok(())
}

fn overlaps(a: &Path, b: &Path) -> bool {
    let sa = format!("{}/", a.to_string_lossy().trim_end_matches('/'));
    let sb = format!("{}/", b.to_string_lossy().trim_end_matches('/'));
    let ab = a.to_string_lossy();
    let bb = b.to_string_lossy();
    sa.starts_with(&format!("{}/", bb.trim_end_matches('/')))
        || sb.starts_with(&format!("{}/", ab.trim_end_matches('/')))
}

fn regular_external(p: &Path) -> bool {
    match fs::symlink_metadata(p) {
        Ok(m) => !m.file_type().is_symlink() && m.is_file() && m.nlink() == 1,
        Err(_) => false,
    }
}

fn mode_bits(p: &Path) -> Option<u32> {
    fs::symlink_metadata(p)
        .ok()
        .map(|m| m.permissions().mode() & 0o7777)
}

fn make_tree_writable(path: &Path) {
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
                make_tree_writable(&ent.path());
            }
        }
    } else if meta.is_file() {
        let mut perms = meta.permissions();
        perms.set_mode(perms.mode() | 0o200);
        let _ = fs::set_permissions(path, perms);
    }
}

fn make_tree_readonly(path: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("stat failed for {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if meta.is_dir() {
        for ent in fs::read_dir(path)
            .map_err(|e| format!("readdir failed for {}: {e}", path.display()))?
            .flatten()
        {
            make_tree_readonly(&ent.path())?;
        }
        let mut perms = meta.permissions();
        perms.set_mode(perms.mode() & !0o222);
        fs::set_permissions(path, perms)
            .map_err(|e| format!("chmod failed for {}: {e}", path.display()))?;
    } else if meta.is_file() {
        let mut perms = meta.permissions();
        perms.set_mode(perms.mode() & !0o222);
        fs::set_permissions(path, perms)
            .map_err(|e| format!("chmod failed for {}: {e}", path.display()))?;
    }
    Ok(())
}

struct EvalGuard {
    work: PathBuf,
    build: Option<PathBuf>,
    root_created: Option<PathBuf>,
    pubtmp: Option<PathBuf>,
    exec_dir: Option<PathBuf>,
    exec_run_root: Option<PathBuf>,
    gpid: Option<i32>,
}

impl EvalGuard {
    fn new() -> Result<Self, String> {
        let base = std::env::var("TMPDIR")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/tmp".to_string());
        let base_path = fs::canonicalize(&base).unwrap_or_else(|_| PathBuf::from(&base));
        let pid = std::process::id();
        let now_ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        for n in 0..1000u32 {
            let candidate = base_path.join(format!("loom-eval-work.{pid}.{now_ns}.{n}"));
            if fs::create_dir(&candidate).is_ok() {
                fs::create_dir(candidate.join("wt"))
                    .map_err(|e| format!("cannot create wt dir: {e}"))?;
                return Ok(Self {
                    work: candidate,
                    build: None,
                    root_created: None,
                    pubtmp: None,
                    exec_dir: None,
                    exec_run_root: None,
                    gpid: None,
                });
            }
        }
        Err("cannot create temp dir".to_string())
    }

    fn rm_exec(&mut self) {
        if let (Some(exec), Some(run_root)) = (self.exec_dir.take(), self.exec_run_root.as_ref())
            && let Ok(m) = fs::symlink_metadata(&exec)
            && !m.file_type().is_symlink()
            && m.is_dir()
            && exec.starts_with(run_root.join("scratch"))
        {
            make_tree_writable(&exec);
            let _ = fs::remove_dir_all(&exec);
        }
    }
}

impl Drop for EvalGuard {
    fn drop(&mut self) {
        if let Some(pg) = self.gpid.take() {
            kill_pid(-pg, 9);
        }
        self.rm_exec();
        if let Some(pt) = self.pubtmp.take() {
            let _ = fs::remove_file(pt);
        }
        if let Some(build) = self.build.take()
            && build.is_dir()
        {
            make_tree_writable(&build);
            let _ = fs::remove_dir_all(&build);
        }
        if let Some(rc) = self.root_created.take() {
            let _ = fs::remove_dir(&rc);
        }
        if self.work.is_dir() {
            let _ = fs::remove_dir_all(&self.work);
        }
    }
}

fn isolated_git_cmd() -> Command {
    let mut cmd = Command::new("git");
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        cmd.env_remove(var);
    }
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
    cmd
}

fn run_git_iso(repo: &Path, args: &[&str]) -> CmdResult {
    let out = isolated_git_cmd()
        .arg("-C")
        .arg(repo)
        .args(args)
        .stdin(Stdio::null())
        .output();
    match out {
        Ok(o) => CmdResult {
            code: o.status.code().unwrap_or(1),
            stdout: String::from_utf8_lossy(&o.stdout)
                .trim_end_matches(['\r', '\n'])
                .to_string(),
            stderr: String::from_utf8_lossy(&o.stderr)
                .trim_end_matches(['\r', '\n'])
                .to_string(),
        },
        Err(e) => CmdResult {
            code: 127,
            stdout: String::new(),
            stderr: e.to_string(),
        },
    }
}

fn gg_raw(common: &Path, args: &[&str]) -> (i32, Vec<u8>, String) {
    let out = isolated_git_cmd()
        .arg(format!("--git-dir={}", common.display()))
        .args(args)
        .stdin(Stdio::null())
        .output();
    match out {
        Ok(o) => (
            o.status.code().unwrap_or(1),
            o.stdout,
            String::from_utf8_lossy(&o.stderr)
                .trim_end_matches(['\r', '\n'])
                .to_string(),
        ),
        Err(e) => (127, Vec::new(), e.to_string()),
    }
}

fn gg_str(common: &Path, args: &[&str]) -> CmdResult {
    let (code, stdout, stderr) = gg_raw(common, args);
    CmdResult {
        code,
        stdout: String::from_utf8_lossy(&stdout)
            .trim_end_matches(['\r', '\n'])
            .to_string(),
        stderr,
    }
}

fn gdiff_raw(common: &Path, work_wt: &Path, args: &[&str]) -> (i32, Vec<u8>, String) {
    let out = isolated_git_cmd()
        .arg(format!("--git-dir={}", common.display()))
        .arg(format!("--work-tree={}", work_wt.display()))
        .args([
            "-c",
            "core.attributesFile=/dev/null",
            "-c",
            "core.quotepath=off",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "-M",
            "-C",
        ])
        .args(args)
        .stdin(Stdio::null())
        .output();
    match out {
        Ok(o) => (
            o.status.code().unwrap_or(1),
            o.stdout,
            String::from_utf8_lossy(&o.stderr)
                .trim_end_matches(['\r', '\n'])
                .to_string(),
        ),
        Err(e) => (127, Vec::new(), e.to_string()),
    }
}

struct RepoCtx {
    repo_top: Option<PathBuf>,
    common: Option<PathBuf>,
    repo_ok: bool,
}

fn init_repo(arg: Option<&str>) -> RepoCtx {
    let target = arg.filter(|s| !s.is_empty()).unwrap_or(".");
    let Ok(d) = fs::canonicalize(target) else {
        return RepoCtx {
            repo_top: None,
            common: None,
            repo_ok: false,
        };
    };
    let common_res = run_git_iso(
        &d,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    );
    if common_res.code != 0 || common_res.stdout.is_empty() {
        return RepoCtx {
            repo_top: None,
            common: None,
            repo_ok: false,
        };
    }
    let Ok(common_phys) = fs::canonicalize(&common_res.stdout) else {
        return RepoCtx {
            repo_top: None,
            common: None,
            repo_ok: false,
        };
    };
    let top_res = run_git_iso(&d, &["rev-parse", "--show-toplevel"]);
    let repo_top = if top_res.code == 0 && !top_res.stdout.is_empty() {
        fs::canonicalize(&top_res.stdout).ok()
    } else {
        None
    };
    RepoCtx {
        repo_top,
        common: Some(common_phys),
        repo_ok: true,
    }
}

fn default_root(common: &Path) -> Result<PathBuf, i32> {
    let base_raw = std::env::var("TMPDIR")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/tmp".to_string());
    let Ok(base) = fs::canonicalize(&base_raw) else {
        eprintln!("loom-eval-workspace: TMPDIR is not a directory: {base_raw}");
        return Err(1);
    };
    let hash = sha256_bytes(common.to_string_lossy().as_bytes());
    Ok(base.join(format!("loom-eval-{}", &hash[..16])))
}

fn resolve_run(arg: &str, repo: &RepoCtx) -> Result<PathBuf, i32> {
    if arg.contains('/') {
        let p = Path::new(arg);
        let Ok(meta) = fs::symlink_metadata(p) else {
            eprintln!("loom-eval-workspace: run directory not found: {arg}");
            return Err(1);
        };
        if meta.file_type().is_symlink() {
            eprintln!("loom-eval-workspace: run directory is a symlink: {arg}");
            return Err(2);
        }
        if !meta.is_dir() {
            eprintln!("loom-eval-workspace: run path is not a directory: {arg}");
            return Err(2);
        }
        fs::canonicalize(p).map_err(|_| {
            eprintln!("loom-eval-workspace: run directory not found: {arg}");
            1
        })
    } else {
        let Some(common) = repo.common.as_ref().filter(|_| repo.repo_ok) else {
            eprintln!("loom-eval-workspace: run id needs a git repository (use --repo)");
            return Err(1);
        };
        let root = default_root(common)?;
        let target = root.join(arg);
        let Ok(meta) = fs::symlink_metadata(&target) else {
            eprintln!("loom-eval-workspace: run not found: {arg}");
            return Err(1);
        };
        if meta.file_type().is_symlink() {
            eprintln!("loom-eval-workspace: run directory is a symlink: {arg}");
            return Err(2);
        }
        if !meta.is_dir() {
            eprintln!("loom-eval-workspace: run not found: {arg}");
            return Err(1);
        }
        Ok(target)
    }
}

fn exclude_reason(path: &str) -> Option<&'static str> {
    let base = path.rsplit('/').next().unwrap_or(path);
    if base == ".env"
        || base.starts_with(".env.")
        || path.ends_with(".pem")
        || path.contains("id_rsa")
        || path.contains("id_ed25519")
        || base == ".npmrc"
        || base == ".netrc"
        || path.contains("credentials")
    {
        return Some("credentials");
    }
    if path.starts_with(".claude/")
        || path.starts_with(".codex/")
        || path.starts_with(".orca/")
        || path.starts_with(".agents/sessions/")
    {
        return Some("session-store");
    }
    if path.starts_with("transcripts/") || path.contains("/transcripts/") {
        return Some("transcript");
    }
    if path.starts_with(".docs/status/") {
        return Some("status-history");
    }
    if path.starts_with(".docs/evaluations/") {
        return Some("prior-evaluation");
    }
    None
}

fn diff_excluded(
    common: &Path,
    work_wt: &Path,
    from: &str,
    to: &str,
    allowed: &HashSet<String>,
) -> Option<String> {
    let (code, bytes, _) = gdiff_raw(
        common,
        work_wt,
        &["--no-renames", "--name-only", "-z", from, to],
    );
    if code != 0 {
        return None;
    }
    for rec in bytes.split(|b| *b == 0) {
        if rec.is_empty() {
            continue;
        }
        let p = String::from_utf8_lossy(rec).to_string();
        if exclude_reason(&p).is_some() && !allowed.contains(&p) {
            return Some(p);
        }
    }
    None
}

#[derive(Clone)]
struct TreeEntry {
    path: String,
    mode: String,
    oid: String,
}

type TreeListingResult = (Vec<TreeEntry>, Vec<(String, String)>);

fn tree_listing(common: &Path, tree_ish: &str) -> Result<TreeListingResult, String> {
    let (code, bytes, _) = gg_raw(common, &["ls-tree", "-r", "-z", tree_ish]);
    if code != 0 {
        return Err("ls-tree failed".to_string());
    }
    let mut kept = Vec::new();
    let mut excluded = Vec::new();
    for rec in bytes.split(|b| *b == 0) {
        if rec.is_empty() {
            continue;
        }
        let s = String::from_utf8_lossy(rec);
        let Some((meta, path)) = s.split_once('\t') else {
            continue;
        };
        let mut parts = meta.split_whitespace();
        let mode = parts.next().unwrap_or("");
        let _otype = parts.next().unwrap_or("");
        let oid = parts.next().unwrap_or("");
        if !safe_rel(path) {
            return Err(format!("unsupported path in tree: {path}"));
        }
        match mode {
            "100644" | "100755" => {}
            "160000" => return Err(format!("submodule/gitlink in tree: {path}")),
            "120000" => return Err(format!("symlink in tree: {path}")),
            _ => return Err(format!("unsupported tree entry mode {mode}: {path}")),
        }
        if let Some(reason) = exclude_reason(path) {
            excluded.push((path.to_string(), reason.to_string()));
        } else {
            kept.push(TreeEntry {
                path: path.to_string(),
                mode: mode.to_string(),
                oid: oid.to_string(),
            });
        }
    }
    kept.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
    excluded
        .sort_by(|a, b| (a.0.as_bytes(), a.1.as_bytes()).cmp(&(b.0.as_bytes(), b.1.as_bytes())));
    Ok((kept, excluded))
}

fn hash_paths_batch_git(
    git_dir_or_repo: &Path,
    use_c_flag: bool,
    cwd: &Path,
    rels: &[String],
) -> Result<Vec<String>, String> {
    if rels.is_empty() {
        return Ok(Vec::new());
    }
    let mut input = Vec::new();
    for r in rels {
        input.extend_from_slice(r.as_bytes());
        input.push(b'\n');
    }
    let mut cmd = isolated_git_cmd();
    if use_c_flag {
        cmd.arg("-C").arg(git_dir_or_repo);
    } else {
        cmd.arg(format!("--git-dir={}", git_dir_or_repo.display()));
    }
    let Ok(mut child) = cmd
        .args(["hash-object", "--no-filters", "--stdin-paths"])
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    else {
        return Err("failed to spawn git hash-object".to_string());
    };
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(&input)
            .map_err(|e| format!("hash-object write failed: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("hash-object wait failed: {e}"))?;
    if !out.status.success() {
        return Err("git hash-object failed".to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|s| s.to_string())
        .collect())
}

fn walk_regular_files_exec(
    root: &Path,
    cur: &Path,
    exec_files: &mut Vec<String>,
    norm_files: &mut Vec<String>,
) -> Result<(), String> {
    for ent in fs::read_dir(cur)
        .map_err(|e| format!("readdir failed: {e}"))?
        .flatten()
    {
        let p = ent.path();
        let meta = fs::symlink_metadata(&p).map_err(|e| format!("stat failed: {e}"))?;
        if meta.is_dir() && !meta.file_type().is_symlink() {
            walk_regular_files_exec(root, &p, exec_files, norm_files)?;
        } else if meta.is_file() && !meta.file_type().is_symlink() {
            let rel = p
                .strip_prefix(root)
                .map_err(|e| format!("strip_prefix failed: {e}"))?
                .to_string_lossy()
                .to_string();
            if meta.permissions().mode() & 0o100 != 0 {
                exec_files.push(rel);
            } else {
                norm_files.push(rel);
            }
        }
    }
    Ok(())
}

fn src_listing(common: &Path, dir: &Path) -> Result<Vec<TreeEntry>, String> {
    let mut exec_files = Vec::new();
    let mut norm_files = Vec::new();
    walk_regular_files_exec(dir, dir, &mut exec_files, &mut norm_files)?;
    exec_files.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    norm_files.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));

    let mut rows = Vec::new();
    let xo = hash_paths_batch_git(common, false, dir, &exec_files)?;
    for (p, oid) in exec_files.into_iter().zip(xo) {
        rows.push(TreeEntry {
            path: p,
            mode: "100755".to_string(),
            oid,
        });
    }
    let no = hash_paths_batch_git(common, false, dir, &norm_files)?;
    for (p, oid) in norm_files.into_iter().zip(no) {
        rows.push(TreeEntry {
            path: p,
            mode: "100644".to_string(),
            oid,
        });
    }
    rows.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
    Ok(rows)
}

fn tree_entries_lines(entries: &[TreeEntry]) -> Vec<String> {
    entries
        .iter()
        .map(|e| format!("{}\t{}\t{}", e.path, e.mode, e.oid))
        .collect()
}

fn listing_hash_from_entries(entries: &[TreeEntry]) -> String {
    let mut buf = Vec::new();
    for e in entries {
        buf.extend_from_slice(e.path.as_bytes());
        buf.push(0);
        buf.extend_from_slice(e.mode.as_bytes());
        buf.push(0);
        buf.extend_from_slice(e.oid.as_bytes());
        buf.push(b'\n');
    }
    sha256_bytes(&buf)
}

fn scan_files(run: &Path) -> Result<Vec<(String, String, String)>, String> {
    let mut rows = Vec::new();
    let targets = ["source", "inputs", "diff.patch", "revision.patch"];
    for t in targets {
        let p = run.join(t);
        if fs::symlink_metadata(&p).is_err() {
            continue;
        }
        collect_scan_recursive(run, &p, &mut rows)?;
    }
    rows.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    Ok(rows)
}

fn collect_scan_recursive(
    root: &Path,
    cur: &Path,
    rows: &mut Vec<(String, String, String)>,
) -> Result<(), String> {
    let meta = fs::symlink_metadata(cur).map_err(|e| format!("stat failed: {e}"))?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if meta.is_dir() {
        for ent in fs::read_dir(cur)
            .map_err(|e| format!("readdir failed: {e}"))?
            .flatten()
        {
            collect_scan_recursive(root, &ent.path(), rows)?;
        }
    } else if meta.is_file() {
        let rel = cur
            .strip_prefix(root)
            .map_err(|e| format!("strip_prefix failed: {e}"))?
            .to_string_lossy()
            .to_string();
        let mode = if meta.permissions().mode() & 0o100 != 0 {
            "100755"
        } else {
            "100644"
        };
        let sha = sha256_file(cur)?;
        rows.push((rel, mode.to_string(), sha));
    }
    Ok(())
}

fn is_json_int(v: &Value) -> bool {
    match v {
        Value::Number(n) => {
            n.is_i64() || n.is_u64() || n.as_f64().is_some_and(|f| f.is_finite() && f == f.floor())
        }
        _ => false,
    }
}

fn as_json_i64(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_u64().and_then(|u| i64::try_from(u).ok()))
        .or_else(|| {
            v.as_f64().and_then(|f| {
                if f.is_finite() && f == f.floor() {
                    Some(f as i64)
                } else {
                    None
                }
            })
        })
}

fn check_schema_obj_keys(
    label: &str,
    ptr: &str,
    obj: &Map<String, Value>,
    req: &[&str],
    allowed: &[&str],
    errs: &mut Vec<String>,
) {
    let p_disp = if ptr.is_empty() { "/" } else { ptr };
    for k in obj.keys() {
        if !allowed.contains(&k.as_str()) {
            errs.push(format!(
                "{label}: {p_disp}: must NOT have additional properties ({k})"
            ));
        }
    }
    for r in req {
        if !obj.contains_key(*r) {
            errs.push(format!(
                "{label}: {p_disp}: must have required property '{r}'"
            ));
        }
    }
}

fn check_str_pat(
    label: &str,
    ptr: &str,
    val: Option<&Value>,
    re: &Regex,
    msg: &str,
    errs: &mut Vec<String>,
) {
    if let Some(v) = val {
        match v.as_str() {
            Some(s) if re.is_match(s) => {}
            Some(_) => errs.push(format!("{label}: {ptr}: must match pattern ({msg})")),
            None => errs.push(format!("{label}: {ptr}: must be string")),
        }
    }
}

fn check_non_empty_str(label: &str, ptr: &str, val: Option<&Value>, errs: &mut Vec<String>) {
    if let Some(v) = val {
        match v.as_str() {
            Some(s) if !s.is_empty() => {}
            Some(_) => errs.push(format!(
                "{label}: {ptr}: must NOT have fewer than 1 characters"
            )),
            None => errs.push(format!("{label}: {ptr}: must be string")),
        }
    }
}

fn validate_manifest_schema(val: &Value, errs: &mut Vec<String>) {
    let label = "manifest";
    let Some(obj) = val.as_object() else {
        errs.push(format!("{label}: /: must be object"));
        return;
    };
    let req = [
        "protocol",
        "run_id",
        "evaluation_type",
        "created_at",
        "head_sha",
        "head_tree",
        "files",
        "exclusions",
        "source_export",
        "manifest_sha256",
    ];
    let allowed = [
        "protocol",
        "run_id",
        "evaluation_type",
        "created_at",
        "head_sha",
        "head_tree",
        "base_sha",
        "evidence_sha",
        "evidence_tree",
        "diff_sha256",
        "revision",
        "files",
        "exclusions",
        "source_export",
        "captures",
        "review",
        "gate",
        "manifest_sha256",
    ];
    check_schema_obj_keys(label, "", obj, &req, &allowed, errs);

    if obj.get("protocol").and_then(|v| v.as_str()) != Some("loom-eval-workspace/v1") {
        errs.push(format!(
            "{label}: /protocol: unknown protocol (must be loom-eval-workspace/v1)"
        ));
    }
    check_str_pat(
        label,
        "/run_id",
        obj.get("run_id"),
        run_id_re(),
        "run_id",
        errs,
    );
    let etype = obj
        .get("evaluation_type")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !matches!(etype, "plan" | "research" | "code") {
        errs.push(format!(
            "{label}: /evaluation_type: must be equal to one of the allowed values"
        ));
    }
    check_str_pat(
        label,
        "/created_at",
        obj.get("created_at"),
        utc_re(),
        "utc",
        errs,
    );
    check_str_pat(
        label,
        "/head_sha",
        obj.get("head_sha"),
        sha_re(),
        "sha",
        errs,
    );
    check_str_pat(
        label,
        "/head_tree",
        obj.get("head_tree"),
        sha_re(),
        "sha",
        errs,
    );
    check_str_pat(
        label,
        "/base_sha",
        obj.get("base_sha"),
        sha_re(),
        "sha",
        errs,
    );
    check_str_pat(
        label,
        "/evidence_sha",
        obj.get("evidence_sha"),
        sha_re(),
        "sha",
        errs,
    );
    check_str_pat(
        label,
        "/evidence_tree",
        obj.get("evidence_tree"),
        sha_re(),
        "sha",
        errs,
    );
    check_str_pat(
        label,
        "/diff_sha256",
        obj.get("diff_sha256"),
        sha256_re(),
        "sha256",
        errs,
    );
    check_str_pat(
        label,
        "/manifest_sha256",
        obj.get("manifest_sha256"),
        sha256_re(),
        "sha256",
        errs,
    );

    if obj.contains_key("evidence_sha") != obj.contains_key("evidence_tree") {
        errs.push(format!("{label}: /: evidence_sha/evidence_tree pairing"));
    }

    if let Some(rev) = obj.get("revision") {
        if let Some(ro) = rev.as_object() {
            check_schema_obj_keys(
                label,
                "/revision",
                ro,
                &["prior_sha", "diff_sha256"],
                &["prior_sha", "diff_sha256"],
                errs,
            );
            check_str_pat(
                label,
                "/revision/prior_sha",
                ro.get("prior_sha"),
                sha_re(),
                "sha",
                errs,
            );
            check_str_pat(
                label,
                "/revision/diff_sha256",
                ro.get("diff_sha256"),
                sha256_re(),
                "sha256",
                errs,
            );
        } else {
            errs.push(format!("{label}: /revision: must be object"));
        }
    }

    if let Some(files) = obj.get("files") {
        if let Some(arr) = files.as_array() {
            let mut seen_paths = HashSet::new();
            for (idx, fv) in arr.iter().enumerate() {
                let p = format!("/files/{idx}");
                let Some(fo) = fv.as_object() else {
                    errs.push(format!("{label}: {p}: must be object"));
                    continue;
                };
                check_schema_obj_keys(
                    label,
                    &p,
                    fo,
                    &["path", "origin", "role", "mode", "sha256"],
                    &["path", "origin", "role", "mode", "sha256"],
                    errs,
                );
                if let Some(fp) = fo.get("path").and_then(|v| v.as_str()) {
                    if !safe_rel(fp) {
                        errs.push(format!("{label}: {p}/path: invalid relative path"));
                    }
                    if !seen_paths.insert(fp.to_string()) {
                        errs.push(format!("{label}: duplicate file paths: {fp}"));
                    }
                } else {
                    errs.push(format!("{label}: {p}/path: must be string"));
                }
                if !matches!(
                    fo.get("origin").and_then(|v| v.as_str()),
                    Some("git-object" | "external" | "generated")
                ) {
                    errs.push(format!("{label}: {p}/origin: invalid origin"));
                }
                if !matches!(
                    fo.get("role").and_then(|v| v.as_str()),
                    Some(
                        "source"
                            | "artifact"
                            | "authority"
                            | "rubric"
                            | "gate-evidence"
                            | "review-findings"
                            | "diff"
                            | "revision-diff"
                            | "prior-verdict"
                            | "capture"
                            | "capture-index"
                            | "dependency"
                    )
                ) {
                    errs.push(format!("{label}: {p}/role: invalid role"));
                }
                if !matches!(
                    fo.get("mode").and_then(|v| v.as_str()),
                    Some("100644" | "100755")
                ) {
                    errs.push(format!("{label}: {p}/mode: invalid mode"));
                }
                check_str_pat(
                    label,
                    &format!("{p}/sha256"),
                    fo.get("sha256"),
                    sha256_re(),
                    "sha256",
                    errs,
                );
            }
        } else {
            errs.push(format!("{label}: /files: must be array"));
        }
    }

    if let Some(excl) = obj.get("exclusions") {
        if let Some(arr) = excl.as_array() {
            for (idx, ev) in arr.iter().enumerate() {
                let p = format!("/exclusions/{idx}");
                let Some(eo) = ev.as_object() else {
                    errs.push(format!("{label}: {p}: must be object"));
                    continue;
                };
                check_schema_obj_keys(
                    label,
                    &p,
                    eo,
                    &["path", "reason"],
                    &["path", "reason"],
                    errs,
                );
                if !eo
                    .get("path")
                    .and_then(|v| v.as_str())
                    .is_some_and(safe_rel)
                {
                    errs.push(format!("{label}: {p}/path: invalid relative path"));
                }
                if !matches!(
                    eo.get("reason").and_then(|v| v.as_str()),
                    Some(
                        "credentials"
                            | "session-store"
                            | "status-history"
                            | "prior-evaluation"
                            | "transcript"
                    )
                ) {
                    errs.push(format!("{label}: {p}/reason: invalid reason"));
                }
            }
        } else {
            errs.push(format!("{label}: /exclusions: must be array"));
        }
    }

    if let Some(se) = obj.get("source_export") {
        if let Some(so) = se.as_object() {
            check_schema_obj_keys(
                label,
                "/source_export",
                so,
                &["path", "sha256", "file_count"],
                &["path", "sha256", "file_count"],
                errs,
            );
            if so.get("path").and_then(|v| v.as_str()) != Some("source") {
                errs.push(format!("{label}: /source_export/path: must equal 'source'"));
            }
            check_str_pat(
                label,
                "/source_export/sha256",
                so.get("sha256"),
                sha256_re(),
                "sha256",
                errs,
            );
            if !so
                .get("file_count")
                .and_then(as_json_i64)
                .is_some_and(|n| n >= 0)
            {
                errs.push(format!(
                    "{label}: /source_export/file_count: must be integer >= 0"
                ));
            }
        } else {
            errs.push(format!("{label}: /source_export: must be object"));
        }
    }

    if etype == "code" {
        for r in ["base_sha", "diff_sha256", "review", "gate"] {
            if !obj.contains_key(r) {
                errs.push(format!("{label}: /: code run missing {r}"));
            }
        }
        if let Some(rev) = obj.get("review") {
            if let Some(ro) = rev.as_object() {
                check_schema_obj_keys(
                    label,
                    "/review",
                    ro,
                    &["status"],
                    &["status", "run_id", "findings_sha256"],
                    errs,
                );
                let st = ro.get("status").and_then(|v| v.as_str()).unwrap_or("");
                if !matches!(
                    st,
                    "assembled" | "skipped: docs-only" | "skipped: profile-light"
                ) {
                    errs.push(format!("{label}: /review/status: invalid review status"));
                }
                check_str_pat(
                    label,
                    "/review/run_id",
                    ro.get("run_id"),
                    run_id_re(),
                    "run_id",
                    errs,
                );
                check_str_pat(
                    label,
                    "/review/findings_sha256",
                    ro.get("findings_sha256"),
                    sha256_re(),
                    "sha256",
                    errs,
                );
                if st == "assembled" {
                    if !ro.contains_key("run_id") || !ro.contains_key("findings_sha256") {
                        errs.push(format!(
                            "{label}: /review: assembled review requires run_id and findings_sha256"
                        ));
                    }
                } else if ro.contains_key("run_id") || ro.contains_key("findings_sha256") {
                    errs.push(format!("{label}: /review: non-assembled review must not include run_id or findings_sha256"));
                }
            } else {
                errs.push(format!("{label}: /review: must be object"));
            }
        }
        if let Some(gate) = obj.get("gate") {
            if let Some(go) = gate.as_object() {
                let gfields = ["argv", "env", "command_env_sha256", "tools", "dependencies"];
                check_schema_obj_keys(label, "/gate", go, &gfields, &gfields, errs);
                if let Some(argv) = go.get("argv") {
                    if let Some(arr) = argv.as_array() {
                        if arr.is_empty() {
                            errs.push(format!("{label}: /gate/argv: must not be empty"));
                        }
                        for (idx, a) in arr.iter().enumerate() {
                            check_non_empty_str(label, &format!("/gate/argv/{idx}"), Some(a), errs);
                        }
                    } else {
                        errs.push(format!("{label}: /gate/argv: must be array"));
                    }
                }
                if let Some(env) = go.get("env") {
                    if let Some(eo) = env.as_object() {
                        if !eo
                            .get("PATH")
                            .and_then(|v| v.as_str())
                            .is_some_and(|s| !s.is_empty())
                        {
                            errs.push(format!("{label}: /gate/env/PATH: must be non-empty string"));
                        }
                        for (k, v) in eo {
                            if !env_name_re().is_match(k) {
                                errs.push(format!("{label}: /gate/env/{k}: invalid env name"));
                            }
                            if !v.is_string() {
                                errs.push(format!("{label}: /gate/env/{k}: must be string"));
                            }
                        }
                    } else {
                        errs.push(format!("{label}: /gate/env: must be object"));
                    }
                }
                check_str_pat(
                    label,
                    "/gate/command_env_sha256",
                    go.get("command_env_sha256"),
                    sha256_re(),
                    "sha256",
                    errs,
                );
                if let Some(tools) = go.get("tools") {
                    if let Some(arr) = tools.as_array() {
                        for (idx, tv) in arr.iter().enumerate() {
                            let p = format!("/gate/tools/{idx}");
                            let Some(to) = tv.as_object() else {
                                errs.push(format!("{label}: {p}: must be object"));
                                continue;
                            };
                            check_schema_obj_keys(
                                label,
                                &p,
                                to,
                                &["name", "version"],
                                &["name", "version"],
                                errs,
                            );
                            check_non_empty_str(label, &format!("{p}/name"), to.get("name"), errs);
                            check_non_empty_str(
                                label,
                                &format!("{p}/version"),
                                to.get("version"),
                                errs,
                            );
                        }
                    } else {
                        errs.push(format!("{label}: /gate/tools: must be array"));
                    }
                }
                if let Some(deps) = go.get("dependencies") {
                    if let Some(arr) = deps.as_array() {
                        for (idx, dv) in arr.iter().enumerate() {
                            let p = format!("/gate/dependencies/{idx}");
                            let Some(do_) = dv.as_object() else {
                                errs.push(format!("{label}: {p}: must be object"));
                                continue;
                            };
                            check_schema_obj_keys(
                                label,
                                &p,
                                do_,
                                &["path", "sha256"],
                                &["path", "sha256"],
                                errs,
                            );
                            if !do_
                                .get("path")
                                .and_then(|v| v.as_str())
                                .is_some_and(safe_rel)
                            {
                                errs.push(format!("{label}: {p}/path: invalid relative path"));
                            }
                            check_str_pat(
                                label,
                                &format!("{p}/sha256"),
                                do_.get("sha256"),
                                sha256_re(),
                                "sha256",
                                errs,
                            );
                        }
                    } else {
                        errs.push(format!("{label}: /gate/dependencies: must be array"));
                    }
                }
            } else {
                errs.push(format!("{label}: /gate: must be object"));
            }
        }
    } else {
        for f in ["base_sha", "diff_sha256", "review", "gate"] {
            if obj.contains_key(f) {
                errs.push(format!("{label}: /{f}: code-only field on non-code run"));
            }
        }
    }

    if etype == "research" {
        if let Some(caps) = obj.get("captures") {
            if let Some(arr) = caps.as_array() {
                if arr.is_empty() {
                    errs.push(format!("{label}: /captures: must not be empty"));
                }
                let creq = [
                    "locator",
                    "path",
                    "retrieved_at",
                    "fresh_until",
                    "status",
                    "content_type",
                    "tool",
                    "sha256",
                ];
                for (idx, cv) in arr.iter().enumerate() {
                    let p = format!("/captures/{idx}");
                    let Some(co) = cv.as_object() else {
                        errs.push(format!("{label}: {p}: must be object"));
                        continue;
                    };
                    check_schema_obj_keys(label, &p, co, &creq, &creq, errs);
                    check_non_empty_str(label, &format!("{p}/locator"), co.get("locator"), errs);
                    if !co
                        .get("path")
                        .and_then(|v| v.as_str())
                        .is_some_and(safe_rel)
                    {
                        errs.push(format!("{label}: {p}/path: invalid relative path"));
                    }
                    check_str_pat(
                        label,
                        &format!("{p}/retrieved_at"),
                        co.get("retrieved_at"),
                        utc_re(),
                        "utc",
                        errs,
                    );
                    check_str_pat(
                        label,
                        &format!("{p}/fresh_until"),
                        co.get("fresh_until"),
                        utc_re(),
                        "utc",
                        errs,
                    );
                    if !co
                        .get("status")
                        .and_then(as_json_i64)
                        .is_some_and(|n| (200..=299).contains(&n))
                    {
                        errs.push(format!("{label}: {p}/status: must be integer in 200..299"));
                    }
                    check_non_empty_str(
                        label,
                        &format!("{p}/content_type"),
                        co.get("content_type"),
                        errs,
                    );
                    check_non_empty_str(label, &format!("{p}/tool"), co.get("tool"), errs);
                    check_str_pat(
                        label,
                        &format!("{p}/sha256"),
                        co.get("sha256"),
                        sha256_re(),
                        "sha256",
                        errs,
                    );
                }
            } else {
                errs.push(format!("{label}: /captures: must be array"));
            }
        } else {
            errs.push(format!("{label}: /: research run requires captures"));
        }
    } else if obj.contains_key("captures") {
        errs.push(format!("{label}: /captures: captures on non-research run"));
    }
}

fn validate_gate_rerun_schema(val: &Value, errs: &mut Vec<String>) {
    let label = "gate-rerun";
    let Some(obj) = val.as_object() else {
        errs.push(format!("{label}: /: must be object"));
        return;
    };
    let req = [
        "protocol",
        "run_id",
        "manifest_sha256",
        "seq",
        "command_env_sha256",
        "tool_versions",
        "started_at",
        "ended_at",
        "completion",
        "exit_status",
        "stdout",
        "stderr",
        "start_inventory",
        "end_inventory",
        "changes",
        "source_verification",
        "result",
    ];
    check_schema_obj_keys(label, "", obj, &req, &req, errs);

    if obj.get("protocol").and_then(|v| v.as_str()) != Some("loom-eval-gate-rerun/v1") {
        errs.push(format!("{label}: /protocol: invalid protocol"));
    }
    check_str_pat(
        label,
        "/run_id",
        obj.get("run_id"),
        run_id_re(),
        "run_id",
        errs,
    );
    check_str_pat(
        label,
        "/manifest_sha256",
        obj.get("manifest_sha256"),
        sha256_re(),
        "sha256",
        errs,
    );
    if !obj.get("seq").and_then(as_json_i64).is_some_and(|n| n >= 1) {
        errs.push(format!("{label}: /seq: must be integer >= 1"));
    }
    check_str_pat(
        label,
        "/command_env_sha256",
        obj.get("command_env_sha256"),
        sha256_re(),
        "sha256",
        errs,
    );
    if let Some(tools) = obj.get("tool_versions") {
        if let Some(arr) = tools.as_array() {
            for (idx, tv) in arr.iter().enumerate() {
                let p = format!("/tool_versions/{idx}");
                let Some(to) = tv.as_object() else {
                    errs.push(format!("{label}: {p}: must be object"));
                    continue;
                };
                check_schema_obj_keys(
                    label,
                    &p,
                    to,
                    &["name", "version"],
                    &["name", "version"],
                    errs,
                );
                check_non_empty_str(label, &format!("{p}/name"), to.get("name"), errs);
                check_non_empty_str(label, &format!("{p}/version"), to.get("version"), errs);
            }
        } else {
            errs.push(format!("{label}: /tool_versions: must be array"));
        }
    }
    check_str_pat(
        label,
        "/started_at",
        obj.get("started_at"),
        utc_re(),
        "utc",
        errs,
    );
    check_str_pat(
        label,
        "/ended_at",
        obj.get("ended_at"),
        utc_re(),
        "utc",
        errs,
    );
    let completion = obj.get("completion").and_then(|v| v.as_str()).unwrap_or("");
    if !matches!(
        completion,
        "completed" | "interrupted" | "blocked" | "invalid"
    ) {
        errs.push(format!("{label}: /completion: invalid completion"));
    }
    let exit_status = obj.get("exit_status");
    if completion == "completed" {
        if !exit_status.is_some_and(is_json_int) {
            errs.push(format!(
                "{label}: /exit_status: must be integer when completed"
            ));
        }
    } else if exit_status != Some(&Value::Null) {
        errs.push(format!(
            "{label}: /exit_status: must be null when not completed"
        ));
    }

    for stream_k in ["stdout", "stderr"] {
        let p = format!("/{stream_k}");
        if let Some(sv) = obj.get(stream_k) {
            if let Some(so) = sv.as_object() {
                check_schema_obj_keys(
                    label,
                    &p,
                    so,
                    &["sha256", "bytes"],
                    &["sha256", "bytes"],
                    errs,
                );
                check_str_pat(
                    label,
                    &format!("{p}/sha256"),
                    so.get("sha256"),
                    sha256_re(),
                    "sha256",
                    errs,
                );
                if !so
                    .get("bytes")
                    .and_then(as_json_i64)
                    .is_some_and(|n| n >= 0)
                {
                    errs.push(format!("{label}: {p}/bytes: must be integer >= 0"));
                }
            } else {
                errs.push(format!("{label}: {p}: must be object"));
            }
        }
    }

    for inv_k in ["start_inventory", "end_inventory"] {
        let p = format!("/{inv_k}");
        if let Some(iv) = obj.get(inv_k) {
            if let Some(io) = iv.as_object() {
                check_schema_obj_keys(
                    label,
                    &p,
                    io,
                    &["file_count", "sha256"],
                    &["file_count", "sha256"],
                    errs,
                );
                if !io
                    .get("file_count")
                    .and_then(as_json_i64)
                    .is_some_and(|n| n >= 0)
                {
                    errs.push(format!("{label}: {p}/file_count: must be integer >= 0"));
                }
                check_str_pat(
                    label,
                    &format!("{p}/sha256"),
                    io.get("sha256"),
                    sha256_re(),
                    "sha256",
                    errs,
                );
            } else {
                errs.push(format!("{label}: {p}: must be object"));
            }
        }
    }

    if let Some(ch) = obj.get("changes") {
        if let Some(arr) = ch.as_array() {
            for (idx, cv) in arr.iter().enumerate() {
                let p = format!("/changes/{idx}");
                let Some(co) = cv.as_object() else {
                    errs.push(format!("{label}: {p}: must be object"));
                    continue;
                };
                check_schema_obj_keys(label, &p, co, &["path", "kind"], &["path", "kind"], errs);
                check_non_empty_str(label, &format!("{p}/path"), co.get("path"), errs);
                if !matches!(
                    co.get("kind").and_then(|v| v.as_str()),
                    Some("added" | "modified" | "deleted")
                ) {
                    errs.push(format!("{label}: {p}/kind: invalid change kind"));
                }
            }
        } else {
            errs.push(format!("{label}: /changes: must be array"));
        }
    }

    let mut src_state = "";
    let mut chk_state = "";
    if let Some(sv) = obj.get("source_verification") {
        if let Some(so) = sv.as_object() {
            check_schema_obj_keys(
                label,
                "/source_verification",
                so,
                &["source", "checkout"],
                &["source", "checkout"],
                errs,
            );
            src_state = so.get("source").and_then(|v| v.as_str()).unwrap_or("");
            chk_state = so.get("checkout").and_then(|v| v.as_str()).unwrap_or("");
            if !matches!(src_state, "unchanged" | "changed") {
                errs.push(format!(
                    "{label}: /source_verification/source: invalid value"
                ));
            }
            if !matches!(chk_state, "unchanged" | "changed") {
                errs.push(format!(
                    "{label}: /source_verification/checkout: invalid value"
                ));
            }
        } else {
            errs.push(format!("{label}: /source_verification: must be object"));
        }
    }

    let result = obj.get("result").and_then(|v| v.as_str()).unwrap_or("");
    match result {
        "rerun-passed" => {
            if completion != "completed"
                || exit_status.and_then(as_json_i64) != Some(0)
                || src_state != "unchanged"
                || chk_state != "unchanged"
            {
                errs.push(format!(
                    "{label}: /result: rerun-passed violates invariants"
                ));
            }
        }
        "rerun-failed" => {
            if completion != "completed"
                || exit_status.and_then(as_json_i64) == Some(0)
                || !exit_status.is_some_and(is_json_int)
                || src_state != "unchanged"
                || chk_state != "unchanged"
            {
                errs.push(format!(
                    "{label}: /result: rerun-failed violates invariants"
                ));
            }
        }
        "infrastructure-blocked" => {
            if !matches!(completion, "interrupted" | "blocked") {
                errs.push(format!("{label}: /result: infrastructure-blocked requires interrupted or blocked completion"));
            }
        }
        "invalid" => {
            if !matches!(completion, "completed" | "invalid") {
                errs.push(format!(
                    "{label}: /result: invalid requires completed or invalid completion"
                ));
            }
        }
        _ => errs.push(format!("{label}: /result: invalid result")),
    }
}

fn validate_verdict_schema(val: &Value, errs: &mut Vec<String>) {
    let label = "verdict";
    let Some(obj) = val.as_object() else {
        errs.push(format!("{label}: /: must be object"));
        return;
    };
    let req = [
        "protocol",
        "run_id",
        "manifest_sha256",
        "evaluation_type",
        "artifact",
        "head_sha",
        "verdict",
        "round",
        "title",
        "authority",
        "findings",
        "required_changes",
        "notes",
    ];
    let allowed = [
        "protocol",
        "run_id",
        "manifest_sha256",
        "evaluation_type",
        "artifact",
        "head_sha",
        "base_sha",
        "verdict",
        "round",
        "title",
        "authority",
        "findings",
        "required_changes",
        "notes",
        "rerun_attempt",
        "local_review",
    ];
    check_schema_obj_keys(label, "", obj, &req, &allowed, errs);

    if obj.get("protocol").and_then(|v| v.as_str()) != Some("loom-eval-verdict/v1") {
        errs.push(format!("{label}: /protocol: invalid protocol"));
    }
    check_str_pat(
        label,
        "/run_id",
        obj.get("run_id"),
        run_id_re(),
        "run_id",
        errs,
    );
    check_str_pat(
        label,
        "/manifest_sha256",
        obj.get("manifest_sha256"),
        sha256_re(),
        "sha256",
        errs,
    );
    let etype = obj
        .get("evaluation_type")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !matches!(etype, "plan" | "research" | "code") {
        errs.push(format!("{label}: /evaluation_type: invalid type"));
    }
    if !obj
        .get("artifact")
        .and_then(|v| v.as_str())
        .is_some_and(safe_rel)
    {
        errs.push(format!("{label}: /artifact: invalid relative path"));
    }
    check_str_pat(
        label,
        "/head_sha",
        obj.get("head_sha"),
        sha_re(),
        "sha",
        errs,
    );
    check_str_pat(
        label,
        "/base_sha",
        obj.get("base_sha"),
        sha_re(),
        "sha",
        errs,
    );
    let verdict = obj.get("verdict").and_then(|v| v.as_str()).unwrap_or("");
    if !matches!(verdict, "PASS" | "FAIL") {
        errs.push(format!("{label}: /verdict: must be PASS or FAIL"));
    }
    if !obj
        .get("round")
        .and_then(as_json_i64)
        .is_some_and(|n| n >= 0)
    {
        errs.push(format!("{label}: /round: must be integer >= 0"));
    }
    match obj.get("title").and_then(|v| v.as_str()) {
        Some(t) if !t.is_empty() && !t.bytes().any(|b| b < 0x20 || b == 0x7f) => {}
        _ => errs.push(format!("{label}: /title: invalid title")),
    }
    if let Some(auth) = obj.get("authority") {
        if let Some(arr) = auth.as_array() {
            let mut seen = HashSet::new();
            for (idx, av) in arr.iter().enumerate() {
                if let Some(s) = av.as_str() {
                    if !safe_rel(s) {
                        errs.push(format!("{label}: /authority/{idx}: invalid relative path"));
                    }
                    if !seen.insert(s.to_string()) {
                        errs.push(format!(
                            "{label}: /authority/{idx}: duplicate authority item"
                        ));
                    }
                } else {
                    errs.push(format!("{label}: /authority/{idx}: must be string"));
                }
            }
        } else {
            errs.push(format!("{label}: /authority: must be array"));
        }
    }

    if let Some(findings) = obj.get("findings") {
        if let Some(arr) = findings.as_array() {
            for (idx, fv) in arr.iter().enumerate() {
                let p = format!("/findings/{idx}");
                let Some(fo) = fv.as_object() else {
                    errs.push(format!("{label}: {p}: must be object"));
                    continue;
                };
                check_schema_obj_keys(
                    label,
                    &p,
                    fo,
                    &["severity", "title", "detail"],
                    &["severity", "title", "detail", "location"],
                    errs,
                );
                let sev = fo.get("severity").and_then(|v| v.as_str()).unwrap_or("");
                if !matches!(sev, "BLOCKER" | "MAJOR" | "MINOR" | "NIT") {
                    errs.push(format!("{label}: {p}/severity: invalid severity"));
                } else if verdict == "PASS" && !matches!(sev, "MINOR" | "NIT") {
                    errs.push(format!(
                        "{label}: {p}/severity: PASS verdict only allows MINOR or NIT"
                    ));
                }
                check_non_empty_str(label, &format!("{p}/title"), fo.get("title"), errs);
                check_non_empty_str(label, &format!("{p}/detail"), fo.get("detail"), errs);
                check_non_empty_str(label, &format!("{p}/location"), fo.get("location"), errs);
            }
        } else {
            errs.push(format!("{label}: /findings: must be array"));
        }
    }

    if let Some(rc) = obj.get("required_changes") {
        if let Some(arr) = rc.as_array() {
            if verdict == "FAIL" && arr.is_empty() {
                errs.push(format!(
                    "{label}: /required_changes: FAIL verdict requires >= 1 item"
                ));
            } else if verdict == "PASS" && !arr.is_empty() {
                errs.push(format!(
                    "{label}: /required_changes: PASS verdict requires empty array"
                ));
            }
            for (idx, rv) in arr.iter().enumerate() {
                check_non_empty_str(label, &format!("/required_changes/{idx}"), Some(rv), errs);
            }
        } else {
            errs.push(format!("{label}: /required_changes: must be array"));
        }
    }

    if let Some(notes) = obj.get("notes") {
        if let Some(arr) = notes.as_array() {
            for (idx, nv) in arr.iter().enumerate() {
                check_non_empty_str(label, &format!("/notes/{idx}"), Some(nv), errs);
            }
        } else {
            errs.push(format!("{label}: /notes: must be array"));
        }
    }

    if let Some(ra) = obj.get("rerun_attempt") {
        if let Some(ro) = ra.as_object() {
            check_schema_obj_keys(
                label,
                "/rerun_attempt",
                ro,
                &["seq", "result", "evidence_sha256"],
                &["seq", "result", "evidence_sha256"],
                errs,
            );
            if !ro.get("seq").and_then(as_json_i64).is_some_and(|n| n >= 1) {
                errs.push(format!("{label}: /rerun_attempt/seq: must be integer >= 1"));
            }
            if !matches!(
                ro.get("result").and_then(|v| v.as_str()),
                Some("rerun-passed" | "rerun-failed")
            ) {
                errs.push(format!("{label}: /rerun_attempt/result: invalid result"));
            }
            check_str_pat(
                label,
                "/rerun_attempt/evidence_sha256",
                ro.get("evidence_sha256"),
                sha256_re(),
                "sha256",
                errs,
            );
        } else {
            errs.push(format!("{label}: /rerun_attempt: must be object"));
        }
    }

    if let Some(lr) = obj.get("local_review") {
        if let Some(arr) = lr.as_array() {
            for (idx, lv) in arr.iter().enumerate() {
                let p = format!("/local_review/{idx}");
                let Some(lo) = lv.as_object() else {
                    errs.push(format!("{label}: {p}: must be object"));
                    continue;
                };
                check_schema_obj_keys(
                    label,
                    &p,
                    lo,
                    &["finding_id", "disposition", "rationale"],
                    &["finding_id", "disposition", "rationale"],
                    errs,
                );
                check_str_pat(
                    label,
                    &format!("{p}/finding_id"),
                    lo.get("finding_id"),
                    finding_id_re(),
                    "finding_id",
                    errs,
                );
                if !matches!(
                    lo.get("disposition").and_then(|v| v.as_str()),
                    Some("confirmed" | "rejected" | "resolved" | "deferred")
                ) {
                    errs.push(format!("{label}: {p}/disposition: invalid disposition"));
                }
                check_non_empty_str(label, &format!("{p}/rationale"), lo.get("rationale"), errs);
            }
        } else {
            errs.push(format!("{label}: /local_review: must be array"));
        }
    }

    if etype == "code" {
        for r in ["base_sha", "rerun_attempt", "local_review"] {
            if !obj.contains_key(r) {
                errs.push(format!("{label}: /: code verdict missing {r}"));
            }
        }
    } else {
        for f in ["base_sha", "rerun_attempt", "local_review"] {
            if obj.contains_key(f) {
                errs.push(format!(
                    "{label}: /{f}: code-only field on non-code verdict"
                ));
            }
        }
    }
}

fn check_layout_safety(
    run: &Path,
    prune_output_scratch: bool,
    links_special: &mut Vec<String>,
    hardlinks: &mut Vec<String>,
    bad_names: &mut bool,
    writable_immutable: &mut Vec<String>,
) {
    fn walk_all(
        cur: &Path,
        run: &Path,
        prune_os: bool,
        links_special: &mut Vec<String>,
        hardlinks: &mut Vec<String>,
    ) {
        let Ok(meta) = fs::symlink_metadata(cur) else {
            return;
        };
        if prune_os && (cur == run.join("output") || cur == run.join("scratch")) {
            return;
        }
        if meta.file_type().is_symlink() || (!meta.is_file() && !meta.is_dir()) {
            if links_special.len() < 3 {
                links_special.push(cur.to_string_lossy().to_string());
            }
            return;
        }
        if meta.is_file() {
            if meta.nlink() > 1 && hardlinks.len() < 3 {
                hardlinks.push(cur.to_string_lossy().to_string());
            }
            return;
        }
        if let Ok(entries) = fs::read_dir(cur) {
            for ent in entries.flatten() {
                walk_all(&ent.path(), run, prune_os, links_special, hardlinks);
            }
        }
    }

    fn walk_names_and_ro(cur: &Path, bad_names: &mut bool, writable_immutable: &mut Vec<String>) {
        let Ok(meta) = fs::symlink_metadata(cur) else {
            return;
        };
        if cur.to_string_lossy().contains('\n') {
            *bad_names = true;
        }
        if !meta.file_type().is_symlink()
            && meta.permissions().mode() & 0o222 != 0
            && writable_immutable.len() < 3
        {
            writable_immutable.push(cur.to_string_lossy().to_string());
        }
        if !meta.file_type().is_symlink()
            && meta.is_dir()
            && let Ok(entries) = fs::read_dir(cur)
        {
            for ent in entries.flatten() {
                walk_names_and_ro(&ent.path(), bad_names, writable_immutable);
            }
        }
    }

    if let Ok(entries) = fs::read_dir(run) {
        for ent in entries.flatten() {
            walk_all(
                &ent.path(),
                run,
                prune_output_scratch,
                links_special,
                hardlinks,
            );
        }
    }
    for p in ["source", "inputs", "diff.patch", "revision.patch"] {
        let target = run.join(p);
        if fs::symlink_metadata(&target).is_ok() {
            walk_names_and_ro(&target, bad_names, writable_immutable);
        }
    }
}

fn code_paths_docs_only(common: &Path, work_wt: &Path, base: &str, head: &str) -> bool {
    let (code, bytes, _) = gdiff_raw(
        common,
        work_wt,
        &["--no-renames", "--name-only", "-z", base, head],
    );
    if code != 0 {
        return false;
    }
    for rec in bytes.split(|b| *b == 0) {
        if rec.is_empty() {
            continue;
        }
        let p = String::from_utf8_lossy(rec);
        if !(p.starts_with(".docs/") || p.ends_with(".md")) {
            return false;
        }
    }
    true
}

fn code_paths_allow_profile_light(common: &Path, work_wt: &Path, base: &str, head: &str) -> bool {
    let (code, bytes, _) = gdiff_raw(
        common,
        work_wt,
        &["--no-renames", "--name-only", "-z", base, head],
    );
    if code != 0 {
        return false;
    }
    for rec in bytes.split(|b| *b == 0) {
        if rec.is_empty() {
            continue;
        }
        let p = String::from_utf8_lossy(rec);
        if p.starts_with(".docs/spec/")
            || p.starts_with(".docs/ADR/")
            || p.starts_with(".docs/adr/")
        {
            return false;
        }
    }
    true
}

struct VerifyOutcome {
    errs: Vec<String>,
    infra: bool,
}

fn do_verify(
    run: &Path,
    repo: &RepoCtx,
    require_repo: bool,
    staging: bool,
    guard: &EvalGuard,
) -> VerifyOutcome {
    let mut errs = Vec::new();
    let mut infra = false;
    let mpath = run.join("manifest.json");

    let Ok(m_meta) = fs::symlink_metadata(&mpath) else {
        errs.push("manifest.json missing".to_string());
        return VerifyOutcome { errs, infra };
    };
    if m_meta.file_type().is_symlink() || !m_meta.is_file() {
        errs.push("manifest.json missing".to_string());
        return VerifyOutcome { errs, infra };
    }
    let Ok(m_raw) = fs::read_to_string(&mpath) else {
        errs.push("manifest.json is not valid JSON".to_string());
        return VerifyOutcome { errs, infra };
    };
    let Ok(mval) = serde_json::from_str::<Value>(&m_raw) else {
        errs.push("manifest.json is not valid JSON".to_string());
        return VerifyOutcome { errs, infra };
    };
    let canon_m = canonical_json_compact(&mval).unwrap_or_default();
    if m_raw.strip_suffix('\n').unwrap_or(&m_raw) != canon_m {
        errs.push("manifest.json is not canonical JSON".to_string());
    }
    validate_manifest_schema(&mval, &mut errs);
    if !errs.is_empty() {
        return VerifyOutcome { errs, infra };
    }

    let mut stripped = mval.clone();
    if let Some(o) = stripped.as_object_mut() {
        o.remove("manifest_sha256");
    }
    if canonical_json_sha256(&stripped).ok().as_deref() != mval["manifest_sha256"].as_str() {
        errs.push("manifest_sha256 does not match".to_string());
    }

    let rtype = mval["evaluation_type"].as_str().unwrap_or("");
    let head = mval["head_sha"].as_str().unwrap_or("");
    let run_id = mval["run_id"].as_str().unwrap_or("");

    if !staging && run.file_name().and_then(|s| s.to_str()) != Some(run_id) {
        errs.push("run directory name does not match run_id".to_string());
    }
    if mode_bits(run) != Some(0o700) {
        errs.push("run root is not mode 0700".to_string());
    }
    for sub in ["output", "scratch"] {
        let p = run.join(sub);
        let ok = fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink());
        if !ok {
            errs.push(format!("{sub}/ missing"));
        }
        if mode_bits(&p) != Some(0o700) {
            errs.push(format!("{sub}/ is not mode 0700"));
        }
    }
    for sub in ["source", "inputs"] {
        let p = run.join(sub);
        let ok = fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink());
        if !ok {
            errs.push(format!("{sub}/ missing"));
        }
    }
    if let Ok(entries) = fs::read_dir(run) {
        for ent in entries.flatten() {
            if let Some(name) = ent.file_name().to_str()
                && !matches!(
                    name,
                    "manifest.json"
                        | "source"
                        | "inputs"
                        | "output"
                        | "scratch"
                        | "reruns"
                        | "diff.patch"
                        | "revision.patch"
                )
            {
                errs.push(format!("unexpected top-level entry: {name}"));
            }
        }
    }
    let dp = run.join("diff.patch");
    if rtype == "code" {
        if !dp.is_file() {
            errs.push("diff.patch missing".to_string());
        }
    } else if fs::symlink_metadata(&dp).is_ok() {
        errs.push("unexpected diff.patch".to_string());
    }
    let rp = run.join("revision.patch");
    if mval.as_object().is_some_and(|o| o.contains_key("revision")) {
        if !rp.is_file() {
            errs.push("revision.patch missing".to_string());
        }
    } else if fs::symlink_metadata(&rp).is_ok() {
        errs.push("unexpected revision.patch".to_string());
    }

    let mut links_special = Vec::new();
    let mut hardlinks = Vec::new();
    let mut bad_names = false;
    let mut writable_immutable = Vec::new();
    check_layout_safety(
        run,
        true,
        &mut links_special,
        &mut hardlinks,
        &mut bad_names,
        &mut writable_immutable,
    );
    if !links_special.is_empty() {
        errs.push(format!(
            "links or special files present: {}",
            links_special.join(" ")
        ));
    }
    if !hardlinks.is_empty() {
        errs.push(format!("hardlinked files present: {}", hardlinks.join(" ")));
    }
    if bad_names {
        errs.push("unsafe path characters present".to_string());
    }
    if !writable_immutable.is_empty() {
        errs.push(format!(
            "writable immutable paths: {}",
            writable_immutable.join(" ")
        ));
    }

    match scan_files(run) {
        Ok(now_rows) => {
            let mut man_rows: Vec<(String, String, String)> = mval["files"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|f| {
                            (
                                f["path"].as_str().unwrap_or("").to_string(),
                                f["mode"].as_str().unwrap_or("").to_string(),
                                f["sha256"].as_str().unwrap_or("").to_string(),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            man_rows.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
            if now_rows != man_rows {
                errs.push("file inventory, modes or hashes differ from manifest".to_string());
            }
        }
        Err(_) => errs.push("file inventory, modes or hashes differ from manifest".to_string()),
    }

    let mut allowed_git_inputs = HashSet::new();
    if let Some(files) = mval["files"].as_array() {
        for f in files {
            if f["origin"].as_str() == Some("git-object")
                && f["role"].as_str() != Some("source")
                && let Some(p) = f["path"].as_str()
                && let Some(after_inputs) = p.strip_prefix("inputs/")
                && let Some((_, rel)) = after_inputs.split_once('/')
            {
                allowed_git_inputs.insert(rel.to_string());
            }
        }
    }

    if !repo.repo_ok || repo.common.is_none() {
        if require_repo {
            infra = true;
            errs.push("git repository unavailable for object binding".to_string());
        }
        return VerifyOutcome { errs, infra };
    }
    if !errs.is_empty() {
        return VerifyOutcome { errs, infra };
    }
    let common = repo.common.as_deref().expect("checked repo common");

    for maybe_sha in [
        mval["head_sha"].as_str(),
        mval["base_sha"].as_str(),
        mval["evidence_sha"].as_str(),
        mval["revision"]["prior_sha"].as_str(),
    ]
    .into_iter()
    .flatten()
    {
        let r = gg_str(
            common,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{maybe_sha}^{{commit}}"),
            ],
        );
        if r.code != 0 || r.stdout != maybe_sha {
            infra = true;
            errs.push(format!("commit object unavailable: {maybe_sha}"));
        }
    }
    if infra {
        return VerifyOutcome { errs, infra };
    }

    if gg_str(common, &["rev-parse", &format!("{head}^{{tree}}")]).stdout
        != mval["head_tree"].as_str().unwrap_or("")
    {
        errs.push("head_tree does not match head_sha".to_string());
    }
    let ev = mval["evidence_sha"].as_str().unwrap_or("");
    let top = if !ev.is_empty() {
        if gg_str(common, &["rev-parse", &format!("{ev}^{{tree}}")]).stdout
            != mval["evidence_tree"].as_str().unwrap_or("")
        {
            errs.push("evidence_tree does not match evidence_sha".to_string());
        }
        ev
    } else if rtype == "code" {
        head
    } else {
        ""
    };

    if !top.is_empty() {
        match tree_listing(common, top) {
            Ok((tree_exp, mut excl_exp)) => {
                match src_listing(common, &run.join("source")) {
                    Ok(src_now) => {
                        if tree_entries_lines(&tree_exp) != tree_entries_lines(&src_now) {
                            errs.push("source export does not match Git tree".to_string());
                        }
                        if listing_hash_from_entries(&src_now)
                            != mval["source_export"]["sha256"].as_str().unwrap_or("")
                        {
                            errs.push("source_export hash mismatch".to_string());
                        }
                    }
                    Err(_) => errs.push("source export does not match Git tree".to_string()),
                }
                let mut excl_man: Vec<(String, String)> = mval["exclusions"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .map(|e| {
                                (
                                    e["path"].as_str().unwrap_or("").to_string(),
                                    e["reason"].as_str().unwrap_or("").to_string(),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                excl_exp.sort_by(|a, b| {
                    (a.0.as_bytes(), a.1.as_bytes()).cmp(&(b.0.as_bytes(), b.1.as_bytes()))
                });
                excl_man.sort_by(|a, b| {
                    (a.0.as_bytes(), a.1.as_bytes()).cmp(&(b.0.as_bytes(), b.1.as_bytes()))
                });
                if excl_exp != excl_man {
                    errs.push("recorded exclusions differ from policy".to_string());
                }
            }
            Err(e) => errs.push(e),
        }
    } else {
        let excl_empty = mval["exclusions"].as_array().is_some_and(|a| a.is_empty());
        let fc_zero = mval["source_export"]["file_count"].as_i64() == Some(0);
        let src_empty = fs::read_dir(run.join("source"))
            .map(|mut it| it.next().is_none())
            .unwrap_or(false);
        if !(excl_empty && fc_zero && src_empty) {
            errs.push("source/ must be empty without an evidence snapshot".to_string());
        }
    }

    let mut actual_source_files = Vec::new();
    let mut dummy = Vec::new();
    let _ = walk_regular_files_exec(
        &run.join("source"),
        &run.join("source"),
        &mut dummy,
        &mut actual_source_files,
    );
    let actual_fc = (actual_source_files.len() + dummy.len()) as i64;
    if actual_fc != mval["source_export"]["file_count"].as_i64().unwrap_or(-1) {
        errs.push("source file_count mismatch".to_string());
    }

    if let Some(files) = mval["files"].as_array() {
        for f in files {
            if f["origin"].as_str() == Some("git-object")
                && f["role"].as_str() != Some("source")
                && let Some(path) = f["path"].as_str()
                && let Some(after_inputs) = path.strip_prefix("inputs/")
                && let Some((_, rel)) = after_inputs.split_once('/')
            {
                if gg_str(common, &["cat-file", "-e", &format!("{head}:{rel}")]).code != 0 {
                    errs.push(format!("tracked input not at head: {rel}"));
                    continue;
                }
                let (_, blob, _) = gg_raw(common, &["cat-file", "blob", &format!("{head}:{rel}")]);
                if sha256_bytes(&blob) != sha256_file(&run.join(path)).unwrap_or_default() {
                    errs.push(format!("input differs from Git object: {rel}"));
                }
            }
        }
    }

    let work_wt = guard.work.join("wt");
    if rtype == "code" {
        let base = mval["base_sha"].as_str().unwrap_or("");
        if gg_str(common, &["merge-base", "--is-ancestor", base, head]).code != 0 {
            errs.push("base is not an ancestor of head".to_string());
        }
        if let Some(x) = diff_excluded(common, &work_wt, base, head, &allowed_git_inputs) {
            errs.push(format!("diff touches excluded content: {x}"));
        }
        let (_, dnow, _) = gdiff_raw(common, &work_wt, &["--binary", "--full-index", base, head]);
        if sha256_bytes(&dnow) != mval["diff_sha256"].as_str().unwrap_or("") {
            errs.push("diff_sha256 does not match base..head".to_string());
        }
        if fs::read(run.join("diff.patch")).ok().as_deref() != Some(dnow.as_slice()) {
            errs.push("diff.patch does not match base..head".to_string());
        }
        let cmd_obj = json!({"argv": mval["gate"]["argv"], "env": mval["gate"]["env"]});
        if canonical_json_sha256(&cmd_obj).ok().as_deref()
            != mval["gate"]["command_env_sha256"].as_str()
        {
            errs.push("command/environment digest mismatch".to_string());
        }
        let mut dep_man: Vec<(String, String)> = mval["gate"]["dependencies"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|d| {
                        (
                            d["path"].as_str().unwrap_or("").to_string(),
                            d["sha256"].as_str().unwrap_or("").to_string(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut dep_files: Vec<(String, String)> = mval["files"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|f| f["role"].as_str() == Some("dependency"))
                    .map(|f| {
                        (
                            f["path"].as_str().unwrap_or("").to_string(),
                            f["sha256"].as_str().unwrap_or("").to_string(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        dep_man.sort();
        dep_files.sort();
        if dep_man != dep_files {
            errs.push("dependency inventory mismatch".to_string());
        }
        match mval["review"]["status"].as_str().unwrap_or("") {
            "assembled" => {
                let rf_sha = mval["files"]
                    .as_array()
                    .and_then(|a| {
                        a.iter()
                            .find(|f| f["role"].as_str() == Some("review-findings"))
                            .and_then(|f| f["sha256"].as_str())
                    })
                    .unwrap_or("");
                if rf_sha != mval["review"]["findings_sha256"].as_str().unwrap_or("") {
                    errs.push("review findings hash mismatch".to_string());
                }
            }
            "skipped: docs-only" => {
                if !code_paths_docs_only(common, &work_wt, base, head) {
                    errs.push(
                        "docs-only review skip but the diff touches non-doc paths".to_string(),
                    );
                }
            }
            "skipped: profile-light" => {
                if !code_paths_allow_profile_light(common, &work_wt, base, head) {
                    errs.push(
                        "profile-light review skip but the diff touches spec or ADR paths"
                            .to_string(),
                    );
                }
            }
            _ => errs.push("unknown review status".to_string()),
        }
    }

    if let Some(p) = mval["revision"]["prior_sha"].as_str() {
        if gg_str(common, &["merge-base", "--is-ancestor", p, head]).code != 0 {
            errs.push("prior_sha is not an ancestor of head".to_string());
        }
        if let Some(x) = diff_excluded(common, &work_wt, p, head, &allowed_git_inputs) {
            errs.push(format!("revision diff touches excluded content: {x}"));
        }
        let (_, rnow, _) = gdiff_raw(common, &work_wt, &["--binary", "--full-index", p, head]);
        if sha256_bytes(&rnow) != mval["revision"]["diff_sha256"].as_str().unwrap_or("") {
            errs.push("revision diff hash mismatch".to_string());
        }
        if fs::read(run.join("revision.patch")).ok().as_deref() != Some(rnow.as_slice()) {
            errs.push("revision.patch does not match prior..head".to_string());
        }
    }

    if rtype == "research" {
        let mut cap_man: Vec<(String, String)> = mval["captures"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|c| {
                        (
                            c["path"].as_str().unwrap_or("").to_string(),
                            c["sha256"].as_str().unwrap_or("").to_string(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut cap_files: Vec<(String, String)> = mval["files"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|f| f["role"].as_str() == Some("capture"))
                    .map(|f| {
                        (
                            f["path"].as_str().unwrap_or("").to_string(),
                            f["sha256"].as_str().unwrap_or("").to_string(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        cap_man.sort();
        cap_files.sort();
        if cap_man != cap_files {
            errs.push("capture inventory mismatch".to_string());
        }
        let now = utc_now();
        if let Some(exp) = mval["captures"].as_array().and_then(|a| {
            a.iter()
                .find(|c| c["fresh_until"].as_str().unwrap_or("") < now.as_str())
                .and_then(|c| c["locator"].as_str())
        }) {
            if errs.is_empty() {
                infra = true;
            }
            errs.push(format!("required fresh evidence expired: {exp}"));
        }
    }

    VerifyOutcome { errs, infra }
}

fn verify_rc(out: &VerifyOutcome, print: bool) -> i32 {
    let rc = if out.infra {
        4
    } else if !out.errs.is_empty() {
        2
    } else {
        0
    };
    if rc != 0 && print {
        for e in &out.errs {
            eprintln!("loom-eval-workspace: verify: {e}");
        }
    }
    rc
}

fn parse_run_args(args: &[String], allow_json: bool) -> Result<(String, String, bool), i32> {
    let mut run_arg = String::new();
    let mut repo_arg = String::new();
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--repo" => {
                if i + 1 >= args.len() {
                    eprintln!("loom-eval-workspace: --repo requires a value");
                    return Err(1);
                }
                repo_arg = args[i + 1].clone();
                i += 2;
            }
            "--json" => {
                if !allow_json {
                    eprintln!("loom-eval-workspace: unknown option: --json");
                    return Err(1);
                }
                json_mode = true;
                i += 1;
            }
            s if s.starts_with('-') => {
                eprintln!("loom-eval-workspace: unknown option: {s}");
                return Err(1);
            }
            other => {
                if !run_arg.is_empty() {
                    eprintln!("loom-eval-workspace: unexpected argument: {other}");
                    return Err(1);
                }
                run_arg = other.to_string();
                i += 1;
            }
        }
    }
    if run_arg.is_empty() {
        eprintln!("loom-eval-workspace: missing <run-dir|run-id>");
        return Err(1);
    }
    Ok((run_arg, repo_arg, json_mode))
}

fn cmd_verify(args: &[String]) -> i32 {
    let Ok((run_arg, repo_arg, _)) = parse_run_args(args, false) else {
        return 1;
    };
    let repo = init_repo(Some(&repo_arg));
    let run = match resolve_run(&run_arg, &repo) {
        Ok(r) => r,
        Err(c) => return c,
    };
    let guard = match EvalGuard::new() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("loom-eval-workspace: {e}");
            return 1;
        }
    };
    let outcome = do_verify(&run, &repo, true, false, &guard);
    let rc = verify_rc(&outcome, true);
    if rc != 0 {
        return rc;
    }
    println!("valid");
    0
}

fn emit_status(run: &Path, json_mode: bool, status: &str, code: i32, detail: &str) -> i32 {
    let run_id = run.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if json_mode {
        let mut obj = Map::new();
        obj.insert("status".to_string(), json!(status));
        obj.insert("run_id".to_string(), json!(run_id));
        if !detail.is_empty() {
            obj.insert("detail".to_string(), json!(detail));
        }
        println!(
            "{}",
            canonical_json_compact(&Value::Object(obj)).unwrap_or_default()
        );
    } else {
        println!("status: {status}");
        if !detail.is_empty() {
            println!("{detail}");
        }
    }
    code
}

struct RerunJudge {
    status: String,
    rc: i32,
    detail: String,
    at: Option<PathBuf>,
    seq: i64,
}

fn rerun_judge(run: &Path, manifest: &Value) -> RerunJudge {
    let rdir = run.join("reruns");
    if !fs::symlink_metadata(&rdir).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink()) {
        return RerunJudge {
            status: "invalid".to_string(),
            rc: 2,
            detail: "reruns is not a directory".to_string(),
            at: None,
            seq: 0,
        };
    }
    let mut n: i64 = 0;
    let mut mx: i64 = 0;
    if let Ok(entries) = fs::read_dir(&rdir) {
        for ent in entries.flatten() {
            let name = ent.file_name().to_string_lossy().to_string();
            let ok = attempt_name_re().is_match(&name)
                && fs::symlink_metadata(ent.path())
                    .is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink());
            if !ok {
                return RerunJudge {
                    status: "invalid".to_string(),
                    rc: 2,
                    detail: format!("unexpected reruns entry: {name}"),
                    at: None,
                    seq: 0,
                };
            }
            n += 1;
            let num: i64 = name
                .strip_prefix("attempt-")
                .unwrap_or("0")
                .parse()
                .unwrap_or(0);
            if num > mx {
                mx = num;
            }
        }
    }
    if n == 0 {
        return RerunJudge {
            status: "incomplete".to_string(),
            rc: 3,
            detail: "no rerun attempt record".to_string(),
            at: None,
            seq: 0,
        };
    }
    if n != mx {
        return RerunJudge {
            status: "invalid".to_string(),
            rc: 2,
            detail: "rerun attempt sequence is not contiguous".to_string(),
            at: None,
            seq: 0,
        };
    }

    let at = rdir.join(format!("attempt-{mx}"));
    let ev = at.join("gate-rerun.json");
    let Ok(ev_meta) = fs::symlink_metadata(&ev) else {
        return RerunJudge {
            status: "incomplete".to_string(),
            rc: 3,
            detail: format!("attempt {mx} has no completed record"),
            at: Some(at),
            seq: mx,
        };
    };
    if ev_meta.file_type().is_symlink() || !ev_meta.is_file() {
        return RerunJudge {
            status: "invalid".to_string(),
            rc: 2,
            detail: format!("attempt {mx} evidence is corrupt"),
            at: Some(at),
            seq: mx,
        };
    }
    let Some(ev_val) = fs::read_to_string(&ev)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
    else {
        return RerunJudge {
            status: "invalid".to_string(),
            rc: 2,
            detail: format!("attempt {mx} evidence is corrupt"),
            at: Some(at),
            seq: mx,
        };
    };
    for log_name in ["stdout.log", "stderr.log"] {
        let lp = at.join(log_name);
        if !fs::symlink_metadata(&lp).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink()) {
            return RerunJudge {
                status: "invalid".to_string(),
                rc: 2,
                detail: format!("attempt {mx} {log_name} is missing"),
                at: Some(at),
                seq: mx,
            };
        }
    }
    let mut serrs = Vec::new();
    validate_gate_rerun_schema(&ev_val, &mut serrs);
    if !serrs.is_empty() {
        let preview = serrs.into_iter().take(2).collect::<Vec<_>>().join(" ");
        return RerunJudge {
            status: "invalid".to_string(),
            rc: 2,
            detail: format!("attempt {mx} evidence: {preview}"),
            at: Some(at),
            seq: mx,
        };
    }

    let mut ev_tools: Vec<&str> = ev_val["tool_versions"]
        .as_array()
        .map(|a| a.iter().filter_map(|t| t["name"].as_str()).collect())
        .unwrap_or_default();
    let mut man_tools: Vec<&str> = manifest["gate"]["tools"]
        .as_array()
        .map(|a| a.iter().filter_map(|t| t["name"].as_str()).collect())
        .unwrap_or_default();
    ev_tools.sort();
    man_tools.sort();

    let bound_ok = ev_val["run_id"] == manifest["run_id"]
        && ev_val["manifest_sha256"] == manifest["manifest_sha256"]
        && ev_val["seq"].as_i64() == Some(mx)
        && ev_val["command_env_sha256"] == manifest["gate"]["command_env_sha256"]
        && (ev_val["completion"].as_str() != Some("completed") || ev_tools == man_tools);
    if !bound_ok {
        return RerunJudge {
            status: "invalid".to_string(),
            rc: 2,
            detail: format!(
                "attempt {mx} evidence is stale or bound to a different run, manifest or command"
            ),
            at: Some(at),
            seq: mx,
        };
    }

    for stream in ["stdout", "stderr"] {
        let lp = at.join(format!("{stream}.log"));
        let actual_bytes = fs::metadata(&lp).map(|m| m.len() as i64).unwrap_or(-1);
        let actual_sha = sha256_file(&lp).unwrap_or_default();
        if ev_val[stream]["bytes"].as_i64() != Some(actual_bytes)
            || ev_val[stream]["sha256"].as_str() != Some(actual_sha.as_str())
        {
            return RerunJudge {
                status: "invalid".to_string(),
                rc: 2,
                detail: format!(
                    "attempt {mx} {stream}.log does not match its recorded bytes or SHA-256"
                ),
                at: Some(at),
                seq: mx,
            };
        }
    }

    let detail = format!("attempt: {}", at.display());
    match ev_val["result"].as_str().unwrap_or("") {
        "rerun-passed" => RerunJudge {
            status: "rerun-passed".to_string(),
            rc: 0,
            detail,
            at: Some(at),
            seq: mx,
        },
        "rerun-failed" => RerunJudge {
            status: "rerun-failed".to_string(),
            rc: 2,
            detail,
            at: Some(at),
            seq: mx,
        },
        "infrastructure-blocked" => RerunJudge {
            status: "infrastructure-blocked".to_string(),
            rc: 4,
            detail,
            at: Some(at),
            seq: mx,
        },
        _ => RerunJudge {
            status: "invalid".to_string(),
            rc: 2,
            detail: format!("attempt {mx} recorded an invalid result"),
            at: Some(at),
            seq: mx,
        },
    }
}

fn cmd_status(args: &[String]) -> i32 {
    let Ok((run_arg, repo_arg, json_mode)) = parse_run_args(args, true) else {
        return 1;
    };
    let repo = init_repo(Some(&repo_arg));
    let run = match resolve_run(&run_arg, &repo) {
        Ok(r) => r,
        Err(c) => return c,
    };
    let id = run.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let parent = run.parent().unwrap_or_else(|| Path::new("/"));
    let prefix = format!(".tmp-{id}.");
    let has_tmp = fs::read_dir(parent)
        .map(|it| {
            it.flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        })
        .unwrap_or(false);
    if has_tmp {
        return emit_status(&run, json_mode, "incomplete", 3, "prepare in flight");
    }
    if !run.join("manifest.json").is_file() {
        return emit_status(
            &run,
            json_mode,
            "incomplete",
            3,
            "manifest.json missing (partial run)",
        );
    }
    let guard = match EvalGuard::new() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("loom-eval-workspace: {e}");
            return 1;
        }
    };
    let outcome = do_verify(&run, &repo, true, false, &guard);
    let rc = verify_rc(&outcome, false);
    let detail_head: String = outcome
        .errs
        .iter()
        .take(3)
        .map(|e| format!("loom-eval-workspace: verify: {e}"))
        .collect::<Vec<_>>()
        .join("\n");
    if rc == 4 {
        return emit_status(&run, json_mode, "infrastructure-blocked", 4, &detail_head);
    }
    if rc != 0 {
        return emit_status(&run, json_mode, "invalid", 2, &detail_head);
    }
    let reruns = run.join("reruns");
    if fs::symlink_metadata(&reruns).is_ok() {
        let mval: Value = fs::read_to_string(run.join("manifest.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null);
        let rj = rerun_judge(&run, &mval);
        return emit_status(&run, json_mode, &rj.status, rj.rc, &rj.detail);
    }
    emit_status(&run, json_mode, "prepared", 0, "")
}

fn check_review_run(
    rr_str: &str,
    repo_top: &Path,
    base: &str,
    head: &str,
) -> Result<(String, PathBuf), i32> {
    let rr_raw = Path::new(rr_str);
    let ok = fs::symlink_metadata(rr_raw).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink());
    if !ok {
        eprintln!("loom-eval-workspace: review run must be an existing non-symlink directory");
        return Err(2);
    }
    let Ok(rr) = fs::canonicalize(rr_raw) else {
        eprintln!("loom-eval-workspace: review run must be an existing non-symlink directory");
        return Err(2);
    };
    if !crate::review::validate_run_quiet(&rr, repo_top) {
        eprintln!("loom-eval-workspace: loom-review validate rejected the review run");
        return Err(2);
    }
    let st: Value = fs::read_to_string(rr.join("state.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);
    let out_s = st["assembled"]["out"].as_str().unwrap_or("");
    let osha = st["assembled"]["output_sha256"].as_str().unwrap_or("");
    if out_s.is_empty() || osha.is_empty() {
        eprintln!("loom-eval-workspace: review run is unassembled (no assembled findings)");
        return Err(2);
    }
    let out_path = PathBuf::from(out_s);
    if !regular_external(&out_path) {
        eprintln!("loom-eval-workspace: assembled findings file missing or not regular: {out_s}");
        return Err(2);
    }
    if sha256_file(&out_path).ok().as_deref() != Some(osha) {
        eprintln!("loom-eval-workspace: assembled findings changed since assembly");
        return Err(2);
    }
    let man: Value = fs::read_to_string(rr.join("manifest.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null);
    let rid = man["run_id"].as_str().unwrap_or("").to_string();
    if man["protocol"].as_str() != Some("loom-local-review/v1")
        || man["base_sha"].as_str() != Some(base)
        || man["head_sha"].as_str() != Some(head)
    {
        eprintln!("loom-eval-workspace: review run is bound to a different protocol, base or head");
        return Err(2);
    }
    let findings_text = fs::read_to_string(&out_path).unwrap_or_default();
    let has_proto = findings_text
        .lines()
        .any(|l| l == "- Protocol: loom-local-review/v1");
    let run_line = format!("- Run: {rid}");
    let has_run = findings_text.lines().any(|l| l == run_line);
    let has_agg = findings_text
        .lines()
        .any(|l| l == "- Aggregate: ran-clean" || l == "- Aggregate: ran-with-findings");
    if !(has_proto && has_run && has_agg) {
        eprintln!(
            "loom-eval-workspace: findings are not assembled loom-local-review/v1 output (bootstrap or unassembled findings rejected)"
        );
        return Err(2);
    }
    Ok((rid, out_path))
}

fn copy_external_file(
    src: &Path,
    dest_rel: &str,
    role: &str,
    build: &Path,
    meta_rows: &mut Vec<(String, &'static str, String)>,
) -> Result<(), i32> {
    nocntrl(&format!("{role} path"), &src.to_string_lossy())?;
    if !regular_external(src) {
        eprintln!(
            "loom-eval-workspace: {role} must be an existing regular, non-symlink, single-link file: {}",
            src.display()
        );
        return Err(2);
    }
    if !safe_rel(dest_rel) {
        eprintln!("loom-eval-workspace: unsafe destination for {role}: {dest_rel}");
        return Err(2);
    }
    let dest = build.join(dest_rel);
    if fs::symlink_metadata(&dest).is_ok() {
        eprintln!("loom-eval-workspace: duplicate input path: {dest_rel}");
        return Err(2);
    }
    if let Some(parent) = dest.parent()
        && fs::create_dir_all(parent).is_err()
    {
        return Err(1);
    }
    if fs::copy(src, &dest).is_err()
        || fs::set_permissions(&dest, fs::Permissions::from_mode(0o644)).is_err()
    {
        return Err(1);
    }
    meta_rows.push((dest_rel.to_string(), "external", role.to_string()));
    Ok(())
}

fn validate_captures(
    idx_str: &str,
    build: &Path,
    meta_rows: &mut Vec<(String, &'static str, String)>,
) -> Result<Value, i32> {
    let idx_path = Path::new(idx_str);
    if !regular_external(idx_path) {
        eprintln!(
            "loom-eval-workspace: captures index must be an existing regular, non-symlink file"
        );
        return Err(2);
    }
    let parent = match idx_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let Ok(dir) = fs::canonicalize(parent) else {
        eprintln!("loom-eval-workspace: cannot resolve captures dir");
        return Err(2);
    };
    let now = utc_now();
    let Some(idx_val) = fs::read_to_string(idx_path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
    else {
        eprintln!(
            "loom-eval-workspace: captures index is malformed, incomplete or has duplicate files"
        );
        return Err(2);
    };
    let Some(arr) = idx_val.as_array() else {
        eprintln!(
            "loom-eval-workspace: captures index is malformed, incomplete or has duplicate files"
        );
        return Err(2);
    };
    if arr.is_empty() {
        eprintln!(
            "loom-eval-workspace: captures index is malformed, incomplete or has duplicate files"
        );
        return Err(2);
    }
    let req_keys: BTreeSet<&str> = [
        "content_type",
        "file",
        "fresh_until",
        "locator",
        "retrieved_at",
        "sha256",
        "status",
        "tool",
    ]
    .into_iter()
    .collect();
    let mut seen_files = HashSet::new();
    let mut stale = false;
    for item in arr {
        let Some(o) = item.as_object() else {
            eprintln!(
                "loom-eval-workspace: captures index is malformed, incomplete or has duplicate files"
            );
            return Err(2);
        };
        let keys: BTreeSet<&str> = o.keys().map(|s| s.as_str()).collect();
        let file = o.get("file").and_then(|v| v.as_str()).unwrap_or("");
        let loc = o.get("locator").and_then(|v| v.as_str()).unwrap_or("");
        let ret = o.get("retrieved_at").and_then(|v| v.as_str()).unwrap_or("");
        let fu = o.get("fresh_until").and_then(|v| v.as_str()).unwrap_or("");
        let st = o.get("status").and_then(as_json_i64);
        let ct = o.get("content_type").and_then(|v| v.as_str()).unwrap_or("");
        let tool = o.get("tool").and_then(|v| v.as_str()).unwrap_or("");
        let sha = o.get("sha256").and_then(|v| v.as_str()).unwrap_or("");
        let valid_item = keys == req_keys
            && !loc.is_empty()
            && !file.is_empty()
            && utc_re().is_match(ret)
            && utc_re().is_match(fu)
            && st.is_some_and(|s| (200..=299).contains(&s))
            && !ct.is_empty()
            && !tool.is_empty()
            && sha256_re().is_match(sha)
            && seen_files.insert(file.to_string());
        if !valid_item {
            eprintln!(
                "loom-eval-workspace: captures index is malformed, incomplete or has duplicate files"
            );
            return Err(2);
        }
        if !(ret <= now.as_str() && fu > now.as_str() && ret < fu) {
            stale = true;
        }
    }
    if stale {
        eprintln!("loom-eval-workspace: captures are stale or not yet retrieved");
        return Err(2);
    }

    let mut captures_out = Vec::with_capacity(arr.len());
    for item in arr {
        let f = item["file"].as_str().unwrap_or("");
        if !safe_rel(f) {
            eprintln!("loom-eval-workspace: unsafe capture file: {f}");
            return Err(2);
        }
        let fp = dir.join(f);
        if !regular_external(&fp) {
            eprintln!("loom-eval-workspace: capture file missing or not a regular file: {f}");
            return Err(2);
        }
        if sha256_file(&fp).ok().as_deref() != item["sha256"].as_str() {
            eprintln!("loom-eval-workspace: capture hash mismatch: {f}");
            return Err(2);
        }
        let dest_rel = format!("inputs/captures/files/{f}");
        copy_external_file(&fp, &dest_rel, "capture", build, meta_rows)?;
        captures_out.push(json!({
            "locator": item["locator"],
            "path": dest_rel,
            "retrieved_at": item["retrieved_at"],
            "fresh_until": item["fresh_until"],
            "status": item["status"],
            "content_type": item["content_type"],
            "tool": item["tool"],
            "sha256": item["sha256"],
        }));
    }
    copy_external_file(
        idx_path,
        "inputs/captures/index.json",
        "capture-index",
        build,
        meta_rows,
    )?;
    Ok(Value::Array(captures_out))
}

fn add_dependency(
    src_str: &str,
    build: &Path,
    meta_rows: &mut Vec<(String, &'static str, String)>,
) -> Result<(), i32> {
    nocntrl("dependency path", src_str)?;
    let src = Path::new(src_str);
    let Ok(meta) = fs::symlink_metadata(src) else {
        eprintln!("loom-eval-workspace: dependency not found or a symlink: {src_str}");
        return Err(2);
    };
    if meta.file_type().is_symlink() {
        eprintln!("loom-eval-workspace: dependency not found or a symlink: {src_str}");
        return Err(2);
    }
    let Some(base) = src.file_name().and_then(|s| s.to_str()) else {
        eprintln!("loom-eval-workspace: unsafe dependency name: {src_str}");
        return Err(2);
    };
    if !safe_rel(base) {
        eprintln!("loom-eval-workspace: unsafe dependency name: {base}");
        return Err(2);
    }
    if meta.is_file() {
        return copy_external_file(
            src,
            &format!("inputs/deps/{base}"),
            "dependency",
            build,
            meta_rows,
        );
    }
    if !meta.is_dir() {
        eprintln!("loom-eval-workspace: dependency is not a regular file or directory: {src_str}");
        return Err(2);
    }
    let Ok(src_phys) = fs::canonicalize(src) else {
        return Err(2);
    };
    let mut files = Vec::new();
    let mut stack = vec![src_phys.clone()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            return Err(2);
        };
        for ent in entries.flatten() {
            let p = ent.path();
            let Ok(m) = fs::symlink_metadata(&p) else {
                return Err(2);
            };
            if m.file_type().is_symlink() || (!m.is_file() && !m.is_dir()) {
                eprintln!(
                    "loom-eval-workspace: dependency tree contains links or special files: {src_str}"
                );
                return Err(2);
            }
            if m.is_file() {
                if m.nlink() > 1 {
                    eprintln!("loom-eval-workspace: dependency tree contains hardlinks: {src_str}");
                    return Err(2);
                }
                files.push(p);
            } else {
                stack.push(p);
            }
        }
    }
    files.sort_by(|a, b| a.as_os_str().as_bytes().cmp(b.as_os_str().as_bytes()));
    for f in files {
        let Ok(rel_p) = f.strip_prefix(&src_phys) else {
            return Err(2);
        };
        let rel = rel_p.to_string_lossy();
        if !safe_rel(&rel) {
            eprintln!("loom-eval-workspace: unsafe dependency path: {rel}");
            return Err(2);
        }
        copy_external_file(
            &f,
            &format!("inputs/deps/{base}/{rel}"),
            "dependency",
            build,
            meta_rows,
        )?;
    }
    Ok(())
}

fn touch_2000_tree(path: &Path) {
    let Ok(m) = fs::symlink_metadata(path) else {
        return;
    };
    let mut targets = Vec::new();
    fn collect(cur: &Path, targets: &mut Vec<PathBuf>) {
        if let Ok(m) = fs::symlink_metadata(cur)
            && !m.file_type().is_symlink()
        {
            targets.push(cur.to_path_buf());
            if m.is_dir()
                && let Ok(entries) = fs::read_dir(cur)
            {
                for ent in entries.flatten() {
                    collect(&ent.path(), targets);
                }
            }
        }
    }
    if !m.file_type().is_symlink() {
        collect(path, &mut targets);
    }
    for chunk in targets.chunks(256) {
        let _ = Command::new("touch")
            .arg("-t")
            .arg("200001010000")
            .args(chunk)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn cmd_prepare(args: &[String]) -> i32 {
    let mut rtype: Option<String> = None;
    let mut head: Option<String> = None;
    let mut base: Option<String> = None;
    let mut evidence: Option<String> = None;
    let mut prior_verdict: Option<String> = None;
    let mut prior_sha: Option<String> = None;
    let mut captures: Option<String> = None;
    let mut gate_ev: Option<String> = None;
    let mut review_run: Option<String> = None;
    let mut docs_only = false;
    let mut profile_light = false;
    let mut run_id: Option<String> = None;
    let mut out: Option<String> = None;
    let mut repo_arg: Option<String> = None;
    let mut artifacts: Vec<String> = Vec::new();
    let mut authorities: Vec<String> = Vec::new();
    let mut rubrics: Vec<String> = Vec::new();
    let mut gargs: Vec<String> = Vec::new();
    let mut genv: Vec<String> = Vec::new();
    let mut tools: Vec<String> = Vec::new();
    let mut deps: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--docs-only" {
            if docs_only {
                eprintln!("loom-eval-workspace: prepare: duplicate --docs-only");
                return 1;
            }
            docs_only = true;
            i += 1;
            continue;
        }
        if a == "--profile-light" {
            if profile_light {
                eprintln!("loom-eval-workspace: prepare: duplicate --profile-light");
                return 1;
            }
            profile_light = true;
            i += 1;
            continue;
        }
        match a {
            "--type" | "--head" | "--base" | "--artifact" | "--authority" | "--rubric"
            | "--evidence-sha" | "--prior-verdict" | "--prior-sha" | "--captures"
            | "--gate-evidence" | "--review-run" | "--gate-arg" | "--gate-env"
            | "--tool-version" | "--dependency" | "--run-id" | "--out" | "--repo" => {}
            other => {
                eprintln!("loom-eval-workspace: unknown argument: {other}");
                return 1;
            }
        }
        if i + 1 >= args.len() {
            eprintln!("loom-eval-workspace: {a} requires a value");
            return 1;
        }
        let val = args[i + 1].clone();
        if let Err(c) = nocntrl(a, &val) {
            return c;
        }
        match a {
            "--type" => {
                if rtype.is_some() {
                    eprintln!("loom-eval-workspace: prepare: duplicate --type");
                    return 1;
                }
                rtype = Some(val);
            }
            "--head" => {
                if head.is_some() {
                    eprintln!("loom-eval-workspace: prepare: duplicate --head");
                    return 1;
                }
                head = Some(val);
            }
            "--base" => {
                if base.is_some() {
                    eprintln!("loom-eval-workspace: prepare: duplicate --base");
                    return 1;
                }
                base = Some(val);
            }
            "--evidence-sha" => {
                if evidence.is_some() {
                    eprintln!("loom-eval-workspace: prepare: duplicate --evidence-sha");
                    return 1;
                }
                evidence = Some(val);
            }
            "--prior-verdict" => {
                if prior_verdict.is_some() {
                    eprintln!("loom-eval-workspace: prepare: duplicate --prior-verdict");
                    return 1;
                }
                prior_verdict = Some(val);
            }
            "--prior-sha" => {
                if prior_sha.is_some() {
                    eprintln!("loom-eval-workspace: prepare: duplicate --prior-sha");
                    return 1;
                }
                prior_sha = Some(val);
            }
            "--captures" => {
                if captures.is_some() {
                    eprintln!("loom-eval-workspace: prepare: duplicate --captures");
                    return 1;
                }
                captures = Some(val);
            }
            "--gate-evidence" => {
                if gate_ev.is_some() {
                    eprintln!("loom-eval-workspace: prepare: duplicate --gate-evidence");
                    return 1;
                }
                gate_ev = Some(val);
            }
            "--review-run" => {
                if review_run.is_some() {
                    eprintln!("loom-eval-workspace: prepare: duplicate --review-run");
                    return 1;
                }
                review_run = Some(val);
            }
            "--run-id" => {
                if run_id.is_some() {
                    eprintln!("loom-eval-workspace: prepare: duplicate --run-id");
                    return 1;
                }
                run_id = Some(val);
            }
            "--out" => {
                if out.is_some() {
                    eprintln!("loom-eval-workspace: prepare: duplicate --out");
                    return 1;
                }
                out = Some(val);
            }
            "--repo" => {
                if repo_arg.is_some() {
                    eprintln!("loom-eval-workspace: prepare: duplicate --repo");
                    return 1;
                }
                repo_arg = Some(val);
            }
            "--artifact" => artifacts.push(val),
            "--authority" => authorities.push(val),
            "--rubric" => rubrics.push(val),
            "--gate-arg" => {
                if val.is_empty() {
                    eprintln!("loom-eval-workspace: empty --gate-arg");
                    return 2;
                }
                gargs.push(val);
            }
            "--gate-env" => genv.push(val),
            "--tool-version" => tools.push(val),
            "--dependency" => deps.push(val),
            _ => {}
        }
        i += 2;
    }

    let rtype = rtype.unwrap_or_default();
    if !matches!(rtype.as_str(), "plan" | "research" | "code") {
        eprintln!("loom-eval-workspace: --type must be plan, research or code");
        return 1;
    }
    let head = head.unwrap_or_default();
    if head.is_empty() || artifacts.is_empty() {
        eprintln!(
            "loom-eval-workspace: prepare requires --type --head and at least one --artifact"
        );
        return 1;
    }
    if rtype == "code" {
        if base.is_none() || gate_ev.is_none() || gargs.is_empty() {
            eprintln!(
                "loom-eval-workspace: code runs require --base --gate-evidence and --gate-arg"
            );
            return 1;
        }
        let rev_modes =
            usize::from(review_run.is_some()) + usize::from(docs_only) + usize::from(profile_light);
        if rev_modes != 1 {
            eprintln!(
                "loom-eval-workspace: code runs require exactly one of --review-run, --docs-only, or --profile-light"
            );
            return 1;
        }
        if evidence.is_some() {
            eprintln!("loom-eval-workspace: --evidence-sha is not valid for code runs");
            return 1;
        }
        if captures.is_some() {
            eprintln!("loom-eval-workspace: --captures is only valid for research runs");
            return 1;
        }
    } else {
        if base.is_some()
            || gate_ev.is_some()
            || review_run.is_some()
            || !gargs.is_empty()
            || !genv.is_empty()
            || !tools.is_empty()
            || !deps.is_empty()
            || docs_only
            || profile_light
        {
            eprintln!("loom-eval-workspace: code-only options on a {rtype} run");
            return 1;
        }
        if rtype == "research" {
            if captures.is_none() {
                eprintln!(
                    "loom-eval-workspace: research runs require --captures (complete, fresh captured citations)"
                );
                return 2;
            }
        } else if captures.is_some() {
            eprintln!("loom-eval-workspace: --captures is only valid for research runs");
            return 1;
        }
    }
    if prior_verdict.is_some() != prior_sha.is_some() {
        eprintln!("loom-eval-workspace: --prior-verdict and --prior-sha must be given together");
        return 1;
    }

    let repo = init_repo(repo_arg.as_deref());
    if !repo.repo_ok {
        eprintln!(
            "loom-eval-workspace: not a git repository: {}",
            repo_arg.as_deref().unwrap_or(".")
        );
        return 2;
    }
    let common = repo.common.as_deref().expect("repo common");
    let repo_top = repo.repo_top.as_deref().unwrap_or(common);

    for s in [
        Some(head.as_str()),
        base.as_deref(),
        evidence.as_deref(),
        prior_sha.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if !sha_re().is_match(s) {
            eprintln!("loom-eval-workspace: not a full lowercase commit id: {s}");
            return 2;
        }
        let r = gg_str(
            common,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{s}^{{commit}}"),
            ],
        );
        if r.code != 0 || r.stdout != s {
            eprintln!("loom-eval-workspace: commit object not found locally: {s}");
            return 4;
        }
    }
    if let Some(ref b) = base {
        if b == &head {
            eprintln!("loom-eval-workspace: base equals head");
            return 2;
        }
        if gg_str(common, &["merge-base", "--is-ancestor", b, &head]).code != 0 {
            eprintln!("loom-eval-workspace: base is not an ancestor of head");
            return 2;
        }
    }
    if let Some(ref p) = prior_sha {
        if p == &head {
            eprintln!("loom-eval-workspace: prior_sha equals head");
            return 2;
        }
        if gg_str(common, &["merge-base", "--is-ancestor", p, &head]).code != 0 {
            eprintln!("loom-eval-workspace: prior_sha is not an ancestor of head");
            return 2;
        }
    }
    if let Some(ref rid) = run_id
        && !run_id_re().is_match(rid)
    {
        eprintln!("loom-eval-workspace: invalid run id: {rid}");
        return 2;
    }

    let mut guard = match EvalGuard::new() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("loom-eval-workspace: {e}");
            return 1;
        }
    };

    let (root, final_dir, final_run_id) = if let Some(ref out_s) = out {
        if !out_s.starts_with('/') {
            eprintln!("loom-eval-workspace: --out must be an absolute directory");
            return 1;
        }
        if out_s.ends_with('/')
            || out_s.contains("/./")
            || out_s.contains("/../")
            || out_s.ends_with("/.")
            || out_s.ends_with("/..")
            || out_s.contains("//")
        {
            eprintln!("loom-eval-workspace: unsafe --out path");
            return 2;
        }
        if fs::symlink_metadata(out_s).is_ok() {
            eprintln!("loom-eval-workspace: destination already exists: {out_s}");
            return 2;
        }
        let out_p = Path::new(out_s);
        let Some(parent_raw) = out_p.parent() else {
            eprintln!("loom-eval-workspace: --out parent does not exist");
            return 1;
        };
        let Ok(root) = fs::canonicalize(parent_raw) else {
            eprintln!("loom-eval-workspace: --out parent does not exist");
            return 1;
        };
        let base_name = out_p.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let final_dir = root.join(base_name);
        let rid = run_id.unwrap_or_else(|| base_name.to_string());
        if rid != base_name {
            eprintln!("loom-eval-workspace: --run-id must equal the --out directory name");
            return 2;
        }
        if !run_id_re().is_match(&rid) {
            eprintln!("loom-eval-workspace: invalid run id: {rid}");
            return 2;
        }
        (root, final_dir, rid)
    } else {
        let rid = run_id.unwrap_or_else(|| {
            format!(
                "{rtype}-{}-{}-{}",
                &head[..12],
                now_epoch(),
                std::process::id()
            )
        });
        let Ok(root) = default_root(common) else {
            return 1;
        };
        let final_dir = root.join(&rid);
        (root, final_dir, rid)
    };

    if overlaps(&root, repo_top)
        || overlaps(&root, common)
        || overlaps(&final_dir, repo_top)
        || overlaps(&final_dir, common)
    {
        eprintln!(
            "loom-eval-workspace: run location overlaps the managed repository, worktree or git directory"
        );
        return 2;
    }

    if out.is_none() {
        if let Some(tmpbase) = root.parent()
            && !tmpbase.is_dir()
        {
            eprintln!(
                "loom-eval-workspace: temp directory missing: {}",
                tmpbase.display()
            );
            return 1;
        }
        match fs::symlink_metadata(&root) {
            Ok(m) if m.file_type().is_symlink() => {
                eprintln!(
                    "loom-eval-workspace: default run root is a symlink: {}",
                    root.display()
                );
                return 2;
            }
            Ok(m) if !m.is_dir() => {
                eprintln!(
                    "loom-eval-workspace: default run root is not a directory: {}",
                    root.display()
                );
                return 2;
            }
            Ok(_) => {}
            Err(_) => {
                if fs::create_dir(&root).is_err() {
                    eprintln!("loom-eval-workspace: cannot create default run root");
                    return 1;
                }
                let _ = fs::set_permissions(&root, fs::Permissions::from_mode(0o700));
                guard.root_created = Some(root.clone());
            }
        }
        if mode_bits(&root) != Some(0o700) {
            eprintln!(
                "loom-eval-workspace: default run root is not private (0700): {}",
                root.display()
            );
            return 2;
        }
    }

    if fs::symlink_metadata(&final_dir).is_ok() {
        eprintln!(
            "loom-eval-workspace: run already exists: {}",
            final_dir.display()
        );
        return 2;
    }

    let build = root.join(format!(".tmp-{final_run_id}.{}", std::process::id()));
    if fs::create_dir(&build).is_err() {
        eprintln!("loom-eval-workspace: cannot create staging build dir");
        return 1;
    }
    let _ = fs::set_permissions(&build, fs::Permissions::from_mode(0o700));
    guard.build = Some(build.clone());
    if fs::create_dir(build.join("source")).is_err()
        || fs::create_dir(build.join("inputs")).is_err()
    {
        return 1;
    }

    let head_tree = gg_str(
        common,
        &["rev-parse", "--verify", &format!("{head}^{{tree}}")],
    )
    .stdout;
    let mut evidence_tree = String::new();
    let srcsha = if let Some(ref ev) = evidence {
        evidence_tree = gg_str(
            common,
            &["rev-parse", "--verify", &format!("{ev}^{{tree}}")],
        )
        .stdout;
        Some(ev.as_str())
    } else if rtype == "code" {
        Some(head.as_str())
    } else {
        None
    };

    let mut excl_rows: Vec<(String, String)> = Vec::new();
    let mut nfiles: usize = 0;
    let mut export_sha = sha256_bytes(b"");

    if let Some(src_commit) = srcsha {
        let (kept, excluded) = match tree_listing(common, src_commit) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("loom-eval-workspace: {e}");
                return 2;
            }
        };
        excl_rows = excluded;
        for entry in &kept {
            let dest = build.join("source").join(&entry.path);
            if let Some(parent) = dest.parent()
                && fs::create_dir_all(parent).is_err()
            {
                return 1;
            }
            let (bc, blob, _) = gg_raw(common, &["cat-file", "blob", &entry.oid]);
            if bc != 0 || fs::write(&dest, &blob).is_err() {
                return 1;
            }
            let perm = if entry.mode == "100755" { 0o755 } else { 0o644 };
            let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(perm));
        }
        let Ok(src_now) = src_listing(common, &build.join("source")) else {
            eprintln!("loom-eval-workspace: source export does not match the Git tree");
            return 2;
        };
        if tree_entries_lines(&kept) != tree_entries_lines(&src_now) {
            eprintln!("loom-eval-workspace: source export does not match the Git tree");
            return 2;
        }
        nfiles = src_now.len();
        export_sha = listing_hash_from_entries(&src_now);
    }

    let mut seen_inputs = HashSet::new();
    let mut meta_rows: Vec<(String, &'static str, String)> = Vec::new();
    for (role, paths) in [
        ("artifact", &artifacts),
        ("authority", &authorities),
        ("rubric", &rubrics),
    ] {
        for arg in paths {
            if let Err(c) = nocntrl(&format!("{role} path"), arg) {
                return c;
            }
            let rel = if arg.starts_with('/') {
                match Path::new(arg).strip_prefix(repo_top) {
                    Ok(r) => r.to_string_lossy().to_string(),
                    Err(_) => {
                        eprintln!("loom-eval-workspace: {role} is outside the repository: {arg}");
                        return 2;
                    }
                }
            } else {
                arg.clone()
            };
            if !safe_rel(&rel) {
                eprintln!("loom-eval-workspace: unsafe {role} path: {arg}");
                return 2;
            }
            if !seen_inputs.insert(rel.clone()) {
                eprintln!("loom-eval-workspace: duplicate input path: {rel}");
                return 2;
            }
            let (lc, lbytes, _) = gg_raw(common, &["ls-tree", "-z", &head, "--", &rel]);
            let first_rec = lbytes
                .split(|b| *b == 0)
                .find(|r| !r.is_empty())
                .map(|r| String::from_utf8_lossy(r).to_string())
                .unwrap_or_default();
            if lc != 0 || first_rec.is_empty() {
                eprintln!("loom-eval-workspace: {role} is not tracked at head: {rel}");
                return 2;
            }
            let Some((meta_part, found_rel)) = first_rec.split_once('\t') else {
                eprintln!("loom-eval-workspace: {role} is not tracked at head: {rel}");
                return 2;
            };
            if found_rel != rel {
                eprintln!(
                    "loom-eval-workspace: {role} is not an exact tracked file at head: {rel}"
                );
                return 2;
            }
            let mut mparts = meta_part.split_whitespace();
            let mode = mparts.next().unwrap_or("");
            let otype = mparts.next().unwrap_or("");
            if !matches!((otype, mode), ("blob", "100644" | "100755")) {
                eprintln!("loom-eval-workspace: {role} is not a regular tracked file: {rel}");
                return 2;
            }
            let dest_rel = format!("inputs/{role}/{rel}");
            let dest = build.join(&dest_rel);
            if let Some(par) = dest.parent()
                && fs::create_dir_all(par).is_err()
            {
                return 1;
            }
            let (bc, blob, _) = gg_raw(common, &["cat-file", "blob", &format!("{head}:{rel}")]);
            if bc != 0 || fs::write(&dest, &blob).is_err() {
                return 1;
            }
            let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o644));
            meta_rows.push((dest_rel, "git-object", role.to_string()));
        }
    }

    if let Some(ref pv) = prior_verdict {
        if let Err(c) = nocntrl("prior-verdict path", pv) {
            return c;
        }
        let rel = if pv.starts_with('/') {
            match Path::new(pv).strip_prefix(repo_top) {
                Ok(r) => r.to_string_lossy().to_string(),
                Err(_) => {
                    eprintln!("loom-eval-workspace: prior-verdict is outside the repository: {pv}");
                    return 2;
                }
            }
        } else {
            pv.clone()
        };
        if !safe_rel(&rel) {
            eprintln!("loom-eval-workspace: unsafe prior-verdict path: {pv}");
            return 2;
        }
        if !seen_inputs.insert(rel.clone()) {
            eprintln!("loom-eval-workspace: duplicate input path: {rel}");
            return 2;
        }
        let (lc, lbytes, _) = gg_raw(common, &["ls-tree", "-z", &head, "--", &rel]);
        let first_rec = lbytes
            .split(|b| *b == 0)
            .find(|r| !r.is_empty())
            .map(|r| String::from_utf8_lossy(r).to_string())
            .unwrap_or_default();
        if lc != 0 || first_rec.is_empty() {
            eprintln!("loom-eval-workspace: prior-verdict is not tracked at head: {rel}");
            return 2;
        }
        let Some((meta_part, found_rel)) = first_rec.split_once('\t') else {
            return 2;
        };
        if found_rel != rel {
            return 2;
        }
        let mut mparts = meta_part.split_whitespace();
        let mode = mparts.next().unwrap_or("");
        let otype = mparts.next().unwrap_or("");
        if !matches!((otype, mode), ("blob", "100644" | "100755")) {
            eprintln!("loom-eval-workspace: prior-verdict is not a regular tracked file: {rel}");
            return 2;
        }
        let dest_rel = format!("inputs/prior-verdict/{rel}");
        let dest = build.join(&dest_rel);
        if let Some(par) = dest.parent()
            && fs::create_dir_all(par).is_err()
        {
            return 1;
        }
        let (bc, blob, _) = gg_raw(common, &["cat-file", "blob", &format!("{head}:{rel}")]);
        if bc != 0 || fs::write(&dest, &blob).is_err() {
            return 1;
        }
        let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o644));
        meta_rows.push((dest_rel, "git-object", "prior-verdict".to_string()));
    }

    let work_wt = guard.work.join("wt");
    let revision_json = if let Some(ref psha) = prior_sha {
        if let Some(x) = diff_excluded(common, &work_wt, psha, &head, &seen_inputs) {
            eprintln!("loom-eval-workspace: revision diff touches excluded content: {x}");
            return 2;
        }
        let (_, rpatch, _) =
            gdiff_raw(common, &work_wt, &["--binary", "--full-index", psha, &head]);
        if fs::write(build.join("revision.patch"), &rpatch).is_err() {
            return 1;
        }
        meta_rows.push((
            "revision.patch".to_string(),
            "generated",
            "revision-diff".to_string(),
        ));
        Some(json!({
            "prior_sha": psha,
            "diff_sha256": sha256_bytes(&rpatch),
        }))
    } else {
        None
    };

    let captures_json = if rtype == "research" {
        match validate_captures(captures.as_deref().unwrap_or(""), &build, &mut meta_rows) {
            Ok(v) => Some(v),
            Err(c) => return c,
        }
    } else {
        None
    };

    let (diff_sha_opt, review_opt, gate_opt) = if rtype == "code" {
        let base_s = base.as_deref().unwrap_or("");
        let gate_ev_s = gate_ev.as_deref().unwrap_or("");
        if let Err(c) = copy_external_file(
            Path::new(gate_ev_s),
            "inputs/gate-evidence",
            "gate-evidence",
            &build,
            &mut meta_rows,
        ) {
            return c;
        }
        if let Some(x) = diff_excluded(common, &work_wt, base_s, &head, &seen_inputs) {
            eprintln!("loom-eval-workspace: diff touches excluded content: {x}");
            return 2;
        }
        let (_, dpatch, _) = gdiff_raw(
            common,
            &work_wt,
            &["--binary", "--full-index", base_s, &head],
        );
        if fs::write(build.join("diff.patch"), &dpatch).is_err() {
            return 1;
        }
        meta_rows.push(("diff.patch".to_string(), "generated", "diff".to_string()));
        let (_, raw_diff_bytes, _) = gdiff_raw(common, &work_wt, &["--raw", base_s, &head]);
        for line in String::from_utf8_lossy(&raw_diff_bytes).lines() {
            let mut cols = line.split_whitespace();
            let c1 = cols.next().unwrap_or("");
            let c2 = cols.next().unwrap_or("");
            if c1 == ":160000" || c2 == "160000" {
                eprintln!("loom-eval-workspace: submodule/gitlink in diff");
                return 2;
            }
        }
        let review_obj = if docs_only {
            if !code_paths_docs_only(common, &work_wt, base_s, &head) {
                eprintln!(
                    "loom-eval-workspace: --docs-only is invalid: the diff touches non-doc paths"
                );
                return 2;
            }
            json!({"status": "skipped: docs-only"})
        } else if profile_light {
            if !code_paths_allow_profile_light(common, &work_wt, base_s, &head) {
                eprintln!(
                    "loom-eval-workspace: --profile-light is invalid: the diff touches spec or ADR paths"
                );
                return 2;
            }
            json!({"status": "skipped: profile-light"})
        } else {
            let rr_s = review_run.as_deref().unwrap_or("");
            let (rid, r_out) = match check_review_run(rr_s, repo_top, base_s, &head) {
                Ok(v) => v,
                Err(c) => return c,
            };
            let rf_dest = build.join("inputs/review-findings.md");
            if fs::copy(&r_out, &rf_dest).is_err()
                || fs::set_permissions(&rf_dest, fs::Permissions::from_mode(0o644)).is_err()
            {
                return 1;
            }
            meta_rows.push((
                "inputs/review-findings.md".to_string(),
                "external",
                "review-findings".to_string(),
            ));
            let fsha = sha256_file(&rf_dest).unwrap_or_default();
            json!({
                "status": "assembled",
                "run_id": rid,
                "findings_sha256": fsha,
            })
        };

        if gargs[0].starts_with('-') {
            eprintln!("loom-eval-workspace: gate argv[0] must not start with '-'");
            return 2;
        }
        let mut env_map = Map::new();
        let mut seen_env = HashSet::new();
        for l in &genv {
            let Some((k, v)) = l.split_once('=') else {
                eprintln!("loom-eval-workspace: malformed --gate-env (want NAME=VALUE): {l}");
                return 2;
            };
            if !env_name_re().is_match(k) {
                eprintln!("loom-eval-workspace: invalid environment name: {k}");
                return 2;
            }
            if RESERVED_ENV.contains(&k) {
                eprintln!("loom-eval-workspace: environment name is reserved for the runner: {k}");
                return 2;
            }
            if !seen_env.insert(k.to_string()) {
                eprintln!("loom-eval-workspace: duplicate environment name: {k}");
                return 2;
            }
            env_map.insert(k.to_string(), Value::String(v.to_string()));
        }
        if !env_map
            .get("PATH")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.is_empty())
        {
            eprintln!("loom-eval-workspace: the pinned environment must define PATH");
            return 2;
        }

        let mut tools_vec = Vec::new();
        for l in &tools {
            let Some((n, v)) = l.split_once('=') else {
                eprintln!("loom-eval-workspace: malformed --tool-version (want name=version): {l}");
                return 2;
            };
            if !tool_name_re().is_match(n) || v.is_empty() {
                eprintln!("loom-eval-workspace: invalid --tool-version: {l}");
                return 2;
            }
            tools_vec.push(json!({"name": n, "version": v}));
        }

        for d in &deps {
            if let Err(c) = add_dependency(d, &build, &mut meta_rows) {
                return c;
            }
        }
        let env_val = Value::Object(env_map);
        let argv_val = json!(gargs);
        let cmd_sha =
            canonical_json_sha256(&json!({"argv": argv_val, "env": env_val})).unwrap_or_default();

        let mut dep_paths = Vec::new();
        let deps_dir = build.join("inputs/deps");
        if deps_dir.is_dir() {
            let mut d1 = Vec::new();
            let mut d2 = Vec::new();
            let _ = walk_regular_files_exec(&build, &deps_dir, &mut d1, &mut d2);
            dep_paths.extend(d1);
            dep_paths.extend(d2);
            dep_paths.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
        }
        let dep_json: Vec<Value> = dep_paths
            .into_iter()
            .map(|p| {
                let sha = sha256_file(&build.join(&p)).unwrap_or_default();
                json!({"path": p, "sha256": sha})
            })
            .collect();

        let gate_obj = json!({
            "argv": argv_val,
            "env": env_val,
            "command_env_sha256": cmd_sha,
            "tools": tools_vec,
            "dependencies": dep_json,
        });
        (
            Some(sha256_bytes(&dpatch)),
            Some(review_obj),
            Some(gate_obj),
        )
    } else {
        (None, None, None)
    };

    touch_2000_tree(&build.join("source"));
    touch_2000_tree(&build.join("inputs"));
    for extra in ["diff.patch", "revision.patch"] {
        let ep = build.join(extra);
        if fs::symlink_metadata(&ep).is_ok() {
            touch_2000_tree(&ep);
        }
    }
    if make_tree_readonly(&build.join("source")).is_err()
        || make_tree_readonly(&build.join("inputs")).is_err()
    {
        return 1;
    }
    for extra in ["diff.patch", "revision.patch"] {
        let ep = build.join(extra);
        if fs::symlink_metadata(&ep).is_ok() && make_tree_readonly(&ep).is_err() {
            return 1;
        }
    }
    if fs::create_dir(build.join("output")).is_err()
        || fs::create_dir(build.join("scratch")).is_err()
    {
        return 1;
    }
    let _ = fs::set_permissions(build.join("output"), fs::Permissions::from_mode(0o700));
    let _ = fs::set_permissions(build.join("scratch"), fs::Permissions::from_mode(0o700));

    let Ok(scanned) = scan_files(&build) else {
        return 1;
    };
    let mut meta_map: HashMap<&str, (&str, &str)> = HashMap::new();
    for (p, o, r) in &meta_rows {
        meta_map.insert(p.as_str(), (*o, r.as_str()));
    }
    let files_json: Vec<Value> = scanned
        .into_iter()
        .map(|(p, mode, sha)| {
            let (origin, role) = meta_map.get(p.as_str()).copied().unwrap_or_else(|| {
                if p.starts_with("source/") {
                    ("git-object", "source")
                } else {
                    ("", "")
                }
            });
            json!({"path": p, "origin": origin, "role": role, "mode": mode, "sha256": sha})
        })
        .collect();
    let excl_json: Vec<Value> = excl_rows
        .into_iter()
        .map(|(p, r)| json!({"path": p, "reason": r}))
        .collect();

    let mut m_obj = Map::new();
    m_obj.insert("protocol".to_string(), json!("loom-eval-workspace/v1"));
    m_obj.insert("run_id".to_string(), json!(final_run_id));
    m_obj.insert("evaluation_type".to_string(), json!(rtype));
    m_obj.insert("created_at".to_string(), json!(utc_now()));
    m_obj.insert("head_sha".to_string(), json!(head));
    m_obj.insert("head_tree".to_string(), json!(head_tree));
    m_obj.insert("files".to_string(), Value::Array(files_json));
    m_obj.insert("exclusions".to_string(), Value::Array(excl_json));
    m_obj.insert(
        "source_export".to_string(),
        json!({"path": "source", "sha256": export_sha, "file_count": nfiles}),
    );
    if let Some(ref b) = base {
        m_obj.insert("base_sha".to_string(), json!(b));
    }
    if !evidence_tree.is_empty()
        && let Some(ref ev) = evidence
    {
        m_obj.insert("evidence_sha".to_string(), json!(ev));
        m_obj.insert("evidence_tree".to_string(), json!(evidence_tree));
    }
    if let Some(rev) = revision_json {
        m_obj.insert("revision".to_string(), rev);
    }
    if let Some(caps) = captures_json {
        m_obj.insert("captures".to_string(), caps);
    }
    if let Some(dsha) = diff_sha_opt {
        m_obj.insert("diff_sha256".to_string(), json!(dsha));
    }
    if let Some(rv) = review_opt {
        m_obj.insert("review".to_string(), rv);
    }
    if let Some(gv) = gate_opt {
        m_obj.insert("gate".to_string(), gv);
    }
    let nohash = Value::Object(m_obj);
    let msha = canonical_json_sha256(&nohash).unwrap_or_default();
    let mut full = nohash;
    if let Some(o) = full.as_object_mut() {
        o.insert("manifest_sha256".to_string(), json!(msha));
    }
    let mut mtext = canonical_json_compact(&full).unwrap_or_default();
    mtext.push('\n');
    if fs::write(build.join("manifest.json"), mtext).is_err() {
        return 1;
    }

    let check_out = do_verify(&build, &repo, true, true, &guard);
    if verify_rc(&check_out, true) != 0 {
        eprintln!("loom-eval-workspace: prepared run failed verification");
        return 2;
    }

    if fs::rename(&build, &final_dir).is_err() {
        return 1;
    }
    guard.build = None;
    guard.root_created = None;
    println!("{}", final_dir.display());
    0
}

fn checkout_inventory(repo_top: &Path) -> Result<Vec<String>, String> {
    let (code_idx, idx_bytes, _) = run_git_iso_raw(
        repo_top,
        &["-c", "core.quotepath=off", "ls-files", "-s", "-z"],
    );
    if code_idx != 0 {
        return Err("ls-files -s failed".to_string());
    }
    let mut rows = Vec::new();
    for rec in idx_bytes.split(|b| *b == 0) {
        if rec.is_empty() {
            continue;
        }
        rows.push(format!("I\t{}", String::from_utf8_lossy(rec)));
    }

    let (code_p, paths_bytes, _) = run_git_iso_raw(
        repo_top,
        &["ls-files", "-z", "-c", "-o", "--exclude-standard"],
    );
    if code_p != 0 {
        return Err("ls-files -c -o failed".to_string());
    }
    let mut unique_paths = BTreeSet::new();
    for rec in paths_bytes.split(|b| *b == 0) {
        if !rec.is_empty() {
            unique_paths.insert(String::from_utf8_lossy(rec).to_string());
        }
    }

    let mut reg_paths = Vec::new();
    let mut reg_meta = Vec::new();
    for p in unique_paths {
        let full = repo_top.join(&p);
        match fs::symlink_metadata(&full) {
            Err(_) => rows.push(format!("W\t{p}\tmissing\t-\t-")),
            Ok(m) if m.file_type().is_symlink() => {
                let target = fs::read_link(&full).unwrap_or_default();
                let sha = sha256_bytes(target.as_os_str().as_bytes());
                rows.push(format!("W\t{p}\tlink\t-\t{sha}"));
            }
            Ok(m) if m.is_file() => {
                let mode = if m.permissions().mode() & 0o100 != 0 {
                    "100755"
                } else {
                    "100644"
                };
                reg_paths.push(p.clone());
                reg_meta.push(format!("W\t{p}\tfile\t{mode}"));
            }
            Ok(m) if m.is_dir() => rows.push(format!("W\t{p}\tdir\t-\t-")),
            Ok(_) => rows.push(format!("W\t{p}\tspecial\t-\t-")),
        }
    }
    let oids = hash_paths_batch_git(repo_top, true, repo_top, &reg_paths)?;
    for (fmeta, oid) in reg_meta.into_iter().zip(oids) {
        rows.push(format!("{fmeta}\t{oid}"));
    }
    rows.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    Ok(rows)
}

fn run_git_iso_raw(repo: &Path, args: &[&str]) -> (i32, Vec<u8>, String) {
    let out = isolated_git_cmd()
        .arg("-C")
        .arg(repo)
        .args(args)
        .stdin(Stdio::null())
        .output();
    match out {
        Ok(o) => (
            o.status.code().unwrap_or(1),
            o.stdout,
            String::from_utf8_lossy(&o.stderr)
                .trim_end_matches(['\r', '\n'])
                .to_string(),
        ),
        Err(e) => (127, Vec::new(), e.to_string()),
    }
}

fn kill_group(child: &mut std::process::Child, pgid: i32) -> std::process::ExitStatus {
    if kill_pid(-pgid, 0) == 0 {
        kill_pid(-pgid, 15);
        let start = Instant::now();
        let mut reaped = None;
        while start.elapsed() < Duration::from_secs(5) {
            if let Ok(Some(st)) = child.try_wait() {
                reaped = Some(st);
            }
            if kill_pid(-pgid, 0) != 0 && reaped.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        kill_pid(-pgid, 9);
        let mut i = 0;
        while kill_pid(-pgid, 0) == 0 && i < 50 {
            let _ = child.try_wait();
            thread::sleep(Duration::from_millis(100));
            i += 1;
        }
        if let Some(st) = reaped {
            return st;
        }
    }
    child.wait().unwrap_or_else(|_| ExitStatusExt::from_raw(1))
}

fn probe_tools(
    manifest: &Value,
    exec_copy: &Path,
    envall: &[(String, String)],
) -> Result<Vec<Value>, ()> {
    let mut probed = Vec::new();
    let pinned_path = manifest["gate"]["env"]["PATH"].as_str().unwrap_or("");
    let Some(tools) = manifest["gate"]["tools"].as_array() else {
        return Ok(probed);
    };
    for t in tools {
        let name = t["name"].as_str().unwrap_or("");
        let ver = t["version"].as_str().unwrap_or("");
        if name.is_empty() {
            continue;
        }
        let mut found: Option<PathBuf> = None;
        for dir_s in pinned_path.split(':') {
            let d = if dir_s.is_empty() { "." } else { dir_s };
            let cand = Path::new(d).join(name);
            if fs::metadata(&cand)
                .is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
            {
                found = Some(cand);
                break;
            }
        }
        let Some(found_bin) = found else {
            eprintln!("loom-eval-workspace: tool not found on the pinned PATH: {name}");
            return Err(());
        };
        let mut cmd = Command::new(&found_bin);
        cmd.arg("--version")
            .current_dir(exec_copy)
            .env_clear()
            .stdin(Stdio::null());
        for (k, v) in envall {
            cmd.env(k, v);
        }
        let Ok(out) = cmd.output() else {
            eprintln!("loom-eval-workspace: tool version probe failed: {name}");
            return Err(());
        };
        if !out.status.success() {
            eprintln!("loom-eval-workspace: tool version probe failed: {name}");
            return Err(());
        }
        let combined = if !out.stdout.is_empty() {
            String::from_utf8_lossy(&out.stdout).to_string()
        } else {
            String::from_utf8_lossy(&out.stderr).to_string()
        };
        let first_line = combined
            .lines()
            .find(|l| l.split_whitespace().next().is_some())
            .unwrap_or("")
            .to_string();
        if first_line.is_empty() {
            eprintln!("loom-eval-workspace: tool version probe produced no output: {name}");
            return Err(());
        }
        probed.push(json!({"name": name, "version": first_line}));
        let norm: String = first_line
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-') {
                    c
                } else {
                    ' '
                }
            })
            .collect();
        let matched = norm.split(' ').any(|tok| tok == ver);
        if !matched {
            eprintln!(
                "loom-eval-workspace: tool version mismatch: {name} wants {ver}, observed: {first_line}"
            );
            return Err(());
        }
    }
    Ok(probed)
}

fn cmd_gate_rerun(args: &[String]) -> i32 {
    let Ok((run_arg, repo_arg, _)) = parse_run_args(args, false) else {
        return 1;
    };
    let repo = init_repo(Some(&repo_arg));
    let run = match resolve_run(&run_arg, &repo) {
        Ok(r) => r,
        Err(c) => return c,
    };
    let mut guard = match EvalGuard::new() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("loom-eval-workspace: {e}");
            return 1;
        }
    };
    let out = do_verify(&run, &repo, false, false, &guard);
    let vrc = verify_rc(&out, true);
    if vrc != 0 {
        return vrc;
    }
    let mval: Value = match fs::read_to_string(run.join("manifest.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
    {
        Some(v) => v,
        None => return 2,
    };
    if mval["evaluation_type"].as_str() != Some("code") {
        eprintln!("loom-eval-workspace: gate-rerun requires a code run");
        return 2;
    }
    if repo.repo_ok {
        let overlap_top = repo.repo_top.as_ref().is_some_and(|t| overlaps(&run, t));
        let overlap_com = repo.common.as_ref().is_some_and(|c| overlaps(&run, c));
        if overlap_top || overlap_com {
            eprintln!("loom-eval-workspace: run overlaps the managed repository");
            return 2;
        }
    }

    let have_checkout = repo.repo_ok && repo.repo_top.is_some();
    let ci_start = if have_checkout {
        match checkout_inventory(repo.repo_top.as_deref().expect("repo_top")) {
            Ok(v) => Some(v),
            Err(_) => {
                eprintln!("loom-eval-workspace: cannot inventory the checkout");
                return 4;
            }
        }
    } else {
        None
    };

    let reruns_dir = run.join("reruns");
    if !reruns_dir.is_dir() && fs::create_dir(&reruns_dir).is_err() {
        eprintln!("loom-eval-workspace: cannot create reruns/");
        return 4;
    }
    let _ = fs::set_permissions(&reruns_dir, fs::Permissions::from_mode(0o700));
    let mut seq: i64 = 0;
    if let Ok(entries) = fs::read_dir(&reruns_dir) {
        for ent in entries.flatten() {
            let name = ent.file_name().to_string_lossy().to_string();
            if let Some(num_s) = name.strip_prefix("attempt-")
                && let Ok(num) = num_s.parse::<i64>()
                && num > seq
            {
                seq = num;
            }
        }
    }
    let at: PathBuf;
    loop {
        seq += 1;
        let cand = reruns_dir.join(format!("attempt-{seq}"));
        if fs::create_dir(&cand).is_ok() {
            let _ = fs::set_permissions(&cand, fs::Permissions::from_mode(0o700));
            at = cand;
            break;
        }
    }
    let _ = fs::write(at.join("stdout.log"), b"");
    let _ = fs::write(at.join("stderr.log"), b"");
    let started = utc_now();

    INTERRUPTED.store(false, Ordering::SeqCst);
    unsafe {
        signal(2, on_signal);
        signal(15, on_signal);
        signal(1, on_signal);
    }

    let exec_dir = {
        let mut chosen = None;
        let pid = std::process::id();
        let ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        for n in 0..100u32 {
            let suffix = format!("{pid}{ns}{n}");
            let short = &suffix[..suffix.len().min(6)];
            let c = run.join("scratch").join(format!("exec.{short}"));
            if fs::create_dir(&c).is_ok() {
                let _ = fs::set_permissions(&c, fs::Permissions::from_mode(0o700));
                chosen = Some(c);
                break;
            }
        }
        match chosen {
            Some(c) => c,
            None => {
                eprintln!("loom-eval-workspace: cannot create the execution tree");
                return 4;
            }
        }
    };
    guard.exec_run_root = Some(run.clone());
    guard.exec_dir = Some(exec_dir.clone());

    let sdir = exec_dir.join("scratch");
    let exec_copy = exec_dir.join("copy");
    if fs::create_dir(&exec_copy).is_err() {
        return 4;
    }
    for sub in [
        "home",
        "xdg/config",
        "xdg/cache",
        "xdg/data",
        "xdg/state",
        "tmp",
        "cargo",
        "build/cargo",
        "cache/go",
        "go",
        "cache/npm",
        "cache/pip",
    ] {
        let _ = fs::create_dir_all(sdir.join(sub));
    }

    let argv: Vec<String> = mval["gate"]["argv"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let mut envall: Vec<(String, String)> = Vec::new();
    if let Some(eo) = mval["gate"]["env"].as_object() {
        for (k, v) in eo {
            envall.push((k.clone(), v.as_str().unwrap_or("").to_string()));
        }
    }
    for (k, v) in [
        ("HOME", sdir.join("home").to_string_lossy().to_string()),
        (
            "XDG_CONFIG_HOME",
            sdir.join("xdg/config").to_string_lossy().to_string(),
        ),
        (
            "XDG_CACHE_HOME",
            sdir.join("xdg/cache").to_string_lossy().to_string(),
        ),
        (
            "XDG_DATA_HOME",
            sdir.join("xdg/data").to_string_lossy().to_string(),
        ),
        (
            "XDG_STATE_HOME",
            sdir.join("xdg/state").to_string_lossy().to_string(),
        ),
        ("TMPDIR", sdir.join("tmp").to_string_lossy().to_string()),
        ("TMP", sdir.join("tmp").to_string_lossy().to_string()),
        ("TEMP", sdir.join("tmp").to_string_lossy().to_string()),
        (
            "CARGO_HOME",
            sdir.join("cargo").to_string_lossy().to_string(),
        ),
        (
            "CARGO_TARGET_DIR",
            sdir.join("build/cargo").to_string_lossy().to_string(),
        ),
        (
            "GOCACHE",
            sdir.join("cache/go").to_string_lossy().to_string(),
        ),
        ("GOPATH", sdir.join("go").to_string_lossy().to_string()),
        (
            "npm_config_cache",
            sdir.join("cache/npm").to_string_lossy().to_string(),
        ),
        (
            "PIP_CACHE_DIR",
            sdir.join("cache/pip").to_string_lossy().to_string(),
        ),
        (
            "LOOM_EVAL_DEPS",
            run.join("inputs/deps").to_string_lossy().to_string(),
        ),
        (
            "LOOM_EVAL_BUILD",
            sdir.join("build").to_string_lossy().to_string(),
        ),
        ("LOOM_EVAL_SCRATCH", sdir.to_string_lossy().to_string()),
    ] {
        envall.push((k.to_string(), v));
    }

    let cp_src = format!("{}/.", run.join("source").display());
    let cp_dst = format!("{}/", exec_copy.display());
    let cp_status = Command::new("cp")
        .args(["-R", &cp_src, &cp_dst])
        .stdin(Stdio::null())
        .status();
    if !cp_status.is_ok_and(|s| s.success()) {
        eprintln!("loom-eval-workspace: cannot copy the verified source");
        return 4;
    }
    make_tree_writable(&exec_copy);

    let copy_start = if let Some(ref c) = repo.common {
        src_listing(c, &exec_copy).ok()
    } else {
        local_src_listing(&exec_copy).ok()
    };
    let Some(copy_start) = copy_start else {
        return 4;
    };
    let src_ref = if let Some(ref c) = repo.common {
        src_listing(c, &run.join("source")).ok()
    } else {
        local_src_listing(&run.join("source")).ok()
    };
    let start_count = copy_start.len();
    let start_sha = listing_hash_from_entries(&copy_start);
    let copy_has_special = has_links_or_special(&exec_copy);

    let mut completion = "completed".to_string();
    let mut exit_json = Value::Null;
    let mut result = String::new();
    let mut tool_versions = Vec::new();

    if copy_has_special
        || src_ref
            .as_ref()
            .is_none_or(|sr| tree_entries_lines(&copy_start) != tree_entries_lines(sr))
    {
        eprintln!("loom-eval-workspace: execution copy does not match the immutable source");
        completion = "invalid".to_string();
        result = "invalid".to_string();
    } else if let Ok(tv) = probe_tools(&mval, &exec_copy, &envall) {
        tool_versions = tv;
        if let Some(deps) = mval["gate"]["dependencies"].as_array() {
            for dep in deps {
                let dp = dep["path"].as_str().unwrap_or("");
                if !run.join(dp).is_file() {
                    eprintln!("loom-eval-workspace: dependency unavailable: {dp}");
                    completion = "blocked".to_string();
                    result = "infrastructure-blocked".to_string();
                }
            }
        }
    } else {
        completion = "blocked".to_string();
        result = "infrastructure-blocked".to_string();
    }

    if result.is_empty() && INTERRUPTED.load(Ordering::SeqCst) {
        completion = "interrupted".to_string();
        result = "infrastructure-blocked".to_string();
    }

    if result.is_empty() && !argv.is_empty() {
        let Ok(out_f) = File::create(at.join("stdout.log")) else {
            return 4;
        };
        let Ok(err_f) = File::create(at.join("stderr.log")) else {
            return 4;
        };
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .current_dir(&exec_copy)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::from(out_f))
            .stderr(Stdio::from(err_f));
        for (k, v) in &envall {
            cmd.env(k, v);
        }
        unsafe {
            cmd.pre_exec(setpgid_self);
        }
        match cmd.spawn() {
            Ok(mut child) => {
                let pg = child.id() as i32;
                guard.gpid = Some(pg);
                let mut exit_status_opt = None;
                loop {
                    if INTERRUPTED.load(Ordering::SeqCst) {
                        let _ = kill_group(&mut child, pg);
                        completion = "interrupted".to_string();
                        result = "infrastructure-blocked".to_string();
                        break;
                    }
                    match child.try_wait() {
                        Ok(Some(st)) => {
                            exit_status_opt = Some(st);
                            break;
                        }
                        Ok(None) => thread::sleep(Duration::from_millis(20)),
                        Err(_) => break,
                    }
                }
                if !INTERRUPTED.load(Ordering::SeqCst) {
                    let st = kill_group(&mut child, pg);
                    let final_st = exit_status_opt.unwrap_or(st);
                    let grc = final_st
                        .code()
                        .unwrap_or_else(|| final_st.signal().map(|s| 128 + s).unwrap_or(1));
                    exit_json = json!(grc);
                }
                guard.gpid = None;
            }
            Err(_) => {
                exit_json = json!(127);
            }
        }
    }
    let ended = utc_now();

    let copy_end = if let Some(ref c) = repo.common {
        src_listing(c, &exec_copy).unwrap_or_default()
    } else {
        local_src_listing(&exec_copy).unwrap_or_default()
    };
    let end_count = copy_end.len();
    let end_sha = listing_hash_from_entries(&copy_end);

    let mut start_map: HashMap<&str, (&str, &str)> = HashMap::new();
    for e in &copy_start {
        start_map.insert(e.path.as_str(), (e.mode.as_str(), e.oid.as_str()));
    }
    let mut end_map: HashMap<&str, (&str, &str)> = HashMap::new();
    for e in &copy_end {
        end_map.insert(e.path.as_str(), (e.mode.as_str(), e.oid.as_str()));
    }
    let mut changes: Vec<(String, &'static str)> = Vec::new();
    for e in &copy_end {
        match start_map.get(e.path.as_str()) {
            None => changes.push((e.path.clone(), "added")),
            Some(&(sm, so)) if sm != e.mode || so != e.oid => {
                changes.push((e.path.clone(), "modified"));
            }
            _ => {}
        }
    }
    for e in &copy_start {
        if !end_map.contains_key(e.path.as_str()) {
            changes.push((e.path.clone(), "deleted"));
        }
    }
    changes.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

    let re_verify = do_verify(&run, &repo, false, false, &guard);
    let src_state = if re_verify.errs.is_empty() && !re_verify.infra {
        "unchanged"
    } else {
        "changed"
    };
    let chk_state = if !have_checkout {
        "unchanged"
    } else if let Some(ref before) = ci_start
        && checkout_inventory(repo.repo_top.as_deref().expect("repo_top"))
            .is_ok_and(|after| &after == before)
    {
        "unchanged"
    } else {
        "changed"
    };
    if src_state == "changed" || chk_state == "changed" {
        eprintln!(
            "loom-eval-workspace: inputs changed during the attempt (source: {src_state}, checkout: {chk_state})"
        );
        if completion != "completed" {
            completion = "invalid".to_string();
        }
        result = "invalid".to_string();
    } else if result.is_empty() {
        if exit_json.as_i64() == Some(0) {
            result = "rerun-passed".to_string();
        } else {
            result = "rerun-failed".to_string();
        }
    }

    let ob = fs::metadata(at.join("stdout.log"))
        .map(|m| m.len())
        .unwrap_or(0);
    let osha = sha256_file(&at.join("stdout.log")).unwrap_or_default();
    let eb = fs::metadata(at.join("stderr.log"))
        .map(|m| m.len())
        .unwrap_or(0);
    let esha = sha256_file(&at.join("stderr.log")).unwrap_or_default();

    let ev_val = json!({
        "protocol": "loom-eval-gate-rerun/v1",
        "run_id": mval["run_id"],
        "manifest_sha256": mval["manifest_sha256"],
        "seq": seq,
        "command_env_sha256": mval["gate"]["command_env_sha256"],
        "tool_versions": tool_versions,
        "started_at": started,
        "ended_at": ended,
        "completion": completion,
        "exit_status": exit_json,
        "stdout": {"sha256": osha, "bytes": ob},
        "stderr": {"sha256": esha, "bytes": eb},
        "start_inventory": {"file_count": start_count, "sha256": start_sha},
        "end_inventory": {"file_count": end_count, "sha256": end_sha},
        "changes": changes.into_iter().map(|(p, k)| json!({"path": p, "kind": k})).collect::<Vec<_>>(),
        "source_verification": {"source": src_state, "checkout": chk_state},
        "result": result,
    });
    let mut serrs = Vec::new();
    validate_gate_rerun_schema(&ev_val, &mut serrs);
    guard.rm_exec();
    if !serrs.is_empty() {
        for e in serrs {
            eprintln!("loom-eval-workspace: evidence: {e}");
        }
        eprintln!(
            "loom-eval-workspace: evidence could not be written or validated; the attempt is incomplete"
        );
        return 4;
    }
    let tmp = at.join(".gate-rerun.json.tmp");
    let mut ev_text = canonical_json_compact(&ev_val).unwrap_or_default();
    ev_text.push('\n');
    if fs::write(&tmp, ev_text).is_err() || fs::rename(&tmp, at.join("gate-rerun.json")).is_err() {
        let _ = fs::remove_file(&tmp);
        eprintln!(
            "loom-eval-workspace: evidence could not be written or validated; the attempt is incomplete"
        );
        return 4;
    }

    println!("status: {result}");
    println!("attempt: {}", at.display());
    match result.as_str() {
        "rerun-passed" => 0,
        "infrastructure-blocked" => 4,
        _ => 2,
    }
}

fn local_src_listing(dir: &Path) -> Result<Vec<TreeEntry>, String> {
    let mut exec_files = Vec::new();
    let mut norm_files = Vec::new();
    walk_regular_files_exec(dir, dir, &mut exec_files, &mut norm_files)?;
    let mut entries = Vec::new();
    for (files, mode) in [(exec_files, "100755"), (norm_files, "100644")] {
        for rel in files {
            let data = fs::read(dir.join(&rel)).map_err(|e| format!("read {rel}: {e}"))?;
            let header = format!("blob {}\0", data.len());
            let mut blob_obj = Vec::with_capacity(header.len() + data.len());
            blob_obj.extend_from_slice(header.as_bytes());
            blob_obj.extend_from_slice(&data);
            // Hash with sha256 only as deterministic fallback when git repo is absent
            let oid = sha256_bytes(&blob_obj);
            entries.push(TreeEntry {
                path: rel,
                mode: mode.to_string(),
                oid,
            });
        }
    }
    entries.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
    Ok(entries)
}

fn has_links_or_special(dir: &Path) -> bool {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = fs::read_dir(&d) else {
            return true;
        };
        for ent in entries.flatten() {
            let p = ent.path();
            let Ok(m) = fs::symlink_metadata(&p) else {
                return true;
            };
            if m.file_type().is_symlink() || (!m.is_file() && !m.is_dir()) {
                return true;
            }
            if m.is_dir() {
                stack.push(p);
            }
        }
    }
    false
}

fn status_line_of(text: &str) -> String {
    text.lines()
        .find_map(|l| l.strip_prefix("Status: "))
        .unwrap_or("")
        .to_string()
}

fn status_norm_bytes(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(bytes.len());
    let mut done = false;
    for chunk in text.split_inclusive('\n') {
        if !done && chunk.starts_with("Status: ") {
            out.push_str("Status: -");
            if chunk.ends_with('\n') {
                out.push('\n');
            }
            done = true;
        } else {
            out.push_str(chunk);
        }
    }
    sha256_bytes(out.as_bytes())
}

fn set_status_atomic(file: &Path, new_status: &str, guard: &mut EvalGuard) -> Result<(), i32> {
    let raw = fs::read_to_string(file).map_err(|_| 4)?;
    let orig_perms = fs::metadata(file).map(|m| m.permissions()).ok();
    let parent = file.parent().unwrap_or_else(|| Path::new("."));
    let tmp = parent.join(format!(".status.{}", std::process::id()));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|_| {
            eprintln!("loom-eval-workspace: record: cannot create temporary file");
            4
        })?;
    guard.pubtmp = Some(tmp.clone());

    let mut replaced = String::with_capacity(raw.len() + 32);
    let mut done = false;
    for chunk in raw.split_inclusive('\n') {
        if !done && chunk.starts_with("Status: ") {
            replaced.push_str("Status: ");
            replaced.push_str(new_status);
            if chunk.ends_with('\n') {
                replaced.push('\n');
            }
            done = true;
        } else {
            replaced.push_str(chunk);
        }
    }
    if f.write_all(replaced.as_bytes()).is_err() {
        return Err(4);
    }
    drop(f);
    if let Some(perms) = orig_perms {
        let _ = fs::set_permissions(&tmp, perms);
    }
    if fs::rename(&tmp, file).is_err() {
        return Err(4);
    }
    guard.pubtmp = None;
    Ok(())
}

fn render_report(v: &Value, ev_mode: &str) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "# Evaluation: {}",
        v["title"].as_str().unwrap_or("")
    ));
    lines.push(String::new());
    lines.push("Status: Evaluated".to_string());
    lines.push(format!("Round: {}", v["round"]));
    let verdict = v["verdict"].as_str().unwrap_or("");
    lines.push(format!("Verdict: {verdict}"));
    lines.push(String::new());
    lines.push("## Findings".to_string());
    lines.push(String::new());
    let findings = v["findings"]
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or(&[]);
    if findings.is_empty() {
        lines.push("No findings.".to_string());
    } else {
        for f in findings {
            let sev = f["severity"].as_str().unwrap_or("");
            let title = f["title"].as_str().unwrap_or("");
            let detail = f["detail"].as_str().unwrap_or("");
            let loc = f.get("location").and_then(|l| l.as_str());
            if let Some(l) = loc {
                lines.push(format!("- **{sev}** {title} ({l}): {detail}"));
            } else {
                lines.push(format!("- **{sev}** {title}: {detail}"));
            }
        }
    }
    lines.push(String::new());
    if verdict == "FAIL" {
        lines.push("## Required changes".to_string());
        lines.push(String::new());
        if let Some(rc) = v["required_changes"].as_array() {
            for (idx, item) in rc.iter().enumerate() {
                lines.push(format!("{}. {}", idx + 1, item.as_str().unwrap_or("")));
            }
        }
        lines.push(String::new());
    }
    if v["evaluation_type"].as_str() == Some("code") {
        lines.push("## Local review adjudication".to_string());
        lines.push(String::new());
        let lr = v["local_review"]
            .as_array()
            .map(|a| a.as_slice())
            .unwrap_or(&[]);
        if lr.is_empty() {
            lines.push("No local-review findings.".to_string());
        } else {
            for item in lr {
                lines.push(format!(
                    "- {} {}: {}",
                    item["finding_id"].as_str().unwrap_or(""),
                    item["disposition"].as_str().unwrap_or(""),
                    item["rationale"].as_str().unwrap_or(""),
                ));
            }
        }
        lines.push(String::new());
    }
    lines.push("## Notes".to_string());
    lines.push(String::new());
    let notes = v["notes"].as_array().map(|a| a.as_slice()).unwrap_or(&[]);
    if notes.is_empty() {
        lines.push("None.".to_string());
    } else {
        for n in notes {
            lines.push(format!("- {}", n.as_str().unwrap_or("")));
        }
    }
    lines.push(String::new());
    lines.push("## Gate rerun evidence".to_string());
    lines.push(String::new());
    lines.push(format!("Evidence mode: {ev_mode}"));
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

fn bootstrap_eligible(
    repo_top: &Path,
    common: &Path,
    art_rel: &str,
    supplied_phase: &str,
) -> Result<bool, i32> {
    let adr_rel = ".docs/ADR/0023-repository-self-hosting-bootstrap-transition.md";
    let adr_path = repo_top.join(adr_rel);
    if !fs::symlink_metadata(&adr_path).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink()) {
        return Ok(false);
    }
    if run_git_iso(
        repo_top,
        &["merge-base", "--is-ancestor", ADR23_ROOT_COMMIT, "HEAD"],
    )
    .code
        != 0
    {
        return Ok(false);
    }
    if run_git_iso(repo_top, &["rev-parse", &format!("HEAD:{adr_rel}")]).stdout != ADR23_BLOB_SHA {
        return Ok(false);
    }

    let mut pf: Option<PathBuf> = None;
    for cand in [
        common.join("loom/bootstrap-phase"),
        common.join("loom/state/bootstrap-phase"),
    ] {
        if let Ok(m) = fs::symlink_metadata(&cand) {
            if !m.file_type().is_symlink() && m.is_file() {
                pf = Some(cand);
                break;
            } else {
                return Ok(false);
            }
        }
    }
    let Some(pf_path) = pf else {
        return Ok(false);
    };
    let phase_raw = fs::read_to_string(&pf_path).unwrap_or_default();
    let phase: String = phase_raw
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if !supplied_phase.is_empty() && supplied_phase != phase {
        eprintln!(
            "loom-eval-workspace: record: --bootstrap-phase '{supplied_phase}' contradicts the authoritative bootstrap phase '{phase}'"
        );
        return Err(2);
    }
    if phase != "active" {
        return Ok(false);
    }
    if let Some(name) = art_rel.strip_prefix(".docs/slice-plans/")
        && let Some(stem) = name.strip_suffix(".md")
        && !BOOTSTRAP_CLOSED_SLICES.contains(&stem)
    {
        return Ok(false);
    }
    Ok(true)
}

fn cmd_record(args: &[String]) -> i32 {
    let mut claimed = String::new();
    let mut bphase = String::new();
    let mut rest = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--claimed-gate" => {
                if i + 1 >= args.len() {
                    eprintln!("loom-eval-workspace: --claimed-gate requires a value");
                    return 1;
                }
                claimed = args[i + 1].clone();
                i += 2;
            }
            "--bootstrap-phase" => {
                if i + 1 >= args.len() {
                    eprintln!("loom-eval-workspace: --bootstrap-phase requires a value");
                    return 1;
                }
                bphase = args[i + 1].clone();
                i += 2;
            }
            _ => {
                rest.push(args[i].clone());
                i += 1;
            }
        }
    }
    let Ok((run_arg, repo_arg, _)) = parse_run_args(&rest, false) else {
        return 1;
    };
    if let Err(c) = nocntrl("--claimed-gate", &claimed) {
        return c;
    }
    if !claimed.is_empty() && !run_id_re().is_match(&claimed) {
        eprintln!("loom-eval-workspace: invalid --claimed-gate: {claimed}");
        return 1;
    }

    let repo = init_repo(Some(&repo_arg));
    let (Some(repo_top), Some(common)) = (repo.repo_top.clone(), repo.common.clone()) else {
        eprintln!("loom-eval-workspace: record: a usable managed checkout is required");
        return 4;
    };
    if !repo.repo_ok {
        eprintln!("loom-eval-workspace: record: a usable managed checkout is required");
        return 4;
    }
    let run = match resolve_run(&run_arg, &repo) {
        Ok(r) => r,
        Err(c) => return c,
    };
    let mut guard = match EvalGuard::new() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("loom-eval-workspace: {e}");
            return 1;
        }
    };
    let verify_out = do_verify(&run, &repo, true, false, &guard);
    let vrc = verify_rc(&verify_out, true);
    if vrc != 0 {
        return vrc;
    }

    let mval: Value = match fs::read_to_string(run.join("manifest.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
    {
        Some(v) => v,
        None => return 2,
    };
    let rtype = mval["evaluation_type"].as_str().unwrap_or("");

    let out_dir = run.join("output");
    let out_entries: Vec<String> = fs::read_dir(&out_dir)
        .map(|it| {
            it.flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default();
    if out_entries.is_empty() {
        eprintln!("loom-eval-workspace: record: output/verdict.json is missing");
        return 3;
    }
    if out_entries.len() != 1 || out_entries[0] != "verdict.json" {
        eprintln!("loom-eval-workspace: record: output must contain exactly verdict.json");
        return 2;
    }
    let vf = out_dir.join("verdict.json");
    if !regular_external(&vf) {
        eprintln!(
            "loom-eval-workspace: record: verdict.json must be a regular, non-symlink, single-link file"
        );
        return 2;
    }
    let Ok(vf_raw) = fs::read_to_string(&vf) else {
        eprintln!("loom-eval-workspace: record: verdict.json is not valid JSON");
        return 2;
    };
    let Ok(vval) = serde_json::from_str::<Value>(&vf_raw) else {
        eprintln!("loom-eval-workspace: record: verdict.json is not valid JSON");
        return 2;
    };
    if has_duplicate_json_keys(&vf_raw).is_err() {
        eprintln!(
            "loom-eval-workspace: record: verdict.json contains duplicate object keys or is not scannable"
        );
        return 2;
    }
    let mut verrs = Vec::new();
    validate_verdict_schema(&vval, &mut verrs);
    if !verrs.is_empty() {
        for e in verrs {
            eprintln!("loom-eval-workspace: record: {e}");
        }
        return 2;
    }

    let art_files: Vec<&str> = mval["files"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|f| f["role"].as_str() == Some("artifact"))
                .filter_map(|f| f["path"].as_str())
                .collect()
        })
        .unwrap_or_default();
    if art_files.len() != 1 {
        eprintln!("loom-eval-workspace: record: exactly one manifest artifact is required");
        return 2;
    }
    let art_rel = art_files[0].strip_prefix("inputs/artifact/").unwrap_or("");
    let mut v_auth: Vec<&str> = vval["authority"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    let mut m_auth: Vec<&str> = mval["files"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|f| f["role"].as_str() == Some("authority"))
                .filter_map(|f| f["path"].as_str()?.strip_prefix("inputs/authority/"))
                .collect()
        })
        .unwrap_or_default();
    v_auth.sort();
    m_auth.sort();

    let v_base = vval.get("base_sha").and_then(|v| v.as_str());
    let m_base = mval.get("base_sha").and_then(|v| v.as_str());
    let bind_ok = vval["protocol"].as_str() == Some("loom-eval-verdict/v1")
        && vval["run_id"] == mval["run_id"]
        && vval["manifest_sha256"] == mval["manifest_sha256"]
        && vval["evaluation_type"] == mval["evaluation_type"]
        && vval["head_sha"] == mval["head_sha"]
        && vval["artifact"].as_str() == Some(art_rel)
        && v_base == m_base
        && v_auth == m_auth;
    if !bind_ok {
        eprintln!(
            "loom-eval-workspace: record: verdict does not match the run, manifest, artifact, revisions or authority bindings"
        );
        return 2;
    }
    let verdict = vval["verdict"].as_str().unwrap_or("");

    let prior_rel = mval["files"]
        .as_array()
        .and_then(|a| {
            a.iter()
                .find(|f| f["role"].as_str() == Some("prior-verdict"))
                .and_then(|f| f["path"].as_str()?.strip_prefix("inputs/prior-verdict/"))
        })
        .unwrap_or("");
    let mut prior_sha = "";
    let mut exp_round: i64 = 0;
    if !prior_rel.is_empty() {
        if !mval.as_object().is_some_and(|o| o.contains_key("revision")) {
            eprintln!("loom-eval-workspace: record: prior verdict is not bound by a revision");
            return 2;
        }
        let prior_file = run.join("inputs/prior-verdict").join(prior_rel);
        let prior_manifest_path = format!("inputs/prior-verdict/{prior_rel}");
        prior_sha = mval["files"]
            .as_array()
            .and_then(|a| {
                a.iter()
                    .find(|f| f["path"].as_str() == Some(prior_manifest_path.as_str()))
                    .and_then(|f| f["sha256"].as_str())
            })
            .unwrap_or("");
        let prior_text = fs::read_to_string(&prior_file).unwrap_or_default();
        let pr = prior_text
            .lines()
            .find_map(|l| l.strip_prefix("Round: ")?.parse::<i64>().ok());
        let pv = prior_text.lines().find_map(|l| match l {
            "Verdict: PASS" => Some("PASS"),
            "Verdict: FAIL" => Some("FAIL"),
            _ => None,
        });
        let (Some(pr_num), Some(pv_str)) = (pr, pv) else {
            eprintln!(
                "loom-eval-workspace: record: bound prior verdict has no parsable Round and Verdict"
            );
            return 2;
        };
        exp_round = if pv_str == "FAIL" { pr_num + 1 } else { pr_num };
    }
    let got_round = vval["round"].as_i64().unwrap_or(-1);
    if got_round != exp_round {
        eprintln!(
            "loom-eval-workspace: record: verdict round {got_round} does not match expected round {exp_round}"
        );
        return 2;
    }

    let evmode = if rtype == "code" {
        let rj = rerun_judge(&run, &mval);
        match rj.status.as_str() {
            "rerun-passed" => {}
            "rerun-failed" => {
                if verdict != "FAIL" {
                    eprintln!(
                        "loom-eval-workspace: record: a PASS verdict requires a passing gate rerun"
                    );
                    return 2;
                }
            }
            _ => {
                eprintln!(
                    "loom-eval-workspace: record: gate rerun is {}{}",
                    rj.status,
                    if rj.detail.is_empty() {
                        String::new()
                    } else {
                        format!(" ({})", rj.detail)
                    }
                );
                return rj.rc;
            }
        }
        let ev_path = rj.at.expect("attempt path").join("gate-rerun.json");
        let ev_val: Value = fs::read_to_string(&ev_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null);
        if ev_val["completion"].as_str() != Some("completed") {
            eprintln!("loom-eval-workspace: record: latest rerun attempt is not completed");
            return 2;
        }
        let ev_sha = sha256_file(&ev_path).unwrap_or_default();
        if vval["rerun_attempt"]["seq"].as_i64() != Some(rj.seq)
            || vval["rerun_attempt"]["result"].as_str() != Some(rj.status.as_str())
            || vval["rerun_attempt"]["evidence_sha256"].as_str() != Some(ev_sha.as_str())
        {
            eprintln!(
                "loom-eval-workspace: record: verdict gate rerun reference does not match the latest attempt"
            );
            return 2;
        }
        format!(
            "production: recorder-verified gate rerun attempt {}, result {}, evidence sha256 {ev_sha}",
            rj.seq, rj.status
        )
    } else {
        format!("not applicable: no gate rerun for {rtype} evaluations")
    };

    let Some(stem) = Path::new(art_rel)
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.strip_suffix(".md"))
    else {
        eprintln!("loom-eval-workspace: record: artifact is not Markdown: {art_rel}");
        return 2;
    };
    if !safe_stem_re().is_match(stem) {
        eprintln!("loom-eval-workspace: record: unsafe artifact name: {stem}");
        return 2;
    }
    let dest_name = if rtype == "plan" && art_rel.starts_with(".docs/slice-plans/") {
        format!("{stem}-plan-eval.md")
    } else {
        format!("{stem}-eval.md")
    };
    let dest_rel = format!(".docs/evaluations/{dest_name}");
    let docs_dir = repo_top.join(".docs");
    let dest_dir = repo_top.join(".docs/evaluations");
    let dirs_ok = fs::symlink_metadata(&docs_dir)
        .is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
        && fs::symlink_metadata(&dest_dir).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink());
    if !dirs_ok {
        eprintln!("loom-eval-workspace: record: .docs/evaluations is missing or a link");
        return 2;
    }
    let dest = dest_dir.join(&dest_name);
    let art_file = repo_top.join(art_rel);
    if !fs::symlink_metadata(&art_file).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink()) {
        eprintln!("loom-eval-workspace: record: checkout artifact is missing or a link: {art_rel}");
        return 2;
    }

    let is_adr = art_rel.starts_with(".docs/ADR/") || art_rel.starts_with(".docs/adr/");
    let target = match (rtype, verdict) {
        ("code", "PASS") => "Ready to Publish",
        ("code", "FAIL") => "In Progress",
        (_, "FAIL") => "Draft",
        _ if is_adr => "Accepted",
        _ => "Approved",
    };
    let src_status = match rtype {
        "code" => "Implemented",
        "research" => "Research Review",
        _ => "Plan Review",
    };

    let head_sha = mval["head_sha"].as_str().unwrap_or("");
    let (_, head_art_bytes, _) =
        run_git_iso_raw(&repo_top, &["show", &format!("{head_sha}:{art_rel}")]);
    let Ok(checkout_bytes) = fs::read(&art_file) else {
        return 2;
    };
    if status_norm_bytes(&checkout_bytes) != status_norm_bytes(&head_art_bytes) {
        eprintln!(
            "loom-eval-workspace: record: checkout artifact does not match the reviewed head"
        );
        return 2;
    }
    let head_art_text = String::from_utf8_lossy(&head_art_bytes);
    if status_line_of(&head_art_text) != src_status {
        eprintln!("loom-eval-workspace: record: reviewed artifact status is not '{src_status}'");
        return 2;
    }
    let checkout_text = String::from_utf8_lossy(&checkout_bytes);
    let mut cur = status_line_of(&checkout_text);
    if cur != src_status && cur != target {
        eprintln!("loom-eval-workspace: record: illegal transition from '{cur}' to '{target}'");
        return 2;
    }

    let report_md = render_report(&vval, &evmode);
    if fs::symlink_metadata(&dest).is_ok() {
        if !regular_external(&dest) {
            eprintln!("loom-eval-workspace: record: destination is not a regular single-link file");
            return 2;
        }
        let existing_bytes = fs::read(&dest).unwrap_or_default();
        if existing_bytes != report_md.as_bytes() {
            let can_replace = !prior_rel.is_empty()
                && prior_rel == dest_rel
                && sha256_file(&dest).ok().as_deref() == Some(prior_sha);
            if !can_replace {
                eprintln!(
                    "loom-eval-workspace: record: a different report already exists at {dest_rel}"
                );
                return 2;
            }
        }
    }
    if fs::read(&dest).ok().as_deref() != Some(report_md.as_bytes()) {
        let tmp = dest_dir.join(format!(".eval-report.{}", std::process::id()));
        if OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .and_then(|mut f| f.write_all(report_md.as_bytes()))
            .is_err()
        {
            let _ = fs::remove_file(&tmp);
            eprintln!("loom-eval-workspace: record: cannot create temporary file");
            return 4;
        }
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o644));
        if fs::rename(&tmp, &dest).is_err() {
            let _ = fs::remove_file(&tmp);
            return 4;
        }
    }

    let mut result_str = "recorded".to_string();
    if cur != target {
        if !claimed.is_empty() && verdict == "PASS" {
            result_str = "gate-held".to_string();
        } else {
            match bootstrap_eligible(&repo_top, &common, art_rel, &bphase) {
                Err(c) => return c,
                Ok(false) => result_str = "state-held".to_string(),
                Ok(true) => {
                    let is_adr23 = art_rel.strip_prefix(".docs/").is_some_and(|rest| {
                        let rest_low = rest.to_ascii_lowercase();
                        rest_low.starts_with("adr/0023-")
                    });
                    if verdict == "PASS" && target == "Accepted" && is_adr23 {
                        result_str = "ratification-held".to_string();
                    } else {
                        if let Err(c) = set_status_atomic(&art_file, target, &mut guard) {
                            return c;
                        }
                        cur = target.to_string();
                    }
                }
            }
        }
    }

    let rep_sha = sha256_file(&dest).unwrap_or_default();
    let mut res_obj = Map::new();
    res_obj.insert("status".to_string(), json!(result_str));
    res_obj.insert("run_id".to_string(), mval["run_id"].clone());
    res_obj.insert("verdict".to_string(), json!(verdict));
    res_obj.insert("report_path".to_string(), json!(dest_rel));
    res_obj.insert("report_sha256".to_string(), json!(rep_sha));
    res_obj.insert("artifact_status".to_string(), json!(cur));
    if !claimed.is_empty() {
        res_obj.insert("claimed_gate".to_string(), json!(claimed));
    }
    println!(
        "{}",
        canonical_json_compact(&Value::Object(res_obj)).unwrap_or_default()
    );
    0
}

fn cmd_clean(args: &[String]) -> i32 {
    let Ok((run_arg, repo_arg, _)) = parse_run_args(args, false) else {
        return 1;
    };
    let repo = init_repo(Some(&repo_arg));
    let run = match resolve_run(&run_arg, &repo) {
        Ok(r) => r,
        Err(c) => return c,
    };
    if matches!(
        run.to_string_lossy().as_ref(),
        "/" | "/tmp" | "/private/tmp"
    ) {
        eprintln!("loom-eval-workspace: refusing to clean a system directory");
        return 2;
    }
    if repo.repo_ok {
        let overlap_top = repo.repo_top.as_ref().is_some_and(|t| overlaps(&run, t));
        let overlap_com = repo.common.as_ref().is_some_and(|c| overlaps(&run, c));
        if overlap_top || overlap_com {
            eprintln!(
                "loom-eval-workspace: refusing to clean a path overlapping the managed repository"
            );
            return 2;
        }
    }
    let mpath = run.join("manifest.json");
    if !fs::symlink_metadata(&mpath).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink()) {
        eprintln!("loom-eval-workspace: not a recognized run: manifest.json missing");
        return 2;
    }
    let Some(mval) = fs::read_to_string(&mpath)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
    else {
        eprintln!("loom-eval-workspace: not a recognized run: malformed manifest");
        return 2;
    };
    let mut serrs = Vec::new();
    validate_manifest_schema(&mval, &mut serrs);
    if !serrs.is_empty() {
        eprintln!(
            "loom-eval-workspace: not a recognized run: manifest rejected ({})",
            serrs[0]
        );
        return 2;
    }
    if mval["run_id"].as_str() != run.file_name().and_then(|s| s.to_str()) {
        eprintln!("loom-eval-workspace: not a recognized run: run_id does not match the directory");
        return 2;
    }
    if let Ok(entries) = fs::read_dir(&run) {
        for ent in entries.flatten() {
            if let Some(name) = ent.file_name().to_str()
                && !matches!(
                    name,
                    "manifest.json"
                        | "source"
                        | "inputs"
                        | "output"
                        | "scratch"
                        | "reruns"
                        | "diff.patch"
                        | "revision.patch"
                )
            {
                eprintln!("loom-eval-workspace: not a recognized run: unexpected entry {name}");
                return 2;
            }
        }
    }

    let mut links_special = Vec::new();
    let mut hardlinks = Vec::new();
    let mut bad_names = false;
    let mut writable_imm = Vec::new();
    check_layout_safety(
        &run,
        false,
        &mut links_special,
        &mut hardlinks,
        &mut bad_names,
        &mut writable_imm,
    );
    if !links_special.is_empty() || !hardlinks.is_empty() {
        eprintln!("loom-eval-workspace: refusing to clean: links or special files present");
        return 2;
    }

    make_tree_writable(&run);
    if fs::remove_dir_all(&run).is_err() {
        return 1;
    }
    println!("removed {}", run.display());
    0
}

fn usage() -> i32 {
    eprintln!(
        "usage: loom-eval-workspace prepare --type <plan|research|code> --head <sha> --artifact <path>..."
    );
    eprintln!(
        "                                   [--authority <path>]... [--rubric <path>]... [--evidence-sha <sha>]"
    );
    eprintln!(
        "                                   [--prior-verdict <path> --prior-sha <sha>] [--captures <index.json>]"
    );
    eprintln!(
        "                                   [--base <sha> --gate-evidence <file> (--review-run <dir> | --docs-only | --profile-light)"
    );
    eprintln!(
        "                                    --gate-arg <arg>... --gate-env <NAME=VALUE>... [--tool-version <name>=<ver>]..."
    );
    eprintln!("                                    [--dependency <path>]...]");
    eprintln!("                                   [--run-id <id>] [--out <dir>] [--repo <path>]");
    eprintln!("       loom-eval-workspace verify     <run-dir|run-id> [--repo <path>]");
    eprintln!("       loom-eval-workspace gate-rerun <run-dir|run-id> [--repo <path>]");
    eprintln!(
        "       loom-eval-workspace record     <run-dir|run-id> [--repo <path>] [--claimed-gate <gate>] [--bootstrap-phase <phase>]"
    );
    eprintln!("       loom-eval-workspace status     <run-dir|run-id> [--json] [--repo <path>]");
    eprintln!("       loom-eval-workspace clean      <run-dir|run-id> [--repo <path>]");
    1
}

pub fn main(args: &[String]) -> i32 {
    if args.is_empty() {
        return usage();
    }
    let sub = args[0].as_str();
    let rest = &args[1..];
    match sub {
        "prepare" => cmd_prepare(rest),
        "verify" => cmd_verify(rest),
        "gate-rerun" => cmd_gate_rerun(rest),
        "record" => cmd_record(rest),
        "status" => cmd_status(rest),
        "clean" => cmd_clean(rest),
        "-h" | "--help" | "help" => usage(),
        other => {
            eprintln!("loom-eval-workspace: unknown subcommand: {other}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_rel_and_exclude_reason_cover_policy_boundaries() {
        assert!(safe_rel(".docs/spec/00-overview.md"));
        assert!(!safe_rel("/abs"));
        assert!(!safe_rel("../up"));
        assert!(!safe_rel("a/.git/config"));
        assert!(!safe_rel("a//b"));
        assert!(!safe_rel("a\\b"));
        assert_eq!(exclude_reason(".env.local"), Some("credentials"));
        assert_eq!(exclude_reason(".claude/s.json"), Some("session-store"));
        assert_eq!(
            exclude_reason(".docs/status/progress.md"),
            Some("status-history")
        );
        assert_eq!(
            exclude_reason(".docs/evaluations/x.md"),
            Some("prior-evaluation")
        );
        assert_eq!(exclude_reason("src/main.rs"), None);
    }

    #[test]
    fn schema_validators_emit_json_pointer_errors() {
        let mut errs = Vec::new();
        let bad_manifest = json!({
            "protocol": "loom-eval-workspace/v1",
            "run_id": "run1",
            "evaluation_type": "code",
            "created_at": "2026-01-01T00:00:00Z",
            "head_sha": "0000000000000000000000000000000000000000",
            "head_tree": "0000000000000000000000000000000000000000",
            "base_sha": "0000000000000000000000000000000000000000",
            "diff_sha256": "0000000000000000000000000000000000000000000000000000000000000000",
            "files": [],
            "exclusions": [],
            "source_export": {"path": "source", "sha256": "0000000000000000000000000000000000000000000000000000000000000000", "file_count": 0},
            "review": {"status": "assembled", "run_id": "INVALID", "findings_sha256": "0000000000000000000000000000000000000000000000000000000000000000"},
            "gate": {"argv": ["true"], "env": {"PATH": "/bin"}, "command_env_sha256": "0000000000000000000000000000000000000000000000000000000000000000", "tools": [], "dependencies": []},
            "manifest_sha256": "0000000000000000000000000000000000000000000000000000000000000000"
        });
        validate_manifest_schema(&bad_manifest, &mut errs);
        assert!(errs.iter().any(|e| e.contains("manifest: /review/run_id")));
    }
}
