use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::util::{
    CmdResult, base64_decode, base64_encode, kill_pid, run_cmd, run_git, run_git_cwd, run_git_raw,
};

const LOCK_REF: &str = "refs/loom/lock";
const CLAIMS_REF_PREFIX: &str = "refs/loom/claims";
const NULL_SHA: &str = "0000000000000000000000000000000000000000";
const SCHEMA_VERSION: &str = "2";
const SCHEMA_REF: &str = "refs/loom/schema";

#[derive(Clone, Copy, PartialEq, Eq)]
enum DirMode {
    Create,
    Require,
    Optional,
}

#[derive(Clone, Debug)]
struct CoordConfig {
    lock_ttl: u64,
    lease_ttl: u64,
    lock_retries: u64,
    renew_interval: u64,
    lock_renew_interval: u64,
}

impl CoordConfig {
    fn from_env() -> Self {
        let lock_ttl = parse_env_int("LOOM_LOCK_TTL", 30, 2);
        let lease_ttl = parse_env_int("LOOM_LEASE_TTL", 3600, 1);
        let lock_retries = parse_env_int("LOOM_LOCK_RETRIES", 5, 1);
        let renew_interval = parse_env_int("LOOM_RENEW_INTERVAL", 1200, 1);
        let default_lri = (lock_ttl / 3).max(1);
        let mut lock_renew_interval = parse_env_int("LOOM_LOCK_RENEW_INTERVAL", default_lri, 1);
        if lock_renew_interval >= lock_ttl {
            lock_renew_interval = default_lri.max(1);
        }
        Self {
            lock_ttl,
            lease_ttl,
            lock_retries,
            renew_interval,
            lock_renew_interval,
        }
    }
}

fn parse_env_int(name: &str, default: u64, min: u64) -> u64 {
    match std::env::var(name) {
        Ok(raw) if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) => {
            raw.parse::<u64>().unwrap_or(default).max(min)
        }
        _ => default.max(min),
    }
}

struct CoordCtx {
    cfg: CoordConfig,
    subcommand: String,
    session_id: String,
    extra_args: String,
    repo_root: PathBuf,
    gitdir: PathBuf,
}

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn run_git_stdin(repo: &Path, args: &[&str], input: &[u8]) -> CmdResult {
    let Ok(mut child) = Command::new("git")
        .arg("-C")
        .arg(repo)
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

fn valid_identifier(v: &str) -> bool {
    if v.is_empty() || v.len() > 128 || v.contains("..") {
        return false;
    }
    let bytes = v.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn valid_slice_name(v: &str) -> bool {
    !v.is_empty() && !v.bytes().any(|b| b < 0x20 || b == 0x7f)
}

fn validate_session_id(subcommand: &str, v: &str) -> Result<(), i32> {
    if !valid_identifier(v) {
        eprintln!(
            "loom-coord {subcommand}: invalid session id (expected [A-Za-z0-9][A-Za-z0-9._-]{{0,127}}, no \"..\")"
        );
        return Err(1);
    }
    Ok(())
}

fn validate_slice_name(subcommand: &str, v: &str) -> Result<(), i32> {
    if !valid_slice_name(v) {
        eprintln!(
            "loom-coord {subcommand}: invalid slice name (must be non-empty with no newline/tab/control bytes)"
        );
        return Err(1);
    }
    Ok(())
}

fn validate_pid(subcommand: &str, v: &str) -> Result<i32, i32> {
    if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
        eprintln!("loom-coord {subcommand}: invalid pid (expected digits)");
        return Err(1);
    }
    if v.len() > 20 {
        eprintln!("loom-coord {subcommand}: pid too long");
        return Err(1);
    }
    v.parse::<i32>().map_err(|_| {
        eprintln!("loom-coord {subcommand}: invalid pid (expected digits)");
        1
    })
}

fn physical_dir(path: &Path) -> Result<PathBuf, i32> {
    let meta = fs::symlink_metadata(path).map_err(|_| 10)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(10);
    }
    fs::canonicalize(path).map_err(|_| 10)
}

fn state_dir_enter(gitdir: &Path, create: bool) -> Result<PathBuf, i32> {
    let git_phys = physical_dir(gitdir)?;
    let expected = git_phys.join("loom");
    let state_dir = gitdir.join("loom");

    match fs::symlink_metadata(&state_dir) {
        Err(e) if e.kind() == ErrorKind::NotFound => {
            if !create {
                return Err(20);
            }
            fs::create_dir(&state_dir).map_err(|_| 10)?;
        }
        Err(_) => return Err(10),
        Ok(m) => {
            if m.file_type().is_symlink() || !m.is_dir() {
                return Err(10);
            }
        }
    }
    let state_phys = physical_dir(&state_dir)?;
    if state_phys != expected {
        return Err(10);
    }
    Ok(state_phys)
}

fn with_session_dir<T, F>(gitdir: &Path, sid: &str, mode: DirMode, op: F) -> Result<T, i32>
where
    F: FnOnce(&Path) -> Result<T, i32>,
{
    if !valid_identifier(sid) {
        return Err(10);
    }
    let create = mode == DirMode::Create;
    let state_phys = state_dir_enter(gitdir, create)?;
    let entry = state_phys.join(format!("session-{sid}"));

    match fs::symlink_metadata(&entry) {
        Err(e) if e.kind() == ErrorKind::NotFound => {
            if !create {
                return Err(20);
            }
            fs::create_dir(&entry).map_err(|_| 10)?;
        }
        Err(_) => return Err(10),
        Ok(m) => {
            if m.file_type().is_symlink() || !m.is_dir() {
                return Err(10);
            }
        }
    }
    let session_phys = physical_dir(&entry)?;
    if session_phys != entry {
        return Err(10);
    }
    op(&session_phys)
}

fn session_child_regular_or_absent(path: &Path) -> Result<bool, i32> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(_) => Err(10),
        Ok(m) => {
            if m.file_type().is_symlink() || !m.is_file() {
                Err(10)
            } else {
                Ok(true)
            }
        }
    }
}

fn session_create_empty_child(session_dir: &Path, name: &str) -> Result<(), i32> {
    let child = session_dir.join(name);
    if session_child_regular_or_absent(&child)? {
        return Ok(());
    }
    match OpenOptions::new().write(true).create_new(true).open(&child) {
        Ok(_) => Ok(()),
        Err(_) => {
            if session_child_regular_or_absent(&child)? {
                Ok(())
            } else {
                Err(10)
            }
        }
    }
}

fn session_atomic_replace(session_dir: &Path, name: &str, bytes: &[u8]) -> Result<(), i32> {
    let child = session_dir.join(name);
    session_child_regular_or_absent(&child)?;
    let tmp = session_dir.join(format!("{name}.tmp.{}", std::process::id()));
    if fs::symlink_metadata(&tmp).is_ok() {
        return Err(10);
    }
    let write_res = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut f| f.write_all(bytes));
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
        return Err(10);
    }
    if fs::rename(&tmp, &child).is_err() {
        let _ = fs::remove_file(&tmp);
        return Err(10);
    }
    Ok(())
}

