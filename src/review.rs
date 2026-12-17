use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::util::{
    CmdResult, canonical_json_compact, canonical_json_sha256, plugin_root_dir, sha256_bytes,
    sha256_file,
};

const PROTOCOL: &str = "loom-local-review/v1";
const HELPER_VERSION: &str = "loom-review/1";
const DEFAULT_PROFILE: &str = "claude:sonnet";
const REQUIRED_FINDERS: [&str; 3] = [
    "review-correctness/v1",
    "review-tests/v1",
    "review-security/v1",
];

fn pinned_sha(finder_id: &str) -> Option<&'static str> {
    match finder_id {
        "review-correctness/v1" => {
            Some("524d7b3463fd69e4d3a961900efbc50d89244b160acba32058acf3e53ddde1b2")
        }
        "review-tests/v1" => {
            Some("7441d3158be344c3e3c9b40f00aaf27d0d74b8cdbd18e9458d0a74cafec80d1f")
        }
        "review-security/v1" => {
            Some("54a35936e12ca17a790929b5057abac97c7c0ca4463baf4ce8ff9703f7ee1809")
        }
        _ => None,
    }
}

fn finder_file(finder_id: &str) -> String {
    format!("{}.json", finder_id.replace('/', "__"))
}

fn prompt_asset(plugin_root: &Path, finder_id: &str) -> Option<PathBuf> {
    let (prefix, ver) = finder_id.split_once('/')?;
    Some(
        plugin_root
            .join("finders")
            .join(format!("{prefix}-{ver}.md")),
    )
}

fn run_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9._-]{0,63}$").expect("valid run_id regex"))
}

fn slice_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]*$").expect("valid slice regex"))
}

fn full_sha_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^([0-9a-f]{40}|[0-9a-f]{64})$").expect("valid sha regex"))
}

fn sha256_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[0-9a-f]{64}$").expect("valid sha256 regex"))
}

fn utc_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$")
            .expect("valid utc regex")
    })
}

fn finding_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Z]{2,5}-[0-9]+$").expect("valid finding id regex"))
}

fn mode6_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[0-7]{6}$").expect("valid mode6 regex"))
}

fn ws_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s+").expect("valid ws regex"))
}

struct ReviewGuard {
    work: PathBuf,
    build: Option<PathBuf>,
    root_created: Option<PathBuf>,
}

impl ReviewGuard {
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
            let candidate = base_path.join(format!("loom-review.{pid}.{now_ns}.{n}"));
            if fs::create_dir(&candidate).is_ok() {
                fs::create_dir(candidate.join("wt"))
                    .map_err(|e| format!("cannot create work tree dir: {e}"))?;
                return Ok(Self {
                    work: candidate,
                    build: None,
                    root_created: None,
                });
            }
        }
        Err("cannot create temp dir".to_string())
    }
}

impl Drop for ReviewGuard {
    fn drop(&mut self) {
        if let Some(build) = &self.build
            && build.is_dir()
        {
            make_tree_writable(build);
            let _ = fs::remove_dir_all(build);
        }
        if let Some(root) = &self.root_created {
            let _ = fs::remove_dir(root);
        }
        if self.work.is_dir() {
            let _ = fs::remove_dir_all(&self.work);
        }
    }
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
        let entries = fs::read_dir(path)
            .map_err(|e| format!("readdir failed for {}: {e}", path.display()))?;
        for ent in entries.flatten() {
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

fn gg_stdin_raw(common: &Path, args: &[&str], input: &[u8]) -> CmdResult {
    let Ok(mut child) = isolated_git_cmd()
        .arg(format!("--git-dir={}", common.display()))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    else {
        return CmdResult {
            code: 127,
            stdout: String::new(),
            stderr: "failed to spawn git".to_string(),
        };
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input);
    }
    match child.wait_with_output() {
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

struct RepoPaths {
    repo_top: PathBuf,
    common: PathBuf,
}

fn resolve_repo(path: &Path) -> Option<RepoPaths> {
    let d = fs::canonicalize(path).ok()?;
    let top = run_git_iso(&d, &["rev-parse", "--show-toplevel"]);
    if top.code != 0 || top.stdout.is_empty() {
        return None;
    }
    let common = run_git_iso(
        &d,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    );
    if common.code != 0 || common.stdout.is_empty() {
        return None;
    }
    let repo_top = fs::canonicalize(&top.stdout).ok()?;
    let common_path = fs::canonicalize(&common.stdout).ok()?;
    Some(RepoPaths {
        repo_top,
        common: common_path,
    })
}

fn init_repo(repo_arg: Option<&str>, required: bool) -> Result<Option<RepoPaths>, i32> {
    let target = repo_arg.filter(|s| !s.is_empty()).unwrap_or(".");
    if let Some(rp) = resolve_repo(Path::new(target)) {
        Ok(Some(rp))
    } else if required {
        eprintln!("loom-review: not a git repository: {target}");
        Err(1)
    } else {
        Ok(None)
    }
}

fn resolve_run(arg: &str, repo_given: bool, common: &mut Option<PathBuf>) -> Result<PathBuf, i32> {
    if arg.contains('/') {
        let p = Path::new(arg);
        let Ok(meta) = fs::symlink_metadata(p) else {
            eprintln!("loom-review: run directory not found: {arg}");
            return Err(1);
        };
        if meta.file_type().is_symlink() {
            eprintln!("loom-review: run directory is a symlink: {arg}");
            return Err(1);
        }
        if !meta.is_dir() {
            eprintln!("loom-review: run directory not found: {arg}");
            return Err(1);
        }
        let phys = fs::canonicalize(p).map_err(|_| {
            eprintln!("loom-review: run directory not found: {arg}");
            1
        })?;
        if !repo_given && let Some(idx) = phys.to_string_lossy().rfind("/loom/review/") {
            *common = Some(PathBuf::from(&phys.to_string_lossy()[..idx]));
        }
        Ok(phys)
    } else {
        let Some(c) = common.as_ref() else {
            eprintln!("loom-review: run id needs a git repository (use --repo)");
            return Err(1);
        };
        let target = c.join("loom/review").join(arg);
        let Ok(meta) = fs::symlink_metadata(&target) else {
            eprintln!("loom-review: run not found: {arg}");
            return Err(1);
        };
        if meta.file_type().is_symlink() {
            eprintln!("loom-review: run directory is a symlink: {arg}");
            return Err(1);
        }
        if !meta.is_dir() {
            eprintln!("loom-review: run not found: {arg}");
            return Err(1);
        }
        fs::canonicalize(&target).map_err(|_| {
            eprintln!("loom-review: run not found: {arg}");
            1
        })
    }
}

fn split_nul_fields(bytes: &[u8]) -> Vec<String> {
    let mut items = Vec::new();
    let mut start = 0;
    for (idx, b) in bytes.iter().enumerate() {
        if *b == 0 {
            items.push(String::from_utf8_lossy(&bytes[start..idx]).to_string());
            start = idx + 1;
        }
    }
    items
}

fn build_inventory(common: &Path, work_wt: &Path, base: &str, head: &str) -> Result<Value, String> {
    let (raw_code, raw_bytes, _) = gdiff_raw(common, work_wt, &["--raw", "-z", base, head]);
    if raw_code != 0 {
        return Err("diff --raw failed".to_string());
    }
    let raw_toks = split_nul_fields(&raw_bytes);
    struct RawEntry {
        letter: String,
        om: String,
        nm: String,
        path: String,
        old_path: String,
    }
    let mut raw_entries = Vec::new();
    let mut idx = 0;
    while idx < raw_toks.len() {
        let meta = &raw_toks[idx];
        idx += 1;
        if meta.is_empty() {
            continue;
        }
        let cols: Vec<&str> = meta.split_whitespace().collect();
        if cols.len() < 5 {
            continue;
        }
        let om = cols[0].strip_prefix(':').unwrap_or(cols[0]).to_string();
        let nm = cols[1].to_string();
        let status_full = cols[4];
        let letter = status_full.chars().next().unwrap_or('M').to_string();
        let p1 = raw_toks.get(idx).cloned().unwrap_or_default();
        idx += 1;
        let (path, p2) = if status_full.starts_with('R') || status_full.starts_with('C') {
            let p2 = raw_toks.get(idx).cloned().unwrap_or_default();
            idx += 1;
            (p2.clone(), p2)
        } else {
            (p1.clone(), String::new())
        };
        if om == "160000" || nm == "160000" {
            return Err(format!("submodule/gitlink in diff: {path}"));
        }
        if p1.contains('\t') || p1.contains('\n') || p2.contains('\t') || p2.contains('\n') {
            return Err("unsupported path character in diff".to_string());
        }
        raw_entries.push(RawEntry {
            letter,
            om,
            nm,
            path,
            old_path: p1,
        });
    }

    let (num_code, num_bytes, _) = gdiff_raw(common, work_wt, &["--numstat", "-z", base, head]);
    if num_code != 0 {
        return Err("diff --numstat failed".to_string());
    }
    let num_toks = split_nul_fields(&num_bytes);
    let mut num_map: HashMap<String, (String, String)> = HashMap::new();
    let mut ni = 0;
    while ni < num_toks.len() {
        let tok = &num_toks[ni];
        ni += 1;
        if tok.is_empty() {
            continue;
        }
        let parts: Vec<&str> = tok.splitn(3, '\t').collect();
        if parts.len() < 2 {
            continue;
        }
        let adds = parts[0].to_string();
        let dels = parts[1].to_string();
        let path = if parts.len() == 3 && !parts[2].is_empty() {
            parts[2].to_string()
        } else {
            ni += 1; // skip p1
            let p2 = num_toks.get(ni).cloned().unwrap_or_default();
            ni += 1;
            p2
        };
        num_map.insert(path, (adds, dels));
    }

    let (u0_code, u0_bytes, _) = gdiff_raw(common, work_wt, &["-U0", base, head]);
    if u0_code != 0 {
        return Err("diff -U0 failed".to_string());
    }
    let u0_text = String::from_utf8_lossy(&u0_bytes);
    let mut hunks: Vec<(String, String, i64, i64)> = Vec::new();
    let mut inh = false;
    let mut oldp = String::new();
    let mut newp = String::new();
    for line in u0_text.lines() {
        if line.starts_with("diff --git ") {
            inh = true;
            oldp.clear();
            newp.clear();
            continue;
        }
        if inh && let Some(rest) = line.strip_prefix("--- ") {
            let p = rest.strip_suffix('\t').unwrap_or(rest);
            if p == "/dev/null" {
                oldp.clear();
            } else {
                oldp = p.strip_prefix("a/").unwrap_or(p).to_string();
            }
            continue;
        }
        if inh && let Some(rest) = line.strip_prefix("+++ ") {
            let p = rest.strip_suffix('\t').unwrap_or(rest);
            if p == "/dev/null" {
                newp.clear();
            } else {
                newp = p.strip_prefix("b/").unwrap_or(p).to_string();
            }
            continue;
        }
        if line.starts_with("@@ ") {
            inh = false;
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() < 3 {
                continue;
            }
            let parse_range = |spec: &str| -> (i64, i64) {
                let body = spec.get(1..).unwrap_or("");
                let mut sp = body.splitn(2, ',');
                let start = sp.next().unwrap_or("0").parse::<i64>().unwrap_or(0);
                let count = match sp.next() {
                    None | Some("") => 1,
                    Some(c) => c.parse::<i64>().unwrap_or(0),
                };
                (start, count)
            };
            let (os, oc) = parse_range(fields[1]);
            let (ns, nc) = parse_range(fields[2]);
            let key = if !newp.is_empty() {
                newp.clone()
            } else {
                oldp.clone()
            };
            if nc > 0 {
                hunks.push(("new".to_string(), key.clone(), ns, ns + nc - 1));
            }
            if oc > 0 {
                hunks.push(("old".to_string(), key, os, os + oc - 1));
            }
        }
    }

    raw_entries.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
    let mut files_json = Vec::with_capacity(raw_entries.len());
    for entry in raw_entries {
        let num = num_map.get(&entry.path);
        let bin = num.is_some_and(|(a, _)| a == "-");
        let side = if entry.letter == "D" { "old" } else { "new" };
        let added_val = if bin {
            Value::Null
        } else {
            let n = num.and_then(|(a, _)| a.parse::<i64>().ok()).unwrap_or(0);
            json!(n)
        };
        let deleted_val = if bin {
            Value::Null
        } else {
            let n = num.and_then(|(_, d)| d.parse::<i64>().ok()).unwrap_or(0);
            json!(n)
        };
        let ranges_val = if bin {
            json!([])
        } else {
            let r: Vec<Value> = hunks
                .iter()
                .filter(|(hs, hp, _, _)| hp == &entry.path && hs == side)
                .map(|(hs, _, st, en)| json!({"side": hs, "start": st, "end": en}))
                .collect();
            Value::Array(r)
        };
        let mut obj = Map::new();
        obj.insert("path".to_string(), json!(entry.path));
        obj.insert("status".to_string(), json!(entry.letter));
        obj.insert("binary".to_string(), json!(bin));
        obj.insert("old_mode".to_string(), json!(entry.om));
        obj.insert("new_mode".to_string(), json!(entry.nm));
        obj.insert("added".to_string(), added_val);
        obj.insert("deleted".to_string(), deleted_val);
        obj.insert("ranges".to_string(), ranges_val);
        if entry.letter == "R" || entry.letter == "C" {
            obj.insert("old_path".to_string(), json!(entry.old_path));
        }
        files_json.push(Value::Object(obj));
    }

    Ok(Value::Array(files_json))
}

fn tree_listing(common: &Path, commit_or_tree: &str) -> Vec<String> {
    let (code, bytes, _) = gg_raw(common, &["ls-tree", "-r", "-z", commit_or_tree]);
    if code != 0 {
        return Vec::new();
    }
    let mut rows = Vec::new();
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
        rows.push(format!("{path}\t{mode}\t{oid}"));
    }
    rows.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    rows
}

fn hash_paths_batch(
    common: &Path,
    base_dir: &Path,
    rels: &[String],
) -> Result<Vec<String>, String> {
    if rels.is_empty() {
        return Ok(Vec::new());
    }
    let mut input = Vec::new();
    for rel in rels {
        input.extend_from_slice(rel.as_bytes());
        input.push(b'\n');
    }
    let Ok(mut child) = isolated_git_cmd()
        .arg(format!("--git-dir={}", common.display()))
        .args(["hash-object", "--no-filters", "--stdin-paths"])
        .current_dir(base_dir)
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

fn walk_fs_listing_collect(
    root: &Path,
    cur: &Path,
    exec_files: &mut Vec<String>,
    norm_files: &mut Vec<String>,
    links: &mut Vec<(String, PathBuf)>,
    others: &mut Vec<String>,
) -> Result<(), String> {
    let entries = fs::read_dir(cur).map_err(|e| format!("readdir failed: {e}"))?;
    for ent in entries.flatten() {
        let p = ent.path();
        let meta = fs::symlink_metadata(&p).map_err(|e| format!("stat failed: {e}"))?;
        let rel = p
            .strip_prefix(root)
            .map_err(|e| format!("strip_prefix failed: {e}"))?
            .to_string_lossy()
            .to_string();
        if meta.file_type().is_symlink() {
            links.push((rel, p));
        } else if meta.is_dir() {
            walk_fs_listing_collect(root, &p, exec_files, norm_files, links, others)?;
        } else if meta.is_file() {
            if meta.permissions().mode() & 0o100 != 0 {
                exec_files.push(rel);
            } else {
                norm_files.push(rel);
            }
        } else {
            others.push(rel);
        }
    }
    Ok(())
}

fn fs_listing(common: &Path, dir: &Path) -> Result<Vec<String>, String> {
    let mut exec_files = Vec::new();
    let mut norm_files = Vec::new();
    let mut links = Vec::new();
    let mut others = Vec::new();
    walk_fs_listing_collect(
        dir,
        dir,
        &mut exec_files,
        &mut norm_files,
        &mut links,
        &mut others,
    )?;

    let mut rows = Vec::new();
    let xo = hash_paths_batch(common, dir, &exec_files)?;
    for (p, oid) in exec_files.iter().zip(xo.iter()) {
        rows.push(format!("{p}\t100755\t{oid}"));
    }
    let no = hash_paths_batch(common, dir, &norm_files)?;
    for (p, oid) in norm_files.iter().zip(no.iter()) {
        rows.push(format!("{p}\t100644\t{oid}"));
    }
    for (rel, full) in links {
        let target = fs::read_link(&full).map_err(|e| format!("readlink failed: {e}"))?;
        let res = gg_stdin_raw(
            common,
            &["hash-object", "--stdin"],
            target.as_os_str().as_bytes(),
        );
        if res.code != 0 {
            return Err("hash-object symlink failed".to_string());
        }
        rows.push(format!("{rel}\t120000\t{}", res.stdout));
    }
    for rel in others {
        rows.push(format!("{rel}\t?\t?"));
    }
    rows.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    Ok(rows)
}

fn listing_hash(rows: &[String]) -> String {
    let mut buf = Vec::new();
    for r in rows {
        let replaced = r.replace('\t', "\0");
        buf.extend_from_slice(replaced.as_bytes());
        buf.push(b'\n');
    }
    sha256_bytes(&buf)
}

fn results_digest(run: &Path) -> String {
    let results_dir = run.join("results");
    let mut hashes = Vec::new();
    if results_dir.is_dir()
        && let Ok(entries) = fs::read_dir(&results_dir)
    {
        for ent in entries.flatten() {
            let p = ent.path();
            if let Ok(m) = fs::symlink_metadata(&p)
                && !m.file_type().is_symlink()
                && m.is_file()
                && let Ok(h) = sha256_file(&p)
            {
                hashes.push(h);
            }
        }
    }
    hashes.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    let mut concat = String::new();
    for h in hashes {
        concat.push_str(&h);
        concat.push('\n');
    }
    sha256_bytes(concat.as_bytes())
}

fn is_non_empty_str(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::String(s)) if !s.is_empty())
}

fn is_sha(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::String(s)) if full_sha_re().is_match(s))
}

