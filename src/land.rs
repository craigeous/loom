use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::io;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use crate::util::{CmdResult, atomic_write_json, plugin_bin_dir, run_git};

const VERSION: &str = "loom-land/1";

#[derive(Debug)]
struct LandErr {
    code: i32,
    msg: String,
}

impl LandErr {
    fn new(code: i32, msg: impl Into<String>) -> Self {
        Self {
            code,
            msg: msg.into(),
        }
    }
}

type LandResult<T> = Result<T, LandErr>;

#[derive(Debug, Clone, Default)]
struct IdentityEnv {
    vars: HashMap<&'static str, String>,
}

impl IdentityEnv {
    fn apply(&self, cmd: &mut Command) {
        for (k, v) in &self.vars {
            cmd.env(k, v);
        }
    }
}

enum CoordRunner {
    External(PathBuf),
    SelfBin(PathBuf),
}

struct LandGuard {
    repo: PathBuf,
    coord_runner: CoordRunner,
    session: String,
    wt: PathBuf,
    br: String,
    locked: bool,
    wt_touched: bool,
}

impl LandGuard {
    fn coord(&self, args: &[&str]) -> CmdResult {
        run_coord(&self.coord_runner, &self.repo, args)
    }

    fn release_lock(&mut self) {
        if self.locked {
            let _ = self.coord(&["lock-release", "--session", &self.session]);
            self.locked = false;
        }
    }

    fn cleanup_wt(&self) {
        let wt_s = self.wt.to_string_lossy();
        let _ = run_git(&self.repo, &["worktree", "remove", "--force", &wt_s]);
        let _ = fs::remove_dir_all(&self.wt);
        let _ = run_git(&self.repo, &["worktree", "prune"]);
        let _ = run_git(&self.repo, &["branch", "-D", &self.br]);
    }
}

impl Drop for LandGuard {
    fn drop(&mut self) {
        self.release_lock();
        if self.wt_touched {
            self.cleanup_wt();
        }
    }
}

fn log_msg(msg: &str) {
    eprintln!("loom-land: {msg}");
}

fn safe_id(s: &str) -> bool {
    if s.is_empty() || s.contains("..") {
        return false;
    }
    let bytes = s.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn message_has_ai_attribution(msg: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"(?i)^[ \t]*(co-authored-by:|signed-off-by:.*(claude|codex|openai|anthropic|gemini|antigravity|bot))")
            .expect("valid attribution regex")
    });
    msg.lines().any(|line| re.is_match(line))
}

fn run_coord(runner: &CoordRunner, repo: &Path, args: &[&str]) -> CmdResult {
    let mut cmd = match runner {
        CoordRunner::External(bin) => {
            let mut c = Command::new(bin);
            c.args(args);
            c
        }
        CoordRunner::SelfBin(exe) => {
            let mut c = Command::new(exe);
            c.arg("coord").args(args);
            c
        }
    };
    let out = cmd.current_dir(repo).stdin(Stdio::null()).output();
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

/// Forward child stdout & stderr directly to stderr so stdout only carries land output.
fn run_git_to_stderr(cwd: &Path, args: &[&str], id_env: Option<&IdentityEnv>) -> io::Result<i32> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(cwd).args(args).stdin(Stdio::null());
    if let Some(env_map) = id_env {
        env_map.apply(&mut cmd);
    }
    if let Ok(fd) = io::stderr().as_fd().try_clone_to_owned() {
        cmd.stdout(Stdio::from(fd));
    } else {
        cmd.stdout(Stdio::null());
    }
    cmd.stderr(Stdio::inherit());
    let status = cmd.status()?;
    Ok(status.code().unwrap_or(1))
}

fn run_shell_to_stderr(
    cwd: &Path,
    script: &str,
    extra_env: &[(&str, &str)],
    id_env: Option<&IdentityEnv>,
) -> io::Result<i32> {
    let bash = env::var("LOOM_TEST_BASH")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "bash".to_string());
    let mut cmd = Command::new(bash);
    cmd.arg("-c")
        .arg(script)
        .current_dir(cwd)
        .stdin(Stdio::null());
    if let Some(env_map) = id_env {
        env_map.apply(&mut cmd);
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    if let Ok(fd) = io::stderr().as_fd().try_clone_to_owned() {
        cmd.stdout(Stdio::from(fd));
    } else {
        cmd.stdout(Stdio::null());
    }
    cmd.stderr(Stdio::inherit());
    let status = cmd.status()?;
    Ok(status.code().unwrap_or(1))
}