fn session_add_held_claim_op(session_dir: &Path, slice: &str) -> Result<(), i32> {
    session_create_empty_child(session_dir, "held-claims")?;
    let path = session_dir.join("held-claims");
    let existing = fs::read_to_string(&path).map_err(|_| 10)?;
    if existing.lines().any(|l| l == slice) {
        return Ok(());
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(slice);
    updated.push('\n');
    session_atomic_replace(session_dir, "held-claims", updated.as_bytes())
}

fn session_remove_held_claim_op(session_dir: &Path, slice: &str) -> Result<(), i32> {
    let path = session_dir.join("held-claims");
    if !session_child_regular_or_absent(&path)? {
        return Ok(());
    }
    let existing = fs::read_to_string(&path).map_err(|_| 10)?;
    let mut updated = String::new();
    for line in existing.lines() {
        if line != slice {
            updated.push_str(line);
            updated.push('\n');
        }
    }
    session_atomic_replace(session_dir, "held-claims", updated.as_bytes())
}

fn session_read_held_claims_op(session_dir: &Path) -> Result<Vec<String>, i32> {
    let path = session_dir.join("held-claims");
    if !session_child_regular_or_absent(&path)? {
        return Err(21);
    }
    let raw = fs::read_to_string(&path).map_err(|_| 10)?;
    Ok(raw
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.to_string())
        .collect())
}

fn session_write_process_state_op(
    session_dir: &Path,
    prefix: &str,
    pid: i32,
    start: &str,
) -> Result<(), i32> {
    session_atomic_replace(
        session_dir,
        &format!("{prefix}.pid"),
        format!("{pid}\n").as_bytes(),
    )?;
    let st_name = format!("{prefix}.starttime");
    if !start.is_empty() {
        session_atomic_replace(session_dir, &st_name, format!("{start}\n").as_bytes())
    } else {
        let st_path = session_dir.join(&st_name);
        session_child_regular_or_absent(&st_path)?;
        let _ = fs::remove_file(&st_path);
        Ok(())
    }
}

fn session_read_process_state_op(
    session_dir: &Path,
    prefix: &str,
) -> Result<(String, String), i32> {
    let pid_path = session_dir.join(format!("{prefix}.pid"));
    let st_path = session_dir.join(format!("{prefix}.starttime"));
    if !session_child_regular_or_absent(&pid_path)? {
        return Err(21);
    }
    session_child_regular_or_absent(&st_path)?;
    let pid = fs::read_to_string(&pid_path)
        .map_err(|_| 10)?
        .trim_end_matches(['\r', '\n'])
        .to_string();
    let st = if session_child_regular_or_absent(&st_path)? {
        fs::read_to_string(&st_path)
            .map_err(|_| 10)?
            .trim_end_matches(['\r', '\n'])
            .to_string()
    } else {
        String::new()
    };
    Ok((pid, st))
}

fn remove_session_dir(gitdir: &Path, sid: &str) -> Result<(), i32> {
    let rc = with_session_dir(gitdir, sid, DirMode::Optional, |session_dir| {
        for known in [
            "checkpoint",
            "held-claims",
            "session.pid",
            "session.starttime",
            "renewer.pid",
            "renewer.starttime",
        ] {
            let _ = fs::remove_file(session_dir.join(known));
        }
        if let Ok(entries) = fs::read_dir(session_dir) {
            for ent in entries.flatten() {
                if let Some(name) = ent.file_name().to_str()
                    && !name.starts_with('.')
                    && name.contains(".tmp.")
                {
                    let _ = fs::remove_file(ent.path());
                }
            }
        }
        let _ = fs::remove_dir(session_dir);
        Ok(())
    });
    match rc {
        Ok(()) | Err(20) => Ok(()),
        Err(e) => Err(e),
    }
}

fn read_ref_sha(repo: &Path, refname: &str) -> String {
    let res = run_git(repo, &["rev-parse", "--verify", refname]);
    if res.code == 0 {
        res.stdout
    } else {
        String::new()
    }
}

fn read_blob_raw(repo: &Path, sha: &str) -> Option<Vec<u8>> {
    let (code, bytes, _) = run_git_raw(repo, &["cat-file", "blob", sha]);
    if code == 0 { Some(bytes) } else { None }
}

fn split_tab_field(blob: &[u8], field_idx_1: usize) -> String {
    let text = String::from_utf8_lossy(blob);
    let first_line = text.lines().next().unwrap_or("");
    first_line
        .split('\t')
        .nth(field_idx_1.saturating_sub(1))
        .unwrap_or("")
        .to_string()
}

fn decode_lock_field(repo: &Path, sha: &str, field_idx_1: usize) -> String {
    read_blob_raw(repo, sha)
        .map(|b| split_tab_field(&b, field_idx_1))
        .unwrap_or_default()
}

fn make_lock_blob_for(repo: &Path, sid: &str) -> Option<String> {
    let payload = format!("{sid}\t{}\t{}\t\n", now_epoch(), std::process::id());
    let res = run_git_stdin(repo, &["hash-object", "-w", "--stdin"], payload.as_bytes());
    if res.code == 0 && !res.stdout.is_empty() {
        Some(res.stdout)
    } else {
        None
    }
}

fn process_starttime(pid: i32) -> String {
    let proc_stat = PathBuf::from(format!("/proc/{pid}/stat"));
    if proc_stat.is_file()
        && let Ok(content) = fs::read_to_string(&proc_stat)
    {
        for line in content.lines() {
            if let Some(last_paren) = line.rfind(')') {
                let rest = line.get(last_paren + 2..).unwrap_or("");
                let fields: Vec<&str> = rest.split_whitespace().collect();
                if fields.len() >= 20 {
                    return fields[19].to_string();
                }
            }
        }
        return String::new();
    }
    let pid_s = pid.to_string();
    let res = run_cmd("ps", &["-o", "lstart=", "-p", &pid_s], None);
    if res.code == 0 {
        res.stdout
    } else {
        String::new()
    }
}

fn wt_sid_match(porcelain: &str, sid: &str) -> Option<PathBuf> {
    if sid.is_empty() {
        return None;
    }
    let target = format!("wt-{sid}");
    for line in porcelain.lines() {
        if let Some(path) = line.strip_prefix("worktree ")
            && path.split('/').next_back() == Some(target.as_str())
        {
            return Some(PathBuf::from(path));
        }
    }
    None
}

fn claim_is_fresh(epoch: &str, lease_ttl: u64) -> bool {
    if epoch.is_empty() || !epoch.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    let Ok(ts) = epoch.parse::<u64>() else {
        return true;
    };
    let now = now_epoch();
    (now as i128 - ts as i128) < (lease_ttl as i128)
}

fn process_identity_alive(dir: &Path, prefix: &str) -> Result<(), i32> {
    let pid_path = dir.join(format!("{prefix}.pid"));
    let st_path = dir.join(format!("{prefix}.starttime"));
    if !session_child_regular_or_absent(&pid_path).map_err(|_| 1)? {
        return Err(1);
    }
    if !session_child_regular_or_absent(&st_path).map_err(|_| 1)? {
        return Err(1);
    }
    let pid_s = fs::read_to_string(&pid_path)
        .map_err(|_| 1)?
        .trim_end_matches(['\r', '\n'])
        .to_string();
    if pid_s.is_empty() || !pid_s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(1);
    }
    let pid: i32 = pid_s.parse().map_err(|_| 1)?;
    let sst = fs::read_to_string(&st_path)
        .map_err(|_| 1)?
        .trim_end_matches(['\r', '\n'])
        .to_string();
    if kill_pid(pid, 0) != 0 {
        return Err(1);
    }
    let cur_st = process_starttime(pid);
    if cur_st == sst { Ok(()) } else { Err(1) }
}

