use chrono::Utc;
use regex::Regex;
use serde::Serialize;
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use crate::util::{is_executable_regular_file, plugin_root_dir, run_git, run_git_cwd};

const REPORT_SCHEMA: &str = "loom-doctor-report/v1";

#[derive(Debug, Clone, Serialize)]
struct CheckEntry {
    id: &'static str,
    status: &'static str,
    evidence: String,
}

#[derive(Debug, Clone, Serialize)]
struct DoctorReport {
    schema: &'static str,
    result: &'static str,
    checks: Vec<CheckEntry>,
}

fn ver_ge(version_text: &str, fmajor: u64, fminor: u64) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re =
        RE.get_or_init(|| Regex::new(r"^[^0-9]*([0-9]+)\.([0-9]+)").expect("valid version regex"));
    let Some(caps) = re.captures(version_text) else {
        return false;
    };
    let Ok(major) = caps[1].parse::<u64>() else {
        return false;
    };
    let Ok(minor) = caps[2].parse::<u64>() else {
        return false;
    };
    major > fmajor || (major == fmajor && minor >= fminor)
}

fn norm_int(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.trim_start_matches('0')
        .parse::<u64>()
        .or_else(|_| if s.contains('0') { Ok(0) } else { Err(()) })
        .ok()
}

fn run_cmd_stdout(program: &str, args: &[&str]) -> String {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .ok()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .trim_end_matches(['\r', '\n'])
                .to_string()
        })
        .unwrap_or_default()
}

fn current_bash_version() -> String {
    if let Ok(v) = std::env::var("LOOM_DOCTOR_BASH_VERSION")
        && !v.is_empty()
    {
        return v;
    }
    let bash = std::env::var("LOOM_TEST_BASH")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/bin/bash".to_string());
    run_cmd_stdout(&bash, &["-c", "printf %s \"$BASH_VERSION\""])
}

fn check_host_and_os() -> CheckEntry {
    let os = run_cmd_stdout("uname", &["-s"]);
    let arch = run_cmd_stdout("uname", &["-m"]);
    let rel = run_cmd_stdout("uname", &["-r"]);
    let bash_ver = current_bash_version();

    let major_ok = rel
        .split('.')
        .next()
        .and_then(|m| {
            if !m.is_empty() && m.bytes().all(|b| b.is_ascii_digit()) {
                m.parse::<u64>().ok()
            } else {
                None
            }
        })
        .is_some_and(|m| m >= 23);

    let ok = match (os.as_str(), arch.as_str()) {
        ("Darwin", "arm64") | ("Darwin", "x86_64") => major_ok,
        ("Linux", "x86_64") => true,
        _ => false,
    };

    if !ok {
        let os_s = if os.is_empty() { "unknown" } else { &os };
        let arch_s = if arch.is_empty() { "unknown" } else { &arch };
        let rel_s = if rel.is_empty() { "unknown" } else { &rel };
        CheckEntry {
            id: "host_and_os",
            status: "error",
            evidence: format!(
                "unsupported host: {os_s} {arch_s} {rel_s} (spec 10 supports macOS 14+ and Linux x86-64)"
            ),
        }
    } else if !ver_ge(&bash_ver, 3, 2) {
        let bv = if bash_ver.is_empty() {
            "unknown"
        } else {
            &bash_ver
        };
        CheckEntry {
            id: "host_and_os",
            status: "error",
            evidence: format!("unsupported shell: bash {bv} (need >= 3.2)"),
        }
    } else {
        CheckEntry {
            id: "host_and_os",
            status: "pass",
            evidence: format!("{os} {arch} {rel}, bash {bash_ver}"),
        }
    }
}

fn can_sha256(program: &str, args: &[&str]) -> bool {
    let Ok(mut child) = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(b"x");
    }
    child.wait().is_ok_and(|s| s.success())
}