fn is_s256(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::String(s)) if sha256_re().is_match(s))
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

fn check_keyset(obj: &Map<String, Value>, req: &[&str], opt: &[&str], errs: &mut Vec<String>) {
    for k in obj.keys() {
        if !req.contains(&k.as_str()) && !opt.contains(&k.as_str()) {
            errs.push(format!("unexpected key {k}"));
        }
    }
    for r in req {
        if !obj.contains_key(*r) {
            errs.push(format!("missing key {r}"));
        }
    }
}

fn validate_manifest_json(val: &Value) -> Vec<String> {
    let mut errs = Vec::new();
    let Some(obj) = val.as_object() else {
        errs.push("not an object".to_string());
        return errs;
    };
    check_keyset(
        obj,
        &[
            "protocol",
            "run_id",
            "slice",
            "loom_version",
            "helper_version",
            "base_sha",
            "head_sha",
            "head_tree",
            "diff_sha256",
            "files",
            "inputs",
            "finders",
            "source_export",
            "created_at",
            "manifest_sha256",
        ],
        &[],
        &mut errs,
    );
    if obj.get("protocol").and_then(|v| v.as_str()) != Some(PROTOCOL) {
        errs.push("protocol".to_string());
    }
    if !matches!(obj.get("run_id").and_then(|v| v.as_str()), Some(s) if run_id_re().is_match(s)) {
        errs.push("run_id".to_string());
    }
    if !is_non_empty_str(obj.get("slice"))
        || !is_non_empty_str(obj.get("loom_version"))
        || !is_non_empty_str(obj.get("helper_version"))
    {
        errs.push("slice/version fields".to_string());
    }
    if !is_sha(obj.get("base_sha")) || !is_sha(obj.get("head_sha")) || !is_sha(obj.get("head_tree"))
    {
        errs.push("sha fields".to_string());
    }
    if !is_s256(obj.get("diff_sha256")) || !is_s256(obj.get("manifest_sha256")) {
        errs.push("sha256 fields".to_string());
    }
    if !matches!(obj.get("created_at").and_then(|v| v.as_str()), Some(s) if utc_re().is_match(s)) {
        errs.push("created_at".to_string());
    }

    if let Some(Value::Array(files)) = obj.get("files") {
        for fval in files {
            let Some(fo) = fval.as_object() else {
                errs.push("not an object".to_string());
                continue;
            };
            check_keyset(
                fo,
                &[
                    "path", "status", "binary", "old_mode", "new_mode", "added", "deleted",
                    "ranges",
                ],
                &["old_path"],
                &mut errs,
            );
            if !is_non_empty_str(fo.get("path")) {
                errs.push("file path".to_string());
            }
            let status = fo.get("status").and_then(|v| v.as_str()).unwrap_or("");
            if !matches!(status, "A" | "M" | "D" | "R" | "C" | "T") {
                errs.push("file status".to_string());
            }
            let is_bin = fo.get("binary").and_then(|v| v.as_bool());
            if is_bin.is_none() {
                errs.push("file binary".to_string());
            }
            let om_ok = matches!(fo.get("old_mode").and_then(|v| v.as_str()), Some(s) if mode6_re().is_match(s));
            let nm_ok = matches!(fo.get("new_mode").and_then(|v| v.as_str()), Some(s) if mode6_re().is_match(s));
            if !om_ok || !nm_ok {
                errs.push("file mode".to_string());
            }
            if matches!(status, "R" | "C") && !is_non_empty_str(fo.get("old_path")) {
                errs.push("old_path required for R/C".to_string());
            }
            if is_bin == Some(true) {
                let empty_ranges =
                    matches!(fo.get("ranges"), Some(Value::Array(a)) if a.is_empty());
                if fo.get("added") != Some(&Value::Null)
                    || fo.get("deleted") != Some(&Value::Null)
                    || !empty_ranges
                {
                    errs.push("binary file counts/ranges".to_string());
                }
            } else {
                let add_ok = fo
                    .get("added")
                    .and_then(as_json_i64)
                    .is_some_and(|n| n >= 0);
                let del_ok = fo
                    .get("deleted")
                    .and_then(as_json_i64)
                    .is_some_and(|n| n >= 0);
                if !add_ok || !del_ok {
                    errs.push("file counts".to_string());
                }
            }
            if let Some(Value::Array(ranges)) = fo.get("ranges") {
                let expected_side = if status == "D" { "old" } else { "new" };
                for rval in ranges {
                    let Some(ro) = rval.as_object() else {
                        errs.push("not an object".to_string());
                        continue;
                    };
                    check_keyset(ro, &["side", "start", "end"], &[], &mut errs);
                    if ro.get("side").and_then(|v| v.as_str()) != Some(expected_side) {
                        errs.push("range side".to_string());
                    }
                    let start = ro.get("start").and_then(as_json_i64);
                    let end = ro.get("end").and_then(as_json_i64);
                    if !(start.is_some_and(|s| s >= 0)
                        && end.is_some()
                        && end.unwrap_or(-1) >= start.unwrap_or(0))
                    {
                        errs.push("range bounds".to_string());
                    }
                }
            } else {
                errs.push("file ranges".to_string());
            }
        }
    } else {
        errs.push("files".to_string());
    }

    if let Some(Value::Array(inputs)) = obj.get("inputs") {
        for iv in inputs {
            let Some(io) = iv.as_object() else {
                errs.push("not an object".to_string());
                continue;
            };
            check_keyset(io, &["kind", "path", "sha256"], &[], &mut errs);
            if !matches!(
                io.get("kind").and_then(|v| v.as_str()),
                Some("plan" | "spec" | "adr" | "gate-evidence")
            ) {
                errs.push("input kind".to_string());
            }
            if !is_non_empty_str(io.get("path")) {
                errs.push("input path".to_string());
            }
            if !is_s256(io.get("sha256")) {
                errs.push("input sha256".to_string());
            }
        }
    } else {
        errs.push("inputs".to_string());
    }

    if let Some(Value::Array(finders)) = obj.get("finders") {
        if finders.len() < 3 {
            errs.push("finders minItems".to_string());
        }
        for fv in finders {
            let Some(fo) = fv.as_object() else {
                errs.push("not an object".to_string());
                continue;
            };
            check_keyset(
                fo,
                &["id", "prompt", "output", "adapter", "model_profile"],
                &[],
                &mut errs,
            );
            if !is_non_empty_str(fo.get("id")) {
                errs.push("finder id".to_string());
            }
            if !is_non_empty_str(fo.get("output"))
                || !is_non_empty_str(fo.get("adapter"))
                || !is_non_empty_str(fo.get("model_profile"))
            {
                errs.push("finder fields".to_string());
            }
            if let Some(po) = fo.get("prompt").and_then(|v| v.as_object()) {
                check_keyset(po, &["protocol", "version", "sha256"], &[], &mut errs);
                if !is_non_empty_str(po.get("protocol")) {
                    errs.push("prompt protocol".to_string());
                }
                if po.get("version").and_then(|v| v.as_str()) != Some("v1") {
                    errs.push("unknown prompt version".to_string());
                }
                if !is_s256(po.get("sha256")) {
                    errs.push("prompt sha256".to_string());
                }
            } else {
                errs.push("not an object".to_string());
            }
        }
    } else {
        errs.push("finders".to_string());
    }

    if let Some(se) = obj.get("source_export").and_then(|v| v.as_object()) {
        check_keyset(se, &["path", "sha256", "file_count"], &[], &mut errs);
        if !is_non_empty_str(se.get("path")) {
            errs.push("source path".to_string());
        }
        if !is_s256(se.get("sha256")) {
            errs.push("source sha256".to_string());
        }
        if !se
            .get("file_count")
            .and_then(as_json_i64)
            .is_some_and(|n| n >= 0)
        {
            errs.push("source file_count".to_string());
        }
    } else {
        errs.push("not an object".to_string());
    }

    errs
}