fn session_alive(gitdir: &Path, sid: &str) -> bool {
    with_session_dir(gitdir, sid, DirMode::Require, |d| {
        process_identity_alive(d, "session")
    })
    .is_ok()
}

fn renewer_alive(gitdir: &Path, sid: &str) -> bool {
    with_session_dir(gitdir, sid, DirMode::Require, |d| {
        process_identity_alive(d, "renewer")
    })
    .is_ok()
}

fn backoff_sleep(attempt: u64) {
    let millis = match attempt {
        0 => 200,
        1 => 400,
        2 => 800,
        3 => 1600,
        _ => 3200,
    };
    thread::sleep(Duration::from_millis(millis));
}

fn lock_acquire(ctx: &CoordCtx, sid: &str) -> Result<(), i32> {
    let mut attempt: u64 = 0;
    loop {
        let Some(new_sha) = make_lock_blob_for(&ctx.repo_root, sid) else {
            return Err(10);
        };
        if run_git(
            &ctx.repo_root,
            &["update-ref", LOCK_REF, &new_sha, NULL_SHA],
        )
        .code
            == 0
        {
            return Ok(());
        }
        let cur_sha = read_ref_sha(&ctx.repo_root, LOCK_REF);
        if !cur_sha.is_empty() {
            let h_ts = decode_lock_field(&ctx.repo_root, &cur_sha, 2);
            if !h_ts.is_empty()
                && h_ts.bytes().all(|b| b.is_ascii_digit())
                && let Ok(ts_val) = h_ts.parse::<u64>()
            {
                let elapsed = now_epoch() as i128 - ts_val as i128;
                if elapsed >= ctx.cfg.lock_ttl as i128 {
                    let Some(steal_sha) = make_lock_blob_for(&ctx.repo_root, sid) else {
                        return Err(10);
                    };
                    if run_git(
                        &ctx.repo_root,
                        &["update-ref", LOCK_REF, &steal_sha, &cur_sha],
                    )
                    .code
                        == 0
                    {
                        return Ok(());
                    }
                }
            }
        }
        attempt += 1;
        if attempt >= ctx.cfg.lock_retries {
            return Err(3);
        }
        backoff_sleep(attempt - 1);
    }
}

fn lock_verify_self(repo: &Path, lock_ttl: u64, sid: &str) -> Result<(), i32> {
    let sha = read_ref_sha(repo, LOCK_REF);
    if sha.is_empty() {
        return Err(5);
    }
    let Some(blob) = read_blob_raw(repo, &sha) else {
        return Err(10);
    };
    let h_sid = split_tab_field(&blob, 1);
    let h_ts = split_tab_field(&blob, 2);
    if h_sid.is_empty() || !valid_identifier(&h_sid) {
        return Err(10);
    }
    if h_ts.is_empty() || !h_ts.bytes().all(|b| b.is_ascii_digit()) {
        return Err(10);
    }
    let Ok(ts_val) = h_ts.parse::<u64>() else {
        return Err(10);
    };
    if h_sid != sid {
        return Err(5);
    }
    let now = now_epoch();
    if (now as i128 - ts_val as i128) < (lock_ttl as i128) {
        Ok(())
    } else {
        Err(5)
    }
}

fn lock_heartbeat(ctx: &CoordCtx, sid: &str) -> Result<(), i32> {
    lock_verify_self(&ctx.repo_root, ctx.cfg.lock_ttl, sid)?;
    let cur_sha = read_ref_sha(&ctx.repo_root, LOCK_REF);
    if cur_sha.is_empty() {
        return Err(5);
    }
    let Some(new_sha) = make_lock_blob_for(&ctx.repo_root, sid) else {
        return Err(10);
    };
    if run_git(
        &ctx.repo_root,
        &["update-ref", LOCK_REF, &new_sha, &cur_sha],
    )
    .code
        == 0
    {
        return Ok(());
    }
    lock_verify_self(&ctx.repo_root, ctx.cfg.lock_ttl, sid)
}

fn lock_release_if_self(repo: &Path, sid: &str) -> Result<(), i32> {
    let mut cur_sha = read_ref_sha(repo, LOCK_REF);
    if cur_sha.is_empty() {
        return Err(5);
    }
    let h_sid = decode_lock_field(repo, &cur_sha, 1);
    if h_sid != sid {
        return Err(5);
    }
    loop {
        if run_git(repo, &["update-ref", "-d", LOCK_REF, &cur_sha]).code == 0 {
            return Ok(());
        }
        cur_sha = read_ref_sha(repo, LOCK_REF);
        if cur_sha.is_empty() {
            return Ok(());
        }
        if decode_lock_field(repo, &cur_sha, 1) != sid {
            return Err(5);
        }
    }
}

fn slice_to_refname(repo: &Path, slice: &str) -> String {
    run_git_stdin(repo, &["hash-object", "--stdin"], slice.as_bytes()).stdout
}

fn claim_ref_for(repo: &Path, slice: &str) -> String {
    format!("{CLAIMS_REF_PREFIX}/{}", slice_to_refname(repo, slice))
}

fn make_claim_blob_for(repo: &Path, sid: &str, slice: &str) -> Option<String> {
    let b64 = base64_encode(slice.as_bytes());
    let payload = format!("{sid}\t{}\t{b64}\n", now_epoch());
    let res = run_git_stdin(repo, &["hash-object", "-w", "--stdin"], payload.as_bytes());
    if res.code == 0 && !res.stdout.is_empty() {
        Some(res.stdout)
    } else {
        None
    }
}

fn read_claim_sha(repo: &Path, slice: &str) -> String {
    let refpath = claim_ref_for(repo, slice);
    read_ref_sha(repo, &refpath)
}

fn decode_claim_field(repo: &Path, sha: &str, field_idx_1: usize) -> String {
    read_blob_raw(repo, sha)
        .map(|b| split_tab_field(&b, field_idx_1))
        .unwrap_or_default()
}

fn assert_session(ctx: &CoordCtx) -> Result<(), i32> {
    if ctx.session_id.is_empty() {
        eprintln!(
            "loom-coord {}: --session <id> required (or LOOM_SESSION_ID)",
            ctx.subcommand
        );
        return Err(1);
    }
    validate_session_id(&ctx.subcommand, &ctx.session_id)
}

fn assert_lock_held(ctx: &CoordCtx) -> Result<(), i32> {
    match lock_verify_self(&ctx.repo_root, ctx.cfg.lock_ttl, &ctx.session_id) {
        Ok(()) => Ok(()),
        Err(10) => {
            eprintln!("loom-coord {}: corrupt lock state", ctx.subcommand);
            Err(10)
        }
        Err(_) => {
            eprintln!(
                "loom-coord {}: precondition failed — lock not held by session {}",
                ctx.subcommand, ctx.session_id
            );
            Err(5)
        }
    }
}

