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

pub fn run_cmd(bin: &str, args: &[&str], cwd: Option<&Path>) -> CmdResult {
    let mut cmd = Command::new(bin);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    cmd.args(args).stdin(Stdio::null());
    match cmd.output() {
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

pub fn run_cmd_raw(bin: &str, args: &[&str], cwd: Option<&Path>) -> (i32, Vec<u8>, String) {
    let mut cmd = Command::new(bin);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    cmd.args(args).stdin(Stdio::null());
    match cmd.output() {
        Ok(o) => (
            o.status.code().unwrap_or(1),
            o.stdout,
            trim_trailing_newlines(&o.stderr),
        ),
        Err(e) => (127, Vec::new(), e.to_string()),
    }
}

/// Pure-Rust FIPS 180-4 SHA-256 digest returned as 64 lowercase hex characters.
pub fn sha256_bytes(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let (chunks, _) = padded.as_chunks::<64>();
    for chunk in chunks {
        let mut w = [0u32; 64];
        for (i, word) in w[..16].iter_mut().enumerate() {
            let j = i * 4;
            *word = u32::from_be_bytes([chunk[j], chunk[j + 1], chunk[j + 2], chunk[j + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        let vals = [a, b, c, d, e, f, g, hh];
        for (slot, delta) in h.iter_mut().zip(vals.iter()) {
            *slot = slot.wrapping_add(*delta);
        }
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(out, "{word:08x}");
    }
    out
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    Ok(sha256_bytes(&bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_bytes(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_bytes(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
