#![allow(dead_code)]

use loom::util::sha256_bytes;
use loom::validate::schema::CompiledSchema;
use serde_json::Value;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
pub struct CmdOutput {
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
    pub combined: String,
}

impl CmdOutput {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.stdout).unwrap_or_else(|err| {
            panic!(
                "expected valid JSON on stdout (exit {}): {err}\n--- stdout ---\n{}\n--- stderr ---\n{}",
                self.status, self.stdout, self.stderr
            )
        })
    }

    pub fn trimmed_stdout(&self) -> &str {
        self.stdout.trim_end_matches(['\r', '\n'])
    }
}

pub struct TempDir {
    pub path: PathBuf,
}

impl TempDir {
    pub fn new(prefix: &str) -> Self {
        let base = std::env::var_os("TMPDIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let p = PathBuf::from("/private/tmp");
                if p.is_dir() { p } else { std::env::temp_dir() }
            });
        fs::create_dir_all(&base).unwrap_or_else(|e| {
            panic!("failed to create temp base {}: {e}", base.display());
        });
        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let safe_prefix: String = prefix
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        for _ in 0..128 {
            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = base.join(format!("{safe_prefix}-{pid}-{nanos}-{seq}"));
            match fs::create_dir(&candidate) {
                Ok(()) => {
                    let canon = fs::canonicalize(&candidate).unwrap_or(candidate);
                    return Self { path: canon };
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => panic!("failed to create TempDir {}: {err}", candidate.display()),
            }
        }
        panic!("exhausted attempts to create unique TempDir for prefix {prefix}");
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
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
        let mode = perms.mode();
        if mode & 0o700 != 0o700 {
            perms.set_mode(mode | 0o700);
            let _ = fs::set_permissions(path, perms);
        }
        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                make_writable_recursive(&entry.path());
            }
        }
    } else if meta.is_file() {
        let mut perms = meta.permissions();
        let mode = perms.mode();
        if mode & 0o600 != 0o600 {
            perms.set_mode(mode | 0o600);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if self.path.exists() {
            make_writable_recursive(&self.path);
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

pub fn repo_root() -> PathBuf {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    fs::canonicalize(&manifest).unwrap_or(manifest)
}

pub fn loom_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_loom"));
    fs::canonicalize(&bin).unwrap_or(bin)
}

pub fn test_bash() -> PathBuf {
    let selected = std::env::var_os("LOOM_TEST_BASH")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/bin/bash"));
    fs::canonicalize(&selected).unwrap_or(selected)
}

pub fn run_cmd(
    prog: &Path,
    args: &[&str],
    cwd: Option<&Path>,
    envs: &[(&str, Option<&str>)],
    stdin: Option<&[u8]>,
) -> CmdOutput {
    let mut cmd = Command::new(prog);
    cmd.args(args);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    for (k, v) in envs {
        match v {
            Some(val) => {
                cmd.env(k, val);
            }
            None => {
                cmd.env_remove(k);
            }
        }
    }
    if stdin.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    let output = match stdin {
        Some(bytes) => {
            let mut child = cmd
                .spawn()
                .unwrap_or_else(|e| panic!("failed to spawn {}: {e}", prog.display()));
            if let Some(mut child_stdin) = child.stdin.take() {
                let _ = child_stdin.write_all(bytes);
            }
            child
                .wait_with_output()
                .unwrap_or_else(|e| panic!("failed waiting on {}: {e}", prog.display()))
        }
        None => cmd
            .output()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", prog.display())),
    };

    let status = output
        .status
        .code()
        .or_else(|| output.status.signal().map(|sig| 128 + sig))
        .unwrap_or(1);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let combined = format!("{stdout}{stderr}");
    CmdOutput {
        status,
        stdout,
        stderr,
        combined,
    }
}

pub fn run_loom(
    args: &[&str],
    cwd: Option<&Path>,
    envs: &[(&str, Option<&str>)],
    stdin: Option<&[u8]>,
) -> CmdOutput {
    let bin = loom_bin();
    run_cmd(&bin, args, cwd, envs, stdin)
}

pub fn run_shim_abs(
    abs_path: &Path,
    args: &[&str],
    cwd: Option<&Path>,
    envs: &[(&str, Option<&str>)],
    stdin: Option<&[u8]>,
) -> CmdOutput {
    let bash = test_bash();
    let bin = loom_bin();
    let bin_str = bin.to_string_lossy().into_owned();
    let script_str = abs_path.to_string_lossy().into_owned();

    let mut full_args = Vec::with_capacity(args.len() + 1);
    full_args.push(script_str.as_str());
    full_args.extend_from_slice(args);

    let mut merged_envs: Vec<(&str, Option<&str>)> = Vec::with_capacity(envs.len() + 1);
    merged_envs.push(("LOOM_BIN", Some(bin_str.as_str())));
    merged_envs.extend_from_slice(envs);

    run_cmd(&bash, &full_args, cwd, &merged_envs, stdin)
}

pub fn run_shim(
    rel_path: &str,
    args: &[&str],
    cwd: Option<&Path>,
    envs: &[(&str, Option<&str>)],
    stdin: Option<&[u8]>,
) -> CmdOutput {
    let script = repo_root().join(rel_path);
    run_shim_abs(&script, args, cwd, envs, stdin)
}

pub fn run_bash_c(
    script: &str,
    args: &[&str],
    cwd: Option<&Path>,
    envs: &[(&str, Option<&str>)],
    stdin: Option<&[u8]>,
) -> CmdOutput {
    let bash = test_bash();
    let mut full_args = Vec::with_capacity(args.len() + 3);
    full_args.push("-c");
    full_args.push(script);
    full_args.push("loom-test");
    full_args.extend_from_slice(args);
    run_cmd(&bash, &full_args, cwd, envs, stdin)
}

pub fn git_env(repo: &Path, args: &[&str], envs: &[(&str, Option<&str>)]) -> CmdOutput {
    let repo_str = repo.to_string_lossy().into_owned();
    let mut full_args = Vec::with_capacity(args.len() + 2);
    full_args.push("-C");
    full_args.push(repo_str.as_str());
    full_args.extend_from_slice(args);

    let mut merged_envs: Vec<(&str, Option<&str>)> = vec![
        ("GIT_CONFIG_GLOBAL", Some("/dev/null")),
        ("GIT_CONFIG_SYSTEM", Some("/dev/null")),
        ("GIT_CONFIG_NOSYSTEM", Some("1")),
        ("GIT_AUTHOR_NAME", None),
        ("GIT_AUTHOR_EMAIL", None),
        ("GIT_COMMITTER_NAME", None),
        ("GIT_COMMITTER_EMAIL", None),
    ];
    merged_envs.extend_from_slice(envs);
    run_cmd(Path::new("git"), &full_args, None, &merged_envs, None)
}

pub fn git(repo: &Path, args: &[&str]) -> CmdOutput {
    git_env(repo, args, &[])
}

pub fn init_git_repo(dir: &Path) {
    let init = git(dir, &["init", "-q", "."]);
    assert_eq!(init.status, 0, "git init failed: {}", init.combined);
    let name = git(dir, &["config", "user.name", "Test"]);
    assert_eq!(
        name.status, 0,
        "git config user.name failed: {}",
        name.combined
    );
    let email = git(dir, &["config", "user.email", "test@example.com"]);
    assert_eq!(
        email.status, 0,
        "git config user.email failed: {}",
        email.combined
    );
    let gpg = git(dir, &["config", "commit.gpgsign", "false"]);
    assert_eq!(
        gpg.status, 0,
        "git config commit.gpgsign failed: {}",
        gpg.combined
    );
}

pub fn init_seeded_repo(dir: &Path) {
    init_git_repo(dir);
    write_file(&dir.join(".gitkeep"), "");
    let add = git(dir, &["add", ".gitkeep"]);
    assert_eq!(add.status, 0, "git add .gitkeep failed: {}", add.combined);
    let commit = git_env(
        dir,
        &["commit", "-q", "-m", "seed"],
        &[
            ("GIT_AUTHOR_NAME", Some("Test")),
            ("GIT_AUTHOR_EMAIL", Some("test@example.com")),
            ("GIT_COMMITTER_NAME", Some("Test")),
            ("GIT_COMMITTER_EMAIL", Some("test@example.com")),
        ],
    );
    assert_eq!(
        commit.status, 0,
        "git commit seed failed: {}",
        commit.combined
    );
}

pub fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap_or_else(|e| {
            panic!("failed to create parent dir {}: {e}", parent.display());
        });
    }
    fs::write(path, content).unwrap_or_else(|e| panic!("failed to write {}: {e}", path.display()));
}