fn check_or_set_schema(repo: &Path) -> Result<(), i32> {
    let mut cur_sha = read_ref_sha(repo, SCHEMA_REF);
    if cur_sha.is_empty() {
        let new_res = run_git_stdin(
            repo,
            &["hash-object", "-w", "--stdin"],
            SCHEMA_VERSION.as_bytes(),
        );
        if new_res.code != 0 || new_res.stdout.is_empty() {
            eprintln!("loom-coord: cannot create schema blob");
            return Err(10);
        }
        if run_git(repo, &["update-ref", SCHEMA_REF, &new_res.stdout, NULL_SHA]).code == 0 {
            return Ok(());
        }
        cur_sha = read_ref_sha(repo, SCHEMA_REF);
        if cur_sha.is_empty() {
            eprintln!("loom-coord: cannot initialize schema ref");
            return Err(10);
        }
    }
    let cur_ver = read_blob_raw(repo, &cur_sha)
        .map(|b| String::from_utf8_lossy(&b).to_string())
        .unwrap_or_default();
    if cur_ver != SCHEMA_VERSION {
        eprintln!(
            "loom-coord: ref schema v{cur_ver} found, expected v{SCHEMA_VERSION} — aborting (incompatible version)"
        );
        return Err(10);
    }
    Ok(())
}

fn cmd_lock_acquire(ctx: &CoordCtx) -> i32 {
    if let Err(c) = assert_session(ctx) {
        return c;
    }
    match lock_acquire(ctx, &ctx.session_id) {
        Ok(()) => {
            println!("acquired");
            0
        }
        Err(3) => {
            eprintln!(
                "loom-coord lock-acquire: lock busy after {} retries",
                ctx.cfg.lock_retries
            );
            3
        }
        Err(_) => {
            eprintln!("loom-coord lock-acquire: cannot create holder blob");
            10
        }
    }
}

fn cmd_lock_release(ctx: &CoordCtx) -> i32 {
    if let Err(c) = assert_session(ctx) {
        return c;
    }
    if lock_release_if_self(&ctx.repo_root, &ctx.session_id).is_err() {
        eprintln!(
            "loom-coord lock-release: lock not held by session {}",
            ctx.session_id
        );
        return 5;
    }
    0
}

fn cmd_lock_holder(ctx: &CoordCtx) -> i32 {
    let sha = read_ref_sha(&ctx.repo_root, LOCK_REF);
    if !sha.is_empty()
        && let Some(bytes) = read_blob_raw(&ctx.repo_root, &sha)
    {
        let _ = std::io::stdout().write_all(&bytes);
    }
    0
}

fn cmd_lock_verify(ctx: &CoordCtx) -> i32 {
    if let Err(c) = assert_session(ctx) {
        return c;
    }
    match lock_verify_self(&ctx.repo_root, ctx.cfg.lock_ttl, &ctx.session_id) {
        Ok(()) => {
            println!("held");
            0
        }
        Err(10) => {
            eprintln!("loom-coord lock-verify: cannot read holder");
            10
        }
        Err(_) => {
            eprintln!(
                "loom-coord lock-verify: lock not held by {}",
                ctx.session_id
            );
            5
        }
    }
}

fn cmd_claim(ctx: &CoordCtx) -> i32 {
    if let Err(c) = assert_session(ctx) {
        return c;
    }
    if let Err(c) = assert_lock_held(ctx) {
        return c;
    }
    let slice = ctx.extra_args.as_str();
    if slice.is_empty() {
        eprintln!("loom-coord claim: slice name required");
        return 1;
    }
    if let Err(c) = validate_slice_name(&ctx.subcommand, slice) {
        return c;
    }
    let state_rc = with_session_dir(&ctx.gitdir, &ctx.session_id, DirMode::Optional, |d| {
        session_child_regular_or_absent(&d.join("held-claims")).map(|_| ())
    });
    if !matches!(state_rc, Ok(()) | Err(20)) {
        eprintln!(
            "loom-coord claim: unsafe session state for {}",
            ctx.session_id
        );
        return 10;
    }

    let refpath = claim_ref_for(&ctx.repo_root, slice);
    let cur_sha = read_claim_sha(&ctx.repo_root, slice);
    if !cur_sha.is_empty() {
        let cur_sid = decode_claim_field(&ctx.repo_root, &cur_sha, 1);
        let cur_ts = decode_claim_field(&ctx.repo_root, &cur_sha, 2);
        if cur_sid == ctx.session_id {
            println!("claimed {slice} {} {cur_ts}", ctx.session_id);
            return 0;
        }
        if claim_is_fresh(&cur_ts, ctx.cfg.lease_ttl) {
            eprintln!("loom-coord claim: slice {slice} has live claim by {cur_sid}");
            return 4;
        }
        let Some(new_sha) = make_claim_blob_for(&ctx.repo_root, &ctx.session_id, slice) else {
            eprintln!("loom-coord claim: cannot create claim blob");
            return 10;
        };
        if run_git(
            &ctx.repo_root,
            &["update-ref", &refpath, &new_sha, &cur_sha],
        )
        .code
            != 0
        {
            eprintln!("loom-coord claim: slice {slice} claimed by another session");
            return 4;
        }
        if with_session_dir(&ctx.gitdir, &ctx.session_id, DirMode::Create, |d| {
            session_add_held_claim_op(d, slice)
        })
        .is_err()
        {
            eprintln!(
                "loom-coord claim: unsafe session state for {}",
                ctx.session_id
            );
            return 10;
        }
        println!("claimed {slice} {} {}", ctx.session_id, now_epoch());
        return 0;
    }

    let Some(new_sha) = make_claim_blob_for(&ctx.repo_root, &ctx.session_id, slice) else {
        eprintln!("loom-coord claim: cannot create claim blob");
        return 10;
    };
    if run_git(
        &ctx.repo_root,
        &["update-ref", &refpath, &new_sha, NULL_SHA],
    )
    .code
        != 0
    {
        eprintln!("loom-coord claim: slice {slice} claimed by another session");
        return 4;
    }
    if with_session_dir(&ctx.gitdir, &ctx.session_id, DirMode::Create, |d| {
        session_add_held_claim_op(d, slice)
    })
    .is_err()
    {
        eprintln!(
            "loom-coord claim: unsafe session state for {}",
            ctx.session_id
        );
        return 10;
    }
    println!("claimed {slice} {} {}", ctx.session_id, now_epoch());
    0
}

fn cmd_renew(ctx: &CoordCtx) -> i32 {
    if let Err(c) = assert_session(ctx) {
        return c;
    }
    let slice = ctx.extra_args.as_str();
    if slice.is_empty() {
        eprintln!("loom-coord renew: slice name required");
        return 1;
    }
    if let Err(c) = validate_slice_name(&ctx.subcommand, slice) {
        return c;
    }
    let refpath = claim_ref_for(&ctx.repo_root, slice);
    let cur_sha = read_claim_sha(&ctx.repo_root, slice);
    if cur_sha.is_empty() {
        eprintln!("loom-coord renew: no claim found for {slice}");
        return 5;
    }
    if decode_claim_field(&ctx.repo_root, &cur_sha, 1) != ctx.session_id {
        eprintln!(
            "loom-coord renew: slice {slice} not owned by {}",
            ctx.session_id
        );
        return 5;
    }
    let Some(new_sha) = make_claim_blob_for(&ctx.repo_root, &ctx.session_id, slice) else {
        eprintln!("loom-coord renew: cannot create claim blob");
        return 10;
    };
    if run_git(
        &ctx.repo_root,
        &["update-ref", &refpath, &new_sha, &cur_sha],
    )
    .code
        != 0
    {
        eprintln!("loom-coord renew: CAS failed for {slice} (concurrent update)");
        return 5;
    }
    println!("renewed {slice} {}", now_epoch());
    0
}