fn check_required_tools() -> CheckEntry {
    let mut missing = String::new();
    let bash_ver = current_bash_version();
    if !ver_ge(&bash_ver, 3, 2) {
        missing.push_str(" bash>=3.2");
    }
    let git_ver = run_cmd_stdout("git", &["--version"]);
    if !ver_ge(&git_ver, 2, 34) {
        missing.push_str(" git>=2.34");
    }
    let jq_ver = run_cmd_stdout("jq", &["--version"]);
    if !ver_ge(&jq_ver, 1, 6) {
        missing.push_str(" jq>=1.6");
    }
    let node_ver = run_cmd_stdout("node", &["--version"]);
    if !ver_ge(&node_ver, 18, 0) {
        missing.push_str(" node>=18");
    }
    if !can_sha256("shasum", &["-a", "256"]) && !can_sha256("sha256sum", &[]) {
        missing.push_str(" sha256(shasum|sha256sum)");
    }

    if !missing.is_empty() {
        CheckEntry {
            id: "required_tools",
            status: "error",
            evidence: format!("missing or too old:{missing}"),
        }
    } else {
        CheckEntry {
            id: "required_tools",
            status: "pass",
            evidence: "bash, git>=2.34, jq>=1.6, node>=18, sha256 usable".to_string(),
        }
    }
}

fn check_git_identity(repo_root: Option<&Path>) -> CheckEntry {
    let top = repo_root.unwrap_or_else(|| Path::new("."));
    let res = run_git(top, &["var", "GIT_AUTHOR_IDENT"]);
    if res.code != 0 {
        return CheckEntry {
            id: "git_identity",
            status: "error",
            evidence: "effective Git author identity unavailable (git var failed)".to_string(),
        };
    }
    let ident = res.stdout;
    let name = ident.split(" <").next().unwrap_or("");
    let email = ident
        .split_once('<')
        .and_then(|(_, rest)| rest.split_once('>'))
        .map(|(e, _)| e)
        .unwrap_or("");
    if name.is_empty() || email.is_empty() || email == "loom@localhost" {
        CheckEntry {
            id: "git_identity",
            status: "error",
            evidence: "effective Git identity incomplete or placeholder (name or email empty or loom@localhost)".to_string(),
        }
    } else {
        CheckEntry {
            id: "git_identity",
            status: "pass",
            evidence: "effective Git name and email are set".to_string(),
        }
    }
}

fn check_repo_cleanliness(repo_root: Option<&Path>) -> CheckEntry {
    let Some(root) = repo_root else {
        return CheckEntry {
            id: "repo_cleanliness",
            status: "error",
            evidence: "not inside a Git work tree; status unavailable".to_string(),
        };
    };
    let res = run_git(root, &["status", "--porcelain", "--untracked-files=normal"]);
    if res.code != 0 {
        CheckEntry {
            id: "repo_cleanliness",
            status: "error",
            evidence: "git status failed".to_string(),
        }
    } else if !res.stdout.is_empty() {
        let count = res.stdout.lines().count();
        CheckEntry {
            id: "repo_cleanliness",
            status: "warning",
            evidence: format!("working tree has {count} uncommitted or untracked path(s)"),
        }
    } else {
        CheckEntry {
            id: "repo_cleanliness",
            status: "pass",
            evidence: "working tree clean".to_string(),
        }
    }
}

fn walk_untracked_files(dir: &Path, base: &Path, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name == ".git" {
            continue;
        }
        let path = entry.path();
        if let Ok(ft) = entry.file_type() {
            if ft.is_dir() {
                walk_untracked_files(&path, base, out);
            } else if ft.is_file()
                && let Ok(rel) = path.strip_prefix(base)
            {
                out.push(rel.to_string_lossy().into_owned());
            }
        }
    }
}