struct ResultCheck {
    state: String,
    reasons: Vec<String>,
    ids: Vec<String>,
}

fn validate_result_json(manifest: &Value, fid: &str, result: &Value) -> ResultCheck {
    let mut s = Vec::new();
    if let Some(ro) = result.as_object() {
        check_keyset(
            ro,
            &[
                "protocol",
                "run_id",
                "manifest_sha256",
                "finder",
                "base_sha",
                "head_sha",
                "diff_sha256",
                "status",
                "findings",
                "provenance",
            ],
            &[],
            &mut s,
        );
        let proto = ro.get("protocol").and_then(|v| v.as_str());
        if proto != Some(PROTOCOL) {
            let pdisp = match ro.get("protocol") {
                Some(Value::String(st)) => st.clone(),
                Some(v) => v.to_string(),
                None => "null".to_string(),
            };
            s.push(format!("unknown protocol {pdisp}"));
        }
        if !matches!(ro.get("run_id").and_then(|v| v.as_str()), Some(st) if run_id_re().is_match(st))
        {
            s.push("run_id".to_string());
        }
        if !is_s256(ro.get("manifest_sha256")) || !is_s256(ro.get("diff_sha256")) {
            s.push("sha256 fields".to_string());
        }
        if !is_sha(ro.get("base_sha")) || !is_sha(ro.get("head_sha")) {
            s.push("sha fields".to_string());
        }
        if !matches!(
            ro.get("status").and_then(|v| v.as_str()),
            Some("ran-with-findings" | "ran-clean" | "failed")
        ) {
            s.push("status".to_string());
        }
        if let Some(fo) = ro.get("finder").and_then(|v| v.as_object()) {
            check_keyset(fo, &["id", "prompt_version", "prompt_sha256"], &[], &mut s);
            if !is_non_empty_str(fo.get("id"))
                || !is_non_empty_str(fo.get("prompt_version"))
                || !is_s256(fo.get("prompt_sha256"))
            {
                s.push("finder fields".to_string());
            }
        } else {
            s.push("not an object".to_string());
        }
        if let Some(po) = ro.get("provenance").and_then(|v| v.as_object()) {
            check_keyset(
                po,
                &[
                    "adapter",
                    "model_profile",
                    "started_at",
                    "finished_at",
                    "truncated",
                    "exit_status",
                ],
                &[],
                &mut s,
            );
            if !is_non_empty_str(po.get("adapter"))
                || !is_non_empty_str(po.get("model_profile"))
                || !is_non_empty_str(po.get("started_at"))
                || !is_non_empty_str(po.get("finished_at"))
            {
                s.push("provenance fields".to_string());
            }
            if !matches!(po.get("truncated"), Some(Value::Bool(_))) {
                s.push("provenance truncated".to_string());
            }
            if !po.get("exit_status").is_some_and(is_json_int) {
                s.push("provenance exit_status".to_string());
            }
        } else {
            s.push("not an object".to_string());
        }
        if let Some(Value::Array(findings)) = ro.get("findings") {
            for fv in findings {
                let Some(fobj) = fv.as_object() else {
                    s.push("not an object".to_string());
                    continue;
                };
                check_keyset(
                    fobj,
                    &[
                        "id",
                        "finder",
                        "confidence",
                        "severity",
                        "file",
                        "claim",
                        "evidence",
                        "verification",
                    ],
                    &["line", "line_end"],
                    &mut s,
                );
                if !matches!(fobj.get("id").and_then(|v| v.as_str()), Some(st) if finding_id_re().is_match(st))
                {
                    s.push("finding id".to_string());
                }
                if !is_non_empty_str(fobj.get("finder")) {
                    s.push("finding finder".to_string());
                }
                let conf_ok = fobj
                    .get("confidence")
                    .and_then(|v| v.as_f64())
                    .is_some_and(|c| (0.0..=1.0).contains(&c));
                if !conf_ok {
                    s.push("finding confidence".to_string());
                }
                if !matches!(
                    fobj.get("severity").and_then(|v| v.as_str()),
                    Some("BLOCKER" | "MAJOR" | "MINOR" | "NIT")
                ) {
                    s.push("finding severity".to_string());
                }
                if !is_non_empty_str(fobj.get("file"))
                    || !is_non_empty_str(fobj.get("claim"))
                    || !is_non_empty_str(fobj.get("evidence"))
                    || !is_non_empty_str(fobj.get("verification"))
                {
                    s.push("finding text fields".to_string());
                }
                let line_ok = !fobj.contains_key("line")
                    || fobj
                        .get("line")
                        .and_then(as_json_i64)
                        .is_some_and(|l| l >= 1);
                if !line_ok {
                    s.push("finding line".to_string());
                }
                let line_end_ok = !fobj.contains_key("line_end")
                    || (fobj.contains_key("line")
                        && fobj
                            .get("line_end")
                            .and_then(as_json_i64)
                            .is_some_and(|le| {
                                fobj.get("line")
                                    .and_then(as_json_i64)
                                    .is_some_and(|l| le >= l)
                            }));
                if !line_end_ok {
                    s.push("finding line_end".to_string());
                }
            }
        } else {
            s.push("findings".to_string());
        }
    } else {
        s.push("not an object".to_string());
    }

    if !s.is_empty() {
        return ResultCheck {
            state: "invalid".to_string(),
            reasons: s,
            ids: Vec::new(),
        };
    }

    let fe = manifest["finders"]
        .as_array()
        .and_then(|a| a.iter().find(|item| item["id"].as_str() == Some(fid)));
    let mut files_idx: HashMap<&str, &Value> = HashMap::new();
    if let Some(files) = manifest["files"].as_array() {
        for f in files {
            if let Some(p) = f["path"].as_str() {
                files_idx.insert(p, f);
            }
        }
    }

    let mut inv = Vec::new();
    if result["run_id"] != manifest["run_id"] {
        inv.push("run_id mismatch".to_string());
    }
    if result["manifest_sha256"] != manifest["manifest_sha256"] {
        inv.push("manifest_sha256 mismatch".to_string());
    }
    if result["base_sha"] != manifest["base_sha"] {
        inv.push("base_sha mismatch".to_string());
    }
    if result["head_sha"] != manifest["head_sha"] {
        inv.push("head_sha mismatch".to_string());
    }
    if result["diff_sha256"] != manifest["diff_sha256"] {
        inv.push("diff_sha256 mismatch".to_string());
    }
    if result["finder"]["id"].as_str() != Some(fid) {
        inv.push("finder id mismatch".to_string());
    }
    let fe_prompt_ver = fe.map(|f| &f["prompt"]["version"]).unwrap_or(&Value::Null);
    if &result["finder"]["prompt_version"] != fe_prompt_ver {
        inv.push("unknown prompt version".to_string());
    }
    let fe_prompt_sha = fe.map(|f| &f["prompt"]["sha256"]).unwrap_or(&Value::Null);
    if &result["finder"]["prompt_sha256"] != fe_prompt_sha {
        inv.push("prompt hash mismatch".to_string());
    }
    let fe_adapter = fe.map(|f| &f["adapter"]).unwrap_or(&Value::Null);
    if &result["provenance"]["adapter"] != fe_adapter {
        inv.push("adapter mismatch".to_string());
    }
    let fe_mp = fe.map(|f| &f["model_profile"]).unwrap_or(&Value::Null);
    if &result["provenance"]["model_profile"] != fe_mp {
        inv.push("model_profile mismatch".to_string());
    }

    let status_str = result["status"].as_str().unwrap_or("");
    let findings = result["findings"]
        .as_array()
        .map(|v| v.as_slice())
        .unwrap_or(&[]);
    if status_str == "ran-clean" && !findings.is_empty() {
        inv.push("ran-clean with findings".to_string());
    }
    if status_str == "ran-with-findings" && findings.is_empty() {
        inv.push("ran-with-findings without findings".to_string());
    }
    if status_str == "failed" && !findings.is_empty() {
        inv.push("failed with findings".to_string());
    }

    let mut ids = Vec::with_capacity(findings.len());
    let mut id_counts: BTreeMap<String, usize> = BTreeMap::new();
    for f in findings {
        let f_id = f["id"].as_str().unwrap_or("");
        ids.push(f_id.to_string());
        *id_counts.entry(f_id.to_string()).or_insert(0) += 1;

        if f["finder"].as_str() != Some(fid) {
            inv.push(format!("finding {f_id} finder mismatch"));
        }
        let f_file = f["file"].as_str().unwrap_or("");
        match files_idx.get(f_file) {
            None => inv.push(format!("finding {f_id} file not in diff: {f_file}")),
            Some(fi) => {
                let fo = f.as_object();
                let has_line = fo.is_some_and(|o| o.contains_key("line"));
                let has_line_end = fo.is_some_and(|o| o.contains_key("line_end"));
                if fi["binary"] == Value::Bool(true) {
                    if has_line || has_line_end {
                        inv.push(format!("finding {f_id} binary file with line"));
                    }
                } else if !has_line {
                    inv.push(format!("finding {f_id} text file without line"));
                } else if let Some(l) = f["line"].as_i64() {
                    let e = f["line_end"].as_i64().unwrap_or(l);
                    let hit = fi["ranges"]
                        .as_array()
                        .map(|arr| {
                            arr.iter().any(|r| {
                                let rs = r["start"].as_i64().unwrap_or(i64::MAX);
                                let re = r["end"].as_i64().unwrap_or(i64::MIN);
                                rs <= e && re >= l
                            })
                        })
                        .unwrap_or(false);
                    if !hit {
                        inv.push(format!("finding {f_id} outside changed ranges"));
                    }
                }
            }
        }
    }
    for (dup_id, cnt) in id_counts {
        if cnt > 1 {
            inv.push(format!("duplicate finding id {dup_id}"));
        }
    }

    let mut fail = Vec::new();
    if status_str == "failed" {
        fail.push("finder status failed".to_string());
    }
    if result["provenance"]["truncated"] != Value::Bool(false) {
        fail.push("output truncated".to_string());
    }
    if result["provenance"]["exit_status"].as_i64() != Some(0) {
        fail.push("nonzero exit_status".to_string());
    }

    let state = if !inv.is_empty() {
        "invalid".to_string()
    } else if !fail.is_empty() {
        "failed".to_string()
    } else {
        status_str.to_string()
    };
    inv.extend(fail);
    ResultCheck {
        state,
        reasons: inv,
        ids,
    }
}

