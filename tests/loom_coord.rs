mod common;

use loom::util::{base64_encode, kill_pid};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const COORD_SHIM: &str = "plugins/loom/bin/loom-coord";
const NULL_SHA: &str = "0000000000000000000000000000000000000000";

const CLEARED_ENVS: &[&str] = &[
    "LOOM_SESSION_ID",
    "LOOM_LOCK_TTL",
    "LOOM_LEASE_TTL",
    "LOOM_LOCK_RETRIES",
    "LOOM_RENEW_INTERVAL",
    "LOOM_LOCK_RENEW_INTERVAL",
    "LOOM_COORD_TEST_CLEANUP_SLEEP",
    "LOOM_SHIM_DIR",
];

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_secs() as i64
}

fn git_env_isolated(repo: &Path, args: &[&str], stdin: Option<&[u8]>) -> common::CmdOutput {
    let repo_str = repo.to_string_lossy().into_owned();
    let mut full_args = Vec::with_capacity(args.len() + 2);
    full_args.push("-C");
    full_args.push(repo_str.as_str());
    full_args.extend_from_slice(args);
    let envs = [
        ("GIT_CONFIG_GLOBAL", Some("/dev/null")),
        ("GIT_CONFIG_SYSTEM", Some("/dev/null")),
        ("GIT_CONFIG_NOSYSTEM", Some("1")),
    ];
    common::run_cmd(Path::new("git"), &full_args, None, &envs, stdin)
}

fn git_hash_object_write(repo: &Path, bytes: &[u8]) -> String {
    let out = git_env_isolated(repo, &["hash-object", "-w", "--stdin"], Some(bytes));
    assert_eq!(
        out.status,
        0,
        "git hash-object -w failed in {}: {}",
        repo.display(),
        out.combined
    );
    out.trimmed_stdout().to_string()
}

fn merged_envs<'a>(extra: &'a [(&'a str, Option<&'a str>)]) -> Vec<(&'a str, Option<&'a str>)> {
    let mut envs: Vec<(&'a str, Option<&'a str>)> = CLEARED_ENVS
        .iter()
        .map(|&name| (name, None))
        .chain([
            ("GIT_CONFIG_GLOBAL", Some("/dev/null")),
            ("GIT_CONFIG_SYSTEM", Some("/dev/null")),
            ("GIT_CONFIG_NOSYSTEM", Some("1")),
        ])
        .collect();
    envs.extend_from_slice(extra);
    envs
}

struct CoordRepo {
    work: common::TempDir,
    repo: PathBuf,
}

impl CoordRepo {
    fn new(prefix: &str) -> Self {
        let work = common::TempDir::new(prefix);
        let repo = work.path().join("repo");
        fs::create_dir_all(&repo)
            .unwrap_or_else(|e| panic!("failed to create repo dir {}: {e}", repo.display()));
        common::init_seeded_repo(&repo);
        Self { work, repo }
    }

    fn repo(&self) -> &Path {
        &self.repo
    }

    fn work_dir(&self) -> &Path {
        self.work.path()
    }

    fn state_dir(&self) -> PathBuf {
        self.repo.join(".git/loom")
    }

    fn run_env(&self, args: &[&str], extra: &[(&str, Option<&str>)]) -> common::CmdOutput {
        let envs = merged_envs(extra);
        common::run_shim(COORD_SHIM, args, Some(&self.repo), &envs, None)
    }

    fn run(&self, args: &[&str]) -> common::CmdOutput {
        self.run_env(args, &[])
    }

    fn run_loom_env(&self, args: &[&str], extra: &[(&str, Option<&str>)]) -> common::CmdOutput {
        let mut full_args = Vec::with_capacity(args.len() + 1);
        full_args.push("coord");
        full_args.extend_from_slice(args);
        let envs = merged_envs(extra);
        common::run_loom(&full_args, Some(&self.repo), &envs, None)
    }

    fn session_env(
        &self,
        sid: &str,
        subcommand: &str,
        args: &[&str],
        extra: &[(&str, Option<&str>)],
    ) -> common::CmdOutput {
        let mut full_args = Vec::with_capacity(args.len() + 3);
        full_args.push(subcommand);
        full_args.extend_from_slice(args);
        full_args.push("--session");
        full_args.push(sid);
        let mut envs: Vec<(&str, Option<&str>)> = vec![
            ("LOOM_LOCK_TTL", Some("30")),
            ("LOOM_LOCK_RETRIES", Some("5")),
        ];
        envs.extend_from_slice(extra);
        self.run_env(&full_args, &envs)
    }

    fn session(&self, sid: &str, subcommand: &str, args: &[&str]) -> common::CmdOutput {
        self.session_env(sid, subcommand, args, &[])
    }

    fn lock_acquire_ok(&self, sid: &str, context: &str) {
        let out = self.run_env(
            &["lock-acquire", "--session", sid],
            &[("LOOM_LOCK_RETRIES", Some("3"))],
        );
        assert_status(&out, 0, context);
    }

    fn assert_read_only_parity(
        &self,
        args: &[&str],
        extra: &[(&str, Option<&str>)],
    ) -> common::CmdOutput {
        let shim = self.run_env(args, extra);
        let direct = self.run_loom_env(args, extra);
        assert_eq!(
            shim.status, direct.status,
            "shim vs direct status mismatch for {args:?}: shim={} ({:?}) vs direct={} ({:?})",
            shim.status, shim.combined, direct.status, direct.combined
        );
        assert_eq!(
            shim.stdout, direct.stdout,
            "shim vs direct stdout mismatch for {args:?}"
        );
        assert_eq!(
            shim.stderr, direct.stderr,
            "shim vs direct stderr mismatch for {args:?}"
        );
        shim
    }

    fn spawn_shim(&self, args: &[&str], extra: &[(&str, Option<&str>)]) -> ChildGuard {
        let bash = common::test_bash();
        let shim = common::repo_root().join(COORD_SHIM);
        let loom_bin = common::loom_bin();
        let loom_bin_str = loom_bin.to_string_lossy().into_owned();

        let mut cmd = Command::new(&bash);
        cmd.arg(&shim);
        cmd.args(args);
        cmd.current_dir(&self.repo);
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::null());
        cmd.stderr(Stdio::null());
        cmd.env("LOOM_BIN", &loom_bin_str);
        for &name in CLEARED_ENVS {
            cmd.env_remove(name);
        }
        cmd.env("GIT_CONFIG_GLOBAL", "/dev/null");
        cmd.env("GIT_CONFIG_SYSTEM", "/dev/null");
        cmd.env("GIT_CONFIG_NOSYSTEM", "1");
        for &(k, v) in extra {
            match v {
                Some(val) => {
                    cmd.env(k, val);
                }
                None => {
                    cmd.env_remove(k);
                }
            }
        }
        let child = cmd
            .spawn()
            .unwrap_or_else(|e| panic!("failed to spawn {}: {e}", shim.display()));
        ChildGuard { child: Some(child) }
    }

    fn add_worktree(&self, wt_path: &Path) -> common::CmdOutput {
        let wt_str = wt_path.to_string_lossy().into_owned();
        common::git(&self.repo, &["worktree", "add", "-q", &wt_str, "HEAD"])
    }

    fn add_worktree_must(&self, wt_path: &Path) {
        let out = self.add_worktree(wt_path);
        assert_eq!(
            out.status,
            0,
            "git worktree add {} failed: {}",
            wt_path.display(),
            out.combined
        );
    }

    fn git_lock_sha(&self) -> Option<String> {
        let out = common::git(&self.repo, &["rev-parse", "--verify", "refs/loom/lock"]);
        if out.status == 0 {
            let s = out.trimmed_stdout().to_string();
            if s.is_empty() { None } else { Some(s) }
        } else {
            None
        }
    }

    fn holder_sid(&self) -> Option<String> {
        let sha = self.git_lock_sha()?;
        let out = common::git(&self.repo, &["cat-file", "blob", &sha]);
        if out.status != 0 {
            return None;
        }
        let first_line = out.stdout.lines().next().unwrap_or("");
        Some(first_line.split('\t').next().unwrap_or("").to_string())
    }

    fn plant_lock_holder(&self, sid: &str, ts: i64) {
        let payload = format!("{sid}\t{ts}\t{}\t\n", std::process::id());
        let sha = git_hash_object_write(&self.repo, payload.as_bytes());
        let out = common::git(&self.repo, &["update-ref", "refs/loom/lock", &sha]);
        assert_eq!(
            out.status, 0,
            "git update-ref refs/loom/lock failed: {}",
            out.combined
        );
    }

    fn make_live_holder(&self, sid: &str) {
        self.plant_lock_holder(sid, now_epoch());
    }

    fn make_dead_holder(&self, sid: &str, epoch: i64) {
        self.plant_lock_holder(sid, epoch);
    }

    fn slice_to_refname(&self, slice: &str) -> String {
        let out = git_env_isolated(
            &self.repo,
            &["hash-object", "--stdin"],
            Some(slice.as_bytes()),
        );
        assert_eq!(
            out.status, 0,
            "git hash-object --stdin failed for slice {:?}: {}",
            slice, out.combined
        );
        out.trimmed_stdout().to_string()
    }

    fn claim_ref_sha(&self, slice: &str) -> Option<String> {
        let encoded = self.slice_to_refname(slice);
        let refname = format!("refs/loom/claims/{encoded}");
        let out = common::git(&self.repo, &["rev-parse", "--verify", &refname]);
        if out.status == 0 {
            let s = out.trimmed_stdout().to_string();
            if s.is_empty() { None } else { Some(s) }
        } else {
            None
        }
    }

    fn claim_field(&self, slice: &str, idx: usize) -> Option<String> {
        let sha = self.claim_ref_sha(slice)?;
        let out = common::git(&self.repo, &["cat-file", "blob", &sha]);
        if out.status != 0 {
            return None;
        }
        let first_line = out.stdout.lines().next().unwrap_or("");
        Some(first_line.split('\t').nth(idx).unwrap_or("").to_string())
    }

    fn claim_sid(&self, slice: &str) -> Option<String> {
        self.claim_field(slice, 0)
    }

    fn claim_ts(&self, slice: &str) -> Option<i64> {
        self.claim_field(slice, 1)?.parse::<i64>().ok()
    }

    fn plant_claim_ref(&self, slice: &str, sid: &str, ts: i64) {
        let encoded = self.slice_to_refname(slice);
        let b64 = base64_encode(slice.as_bytes());
        let payload = format!("{sid}\t{ts}\t{b64}\n");
        let sha = git_hash_object_write(&self.repo, payload.as_bytes());
        let refname = format!("refs/loom/claims/{encoded}");
        let out = common::git(&self.repo, &["update-ref", &refname, &sha]);
        assert_eq!(
            out.status, 0,
            "git update-ref {refname} failed: {}",
            out.combined
        );
    }

    fn plant_claim_ref_raw(&self, slice: &str, content: &[u8]) {
        let encoded = self.slice_to_refname(slice);
        let sha = git_hash_object_write(&self.repo, content);
        let refname = format!("refs/loom/claims/{encoded}");
        let out = common::git(&self.repo, &["update-ref", &refname, &sha]);
        assert_eq!(
            out.status, 0,
            "git update-ref {refname} failed: {}",
            out.combined
        );
    }
}

struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn from_child(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn pid(&self) -> i32 {
        self.child.as_ref().expect("child present").id() as i32
    }

    fn is_running(&mut self) -> bool {
        let Some(child) = self.child.as_mut() else {
            return false;
        };
        matches!(child.try_wait(), Ok(None))
    }

    fn wait_status(&mut self) -> i32 {
        let child = self.child.take().expect("child already awaited");
        let status = child
            .wait_with_output()
            .expect("failed waiting on child")
            .status;
        status.code().unwrap_or(1)
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn is_pid_alive(pid: i32) -> bool {
    pid > 0 && kill_pid(pid, 0) == 0
}

fn pid_is_session_renewer(pid: i32, sid: &str) -> bool {
    if !is_pid_alive(pid) {
        return false;
    }
    let pid_str = pid.to_string();
    let out = common::run_cmd(
        Path::new("ps"),
        &["-o", "args=", "-p", &pid_str],
        None,
        &[],
        None,
    );
    out.status == 0 && out.stdout.contains("_renewer-loop") && out.stdout.contains(sid)
}

struct RenewerGuard<'a> {
    ctx: &'a CoordRepo,
    entries: Vec<(String, Option<i32>)>,
}

impl<'a> RenewerGuard<'a> {
    fn new(ctx: &'a CoordRepo) -> Self {
        Self {
            ctx,
            entries: Vec::new(),
        }
    }

    fn track(&mut self, sid: &str, pid: Option<i32>) {
        self.entries.push((sid.to_string(), pid));
    }

    fn track_from_file(&mut self, sid: &str) -> i32 {
        let pid_path = self
            .ctx
            .state_dir()
            .join(format!("session-{sid}/renewer.pid"));
        let raw = fs::read_to_string(&pid_path)
            .unwrap_or_else(|e| panic!("failed reading {}: {e}", pid_path.display()));
        let pid = raw
            .trim()
            .parse::<i32>()
            .unwrap_or_else(|e| panic!("invalid renewer pid {:?}: {e}", raw));
        self.track(sid, Some(pid));
        pid
    }
}

impl Drop for RenewerGuard<'_> {
    fn drop(&mut self) {
        for (sid, maybe_pid) in &self.entries {
            let _ = self.ctx.session(sid, "renewer-stop", &[]);
            if let Some(pid) = *maybe_pid
                && pid_is_session_renewer(pid, sid)
            {
                let _ = kill_pid(pid, 15);
                let deadline = Instant::now() + Duration::from_millis(500);
                while Instant::now() < deadline && pid_is_session_renewer(pid, sid) {
                    std::thread::sleep(Duration::from_millis(25));
                }
                if pid_is_session_renewer(pid, sid) {
                    let _ = kill_pid(pid, 9);
                }
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ManifestEntry {
    Dir,
    File(Vec<u8>),
    Symlink(PathBuf),
}

fn collect_manifest(root: &Path, cur: &Path, out: &mut BTreeMap<PathBuf, ManifestEntry>) {
    let mut entries: Vec<_> = fs::read_dir(cur)
        .unwrap_or_else(|e| panic!("read_dir {} failed: {e}", cur.display()))
        .map(|r| r.expect("read_dir entry"))
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .expect("relative to root")
            .to_path_buf();
        let meta = fs::symlink_metadata(&path)
            .unwrap_or_else(|e| panic!("lstat {} failed: {e}", path.display()));
        if meta.file_type().is_symlink() {
            let target = fs::read_link(&path)
                .unwrap_or_else(|e| panic!("read_link {} failed: {e}", path.display()));
            out.insert(rel, ManifestEntry::Symlink(target));
        } else if meta.is_dir() {
            out.insert(rel, ManifestEntry::Dir);
            collect_manifest(root, &path, out);
        } else {
            let bytes =
                fs::read(&path).unwrap_or_else(|e| panic!("read {} failed: {e}", path.display()));
            out.insert(rel, ManifestEntry::File(bytes));
        }
    }
}

fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, ManifestEntry> {
    let mut map = BTreeMap::new();
    collect_manifest(root, root, &mut map);
    map
}

struct VictimTree {
    root: PathBuf,
    before: BTreeMap<PathBuf, ManifestEntry>,
}

impl VictimTree {
    fn capture(root: PathBuf) -> Self {
        let before = snapshot_tree(&root);
        Self { root, before }
    }

    fn make_session(ctx: &CoordRepo, sid: &str, name: &str) -> Self {
        let victim = ctx.work_dir().join(name);
        fs::create_dir_all(victim.join("nested")).expect("mkdir victim nested");
        fs::create_dir_all(ctx.state_dir()).expect("mkdir state_dir");
        common::write_file(&victim.join("checkpoint"), "victim checkpoint\n");
        common::write_file(&victim.join("held-claims"), "victim claim\n");
        common::write_file(&victim.join("session.pid"), "victim session pid\n");
        common::write_file(&victim.join("session.starttime"), "victim session start\n");
        common::write_file(&victim.join("renewer.pid"), "victim renewer pid\n");
        common::write_file(&victim.join("renewer.starttime"), "victim renewer start\n");
        common::write_file(&victim.join("nested/sentinel"), "nested sentinel\n");
        symlink(&victim, ctx.state_dir().join(format!("session-{sid}")))
            .expect("symlink victim session");
        Self::capture(victim)
    }

    fn assert_unchanged(&self) {
        let after = snapshot_tree(&self.root);
        assert_eq!(
            after,
            self.before,
            "victim tree {} was mutated!",
            self.root.display()
        );
    }
}

fn assert_status(out: &common::CmdOutput, expected: i32, context: &str) {
    assert_eq!(
        out.status, expected,
        "{context}: expected exit {expected}, got {}\nstdout: {}\nstderr: {}",
        out.status, out.stdout, out.stderr
    );
}

fn file_has_exact_line(path: &Path, line: &str) -> bool {
    let Ok(raw) = fs::read_to_string(path) else {
        return false;
    };
    raw.lines().any(|l| l == line)
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if pred() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn not_a_repo_run(args: &[&str]) -> common::CmdOutput {
    let notrepo = common::TempDir::new("loom-coord-notrepo");
    let ceiling = notrepo
        .path()
        .parent()
        .expect("temp dir has parent")
        .to_string_lossy()
        .into_owned();
    let extra = [
        ("GIT_DIR", None),
        ("GIT_WORK_TREE", None),
        ("GIT_COMMON_DIR", None),
        ("GIT_INDEX_FILE", None),
        ("GIT_CEILING_DIRECTORIES", Some(ceiling.as_str())),
    ];
    let envs = merged_envs(&extra);
    let shim = common::run_shim(COORD_SHIM, args, Some(notrepo.path()), &envs, None);
    let mut direct_args = Vec::with_capacity(args.len() + 1);
    direct_args.push("coord");
    direct_args.extend_from_slice(args);
    let direct = common::run_loom(&direct_args, Some(notrepo.path()), &envs, None);
    assert_eq!(
        shim.status, direct.status,
        "shim vs direct status mismatch outside repo for {args:?}: shim={} vs direct={}",
        shim.status, direct.status
    );
    shim
}

fn install_claims_abort_hook(repo: &Path) {
    let hook = repo.join(".git/hooks/reference-transaction");
    common::write_executable(
        &hook,
        "#!/bin/sh\nif [ \"$1\" = \"prepared\" ]; then\n    _abort=0\n    while IFS=' ' read -r _o _n _r; do\n        case \"$_r\" in\n        refs/loom/claims/*) _abort=1 ;;\n        esac\n    done\n    [ \"$_abort\" -eq 1 ] && exit 1\nfi\nexit 0\n",
    );
}

// ---------------------------------------------------------------------------
// L1 — Lock: atomic acquire on free lock
// ---------------------------------------------------------------------------

#[test]
fn l1_lock_acquire_on_free_lock_exits_0_and_records_self() {
    let ctx = CoordRepo::new("loom-coord-l1");
    let out = ctx.run_env(
        &["lock-acquire", "--session", "ses-L1"],
        &[("LOOM_LOCK_RETRIES", Some("3"))],
    );
    assert_status(&out, 0, "L1 lock-acquire");
    assert_eq!(out.trimmed_stdout(), "acquired");
    assert_eq!(ctx.holder_sid().as_deref(), Some("ses-L1"));

    // Direct `loom coord` parity on an isolated repo
    let direct_ctx = CoordRepo::new("loom-coord-l1-direct");
    let d_acq = direct_ctx.run_loom_env(
        &["lock-acquire", "--session", "ses-L1"],
        &[("LOOM_LOCK_RETRIES", Some("3"))],
    );
    assert_status(&d_acq, 0, "L1 direct lock-acquire");
    assert_eq!(d_acq.trimmed_stdout(), "acquired");
    assert_eq!(direct_ctx.holder_sid().as_deref(), Some("ses-L1"));
    let d_ver = direct_ctx.run_loom_env(&["lock-verify", "--session", "ses-L1"], &[]);
    assert_status(&d_ver, 0, "L1 direct lock-verify");
    assert_eq!(d_ver.trimmed_stdout(), "held");
    let d_rel = direct_ctx.run_loom_env(&["lock-release", "--session", "ses-L1"], &[]);
    assert_status(&d_rel, 0, "L1 direct lock-release");
    assert_eq!(direct_ctx.git_lock_sha(), None);
}

// ---------------------------------------------------------------------------
// L2 — Lock: contention against a LIVE holder -> exit 3, holder unchanged
// ---------------------------------------------------------------------------

#[test]
fn l2_lock_acquire_vs_live_holder_exits_3_and_preserves_holder() {
    let ctx = CoordRepo::new("loom-coord-l2");
    ctx.make_live_holder("ses-live-L2");
    let out = ctx.run_env(
        &["lock-acquire", "--session", "ses-contender-L2"],
        &[
            ("LOOM_LOCK_TTL", Some("9999")),
            ("LOOM_LOCK_RETRIES", Some("2")),
        ],
    );
    assert_status(&out, 3, "L2 lock-acquire vs live holder");
    assert_eq!(ctx.holder_sid().as_deref(), Some("ses-live-L2"));
}

// ---------------------------------------------------------------------------
// L3 — Lock: stale dead holder -> force-clear and acquire (positive)
// ---------------------------------------------------------------------------

#[test]
fn l3_lock_acquire_vs_dead_stale_holder_exits_0_and_steals() {
    let ctx = CoordRepo::new("loom-coord-l3");
    ctx.make_dead_holder("ses-dead-L3", 0);
    let out = ctx.run_env(
        &["lock-acquire", "--session", "ses-contender-L3"],
        &[
            ("LOOM_LOCK_TTL", Some("0")),
            ("LOOM_LOCK_RETRIES", Some("3")),
        ],
    );
    assert_status(&out, 0, "L3 lock-acquire vs dead holder");
    assert_eq!(out.trimmed_stdout(), "acquired");
    assert_eq!(ctx.holder_sid().as_deref(), Some("ses-contender-L3"));
}

// ---------------------------------------------------------------------------
// L4 — Lock: live holder NOT cleared even past TTL (negative)
// ---------------------------------------------------------------------------

#[test]
fn l4_lock_holder_with_fresh_stamp_within_ttl_is_not_cleared() {
    let ctx = CoordRepo::new("loom-coord-l4");
    ctx.make_live_holder("ses-live-L4");
    let out = ctx.run_env(
        &["lock-acquire", "--session", "ses-contender-L4"],
        &[
            ("LOOM_LOCK_TTL", Some("9999")),
            ("LOOM_LOCK_RETRIES", Some("2")),
        ],
    );
    assert_status(&out, 3, "L4 lock-acquire vs fresh holder");
    assert_eq!(ctx.holder_sid().as_deref(), Some("ses-live-L4"));
}

// ---------------------------------------------------------------------------
// L5 — Lock: mutual exclusion under concurrent stale reclaim (10x)
// ---------------------------------------------------------------------------

#[test]
fn l5_concurrent_stale_reclaim_exactly_one_winner_looped_10x() {
    let ctx = CoordRepo::new("loom-coord-l5");
    for i in 0..10 {
        ctx.make_dead_holder("ses-dead-L5", 0);

        let (out_a, out_b) = std::thread::scope(|s| {
            let ta = s.spawn(|| {
                ctx.run_env(
                    &["lock-acquire", "--session", "ses-A-L5"],
                    &[
                        ("LOOM_LOCK_TTL", Some("5")),
                        ("LOOM_LOCK_RETRIES", Some("5")),
                    ],
                )
            });
            let tb = s.spawn(|| {
                ctx.run_env(
                    &["lock-acquire", "--session", "ses-B-L5"],
                    &[
                        ("LOOM_LOCK_TTL", Some("5")),
                        ("LOOM_LOCK_RETRIES", Some("5")),
                    ],
                )
            });
            (ta.join().expect("thread A"), tb.join().expect("thread B"))
        });

        let zeros = usize::from(out_a.status == 0) + usize::from(out_b.status == 0);
        assert_eq!(
            zeros, 1,
            "iteration {i}: expected exactly 1 winner, got exit_a={} ({}) exit_b={} ({})",
            out_a.status, out_a.combined, out_b.status, out_b.combined
        );

        let winner_holder = ctx.holder_sid();
        if out_a.status == 0 {
            assert_eq!(
                winner_holder.as_deref(),
                Some("ses-A-L5"),
                "iteration {i}: A won but holder={winner_holder:?}"
            );
        } else {
            assert_eq!(
                winner_holder.as_deref(),
                Some("ses-B-L5"),
                "iteration {i}: B won but holder={winner_holder:?}"
            );
        }

        let _ = common::git(ctx.repo(), &["update-ref", "-d", "refs/loom/lock"]);
    }
}

// ---------------------------------------------------------------------------
// L6 — Lock: second acquire returns 3 while first held; lock-verify confirms
// ---------------------------------------------------------------------------

#[test]
fn l6_second_lock_acquire_returns_3_while_first_held_and_verify_confirms() {
    let ctx = CoordRepo::new("loom-coord-l6");
    let a = ctx.run_env(
        &["lock-acquire", "--session", "ses-A-L6"],
        &[("LOOM_LOCK_RETRIES", Some("3"))],
    );
    assert_status(&a, 0, "L6 A acquire");

    let b = ctx.run_env(
        &["lock-acquire", "--session", "ses-B-L6"],
        &[
            ("LOOM_LOCK_TTL", Some("9999")),
            ("LOOM_LOCK_RETRIES", Some("2")),
        ],
    );
    assert_status(&b, 3, "L6 B acquire");

    let va = ctx.run(&["lock-verify", "--session", "ses-A-L6"]);
    assert_status(&va, 0, "L6 verify A");
    assert_eq!(va.trimmed_stdout(), "held");

    let vb = ctx.run(&["lock-verify", "--session", "ses-B-L6"]);
    assert_status(&vb, 5, "L6 verify B");
}

// ---------------------------------------------------------------------------
// L7 — Lock: lock-verify cases
// ---------------------------------------------------------------------------

#[test]
fn l7a_lock_verify_while_a_holds_returns_0_for_a_and_5_for_b() {
    let ctx = CoordRepo::new("loom-coord-l7a");
    let acq = ctx.run_env(
        &["lock-acquire", "--session", "ses-A-L7"],
        &[("LOOM_LOCK_RETRIES", Some("3"))],
    );
    assert_status(&acq, 0, "L7a acquire");

    let va = ctx.assert_read_only_parity(&["lock-verify", "--session", "ses-A-L7"], &[]);
    assert_status(&va, 0, "L7a verify A");
    assert_eq!(va.trimmed_stdout(), "held");

    let vb = ctx.assert_read_only_parity(&["lock-verify", "--session", "ses-B-L7"], &[]);
    assert_status(&vb, 5, "L7a verify B");

    assert_eq!(ctx.holder_sid().as_deref(), Some("ses-A-L7"));
}

#[test]
fn l7b_lock_verify_with_no_lock_exits_5() {
    let ctx = CoordRepo::new("loom-coord-l7b");
    let out = ctx.assert_read_only_parity(&["lock-verify", "--session", "ses-A-L7b"], &[]);
    assert_status(&out, 5, "L7b lock-verify with no lock");
}

#[test]
fn l7c_lock_verify_outside_repo_exits_10() {
    let out = not_a_repo_run(&["lock-verify", "--session", "ses-A-L7c"]);
    assert_status(&out, 10, "L7c lock-verify outside repo");
}

// ---------------------------------------------------------------------------
// L8 — Lock: release by non-holder -> exit 5, lock intact
// ---------------------------------------------------------------------------

#[test]
fn l8_lock_release_by_non_holder_exits_5_and_keeps_lock() {
    let ctx = CoordRepo::new("loom-coord-l8");
    let acq = ctx.run_env(
        &["lock-acquire", "--session", "ses-A-L8"],
        &[("LOOM_LOCK_RETRIES", Some("3"))],
    );
    assert_status(&acq, 0, "L8 acquire");

    let rel = ctx.run(&["lock-release", "--session", "ses-other-L8"]);
    assert_status(&rel, 5, "L8 release by non-holder");
    assert_eq!(ctx.holder_sid().as_deref(), Some("ses-A-L8"));
}

// ---------------------------------------------------------------------------
// L9 — Lock: release delete-CAS refuses if ref was changed by another holder
// ---------------------------------------------------------------------------

#[test]
fn l9_lock_release_delete_cas_refuses_when_ref_changed_by_another_holder() {
    let ctx = CoordRepo::new("loom-coord-l9");
    let acq = ctx.run_env(
        &["lock-acquire", "--session", "ses-A-L9"],
        &[("LOOM_LOCK_RETRIES", Some("3"))],
    );
    assert_status(&acq, 0, "L9 acquire");

    ctx.make_live_holder("ses-B-L9");

    let rel = ctx.run(&["lock-release", "--session", "ses-A-L9"]);
    assert_status(&rel, 5, "L9 release after steal");
    assert_eq!(ctx.holder_sid().as_deref(), Some("ses-B-L9"));
}

// ---------------------------------------------------------------------------
// C1 — Claim: free slice
// ---------------------------------------------------------------------------

#[test]
fn c1_claim_free_slice_exits_0_and_updates_registry_and_held_claims() {
    let ctx = CoordRepo::new("loom-coord-c1");
    let acq = ctx.run_env(
        &["lock-acquire", "--session", "ses-C1"],
        &[("LOOM_LOCK_RETRIES", Some("3"))],
    );
    assert_status(&acq, 0, "C1 lock-acquire");

    let clm = ctx.run(&["claim", "slice-X", "--session", "ses-C1"]);
    assert_status(&clm, 0, "C1 claim");
    assert!(
        clm.stdout.contains("claimed slice-X"),
        "unexpected stdout: {}",
        clm.stdout
    );
    assert_eq!(ctx.claim_sid("slice-X").as_deref(), Some("ses-C1"));
    assert!(file_has_exact_line(
        &ctx.state_dir().join("session-ses-C1/held-claims"),
        "slice-X"
    ));

    // Direct `loom coord` parity on second repo
    let direct_ctx = CoordRepo::new("loom-coord-c1-direct");
    assert_status(
        &direct_ctx.run_loom_env(
            &["lock-acquire", "--session", "ses-C1"],
            &[("LOOM_LOCK_RETRIES", Some("3"))],
        ),
        0,
        "C1 direct lock-acquire",
    );
    let d_clm = direct_ctx.run_loom_env(&["claim", "slice-X", "--session", "ses-C1"], &[]);
    assert_status(&d_clm, 0, "C1 direct claim");
    assert!(d_clm.stdout.contains("claimed slice-X"));
    assert_eq!(direct_ctx.claim_sid("slice-X").as_deref(), Some("ses-C1"));
    let d_ren = direct_ctx.run_loom_env(&["renew", "slice-X", "--session", "ses-C1"], &[]);
    assert_status(&d_ren, 0, "C1 direct renew");
    assert!(d_ren.stdout.contains("renewed slice-X"));
    let d_rel = direct_ctx.run_loom_env(&["release-claim", "slice-X", "--session", "ses-C1"], &[]);
    assert_status(&d_rel, 0, "C1 direct release-claim");
    assert_eq!(direct_ctx.claim_ref_sha("slice-X"), None);
}

// ---------------------------------------------------------------------------
// C2 — Claim: check-then-act: live peer claim -> exit 4
// ---------------------------------------------------------------------------

#[test]
fn c2_claim_with_live_peer_exits_4_and_leaves_registry_unchanged() {
    let ctx = CoordRepo::new("loom-coord-c2");
    let wt_path = ctx.work_dir().join("wt-ses-peer-C2");
    ctx.add_worktree_must(&wt_path);

    common::write_file(
        &ctx.state_dir().join("session-ses-peer-C2/held-claims"),
        "slice-Y\n",
    );
    ctx.plant_claim_ref("slice-Y", "ses-peer-C2", now_epoch());

    ctx.make_live_holder("ses-us-C2");
    common::write_file(&ctx.state_dir().join("session-ses-us-C2/checkpoint"), "");
    common::write_file(&ctx.state_dir().join("session-ses-us-C2/held-claims"), "");

    let out = ctx.run(&["claim", "slice-Y", "--session", "ses-us-C2"]);
    assert_status(&out, 4, "C2 claim with live peer");
    assert_eq!(ctx.claim_sid("slice-Y").as_deref(), Some("ses-peer-C2"));
}

// ---------------------------------------------------------------------------
// C3 — Claim: re-affirm own claim -> idempotent exit 0
// ---------------------------------------------------------------------------

#[test]
fn c3_claim_own_already_held_slice_is_idempotent_exit_0() {
    let ctx = CoordRepo::new("loom-coord-c3");
    ctx.lock_acquire_ok("ses-C3", "C3 lock-acquire");
    assert_status(
        &ctx.run(&["claim", "slice-Z", "--session", "ses-C3"]),
        0,
        "C3 first claim",
    );
    assert_status(
        &ctx.run(&["claim", "slice-Z", "--session", "ses-C3"]),
        0,
        "C3 second claim",
    );
}

// ---------------------------------------------------------------------------
// C4 — Claim: without lock -> exit 5
// ---------------------------------------------------------------------------

#[test]
fn c4_claim_without_holding_lock_exits_5() {
    let ctx = CoordRepo::new("loom-coord-c4");
    common::write_file(&ctx.state_dir().join("session-ses-C4/checkpoint"), "");
    common::write_file(&ctx.state_dir().join("session-ses-C4/held-claims"), "");

    let out = ctx.assert_read_only_parity(&["claim", "slice-W", "--session", "ses-C4"], &[]);
    assert_status(&out, 5, "C4 claim without lock");
}

// ---------------------------------------------------------------------------
// R1 — Renew: updates epoch and pid
// ---------------------------------------------------------------------------

#[test]
fn r1_renew_advances_epoch_and_updates_claim() {
    let ctx = CoordRepo::new("loom-coord-r1");
    ctx.lock_acquire_ok("ses-R1", "R1 lock-acquire");
    assert_status(
        &ctx.run(&["claim", "slice-R", "--session", "ses-R1"]),
        0,
        "R1 claim",
    );

    let before_epoch = ctx.claim_ts("slice-R").expect("claim ts before renew");
    std::thread::sleep(Duration::from_millis(1100));
    let ren = ctx.run(&["renew", "slice-R", "--session", "ses-R1"]);
    assert_status(&ren, 0, "R1 renew");
    assert!(
        ren.stdout.contains("renewed slice-R"),
        "unexpected renew stdout: {}",
        ren.stdout
    );

    let after_epoch = ctx.claim_ts("slice-R").expect("claim ts after renew");
    assert!(
        after_epoch >= before_epoch,
        "expected after_epoch ({after_epoch}) >= before_epoch ({before_epoch})"
    );
}

#[test]
fn r1b_renew_by_non_owner_exits_5() {
    let ctx = CoordRepo::new("loom-coord-r1b");
    ctx.lock_acquire_ok("ses-R1b-owner", "R1b lock-acquire");
    assert_status(
        &ctx.run(&["claim", "slice-R1b", "--session", "ses-R1b-owner"]),
        0,
        "R1b claim",
    );
    let out =
        ctx.assert_read_only_parity(&["renew", "slice-R1b", "--session", "ses-R1b-other"], &[]);
    assert_status(&out, 5, "R1b renew by non-owner");
}

// ---------------------------------------------------------------------------
// RC1 — release-claim: removes line and held-claims entry
// ---------------------------------------------------------------------------

#[test]
fn rc1_release_claim_removes_ref_and_held_claims_entry() {
    let ctx = CoordRepo::new("loom-coord-rc1");
    ctx.lock_acquire_ok("ses-RC1", "RC1 lock-acquire");
    assert_status(
        &ctx.run(&["claim", "slice-RC", "--session", "ses-RC1"]),
        0,
        "RC1 claim",
    );

    let rel = ctx.run(&["release-claim", "slice-RC", "--session", "ses-RC1"]);
    assert_status(&rel, 0, "RC1 release-claim");
    assert_eq!(ctx.claim_ref_sha("slice-RC"), None);
    assert!(!file_has_exact_line(
        &ctx.state_dir().join("session-ses-RC1/held-claims"),
        "slice-RC"
    ));
}

// ---------------------------------------------------------------------------
// RCL1 — reclaim: stale dead peer -> reclaim (positive); live peer -> exit 6
// ---------------------------------------------------------------------------

#[test]
fn rcl1_reclaim_dead_peer_claim_exits_0_and_transfers_ownership() {
    let ctx = CoordRepo::new("loom-coord-rcl1");
    ctx.plant_claim_ref("slice-RCL", "ses-dead-RCL1", 0);

    assert_status(
        &ctx.run_env(
            &["lock-acquire", "--session", "ses-us-RCL1"],
            &[("LOOM_LOCK_RETRIES", Some("3"))],
        ),
        0,
        "RCL1 lock-acquire",
    );

    let out = ctx.run(&["reclaim", "slice-RCL", "--session", "ses-us-RCL1"]);
    assert_status(&out, 0, "RCL1 reclaim");
    assert_eq!(out.trimmed_stdout(), "reclaimed slice-RCL");
    assert_eq!(ctx.claim_sid("slice-RCL").as_deref(), Some("ses-us-RCL1"));

    // Direct `loom coord` parity on second repo
    let direct_ctx = CoordRepo::new("loom-coord-rcl1-direct");
    direct_ctx.plant_claim_ref("slice-RCL", "ses-dead-RCL1", 0);
    assert_status(
        &direct_ctx.run_loom_env(
            &["lock-acquire", "--session", "ses-us-RCL1"],
            &[("LOOM_LOCK_RETRIES", Some("3"))],
        ),
        0,
        "RCL1 direct lock-acquire",
    );
    let d_rec = direct_ctx.run_loom_env(&["reclaim", "slice-RCL", "--session", "ses-us-RCL1"], &[]);
    assert_status(&d_rec, 0, "RCL1 direct reclaim");
    assert_eq!(d_rec.trimmed_stdout(), "reclaimed slice-RCL");
    assert_eq!(
        direct_ctx.claim_sid("slice-RCL").as_deref(),
        Some("ses-us-RCL1")
    );
}

#[test]
fn rcl1b_reclaim_live_peer_claim_exits_6_and_leaves_claim_unchanged() {
    let ctx = CoordRepo::new("loom-coord-rcl1b");
    let live_sid = "ses-live-RCL1b";
    let wt_path = ctx.work_dir().join(format!("wt-{live_sid}"));
    ctx.add_worktree_must(&wt_path);

    ctx.plant_claim_ref("slice-RCLb", live_sid, now_epoch());

    ctx.lock_acquire_ok("ses-us-RCL1b", "RCL1b lock-acquire");

    let out = ctx.run(&["reclaim", "slice-RCLb", "--session", "ses-us-RCL1b"]);
    assert_status(&out, 6, "RCL1b reclaim live peer");
    assert_eq!(ctx.claim_sid("slice-RCLb").as_deref(), Some(live_sid));
}

// ---------------------------------------------------------------------------
// S1 — Per-session state: session-start, checkpoint, held-claims
// ---------------------------------------------------------------------------

#[test]
fn s1_session_start_prints_uuid_and_creates_session_dir() {
    let ctx = CoordRepo::new("loom-coord-s1");
    let out = ctx.run(&["session-start"]);
    assert_status(&out, 0, "S1 session-start");
    let sid = out.trimmed_stdout();
    assert!(!sid.is_empty(), "expected non-empty uuid on stdout");
    let sess_dir = ctx.state_dir().join(format!("session-{sid}"));
    assert!(
        sess_dir.is_dir(),
        "expected session dir {}",
        sess_dir.display()
    );
    assert!(sess_dir.join("checkpoint").is_file());
    assert!(sess_dir.join("held-claims").is_file());

    // Direct `loom coord` parity on second repo
    let direct_ctx = CoordRepo::new("loom-coord-s1-direct");
    let d_out = direct_ctx.run_loom_env(&["session-start"], &[]);
    assert_status(&d_out, 0, "S1 direct session-start");
    let d_sid = d_out.trimmed_stdout();
    assert!(!d_sid.is_empty());
    let d_dir = direct_ctx.state_dir().join(format!("session-{d_sid}"));
    assert!(d_dir.join("checkpoint").is_file());
    assert!(d_dir.join("held-claims").is_file());
    assert_status(
        &direct_ctx.run_loom_env(
            &["checkpoint-write", "direct-ckpt", "--session", d_sid],
            &[],
        ),
        0,
        "S1 direct checkpoint-write",
    );
    let d_cr = direct_ctx.run_loom_env(&["checkpoint-read", "--session", d_sid], &[]);
    assert_status(&d_cr, 0, "S1 direct checkpoint-read");
    assert_eq!(d_cr.trimmed_stdout(), "direct-ckpt");
    let d_boot = direct_ctx.run_loom_env(&["session-bootstrap", "--session", d_sid], &[]);
    assert_status(&d_boot, 0, "S1 direct session-bootstrap");
    assert!(d_boot.stdout.contains("checkpoint: direct-ckpt"));
    assert_status(
        &direct_ctx.run_loom_env(&["session-end", "--session", d_sid], &[]),
        0,
        "S1 direct session-end",
    );
    assert!(!d_dir.exists());
}

#[test]
fn s1b_checkpoint_write_read_round_trip() {
    let ctx = CoordRepo::new("loom-coord-s1b");
    assert_status(
        &ctx.run(&["session-start", "--session", "ses-S1b"]),
        0,
        "S1b session-start",
    );
    assert_status(
        &ctx.run(&[
            "checkpoint-write",
            "next: implement slice-foo",
            "--session",
            "ses-S1b",
        ]),
        0,
        "S1b checkpoint-write",
    );
    let out = ctx.assert_read_only_parity(&["checkpoint-read", "--session", "ses-S1b"], &[]);
    assert_status(&out, 0, "S1b checkpoint-read");
    assert_eq!(out.trimmed_stdout(), "next: implement slice-foo");
}

#[test]
fn s1c_claim_updates_held_claims_in_session_dir() {
    let ctx = CoordRepo::new("loom-coord-s1c");
    assert_status(
        &ctx.run(&["session-start", "--session", "ses-S1c"]),
        0,
        "S1c session-start",
    );
    ctx.lock_acquire_ok("ses-S1c", "S1c lock-acquire");
    assert_status(
        &ctx.run(&["claim", "slice-S1c", "--session", "ses-S1c"]),
        0,
        "S1c claim",
    );
    assert!(file_has_exact_line(
        &ctx.state_dir().join("session-ses-S1c/held-claims"),
        "slice-S1c"
    ));
}

// ---------------------------------------------------------------------------
// SB1 — Restart re-adoption via session-bootstrap
// ---------------------------------------------------------------------------

#[test]
fn sb1_session_bootstrap_readopts_claims_and_renews_leases() {
    let ctx = CoordRepo::new("loom-coord-sb1");
    let sid = "ses-SB1";
    let wt_path = ctx.work_dir().join(format!("wt-{sid}"));
    ctx.add_worktree_must(&wt_path);

    assert_status(
        &ctx.run(&["session-start", "--session", sid]),
        0,
        "SB1 session-start",
    );
    ctx.lock_acquire_ok(sid, "SB1 lock-acquire");
    assert_status(
        &ctx.run(&["claim", "slice-SB1a", "--session", sid]),
        0,
        "SB1 claim a",
    );
    assert_status(
        &ctx.run(&["claim", "slice-SB1b", "--session", sid]),
        0,
        "SB1 claim b",
    );
    assert_status(
        &ctx.run(&["lock-release", "--session", sid]),
        0,
        "SB1 lock-release",
    );

    let old_epoch = ctx.claim_ts("slice-SB1a").expect("old epoch");
    std::thread::sleep(Duration::from_millis(1100));

    let boot = ctx.run(&["session-bootstrap", "--session", sid]);
    assert_status(&boot, 0, "SB1 session-bootstrap");
    assert!(
        boot.stdout.contains("renewed slice-SB1a"),
        "{}",
        boot.stdout
    );
    assert!(
        boot.stdout.contains("renewed slice-SB1b"),
        "{}",
        boot.stdout
    );

    let new_epoch = ctx.claim_ts("slice-SB1a").expect("new epoch");
    assert!(new_epoch >= old_epoch);

    let wt_list = common::git(ctx.repo(), &["worktree", "list", "--porcelain"]);
    assert_status(&wt_list, 0, "worktree list");
    assert!(wt_list.stdout.contains(sid));
}

// ---------------------------------------------------------------------------
// CU1 — Cleanup: dead session swept, live session untouched
// ---------------------------------------------------------------------------

#[test]
fn cu1_cleanup_sweeps_dead_session_leaves_live_session_intact() {
    let ctx = CoordRepo::new("loom-coord-cu1");
    let live_sid = "ses-live-CU1";
    let dead_sid = "ses-dead-CU1";

    let wt_live = ctx.work_dir().join(format!("wt-{live_sid}"));
    ctx.add_worktree_must(&wt_live);

    let wt_dead = ctx.work_dir().join(format!("wt-{dead_sid}"));
    ctx.add_worktree_must(&wt_dead);
    fs::remove_dir_all(&wt_dead).expect("remove dead worktree dir");

    ctx.plant_claim_ref("slice-live", live_sid, now_epoch());
    ctx.plant_claim_ref("slice-dead", dead_sid, 0);

    common::write_file(
        &ctx.state_dir()
            .join(format!("session-{live_sid}/checkpoint")),
        "",
    );
    common::write_file(
        &ctx.state_dir()
            .join(format!("session-{dead_sid}/checkpoint")),
        "",
    );

    ctx.make_dead_holder(dead_sid, 0);

    let out = ctx.run_env(&["cleanup"], &[("LOOM_LOCK_TTL", Some("0"))]);
    assert_status(&out, 0, "CU1 cleanup");
    assert!(out.stdout.contains("swept 1"), "stdout: {}", out.stdout);

    assert_eq!(ctx.claim_ref_sha("slice-dead"), None);
    assert_eq!(ctx.claim_sid("slice-live").as_deref(), Some(live_sid));

    assert!(!ctx.state_dir().join(format!("session-{dead_sid}")).is_dir());
    assert!(ctx.state_dir().join(format!("session-{live_sid}")).is_dir());

    // Direct `loom coord` parity on second repo
    let direct_ctx = CoordRepo::new("loom-coord-cu1-direct");
    direct_ctx.plant_claim_ref("slice-dead", dead_sid, 0);
    common::write_file(
        &direct_ctx
            .state_dir()
            .join(format!("session-{dead_sid}/checkpoint")),
        "",
    );
    direct_ctx.make_dead_holder(dead_sid, 0);
    let d_out = direct_ctx.run_loom_env(&["cleanup"], &[("LOOM_LOCK_TTL", Some("0"))]);
    assert_status(&d_out, 0, "CU1 direct cleanup");
    assert!(d_out.stdout.contains("swept 1"), "{}", d_out.stdout);
    assert_eq!(direct_ctx.claim_ref_sha("slice-dead"), None);
    assert!(
        !direct_ctx
            .state_dir()
            .join(format!("session-{dead_sid}"))
            .is_dir()
    );
}

// ---------------------------------------------------------------------------
// FC1 — Fail-closed: outside a repo -> exit 10
// ---------------------------------------------------------------------------

#[test]
fn fc1_lock_acquire_outside_repo_exits_10() {
    let out = not_a_repo_run(&["lock-acquire", "--session", "ses-FC1"]);
    assert_status(&out, 10, "FC1 lock-acquire outside repo");
}

#[test]
fn fc1b_claim_outside_repo_exits_10() {
    let out = not_a_repo_run(&["claim", "slice-FC1b", "--session", "ses-FC1b"]);
    assert_status(&out, 10, "FC1b claim outside repo");
}

// ---------------------------------------------------------------------------
// U1 — Usage: missing --session and unknown subcommand
// ---------------------------------------------------------------------------

#[test]
fn u1_lock_acquire_without_session_exits_1() {
    let ctx = CoordRepo::new("loom-coord-u1");
    let out = ctx.assert_read_only_parity(&["lock-acquire"], &[]);
    assert_status(&out, 1, "U1 lock-acquire without --session");
}

#[test]
fn u1b_claim_without_session_exits_1() {
    let ctx = CoordRepo::new("loom-coord-u1b");
    let out = ctx.assert_read_only_parity(&["claim", "slice-U1b"], &[]);
    assert_status(&out, 1, "U1b claim without --session");
}

#[test]
fn u1c_unknown_subcommand_exits_1() {
    let ctx = CoordRepo::new("loom-coord-u1c");
    let out = ctx.assert_read_only_parity(&["nonexistent-subcommand", "--session", "ses-U1c"], &[]);
    assert_status(&out, 1, "U1c unknown subcommand");
}

// ---------------------------------------------------------------------------
// NEG-F1 — exact first-field match: sibling "auth-v2" survives "v2" op
// ---------------------------------------------------------------------------

#[test]
fn neg_f1_claiming_v2_does_not_touch_auth_v2_registry_row() {
    let ctx = CoordRepo::new("loom-coord-neg-f1");
    let sibling_sid = "ses-authv2-owner";
    let wt_path = ctx.work_dir().join(format!("wt-{sibling_sid}"));
    ctx.add_worktree_must(&wt_path);
    ctx.plant_claim_ref("auth-v2", sibling_sid, now_epoch());

    ctx.lock_acquire_ok("ses-v2-owner", "NEG-F1 lock-acquire");
    assert_status(
        &ctx.run(&["claim", "v2", "--session", "ses-v2-owner"]),
        0,
        "NEG-F1 claim v2",
    );

    assert_eq!(ctx.claim_sid("auth-v2").as_deref(), Some(sibling_sid));
    assert_eq!(ctx.claim_sid("v2").as_deref(), Some("ses-v2-owner"));
    let v2_sha = ctx.claim_ref_sha("v2").expect("v2 ref sha");
    let authv2_sha = ctx.claim_ref_sha("auth-v2").expect("auth-v2 ref sha");
    assert_ne!(v2_sha, authv2_sha);
}

#[test]
fn neg_f1b_release_claim_v2_does_not_remove_auth_v2() {
    let ctx = CoordRepo::new("loom-coord-neg-f1b");
    let sibling_sid = "ses-authv2-owner-b";
    let wt_path = ctx.work_dir().join(format!("wt-{sibling_sid}"));
    ctx.add_worktree_must(&wt_path);
    ctx.plant_claim_ref("auth-v2", sibling_sid, now_epoch());
    ctx.plant_claim_ref("v2", "ses-v2-b", now_epoch());

    ctx.make_live_holder("ses-v2-b");
    common::write_file(
        &ctx.state_dir().join("session-ses-v2-b/held-claims"),
        "v2\n",
    );

    assert_status(
        &ctx.run(&["release-claim", "v2", "--session", "ses-v2-b"]),
        0,
        "NEG-F1b release-claim v2",
    );
    assert_eq!(ctx.claim_sid("auth-v2").as_deref(), Some(sibling_sid));
    assert_eq!(ctx.claim_ref_sha("v2"), None);
}

// ---------------------------------------------------------------------------
// NEG-F2 — lock-less cleanup does not mutate claims
// ---------------------------------------------------------------------------

#[test]
fn neg_f2_cleanup_with_live_lock_holder_exits_nonzero_and_leaves_claims_unchanged() {
    let ctx = CoordRepo::new("loom-coord-neg-f2");
    ctx.plant_claim_ref("slice-A", "ses-A", 1000);
    ctx.plant_claim_ref("slice-B", "ses-B", 1000);
    let before_a = ctx.claim_ref_sha("slice-A");
    let before_b = ctx.claim_ref_sha("slice-B");

    ctx.make_live_holder("ses-lockowner-F2");

    let out = ctx.run_env(
        &["cleanup"],
        &[
            ("LOOM_LOCK_TTL", Some("9999")),
            ("LOOM_LOCK_RETRIES", Some("2")),
        ],
    );
    assert_ne!(
        out.status, 0,
        "expected cleanup to fail under lock contention"
    );
    assert_eq!(ctx.claim_ref_sha("slice-A"), before_a);
    assert_eq!(ctx.claim_ref_sha("slice-B"), before_b);
}

// ---------------------------------------------------------------------------
// NEG-F4 — substring-collision: dead "ses-foo" not falsely alive via "ses-foo-bar"
// ---------------------------------------------------------------------------

#[test]
fn neg_f4_dead_ses_foo_not_reported_alive_because_live_ses_foo_bar_exists() {
    let ctx = CoordRepo::new("loom-coord-neg-f4");
    let live_sid = "ses-foo-bar";
    let wt_path = ctx.work_dir().join(format!("wt-{live_sid}"));
    ctx.add_worktree_must(&wt_path);

    ctx.plant_claim_ref("slice-F4", "ses-foo", 0);

    ctx.lock_acquire_ok("ses-reclaimer-F4", "NEG-F4 lock-acquire");

    let out = ctx.run(&["reclaim", "slice-F4", "--session", "ses-reclaimer-F4"]);
    assert_status(&out, 0, "NEG-F4 reclaim");
    assert_eq!(out.trimmed_stdout(), "reclaimed slice-F4");
    assert_eq!(
        ctx.claim_sid("slice-F4").as_deref(),
        Some("ses-reclaimer-F4")
    );
}

// ---------------------------------------------------------------------------
// NEG-F6 — orphan worktree dir still on disk IS removed by cleanup
// ---------------------------------------------------------------------------

#[test]
fn neg_f6_stale_lease_session_with_orphan_worktree_is_removed_by_cleanup() {
    let ctx = CoordRepo::new("loom-coord-neg-f6");
    let dead_sid = "ses-dead-F6";
    let wt_dead = ctx.work_dir().join(format!("wt-{dead_sid}"));
    ctx.add_worktree_must(&wt_dead);

    ctx.plant_claim_ref("slice-F6", dead_sid, 0);

    let out = ctx.run_env(
        &["cleanup"],
        &[
            ("LOOM_LOCK_TTL", Some("0")),
            ("LOOM_HOLDERLESS_TTL", Some("0")),
            ("LOOM_LEASE_TTL", Some("0")),
        ],
    );
    assert_status(&out, 0, "NEG-F6 cleanup");
    assert!(out.stdout.contains("swept 1"), "stdout: {}", out.stdout);
    assert_eq!(ctx.claim_ref_sha("slice-F6"), None);
    assert!(!wt_dead.is_dir(), "expected orphan worktree removed");
}

// ---------------------------------------------------------------------------
// NEG-F7 — session-end under lock contention does not orphan claims
// ---------------------------------------------------------------------------

#[test]
fn neg_f7_session_end_when_lock_busy_exits_nonzero_and_preserves_state() {
    let ctx = CoordRepo::new("loom-coord-neg-f7");
    let our_sid = "ses-F7";
    ctx.plant_claim_ref("slice-F7", our_sid, now_epoch());
    common::write_file(
        &ctx.state_dir()
            .join(format!("session-{our_sid}/held-claims")),
        "slice-F7\n",
    );
    common::write_file(
        &ctx.state_dir()
            .join(format!("session-{our_sid}/checkpoint")),
        "",
    );

    ctx.make_live_holder("ses-lockowner-F7");

    let out = ctx.run_env(
        &["session-end", "--session", our_sid],
        &[
            ("LOOM_LOCK_TTL", Some("9999")),
            ("LOOM_LOCK_RETRIES", Some("2")),
        ],
    );
    assert_ne!(
        out.status, 0,
        "expected session-end to fail while lock busy"
    );
    assert_eq!(ctx.claim_sid("slice-F7").as_deref(), Some(our_sid));
    assert!(ctx.state_dir().join(format!("session-{our_sid}")).is_dir());
}

// ---------------------------------------------------------------------------
// REG1 — Regression: hooks.json has no entry for loom-coord
// ---------------------------------------------------------------------------

#[test]
fn reg1_hooks_json_has_no_entry_for_loom_coord() {
    let hooks_json = common::repo_root().join("plugins/loom/hooks/hooks.json");
    if hooks_json.is_file() {
        let content = fs::read_to_string(&hooks_json)
            .unwrap_or_else(|e| panic!("failed reading {}: {e}", hooks_json.display()));
        assert!(
            !content.contains("loom-coord"),
            "hooks.json unexpectedly contains loom-coord"
        );
    }
}

// ---------------------------------------------------------------------------
// NEG-R1 — stale-lease session with worktree IS swept
// ---------------------------------------------------------------------------

#[test]
fn neg_r1_stale_lease_session_with_worktree_is_swept() {
    let ctx = CoordRepo::new("loom-coord-neg-r1");
    let sid = "ses-R1-stale";
    let wt_path = ctx.work_dir().join(format!("wt-{sid}"));
    ctx.add_worktree_must(&wt_path);
    ctx.plant_claim_ref("slice-R1", sid, 0);

    let out = ctx.run_env(
        &["cleanup"],
        &[
            ("LOOM_LOCK_TTL", Some("0")),
            ("LOOM_HOLDERLESS_TTL", Some("0")),
            ("LOOM_LEASE_TTL", Some("0")),
        ],
    );
    assert_status(&out, 0, "NEG-R1 cleanup");
    assert!(out.stdout.contains("swept 1"), "stdout: {}", out.stdout);
    assert_eq!(ctx.claim_ref_sha("slice-R1"), None);
}

// ---------------------------------------------------------------------------
// NEG-R2 — dead 'bar' not alive via live 'wt-foo-bar' (leading boundary)
// ---------------------------------------------------------------------------

#[test]
fn neg_r2_dead_bar_not_falsely_alive_via_wt_foo_bar() {
    let ctx = CoordRepo::new("loom-coord-neg-r2");
    let wt_path = ctx.work_dir().join("wt-foo-bar");
    ctx.add_worktree_must(&wt_path);

    ctx.plant_claim_ref("slice-R2", "bar", 0);

    ctx.lock_acquire_ok("ses-reclaimer-R2", "NEG-R2 lock-acquire");

    let out = ctx.run(&["reclaim", "slice-R2", "--session", "ses-reclaimer-R2"]);
    assert_status(&out, 0, "NEG-R2 reclaim");
    assert_eq!(out.trimmed_stdout(), "reclaimed slice-R2");
    assert_eq!(
        ctx.claim_sid("slice-R2").as_deref(),
        Some("ses-reclaimer-R2")
    );
}

// ---------------------------------------------------------------------------
// NEG-R3 — session-id with ERE metachar matched literally
// ---------------------------------------------------------------------------

#[test]
fn neg_r3_session_id_with_ere_metachar_matched_literally_vs_live_run1() {
    let ctx = CoordRepo::new("loom-coord-neg-r3");
    let wt_path = ctx.work_dir().join("wt-run1");
    ctx.add_worktree_must(&wt_path);

    ctx.plant_claim_ref("slice-R3", "run[1]", 0);

    ctx.lock_acquire_ok("ses-reclaimer-R3", "NEG-R3 lock-acquire");

    let out = ctx.run(&["reclaim", "slice-R3", "--session", "ses-reclaimer-R3"]);
    assert_status(&out, 0, "NEG-R3 reclaim");
    assert_eq!(out.trimmed_stdout(), "reclaimed slice-R3");
    assert_eq!(
        ctx.claim_sid("slice-R3").as_deref(),
        Some("ses-reclaimer-R3")
    );
}

// ---------------------------------------------------------------------------
// NEG-R6 — live session with space in worktree path is protected
// ---------------------------------------------------------------------------

#[test]
fn neg_r6_live_session_with_space_in_worktree_path_reclaim_refused() {
    let ctx = CoordRepo::new("loom-coord-neg-r6");
    let space_parent = ctx.work_dir().join("space root/my repos");
    fs::create_dir_all(&space_parent).expect("mkdir space_parent");
    let live_sid = "ses-space-R6";
    let wt_path = space_parent.join(format!("wt-{live_sid}"));
    ctx.add_worktree_must(&wt_path);

    ctx.plant_claim_ref("slice-R6", live_sid, now_epoch());

    ctx.lock_acquire_ok("ses-reclaimer-R6", "NEG-R6 lock-acquire");

    let out = ctx.run(&["reclaim", "slice-R6", "--session", "ses-reclaimer-R6"]);
    assert_status(&out, 6, "NEG-R6 reclaim");
    assert_eq!(ctx.claim_sid("slice-R6").as_deref(), Some(live_sid));
}

// ---------------------------------------------------------------------------
// T3 — wt_sid_match: backslash-n decoded sid is quarantined
// ---------------------------------------------------------------------------

#[test]
fn t3_wt_sid_match_backslash_n_decoded_sid_is_quarantined() {
    let ctx = CoordRepo::new("loom-coord-t3");
    let sid = r"foo\nbar";
    let wt_path = ctx.work_dir().join(format!("wt-{sid}"));
    let wt = ctx.add_worktree(&wt_path);
    if wt.status != 0 {
        // Matches bats `skip "filesystem or git does not support backslash in worktree path"`
        return;
    }

    ctx.plant_claim_ref("slice-T3", sid, 0);

    let out = ctx.run_env(
        &["cleanup"],
        &[
            ("LOOM_LOCK_TTL", Some("0")),
            ("LOOM_HOLDERLESS_TTL", Some("0")),
            ("LOOM_LEASE_TTL", Some("0")),
        ],
    );
    assert_status(&out, 0, "T3 cleanup");
    assert!(out.stdout.contains("skipped 1"), "stdout: {}", out.stdout);
    assert!(!out.stdout.contains("swept 1"), "stdout: {}", out.stdout);
    assert!(ctx.claim_ref_sha("slice-T3").is_some());
    assert!(wt_path.is_dir());
}

// ---------------------------------------------------------------------------
// T5 — empty-sid guard increments skipped counter
// ---------------------------------------------------------------------------

#[test]
fn t5_cleanup_corrupted_claim_empty_sid_increments_skipped_counter() {
    let ctx = CoordRepo::new("loom-coord-t5");
    ctx.plant_claim_ref_raw("slice-T5", b"\t1000\n");

    let out = ctx.run_env(
        &["cleanup"],
        &[
            ("LOOM_LOCK_TTL", Some("0")),
            ("LOOM_HOLDERLESS_TTL", Some("0")),
        ],
    );
    assert_status(&out, 0, "T5 cleanup");
    assert!(out.stdout.contains("skipped 1"), "stdout: {}", out.stdout);
    assert!(ctx.claim_ref_sha("slice-T5").is_some());
}

// ---------------------------------------------------------------------------
// LV — Liveness model: fresh lease = alive; stale lease = dead (ADR 0015)
// ---------------------------------------------------------------------------

#[test]
fn lv_fresh_lease_claim_without_worktree_is_not_reclaimable() {
    let ctx = CoordRepo::new("loom-coord-lv-fresh");
    let peer_sid = "ses-peer-LVF";
    ctx.plant_claim_ref("slice-LVF", peer_sid, now_epoch());

    ctx.lock_acquire_ok("ses-us-LVF", "LV-fresh lock-acquire");

    let out = ctx.run(&["reclaim", "slice-LVF", "--session", "ses-us-LVF"]);
    assert_status(&out, 6, "LV-fresh reclaim");
    assert_eq!(ctx.claim_sid("slice-LVF").as_deref(), Some(peer_sid));
}

#[test]
fn lv_stale_lease_claim_with_live_worktree_is_reclaimable() {
    let ctx = CoordRepo::new("loom-coord-lv-stale");
    let peer_sid = "ses-peer-LVST";
    let wt_path = ctx.work_dir().join(format!("wt-{peer_sid}"));
    ctx.add_worktree_must(&wt_path);
    ctx.plant_claim_ref("slice-LVST", peer_sid, 0);

    ctx.lock_acquire_ok("ses-us-LVST", "LV-stale lock-acquire");

    let out = ctx.run(&["reclaim", "slice-LVST", "--session", "ses-us-LVST"]);
    assert_status(&out, 0, "LV-stale reclaim");
    assert_eq!(ctx.claim_sid("slice-LVST").as_deref(), Some("ses-us-LVST"));
}

// ---------------------------------------------------------------------------
// RNW — Background renewer subcommands
// ---------------------------------------------------------------------------

#[test]
fn rnw1_renewer_start_launches_renewer_and_renewer_stop_kills_it_cleanly() {
    let ctx = CoordRepo::new("loom-coord-rnw1");
    let mut renewers = RenewerGuard::new(&ctx);

    assert_status(
        &ctx.run(&["session-start", "--session", "ses-RNW1"]),
        0,
        "RNW-1 session-start",
    );

    let mypid = std::process::id().to_string();
    let start1 = ctx.run_env(
        &["renewer-start", &mypid, "--session", "ses-RNW1"],
        &[("LOOM_RENEW_INTERVAL", Some("60"))],
    );
    assert_status(&start1, 0, "RNW-1 renewer-start 1");
    assert!(
        start1.stdout.contains("renewer-started"),
        "{}",
        start1.stdout
    );

    let rpid = renewers.track_from_file("ses-RNW1");
    assert!(is_pid_alive(rpid), "expected renewer pid {rpid} alive");

    let start2 = ctx.run_env(
        &["renewer-start", &mypid, "--session", "ses-RNW1"],
        &[("LOOM_RENEW_INTERVAL", Some("60"))],
    );
    assert_status(&start2, 0, "RNW-1 renewer-start 2");
    assert!(
        start2.stdout.contains("renewer-already-running"),
        "{}",
        start2.stdout
    );

    let stop = ctx.run(&["renewer-stop", "--session", "ses-RNW1"]);
    assert_status(&stop, 0, "RNW-1 renewer-stop");
    assert!(stop.stdout.contains("renewer-stopped"), "{}", stop.stdout);

    assert!(
        wait_until(Duration::from_secs(5), || !is_pid_alive(rpid)),
        "expected renewer pid {rpid} to exit after renewer-stop"
    );
}

#[test]
fn rnw2_renewer_identity_gate_self_exits_when_session_starttime_changes() {
    let ctx = CoordRepo::new("loom-coord-rnw2");
    let mut renewers = RenewerGuard::new(&ctx);

    assert_status(
        &ctx.run(&["session-start", "--session", "ses-RNW2"]),
        0,
        "RNW-2 session-start",
    );

    let mypid = std::process::id().to_string();
    let start = ctx.run_env(
        &["renewer-start", &mypid, "--session", "ses-RNW2"],
        &[
            ("LOOM_RENEW_INTERVAL", Some("1")),
            ("LOOM_LOCK_RENEW_INTERVAL", Some("1")),
        ],
    );
    assert_status(&start, 0, "RNW-2 renewer-start");

    let rpid = renewers.track_from_file("ses-RNW2");
    assert!(is_pid_alive(rpid), "expected renewer pid {rpid} alive");

    common::write_file(
        &ctx.state_dir().join("session-ses-RNW2/session.starttime"),
        "WRONG_STARTTIME_SIMULATED_RECYCLE\n",
    );

    assert!(
        wait_until(Duration::from_millis(7500), || !is_pid_alive(rpid)),
        "expected renewer pid {rpid} to self-exit after starttime corruption"
    );
}

// ---------------------------------------------------------------------------
// Pass 2 — claims-as-refs + lock-heartbeat tests
// ---------------------------------------------------------------------------

#[test]
fn cc1_claim_cas_two_concurrent_create_only_attempts_one_wins() {
    let ctx = CoordRepo::new("loom-coord-cc1");
    let now = now_epoch();
    let sha_a = git_hash_object_write(ctx.repo(), format!("ses-A-CC1\t{now}\n").as_bytes());
    let sha_b = git_hash_object_write(ctx.repo(), format!("ses-B-CC1\t{now}\n").as_bytes());
    let refname = "refs/loom/claims/slice-CC1";

    let (res_a, res_b) = std::thread::scope(|s| {
        let ta = s.spawn(|| common::git(ctx.repo(), &["update-ref", refname, &sha_a, NULL_SHA]));
        let tb = s.spawn(|| common::git(ctx.repo(), &["update-ref", refname, &sha_b, NULL_SHA]));
        (ta.join().expect("CAS A"), tb.join().expect("CAS B"))
    });

    let wins = usize::from(res_a.status == 0) + usize::from(res_b.status == 0);
    assert_eq!(
        wins, 1,
        "expected exactly 1 CAS win, got A={} ({}) B={} ({})",
        res_a.status, res_a.combined, res_b.status, res_b.combined
    );

    let final_sha = common::git(ctx.repo(), &["rev-parse", refname]);
    assert_status(&final_sha, 0, "CC1 rev-parse");
    let got = final_sha.trimmed_stdout();
    assert!(
        got == sha_a || got == sha_b,
        "final_sha {got} neither {sha_a} nor {sha_b}"
    );
}

#[test]
fn sc1_slice_name_with_colon_maps_to_valid_ref_and_round_trips() {
    let ctx = CoordRepo::new("loom-coord-sc1");
    ctx.lock_acquire_ok("ses-SC1", "SC1 lock-acquire");

    let clm = ctx.run(&["claim", "slice:foo", "--session", "ses-SC1"]);
    assert_status(&clm, 0, "SC1 claim");
    assert!(clm.stdout.contains("claimed slice:foo"), "{}", clm.stdout);
    assert!(ctx.claim_ref_sha("slice:foo").is_some());
    assert_eq!(ctx.claim_sid("slice:foo").as_deref(), Some("ses-SC1"));

    let ren = ctx.run(&["renew", "slice:foo", "--session", "ses-SC1"]);
    assert_status(&ren, 0, "SC1 renew");
    assert!(ren.stdout.contains("renewed slice:foo"), "{}", ren.stdout);

    let rel = ctx.run(&["release-claim", "slice:foo", "--session", "ses-SC1"]);
    assert_status(&rel, 0, "SC1 release-claim");
    assert_eq!(ctx.claim_ref_sha("slice:foo"), None);
}

#[test]
fn lc1_list_claims_returns_ref_paths_and_blob_content_for_active_claims() {
    let ctx = CoordRepo::new("loom-coord-lc1");
    ctx.lock_acquire_ok("ses-LC1", "LC1 lock-acquire");
    assert_status(
        &ctx.run(&["claim", "slice-lc1a", "--session", "ses-LC1"]),
        0,
        "LC1 claim a",
    );
    assert_status(
        &ctx.run(&["claim", "slice-lc1b", "--session", "ses-LC1"]),
        0,
        "LC1 claim b",
    );

    let out = ctx.assert_read_only_parity(&["list-claims"], &[]);
    assert_status(&out, 0, "LC1 list-claims");
    assert!(out.stdout.contains("slice-lc1a"), "{}", out.stdout);
    assert!(out.stdout.contains("slice-lc1b"), "{}", out.stdout);
    assert!(out.stdout.contains("ses-LC1"), "{}", out.stdout);
}

#[test]
fn rnw3_renewer_heartbeats_lock_ref_while_main_session_holds_it() {
    let ctx = CoordRepo::new("loom-coord-rnw3");
    let mut renewers = RenewerGuard::new(&ctx);

    assert_status(
        &ctx.run(&["session-start", "--session", "ses-RNW3"]),
        0,
        "RNW-3 session-start",
    );
    ctx.lock_acquire_ok("ses-RNW3", "RNW-3 lock-acquire");

    let lock_sha_before = ctx.git_lock_sha().expect("lock sha before");
    let mypid = std::process::id().to_string();
    let start = ctx.run_env(
        &["renewer-start", &mypid, "--session", "ses-RNW3"],
        &[
            ("LOOM_RENEW_INTERVAL", Some("1")),
            ("LOOM_LOCK_RENEW_INTERVAL", Some("1")),
        ],
    );
    assert_status(&start, 0, "RNW-3 renewer-start");
    assert!(start.stdout.contains("renewer-started"), "{}", start.stdout);
    let _rpid = renewers.track_from_file("ses-RNW3");

    let changed = wait_until(Duration::from_secs(6), || {
        ctx.git_lock_sha().as_deref() != Some(lock_sha_before.as_str())
    });
    assert!(
        changed,
        "expected lock ref SHA to change via renewer heartbeat"
    );
    assert_eq!(ctx.holder_sid().as_deref(), Some("ses-RNW3"));

    assert_status(
        &ctx.run(&["renewer-stop", "--session", "ses-RNW3"]),
        0,
        "RNW-3 renewer-stop",
    );
    assert_status(
        &ctx.run(&["lock-release", "--session", "ses-RNW3"]),
        0,
        "RNW-3 lock-release",
    );
}

// ---------------------------------------------------------------------------
// U2 — Fail-closed: empty/non-numeric lease-ts treated as FRESH (live)
// ---------------------------------------------------------------------------

#[test]
fn u2_empty_lease_ts_claim_treated_as_live_reclaim_refused() {
    let ctx = CoordRepo::new("loom-coord-u2");
    let peer_sid = "ses-peer-U2";
    ctx.plant_claim_ref_raw("slice-U2", format!("{peer_sid}\t\n").as_bytes());

    ctx.lock_acquire_ok("ses-us-U2", "U2 lock-acquire");

    let out = ctx.run(&["reclaim", "slice-U2", "--session", "ses-us-U2"]);
    assert_status(&out, 6, "U2 reclaim empty-ts claim");
    assert_eq!(ctx.claim_sid("slice-U2").as_deref(), Some(peer_sid));
}

// ---------------------------------------------------------------------------
// U5 — renewer-stop with empty start-time must NOT kill the recorded pid
// ---------------------------------------------------------------------------

#[test]
fn u5_renewer_stop_with_empty_starttime_and_alive_pid_issues_no_kill() {
    let ctx = CoordRepo::new("loom-coord-u5");
    assert_status(
        &ctx.run(&["session-start", "--session", "ses-U5"]),
        0,
        "U5 session-start",
    );
    let sess_dir = ctx.state_dir().join("session-ses-U5");

    let child = Command::new("sleep")
        .arg("60")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn sleep 60");
    let mut guard = ChildGuard::from_child(child);
    let spid = guard.pid();

    common::write_file(&sess_dir.join("renewer.pid"), &format!("{spid}\n"));

    let stop = ctx.run(&["renewer-stop", "--session", "ses-U5"]);
    assert_status(&stop, 0, "U5 renewer-stop");
    assert!(stop.stdout.contains("renewer-stopped"), "{}", stop.stdout);

    assert!(
        guard.is_running(),
        "expected stand-in sleep pid {spid} still alive"
    );
    assert!(is_pid_alive(spid), "expected kill -0 {spid} == 0");
}

// ---------------------------------------------------------------------------
// U6 — cleanup: empty-ts claim is skipped (not swept), session dir preserved
// ---------------------------------------------------------------------------

#[test]
fn u6_cleanup_empty_ts_claim_treated_as_live_and_preserved() {
    let ctx = CoordRepo::new("loom-coord-u6");
    let peer_sid = "ses-u6-live";
    ctx.plant_claim_ref_raw("slice-U6", format!("{peer_sid}\t\n").as_bytes());
    common::write_file(
        &ctx.state_dir()
            .join(format!("session-{peer_sid}/checkpoint")),
        "",
    );

    let out = ctx.run_env(&["cleanup"], &[("LOOM_LOCK_TTL", Some("0"))]);
    assert_status(&out, 0, "U6 cleanup");
    assert!(out.stdout.contains("skipped 1"), "{}", out.stdout);
    assert!(ctx.claim_ref_sha("slice-U6").is_some());
    assert!(ctx.state_dir().join(format!("session-{peer_sid}")).is_dir());
}

// ---------------------------------------------------------------------------
// V1 — Lock held past LOOM_LOCK_TTL with renewer running: NOT stolen by peer
// ---------------------------------------------------------------------------

#[test]
fn v1_lock_held_past_ttl_with_renewer_cannot_be_stolen_by_peer() {
    let ctx = CoordRepo::new("loom-coord-v1");
    let mut renewers = RenewerGuard::new(&ctx);

    assert_status(
        &ctx.run(&["session-start", "--session", "ses-V1-holder"]),
        0,
        "V1 session-start",
    );
    assert_status(
        &ctx.run_env(
            &["lock-acquire", "--session", "ses-V1-holder"],
            &[
                ("LOOM_LOCK_TTL", Some("3")),
                ("LOOM_LOCK_RENEW_INTERVAL", Some("1")),
                ("LOOM_LOCK_RETRIES", Some("3")),
            ],
        ),
        0,
        "V1 lock-acquire",
    );

    let mypid = std::process::id().to_string();
    assert_status(
        &ctx.run_env(
            &["renewer-start", &mypid, "--session", "ses-V1-holder"],
            &[
                ("LOOM_LOCK_TTL", Some("3")),
                ("LOOM_LOCK_RENEW_INTERVAL", Some("1")),
            ],
        ),
        0,
        "V1 renewer-start",
    );
    let _rpid = renewers.track_from_file("ses-V1-holder");

    std::thread::sleep(Duration::from_secs(4));

    let peer = ctx.run_env(
        &["lock-acquire", "--session", "ses-V1-peer"],
        &[
            ("LOOM_LOCK_TTL", Some("3")),
            ("LOOM_LOCK_RETRIES", Some("2")),
        ],
    );
    assert_ne!(
        peer.status, 0,
        "expected peer steal to fail while renewer active"
    );
    assert_eq!(ctx.holder_sid().as_deref(), Some("ses-V1-holder"));

    assert_status(
        &ctx.run(&["renewer-stop", "--session", "ses-V1-holder"]),
        0,
        "V1 renewer-stop",
    );
    assert_status(
        &ctx.run_env(
            &["lock-release", "--session", "ses-V1-holder"],
            &[("LOOM_LOCK_TTL", Some("3"))],
        ),
        0,
        "V1 lock-release",
    );
}

// ---------------------------------------------------------------------------
// V2 / V2b — cleanup delete-CAS-first & TOCTOU guard
// ---------------------------------------------------------------------------

#[test]
fn v2_stale_claim_cleanup_runs_delete_cas_first_and_sweeps_ref_and_worktree() {
    let ctx = CoordRepo::new("loom-coord-v2");
    let sid = "ses-V2-stale";
    ctx.plant_claim_ref("slice-V2", sid, 0);

    let wt_path = ctx.work_dir().join(format!("wt-{sid}"));
    ctx.add_worktree_must(&wt_path);

    let out = ctx.run_env(&["cleanup"], &[("LOOM_LOCK_RETRIES", Some("3"))]);
    assert_status(&out, 0, "V2 cleanup");
    assert_eq!(ctx.claim_ref_sha("slice-V2"), None);
    assert!(!wt_path.is_dir(), "expected worktree removed after CAS");
}

#[test]
fn v2b_concurrent_renewal_aborts_cleanup_cas_and_preserves_worktree() {
    let ctx = CoordRepo::new("loom-coord-v2b");
    let sid = "ses-V2b-alive";
    ctx.plant_claim_ref("slice-V2b", sid, 0);

    let wt_path = ctx.work_dir().join(format!("wt-{sid}"));
    ctx.add_worktree_must(&wt_path);
    install_claims_abort_hook(ctx.repo());

    let out = ctx.run_env(&["cleanup"], &[("LOOM_LOCK_RETRIES", Some("3"))]);
    assert_status(&out, 0, "V2b cleanup");
    assert!(ctx.claim_ref_sha("slice-V2b").is_some());
    assert!(
        wt_path.is_dir(),
        "expected worktree preserved when CAS refused"
    );
}

// ---------------------------------------------------------------------------
// V3 / V3b — reclaim CAS-steal-first & TOCTOU guard
// ---------------------------------------------------------------------------

#[test]
fn v3_stale_claim_reclaim_runs_cas_steal_first_and_removes_holder_worktree() {
    let ctx = CoordRepo::new("loom-coord-v3");
    let holder_sid = "ses-V3-holder";
    let wt_path = ctx.work_dir().join(format!("wt-{holder_sid}"));
    ctx.add_worktree_must(&wt_path);
    ctx.plant_claim_ref("slice-V3", holder_sid, 0);

    ctx.lock_acquire_ok("ses-V3-reclaimer", "V3 lock-acquire");
    assert_status(
        &ctx.run(&["reclaim", "slice-V3", "--session", "ses-V3-reclaimer"]),
        0,
        "V3 reclaim",
    );
    assert_eq!(
        ctx.claim_sid("slice-V3").as_deref(),
        Some("ses-V3-reclaimer")
    );
    assert!(!wt_path.is_dir(), "expected holder orphan worktree removed");
}

#[test]
fn v3b_concurrent_renewal_aborts_reclaim_cas_and_preserves_holder_worktree() {
    let ctx = CoordRepo::new("loom-coord-v3b");
    let holder_sid = "ses-V3b-holder";
    let wt_path = ctx.work_dir().join(format!("wt-{holder_sid}"));
    ctx.add_worktree_must(&wt_path);
    ctx.plant_claim_ref("slice-V3b", holder_sid, 0);
    install_claims_abort_hook(ctx.repo());

    ctx.lock_acquire_ok("ses-V3b-reclaimer", "V3b lock-acquire");

    let out = ctx.run(&["reclaim", "slice-V3b", "--session", "ses-V3b-reclaimer"]);
    assert_status(&out, 4, "V3b reclaim CAS refused");
    assert_eq!(ctx.claim_sid("slice-V3b").as_deref(), Some(holder_sid));
    assert!(wt_path.is_dir(), "expected holder worktree preserved");
}

// ---------------------------------------------------------------------------
// V4 — lock-release succeeds even while renewer is heartbeating
// ---------------------------------------------------------------------------

#[test]
fn v4_lock_release_succeeds_while_renewer_heartbeats() {
    let ctx = CoordRepo::new("loom-coord-v4");
    let mut renewers = RenewerGuard::new(&ctx);

    assert_status(
        &ctx.run(&["session-start", "--session", "ses-V4"]),
        0,
        "V4 session-start",
    );
    assert_status(
        &ctx.run_env(
            &["lock-acquire", "--session", "ses-V4"],
            &[
                ("LOOM_LOCK_TTL", Some("30")),
                ("LOOM_LOCK_RENEW_INTERVAL", Some("1")),
                ("LOOM_LOCK_RETRIES", Some("3")),
            ],
        ),
        0,
        "V4 lock-acquire",
    );
    let initial_sha = ctx.git_lock_sha().expect("initial lock sha");

    let mypid = std::process::id().to_string();
    assert_status(
        &ctx.run_env(
            &["renewer-start", &mypid, "--session", "ses-V4"],
            &[
                ("LOOM_LOCK_TTL", Some("30")),
                ("LOOM_LOCK_RENEW_INTERVAL", Some("1")),
            ],
        ),
        0,
        "V4 renewer-start",
    );
    let _rpid = renewers.track_from_file("ses-V4");

    let changed = wait_until(Duration::from_secs(5), || {
        ctx.git_lock_sha().as_deref() != Some(initial_sha.as_str())
    });
    assert!(changed, "expected renewer heartbeat to change lock SHA");

    let rel = ctx.run_env(
        &["lock-release", "--session", "ses-V4"],
        &[("LOOM_LOCK_TTL", Some("30"))],
    );
    assert_status(&rel, 0, "V4 lock-release");
    assert_eq!(ctx.git_lock_sha(), None);

    let _ = ctx.run(&["renewer-stop", "--session", "ses-V4"]);
}

// ---------------------------------------------------------------------------
// V5 / V6 — git-illegal and case-distinct slice names
// ---------------------------------------------------------------------------

#[test]
fn v5a_slice_named_foo_lock_can_be_claimed_and_released() {
    let ctx = CoordRepo::new("loom-coord-v5a");
    ctx.lock_acquire_ok("ses-V5a", "V5a lock-acquire");

    let clm = ctx.run(&["claim", "foo.lock", "--session", "ses-V5a"]);
    assert_status(&clm, 0, "V5a claim foo.lock");
    assert!(clm.stdout.contains("claimed foo.lock"), "{}", clm.stdout);
    assert_eq!(ctx.claim_sid("foo.lock").as_deref(), Some("ses-V5a"));

    let rel = ctx.run(&["release-claim", "foo.lock", "--session", "ses-V5a"]);
    assert_status(&rel, 0, "V5a release-claim foo.lock");
    assert_eq!(ctx.claim_ref_sha("foo.lock"), None);
}

#[test]
fn v5b_slice_named_a_dotdot_b_can_be_claimed_and_released() {
    let ctx = CoordRepo::new("loom-coord-v5b");
    ctx.lock_acquire_ok("ses-V5b", "V5b lock-acquire");

    let clm = ctx.run(&["claim", "a..b", "--session", "ses-V5b"]);
    assert_status(&clm, 0, "V5b claim a..b");
    assert!(clm.stdout.contains("claimed a..b"), "{}", clm.stdout);
    assert_eq!(ctx.claim_sid("a..b").as_deref(), Some("ses-V5b"));

    let rel = ctx.run(&["release-claim", "a..b", "--session", "ses-V5b"]);
    assert_status(&rel, 0, "V5b release-claim a..b");
    assert_eq!(ctx.claim_ref_sha("a..b"), None);
}

#[test]
fn v6_auth_upper_and_lower_are_independent_claims() {
    let ctx = CoordRepo::new("loom-coord-v6");
    ctx.lock_acquire_ok("ses-V6", "V6 lock-acquire");

    let c_upper = ctx.run(&["claim", "Auth", "--session", "ses-V6"]);
    assert_status(&c_upper, 0, "V6 claim Auth");
    assert!(
        c_upper.stdout.contains("claimed Auth"),
        "{}",
        c_upper.stdout
    );

    let c_lower = ctx.run(&["claim", "auth", "--session", "ses-V6"]);
    assert_status(&c_lower, 0, "V6 claim auth");
    assert!(
        c_lower.stdout.contains("claimed auth"),
        "{}",
        c_lower.stdout
    );

    assert_eq!(ctx.claim_sid("Auth").as_deref(), Some("ses-V6"));
    assert_eq!(ctx.claim_sid("auth").as_deref(), Some("ses-V6"));

    let sha_upper = ctx.claim_ref_sha("Auth").expect("Auth ref sha");
    let sha_lower = ctx.claim_ref_sha("auth").expect("auth ref sha");
    assert_ne!(sha_upper, sha_lower);
}

// ---------------------------------------------------------------------------
// PROC-1 — stat field-22 parse: comm with spaces and parens
// ---------------------------------------------------------------------------

#[test]
fn proc1_stat_field_22_parse_comm_containing_spaces_and_parens() {
    let stat_line =
        "12345 (a b) c) S f2 f3 f4 f5 f6 f7 f8 f9 f10 f11 f12 f13 f14 f15 f16 f17 f18 f19 99999";

    let got = stat_line.rfind(')').and_then(|last_paren| {
        let rest = stat_line.get(last_paren + 2..).unwrap_or("");
        rest.split_whitespace().nth(19)
    });
    assert_eq!(got, Some("99999"));

    let naive = stat_line.split_whitespace().nth(21);
    assert_ne!(naive, Some("99999"));
}

// ---------------------------------------------------------------------------
// NEG-ID — centralized identifier validation
// ---------------------------------------------------------------------------

#[test]
fn neg_id1_session_id_traversal_exits_1_and_creates_no_dir() {
    let ctx = CoordRepo::new("loom-coord-neg-id1");
    let victim = ctx.repo().join(".git/victim");
    let out = ctx.assert_read_only_parity(&["session-start", "--session", "x/../../victim"], &[]);
    assert_status(&out, 1, "NEG-ID1 traversal session id");
    assert!(!victim.exists());
}

#[test]
fn neg_id2_absolute_session_id_exits_1_and_creates_no_dir() {
    let ctx = CoordRepo::new("loom-coord-neg-id2");
    let victim = ctx.work_dir().join("abs-victim");
    let victim_str = victim.to_string_lossy().into_owned();
    let out = ctx.assert_read_only_parity(&["session-start", "--session", &victim_str], &[]);
    assert_status(&out, 1, "NEG-ID2 absolute session id");
    assert!(!victim.exists());
}

#[test]
fn neg_id3_empty_session_id_exits_1() {
    let ctx = CoordRepo::new("loom-coord-neg-id3");
    let out = ctx.assert_read_only_parity(&["lock-acquire", "--session", ""], &[]);
    assert_status(&out, 1, "NEG-ID3 empty session id");
}

#[test]
fn neg_id3b_overlong_129_char_session_id_exits_1() {
    let ctx = CoordRepo::new("loom-coord-neg-id3b");
    let long_id = "a".repeat(129);
    assert_eq!(long_id.len(), 129);
    let out = ctx.assert_read_only_parity(&["lock-acquire", "--session", &long_id], &[]);
    assert_status(&out, 1, "NEG-ID3b overlong session id");
}

#[test]
fn neg_id4_session_id_with_literal_tab_exits_1() {
    let ctx = CoordRepo::new("loom-coord-neg-id4");
    let out = ctx.assert_read_only_parity(&["lock-acquire", "--session", "foo\tbar"], &[]);
    assert_status(&out, 1, "NEG-ID4 tab session id");
}

#[test]
fn neg_id4b_session_id_with_newline_exits_1() {
    let ctx = CoordRepo::new("loom-coord-neg-id4b");
    let out = ctx.assert_read_only_parity(&["lock-acquire", "--session", "foo\nbar"], &[]);
    assert_status(&out, 1, "NEG-ID4b newline session id");
}

#[test]
fn neg_id5_session_id_with_unicode_fraction_slash_exits_1() {
    let ctx = CoordRepo::new("loom-coord-neg-id5");
    let out = ctx.assert_read_only_parity(&["lock-acquire", "--session", "foo\u{2044}bar"], &[]);
    assert_status(&out, 1, "NEG-ID5 U+2044 session id");
}

#[test]
fn neg_id5b_session_id_with_unicode_division_slash_exits_1() {
    let ctx = CoordRepo::new("loom-coord-neg-id5b");
    let out = ctx.assert_read_only_parity(&["lock-acquire", "--session", "foo\u{2215}bar"], &[]);
    assert_status(&out, 1, "NEG-ID5b U+2215 session id");
}

#[test]
fn neg_id6_cleanup_malformed_decoded_sid_is_quarantined_not_swept() {
    let ctx = CoordRepo::new("loom-coord-neg-id6");
    let sid = "../../../../tmp/loom-cleanup-victim";
    let victim = ctx.repo().join("tmp/loom-cleanup-victim");
    fs::create_dir_all(&victim).expect("mkdir victim");

    ctx.plant_claim_ref("slice-ID6", sid, 0);

    let out = ctx.run_env(
        &["cleanup"],
        &[
            ("LOOM_LOCK_RETRIES", Some("3")),
            ("LOOM_LEASE_TTL", Some("0")),
        ],
    );
    assert_status(&out, 0, "NEG-ID6 cleanup");
    assert!(out.stdout.contains("skipped 1"), "{}", out.stdout);
    assert!(!out.stdout.contains("swept 1"), "{}", out.stdout);
    assert!(victim.is_dir());
    assert!(ctx.claim_ref_sha("slice-ID6").is_some());
}

#[test]
fn neg_id6b_reclaim_malformed_decoded_sid_preserves_worktree() {
    let ctx = CoordRepo::new("loom-coord-neg-id6b");
    let bad_sid = "a..b";
    let wt_path = ctx.work_dir().join(format!("wt-{bad_sid}"));
    ctx.add_worktree_must(&wt_path);

    ctx.plant_claim_ref("slice-ID6b", bad_sid, 0);

    ctx.lock_acquire_ok("ses-us-ID6b", "NEG-ID6b lock-acquire");

    assert_status(
        &ctx.run(&["reclaim", "slice-ID6b", "--session", "ses-us-ID6b"]),
        0,
        "NEG-ID6b reclaim",
    );
    assert_eq!(ctx.claim_sid("slice-ID6b").as_deref(), Some("ses-us-ID6b"));
    assert!(
        wt_path.is_dir(),
        "expected worktree preserved for invalid decoded sid"
    );
}

#[test]
fn neg_id7_claim_rejects_slice_name_with_newline() {
    let ctx = CoordRepo::new("loom-coord-neg-id7");
    ctx.lock_acquire_ok("ses-ID7", "NEG-ID7 lock-acquire");
    let out = ctx.assert_read_only_parity(&["claim", "slice\nname", "--session", "ses-ID7"], &[]);
    assert_status(&out, 1, "NEG-ID7 newline slice name");
}

#[test]
fn neg_id7b_claim_rejects_slice_name_with_tab() {
    let ctx = CoordRepo::new("loom-coord-neg-id7b");
    ctx.lock_acquire_ok("ses-ID7b", "NEG-ID7b lock-acquire");
    let out = ctx.assert_read_only_parity(&["claim", "slice\tname", "--session", "ses-ID7b"], &[]);
    assert_status(&out, 1, "NEG-ID7b tab slice name");
}

#[test]
fn neg_id7c_renew_rejects_slice_name_with_control_byte() {
    let ctx = CoordRepo::new("loom-coord-neg-id7c");
    ctx.lock_acquire_ok("ses-ID7c", "NEG-ID7c lock-acquire");
    let out =
        ctx.assert_read_only_parity(&["renew", "slice\x01name", "--session", "ses-ID7c"], &[]);
    assert_status(&out, 1, "NEG-ID7c control-byte slice name");
}

#[test]
fn neg_id7d_claim_with_empty_slice_name_exits_1() {
    let ctx = CoordRepo::new("loom-coord-neg-id7d");
    ctx.lock_acquire_ok("ses-ID7d", "NEG-ID7d lock-acquire");
    let out = ctx.assert_read_only_parity(&["claim", "", "--session", "ses-ID7d"], &[]);
    assert_status(&out, 1, "NEG-ID7d empty slice name");
}

#[test]
fn neg_id7e_claim_succeeds_with_slash_colon_or_dotdot() {
    let ctx = CoordRepo::new("loom-coord-neg-id7e");
    ctx.lock_acquire_ok("ses-ID7e", "NEG-ID7e lock-acquire");

    for slice in ["a/b", "slice:foo", "a..b"] {
        let out = ctx.run(&["claim", slice, "--session", "ses-ID7e"]);
        assert_status(&out, 0, &format!("NEG-ID7e claim {slice}"));
        assert!(
            out.stdout.contains(&format!("claimed {slice}")),
            "{}",
            out.stdout
        );
    }
}

#[test]
fn neg_id8_renewer_start_rejects_non_numeric_pid() {
    let ctx = CoordRepo::new("loom-coord-neg-id8");
    assert_status(
        &ctx.run(&["session-start", "--session", "ses-ID8"]),
        0,
        "NEG-ID8 session-start",
    );
    let out = ctx.assert_read_only_parity(&["renewer-start", "1;rm", "--session", "ses-ID8"], &[]);
    assert_status(&out, 1, "NEG-ID8 non-numeric pid");
}

#[test]
fn neg_id9_session_end_removes_known_files_and_empty_session_dir() {
    let ctx = CoordRepo::new("loom-coord-neg-id9");
    assert_status(
        &ctx.run(&["session-start", "--session", "ses-ID9"]),
        0,
        "NEG-ID9 session-start",
    );
    let sess_dir = ctx.state_dir().join("session-ses-ID9");
    assert!(sess_dir.is_dir());

    assert_status(
        &ctx.run(&["session-end", "--session", "ses-ID9"]),
        0,
        "NEG-ID9 session-end",
    );
    assert!(!sess_dir.exists(), "expected session dir removed");
}

#[test]
fn neg_id9b_session_end_quarantines_dir_holding_unexpected_file() {
    let ctx = CoordRepo::new("loom-coord-neg-id9b");
    assert_status(
        &ctx.run(&["session-start", "--session", "ses-ID9b"]),
        0,
        "NEG-ID9b session-start",
    );
    let sess_dir = ctx.state_dir().join("session-ses-ID9b");
    let unexpected = sess_dir.join("unexpected-file");
    common::write_file(&unexpected, "");

    assert_status(
        &ctx.run(&["session-end", "--session", "ses-ID9b"]),
        0,
        "NEG-ID9b session-end",
    );
    assert!(sess_dir.is_dir());
    assert!(unexpected.is_file());
}

// ---------------------------------------------------------------------------
// CONT — physical state/session boundary (symlink containment)
// ---------------------------------------------------------------------------

#[test]
fn cont1_symlinked_state_root_fails_closed_and_victim_unchanged() {
    let ctx = CoordRepo::new("loom-coord-cont1");
    let victim_dir = ctx.work_dir().join("victim-CONT1");
    fs::create_dir_all(victim_dir.join("nested")).expect("mkdir victim nested");
    common::write_file(&victim_dir.join("nested/sentinel"), "root sentinel\n");
    let victim = VictimTree::capture(victim_dir.clone());
    symlink(&victim_dir, ctx.state_dir()).expect("symlink state_dir");

    let out = ctx.assert_read_only_parity(&["session-start", "--session", "ses-CONT1"], &[]);
    assert_ne!(out.status, 0);
    victim.assert_unchanged();
}

#[test]
fn cont2_symlinked_session_start_checkpoint_bootstrap_never_touch_victim() {
    let ctx = CoordRepo::new("loom-coord-cont2");
    let sid = "ses-CONT2";
    let victim = VictimTree::make_session(&ctx, sid, "victim-CONT2");

    let s = ctx.run(&["session-start", "--session", sid]);
    assert_ne!(s.status, 0);
    victim.assert_unchanged();

    let cw = ctx.run(&["checkpoint-write", "attacker overwrite", "--session", sid]);
    assert_ne!(cw.status, 0);
    victim.assert_unchanged();

    let cr = ctx.run(&["checkpoint-read", "--session", sid]);
    assert_ne!(cr.status, 0);
    assert!(!cr.combined.contains("victim checkpoint"));
    victim.assert_unchanged();

    let sb = ctx.run_env(
        &["session-bootstrap", "--session", sid],
        &[("LOOM_LOCK_RETRIES", Some("1"))],
    );
    assert_ne!(sb.status, 0);
    assert!(!sb.combined.contains("victim checkpoint"));
    victim.assert_unchanged();
}

#[test]
fn cont3_held_claim_add_remove_and_session_end_reject_symlink() {
    let ctx = CoordRepo::new("loom-coord-cont3");
    let sid = "ses-CONT3";
    let victim = VictimTree::make_session(&ctx, sid, "victim-CONT3");
    ctx.make_live_holder(sid);

    let clm = ctx.run(&["claim", "slice-CONT3-new", "--session", sid]);
    assert_ne!(clm.status, 0);
    assert_eq!(ctx.claim_ref_sha("slice-CONT3-new"), None);
    victim.assert_unchanged();

    ctx.plant_claim_ref("slice-CONT3-owned", sid, now_epoch());
    let rel = ctx.run(&["release-claim", "slice-CONT3-owned", "--session", sid]);
    assert_ne!(rel.status, 0);
    assert!(ctx.claim_ref_sha("slice-CONT3-owned").is_some());
    victim.assert_unchanged();

    assert_status(
        &common::git(ctx.repo(), &["update-ref", "-d", "refs/loom/lock"]),
        0,
        "delete lock ref",
    );
    let end = ctx.run_env(
        &["session-end", "--session", sid],
        &[("LOOM_LOCK_RETRIES", Some("1"))],
    );
    assert_ne!(end.status, 0);
    victim.assert_unchanged();
}

#[test]
fn cont4_child_path_swap_checkpoint_symlink_rejected() {
    let ctx = CoordRepo::new("loom-coord-cont4");
    let sid = "ses-CONT4";
    assert_status(
        &ctx.run(&["session-start", "--session", sid]),
        0,
        "CONT-4 session-start",
    );

    let victim_dir = ctx.work_dir().join("victim-CONT4");
    common::write_file(
        &victim_dir.join("checkpoint-target"),
        "swapped checkpoint sentinel\n",
    );
    let victim = VictimTree::capture(victim_dir.clone());

    let ckpt_path = ctx.state_dir().join(format!("session-{sid}/checkpoint"));
    fs::remove_file(&ckpt_path).expect("remove real checkpoint");
    symlink(victim_dir.join("checkpoint-target"), &ckpt_path).expect("symlink checkpoint");

    let cw = ctx.run(&["checkpoint-write", "must not escape", "--session", sid]);
    assert_ne!(cw.status, 0);
    victim.assert_unchanged();

    let cr = ctx.run(&["checkpoint-read", "--session", sid]);
    assert_ne!(cr.status, 0);
    assert!(!cr.combined.contains("swapped checkpoint sentinel"));
    victim.assert_unchanged();
}

#[test]
fn cont5_later_session_dir_swap_is_revalidated_by_lifecycle_and_cleanup() {
    let ctx = CoordRepo::new("loom-coord-cont5");
    let sid = "ses-CONT5";
    assert_status(
        &ctx.run(&["session-start", "--session", sid]),
        0,
        "CONT-5 session-start",
    );
    fs::remove_dir_all(ctx.state_dir().join(format!("session-{sid}")))
        .expect("remove real session dir");
    let victim = VictimTree::make_session(&ctx, sid, "victim-CONT5");

    let cw = ctx.run(&["checkpoint-write", "later access", "--session", sid]);
    assert_ne!(cw.status, 0);
    victim.assert_unchanged();

    ctx.plant_claim_ref("slice-CONT5-stale", sid, 0);
    let cln = ctx.run_env(
        &["cleanup"],
        &[
            ("LOOM_LEASE_TTL", Some("1")),
            ("LOOM_LOCK_RETRIES", Some("1")),
        ],
    );
    assert_status(&cln, 0, "CONT-5 cleanup");
    victim.assert_unchanged();
}

#[test]
fn cont6_renewer_start_stop_reject_symlink_without_victim_mutation() {
    let ctx = CoordRepo::new("loom-coord-cont6");
    let sid = "ses-CONT6";
    let victim = VictimTree::make_session(&ctx, sid, "victim-CONT6");

    let mypid = std::process::id().to_string();
    let start = ctx.run_env(
        &["renewer-start", &mypid, "--session", sid],
        &[
            ("LOOM_RENEW_INTERVAL", Some("1")),
            ("LOOM_LOCK_RENEW_INTERVAL", Some("1")),
        ],
    );
    assert_ne!(start.status, 0);
    victim.assert_unchanged();

    let stop = ctx.run(&["renewer-stop", "--session", sid]);
    assert_ne!(stop.status, 0);
    victim.assert_unchanged();
}

#[test]
fn cont6b_detached_renewer_revalidates_swapped_session_before_held_claims_read() {
    let ctx = CoordRepo::new("loom-coord-cont6b");
    let mut renewers = RenewerGuard::new(&ctx);
    let sid = "ses-CONT6b";
    let sess_dir = ctx.state_dir().join(format!("session-{sid}"));
    let old_dir = ctx.work_dir().join("CONT6b-old-session");

    assert_status(
        &ctx.run(&["session-start", "--session", sid]),
        0,
        "CONT-6b session-start",
    );
    let mypid = std::process::id().to_string();
    assert_status(
        &ctx.run_env(
            &["renewer-start", &mypid, "--session", sid],
            &[
                ("LOOM_RENEW_INTERVAL", Some("1")),
                ("LOOM_LOCK_RENEW_INTERVAL", Some("1")),
            ],
        ),
        0,
        "CONT-6b renewer-start",
    );
    let rpid = renewers.track_from_file(sid);
    assert!(is_pid_alive(rpid), "expected renewer pid {rpid} alive");

    let victim_dir = ctx.work_dir().join("victim-CONT6b");
    fs::create_dir_all(victim_dir.join("nested")).expect("mkdir victim nested");
    fs::copy(sess_dir.join("session.pid"), victim_dir.join("session.pid")).expect("copy pid");
    fs::copy(
        sess_dir.join("session.starttime"),
        victim_dir.join("session.starttime"),
    )
    .expect("copy starttime");
    common::write_file(&victim_dir.join("held-claims"), "slice-CONT6b-trap\n");
    common::write_file(&victim_dir.join("nested/sentinel"), "background sentinel\n");

    fs::rename(&sess_dir, &old_dir).expect("move old session dir");
    symlink(&victim_dir, &sess_dir).expect("symlink swapped session dir");

    ctx.plant_claim_ref("slice-CONT6b-trap", sid, 0);
    let trap_sha = ctx
        .claim_ref_sha("slice-CONT6b-trap")
        .expect("trap claim sha");
    let victim = VictimTree::capture(victim_dir);

    assert!(
        wait_until(Duration::from_millis(7500), || !is_pid_alive(rpid)),
        "expected detached renewer {rpid} to self-exit on swapped symlink session"
    );
    assert_eq!(ctx.claim_ref_sha("slice-CONT6b-trap"), Some(trap_sha));
    victim.assert_unchanged();
}

#[test]
fn cont7_non_directory_session_object_fails_closed_without_unrelated_mutation() {
    let ctx = CoordRepo::new("loom-coord-cont7");
    let sess_file = ctx.state_dir().join("session-ses-CONT7");
    let unrelated = ctx.state_dir().join("unrelated");
    common::write_file(&sess_file, "non-directory sentinel\n");
    common::write_file(&unrelated, "unrelated sentinel\n");

    let out = ctx.assert_read_only_parity(&["session-start", "--session", "ses-CONT7"], &[]);
    assert_ne!(out.status, 0);
    assert_eq!(
        fs::read_to_string(&sess_file).expect("read sess_file"),
        "non-directory sentinel\n"
    );
    assert_eq!(
        fs::read_to_string(&unrelated).expect("read unrelated"),
        "unrelated sentinel\n"
    );
}

#[test]
fn cont8_normal_real_directory_lifecycle_stays_green() {
    let ctx = CoordRepo::new("loom-coord-cont8");
    let mut renewers = RenewerGuard::new(&ctx);
    let sid = "ses-CONT8";

    assert_status(
        &ctx.run(&["session-start", "--session", sid]),
        0,
        "CONT-8 session-start",
    );
    assert_status(
        &ctx.run(&["checkpoint-write", "normal checkpoint", "--session", sid]),
        0,
        "CONT-8 checkpoint-write",
    );
    let cr = ctx.run(&["checkpoint-read", "--session", sid]);
    assert_status(&cr, 0, "CONT-8 checkpoint-read");
    assert_eq!(cr.trimmed_stdout(), "normal checkpoint");

    assert_status(
        &ctx.run(&["lock-acquire", "--session", sid]),
        0,
        "CONT-8 lock-acquire",
    );
    assert_status(
        &ctx.run(&["claim", "slice-CONT8", "--session", sid]),
        0,
        "CONT-8 claim",
    );
    assert_status(
        &ctx.run(&["lock-release", "--session", sid]),
        0,
        "CONT-8 lock-release",
    );

    let boot = ctx.run(&["session-bootstrap", "--session", sid]);
    assert_status(&boot, 0, "CONT-8 session-bootstrap");
    assert!(
        boot.stdout.contains("checkpoint: normal checkpoint"),
        "{}",
        boot.stdout
    );

    let mypid = std::process::id().to_string();
    assert_status(
        &ctx.run_env(
            &["renewer-start", &mypid, "--session", sid],
            &[("LOOM_RENEW_INTERVAL", Some("60"))],
        ),
        0,
        "CONT-8 renewer-start",
    );
    let _rpid = renewers.track_from_file(sid);
    assert_status(
        &ctx.run(&["renewer-stop", "--session", sid]),
        0,
        "CONT-8 renewer-stop",
    );
    assert_status(
        &ctx.run(&["session-end", "--session", sid]),
        0,
        "CONT-8 session-end",
    );
    assert!(!ctx.state_dir().join(format!("session-{sid}")).exists());
}

// ---------------------------------------------------------------------------
// LOCK-OWN — centralized ownership & forced-race
// ---------------------------------------------------------------------------

#[test]
fn lock_own1_forced_race_cleanup_aborts_when_peer_steals_expired_lock() {
    let ctx = CoordRepo::new("loom-coord-lock-own1");
    ctx.plant_claim_ref("slice-own1-stale", "ses-own1-dead", 0);

    let mut cleanup_guard = ctx.spawn_shim(
        &["cleanup", "--session", "ses-own1-cleanup"],
        &[
            ("LOOM_LOCK_TTL", Some("2")),
            ("LOOM_LOCK_RETRIES", Some("1")),
            ("LOOM_COORD_TEST_CLEANUP_SLEEP", Some("3")),
        ],
    );

    assert!(
        wait_until(Duration::from_secs(3), || {
            ctx.holder_sid().as_deref() == Some("ses-own1-cleanup")
        }),
        "expected cleanup process to acquire the lock"
    );

    // Wait past the 2s TTL while cleanup is sleeping 3s before sweeping.
    std::thread::sleep(Duration::from_millis(2300));

    let peer = ctx.run_env(
        &["lock-acquire", "--session", "ses-own1-peer"],
        &[
            ("LOOM_LOCK_TTL", Some("2")),
            ("LOOM_LOCK_RETRIES", Some("2")),
        ],
    );
    assert_status(&peer, 0, "LOCK-OWN-1 peer lock-acquire");
    assert_eq!(ctx.holder_sid().as_deref(), Some("ses-own1-peer"));

    let cleanup_rc = cleanup_guard.wait_status();
    assert_eq!(
        cleanup_rc, 5,
        "expected original cleanup to abort with exit 5"
    );
    assert_eq!(ctx.holder_sid().as_deref(), Some("ses-own1-peer"));
    assert!(ctx.claim_ref_sha("slice-own1-stale").is_some());
}

#[test]
fn lock_own2_expired_lock_holder_cannot_claim_or_verify() {
    let ctx = CoordRepo::new("loom-coord-lock-own2");
    ctx.make_dead_holder("ses-own2", 0);

    let ver = ctx.assert_read_only_parity(
        &["lock-verify", "--session", "ses-own2"],
        &[("LOOM_LOCK_TTL", Some("2"))],
    );
    assert_status(&ver, 5, "LOCK-OWN-2 lock-verify");

    let clm = ctx.assert_read_only_parity(
        &["claim", "slice-own2", "--session", "ses-own2"],
        &[("LOOM_LOCK_TTL", Some("2"))],
    );
    assert_status(&clm, 5, "LOCK-OWN-2 claim");
    assert_eq!(ctx.claim_ref_sha("slice-own2"), None);
}

// ---------------------------------------------------------------------------
// SCHEMA-CAS — fail-closed null-SHA CAS schema init
// ---------------------------------------------------------------------------

#[test]
fn schema_cas1_schema_ref_write_failure_fails_closed_with_exit_10() {
    let ctx = CoordRepo::new("loom-coord-schema-cas1");
    let hook = ctx.repo().join(".git/hooks/reference-transaction");
    common::write_executable(
        &hook,
        "#!/bin/sh\nif [ \"$1\" = \"prepared\" ]; then\n    while IFS=' ' read -r _o _n _r; do\n        case \"$_r\" in\n        refs/loom/schema) exit 1 ;;\n        esac\n    done\nfi\nexit 0\n",
    );

    let out = ctx.run_env(
        &["lock-acquire", "--session", "ses-schema-fail"],
        &[("LOOM_LOCK_RETRIES", Some("1"))],
    );
    assert_status(&out, 10, "SCHEMA-CAS-1 lock-acquire");
    assert_eq!(ctx.git_lock_sha(), None);
}

#[test]
fn schema_cas2_incompatible_schema_blocks_lock_acquire_allows_cleanup() {
    let ctx = CoordRepo::new("loom-coord-schema-cas2");
    let bad_sha = git_hash_object_write(ctx.repo(), b"999");
    assert_status(
        &common::git(ctx.repo(), &["update-ref", "refs/loom/schema", &bad_sha]),
        0,
        "update-ref refs/loom/schema",
    );

    let acq = ctx.assert_read_only_parity(
        &["lock-acquire", "--session", "ses-schema-bad"],
        &[("LOOM_LOCK_RETRIES", Some("1"))],
    );
    assert_status(&acq, 10, "SCHEMA-CAS-2 lock-acquire");

    let cln = ctx.run_env(
        &["cleanup", "--session", "ses-schema-clean"],
        &[("LOOM_LOCK_RETRIES", Some("1"))],
    );
    assert_status(&cln, 0, "SCHEMA-CAS-2 cleanup");
}