fn cmd_release_claim(ctx: &CoordCtx) -> i32 {
    if let Err(c) = assert_session(ctx) {
        return c;
    }
    if let Err(c) = assert_lock_held(ctx) {
        return c;
    }
    let slice = ctx.extra_args.as_str();
    if slice.is_empty() {
        eprintln!("loom-coord release-claim: slice name required");
        return 1;
    }
    if let Err(c) = validate_slice_name(&ctx.subcommand, slice) {
        return c;
    }
    let pre = with_session_dir(&ctx.gitdir, &ctx.session_id, DirMode::Optional, |d| {
        session_child_regular_or_absent(&d.join("held-claims")).map(|_| ())
    });
    if !matches!(pre, Ok(()) | Err(20)) {
        eprintln!(
            "loom-coord release-claim: unsafe session state for {}",
            ctx.session_id
        );
        return 10;
    }
    let refpath = claim_ref_for(&ctx.repo_root, slice);
    let cur_sha = read_claim_sha(&ctx.repo_root, slice);
    if !cur_sha.is_empty() {
        if decode_claim_field(&ctx.repo_root, &cur_sha, 1) != ctx.session_id {
            eprintln!(
                "loom-coord release-claim: slice {slice} not owned by {}",
                ctx.session_id
            );
            return 5;
        }
        let _ = run_git(&ctx.repo_root, &["update-ref", "-d", &refpath, &cur_sha]);
    }
    let rem = with_session_dir(&ctx.gitdir, &ctx.session_id, DirMode::Optional, |d| {
        session_remove_held_claim_op(d, slice)
    });
    if !matches!(rem, Ok(()) | Err(20)) {
        eprintln!(
            "loom-coord release-claim: unsafe session state for {}",
            ctx.session_id
        );
        return 10;
    }
    0
}

fn cmd_reclaim(ctx: &CoordCtx) -> i32 {
    if let Err(c) = assert_session(ctx) {
        return c;
    }
    if let Err(c) = assert_lock_held(ctx) {
        return c;
    }
    let slice = ctx.extra_args.as_str();
    if slice.is_empty() {
        eprintln!("loom-coord reclaim: slice name required");
        return 1;
    }
    if let Err(c) = validate_slice_name(&ctx.subcommand, slice) {
        return c;
    }
    let pre = with_session_dir(&ctx.gitdir, &ctx.session_id, DirMode::Optional, |d| {
        session_child_regular_or_absent(&d.join("held-claims")).map(|_| ())
    });
    if !matches!(pre, Ok(()) | Err(20)) {
        eprintln!(
            "loom-coord reclaim: unsafe session state for {}",
            ctx.session_id
        );
        return 10;
    }

    let refpath = claim_ref_for(&ctx.repo_root, slice);
    let cur_sha = read_claim_sha(&ctx.repo_root, slice);
    if cur_sha.is_empty() {
        eprintln!("loom-coord reclaim: no claim found for {slice}");
        return 5;
    }
    let cur_sid = decode_claim_field(&ctx.repo_root, &cur_sha, 1);
    let cur_ts = decode_claim_field(&ctx.repo_root, &cur_sha, 2);
    if cur_sid == ctx.session_id {
        eprintln!("loom-coord reclaim: already owner of {slice}");
        return 5;
    }
    if claim_is_fresh(&cur_ts, ctx.cfg.lease_ttl) {
        eprintln!("loom-coord reclaim: holder {cur_sid} of {slice} still has a fresh lease");
        return 6;
    }
    let Some(new_sha) = make_claim_blob_for(&ctx.repo_root, &ctx.session_id, slice) else {
        eprintln!("loom-coord reclaim: cannot create claim blob");
        return 10;
    };
    if run_git(
        &ctx.repo_root,
        &["update-ref", &refpath, &new_sha, &cur_sha],
    )
    .code
        != 0
    {
        eprintln!("loom-coord reclaim: CAS failed for {slice} — holder renewed (still alive)");
        return 4;
    }
    let _ = run_git(&ctx.repo_root, &["worktree", "prune"]);
    if valid_identifier(&cur_sid) {
        let wt_res = run_git(&ctx.repo_root, &["worktree", "list", "--porcelain"]);
        if let Some(wt_path) = wt_sid_match(&wt_res.stdout, &cur_sid)
            && wt_path.is_dir()
            && let Some(wt_s) = wt_path.to_str()
        {
            let _ = run_git(&ctx.repo_root, &["worktree", "remove", "-f", wt_s]);
        }
    }
    if with_session_dir(&ctx.gitdir, &ctx.session_id, DirMode::Create, |d| {
        session_add_held_claim_op(d, slice)
    })
    .is_err()
    {
        eprintln!(
            "loom-coord reclaim: unsafe session state for {}",
            ctx.session_id
        );
        return 10;
    }
    println!("reclaimed {slice}");
    0
}

fn cmd_list_claims(ctx: &CoordCtx) -> i32 {
    let prefix_slash = format!("{CLAIMS_REF_PREFIX}/");
    let refs = run_git(
        &ctx.repo_root,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            &prefix_slash,
        ],
    );
    for line in refs.stdout.lines() {
        let mut parts = line.split_whitespace();
        let Some(refname) = parts.next() else {
            continue;
        };
        let Some(sha) = parts.next() else {
            continue;
        };
        let Some(blob) = read_blob_raw(&ctx.repo_root, sha) else {
            continue;
        };
        let sid = split_tab_field(&blob, 1);
        if sid.is_empty() {
            continue;
        }
        let ts = split_tab_field(&blob, 2);
        let b64 = split_tab_field(&blob, 3);
        let mut decoded_slice = String::new();
        if !b64.is_empty()
            && let Some(raw) = base64_decode(&b64)
            && !raw.is_empty()
            && raw.iter().all(|b| (0x20..=0x7e).contains(b))
        {
            decoded_slice = String::from_utf8(raw).unwrap_or_default();
        }
        if decoded_slice.is_empty() {
            println!("{refname}\t{sid}\t{ts}");
        } else {
            println!("{decoded_slice}\t{sid}\t{ts}");
        }
    }
    0
}

fn mint_uuid() -> Option<String> {
    let res = run_cmd("uuidgen", &[], None);
    if res.code == 0 && !res.stdout.is_empty() {
        return Some(res.stdout.to_ascii_lowercase());
    }
    let mut f = fs::File::open("/dev/urandom").ok()?;
    let mut buf = [0u8; 16];
    f.read_exact(&mut buf).ok()?;
    Some(format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        buf[0],
        buf[1],
        buf[2],
        buf[3],
        buf[4],
        buf[5],
        buf[6],
        buf[7],
        buf[8],
        buf[9],
        buf[10],
        buf[11],
        buf[12],
        buf[13],
        buf[14],
        buf[15]
    ))
}