fn read_json_file(path: &Path) -> Option<Value> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn state_str(val: Option<&Value>, key: &str) -> String {
    val.and_then(|v| v.get(key))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

struct LandCtx {
    repo: PathBuf,
    remote: String,
    push_dest: String,
    target_ref: String,
    mode: String,
    slice: String,
    session: String,
    head_sha: String,
    gate: String,
    finalize: String,
    cand_only: bool,
    history: String,
    squash_msg: String,
    managed: bool,
    plan_rel: String,
    ev_sha: String,
    ev_gh: String,
    ev_rh: String,
    sdir: PathBuf,
    state_path: PathBuf,
    receipt_path: PathBuf,
    wt: PathBuf,
    br: String,
    cand_ref: String,
    tgt_ref: String,
    base: String,
    init_base: String,
    cand: String,
    cand_tree: String,
    claim: bool,
    id_env: IdentityEnv,
}

impl LandCtx {
    fn lock_ok(&self, guard: &LandGuard, code: i32) -> LandResult<()> {
        let res = guard.coord(&["lock-verify", "--session", &self.session]);
        if res.code != 0 {
            return Err(LandErr::new(code, "publish lock lost or not held"));
        }
        Ok(())
    }

    fn acquire_lock(&self, guard: &mut LandGuard) -> LandResult<()> {
        if guard.locked {
            return Ok(());
        }
        let res = guard.coord(&["lock-acquire", "--session", &self.session]);
        match res.code {
            0 => {
                guard.locked = true;
                Ok(())
            }
            3 => Err(LandErr::new(3, "publish lock busy (retries exhausted)")),
            _ => Err(LandErr::new(10, "cannot acquire publish lock")),
        }
    }

    fn write_json(&self, dest: &Path, val: &Value) -> LandResult<()> {
        atomic_write_json(dest, val)
            .map_err(|_| LandErr::new(10, format!("cannot write {}", dest.display())))
    }

    fn set_attempt(&self, attempt: bool) -> LandResult<()> {
        let mut val = read_json_file(&self.state_path).ok_or_else(|| {
            LandErr::new(10, format!("cannot update {}", self.state_path.display()))
        })?;
        let obj = val.as_object_mut().ok_or_else(|| {
            LandErr::new(10, format!("cannot update {}", self.state_path.display()))
        })?;
        obj.insert("publishAttempt".to_string(), Value::Bool(attempt));
        self.write_json(&self.state_path, &val)
    }

    fn fetch_target(&mut self) -> LandResult<()> {
        let refspec = format!("+{}:{}", self.target_ref, self.tgt_ref);
        let rc = run_git_to_stderr(
            &self.repo,
            &["fetch", "--quiet", "--no-tags", &self.push_dest, &refspec],
            None,
        )
        .unwrap_or(1);
        if rc != 0 {
            return Err(LandErr::new(
                10,
                format!("cannot fetch {} {}", self.remote, self.target_ref),
            ));
        }
        let rev = format!("{}^{{commit}}", self.tgt_ref);
        let res = run_git(&self.repo, &["rev-parse", "--verify", "--quiet", &rev]);
        if res.code != 0 || res.stdout.is_empty() {
            return Err(LandErr::new(10, "cannot resolve fetched target"));
        }
        self.base = res.stdout;
        Ok(())
    }

    fn receipt_matches_slice_session(&self) -> bool {
        let Some(v) = read_json_file(&self.receipt_path) else {
            return false;
        };
        state_str(Some(&v), "slice") == self.slice && state_str(Some(&v), "session") == self.session
    }

    fn receipt_valid(&self) -> bool {
        let Some(v) = read_json_file(&self.receipt_path) else {
            return false;
        };
        let hist = v
            .get("history")
            .and_then(Value::as_str)
            .unwrap_or("granular");
        let tree_ok = if hist == "squash" {
            state_str(Some(&v), "candidateTree") == self.cand_tree
        } else {
            true
        };
        state_str(Some(&v), "schema") == "loom-receipt/v1"
            && state_str(Some(&v), "slice") == self.slice
            && state_str(Some(&v), "session") == self.session
            && state_str(Some(&v), "remote") == self.remote
            && state_str(Some(&v), "targetRef") == self.target_ref
            && state_str(Some(&v), "mode") == self.mode
            && hist == self.history
            && state_str(Some(&v), "candidateSha") == self.cand
            && tree_ok
            && state_str(Some(&v), "sliceHead") == self.head_sha
            && state_str(Some(&v), "gateEvidenceSha256") == self.ev_gh
            && state_str(Some(&v), "reviewEvidenceSha256") == self.ev_rh
    }

    fn verify_integrated(&mut self) -> LandResult<String> {
        let receipt = read_json_file(&self.receipt_path).ok_or_else(|| {
            LandErr::new(
                1,
                format!(
                    "cannot verify integration: missing receipt {}",
                    self.receipt_path.display()
                ),
            )
        })?;
        let r_hist = receipt
            .get("history")
            .and_then(Value::as_str)
            .unwrap_or("granular")
            .to_string();
        let r_cand = state_str(Some(&receipt), "candidateSha");
        let r_base = state_str(Some(&receipt), "finalBase");
        let r_res = state_str(Some(&receipt), "resultSha");
        let r_tree = state_str(Some(&receipt), "candidateTree");
        let r_rtree = state_str(Some(&receipt), "resultTree");

        let shape_ok = state_str(Some(&receipt), "schema") == "loom-receipt/v1"
            && state_str(Some(&receipt), "slice") == self.slice
            && state_str(Some(&receipt), "session") == self.session
            && state_str(Some(&receipt), "remote") == self.remote
            && state_str(Some(&receipt), "targetRef") == self.target_ref
            && state_str(Some(&receipt), "mode") == self.mode
            && state_str(Some(&receipt), "sliceHead") == self.head_sha
            && r_hist == self.history
            && is_hex(&r_cand, 40)
            && is_hex(&r_base, 40)
            && is_hex(&r_res, 40);
        if !shape_ok {
            return Err(LandErr::new(
                1,
                format!(
                    "receipt does not bind slice {} head {} ({})",
                    self.slice, self.head_sha, self.history
                ),
            ));
        }

        self.fetch_target()?;

        if run_git(
            &self.repo,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{r_cand}^{{commit}}"),
            ],
        )
        .code
            != 0
        {
            return Err(LandErr::new(
                10,
                format!("verified candidate {r_cand} is missing in repository"),
            ));
        }
        if run_git(
            &self.repo,
            &["merge-base", "--is-ancestor", &r_cand, &self.tgt_ref],
        )
        .code
            != 0
        {
            return Err(LandErr::new(
                10,
                format!(
                    "verified candidate {r_cand} is not contained in remote {} {}",
                    self.remote, self.target_ref
                ),
            ));
        }

        if run_git(
            &self.repo,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{r_res}^{{commit}}"),
            ],
        )
        .code
            != 0
        {
            return Err(LandErr::new(
                10,
                format!("receipt result {r_res} is missing in repository"),
            ));
        }
        if run_git(
            &self.repo,
            &["merge-base", "--is-ancestor", &r_cand, &r_res],
        )
        .code
            != 0
        {
            return Err(LandErr::new(
                10,
                format!("receipt result {r_res} does not contain candidate {r_cand}"),
            ));
        }
        if run_git(
            &self.repo,
            &["merge-base", "--is-ancestor", &r_res, &self.tgt_ref],
        )
        .code
            != 0
        {
            return Err(LandErr::new(
                10,
                format!(
                    "receipt result {r_res} is not verified in remote {} {}",
                    self.remote, self.target_ref
                ),
            ));
        }

        if r_hist == "squash" {
            if !is_hex(&r_tree, 40) {
                return Err(LandErr::new(
                    10,
                    format!("receipt missing valid candidateTree for squash candidate {r_cand}"),
                ));
            }
            let actual_tree = run_git(
                &self.repo,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("{r_cand}^{{tree}}"),
                ],
            );
            if actual_tree.code != 0 || actual_tree.stdout != r_tree {
                return Err(LandErr::new(
                    10,
                    format!("checked-tree mismatch for candidate {r_cand}"),
                ));
            }
            let parents = run_git(&self.repo, &["rev-list", "--parents", "-n", "1", &r_cand]);
            if parents.stdout != format!("{r_cand} {r_base}") {
                return Err(LandErr::new(
                    10,
                    format!("candidate {r_cand} does not have sole parent {r_base}"),
                ));
            }
            let actual_rtree = run_git(
                &self.repo,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("{r_res}^{{tree}}"),
                ],
            );
            if r_res == r_cand && (actual_rtree.code != 0 || actual_rtree.stdout != r_tree) {
                return Err(LandErr::new(
                    10,
                    format!("checked-tree mismatch for result {r_res}"),
                ));
            }
            if !r_rtree.is_empty() && (actual_rtree.code != 0 || actual_rtree.stdout != r_rtree) {
                return Err(LandErr::new(
                    10,
                    format!("checked-tree mismatch for result {r_res}"),
                ));
            }
            return Ok(format!("integrated {r_cand} {r_tree}"));
        }

        if !r_tree.is_empty() {
            let actual_tree = run_git(
                &self.repo,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("{r_cand}^{{tree}}"),
                ],
            );
            if actual_tree.code != 0 || actual_tree.stdout != r_tree {
                return Err(LandErr::new(
                    10,
                    format!("checked-tree mismatch for candidate {r_cand}"),
                ));
            }
            Ok(format!("integrated {r_cand} {r_tree}"))
        } else {
            Ok(format!("integrated {r_cand}"))
        }
    }

    fn load_deterministic_identity(&mut self) -> LandResult<()> {
        let res = run_git(
            &self.repo,
            &[
                "log",
                "-1",
                "--date=raw",
                "--format=%an|%ae|%ad|%cn|%ce|%cd",
                &self.head_sha,
            ],
        );
        if res.code != 0 {
            return Err(LandErr::new(10, "cannot read slice head identity"));
        }
        let parts: Vec<&str> = res.stdout.splitn(6, '|').collect();
        if parts.len() != 6 {
            return Err(LandErr::new(10, "cannot read slice head identity"));
        }
        self.id_env
            .vars
            .insert("GIT_AUTHOR_NAME", parts[0].to_string());
        self.id_env
            .vars
            .insert("GIT_AUTHOR_EMAIL", parts[1].to_string());
        self.id_env
            .vars
            .insert("GIT_AUTHOR_DATE", parts[2].to_string());
        self.id_env
            .vars
            .insert("GIT_COMMITTER_NAME", parts[3].to_string());
        self.id_env
            .vars
            .insert("GIT_COMMITTER_EMAIL", parts[4].to_string());
        self.id_env
            .vars
            .insert("GIT_COMMITTER_DATE", parts[5].to_string());
        Ok(())
    }

    fn verify_managed_finalization(&self) -> LandResult<()> {
        if !self.managed {
            return Ok(());
        }
        if self.wt.join(&self.plan_rel).exists() {
            return Err(LandErr::new(
                1,
                format!("finalization incomplete: {} still present", self.plan_rel),
            ));
        }
        let arch = format!(".docs/slice-plans/archive/{}.md", self.slice);
        if !self.wt.join(&arch).is_file() {
            return Err(LandErr::new(
                1,
                format!("finalization incomplete: archive/{}.md missing", self.slice),
            ));
        }
        for p in [
            ".docs/slice-plans/README.md",
            ".docs/status/progress.md",
            ".docs/status/handoff.md",
            ".docs/status/roadmap.md",
        ] {
            let diff = run_git(&self.wt, &["diff", "--quiet", &self.base, "HEAD", "--", p]);
            if diff.code == 0 {
                return Err(LandErr::new(
                    1,
                    format!("finalization incomplete: {p} unchanged from base"),
                ));
            }
        }
        Ok(())
    }

    fn run_finalize_hook(&self) -> LandResult<()> {
        if self.finalize.is_empty() {
            return Ok(());
        }
        let rc = run_shell_to_stderr(
            &self.wt,
            &self.finalize,
            &[
                ("LOOM_SLICE", &self.slice),
                ("LOOM_BASE", &self.base),
                ("LOOM_SLICE_HEAD", &self.head_sha),
            ],
            Some(&self.id_env),
        )
        .unwrap_or(1);
        if rc != 0 {
            return Err(LandErr::new(
                10,
                "finalize failed (state, claim and remote untouched)",
            ));
        }
        Ok(())
    }

    fn finalize_candidate_granular(&self) -> LandResult<()> {
        if !self.finalize.is_empty() {
            self.run_finalize_hook()?;
            let st = run_git(&self.wt, &["status", "--porcelain"]);
            if !st.stdout.is_empty() {
                let add_rc =
                    run_git_to_stderr(&self.wt, &["add", "-A"], Some(&self.id_env)).unwrap_or(1);
                if add_rc != 0 {
                    return Err(LandErr::new(10, "cannot commit finalization"));
                }
                let msg = format!("Finalize slice {}", self.slice);
                let commit_rc =
                    run_git_to_stderr(&self.wt, &["commit", "-q", "-m", &msg], Some(&self.id_env))
                        .unwrap_or(1);
                if commit_rc != 0 {
                    return Err(LandErr::new(10, "cannot commit finalization"));
                }
            }
        }
        self.verify_managed_finalization()
    }

    fn write_state(&self) -> LandResult<()> {
        fs::create_dir_all(&self.sdir)
            .map_err(|_| LandErr::new(10, "cannot create session directory"))?;
        let val = json!({
            "schema": "loom-candidate/v1",
            "slice": self.slice,
            "session": self.session,
            "remote": self.remote,
            "targetRef": self.target_ref,
            "mode": self.mode,
            "history": self.history,
            "sliceHead": self.head_sha,
            "baseCommit": self.base,
            "candidateSha": self.cand,
            "candidateTree": self.cand_tree,
            "gate": self.gate,
            "finalize": self.finalize,
            "message": self.squash_msg,
            "gateEvidenceSha256": self.ev_gh,
            "reviewEvidenceSha256": self.ev_rh,
        });
        self.write_json(&self.state_path, &val)
    }

    fn write_receipt(
        &self,
        push_outcome: &str,
        verify_outcome: &str,
        result_sha: &str,
    ) -> LandResult<()> {
        let rtree_res = run_git(
            &self.repo,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{result_sha}^{{tree}}"),
            ],
        );
        if rtree_res.code != 0 || rtree_res.stdout.is_empty() {
            return Err(LandErr::new(
                10,
                format!("cannot resolve result tree for {result_sha}"),
            ));
        }
        let val = json!({
            "schema": "loom-receipt/v1",
            "helper": VERSION,
            "slice": self.slice,
            "session": self.session,
            "remote": self.remote,
            "targetRef": self.target_ref,
            "mode": self.mode,
            "history": self.history,
            "sliceHead": self.head_sha,
            "initialBase": self.init_base,
            "finalBase": self.base,
            "candidateSha": self.cand,
            "candidateTree": self.cand_tree,
            "resultSha": result_sha,
            "resultTree": rtree_res.stdout,
            "gate": self.gate,
            "gateEvidenceSha256": self.ev_gh,
            "reviewEvidenceSha256": self.ev_rh,
            "push": push_outcome,
            "verification": verify_outcome,
        });
        self.write_json(&self.receipt_path, &val)
    }

    fn build(&mut self, guard: &mut LandGuard) -> LandResult<()> {
        guard.wt_touched = true;
        guard.cleanup_wt();
        let st_json = read_json_file(&self.state_path);
        let prev = state_str(st_json.as_ref(), "candidateSha");

        if let Some(parent) = self.wt.parent() {
            fs::create_dir_all(parent)
                .map_err(|_| LandErr::new(10, "cannot create candidate worktree directory"))?;
        }
        self.load_deterministic_identity()?;

        let cand_ref_sha = run_git(
            &self.repo,
            &["rev-parse", "--verify", "--quiet", &self.cand_ref],
        )
        .stdout;

        let mut reuse_ok = false;
        if !prev.is_empty() && cand_ref_sha == prev {
            let st_hist = st_json
                .as_ref()
                .and_then(|v| v.get("history"))
                .and_then(Value::as_str)
                .unwrap_or("granular");
            let matches = state_str(st_json.as_ref(), "slice") == self.slice
                && state_str(st_json.as_ref(), "session") == self.session
                && state_str(st_json.as_ref(), "remote") == self.remote
                && state_str(st_json.as_ref(), "targetRef") == self.target_ref
                && state_str(st_json.as_ref(), "mode") == self.mode
                && state_str(st_json.as_ref(), "sliceHead") == self.head_sha
                && state_str(st_json.as_ref(), "baseCommit") == self.base
                && state_str(st_json.as_ref(), "finalize") == self.finalize
                && st_hist == self.history
                && state_str(st_json.as_ref(), "message") == self.squash_msg;
            if matches {
                reuse_ok = true;
                if self.history == "squash" {
                    let parents = run_git(&self.repo, &["rev-list", "--parents", "-n", "1", &prev]);
                    if parents.stdout != format!("{prev} {}", self.base) {
                        reuse_ok = false;
                    }
                }
            }
        }

        let wt_s = self.wt.to_string_lossy().into_owned();
        if reuse_ok {
            let rc = run_git_to_stderr(
                &self.repo,
                &["worktree", "add", "-q", "-b", &self.br, &wt_s, &prev],
                Some(&self.id_env),
            )
            .unwrap_or(1);
            if rc != 0 {
                return Err(LandErr::new(10, "cannot create candidate worktree"));
            }
        } else {
            let rc = run_git_to_stderr(
                &self.repo,
                &["worktree", "add", "-q", "-b", &self.br, &wt_s, &self.base],
                Some(&self.id_env),
            )
            .unwrap_or(1);
            if rc != 0 {
                return Err(LandErr::new(10, "cannot create candidate worktree"));
            }
            if self.history == "squash" {
                let mrc = run_git_to_stderr(
                    &self.wt,
                    &["merge", "-q", "--squash", &self.head_sha],
                    Some(&self.id_env),
                )
                .unwrap_or(1);
                if mrc != 0 {
                    let _ = run_git(&self.wt, &["reset", "--hard", "-q", "HEAD"]);
                    return Err(LandErr::new(
                        3,
                        format!(
                            "merge conflict integrating {} onto {}",
                            self.head_sha, self.base
                        ),
                    ));
                }
                self.run_finalize_hook()?;
                if run_git_to_stderr(&self.wt, &["add", "-A"], Some(&self.id_env)).unwrap_or(1) != 0
                {
                    return Err(LandErr::new(10, "cannot stage squashed candidate"));
                }
                if run_git(&self.wt, &["diff", "--cached", "--quiet"]).code == 0 {
                    return Err(LandErr::new(
                        1,
                        format!(
                            "nothing to integrate: candidate tree matches base {}",
                            self.base
                        ),
                    ));
                }
                if run_git_to_stderr(
                    &self.wt,
                    &["commit", "-q", "-m", &self.squash_msg],
                    Some(&self.id_env),
                )
                .unwrap_or(1)
                    != 0
                {
                    return Err(LandErr::new(10, "cannot commit squashed candidate"));
                }
                let head_res = run_git(&self.wt, &["rev-parse", "HEAD"]);
                if head_res.code != 0 || head_res.stdout.is_empty() {
                    return Err(LandErr::new(10, "cannot resolve candidate"));
                }
                self.cand = head_res.stdout;
                let parents = run_git(&self.wt, &["rev-list", "--parents", "-n", "1", &self.cand]);
                if parents.stdout != format!("{} {}", self.cand, self.base) {
                    return Err(LandErr::new(
                        10,
                        format!(
                            "squash candidate {} does not have sole parent {}",
                            self.cand, self.base
                        ),
                    ));
                }
                self.verify_managed_finalization()?;
            } else {
                let msg = format!("Integrate slice {}", self.slice);
                let mrc = run_git_to_stderr(
                    &self.wt,
                    &["merge", "-q", "--no-ff", "-m", &msg, &self.head_sha],
                    Some(&self.id_env),
                )
                .unwrap_or(1);
                if mrc != 0 {
                    let _ = run_git(&self.wt, &["merge", "--abort"]);
                    return Err(LandErr::new(
                        3,
                        format!(
                            "merge conflict integrating {} onto {}",
                            self.head_sha, self.base
                        ),
                    ));
                }
                self.finalize_candidate_granular()?;
            }
        }

        let cand_res = run_git(&self.wt, &["rev-parse", "HEAD"]);
        if cand_res.code != 0 || cand_res.stdout.is_empty() {
            return Err(LandErr::new(10, "cannot resolve candidate"));
        }
        self.cand = cand_res.stdout;

        let tree_res = run_git(&self.wt, &["rev-parse", &format!("{}^{{tree}}", self.cand)]);
        if tree_res.code != 0 || tree_res.stdout.is_empty() {
            return Err(LandErr::new(10, "cannot resolve candidate tree"));
        }
        self.cand_tree = tree_res.stdout;

        if run_git(&self.repo, &["update-ref", &self.cand_ref, &self.cand]).code != 0 {
            return Err(LandErr::new(10, "cannot record candidate ref"));
        }
        self.write_state()?;

        let manifest = json!({
            "slice": self.slice,
            "session": self.session,
            "remote": self.remote,
            "targetRef": self.target_ref,
            "mode": self.mode,
            "history": self.history,
            "sliceHead": self.head_sha,
            "baseCommit": self.base,
            "candidateTree": self.cand_tree,
        });
        let manifest_path = self.sdir.join("candidate-manifest.json");
        self.write_json(&manifest_path, &manifest)?;

        let gate_rc = run_shell_to_stderr(&self.wt, &self.gate, &[], None).unwrap_or(1);
        if gate_rc != 0 {
            return Err(LandErr::new(
                10,
                format!("gate failed for candidate {} (state preserved)", self.cand),
            ));
        }

        let dirty = run_git(&self.wt, &["status", "--porcelain"]);
        let cur_head = run_git(&self.wt, &["rev-parse", "HEAD"]);
        if !dirty.stdout.is_empty() || cur_head.stdout != self.cand {
            return Err(LandErr::new(
                10,
                format!("candidate {} was dirtied or changed by the gate", self.cand),
            ));
        }
        Ok(())
    }

    fn finish(&mut self, guard: &mut LandGuard) -> LandResult<String> {
        if self.claim {
            self.acquire_lock(guard)?;
            self.lock_ok(guard, 10)?;
            let rc = guard
                .coord(&["release-claim", &self.slice, "--session", &self.session])
                .code;
            if rc != 0 {
                return Err(LandErr::new(
                    10,
                    "published and receipted, but release-claim failed",
                ));
            }
        }
        guard.release_lock();
        guard.cleanup_wt();
        guard.wt_touched = false;
        let _ = run_git(&self.repo, &["update-ref", "-d", &self.cand_ref]);
        if self.state_path.is_file() {
            self.set_attempt(false)?;
        }
        let sym = run_git(&self.repo, &["symbolic-ref", "-q", "HEAD"]);
        let st = run_git(&self.repo, &["status", "--porcelain"]);
        if sym.stdout == self.target_ref && st.stdout.is_empty() {
            let ff = run_git(&self.repo, &["merge", "-q", "--ff-only", &self.cand]);
            if ff.code != 0 {
                log_msg("local mirror not fast-forwarded (ignored)");
            }
        }
        Ok(format!("landed {}", self.cand))
    }
}