fn near_empty(repo_root: &Path) -> bool {
    let files: Vec<String> = if run_git(repo_root, &["rev-parse", "--verify", "HEAD"]).code == 0 {
        let res = run_git(repo_root, &["-c", "core.quotepath=off", "ls-files"]);
        res.stdout.lines().map(|s| s.to_string()).collect()
    } else {
        let mut found = Vec::new();
        walk_untracked_files(repo_root, repo_root, &mut found);
        found
    };

    for f in files {
        if f.is_empty() {
            continue;
        }
        if f.starts_with(".git")
            || f.starts_with("README")
            || f.starts_with("LICENSE")
            || f == ".editorconfig"
        {
            continue;
        }
        if f == "CLAUDE.md"
            && fs::metadata(repo_root.join(&f))
                .map(|m| m.len() <= 200)
                .unwrap_or(false)
        {
            continue;
        }
        return false;
    }
    true
}

fn docs_spine(repo_root: &Path) -> Option<String> {
    let res = run_git(repo_root, &["-c", "core.quotepath=off", "ls-files"]);
    if res.code != 0 {
        return None;
    }
    static NUM_RE: OnceLock<Regex> = OnceLock::new();
    let num_re =
        NUM_RE.get_or_init(|| Regex::new(r"^[0-9][0-9]-.*\.md$").expect("valid doc num regex"));

    let mut marked: HashMap<String, bool> = HashMap::new();
    let mut nums: HashMap<String, usize> = HashMap::new();
    let mut order: Vec<String> = Vec::new();

    for line in res.stdout.lines() {
        let lower = line.to_ascii_lowercase();
        let parts: Vec<&str> = lower.split('/').collect();
        if parts.len() < 2 {
            continue;
        }
        let r = parts[0];
        if !matches!(r, "docs" | "doc" | "documentation") {
            continue;
        }
        if !marked.contains_key(r) {
            marked.insert(r.to_string(), false);
            nums.insert(r.to_string(), 0);
            order.push(r.to_string());
        }
        for mid in &parts[1..parts.len() - 1] {
            if matches!(
                *mid,
                "spec" | "specs" | "adr" | "adrs" | "decisions" | "slice-plans" | "plans"
            ) {
                marked.insert(r.to_string(), true);
            }
        }
        let last = parts[parts.len() - 1];
        if last.starts_with("adr")
            || last.contains("decision")
            || last.contains("roadmap")
            || last.contains("progress")
            || last.contains("handoff")
        {
            marked.insert(r.to_string(), true);
        }
        if parts.len() == 2 && num_re.is_match(last) {
            *nums.entry(r.to_string()).or_insert(0) += 1;
        }
    }

    order
        .into_iter()
        .find(|r| *marked.get(r).unwrap_or(&false) || *nums.get(r).unwrap_or(&0) >= 2)
}

fn check_init_mode(repo_root: Option<&Path>) -> CheckEntry {
    let Some(root) = repo_root else {
        return CheckEntry {
            id: "init_mode",
            status: "error",
            evidence: "not inside a Git work tree; mode cannot be determined".to_string(),
        };
    };
    let d = root.join(".docs");
    if d.join("spec/README.md").is_file()
        && d.join("status/roadmap.md").is_file()
        && d.join("status/progress.md").is_file()
        && d.join("status/handoff.md").is_file()
    {
        CheckEntry {
            id: "init_mode",
            status: "pass",
            evidence: "mode=Initialized (loom-shaped .docs/ present)".to_string(),
        }
    } else if !d.exists() && near_empty(root) {
        CheckEntry {
            id: "init_mode",
            status: "pass",
            evidence: "mode=Greenfield (no .docs/, repo empty or near-empty)".to_string(),
        }
    } else if let Some(spine) = docs_spine(root) {
        CheckEntry {
            id: "init_mode",
            status: "pass",
            evidence: format!("mode=Unaligned-migrate (pre-existing docs spine at {spine}/)"),
        }
    } else {
        CheckEntry {
            id: "init_mode",
            status: "pass",
            evidence: "mode=Unaligned-bare (no loom-shaped .docs/, no docs spine)".to_string(),
        }
    }
}

fn valid_claimant_id(s: &str) -> bool {
    if s.is_empty() || s.len() > 128 {
        return false;
    }
    let bytes = s.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'.' | b'_' | b'-'))
}