fn check_binding(
    run: &Path,
    common: Option<&Path>,
    work_wt: &Path,
    manifest: &Value,
    errs: &mut Vec<String>,
) {
    let base = manifest["base_sha"].as_str().unwrap_or("");
    let head = manifest["head_sha"].as_str().unwrap_or("");
    let Some(c) = common.filter(|c| gg_str(c, &["rev-parse", "--git-dir"]).code == 0) else {
        errs.push("unverifiable: repository not available".to_string());
        return;
    };
    let mut ok = true;
    for s in [base, head] {
        let rev = gg_str(
            c,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{s}^{{commit}}"),
            ],
        );
        if rev.code != 0 || rev.stdout != s {
            errs.push(format!(
                "unverifiable: commit object missing or not a full commit id: {s}"
            ));
            ok = false;
        }
    }
    if !ok {
        return;
    }
    let tree = gg_str(
        c,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{head}^{{tree}}"),
        ],
    );
    if tree.stdout != manifest["head_tree"].as_str().unwrap_or("") {
        errs.push("head_tree does not match head commit".to_string());
    }
    if base == head {
        errs.push("base equals head".to_string());
    }
    if gg_str(c, &["merge-base", "--is-ancestor", base, head]).code != 0 {
        errs.push("base is not an ancestor of head".to_string());
    }
    let (dcode, dpatch, _) = gdiff_raw(c, work_wt, &["--binary", "--full-index", base, head]);
    if dcode != 0 {
        errs.push("diff cannot be recomputed".to_string());
    } else {
        if sha256_bytes(&dpatch) != manifest["diff_sha256"].as_str().unwrap_or("") {
            errs.push("diff_sha256 does not match git diff".to_string());
        }
        if fs::read(run.join("diff.patch")).ok().as_deref() != Some(dpatch.as_slice()) {
            errs.push("diff.patch differs from git diff".to_string());
        }
    }
    match build_inventory(c, work_wt, base, head) {
        Ok(inv) => {
            let man_files = canonical_json_compact(&manifest["files"]).unwrap_or_default();
            let inv_files = canonical_json_compact(&inv).unwrap_or_default();
            if man_files != inv_files {
                errs.push("files[] does not match git-derived inventory".to_string());
            }
        }
        Err(e) => errs.push(e),
    }

    let inputs = manifest["inputs"]
        .as_array()
        .map(|a| a.as_slice())
        .unwrap_or(&[]);
    let inputs_dir = run.join("inputs");
    if inputs_dir.is_dir() {
        let count = walk_count_non_dir(&inputs_dir);
        if count != inputs.len() {
            errs.push("inputs/ file set differs from manifest".to_string());
        }
    } else {
        errs.push("inputs/ missing".to_string());
    }
    for (i, inp) in inputs.iter().enumerate() {
        let kind = inp["kind"].as_str().unwrap_or("");
        let path = inp["path"].as_str().unwrap_or("");
        let want = inp["sha256"].as_str().unwrap_or("");
        let fpath = inputs_dir.join(format!("{kind}-{i}"));
        if let Ok(m) = fs::symlink_metadata(&fpath)
            && m.is_file()
            && !m.file_type().is_symlink()
        {
            if sha256_file(&fpath).ok().as_deref() != Some(want) {
                errs.push(format!("input hash mismatch: {kind}-{i}"));
            }
        } else {
            errs.push(format!("input missing: {kind}-{i}"));
        }
        if kind != "gate-evidence" {
            let (scode, sbytes, _) = gg_raw(c, &["show", &format!("{head}:{path}")]);
            if scode != 0 || sha256_bytes(&sbytes) != want {
                errs.push(format!("input {path} does not match head blob"));
            }
        }
    }

    let src_dir = run.join("source");
    if src_dir.is_dir() {
        let tlist = tree_listing(c, head);
        match fs_listing(c, &src_dir) {
            Ok(slist) => {
                if tlist != slist {
                    errs.push("source/ differs from head tree".to_string());
                }
                if listing_hash(&slist)
                    != manifest["source_export"]["sha256"].as_str().unwrap_or("")
                {
                    errs.push("source_export.sha256 mismatch".to_string());
                }
                if slist.len() as i64
                    != manifest["source_export"]["file_count"]
                        .as_i64()
                        .unwrap_or(-1)
                {
                    errs.push("source_export.file_count mismatch".to_string());
                }
            }
            Err(_) => errs.push("source/ differs from head tree".to_string()),
        }
    } else {
        errs.push("source/ missing".to_string());
    }
}

fn walk_count_non_dir(dir: &Path) -> usize {
    let mut n = 0;
    if let Ok(entries) = fs::read_dir(dir) {
        for ent in entries.flatten() {
            n += 1;
            if let Ok(m) = fs::symlink_metadata(ent.path())
                && !m.file_type().is_symlink()
                && m.is_dir()
            {
                n += walk_count_non_dir(&ent.path());
            }
        }
    }
    n
}

struct ValidationReport {
    agg: String,
    finders: Vec<(String, String, String)>,
    errors: Vec<String>,
}