fn cmd_session_start(ctx: &CoordCtx) -> i32 {
    let sid = if ctx.session_id.is_empty() {
        match mint_uuid() {
            Some(u) if !u.is_empty() => u,
            _ => {
                eprintln!("loom-coord session-start: cannot mint uuid");
                return 10;
            }
        }
    } else {
        ctx.session_id.clone()
    };
    if let Err(c) = validate_session_id(&ctx.subcommand, &sid) {
        return c;
    }
    if with_session_dir(&ctx.gitdir, &sid, DirMode::Create, |d| {
        session_create_empty_child(d, "checkpoint")?;
        session_create_empty_child(d, "held-claims")
    })
    .is_err()
    {
        eprintln!("loom-coord session-start: unsafe session state for {sid}");
        return 10;
    }
    println!("{sid}");
    0
}

fn cmd_checkpoint_write(ctx: &CoordCtx) -> i32 {
    if let Err(c) = assert_session(ctx) {
        return c;
    }
    let bytes = if !ctx.extra_args.is_empty() {
        format!("{}\n", ctx.extra_args).into_bytes()
    } else {
        let mut buf = Vec::new();
        if std::io::stdin().read_to_end(&mut buf).is_err() {
            eprintln!(
                "loom-coord checkpoint-write: unsafe session state for {}",
                ctx.session_id
            );
            return 10;
        }
        buf
    };
    match with_session_dir(&ctx.gitdir, &ctx.session_id, DirMode::Require, |d| {
        session_atomic_replace(d, "checkpoint", &bytes)
    }) {
        Ok(()) => 0,
        Err(20) => {
            eprintln!(
                "loom-coord checkpoint-write: session {} not started",
                ctx.session_id
            );
            5
        }
        Err(_) => {
            eprintln!(
                "loom-coord checkpoint-write: unsafe session state for {}",
                ctx.session_id
            );
            10
        }
    }
}

fn cmd_checkpoint_read(ctx: &CoordCtx) -> i32 {
    if let Err(c) = assert_session(ctx) {
        return c;
    }
    let rc = with_session_dir(&ctx.gitdir, &ctx.session_id, DirMode::Optional, |d| {
        let p = d.join("checkpoint");
        if !session_child_regular_or_absent(&p)? {
            return Err(21);
        }
        fs::read(&p).map_err(|_| 10)
    });
    match rc {
        Ok(bytes) => {
            let _ = std::io::stdout().write_all(&bytes);
            0
        }
        Err(20) | Err(21) => 0,
        Err(_) => {
            eprintln!(
                "loom-coord checkpoint-read: unsafe session state for {}",
                ctx.session_id
            );
            10
        }
    }
}

fn cmd_session_bootstrap(ctx: &CoordCtx) -> i32 {
    if let Err(c) = assert_session(ctx) {
        return c;
    }
    let claims = match with_session_dir(&ctx.gitdir, &ctx.session_id, DirMode::Require, |d| {
        session_read_held_claims_op(d)
    }) {
        Ok(v) => v,
        Err(20) => {
            eprintln!(
                "loom-coord session-bootstrap: session {} not found",
                ctx.session_id
            );
            return 5;
        }
        Err(21) => Vec::new(),
        Err(_) => {
            eprintln!(
                "loom-coord session-bootstrap: unsafe session state for {}",
                ctx.session_id
            );
            return 10;
        }
    };

    if let Err(rc) = lock_acquire(ctx, &ctx.session_id) {
        if rc == 3 {
            eprintln!("loom-coord session-bootstrap: could not acquire lock");
            return 3;
        }
        eprintln!("loom-coord session-bootstrap: cannot create holder blob");
        return 10;
    }

    let mut hb_err: i32 = 0;
    for slice in &claims {
        if !valid_slice_name(slice) {
            continue;
        }
        if let Err(rc) = lock_heartbeat(ctx, &ctx.session_id) {
            hb_err = rc;
            break;
        }
        let refpath = claim_ref_for(&ctx.repo_root, slice);
        let cur_sha = read_claim_sha(&ctx.repo_root, slice);
        if !cur_sha.is_empty()
            && decode_claim_field(&ctx.repo_root, &cur_sha, 1) == ctx.session_id
            && let Some(new_sha) = make_claim_blob_for(&ctx.repo_root, &ctx.session_id, slice)
            && run_git(
                &ctx.repo_root,
                &["update-ref", &refpath, &new_sha, &cur_sha],
            )
            .code
                == 0
        {
            println!("renewed {slice} {}", now_epoch());
        }
    }
    if hb_err != 0 {
        eprintln!("loom-coord session-bootstrap: lock ownership lost during bootstrap");
        return if hb_err == 10 { 10 } else { 5 };
    }
    if lock_release_if_self(&ctx.repo_root, &ctx.session_id).is_err() {
        eprintln!("loom-coord session-bootstrap: lock ownership lost before release");
        return 5;
    }

    let ckpt = with_session_dir(&ctx.gitdir, &ctx.session_id, DirMode::Require, |d| {
        let p = d.join("checkpoint");
        if !session_child_regular_or_absent(&p)? {
            return Err(21);
        }
        fs::read_to_string(&p).map_err(|_| 10)
    });
    match ckpt {
        Ok(text) => {
            println!("checkpoint: {}", text.trim_end_matches('\n'));
        }
        Err(21) => {}
        Err(_) => {
            eprintln!(
                "loom-coord session-bootstrap: unsafe session state for {}",
                ctx.session_id
            );
            return 10;
        }
    }
    0
}

fn cmd_session_end(ctx: &CoordCtx) -> i32 {
    if let Err(c) = assert_session(ctx) {
        return c;
    }
    let claims = match with_session_dir(&ctx.gitdir, &ctx.session_id, DirMode::Optional, |d| {
        session_read_held_claims_op(d)
    }) {
        Ok(v) => v,
        Err(20) | Err(21) => Vec::new(),
        Err(_) => {
            eprintln!(
                "loom-coord session-end: unsafe session state for {}",
                ctx.session_id
            );
            return 10;
        }
    };

    if !claims.is_empty() {
        if let Err(rc) = lock_acquire(ctx, &ctx.session_id) {
            if rc == 3 {
                eprintln!("loom-coord session-end: could not acquire lock; claims not released");
                return 3;
            }
            eprintln!("loom-coord session-end: cannot create holder blob");
            return 10;
        }
        let mut hb_err = 0;
        for slice in &claims {
            if !valid_slice_name(slice) {
                continue;
            }
            if let Err(rc) = lock_heartbeat(ctx, &ctx.session_id) {
                hb_err = rc;
                break;
            }
            let refpath = claim_ref_for(&ctx.repo_root, slice);
            let cur_sha = read_claim_sha(&ctx.repo_root, slice);
            if !cur_sha.is_empty()
                && decode_claim_field(&ctx.repo_root, &cur_sha, 1) == ctx.session_id
            {
                let _ = run_git(&ctx.repo_root, &["update-ref", "-d", &refpath, &cur_sha]);
            }
        }
        if hb_err != 0 {
            eprintln!("loom-coord session-end: lock ownership lost; claims not fully released");
            return if hb_err == 10 { 10 } else { 5 };
        }
        if lock_release_if_self(&ctx.repo_root, &ctx.session_id).is_err() {
            eprintln!("loom-coord session-end: lock ownership lost before release");
            return 5;
        }
        if remove_session_dir(&ctx.gitdir, &ctx.session_id).is_err() {
            eprintln!(
                "loom-coord session-end: unsafe session state for {}",
                ctx.session_id
            );
            return 10;
        }
    } else if remove_session_dir(&ctx.gitdir, &ctx.session_id).is_err() {
        eprintln!(
            "loom-coord session-end: unsafe session state for {}",
            ctx.session_id
        );
        return 10;
    }
    0
}

