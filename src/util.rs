use regex::Regex;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

#[derive(Debug, Clone)]
pub struct CmdResult {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub fn plugin_bin_dir() -> PathBuf {
    if let Ok(val) = std::env::var("LOOM_SHIM_DIR") {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
        && (parent.join("loom-land").exists() || parent.join("loom-review").exists())
    {
        return parent.to_path_buf();
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugins/loom/bin")
}

pub fn plugin_root_dir() -> Option<PathBuf> {
    let bin = plugin_bin_dir();
    let parent = bin.parent()?;
    Some(fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf()))
}

fn trim_trailing_newlines(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .trim_end_matches(['\r', '\n'])
        .to_string()
}

pub fn run_git(repo: &Path, args: &[&str]) -> CmdResult {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .stdin(Stdio::null())
        .output();
    match out {
        Ok(o) => CmdResult {
            code: o.status.code().unwrap_or(1),
            stdout: trim_trailing_newlines(&o.stdout),
            stderr: trim_trailing_newlines(&o.stderr),
        },
        Err(e) => CmdResult {
            code: 127,
            stdout: String::new(),
            stderr: e.to_string(),
        },
    }
}

pub fn run_git_raw(repo: &Path, args: &[&str]) -> (i32, Vec<u8>, String) {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .stdin(Stdio::null())
        .output();
    match out {
        Ok(o) => (
            o.status.code().unwrap_or(1),
            o.stdout,
            trim_trailing_newlines(&o.stderr),
        ),
        Err(e) => (127, Vec::new(), e.to_string()),
    }
}

pub fn run_git_cwd(args: &[&str]) -> CmdResult {
    let out = Command::new("git").args(args).stdin(Stdio::null()).output();
    match out {
        Ok(o) => CmdResult {
            code: o.status.code().unwrap_or(1),
            stdout: trim_trailing_newlines(&o.stdout),
            stderr: trim_trailing_newlines(&o.stderr),
        },
        Err(e) => CmdResult {
            code: 127,
            stdout: String::new(),
            stderr: e.to_string(),
        },
    }
}

pub fn run_sibling_helper(bin_dir: &Path, helper: &str, args: &[String]) -> CmdResult {
    let bash = std::env::var("LOOM_TEST_BASH")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/bin/bash".to_string());
    let helper_path = bin_dir.join(helper);
    let out = Command::new(bash)
        .arg(&helper_path)
        .args(args)
        .stdin(Stdio::null())
        .output();
    match out {
        Ok(o) => CmdResult {
            code: o.status.code().unwrap_or(1),
            stdout: trim_trailing_newlines(&o.stdout),
            stderr: trim_trailing_newlines(&o.stderr),
        },
        Err(e) => CmdResult {
            code: 127,
            stdout: String::new(),
            stderr: e.to_string(),
        },
    }
}

pub fn atomic_write_json(target: &Path, val: &serde_json::Value) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir failed: {e}"))?;
    }
    let pid = std::process::id();
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "invalid target filename".to_string())?;
    let tmp_path = target.with_file_name(format!("{file_name}.tmp.{pid}"));
    let mut text = serde_json::to_string_pretty(val).map_err(|e| format!("json serialize: {e}"))?;
    text.push('\n');
    fs::write(&tmp_path, text).map_err(|e| format!("write temp failed: {e}"))?;
    fs::rename(&tmp_path, target).map_err(|e| format!("rename failed: {e}"))?;
    Ok(())
}

pub fn is_valid_semver(version: &str) -> bool {
    if version.contains('\n') || version.contains('\r') {
        return false;
    }
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.-]+)?$").expect("valid semver regex")
    });
    re.is_match(version)
}

pub fn is_strictly_contained(child: &Path, root: &Path) -> bool {
    child != root && child.starts_with(root)
}

pub fn is_executable_regular_file(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(m) => m.is_file() && (m.permissions().mode() & 0o111 != 0),
        Err(_) => false,
    }
}