fn run_land(args: &[String]) -> LandResult<String> {
    if let Ok(inv) = env::var("LOOM_INVOKED_AS")
        && !inv.is_empty()
        && !inv.starts_with('/')
    {
        return Err(LandErr::new(1, "must be invoked by absolute path"));
    }

    let mut repo = String::new();
    let mut remote = String::new();
    let mut target_ref = String::new();
    let mut mode = String::new();
    let mut slice = String::new();
    let mut sid = String::new();
    let mut head_rev = String::new();
    let mut evidence = String::new();
    let mut gate = "scripts/check".to_string();
    let mut finalize = String::new();
    let mut cand_only = false;
    let mut history = "squash".to_string();
    let mut commit_msg = String::new();
    let mut commit_msg_set = false;
    let mut verify_integrated = false;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--candidate-only" => {
                cand_only = true;
                i += 1;
            }
            "--verify-integrated" => {
                verify_integrated = true;
                i += 1;
            }
            "--repo" | "--remote" | "--target-ref" | "--mode" | "--slice" | "--session"
            | "--head" | "--gate" | "--finalize" | "--evidence" | "--history" | "--message" => {
                if i + 1 >= args.len() {
                    return Err(LandErr::new(1, format!("{a} requires a value")));
                }
                let val = args[i + 1].clone();
                match a {
                    "--repo" => repo = val,
                    "--remote" => remote = val,
                    "--target-ref" => target_ref = val,
                    "--mode" => mode = val,
                    "--slice" => slice = val,
                    "--session" => sid = val,
                    "--head" => head_rev = val,
                    "--gate" => gate = val,
                    "--finalize" => finalize = val,
                    "--evidence" => evidence = val,
                    "--history" => history = val,
                    "--message" => {
                        commit_msg = val;
                        commit_msg_set = true;
                    }
                    _ => {}
                }
                i += 2;
            }
            _ => {
                return Err(LandErr::new(
                    1,
                    format!("unknown argument: {a} (see header for usage)"),
                ));
            }
        }
    }

    if repo.is_empty()
        || remote.is_empty()
        || target_ref.is_empty()
        || slice.is_empty()
        || sid.is_empty()
        || head_rev.is_empty()
    {
        return Err(LandErr::new(
            1,
            "missing required argument (see header for usage)",
        ));
    }
    if cand_only && verify_integrated {
        return Err(LandErr::new(
            1,
            "--candidate-only and --verify-integrated are mutually exclusive",
        ));
    }
    match mode.as_str() {
        "remote-direct" => {}
        "pr-per-slice" | "merge-queue" => {
            return Err(LandErr::new(
                1,
                format!(
                    "mode '{mode}' cannot prove the ADR 0028 landing contract in loom-land; failing closed without switching modes"
                ),
            ));
        }
        _ => {
            return Err(LandErr::new(
                1,
                format!("unsupported mode: '{mode}' (only remote-direct)"),
            ));
        }
    }
    if history != "squash" && history != "granular" {
        return Err(LandErr::new(
            1,
            format!("invalid --history: '{history}' (expected squash or granular)"),
        ));
    }
    if commit_msg_set {
        if commit_msg.is_empty() {
            return Err(LandErr::new(1, "--message must be nonempty"));
        }
        if message_has_ai_attribution(&commit_msg) {
            return Err(LandErr::new(
                1,
                "--message must be author-neutral (no Co-Authored-By or AI attribution)",
            ));
        }
    }
    let squash_msg = if history == "squash" {
        if commit_msg.is_empty() {
            format!("Land slice {slice}")
        } else {
            commit_msg
        }
    } else {
        String::new()
    };

    if !target_ref.starts_with("refs/heads/") || target_ref.len() <= "refs/heads/".len() {
        return Err(LandErr::new(
            1,
            "--target-ref must be a full refs/heads/ ref",
        ));
    }
    if Command::new("git")
        .args(["check-ref-format", &target_ref])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| !s.success())
        .unwrap_or(true)
    {
        return Err(LandErr::new(1, "invalid --target-ref"));
    }
    if !safe_id(&slice) {
        return Err(LandErr::new(1, "invalid --slice"));
    }
    if !safe_id(&sid) {
        return Err(LandErr::new(1, "invalid --session"));
    }
    if gate.is_empty() {
        return Err(LandErr::new(1, "--gate must be nonempty"));
    }

    let top_res = run_git(Path::new(&repo), &["rev-parse", "--show-toplevel"]);
    if top_res.code != 0 || top_res.stdout.is_empty() {
        return Err(LandErr::new(1, "--repo is not a git repository"));
    }
    let repo_root = PathBuf::from(&top_res.stdout);

    if run_git(&repo_root, &["remote", "get-url", &remote]).code != 0 {
        return Err(LandErr::new(1, format!("unknown remote: {remote}")));
    }

    let head_res = run_git(
        &repo_root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{head_rev}^{{commit}}"),
        ],
    );
    if head_res.code != 0 || head_res.stdout.is_empty() {
        return Err(LandErr::new(1, "--head is not a valid commit"));
    }
    let head_sha = head_res.stdout;

    let plan_rel = format!(".docs/slice-plans/{slice}.md");
    let mut managed = false;
    if !verify_integrated {
        let plan_show = run_git(&repo_root, &["show", &format!("{head_sha}:{plan_rel}")]);
        if plan_show.code == 0 {
            managed = true;
            let ready = plan_show
                .stdout
                .lines()
                .any(|l| l.trim_end_matches([' ', '\t']) == "Status: Ready to Publish");
            if !ready {
                return Err(LandErr::new(
                    1,
                    format!("{plan_rel} at {head_sha} is not 'Status: Ready to Publish'"),
                ));
            }
            if finalize.is_empty() {
                return Err(LandErr::new(
                    1,
                    format!("managed slice {slice} requires --finalize"),
                ));
            }
        }
    }

    let mut ev_sha = String::new();
    let mut ev_gh = String::new();
    let mut ev_rh = String::new();
    if !cand_only && !verify_integrated {
        let ev_path = Path::new(&evidence);
        if evidence.is_empty() || !ev_path.is_file() {
            return Err(LandErr::new(1, "publication requires --evidence <file>"));
        }
        let ev_val = read_json_file(ev_path).ok_or_else(|| {
            LandErr::new(
                1,
                format!("evidence is not valid loom-evidence/v1 for gate '{gate}'"),
            )
        })?;
        let ev_cand = state_str(Some(&ev_val), "candidateSha");
        let ev_gate = state_str(Some(&ev_val), "gate");
        let ev_g_hash = state_str(Some(&ev_val), "gateEvidenceSha256");
        let ev_r_hash = state_str(Some(&ev_val), "reviewEvidenceSha256");
        let valid = state_str(Some(&ev_val), "schema") == "loom-evidence/v1"
            && is_hex(&ev_cand, 40)
            && ev_gate == gate
            && is_hex(&ev_g_hash, 64)
            && is_hex(&ev_r_hash, 64);
        if !valid {
            return Err(LandErr::new(
                1,
                format!("evidence is not valid loom-evidence/v1 for gate '{gate}'"),
            ));
        }
        ev_sha = ev_cand;
        ev_gh = ev_g_hash;
        ev_rh = ev_r_hash;
    }

    let gitdir_res = run_git(&repo_root, &["rev-parse", "--absolute-git-dir"]);
    if gitdir_res.code != 0 || gitdir_res.stdout.is_empty() {
        return Err(LandErr::new(10, "cannot resolve git dir"));
    }
    let gitdir = PathBuf::from(&gitdir_res.stdout);
    let sdir = gitdir.join("loom").join(format!("session-{sid}"));
    let state_path = sdir.join("candidate.json");
    let receipt_path = sdir.join("publication-receipt.json");
    let wt = gitdir.join("loom").join(format!("land-{sid}")).join("wt");
    let br = format!("loom-land/{sid}-{slice}");
    let cand_ref = format!("refs/loom/land/{sid}/candidate");
    let tgt_ref = format!("refs/loom/land/{sid}/target");

    let push_url = run_git(
        &repo_root,
        &["config", "--get", &format!("remote.{remote}.pushurl")],
    );
    let push_dest = if push_url.code == 0 && !push_url.stdout.is_empty() {
        push_url.stdout
    } else {
        let url = run_git(
            &repo_root,
            &["config", "--get", &format!("remote.{remote}.url")],
        );
        if url.code == 0 && !url.stdout.is_empty() {
            url.stdout
        } else {
            remote.clone()
        }
    };

    let coord_runner = env::var("LOOM_COORD_BIN")
        .ok()
        .filter(|s| !s.is_empty())
        .map(|v| CoordRunner::External(PathBuf::from(v)))
        .unwrap_or_else(|| match env::current_exe() {
            Ok(exe) => CoordRunner::SelfBin(exe),
            Err(_) => CoordRunner::External(plugin_bin_dir().join("loom-coord")),
        });

    let mut ctx = LandCtx {
        repo: repo_root.clone(),
        remote: remote.clone(),
        push_dest,
        target_ref: target_ref.clone(),
        mode,
        slice: slice.clone(),
        session: sid.clone(),
        head_sha,
        gate,
        finalize,
        cand_only,
        history,
        squash_msg,
        managed,
        plan_rel,
        ev_sha,
        ev_gh,
        ev_rh,
        sdir,
        state_path,
        receipt_path,
        wt: wt.clone(),
        br: br.clone(),
        cand_ref,
        tgt_ref,
        base: String::new(),
        init_base: String::new(),
        cand: String::new(),
        cand_tree: String::new(),
        claim: false,
        id_env: IdentityEnv::default(),
    };

    if verify_integrated {
        return ctx.verify_integrated();
    }

    let claims_res = run_coord(&coord_runner, &repo_root, &["list-claims"]);
    if claims_res.code != 0 {
        return Err(LandErr::new(10, "cannot list claims"));
    }
    let holds_claim = claims_res.stdout.lines().any(|line| {
        let mut parts = line.split('\t');
        matches!((parts.next(), parts.next()), (Some(s), Some(c)) if s == slice && c == sid)
    });
    if holds_claim {
        ctx.claim = true;
    } else if cand_only || !ctx.receipt_matches_slice_session() {
        return Err(LandErr::new(
            5,
            format!("session {sid} does not hold the claim for {slice}"),
        ));
    }

    let mut guard = LandGuard {
        repo: repo_root,
        coord_runner,
        session: sid,
        wt,
        br,
        locked: false,
        wt_touched: false,
    };

    fs::create_dir_all(&ctx.sdir)
        .map_err(|_| LandErr::new(10, "cannot create session directory"))?;
    ctx.fetch_target()?;
    ctx.init_base = ctx.base.clone();

    let st_json = read_json_file(&ctx.state_path);
    let prev_cand = state_str(st_json.as_ref(), "candidateSha");

    // Recovery: a recorded candidate for these inputs is already contained in the remote target.
    if !ctx.cand_only && !prev_cand.is_empty() && prev_cand == ctx.ev_sha {
        let st_hist = st_json
            .as_ref()
            .and_then(|v| v.get("history"))
            .and_then(Value::as_str)
            .unwrap_or("granular");
        let meta_matches = state_str(st_json.as_ref(), "slice") == ctx.slice
            && state_str(st_json.as_ref(), "session") == ctx.session
            && state_str(st_json.as_ref(), "remote") == ctx.remote
            && state_str(st_json.as_ref(), "targetRef") == ctx.target_ref
            && state_str(st_json.as_ref(), "sliceHead") == ctx.head_sha
            && st_hist == ctx.history;
        if meta_matches
            && run_git(
                &ctx.repo,
                &["merge-base", "--is-ancestor", &prev_cand, &ctx.tgt_ref],
            )
            .code
                == 0
        {
            ctx.cand_tree = run_git(
                &ctx.repo,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("{prev_cand}^{{tree}}"),
                ],
            )
            .stdout;
            let prev_tree = state_str(st_json.as_ref(), "candidateTree");
            let mut recover_ok = true;
            if ctx.history == "squash" {
                if ctx.cand_tree.is_empty() || prev_tree.is_empty() || ctx.cand_tree != prev_tree {
                    recover_ok = false;
                }
                let st_base = state_str(st_json.as_ref(), "baseCommit");
                let parents =
                    run_git(&ctx.repo, &["rev-list", "--parents", "-n", "1", &prev_cand]).stdout;
                if parents != format!("{prev_cand} {st_base}") {
                    recover_ok = false;
                }
            }
            if recover_ok {
                log_msg(&format!(
                    "candidate {prev_cand} already contained in {} {}; completing without republishing",
                    ctx.remote, ctx.target_ref
                ));
                ctx.cand = prev_cand;
                if !ctx.receipt_valid() {
                    if !ctx.claim {
                        return Err(LandErr::new(
                            5,
                            format!(
                                "no receipt for {} candidate {} and session {} does not hold the claim",
                                ctx.slice, ctx.cand, ctx.session
                            ),
                        ));
                    }
                    ctx.acquire_lock(&mut guard)?;
                    ctx.lock_ok(&guard, 10)?;
                    ctx.fetch_target()?;
                    if run_git(
                        &ctx.repo,
                        &["merge-base", "--is-ancestor", &ctx.cand, &ctx.tgt_ref],
                    )
                    .code
                        != 0
                    {
                        return Err(LandErr::new(
                            10,
                            format!(
                                "candidate {} no longer contained in remote {} {}; owner action required",
                                ctx.cand, ctx.remote, ctx.target_ref
                            ),
                        ));
                    }
                    let tip = ctx.base.clone();
                    ctx.base = state_str(st_json.as_ref(), "baseCommit");
                    ctx.init_base = ctx.base.clone();
                    ctx.write_receipt("recovered", "contained", &tip)?;
                    ctx.lock_ok(&guard, 10)?;
                }
                return ctx.finish(&mut guard);
            }
        }
    }

    if !prev_cand.is_empty()
        && st_json.as_ref().and_then(|v| v.get("publishAttempt")) == Some(&Value::Bool(true))
    {
        return Err(LandErr::new(
            10,
            format!(
                "prior publication of {prev_cand} is unresolved and not contained in {} {}; owner action required (state preserved)",
                ctx.remote, ctx.target_ref
            ),
        ));
    }

    if !ctx.claim {
        return Err(LandErr::new(
            5,
            format!(
                "session {} does not hold the claim for {}",
                ctx.session, ctx.slice
            ),
        ));
    }

    ctx.build(&mut guard)?;
    if ctx.cand_only {
        guard.cleanup_wt();
        guard.wt_touched = false;
        return Ok(ctx.cand.clone());
    }
    if ctx.cand != ctx.ev_sha {
        if prev_cand == ctx.ev_sha {
            return Err(LandErr::new(
                3,
                format!(
                    "contention: target moved, candidate rebuilt at {}; fresh review evidence bound to {} is required before publication",
                    ctx.cand, ctx.cand
                ),
            ));
        }
        return Err(LandErr::new(
            1,
            format!(
                "evidence candidateSha {} does not match candidate {}",
                ctx.ev_sha, ctx.cand
            ),
        ));
    }

    ctx.acquire_lock(&mut guard)?;
    ctx.fetch_target()?;
    let recorded_base = state_str(read_json_file(&ctx.state_path).as_ref(), "baseCommit");
    if ctx.base != recorded_base {
        guard.release_lock();
        return Err(LandErr::new(
            3,
            format!(
                "contention: target moved from {recorded_base} to {}; will rebuild next run (fresh review evidence needed)",
                ctx.base
            ),
        ));
    }
    ctx.lock_ok(&guard, 5)?;
    ctx.set_attempt(true)?;

    let push_spec = format!("{}:{}", ctx.cand, ctx.target_ref);
    let push_rc = run_git_to_stderr(
        &ctx.repo,
        &["push", "--quiet", &ctx.push_dest, &push_spec],
        None,
    )
    .unwrap_or(1);
    let push_label = if push_rc == 0 { "pushed" } else { "rejected" };

    let ls_res = run_git(&ctx.repo, &["ls-remote", &ctx.push_dest, &ctx.target_ref]);
    let ls_ok = ls_res.code == 0;
    let remote_sha = if ls_ok {
        ls_res
            .stdout
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().next())
            .unwrap_or("")
            .to_string()
    } else {
        String::new()
    };

    if remote_sha != ctx.cand {
        let mut fetched = String::new();
        if ls_ok && !remote_sha.is_empty() {
            let refspec = format!("+{}:{}", ctx.target_ref, ctx.tgt_ref);
            let frc = run_git_to_stderr(
                &ctx.repo,
                &["fetch", "--quiet", "--no-tags", &ctx.push_dest, &refspec],
                None,
            )
            .unwrap_or(1);
            if frc == 0 {
                let r = run_git(
                    &ctx.repo,
                    &[
                        "rev-parse",
                        "--verify",
                        "--quiet",
                        &format!("{}^{{commit}}", ctx.tgt_ref),
                    ],
                );
                if r.code == 0 {
                    fetched = r.stdout;
                }
            }
        }
        if !fetched.is_empty() && fetched == remote_sha {
            let anc = run_git(
                &ctx.repo,
                &["merge-base", "--is-ancestor", &ctx.cand, &remote_sha],
            )
            .code;
            if push_label == "rejected" && anc == 0 {
                ctx.write_receipt(push_label, "contained", &remote_sha)?;
                ctx.lock_ok(&guard, 10)?;
                return ctx.finish(&mut guard);
            }
            if push_label == "rejected" && anc == 1 {
                let rc_in = run_git(
                    &ctx.repo,
                    &["merge-base", "--is-ancestor", &remote_sha, &ctx.cand],
                )
                .code;
                let rc_base = run_git(
                    &ctx.repo,
                    &["merge-base", "--is-ancestor", &ctx.base, &remote_sha],
                )
                .code;
                if rc_in == 1 && rc_base == 0 {
                    ctx.set_attempt(false)?;
                    return Err(LandErr::new(
                        3,
                        format!(
                            "push rejected: target moved to {remote_sha}; will rebuild next run (fresh review evidence needed)"
                        ),
                    ));
                }
            }
        }
        let remote_desc = if remote_sha.is_empty() {
            "unreadable"
        } else {
            &remote_sha
        };
        return Err(LandErr::new(
            10,
            format!(
                "push {push_label} but remote target {remote_desc} != candidate {}; unverified (publication attempt preserved, owner action required)",
                ctx.cand
            ),
        ));
    }

    ctx.write_receipt(push_label, "verified", &remote_sha)?;
    ctx.lock_ok(&guard, 10)?;
    ctx.finish(&mut guard)
}

pub fn main(args: &[String]) -> i32 {
    match run_land(args) {
        Ok(out) => {
            println!("{out}");
            0
        }
        Err(err) => {
            log_msg(&err.msg);
            err.code
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_attribution_blocks_trailers_and_allows_neutral() {
        assert!(message_has_ai_attribution(
            "Title\n\nCo-Authored-By: Claude <noreply@anthropic.com>"
        ));
        assert!(message_has_ai_attribution(
            "Signed-off-by: OpenAI Bot <b@x>"
        ));
        assert!(!message_has_ai_attribution("Ship feature slice-a"));
    }

    #[test]
    fn safe_id_matches_land_grammar() {
        assert!(safe_id("slice-a_1.0"));
        assert!(!safe_id("../x"));
        assert!(!safe_id("-bad"));
        assert!(!safe_id(""));
    }
}