fn cmd_cleanup(ctx: &CoordCtx) -> i32 {
    if state_dir_enter(&ctx.gitdir, true).is_err() {
        eprintln!("loom-coord cleanup: unsafe state root");
        return 10;
    }
    if !ctx.session_id.is_empty()
        && let Err(c) = validate_session_id(&ctx.subcommand, &ctx.session_id)
    {
        return c;
    }
    let _ = run_git(&ctx.repo_root, &["worktree", "prune"]);
    let cleanup_sid = if ctx.session_id.is_empty() {
        format!("cleanup-{}", std::process::id())
    } else {
        ctx.session_id.clone()
    };
    if let Err(rc) = lock_acquire(ctx, &cleanup_sid) {
        if rc == 3 {
            eprintln!("loom-coord cleanup: could not acquire lock; claims sweep skipped");
            return 3;
        }
        eprintln!("loom-coord cleanup: cannot create holder blob");
        return 10;
    }

    if let Ok(raw_sleep) = std::env::var("LOOM_COORD_TEST_CLEANUP_SLEEP")
        && let Ok(secs) = raw_sleep.trim().parse::<f64>()
        && secs > 0.0
    {
        thread::sleep(Duration::from_secs_f64(secs));
    }

    if let Err(rc) = lock_verify_self(&ctx.repo_root, ctx.cfg.lock_ttl, &cleanup_sid) {
        eprintln!("loom-coord cleanup: lock ownership lost before sweep");
        return if rc == 10 { 10 } else { 5 };
    }

    let mut swept: u64 = 0;
    let mut skipped: u64 = 0;
    let prefix_slash = format!("{CLAIMS_REF_PREFIX}/");
    let refs = run_git(
        &ctx.repo_root,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            &prefix_slash,
        ],
    );
    let wt_list = run_git(&ctx.repo_root, &["worktree", "list", "--porcelain"]).stdout;

    let mut hb_err = 0;
    for line in refs.stdout.lines() {
        let mut parts = line.split_whitespace();
        let Some(refname) = parts.next() else {
            continue;
        };
        let Some(sha) = parts.next() else {
            continue;
        };
        if let Err(rc) = lock_heartbeat(ctx, &cleanup_sid) {
            hb_err = rc;
            break;
        }
        let blob = read_blob_raw(&ctx.repo_root, sha).unwrap_or_default();
        let sid = split_tab_field(&blob, 1);
        let ts = split_tab_field(&blob, 2);
        if ts.is_empty()
            || !ts.bytes().all(|b| b.is_ascii_digit())
            || sid.is_empty()
            || !valid_identifier(&sid)
            || claim_is_fresh(&ts, ctx.cfg.lease_ttl)
        {
            skipped += 1;
            continue;
        }
        if run_git(&ctx.repo_root, &["update-ref", "-d", refname, sha]).code == 0 {
            if let Some(wt_path) = wt_sid_match(&wt_list, &sid)
                && wt_path.is_dir()
                && let Some(wt_s) = wt_path.to_str()
            {
                let _ = run_git(&ctx.repo_root, &["worktree", "remove", "-f", wt_s]);
            }
            let _ = remove_session_dir(&ctx.gitdir, &sid);
            swept += 1;
        } else {
            skipped += 1;
        }
    }

    if hb_err != 0 {
        eprintln!("loom-coord cleanup: lock ownership lost during sweep");
        return if hb_err == 10 { 10 } else { 5 };
    }
    if lock_release_if_self(&ctx.repo_root, &cleanup_sid).is_err() {
        eprintln!("loom-coord cleanup: lock ownership lost before release");
        return 5;
    }
    println!("swept {swept} dead claims; skipped {skipped} live claims");
    0
}

fn cmd_renewer_start(ctx: &CoordCtx) -> i32 {
    if let Err(c) = assert_session(ctx) {
        return c;
    }
    let state_rc = with_session_dir(&ctx.gitdir, &ctx.session_id, DirMode::Require, |d| {
        session_child_regular_or_absent(&d.join("held-claims")).map(|_| ())
    });
    match state_rc {
        Ok(()) => {}
        Err(20) => {
            eprintln!(
                "loom-coord renewer-start: session {} not found",
                ctx.session_id
            );
            return 5;
        }
        Err(_) => {
            eprintln!(
                "loom-coord renewer-start: unsafe session state for {}",
                ctx.session_id
            );
            return 10;
        }
    }

    let spid_raw = ctx.extra_args.as_str();
    if spid_raw.is_empty() {
        eprintln!("loom-coord renewer-start: <session-pid> required");
        return 1;
    }
    let Ok(spid) = validate_pid(&ctx.subcommand, spid_raw) else {
        return 1;
    };

    let sst = process_starttime(spid);
    if sst.is_empty() {
        eprintln!("loom-coord renewer-start: cannot read start-time for pid {spid}");
        return 10;
    }
    if with_session_dir(&ctx.gitdir, &ctx.session_id, DirMode::Require, |d| {
        session_write_process_state_op(d, "session", spid, &sst)
    })
    .is_err()
    {
        eprintln!(
            "loom-coord renewer-start: unsafe session state for {}",
            ctx.session_id
        );
        return 10;
    }

    if renewer_alive(&ctx.gitdir, &ctx.session_id) {
        println!("renewer-already-running");
        return 0;
    }

    let Ok(exe) = std::env::current_exe() else {
        eprintln!("loom-coord renewer-start: cannot locate loom binary");
        return 10;
    };
    let mut child = match Command::new(exe)
        .args([
            "coord",
            "_renewer-loop",
            &ctx.session_id,
            &ctx.repo_root.to_string_lossy(),
            &ctx.gitdir.to_string_lossy(),
            &ctx.cfg.renew_interval.to_string(),
            &ctx.cfg.lock_renew_interval.to_string(),
        ])
        .current_dir(&ctx.repo_root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => {
            eprintln!("loom-coord renewer-start: failed to spawn background renewer");
            return 10;
        }
    };

    let rpid = child.id() as i32;
    let rst = process_starttime(rpid);
    if with_session_dir(&ctx.gitdir, &ctx.session_id, DirMode::Require, |d| {
        session_write_process_state_op(d, "renewer", rpid, &rst)
    })
    .is_err()
    {
        kill_pid(rpid, 15);
        let _ = child.wait();
        eprintln!(
            "loom-coord renewer-start: unsafe session state for {}",
            ctx.session_id
        );
        return 10;
    }
    println!("renewer-started pid={rpid}");
    0
}