fn check_coordination(repo_root: Option<&Path>) -> CheckEntry {
    let Some(root) = repo_root else {
        return CheckEntry {
            id: "coordination",
            status: "error",
            evidence: "not inside a Git work tree; coordination refs unreadable".to_string(),
        };
    };

    let raw_ttl = std::env::var("LOOM_LEASE_TTL").unwrap_or_default();
    let mut ttl = norm_int(&raw_ttl).unwrap_or(3600);
    if ttl < 1 {
        ttl = 1;
    }

    let refs_res = run_git(
        root,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/loom/claims",
        ],
    );
    if refs_res.code != 0 {
        return CheckEntry {
            id: "coordination",
            status: "error",
            evidence: "cannot enumerate refs/loom/claims".to_string(),
        };
    }

    let schema_res = run_git(root, &["rev-parse", "--verify", "refs/loom/schema"]);
    if schema_res.code != 0 || schema_res.stdout.is_empty() {
        if refs_res.stdout.trim().is_empty() {
            return CheckEntry {
                id: "coordination",
                status: "pass",
                evidence: "no coordination state (refs/loom/schema absent, no claims)".to_string(),
            };
        }
        return CheckEntry {
            id: "coordination",
            status: "error",
            evidence: "claims exist without refs/loom/schema".to_string(),
        };
    }

    let ver_res = run_git(root, &["cat-file", "blob", &schema_res.stdout]);
    if ver_res.code != 0 || ver_res.stdout != "2" {
        return CheckEntry {
            id: "coordination",
            status: "error",
            evidence: "incompatible or malformed refs/loom/schema (expected 2)".to_string(),
        };
    }

    let now = Utc::now().timestamp();
    let mut total: u64 = 0;
    let mut stale: u64 = 0;
    let mut bad = String::new();

    for line in refs_res.stdout.lines() {
        if line.is_empty() {
            continue;
        }
        let Some((rname, oid)) = line.split_once(' ') else {
            continue;
        };
        total += 1;
        let slice = rname.strip_prefix("refs/loom/claims/").unwrap_or(rname);
        let blob_res = run_git(root, &["cat-file", "blob", oid]);
        let first_line = if blob_res.code == 0 {
            blob_res.stdout.lines().next().unwrap_or("").to_string()
        } else {
            String::new()
        };
        let mut fields = first_line.split('\t');
        let claimant = fields.next().unwrap_or("");
        let ts_raw = fields.next().unwrap_or("");
        if !valid_claimant_id(claimant) {
            bad.push(' ');
            bad.push_str(slice);
            continue;
        }
        let Some(ts_u64) = norm_int(ts_raw) else {
            bad.push(' ');
            bad.push_str(slice);
            continue;
        };
        let age = now - (ts_u64 as i64);
        if age >= ttl as i64 {
            stale += 1;
        }
    }

    if !bad.is_empty() {
        CheckEntry {
            id: "coordination",
            status: "error",
            evidence: format!(
                "malformed coordination state (claimant or lease timestamp unreadable):{bad}"
            ),
        }
    } else if stale > 0 {
        CheckEntry {
            id: "coordination",
            status: "warning",
            evidence: format!("schema 2; {stale} of {total} claim(s) stale (lease >= {ttl}s old)"),
        }
    } else {
        CheckEntry {
            id: "coordination",
            status: "pass",
            evidence: format!("schema 2; {total} claim(s), all fresh"),
        }
    }
}

fn check_review_protocol(root: &Path) -> CheckEntry {
    let mut missing = String::new();
    if !is_executable_regular_file(&root.join("bin/loom-review")) {
        missing.push_str(" bin/loom-review");
    }
    for f in ["correctness", "tests", "security"] {
        let p = root.join(format!("finders/review-{f}-v1.md"));
        let readable = fs::metadata(&p).is_ok_and(|m| m.is_file()) && fs::File::open(&p).is_ok();
        if !readable {
            missing.push_str(&format!(" finders/review-{f}-v1.md"));
        }
    }
    if !missing.is_empty() {
        CheckEntry {
            id: "review_protocol",
            status: "error",
            evidence: format!("missing or not usable:{missing}"),
        }
    } else {
        CheckEntry {
            id: "review_protocol",
            status: "pass",
            evidence: "loom-review and 3 finder assets present".to_string(),
        }
    }
}