fn do_validate(
    run: &Path,
    common: Option<&Path>,
    guard: &ReviewGuard,
) -> Result<ValidationReport, String> {
    let mut errs = Vec::new();
    let mut finder_rows: Vec<(String, String, String)> = Vec::new();
    let mut all_ids: BTreeMap<String, usize> = BTreeMap::new();
    let mut dup_finders: HashSet<String> = HashSet::new();

    let digest = results_digest(run);
    let mpath = run.join("manifest.json");
    let mut mok = true;
    let mut manifest_opt: Option<Value> = None;

    if !mpath.is_file() {
        errs.push("manifest.json missing".to_string());
        mok = false;
    } else {
        match fs::read_to_string(&mpath)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        {
            None => {
                errs.push("manifest.json is not valid JSON".to_string());
                mok = false;
            }
            Some(mval) => {
                let proto_ok = mval
                    .as_object()
                    .and_then(|o| o.get("protocol"))
                    .and_then(|v| v.as_str())
                    == Some(PROTOCOL);
                if !proto_ok {
                    errs.push(format!("unknown or missing protocol (expected {PROTOCOL})"));
                    mok = false;
                } else {
                    let merrs = validate_manifest_json(&mval);
                    if !merrs.is_empty() {
                        for e in merrs {
                            errs.push(format!("manifest: {e}"));
                        }
                        mok = false;
                    } else {
                        manifest_opt = Some(mval);
                    }
                }
            }
        }
    }

    let mut ids: Vec<String> = REQUIRED_FINDERS.iter().map(|s| s.to_string()).collect();
    if mok && let Some(ref mval) = manifest_opt {
        let mut stripped = mval.clone();
        if let Some(o) = stripped.as_object_mut() {
            o.remove("manifest_sha256");
        }
        let expected_hash = canonical_json_sha256(&stripped).unwrap_or_default();
        if expected_hash != mval["manifest_sha256"].as_str().unwrap_or("") {
            errs.push("manifest_sha256 mismatch".to_string());
        }
        let mut sorted_ids: Vec<String> = mval["finders"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|f| f["id"].as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let raw_ids = sorted_ids.clone();
        sorted_ids.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
        let mut req_sorted: Vec<String> = REQUIRED_FINDERS.iter().map(|s| s.to_string()).collect();
        req_sorted.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
        if sorted_ids != req_sorted {
            errs.push(format!(
                "finder set is not exactly: {}",
                REQUIRED_FINDERS.join(" ")
            ));
        }
        ids = raw_ids;
        for id in &ids {
            if let Some(fe) = mval["finders"]
                .as_array()
                .and_then(|arr| arr.iter().find(|f| f["id"].as_str() == Some(id.as_str())))
            {
                let want_out = format!("results/{}", finder_file(id));
                if fe["output"].as_str() != Some(want_out.as_str()) {
                    errs.push(format!("finder {id} output path is not {want_out}"));
                }
                if fe["prompt"]["sha256"].as_str() != pinned_sha(id) {
                    errs.push(format!("finder {id} prompt hash is not the pinned hash"));
                }
            }
        }
        check_binding(run, common, &guard.work.join("wt"), mval, &mut errs);
    }

    let results_dir = run.join("results");
    if !results_dir.is_dir() {
        errs.push("results/ missing".to_string());
    } else if let Ok(entries) = fs::read_dir(&results_dir) {
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        names.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
        for name in names {
            let expected = ids.iter().any(|id| finder_file(id) == name);
            if !expected {
                errs.push(format!("extra result file: {name}"));
                let p = results_dir.join(&name);
                if p.is_file()
                    && let Ok(s) = fs::read_to_string(&p)
                    && let Ok(v) = serde_json::from_str::<Value>(&s)
                    && let Some(fid) = v["finder"]["id"].as_str()
                    && REQUIRED_FINDERS.contains(&fid)
                {
                    dup_finders.insert(fid.to_string());
                    errs.push(format!("duplicate result for {fid}"));
                }
            }
        }
    }

    for id in &ids {
        let exp = results_dir.join(finder_file(id));
        let (mut state, mut reasons) = match fs::symlink_metadata(&exp) {
            Err(_) => ("invalid".to_string(), "missing".to_string()),
            Ok(m) if m.file_type().is_symlink() || !m.is_file() => (
                "invalid".to_string(),
                "result is not a regular file".to_string(),
            ),
            Ok(_) => match fs::read(&exp) {
                Err(_) => ("invalid".to_string(), "not valid UTF-8".to_string()),
                Ok(bytes) => match std::str::from_utf8(&bytes) {
                    Err(_) => ("invalid".to_string(), "not valid UTF-8".to_string()),
                    Ok(text) => match serde_json::from_str::<Value>(text) {
                        Err(_) => ("invalid".to_string(), "not valid JSON".to_string()),
                        Ok(rval) => {
                            if !mok {
                                ("invalid".to_string(), "manifest invalid".to_string())
                            } else if let Some(ref mval) = manifest_opt {
                                let res = validate_result_json(mval, id, &rval);
                                for fid in res.ids {
                                    *all_ids.entry(fid).or_insert(0) += 1;
                                }
                                (res.state, res.reasons.join("; "))
                            } else {
                                ("invalid".to_string(), "manifest invalid".to_string())
                            }
                        }
                    },
                },
            },
        };

        if dup_finders.contains(id) {
            state = "invalid".to_string();
            reasons = if reasons.is_empty() {
                "duplicate result files".to_string()
            } else {
                format!("duplicate result files; {reasons}")
            };
        }
        finder_rows.push((id.clone(), state, reasons));
    }

    let dup_finding_ids: Vec<String> = all_ids
        .into_iter()
        .filter_map(|(k, v)| if v > 1 { Some(k) } else { None })
        .collect();
    if !dup_finding_ids.is_empty() {
        errs.push(format!(
            "duplicate finding ids across finders: {} ",
            dup_finding_ids.join(" ")
        ));
    }

    let mut agg = "invalid".to_string();
    if errs.is_empty() && mok {
        let valid_count = finder_rows
            .iter()
            .filter(|(_, s, _)| s == "ran-with-findings" || s == "ran-clean")
            .count();
        if valid_count == finder_rows.len() && finder_rows.len() >= 3 {
            if finder_rows.iter().any(|(_, s, _)| s == "ran-with-findings") {
                agg = "ran-with-findings".to_string();
            } else {
                agg = "ran-clean".to_string();
            }
        }
    }

    let old_state: Value = fs::read_to_string(run.join("state.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));

    let mut state_obj = Map::new();
    state_obj.insert("validated".to_string(), json!(true));
    state_obj.insert("results_digest".to_string(), json!(digest));
    state_obj.insert("aggregate".to_string(), json!(agg));
    state_obj.insert(
        "finders".to_string(),
        Value::Array(
            finder_rows
                .iter()
                .map(|(id, st, r)| json!({"id": id, "state": st, "reason": r}))
                .collect(),
        ),
    );
    state_obj.insert(
        "errors".to_string(),
        Value::Array(errs.iter().map(|e| json!(e)).collect()),
    );
    if old_state["assembled"]["results_digest"].as_str() == Some(digest.as_str())
        && agg != "invalid"
        && let Some(asm) = old_state.get("assembled")
    {
        state_obj.insert("assembled".to_string(), asm.clone());
    }

    let sfile_tmp = run.join(format!("state.json.tmp.{}", std::process::id()));
    let mut text = serde_json::to_string_pretty(&Value::Object(state_obj))
        .map_err(|e| format!("cannot serialize state.json: {e}"))?;
    text.push('\n');
    if fs::write(&sfile_tmp, text).is_err()
        || fs::rename(&sfile_tmp, run.join("state.json")).is_err()
    {
        let _ = fs::remove_file(&sfile_tmp);
        return Err(format!("cannot write state.json in {}", run.display()));
    }

    Ok(ValidationReport {
        agg,
        finders: finder_rows,
        errors: errs,
    })
}

fn print_validation(rep: &ValidationReport, to_stderr: bool) {
    for (id, state, reason) in &rep.finders {
        let line = if reason.is_empty() {
            format!("{id}: {state}")
        } else {
            format!("{id}: {state} ({reason})")
        };
        if to_stderr {
            eprintln!("{line}");
        } else {
            println!("{line}");
        }
    }
    for e in &rep.errors {
        if to_stderr {
            eprintln!("error: {e}");
        } else {
            println!("error: {e}");
        }
    }
    if to_stderr {
        eprintln!("aggregate: {}", rep.agg);
    } else {
        println!("aggregate: {}", rep.agg);
    }
}

pub fn validate_run_quiet(run_dir: &Path, repo: &Path) -> bool {
    let Ok(guard) = ReviewGuard::new() else {
        return false;
    };
    let common = resolve_repo(repo).map(|rp| rp.common);
    let Ok(rep) = do_validate(run_dir, common.as_deref(), &guard) else {
        return false;
    };
    matches!(rep.agg.as_str(), "ran-clean" | "ran-with-findings")
}

fn cmd_validate(args: &[String]) -> i32 {
    let mut run_arg = String::new();
    let mut repo_arg: Option<String> = None;
    let mut quiet = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--repo" => {
                if i + 1 >= args.len() {
                    eprintln!("loom-review: --repo requires a value");
                    return 1;
                }
                repo_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--quiet" => {
                quiet = true;
                i += 1;
            }
            s if s.starts_with('-') => {
                eprintln!("loom-review: unknown option: {s}");
                return 1;
            }
            other => {
                if !run_arg.is_empty() {
                    eprintln!("loom-review: unexpected argument: {other}");
                    return 1;
                }
                run_arg = other.to_string();
                i += 1;
            }
        }
    }
    if run_arg.is_empty() {
        eprintln!("loom-review: validate requires <run-dir|run-id>");
        return 1;
    }
    let guard = match ReviewGuard::new() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("loom-review: {e}");
            return 1;
        }
    };
    let repo_given = repo_arg.is_some();
    let Ok(rp) = init_repo(repo_arg.as_deref(), false) else {
        return 1;
    };
    let mut common = rp.map(|r| r.common);
    let Ok(run) = resolve_run(&run_arg, repo_given, &mut common) else {
        return 1;
    };
    let rep = match do_validate(&run, common.as_deref(), &guard) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("loom-review: {e}");
            return 1;
        }
    };
    if !quiet {
        print_validation(&rep, false);
    }
    if matches!(rep.agg.as_str(), "ran-clean" | "ran-with-findings") {
        0
    } else {
        2
    }
}

fn collapse_one_line(s: &str) -> String {
    ws_re().replace_all(s, " ").trim_matches(' ').to_string()
}