pub fn write_executable(path: &Path, content: &str) {
    write_file(path, content);
    let mut perms = fs::metadata(path)
        .unwrap_or_else(|e| panic!("failed to stat {}: {e}", path.display()))
        .permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms)
        .unwrap_or_else(|e| panic!("failed to chmod {}: {e}", path.display()));
}

pub fn copy_dir_all(src: &Path, dst: &Path) {
    let meta = fs::symlink_metadata(src)
        .unwrap_or_else(|e| panic!("failed to stat source {}: {e}", src.display()));
    if meta.file_type().is_symlink() {
        let target = fs::read_link(src)
            .unwrap_or_else(|e| panic!("failed to read symlink {}: {e}", src.display()));
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        symlink(&target, dst)
            .unwrap_or_else(|e| panic!("failed to copy symlink {}: {e}", dst.display()));
        return;
    }
    if meta.is_dir() {
        fs::create_dir_all(dst)
            .unwrap_or_else(|e| panic!("failed to mkdir {}: {e}", dst.display()));
        for entry in fs::read_dir(src)
            .unwrap_or_else(|e| panic!("failed to read_dir {}: {e}", src.display()))
        {
            let entry = entry.unwrap();
            copy_dir_all(&entry.path(), &dst.join(entry.file_name()));
        }
        let perms = meta.permissions();
        let _ = fs::set_permissions(dst, perms);
        return;
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::copy(src, dst)
        .unwrap_or_else(|e| panic!("failed to copy {} -> {}: {e}", src.display(), dst.display()));
    fs::set_permissions(dst, meta.permissions()).unwrap_or_else(|e| {
        panic!("failed to copy perms to {}: {e}", dst.display());
    });
}

pub fn validate_json_schema(schema_path: &Path, doc: &Value) -> Result<(), Vec<String>> {
    let raw = fs::read_to_string(schema_path)
        .map_err(|e| vec![format!("cannot read schema {}: {e}", schema_path.display())])?;
    let schema_val: Value = serde_json::from_str(&raw).map_err(|e| {
        vec![format!(
            "invalid JSON schema {}: {e}",
            schema_path.display()
        )]
    })?;
    let compiled = CompiledSchema::compile(&schema_val).map_err(|e| {
        vec![format!(
            "schema compile error {}: {e}",
            schema_path.display()
        )]
    })?;
    let errors = compiled.validate(doc);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors
            .into_iter()
            .map(|(ptr, msg)| {
                let display_ptr = if ptr.is_empty() { "/" } else { ptr.as_str() };
                format!("{display_ptr}: {msg}")
            })
            .collect())
    }
}

pub fn sha256_file(path: &Path) -> String {
    let bytes = fs::read(path)
        .unwrap_or_else(|e| panic!("failed to read {} for sha256: {e}", path.display()));
    sha256_bytes(&bytes)
}