fn check_eval_protocol(root: &Path) -> CheckEntry {
    if is_executable_regular_file(&root.join("bin/loom-eval-workspace")) {
        CheckEntry {
            id: "eval_protocol",
            status: "pass",
            evidence: "loom-eval-workspace present and executable".to_string(),
        }
    } else {
        CheckEntry {
            id: "eval_protocol",
            status: "error",
            evidence: "missing or not executable: bin/loom-eval-workspace".to_string(),
        }
    }
}

pub fn main(args: &[String]) -> i32 {
    let json = match args.len() {
        0 => false,
        1 if args[0] == "--json" => true,
        _ => {
            eprintln!("usage: loom-doctor [--json]");
            return 2;
        }
    };

    let root = plugin_root_dir().unwrap_or_else(|| PathBuf::from("."));
    let top_res = run_git_cwd(&["rev-parse", "--show-toplevel"]);
    let repo_root_buf = if top_res.code == 0 && !top_res.stdout.is_empty() {
        Some(PathBuf::from(top_res.stdout))
    } else {
        None
    };
    let repo_root = repo_root_buf.as_deref();

    let checks = vec![
        check_host_and_os(),
        check_required_tools(),
        check_git_identity(repo_root),
        check_repo_cleanliness(repo_root),
        check_init_mode(repo_root),
        check_coordination(repo_root),
        check_review_protocol(&root),
        check_eval_protocol(&root),
        CheckEntry {
            id: "client_adapter",
            status: "unchecked",
            evidence: "unchecked: client version, manifest/catalog loading, instruction parity and profile mapping; no client support conclusion".to_string(),
        },
        CheckEntry {
            id: "hook_trust",
            status: "unchecked",
            evidence: "unchecked: hook trust is not evaluated".to_string(),
        },
        CheckEntry {
            id: "egress_sandbox",
            status: "unchecked",
            evidence: "unchecked: egress sandbox and remote landing configuration are not evaluated".to_string(),
        },
    ];

    let mut result = "pass";
    for c in &checks {
        if c.status == "error" {
            result = "error";
            break;
        }
        if c.status == "warning" {
            result = "warning";
        }
    }

    if json {
        let report = DoctorReport {
            schema: REPORT_SCHEMA,
            result,
            checks,
        };
        println!(
            "{}",
            serde_json::to_string(&report).expect("serialize DoctorReport")
        );
    } else {
        println!("loom doctor (foundation diagnostics; not a release or client-support claim)");
        for c in &checks {
            let label = match c.status {
                "pass" => "PASS",
                "warning" => "WARN",
                "error" => "FAIL",
                _ => "UNCHECKED",
            };
            println!("[{label}] {}: {}", c.id, c.evidence);
        }
        println!("Result: {result}");
    }

    if result == "error" { 1 } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_and_claimant_checks_match_floor_rules() {
        assert!(ver_ge("Bash 3.2.57", 3, 2));
        assert!(!ver_ge("3.1.17", 3, 2));
        assert!(ver_ge("git version 2.34.0", 2, 34));
        assert!(!ver_ge("jq-1.5", 1, 6));
        assert!(valid_claimant_id("sid.1_a-b"));
        assert!(!valid_claimant_id("-bad id"));
        assert_eq!(norm_int("003600"), Some(3600));
        assert_eq!(norm_int("0"), Some(0));
    }

    #[test]
    fn doctor_usage_rejects_bad_args() {
        assert_eq!(main(&["--bogus".to_string()]), 2);
        assert_eq!(main(&["--json".to_string(), "extra".to_string()]), 2);
    }
}
