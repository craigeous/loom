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

pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = if chunk.len() > 1 {
            chunk[1] as usize
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            chunk[2] as usize
        } else {
            0
        };
        out.push(TABLE[b0 >> 2] as char);
        out.push(TABLE[((b0 & 0x03) << 4) | (b1 >> 4)] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((b1 & 0x0f) << 2) | (b2 >> 6)] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[b2 & 0x3f] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn base64_decode(input: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }

    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if clean.is_empty() {
        return Some(Vec::new());
    }
    if !clean.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    let total_chunks = clean.len() / 4;
    let (chunks, _) = clean.as_chunks::<4>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let is_last = idx + 1 == total_chunks;
        let c0 = val(chunk[0])?;
        let c1 = val(chunk[1])?;
        if chunk[2] == b'=' {
            if !is_last || chunk[3] != b'=' {
                return None;
            }
            out.push((c0 << 2) | (c1 >> 4));
        } else {
            let c2 = val(chunk[2])?;
            if chunk[3] == b'=' {
                if !is_last {
                    return None;
                }
                out.push((c0 << 2) | (c1 >> 4));
                out.push((c1 << 4) | (c2 >> 2));
            } else {
                let c3 = val(chunk[3])?;
                out.push((c0 << 2) | (c1 >> 4));
                out.push((c1 << 4) | (c2 >> 2));
                out.push((c2 << 6) | c3);
            }
        }
    }
    Some(out)
}

/// Compact canonical JSON matching `jq -S -c` (keys sorted recursively via `BTreeMap`).
pub fn canonical_json_compact(val: &serde_json::Value) -> Result<String, String> {
    serde_json::to_string(val).map_err(|e| format!("json serialize: {e}"))
}

/// SHA-256 of compact canonical JSON followed by `\n` (matching `jq -S -c ... | sha256`).
pub fn canonical_json_sha256(val: &serde_json::Value) -> Result<String, String> {
    let mut s = canonical_json_compact(val)?;
    s.push('\n');
    Ok(sha256_bytes(s.as_bytes()))
}

unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
    fn setpgid(pid: i32, pgid: i32) -> i32;
}

pub fn kill_pid(pid: i32, sig: i32) -> i32 {
    unsafe { kill(pid, sig) }
}

pub fn setpgid_self() -> std::io::Result<()> {
    let rc = unsafe { setpgid(0, 0) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Reject any JSON document containing duplicate object keys at any nesting depth.
pub fn has_duplicate_json_keys(text: &str) -> Result<(), String> {
    use std::collections::HashSet;

    struct Scanner<'a> {
        bytes: &'a [u8],
        text: &'a str,
        i: usize,
    }

    impl<'a> Scanner<'a> {
        fn ws(&mut self) {
            while self.i < self.bytes.len()
                && matches!(self.bytes[self.i], b' ' | b'\t' | b'\n' | b'\r')
            {
                self.i += 1;
            }
        }

        fn parse_string(&mut self) -> Result<String, String> {
            let start = self.i;
            if self.i >= self.bytes.len() || self.bytes[self.i] != b'"' {
                return Err("expected string".to_string());
            }
            self.i += 1;
            while self.i < self.bytes.len() {
                let b = self.bytes[self.i];
                if b == b'"' {
                    self.i += 1;
                    return serde_json::from_str::<String>(&self.text[start..self.i])
                        .map_err(|e| format!("invalid json string: {e}"));
                }
                if b == b'\\' {
                    self.i += 1;
                    if self.i >= self.bytes.len() {
                        return Err("unterminated escape".to_string());
                    }
                }
                self.i += 1;
            }
            Err("unterminated string".to_string())
        }

        fn parse_value(&mut self) -> Result<(), String> {
            self.ws();
            if self.i >= self.bytes.len() {
                return Err("unexpected eof".to_string());
            }
            match self.bytes[self.i] {
                b'{' => {
                    self.i += 1;
                    let mut seen = HashSet::new();
                    self.ws();
                    if self.i < self.bytes.len() && self.bytes[self.i] == b'}' {
                        self.i += 1;
                        return Ok(());
                    }
                    loop {
                        self.ws();
                        let k = self.parse_string()?;
                        if !seen.insert(k.clone()) {
                            return Err(format!("duplicate key: {k}"));
                        }
                        self.ws();
                        if self.i >= self.bytes.len() || self.bytes[self.i] != b':' {
                            return Err("expected ':'".to_string());
                        }
                        self.i += 1;
                        self.parse_value()?;
                        self.ws();
                        if self.i >= self.bytes.len() {
                            return Err("expected ',' or '}'".to_string());
                        }
                        match self.bytes[self.i] {
                            b'}' => {
                                self.i += 1;
                                return Ok(());
                            }
                            b',' => self.i += 1,
                            _ => return Err("expected ',' or '}'".to_string()),
                        }
                    }
                }
                b'[' => {
                    self.i += 1;
                    self.ws();
                    if self.i < self.bytes.len() && self.bytes[self.i] == b']' {
                        self.i += 1;
                        return Ok(());
                    }
                    loop {
                        self.parse_value()?;
                        self.ws();
                        if self.i >= self.bytes.len() {
                            return Err("expected ',' or ']'".to_string());
                        }
                        match self.bytes[self.i] {
                            b']' => {
                                self.i += 1;
                                return Ok(());
                            }
                            b',' => self.i += 1,
                            _ => return Err("expected ',' or ']'".to_string()),
                        }
                    }
                }
                b'"' => {
                    let _ = self.parse_string()?;
                    Ok(())
                }
                _ => {
                    let start = self.i;
                    while self.i < self.bytes.len()
                        && !matches!(
                            self.bytes[self.i],
                            b',' | b']' | b'}' | b' ' | b'\t' | b'\n' | b'\r'
                        )
                    {
                        self.i += 1;
                    }
                    if self.i == start {
                        return Err("invalid primitive".to_string());
                    }
                    Ok(())
                }
            }
        }
    }

    let mut scanner = Scanner {
        bytes: text.as_bytes(),
        text,
        i: 0,
    };
    scanner.parse_value()?;
    scanner.ws();
    if scanner.i != text.len() {
        return Err("trailing tokens after json value".to_string());
    }
    serde_json::from_str::<serde_json::Value>(text)
        .map(|_| ())
        .map_err(|e| format!("invalid json: {e}"))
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

    #[test]
    fn base64_roundtrip_and_reject_invalid() {
        for sample in [
            b"".as_slice(),
            b"f",
            b"fo",
            b"foo",
            b"slice:a/b..c",
            b"\x00\xff\x7f",
        ] {
            let enc = base64_encode(sample);
            let dec = base64_decode(&enc).expect("valid decode");
            assert_eq!(dec, sample);
        }
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert!(base64_decode("!!!").is_none());
        assert!(base64_decode("YQ").is_none());
        assert!(base64_decode("Y=Q=").is_none());
    }

    #[test]
    fn duplicate_json_key_detector_catches_top_and_nested() {
        assert!(has_duplicate_json_keys(r#"{"a":1,"b":[{"c":2},{"c":3}]}"#).is_ok());
        assert!(has_duplicate_json_keys(r#"{"a":1,"a":2}"#).is_err());
        assert!(has_duplicate_json_keys(r#"{"a":[{"b":1,"b":2}]}"#).is_err());
        assert!(has_duplicate_json_keys(r#"{"\u0061":1,"a":2}"#).is_err());
    }
}