fn cmd_assemble(args: &[String]) -> i32 {
    let mut run_arg = String::new();
    let mut repo_arg: Option<String> = None;
    let mut out_arg = String::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--repo" | "--out" => {
                if i + 1 >= args.len() {
                    eprintln!("loom-review: {} requires a value", args[i]);
                    return 1;
                }
                if args[i] == "--repo" {
                    repo_arg = Some(args[i + 1].clone());
                } else {
                    out_arg = args[i + 1].clone();
                }
                i += 2;
            }
            s if s.starts_with('-') => {
                eprintln!("loom-review: unknown option: {s}");
                return 1;
            }
            other => {
                if !run_arg.is_empty() {
                    eprintln!("loom-review: unexpected argument: {other}");
                    return 1;
                }
                run_arg = other.to_string();
                i += 1;
            }
        }
    }
    if run_arg.is_empty() {
        eprintln!("loom-review: assemble requires <run-dir|run-id>");
        return 1;
    }
    let guard = match ReviewGuard::new() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("loom-review: {e}");
            return 1;
        }
    };
    let repo_given = repo_arg.is_some();
    let Ok(rp) = init_repo(repo_arg.as_deref(), false) else {
        return 1;
    };
    let repo_top = rp.as_ref().map(|r| r.repo_top.clone());
    let mut common = rp.map(|r| r.common);
    let Ok(run) = resolve_run(&run_arg, repo_given, &mut common) else {
        return 1;
    };
    let rep = match do_validate(&run, common.as_deref(), &guard) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("loom-review: {e}");
            return 1;
        }
    };
    if !matches!(rep.agg.as_str(), "ran-clean" | "ran-with-findings") {
        print_validation(&rep, true);
        eprintln!(
            "loom-review: refusing to assemble: aggregate is {}",
            rep.agg
        );
        return 2;
    }

    let manifest: Value = match fs::read_to_string(run.join("manifest.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
    {
        Some(v) => v,
        None => {
            eprintln!("loom-review: cannot read manifest.json");
            return 1;
        }
    };
    let slice = manifest["slice"].as_str().unwrap_or("");
    let out_raw = if !out_arg.is_empty() {
        PathBuf::from(&out_arg)
    } else if let Some(top) = repo_top {
        top.join(format!(".docs/evaluations/{slice}-review-findings.md"))
    } else {
        PathBuf::from(format!(".docs/evaluations/{slice}-review-findings.md"))
    };
    let outdir_raw = match out_raw.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    if fs::create_dir_all(outdir_raw).is_err() {
        eprintln!(
            "loom-review: cannot create output directory: {}",
            outdir_raw.display()
        );
        return 1;
    }
    let Ok(outdir) = fs::canonicalize(outdir_raw) else {
        eprintln!(
            "loom-review: cannot create output directory: {}",
            outdir_raw.display()
        );
        return 1;
    };
    let Some(base_name) = out_raw.file_name().and_then(|s| s.to_str()) else {
        eprintln!("loom-review: invalid output path");
        return 1;
    };
    let out = outdir.join(base_name);
    let tmp = outdir.join(format!(".{base_name}.tmp.{}", std::process::id()));

    let digest = results_digest(&run);
    let mut lines = Vec::new();
    lines.push(format!("# Review findings — {slice}"));
    lines.push(String::new());
    lines.push(format!(
        "- Protocol: {}",
        manifest["protocol"].as_str().unwrap_or("")
    ));
    lines.push(format!(
        "- Run: {}",
        manifest["run_id"].as_str().unwrap_or("")
    ));
    lines.push(format!("- Aggregate: {}", rep.agg));
    lines.push(format!(
        "- Base: {}",
        manifest["base_sha"].as_str().unwrap_or("")
    ));
    lines.push(format!(
        "- Head: {}",
        manifest["head_sha"].as_str().unwrap_or("")
    ));
    lines.push(format!(
        "- Diff sha256: {}",
        manifest["diff_sha256"].as_str().unwrap_or("")
    ));
    lines.push(format!(
        "- Manifest sha256: {}",
        manifest["manifest_sha256"].as_str().unwrap_or("")
    ));
    lines.push(format!("- Findings sha256: {digest}"));
    lines.push(String::new());
    lines.push("## Provenance".to_string());
    lines.push(String::new());
    lines.push("| Finder | Prompt version | Prompt hash | Adapter | Model profile |".to_string());
    lines.push("|---|---|---|---|---|".to_string());

    let mut finders = manifest["finders"].as_array().cloned().unwrap_or_default();
    finders.sort_by(|a, b| {
        a["id"]
            .as_str()
            .unwrap_or("")
            .cmp(b["id"].as_str().unwrap_or(""))
    });
    for f in finders {
        lines.push(format!(
            "| {} | {} | {} | {} | {} |",
            f["id"].as_str().unwrap_or(""),
            f["prompt"]["version"].as_str().unwrap_or(""),
            f["prompt"]["sha256"].as_str().unwrap_or(""),
            f["adapter"].as_str().unwrap_or(""),
            f["model_profile"].as_str().unwrap_or(""),
        ));
    }

    let mut res_files = Vec::new();
    if let Ok(entries) = fs::read_dir(run.join("results")) {
        for ent in entries.flatten() {
            let p = ent.path();
            if p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("json") {
                res_files.push(p);
            }
        }
    }
    res_files.sort_by(|a, b| {
        a.to_string_lossy()
            .as_bytes()
            .cmp(b.to_string_lossy().as_bytes())
    });

    let mut all_findings: Vec<Value> = Vec::new();
    for rf in res_files {
        if let Ok(s) = fs::read_to_string(&rf)
            && let Ok(v) = serde_json::from_str::<Value>(&s)
            && let Some(arr) = v["findings"].as_array()
        {
            all_findings.extend(arr.iter().cloned());
        }
    }
    all_findings.sort_by(|a, b| {
        let af = a["file"].as_str().unwrap_or("");
        let bf = b["file"].as_str().unwrap_or("");
        let al = a["line"].as_i64().unwrap_or(0);
        let bl = b["line"].as_i64().unwrap_or(0);
        let aid = a["id"].as_str().unwrap_or("");
        let bid = b["id"].as_str().unwrap_or("");
        (af, al, aid).cmp(&(bf, bl, bid))
    });

    for f in all_findings {
        lines.push(String::new());
        lines.push(format!(
            "## {} — proposed {}",
            f["id"].as_str().unwrap_or(""),
            f["severity"].as_str().unwrap_or("")
        ));
        lines.push(String::new());
        lines.push(format!("- Worker: {}", f["finder"].as_str().unwrap_or("")));
        let mut loc = f["file"].as_str().unwrap_or("").to_string();
        if let Some(line_no) = f["line"].as_i64() {
            loc.push(':');
            loc.push_str(&line_no.to_string());
            if let Some(end_no) = f["line_end"].as_i64() {
                loc.push('-');
                loc.push_str(&end_no.to_string());
            }
        }
        lines.push(format!("- Location: {loc}"));
        lines.push(format!("- Confidence: {}", f["confidence"]));
        lines.push(format!(
            "- Claim: {}",
            collapse_one_line(f["claim"].as_str().unwrap_or(""))
        ));
        lines.push(format!(
            "- Evidence: {}",
            collapse_one_line(f["evidence"].as_str().unwrap_or(""))
        ));
        lines.push(format!(
            "- Suggested verification: {}",
            collapse_one_line(f["verification"].as_str().unwrap_or(""))
        ));
    }

    let mut md = lines.join("\n");
    md.push('\n');
    if fs::write(&tmp, md).is_err() || fs::rename(&tmp, &out).is_err() {
        let _ = fs::remove_file(&tmp);
        eprintln!("loom-review: cannot write output: {}", out.display());
        return 1;
    }

    let Ok(outsha) = sha256_file(&out) else {
        eprintln!("loom-review: cannot hash output: {}", out.display());
        return 1;
    };
    let mut state_val: Value = fs::read_to_string(run.join("state.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));
    if let Some(obj) = state_val.as_object_mut() {
        obj.insert(
            "assembled".to_string(),
            json!({
                "out": out.to_string_lossy(),
                "output_sha256": outsha,
                "results_digest": results_digest(&run),
            }),
        );
    }
    let stmp = run.join(format!("state.json.tmp.{}", std::process::id()));
    let mut stext = serde_json::to_string_pretty(&state_val).unwrap_or_else(|_| "{}".to_string());
    stext.push('\n');
    if fs::write(&stmp, stext).is_err() || fs::rename(&stmp, run.join("state.json")).is_err() {
        let _ = fs::remove_file(&stmp);
        eprintln!("loom-review: cannot update state.json");
        return 1;
    }
    println!("{}", out.display());
    0
}

fn cmd_status(args: &[String]) -> i32 {
    let mut run_arg = String::new();
    let mut repo_arg: Option<String> = None;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--repo" => {
                if i + 1 >= args.len() {
                    eprintln!("loom-review: --repo requires a value");
                    return 1;
                }
                repo_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--json" => {
                json_mode = true;
                i += 1;
            }
            s if s.starts_with('-') => {
                eprintln!("loom-review: unknown option: {s}");
                return 1;
            }
            other => {
                if !run_arg.is_empty() {
                    eprintln!("loom-review: unexpected argument: {other}");
                    return 1;
                }
                run_arg = other.to_string();
                i += 1;
            }
        }
    }
    if run_arg.is_empty() {
        eprintln!("loom-review: status requires <run-dir|run-id>");
        return 1;
    }
    let repo_given = repo_arg.is_some();
    let Ok(rp) = init_repo(repo_arg.as_deref(), false) else {
        return 1;
    };
    let mut common = rp.map(|r| r.common);
    let Ok(run) = resolve_run(&run_arg, repo_given, &mut common) else {
        return 1;
    };
    let mpath = run.join("manifest.json");
    if !mpath.is_file() {
        eprintln!(
            "loom-review: not a review run (no manifest.json): {}",
            run.display()
        );
        return 1;
    }

    let digest = results_digest(&run);
    let nres = fs::read_dir(run.join("results"))
        .map(|it| {
            it.flatten()
                .filter(|e| {
                    fs::symlink_metadata(e.path())
                        .is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
                })
                .count()
        })
        .unwrap_or(0);
    let rid = fs::read_to_string(&mpath)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v["run_id"].as_str().map(|s| s.to_string()))
        .unwrap_or_default();

    let sfile = run.join("state.json");
    let sval = fs::read_to_string(&sfile)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok());
    let st_digest = sval
        .as_ref()
        .and_then(|v| v["results_digest"].as_str())
        .unwrap_or("");

    let mut phase: String;
    let mut agg = String::new();
    let mut status_rows: Vec<(String, String)> = Vec::new();

    if !st_digest.is_empty()
        && st_digest == digest
        && let Some(ref sv) = sval
    {
        agg = sv["aggregate"].as_str().unwrap_or("invalid").to_string();
        phase = "validated".to_string();
        if let Some(arr) = sv["finders"].as_array() {
            for item in arr {
                status_rows.push((
                    item["id"].as_str().unwrap_or("").to_string(),
                    item["state"].as_str().unwrap_or("").to_string(),
                ));
            }
        }
        if agg != "invalid" {
            let aout = sv["assembled"]["out"].as_str().unwrap_or("");
            let asha = sv["assembled"]["output_sha256"].as_str().unwrap_or("");
            let adig = sv["assembled"]["results_digest"].as_str().unwrap_or("");
            if adig == digest
                && !aout.is_empty()
                && Path::new(aout).is_file()
                && sha256_file(Path::new(aout)).ok().as_deref() == Some(asha)
            {
                phase = "assembled".to_string();
            }
        }
    } else {
        phase = if nres >= 1 {
            "collecting".to_string()
        } else {
            "prepared".to_string()
        };
        for id in REQUIRED_FINDERS {
            let state = if run.join("results").join(finder_file(id)).is_file() {
                "collected"
            } else {
                "pending"
            };
            status_rows.push((id.to_string(), state.to_string()));
        }
    }

    if json_mode {
        let out_json = json!({
            "run_id": rid,
            "phase": phase,
            "aggregate": if agg.is_empty() { Value::Null } else { json!(agg) },
            "results_digest": digest,
            "finders": status_rows.iter().map(|(id, st)| json!({"id": id, "state": st})).collect::<Vec<_>>(),
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&out_json).unwrap_or_else(|_| "{}".to_string())
        );
    } else {
        println!("phase: {phase}");
        for (id, st) in &status_rows {
            println!("{id}: {st}");
        }
        if !agg.is_empty() {
            println!("aggregate: {agg}");
        }
    }

    match agg.as_str() {
        "ran-clean" | "ran-with-findings" => 0,
        "invalid" => 2,
        _ => 3,
    }
}

fn is_run_dir(root: &Path, dir: &Path) -> bool {
    let Ok(m) = fs::symlink_metadata(dir) else {
        return false;
    };
    if m.file_type().is_symlink() || !m.is_dir() {
        return false;
    }
    let Some(base) = dir.file_name() else {
        return false;
    };
    if fs::canonicalize(dir).ok().as_ref() != Some(&root.join(base)) {
        return false;
    }
    let manifest = dir.join("manifest.json");
    let Ok(mm) = fs::symlink_metadata(&manifest) else {
        return false;
    };
    if mm.file_type().is_symlink() || !mm.is_file() {
        return false;
    }
    fs::read_to_string(&manifest)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| {
            v.as_object()
                .and_then(|o| o.get("protocol"))
                .and_then(|p| p.as_str())
                .map(|p| p == PROTOCOL)
        })
        .unwrap_or(false)
}

fn cmd_clean(args: &[String]) -> i32 {
    let mut repo_arg: Option<String> = None;
    let mut all = false;
    let mut days: Option<u64> = None;
    let mut ids: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--repo" => {
                if i + 1 >= args.len() {
                    eprintln!("loom-review: --repo requires a value");
                    return 1;
                }
                repo_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--all" => {
                all = true;
                i += 1;
            }
            "--older-than" => {
                if i + 1 >= args.len() {
                    eprintln!("loom-review: --older-than requires a value");
                    return 1;
                }
                let val = &args[i + 1];
                if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                    eprintln!("loom-review: --older-than needs a non-negative integer");
                    return 1;
                }
                days = val.parse::<u64>().ok();
                i += 2;
            }
            s if s.starts_with('-') => {
                eprintln!("loom-review: unknown option: {s}");
                return 1;
            }
            other => {
                ids.push(other.to_string());
                i += 1;
            }
        }
    }
    if ids.is_empty() && !all && days.is_none() {
        eprintln!("loom-review: clean requires <run-id>..., --all, or --older-than <days>");
        return 1;
    }
    let Ok(Some(rp)) = init_repo(repo_arg.as_deref(), true) else {
        return 1;
    };
    let root_raw = rp.common.join("loom/review");
    if !root_raw.is_dir() {
        return 0;
    }
    let Ok(root) = fs::canonicalize(&root_raw) else {
        return 1;
    };
    for id in &ids {
        if !run_id_re().is_match(id) {
            eprintln!("loom-review: refusing: not a run id under the review root: {id}");
            return 2;
        }
        if !is_run_dir(&root, &root.join(id)) {
            eprintln!("loom-review: refusing: not a loom review run: {id}");
            return 2;
        }
    }

    let mut cand = ids;
    if all && let Ok(entries) = fs::read_dir(&root) {
        let mut names: Vec<String> = Vec::new();
        for ent in entries.flatten() {
            let p = ent.path();
            if is_run_dir(&root, &p)
                && let Some(n) = p.file_name().and_then(|s| s.to_str())
            {
                names.push(n.to_string());
            }
        }
        names.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
        cand.extend(names);
    }
    if let Some(d) = days
        && let Ok(entries) = fs::read_dir(&root)
    {
        let now = SystemTime::now();
        let max_age_secs = d.saturating_mul(86400);
        for ent in entries.flatten() {
            let p = ent.path();
            if !is_run_dir(&root, &p) {
                continue;
            }
            if let Ok(meta) = fs::symlink_metadata(&p)
                && let Ok(mtime) = meta.modified()
                && let Ok(age) = now.duration_since(mtime)
                && age.as_secs() > max_age_secs
                && let Some(n) = p.file_name().and_then(|s| s.to_str())
            {
                cand.push(n.to_string());
            }
        }
    }

    let mut removed = HashSet::new();
    for id in cand {
        if !removed.insert(id.clone()) {
            continue;
        }
        let target = root.join(&id);
        make_tree_writable(&target);
        let _ = fs::remove_dir_all(&target);
        println!("{id}");
    }
    0
}

