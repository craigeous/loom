#![allow(dead_code)]

use loom::util::sha256_bytes;
use loom::validate::schema::CompiledSchema;
use serde_json::Value;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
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

fn temp_base() -> PathBuf {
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
    base
}

fn next_unique_temp_candidate(base: &Path, prefix: &str) -> PathBuf {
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
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    base.join(format!("{safe_prefix}-{pid}-{nanos}-{seq}"))
}

#[cfg(target_os = "macos")]
fn try_clonefile(src: &Path, dst: &Path) -> bool {
    use std::ffi::{CString, c_char};
    use std::os::unix::ffi::OsStrExt;
    unsafe extern "C" {
        fn clonefile(src: *const c_char, dst: *const c_char, flags: u32) -> i32;
    }
    let (Ok(s), Ok(d)) = (
        CString::new(src.as_os_str().as_bytes()),
        CString::new(dst.as_os_str().as_bytes()),
    ) else {
        return false;
    };
    unsafe { clonefile(s.as_ptr(), d.as_ptr(), 0) == 0 }
}

pub struct TempDir {
    pub path: PathBuf,
}

impl TempDir {
    pub fn new(prefix: &str) -> Self {
        let base = temp_base();
        for _ in 0..128 {
            let candidate = next_unique_temp_candidate(&base, prefix);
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

    pub fn from_template(prefix: &str, tpl: &InMemoryTemplate) -> Self {
        let base = temp_base();
        for _ in 0..128 {
            let candidate = next_unique_temp_candidate(&base, prefix);
            #[cfg(target_os = "macos")]
            if let Some(snap) = &tpl.disk_snapshot
                && try_clonefile(snap, &candidate)
            {
                let canon = fs::canonicalize(&candidate).unwrap_or(candidate);
                return Self { path: canon };
            }
            match fs::create_dir(&candidate) {
                Ok(()) => {
                    let canon = fs::canonicalize(&candidate).unwrap_or(candidate);
                    tpl.materialize(&canon);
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
    } else if meta.is_file() && meta.nlink() == 1 {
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
        if self.path.exists() && fs::remove_dir_all(&self.path).is_err() {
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

pub fn run_validate_in_process(args: &[&str]) -> CmdOutput {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let (status, stdout, stderr) = loom::validate::run_captured(&owned);
    let combined = format!("{stdout}{stderr}");
    CmdOutput {
        status,
        stdout,
        stderr,
        combined,
    }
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

enum TemplateEntry {
    Dir(PathBuf, u32),
    File(PathBuf, Vec<u8>, u32),
    Symlink(PathBuf, PathBuf),
}

pub struct InMemoryTemplate {
    entries: Vec<TemplateEntry>,
    #[cfg(target_os = "macos")]
    disk_snapshot: Option<PathBuf>,
}

impl InMemoryTemplate {
    pub fn capture(root: &Path) -> Self {
        #[cfg(target_os = "macos")]
        let disk_snapshot = {
            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let snap = stub_cache_dir().join(format!("tpl-snap-{seq}"));
            if !snap.exists() && try_clonefile(root, &snap) {
                Some(snap)
            } else {
                None
            }
        };
        let mut entries = Vec::new();
        Self::walk(root, root, &mut entries);
        Self {
            entries,
            #[cfg(target_os = "macos")]
            disk_snapshot,
        }
    }

    pub fn materialize_new_dir(&self, dst: &Path) {
        #[cfg(target_os = "macos")]
        if let Some(snap) = &self.disk_snapshot {
            if let Some(parent) = dst.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if !dst.exists() && try_clonefile(snap, dst) {
                return;
            }
        }
        self.materialize(dst);
    }

    fn walk(base: &Path, dir: &Path, entries: &mut Vec<TemplateEntry>) {
        let mut children: Vec<_> = fs::read_dir(dir)
            .unwrap_or_else(|e| panic!("failed to read_dir {}: {e}", dir.display()))
            .map(|r| r.unwrap_or_else(|e| panic!("failed reading entry in {}: {e}", dir.display())))
            .collect();
        children.sort_by_key(|e| e.file_name());
        for entry in children {
            let p = entry.path();
            let rel = p
                .strip_prefix(base)
                .expect("child must be under capture base")
                .to_path_buf();
            let meta = fs::symlink_metadata(&p)
                .unwrap_or_else(|e| panic!("failed to symlink_metadata {}: {e}", p.display()));
            let mode = meta.permissions().mode() & 0o7777;
            if meta.file_type().is_symlink() {
                let target = fs::read_link(&p)
                    .unwrap_or_else(|e| panic!("failed to read_link {}: {e}", p.display()));
                entries.push(TemplateEntry::Symlink(rel, target));
            } else if meta.is_dir() {
                entries.push(TemplateEntry::Dir(rel, mode));
                Self::walk(base, &p, entries);
            } else {
                let bytes =
                    fs::read(&p).unwrap_or_else(|e| panic!("failed to read {}: {e}", p.display()));
                entries.push(TemplateEntry::File(rel, bytes, mode));
            }
        }
    }

    pub fn materialize(&self, dst: &Path) {
        fs::create_dir_all(dst)
            .unwrap_or_else(|e| panic!("failed to create dst {}: {e}", dst.display()));

        for entry in &self.entries {
            if let TemplateEntry::Dir(rel, _) = entry {
                let dir_path = dst.join(rel);
                fs::create_dir_all(&dir_path).unwrap_or_else(|e| {
                    panic!("failed to create dir {}: {e}", dir_path.display());
                });
            }
        }

        for entry in &self.entries {
            match entry {
                TemplateEntry::Dir(..) => {}
                TemplateEntry::File(rel, bytes, mode) => {
                    let path = dst.join(rel);
                    fs::write(&path, bytes)
                        .unwrap_or_else(|e| panic!("failed to write {}: {e}", path.display()));
                    if *mode & 0o111 != 0 || (*mode & 0o200 == 0) {
                        fs::set_permissions(&path, fs::Permissions::from_mode(*mode))
                            .unwrap_or_else(|e| {
                                panic!("failed to set permissions on {}: {e}", path.display())
                            });
                    }
                }
                TemplateEntry::Symlink(rel, target) => {
                    let path = dst.join(rel);
                    if let Some(parent) = path.parent() {
                        fs::create_dir_all(parent).unwrap_or_else(|e| {
                            panic!("failed to create parent dir {}: {e}", parent.display());
                        });
                    }
                    if let Ok(meta) = fs::symlink_metadata(&path) {
                        if meta.is_dir() {
                            fs::remove_dir_all(&path).unwrap_or_else(|e| {
                                panic!("failed to remove existing dir {}: {e}", path.display());
                            });
                        } else {
                            fs::remove_file(&path).unwrap_or_else(|e| {
                                panic!("failed to remove existing file {}: {e}", path.display());
                            });
                        }
                    }
                    symlink(target, &path).unwrap_or_else(|e| {
                        panic!("failed to create symlink {}: {e}", path.display());
                    });
                }
            }
        }

        for entry in self.entries.iter().rev() {
            if let TemplateEntry::Dir(rel, mode) = entry
                && *mode != 0o755
            {
                let dir_path = dst.join(rel);
                fs::set_permissions(&dir_path, fs::Permissions::from_mode(*mode)).unwrap_or_else(
                    |e| {
                        panic!(
                            "failed to set dir permissions on {}: {e}",
                            dir_path.display()
                        )
                    },
                );
            }
        }
    }
}

fn init_git_repo_uncached(dir: &Path) {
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

pub fn init_git_repo(dir: &Path) {
    static EMPTY_GIT_TEMPLATE: OnceLock<InMemoryTemplate> = OnceLock::new();
    let tpl = EMPTY_GIT_TEMPLATE.get_or_init(|| {
        let tmp = TempDir::new("tpl-git");
        init_git_repo_uncached(tmp.path());
        InMemoryTemplate::capture(tmp.path())
    });
    tpl.materialize(dir);
}

fn init_seeded_repo_uncached(dir: &Path) {
    init_git_repo_uncached(dir);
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

pub fn seeded_repo_template() -> &'static InMemoryTemplate {
    static SEEDED_GIT_TEMPLATE: OnceLock<InMemoryTemplate> = OnceLock::new();
    SEEDED_GIT_TEMPLATE.get_or_init(|| {
        let tmp = TempDir::new("tpl-seeded-git");
        init_seeded_repo_uncached(tmp.path());
        InMemoryTemplate::capture(tmp.path())
    })
}

pub fn init_seeded_repo(dir: &Path) {
    seeded_repo_template().materialize(dir);
}

pub fn metadata_root_template() -> &'static InMemoryTemplate {
    static METADATA_ROOT_TEMPLATE: OnceLock<InMemoryTemplate> = OnceLock::new();
    METADATA_ROOT_TEMPLATE.get_or_init(|| {
        let tmp = TempDir::new("tpl-metadata-root");
        let root = tmp.path();
        let repo = repo_root();

        fs::create_dir_all(root.join(".claude-plugin")).expect("mkdir .claude-plugin");
        fs::create_dir_all(root.join(".agents/plugins")).expect("mkdir .agents/plugins");
        fs::create_dir_all(root.join("plugins")).expect("mkdir plugins");
        fs::create_dir_all(root.join("scripts/validation")).expect("mkdir scripts/validation");

        copy_dir_all(&repo.join("plugins/loom"), &root.join("plugins/loom"));
        fs::copy(
            repo.join(".claude-plugin/marketplace.json"),
            root.join(".claude-plugin/marketplace.json"),
        )
        .expect("copy claude marketplace");
        fs::copy(
            repo.join(".agents/plugins/marketplace.json"),
            root.join(".agents/plugins/marketplace.json"),
        )
        .expect("copy codex marketplace");
        fs::copy(repo.join("README.md"), root.join("README.md")).expect("copy README.md");
        fs::copy(repo.join("LICENSE"), root.join("LICENSE")).expect("copy LICENSE");
        write_file(
            &root.join("CHANGELOG.md"),
            "# Changelog\n\n## [0.2.0]\n\n- Fixture change.\n",
        );
        copy_dir_all(&repo.join("scripts/schemas"), &root.join("scripts/schemas"));
        fs::copy(
            repo.join("scripts/validation/relative-link-allowlist.txt"),
            root.join("scripts/validation/relative-link-allowlist.txt"),
        )
        .expect("copy allowlist");

        InMemoryTemplate::capture(root)
    })
}

pub fn materialize_metadata_root(dst: &Path) {
    metadata_root_template().materialize(dst);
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
    if let Ok(meta) = fs::symlink_metadata(path)
        && (meta.nlink() > 1 || meta.permissions().mode() & 0o200 == 0)
    {
        let _ = fs::remove_file(path);
    }
    write_file(path, content);
    let mut perms = fs::metadata(path)
        .unwrap_or_else(|e| panic!("failed to stat {}: {e}", path.display()))
        .permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms)
        .unwrap_or_else(|e| panic!("failed to chmod {}: {e}", path.display()));
}

static STUB_CACHE_DIR: OnceLock<PathBuf> = OnceLock::new();

extern "C" fn cleanup_stub_cache_dir() {
    if let Some(dir) = STUB_CACHE_DIR.get()
        && fs::remove_dir_all(dir).is_err()
    {
        make_writable_recursive(dir);
        let _ = fs::remove_dir_all(dir);
    }
}

fn stub_cache_dir() -> &'static Path {
    STUB_CACHE_DIR.get_or_init(|| {
        let base = temp_base();
        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        for _ in 0..128 {
            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = base.join(format!("loom-stub-cache-{pid}-{nanos}-{seq}"));
            match fs::create_dir(&candidate) {
                Ok(()) => {
                    let canon = fs::canonicalize(&candidate).unwrap_or(candidate);
                    unsafe extern "C" {
                        fn atexit(cb: extern "C" fn()) -> i32;
                    }
                    unsafe {
                        atexit(cleanup_stub_cache_dir);
                    }
                    return canon;
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    panic!(
                        "failed to create stub cache dir {}: {err}",
                        candidate.display()
                    )
                }
            }
        }
        panic!("exhausted attempts to create stub cache dir");
    })
}

pub fn write_cached_stub(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap_or_else(|e| {
            panic!("failed to create parent dir {}: {e}", parent.display());
        });
    }
    let cache_dir = stub_cache_dir();
    let hash = sha256_bytes(content.as_bytes());
    let cached = cache_dir.join(&hash);
    if !cached.is_file() {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = cache_dir.join(format!("{hash}.{seq}.tmp"));
        fs::write(&tmp, content)
            .unwrap_or_else(|e| panic!("failed to write temp stub {}: {e}", tmp.display()));
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o555))
            .unwrap_or_else(|e| panic!("failed to chmod temp stub {}: {e}", tmp.display()));
        let _ = fs::hard_link(&tmp, &cached);
        let _ = fs::remove_file(&tmp);
    }
    if fs::symlink_metadata(path).is_ok() {
        let _ = fs::remove_file(path);
    }
    if fs::hard_link(&cached, path).is_err() {
        write_executable(path, content);
    }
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