fn cmd_renewer_loop(args: &[String]) -> i32 {
    if args.len() < 5 {
        return 1;
    }
    let sid = &args[0];
    let repo_root = Path::new(&args[1]);
    let gitdir = Path::new(&args[2]);
    let interval: u64 = args[3].parse().unwrap_or(1200).max(1);
    let lock_interval: u64 = args[4].parse().unwrap_or(1).max(1);
    let lease_every = (interval / lock_interval).max(1);
    let mut tick: u64 = 0;

    while session_alive(gitdir, sid) {
        thread::sleep(Duration::from_secs(lock_interval));
        tick += 1;

        let lsha = read_ref_sha(repo_root, LOCK_REF);
        if !lsha.is_empty()
            && decode_lock_field(repo_root, &lsha, 1) == *sid
            && let Some(nlsha) = make_lock_blob_for(repo_root, sid)
        {
            let _ = run_git(repo_root, &["update-ref", LOCK_REF, &nlsha, &lsha]);
        }

        if tick.is_multiple_of(lease_every)
            && let Ok(claims) = with_session_dir(gitdir, sid, DirMode::Require, |d| {
                session_read_held_claims_op(d)
            })
        {
            for slice in claims {
                if slice.is_empty() || !valid_slice_name(&slice) {
                    continue;
                }
                let refpath = claim_ref_for(repo_root, &slice);
                let cur_sha = read_claim_sha(repo_root, &slice);
                if !cur_sha.is_empty()
                    && decode_claim_field(repo_root, &cur_sha, 1) == *sid
                    && let Some(new_sha) = make_claim_blob_for(repo_root, sid, &slice)
                {
                    let _ = run_git(repo_root, &["update-ref", &refpath, &new_sha, &cur_sha]);
                }
            }
        }
    }
    0
}

fn cmd_renewer_stop(ctx: &CoordCtx) -> i32 {
    if let Err(c) = assert_session(ctx) {
        return c;
    }
    let state = with_session_dir(&ctx.gitdir, &ctx.session_id, DirMode::Require, |d| {
        session_read_process_state_op(d, "renewer")
    });
    let (rpid_s, rst) = match state {
        Ok(v) => v,
        Err(20) => {
            eprintln!(
                "loom-coord renewer-stop: session {} not found",
                ctx.session_id
            );
            return 5;
        }
        Err(21) => {
            println!("no-renewer");
            return 0;
        }
        Err(_) => {
            eprintln!(
                "loom-coord renewer-stop: unsafe session state for {}",
                ctx.session_id
            );
            return 10;
        }
    };

    if rpid_s.is_empty() {
        println!("no-renewer");
        return 0;
    }
    if let Ok(rpid) = rpid_s.parse::<i32>()
        && kill_pid(rpid, 0) == 0
        && !rst.is_empty()
        && process_starttime(rpid) == rst
    {
        kill_pid(rpid, 15);
    }
    if with_session_dir(&ctx.gitdir, &ctx.session_id, DirMode::Require, |d| {
        let p = d.join("renewer.pid");
        let s = d.join("renewer.starttime");
        session_child_regular_or_absent(&p)?;
        session_child_regular_or_absent(&s)?;
        let _ = fs::remove_file(p);
        let _ = fs::remove_file(s);
        Ok(())
    })
    .is_err()
    {
        eprintln!(
            "loom-coord renewer-stop: unsafe session state for {}",
            ctx.session_id
        );
        return 10;
    }
    println!("renewer-stopped");
    0
}

pub fn main(args: &[String]) -> i32 {
    if args.is_empty() {
        eprintln!("loom-coord: no subcommand given");
        return 1;
    }
    let subcommand = args[0].clone();
    if subcommand == "_renewer-loop" {
        return cmd_renewer_loop(&args[1..]);
    }

    let mut session_id = std::env::var("LOOM_SESSION_ID").unwrap_or_default();
    let mut extra_parts: Vec<String> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        let a = &args[i];
        if a == "--session" {
            if i + 1 >= args.len() {
                eprintln!("loom-coord: --session requires a value");
                return 1;
            }
            session_id = args[i + 1].clone();
            i += 2;
        } else if let Some(val) = a.strip_prefix("--session=") {
            session_id = val.to_string();
            i += 1;
        } else {
            extra_parts.push(a.clone());
            i += 1;
        }
    }

    let top = run_git_cwd(&["rev-parse", "--show-toplevel"]);
    if top.code != 0 || top.stdout.is_empty() {
        eprintln!("loom-coord: not a git repo or git unavailable");
        return 10;
    }
    let repo_root = PathBuf::from(&top.stdout);
    let gd = run_git(&repo_root, &["rev-parse", "--git-dir"]);
    if gd.code != 0 || gd.stdout.is_empty() {
        eprintln!("loom-coord: cannot resolve git-dir");
        return 10;
    }
    let gd_path = Path::new(&gd.stdout);
    let gitdir = if gd_path.is_absolute() {
        gd_path.to_path_buf()
    } else {
        repo_root.join(gd_path)
    };

    let ctx = CoordCtx {
        cfg: CoordConfig::from_env(),
        subcommand,
        session_id,
        extra_args: extra_parts.join(" "),
        repo_root,
        gitdir,
    };

    if matches!(ctx.subcommand.as_str(), "lock-acquire" | "claim" | "renew")
        && let Err(c) = check_or_set_schema(&ctx.repo_root)
    {
        return c;
    }

    match ctx.subcommand.as_str() {
        "lock-acquire" => cmd_lock_acquire(&ctx),
        "lock-release" => cmd_lock_release(&ctx),
        "lock-holder" => cmd_lock_holder(&ctx),
        "lock-verify" => cmd_lock_verify(&ctx),
        "claim" => cmd_claim(&ctx),
        "renew" => cmd_renew(&ctx),
        "release-claim" => cmd_release_claim(&ctx),
        "reclaim" => cmd_reclaim(&ctx),
        "list-claims" => cmd_list_claims(&ctx),
        "session-start" => cmd_session_start(&ctx),
        "checkpoint-write" => cmd_checkpoint_write(&ctx),
        "checkpoint-read" => cmd_checkpoint_read(&ctx),
        "session-bootstrap" => cmd_session_bootstrap(&ctx),
        "session-end" => cmd_session_end(&ctx),
        "cleanup" => cmd_cleanup(&ctx),
        "renewer-start" => cmd_renewer_start(&ctx),
        "renewer-stop" => cmd_renewer_stop(&ctx),
        other => {
            eprintln!("loom-coord: unknown subcommand: {other}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifier_and_slice_grammar() {
        assert!(valid_identifier("ses-1.a_b"));
        assert!(!valid_identifier(""));
        assert!(!valid_identifier(".hidden"));
        assert!(!valid_identifier("a..b"));
        assert!(!valid_identifier("a/b"));
        assert!(!valid_identifier(&"a".repeat(129)));
        assert!(valid_identifier(&"a".repeat(128)));

        assert!(valid_slice_name("a..b"));
        assert!(valid_slice_name("slice:foo"));
        assert!(valid_slice_name("a/b"));
        assert!(!valid_slice_name(""));
        assert!(!valid_slice_name("a\nb"));
        assert!(!valid_slice_name("a\tb"));
    }

    #[test]
    fn wt_sid_match_checks_exact_last_segment() {
        let porcelain = "worktree /tmp/repo\nHEAD abc\n\nworktree /tmp/wt-ses-1\nHEAD def\n";
        assert_eq!(
            wt_sid_match(porcelain, "ses-1"),
            Some(PathBuf::from("/tmp/wt-ses-1"))
        );
        assert_eq!(wt_sid_match(porcelain, "ses"), None);
    }

    #[test]
    fn claim_freshness_fails_closed_on_unparseable_epoch() {
        assert!(claim_is_fresh("", 30));
        assert!(claim_is_fresh("abc", 30));
        assert!(!claim_is_fresh("0", 30));
        assert!(claim_is_fresh(&now_epoch().to_string(), 30));
    }
}