fn check_overrides(flag: &str, is_hash: bool, entries: &[String]) -> Result<(), i32> {
    let mut seen = HashSet::new();
    for l in entries {
        if l.is_empty() {
            continue;
        }
        let Some((k, v)) = l.split_once('=') else {
            eprintln!("loom-review: malformed {flag} entry (want <finder>=<value>): {l}");
            return Err(2);
        };
        if k.is_empty() {
            eprintln!("loom-review: malformed {flag} entry (empty finder): {l}");
            return Err(2);
        }
        if !REQUIRED_FINDERS.contains(&k) {
            eprintln!("loom-review: unknown finder or prompt version in {flag}: {k}");
            return Err(2);
        }
        if v.is_empty() {
            eprintln!("loom-review: empty value in {flag} for {k}");
            return Err(2);
        }
        if !seen.insert(k.to_string()) {
            eprintln!("loom-review: duplicate {flag} for {k}");
            return Err(2);
        }
        if is_hash {
            if !sha256_re().is_match(v) {
                eprintln!("loom-review: invalid {flag} for {k}");
                return Err(2);
            }
            if Some(v) != pinned_sha(k) {
                eprintln!("loom-review: {flag} for {k} does not match the pinned prompt hash");
                return Err(2);
            }
        } else {
            let valid_prof = v
                .split_once(':')
                .is_some_and(|(a, m)| !a.is_empty() && !m.is_empty());
            if !valid_prof {
                eprintln!("loom-review: invalid {flag} for {k} (want <adapter>:<model-profile>)");
                return Err(2);
            }
        }
    }
    Ok(())
}

fn phys_path(p: &Path) -> Result<PathBuf, String> {
    let parent = match p.parent() {
        Some(par) if !par.as_os_str().is_empty() => par,
        _ => Path::new("."),
    };
    let phys_dir =
        fs::canonicalize(parent).map_err(|e| format!("cannot canonicalize parent: {e}"))?;
    let name = p
        .file_name()
        .ok_or_else(|| "missing file name".to_string())?;
    Ok(phys_dir.join(name))
}

fn cmd_prepare(args: &[String]) -> i32 {
    let mut slice = String::new();
    let mut base = String::new();
    let mut head = String::new();
    let mut plan = String::new();
    let mut specs: Vec<String> = Vec::new();
    let mut adrs: Vec<String> = Vec::new();
    let mut gate = String::new();
    let mut ph_entries: Vec<String> = Vec::new();
    let mut fp_entries: Vec<String> = Vec::new();
    let mut run_id = String::new();
    let mut run_dir = String::new();
    let mut repo_arg: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--slice" | "--base" | "--head" | "--plan" | "--spec" | "--adr" | "--gate-evidence"
            | "--prompt-hash" | "--finder-profile" | "--run-id" | "--run-dir" | "--repo" => {
                if i + 1 >= args.len() {
                    eprintln!("loom-review: {a} requires a value");
                    return 1;
                }
                let val = args[i + 1].clone();
                match a {
                    "--slice" => slice = val,
                    "--base" => base = val,
                    "--head" => head = val,
                    "--plan" => plan = val,
                    "--spec" => specs.push(val),
                    "--adr" => adrs.push(val),
                    "--gate-evidence" => gate = val,
                    "--prompt-hash" => {
                        if val.is_empty() {
                            eprintln!("loom-review: empty --prompt-hash entry");
                            return 2;
                        }
                        ph_entries.push(val);
                    }
                    "--finder-profile" => {
                        if val.is_empty() {
                            eprintln!("loom-review: empty --finder-profile entry");
                            return 2;
                        }
                        fp_entries.push(val);
                    }
                    "--run-id" => run_id = val,
                    "--run-dir" => run_dir = val,
                    "--repo" => repo_arg = Some(val),
                    _ => {}
                }
                i += 2;
            }
            other => {
                eprintln!("loom-review: unknown argument: {other}");
                return 1;
            }
        }
    }

    if slice.is_empty() || base.is_empty() || head.is_empty() || plan.is_empty() || gate.is_empty()
    {
        eprintln!("loom-review: prepare requires --slice --base --head --plan --gate-evidence");
        return 1;
    }
    if !slice_re().is_match(&slice) {
        eprintln!("loom-review: invalid slice name: {slice}");
        return 2;
    }
    let Ok(Some(rp)) = init_repo(repo_arg.as_deref(), true) else {
        return 1;
    };

    for s in [&base, &head] {
        if !full_sha_re().is_match(s) {
            eprintln!("loom-review: not a full lowercase commit id: {s}");
            return 2;
        }
        let rev = gg_str(
            &rp.common,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{s}^{{commit}}"),
            ],
        );
        if rev.code != 0 || rev.stdout != *s {
            eprintln!("loom-review: commit not found or ambiguous: {s}");
            return 2;
        }
    }
    if base == head {
        eprintln!("loom-review: base equals head");
        return 2;
    }
    if gg_str(&rp.common, &["merge-base", "--is-ancestor", &base, &head]).code != 0 {
        eprintln!("loom-review: base is not an ancestor of head");
        return 2;
    }

    if let Err(rc) = check_overrides("--prompt-hash", true, &ph_entries) {
        return rc;
    }
    if let Err(rc) = check_overrides("--finder-profile", false, &fp_entries) {
        return rc;
    }
    let Some(plugin_root) = plugin_root_dir() else {
        eprintln!("loom-review: cannot locate plugin root");
        return 2;
    };

    let mut ph_resolved: HashMap<&str, &str> = HashMap::new();
    let mut fp_resolved: HashMap<&str, String> = HashMap::new();
    for id in REQUIRED_FINDERS {
        let Some(pin) = pinned_sha(id) else {
            eprintln!("loom-review: unknown finder or prompt version: {id}");
            return 2;
        };
        let Some(asset) = prompt_asset(&plugin_root, id) else {
            eprintln!("loom-review: missing prompt asset for {id}");
            return 2;
        };
        let asset_ok = fs::symlink_metadata(&asset)
            .is_ok_and(|m| m.is_file() && !m.file_type().is_symlink() && m.len() > 0);
        if !asset_ok {
            eprintln!(
                "loom-review: missing prompt asset for {id}: {}",
                asset.display()
            );
            return 2;
        }
        if sha256_file(&asset).ok().as_deref() != Some(pin) {
            eprintln!("loom-review: prompt asset bytes do not match pinned hash for {id}");
            return 2;
        }
        ph_resolved.insert(id, pin);
        let prof = fp_entries
            .iter()
            .filter_map(|l| l.split_once('='))
            .find(|(k, _)| *k == id)
            .map(|(_, v)| v.to_string())
            .unwrap_or_else(|| DEFAULT_PROFILE.to_string());
        fp_resolved.insert(id, prof);
    }

    let gate_path = Path::new(&gate);
    let gate_ok =
        fs::symlink_metadata(gate_path).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink());
    if !gate_ok {
        eprintln!("loom-review: gate evidence must be an existing regular non-symlink file");
        return 2;
    }
    let Ok(evphys) = phys_path(gate_path) else {
        eprintln!("loom-review: cannot resolve gate evidence");
        return 2;
    };
    let evrel = evphys
        .strip_prefix(&rp.repo_top)
        .ok()
        .map(|p| p.to_string_lossy().to_string());

    let dirty = if let Some(ref rel) = evrel {
        let excl = format!(":(exclude,literal){rel}");
        run_git_iso(
            &rp.repo_top,
            &[
                "status",
                "--porcelain",
                "--untracked-files=all",
                "--ignore-submodules=none",
                "--",
                ".",
                &excl,
            ],
        )
    } else {
        run_git_iso(
            &rp.repo_top,
            &[
                "status",
                "--porcelain",
                "--untracked-files=all",
                "--ignore-submodules=none",
                "--",
                ".",
            ],
        )
    };
    if !dirty.stdout.is_empty() {
        eprintln!("loom-review: working tree is dirty");
        return 2;
    }
    if run_git_iso(&rp.repo_top, &["rev-parse", "HEAD"]).stdout != head {
        eprintln!("loom-review: HEAD is not head_sha");
        return 2;
    }

    let mut input_specs: Vec<(&str, String)> = vec![("plan", plan)];
    for s in specs {
        input_specs.push(("spec", s));
    }
    for a in adrs {
        input_specs.push(("adr", a));
    }
    let mut relpaths: Vec<(&str, String)> = Vec::with_capacity(input_specs.len());
    for (k, p) in &input_specs {
        let po = Path::new(p);
        let Ok(m) = fs::symlink_metadata(po) else {
            eprintln!("loom-review: {k} not found: {p}");
            return 2;
        };
        if m.file_type().is_symlink() {
            eprintln!("loom-review: {k} is a symlink: {p}");
            return 2;
        }
        if !m.is_file() {
            eprintln!("loom-review: {k} is not a regular file: {p}");
            return 2;
        }
        let Ok(ph) = phys_path(po) else {
            eprintln!("loom-review: cannot resolve {k}: {p}");
            return 2;
        };
        let Ok(rel) = ph.strip_prefix(&rp.repo_top) else {
            eprintln!("loom-review: {k} is outside the repository: {p}");
            return 2;
        };
        let rel_s = rel.to_string_lossy().to_string();
        if run_git_iso(
            &rp.repo_top,
            &["cat-file", "-e", &format!("{head}:{rel_s}")],
        )
        .code
            != 0
        {
            eprintln!("loom-review: {k} is not tracked at head: {rel_s}");
            return 2;
        }
        if run_git_iso(&rp.repo_top, &["diff", "--quiet", &head, "--", &rel_s]).code != 0 {
            eprintln!("loom-review: {k} is modified: {rel_s}");
            return 2;
        }
        relpaths.push((k, rel_s));
    }

    let mut guard = match ReviewGuard::new() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("loom-review: {e}");
            return 1;
        }
    };

    let files_inv = match build_inventory(&rp.common, &guard.work.join("wt"), &base, &head) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("loom-review: {e}");
            return 2;
        }
    };

    let (lv_code, lv_bytes, _) = gg_raw(
        &rp.common,
        &[
            "show",
            &format!("{head}:plugins/loom/.claude-plugin/plugin.json"),
        ],
    );
    let loom_version = if lv_code == 0 {
        serde_json::from_slice::<Value>(&lv_bytes)
            .ok()
            .and_then(|v| v["version"].as_str().map(|s| s.to_string()))
            .unwrap_or_default()
    } else {
        String::new()
    };
    if loom_version.is_empty() {
        eprintln!("loom-review: plugins/loom/.claude-plugin/plugin.json version missing at head");
        return 2;
    }

    let final_run_id = if !run_id.is_empty() {
        if !run_id_re().is_match(&run_id) {
            eprintln!("loom-review: invalid run id: {run_id}");
            return 2;
        }
        run_id
    } else {
        let mut derived = format!("{slice}-{}", &head[..12]).to_ascii_lowercase();
        derived.truncate(64);
        if !run_id_re().is_match(&derived) {
            eprintln!("loom-review: cannot derive run id from slice: {slice}");
            return 2;
        }
        derived
    };

    let (root, final_dir) = if !run_dir.is_empty() {
        let rdp = Path::new(&run_dir);
        if !rdp.is_absolute() {
            eprintln!("loom-review: --run-dir must be absolute");
            return 1;
        }
        let Some(parent) = rdp.parent().filter(|p| p.is_dir()) else {
            eprintln!("loom-review: --run-dir parent does not exist");
            return 1;
        };
        (parent.to_path_buf(), rdp.to_path_buf())
    } else {
        let r = rp.common.join("loom/review");
        let f = r.join(&final_run_id);
        if !r.is_dir() {
            if fs::create_dir_all(&r).is_err() {
                eprintln!("loom-review: cannot create review root");
                return 1;
            }
            let _ = fs::set_permissions(&r, fs::Permissions::from_mode(0o700));
            guard.root_created = Some(r.clone());
        }
        (r, f)
    };

    if fs::symlink_metadata(&final_dir).is_ok() {
        eprintln!("loom-review: run already exists: {}", final_dir.display());
        return 2;
    }

    let build = root.join(format!(".tmp-{final_run_id}.{}", std::process::id()));
    if fs::create_dir(&build).is_err() {
        eprintln!("loom-review: cannot create staging run directory");
        return 1;
    }
    let _ = fs::set_permissions(&build, fs::Permissions::from_mode(0o700));
    guard.build = Some(build.clone());
    for sub in ["source", "inputs", "results"] {
        if fs::create_dir(build.join(sub)).is_err() {
            eprintln!("loom-review: cannot create {sub} directory");
            return 1;
        }
    }

    let (dp_code, diff_bytes, _) = gdiff_raw(
        &rp.common,
        &guard.work.join("wt"),
        &["--binary", "--full-index", &base, &head],
    );
    if dp_code != 0 || fs::write(build.join("diff.patch"), &diff_bytes).is_err() {
        eprintln!("loom-review: cannot write diff.patch");
        return 1;
    }
    let diff_sha = sha256_bytes(&diff_bytes);
    let head_tree = gg_str(
        &rp.common,
        &["rev-parse", "--verify", &format!("{head}^{{tree}}")],
    )
    .stdout;

    let mut inputs_json = Vec::new();
    for (idx, (k, rel)) in relpaths.iter().enumerate() {
        let (sc, sb, _) = gg_raw(&rp.common, &["show", &format!("{head}:{rel}")]);
        let dst = build.join("inputs").join(format!("{k}-{idx}"));
        if sc != 0 || fs::write(&dst, &sb).is_err() {
            eprintln!("loom-review: cannot export input {rel}");
            return 1;
        }
        inputs_json.push(json!({
            "kind": k,
            "path": rel,
            "sha256": sha256_bytes(&sb),
        }));
    }
    let gate_dest = build
        .join("inputs")
        .join(format!("gate-evidence-{}", relpaths.len()));
    if fs::copy(gate_path, &gate_dest).is_err() {
        eprintln!("loom-review: cannot copy gate evidence");
        return 1;
    }
    let Ok(gate_sha) = sha256_file(&gate_dest) else {
        eprintln!("loom-review: cannot hash gate evidence");
        return 1;
    };
    inputs_json.push(json!({
        "kind": "gate-evidence",
        "path": "gate-evidence",
        "sha256": gate_sha,
    }));

    let (lt_code, lt_bytes, _) = gg_raw(&rp.common, &["ls-tree", "-r", "-z", &head]);
    if lt_code != 0 {
        eprintln!("loom-review: ls-tree failed");
        return 1;
    }
    let mut nfiles: usize = 0;
    for rec in lt_bytes.split(|b| *b == 0) {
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
        let bad_path = path.contains('\t')
            || path.contains('\n')
            || path.starts_with('/')
            || path == ".."
            || path.starts_with("../")
            || path.ends_with("/..")
            || path.contains("/../")
            || path == ".git"
            || path.starts_with(".git/")
            || path.ends_with("/.git")
            || path.contains("/.git/");
        if bad_path {
            eprintln!("loom-review: unsupported path in tree: {path}");
            return 2;
        }
        if mode == "160000" {
            eprintln!("loom-review: submodule/gitlink in tree: {path}");
            return 2;
        }
        let dest = build.join("source").join(path);
        if let Some(parent) = dest.parent()
            && fs::create_dir_all(parent).is_err()
        {
            eprintln!("loom-review: cannot create source parent for {path}");
            return 1;
        }
        let (bc, blob, _) = gg_raw(&rp.common, &["cat-file", "blob", oid]);
        if bc != 0 {
            eprintln!("loom-review: cat-file blob failed for {path}");
            return 1;
        }
        match mode {
            "100644" => {
                if fs::write(&dest, &blob).is_err()
                    || fs::set_permissions(&dest, fs::Permissions::from_mode(0o644)).is_err()
                {
                    eprintln!("loom-review: failed writing source file {path}");
                    return 1;
                }
            }
            "100755" => {
                if fs::write(&dest, &blob).is_err()
                    || fs::set_permissions(&dest, fs::Permissions::from_mode(0o755)).is_err()
                {
                    eprintln!("loom-review: failed writing source file {path}");
                    return 1;
                }
            }
            "120000" => {
                let target_bytes = blob.strip_suffix(b"\n").unwrap_or(&blob);
                let target_os = OsStr::from_bytes(target_bytes);
                if symlink(target_os, &dest).is_err() {
                    eprintln!("loom-review: failed writing symlink {path}");
                    return 1;
                }
            }
            _ => {
                eprintln!("loom-review: unsupported tree entry mode {mode}: {path}");
                return 2;
            }
        }
        nfiles += 1;
    }

    let tlist = tree_listing(&rp.common, &head);
    let Ok(slist) = fs_listing(&rp.common, &build.join("source")) else {
        eprintln!("loom-review: source export does not match head tree");
        return 2;
    };
    if tlist != slist {
        eprintln!("loom-review: source export does not match head tree");
        return 2;
    }
    if slist.len() != nfiles {
        eprintln!("loom-review: source export file count mismatch");
        return 2;
    }
    let export_sha = listing_hash(&slist);
    if make_tree_readonly(&build.join("source")).is_err() {
        eprintln!("loom-review: failed making source read-only");
        return 1;
    }

    let finders_json: Vec<Value> = REQUIRED_FINDERS
        .iter()
        .map(|id| {
            let ver = id.split_once('/').map(|(_, v)| v).unwrap_or("v1");
            let sha = ph_resolved.get(id).copied().unwrap_or("");
            let prof = fp_resolved
                .get(id)
                .map(|s| s.as_str())
                .unwrap_or(DEFAULT_PROFILE);
            let (adapter, mp) = prof.split_once(':').unwrap_or(("claude", "sonnet"));
            json!({
                "id": id,
                "prompt": {
                    "protocol": "loom-review-prompt/v1",
                    "version": ver,
                    "sha256": sha,
                },
                "output": format!("results/{}", finder_file(id)),
                "adapter": adapter,
                "model_profile": mp,
            })
        })
        .collect();

    let created_at = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let mut manifest_val = json!({
        "protocol": PROTOCOL,
        "run_id": final_run_id,
        "slice": slice,
        "loom_version": loom_version,
        "helper_version": HELPER_VERSION,
        "base_sha": base,
        "head_sha": head,
        "head_tree": head_tree,
        "diff_sha256": diff_sha,
        "files": files_inv,
        "inputs": inputs_json,
        "finders": finders_json,
        "source_export": {
            "path": "source",
            "sha256": export_sha,
            "file_count": nfiles,
        },
        "created_at": created_at,
    });
    let msha = canonical_json_sha256(&manifest_val).unwrap_or_default();
    if let Some(obj) = manifest_val.as_object_mut() {
        obj.insert("manifest_sha256".to_string(), json!(msha));
    }
    let mut mtext = canonical_json_compact(&manifest_val).unwrap_or_default();
    mtext.push('\n');
    if fs::write(build.join("manifest.json"), mtext).is_err() {
        eprintln!("loom-review: cannot write manifest.json");
        return 1;
    }

    if fs::rename(&build, &final_dir).is_err() {
        eprintln!("loom-review: cannot publish run directory");
        return 1;
    }
    guard.build = None;
    guard.root_created = None;
    println!("{}", final_dir.display());
    0
}

fn usage() -> i32 {
    eprintln!(
        "usage: loom-review prepare --slice <name> --base <sha> --head <sha> --plan <path> [--spec <path>]..."
    );
    eprintln!(
        "                           [--adr <path>]... --gate-evidence <path> [--prompt-hash <finder>=<sha256>]..."
    );
    eprintln!(
        "                           [--finder-profile <finder>=<adapter>:<profile>]... [--run-id <id>]"
    );
    eprintln!("                           [--run-dir <dir>] [--repo <path>]");
    eprintln!("       loom-review validate <run-dir|run-id> [--repo <path>] [--quiet]");
    eprintln!("       loom-review assemble <run-dir|run-id> [--out <path>] [--repo <path>]");
    eprintln!("       loom-review status   <run-dir|run-id> [--json] [--repo <path>]");
    eprintln!(
        "       loom-review clean    (<run-id>... | --all | --older-than <days>) [--repo <path>]"
    );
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
        "validate" => cmd_validate(rest),
        "assemble" => cmd_assemble(rest),
        "status" => cmd_status(rest),
        "clean" => cmd_clean(rest),
        "-h" | "--help" | "help" => usage(),
        other => {
            eprintln!("loom-review: unknown subcommand: {other}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapse_one_line_normalizes_whitespace() {
        assert_eq!(collapse_one_line("  claim\n\t text  "), "claim text");
    }

    #[test]
    fn finder_file_and_prompt_asset_format() {
        assert_eq!(
            finder_file("review-correctness/v1"),
            "review-correctness__v1.json"
        );
        assert_eq!(
            prompt_asset(Path::new("/p"), "review-tests/v1"),
            Some(PathBuf::from("/p/finders/review-tests-v1.md"))
        );
    }
}
