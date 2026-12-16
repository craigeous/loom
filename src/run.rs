use chrono::{SecondsFormat, Utc};
use regex::Regex;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use crate::profile::{ResolveWithPolicyOutput, check_light, resolve_profile_logic};
use crate::util::{
    atomic_write_json, is_executable_regular_file, plugin_bin_dir, run_git, run_sibling_helper,
};

const USAGE: &str = "usage: loom run [options]
  --repo <path>              Target git repository (default: cwd)
  --slice <name>             Explicit slice name
  --scope <scope>            research|adr|plan|implement|slice|full (default: full)
  --profile <profile>        light|standard|strict
  --risk <risk>              low|normal|high
  --client <client>          claude|codex|antigravity (default: codex)
  --gate <cmd>               Gate command (default: scripts/check if present)
  --base <rev>               Base commit/ref for diff & check-light
  --remote <name>            Remote name for landing (default: origin)
  --target-ref <ref>         Target branch ref (default: refs/heads/main)
  --session <sid>            Session ID for landing
  --evidence <file>          loom-evidence/v1 JSON file for landing
  --finalize <cmd>           Finalizer command for managed loom-land publication
  --claimed-gate <gate>      Claimed gate (repeatable: all, plan-approval, publish)
  --approve-pause            Advance past an advisory or claimed gate pause
  --decide                   Run opt-in loom-decide loop-health / route-role gates
  --require-decide           Fail closed if loom-decide is disabled or rejects
  --execute                  Execute actions instead of dry-run planning
  --loop                     Iterate up to --max-steps (requires --execute)
  --max-steps <N>            Maximum steps per invocation (default: 1, or 10 with --loop)
  --worker-cmd <cmd>         Shell command to execute a dispatched role
  --json                     Emit single structured JSON object
  -h, --help                 Show this help";

fn fail_usage(msg: &str) -> ! {
    eprintln!("loom run: {msg}\n{USAGE}");
    std::process::exit(2);
}

fn is_safe_slice_id(id: &str) -> bool {
    if id.contains("..") || id.is_empty() {
        return false;
    }
    let bytes = id.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'.' | b'_' | b'-'))
}

fn is_valid_scope(s: &str) -> bool {
    matches!(
        s,
        "research" | "adr" | "plan" | "implement" | "slice" | "full"
    )
}

fn is_valid_client(c: &str) -> bool {
    matches!(c, "claude" | "codex" | "antigravity")
}

struct RunOpts {
    repo: PathBuf,
    slice: Option<String>,
    scope: String,
    profile: Option<String>,
    risk: Option<String>,
    client: String,
    gate: Option<String>,
    gate_explicit: bool,
    base: Option<String>,
    remote: String,
    target_ref: String,
    session: Option<String>,
    evidence: Option<String>,
    finalize: Option<String>,
    claimed_gates: HashSet<String>,
    approve_pause: bool,
    decide: bool,
    require_decide: bool,
    execute: bool,
    loop_mode: bool,
    max_steps: usize,
    worker_cmd: Option<String>,
    json: bool,
}

fn parse_args(argv: &[String]) -> RunOpts {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut opts = RunOpts {
        repo: cwd,
        slice: None,
        scope: "full".to_string(),
        profile: None,
        risk: None,
        client: "codex".to_string(),
        gate: None,
        gate_explicit: false,
        base: None,
        remote: "origin".to_string(),
        target_ref: "refs/heads/main".to_string(),
        session: None,
        evidence: None,
        finalize: None,
        claimed_gates: HashSet::new(),
        approve_pause: false,
        decide: false,
        require_decide: false,
        execute: false,
        loop_mode: false,
        max_steps: 0,
        worker_cmd: None,
        json: false,
    };
    let mut max_steps_explicit: Option<usize> = None;

    let mut i = 0;
    while i < argv.len() {
        let arg = &argv[i];
        let mut need_val = |flag: &str| -> String {
            if i + 1 >= argv.len() {
                fail_usage(&format!("{flag} requires a value"));
            }
            i += 1;
            argv[i].clone()
        };

        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            "--repo" => opts.repo = PathBuf::from(need_val("--repo")),
            "--slice" => {
                let v = need_val("--slice");
                if !is_safe_slice_id(&v) {
                    fail_usage(&format!("invalid --slice: {v}"));
                }
                opts.slice = Some(v);
            }
            "--scope" => {
                let v = need_val("--scope");
                if !is_valid_scope(&v) {
                    fail_usage(&format!("invalid --scope: {v}"));
                }
                opts.scope = v;
            }
            "--profile" => {
                let v = need_val("--profile");
                if !crate::profile::is_valid_profile(&v) {
                    fail_usage(&format!("invalid --profile: {v}"));
                }
                opts.profile = Some(v);
            }
            "--risk" => {
                let v = need_val("--risk");
                if !crate::profile::is_valid_risk(&v) {
                    fail_usage(&format!("invalid --risk: {v}"));
                }
                opts.risk = Some(v);
            }
            "--client" => {
                let v = need_val("--client");
                if !is_valid_client(&v) {
                    fail_usage(&format!("invalid --client: {v}"));
                }
                opts.client = v;
            }
            "--gate" => {
                opts.gate = Some(need_val("--gate"));
                opts.gate_explicit = true;
            }
            "--base" => opts.base = Some(need_val("--base")),
            "--remote" => opts.remote = need_val("--remote"),
            "--target-ref" => opts.target_ref = need_val("--target-ref"),
            "--session" => {
                let v = need_val("--session");
                if !is_safe_slice_id(&v) {
                    fail_usage(&format!("invalid --session: {v}"));
                }
                opts.session = Some(v);
            }
            "--evidence" => opts.evidence = Some(need_val("--evidence")),
            "--finalize" => opts.finalize = Some(need_val("--finalize")),
            "--claimed-gate" => {
                opts.claimed_gates.insert(need_val("--claimed-gate"));
            }
            "--approve-pause" => opts.approve_pause = true,
            "--decide" => opts.decide = true,
            "--require-decide" => {
                opts.require_decide = true;
                opts.decide = true;
            }
            "--execute" => opts.execute = true,
            "--loop" => opts.loop_mode = true,
            "--max-steps" => {
                let raw = need_val("--max-steps");
                let valid = !raw.is_empty()
                    && !raw.starts_with('0')
                    && raw.bytes().all(|b| b.is_ascii_digit());
                let parsed = if valid {
                    raw.parse::<usize>().ok()
                } else {
                    None
                };
                match parsed {
                    Some(n) if n >= 1 => max_steps_explicit = Some(n),
                    _ => fail_usage(&format!("--max-steps must be a positive integer: {raw}")),
                }
            }
            "--worker-cmd" => opts.worker_cmd = Some(need_val("--worker-cmd")),
            "--json" => opts.json = true,
            _ => fail_usage(&format!("unknown argument: {arg}")),
        }
        i += 1;
    }

    if opts.loop_mode && !opts.execute {
        fail_usage("--loop requires --execute");
    }
    opts.max_steps = max_steps_explicit.unwrap_or(if opts.loop_mode { 10 } else { 1 });
    opts
}

struct RepoContext {
    repo_root: PathBuf,
    branch: String,
    head_sha: Option<String>,
    state_dir: PathBuf,
    run_state_path: PathBuf,
    attempts_path: PathBuf,
    routing_path: PathBuf,
}

fn inspect_repo(repo_arg: &Path) -> Result<RepoContext, String> {
    if !repo_arg.exists() || !repo_arg.is_dir() {
        return Err(format!("--repo is not a directory: {}", repo_arg.display()));
    }
    let top = run_git(repo_arg, &["rev-parse", "--show-toplevel"]);
    if top.code != 0 || top.stdout.is_empty() {
        return Err(format!("not a git repository: {}", repo_arg.display()));
    }
    let repo_root = fs::canonicalize(&top.stdout).map_err(|e| e.to_string())?;
    let common = run_git(
        &repo_root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    );
    if common.code != 0 || common.stdout.is_empty() {
        return Err(format!(
            "cannot resolve git common dir for {}",
            repo_root.display()
        ));
    }
    let git_common_dir = PathBuf::from(common.stdout);
    let head_res = run_git(&repo_root, &["rev-parse", "--verify", "HEAD"]);
    let head_sha = if head_res.code == 0 && !head_res.stdout.is_empty() {
        Some(head_res.stdout)
    } else {
        None
    };
    let branch_res = run_git(&repo_root, &["rev-parse", "--abbrev-ref", "HEAD"]);
    let branch = if branch_res.code == 0 && !branch_res.stdout.is_empty() {
        branch_res.stdout
    } else {
        "HEAD".to_string()
    };
    let state_dir = git_common_dir.join("loom");
    Ok(RepoContext {
        repo_root,
        branch,
        head_sha,
        run_state_path: state_dir.join("run.json"),
        attempts_path: state_dir.join("run-attempts.jsonl"),
        routing_path: state_dir.join("routing.json"),
        state_dir,
    })
}

fn detect_init_mode(repo_root: &Path) -> &'static str {
    let required = [
        ".docs/spec/README.md",
        ".docs/status/progress.md",
        ".docs/status/handoff.md",
        ".docs/status/roadmap.md",
    ];
    if required.iter().all(|rel| repo_root.join(rel).exists()) {
        return "initialized";
    }
    if !repo_root.join(".docs").exists()
        && let Ok(entries) = fs::read_dir(repo_root)
    {
        let non_empty = entries.flatten().any(|e| {
            let name = e.file_name();
            let s = name.to_string_lossy();
            !s.starts_with('.') && !matches!(s.as_ref(), "README.md" | "LICENSE" | "LICENSE.md")
        });
        if !non_empty {
            return "greenfield";
        }
    }
    "unaligned"
}

fn read_json_safe(path: &Path) -> Option<Value> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn resolve_run_profile(
    repo_root: &Path,
    opts: &RunOpts,
    prior_run: Option<&Value>,
) -> Result<ResolveWithPolicyOutput, String> {
    let has_file_cfg = fs::symlink_metadata(repo_root.join(".loom/profile.json")).is_ok();
    let mut resumed = false;
    let prior_profile = prior_run
        .and_then(|v| v.get("profile"))
        .and_then(|v| v.as_str())
        .filter(|p| crate::profile::is_valid_profile(p));
    let prior_risk = prior_run
        .and_then(|v| v.get("risk"))
        .and_then(|v| v.as_str())
        .filter(|r| crate::profile::is_valid_risk(r));

    let effective_cli_profile = if let Some(p) = opts.profile.as_deref() {
        Some(p)
    } else if !has_file_cfg && prior_profile.is_some() {
        resumed = true;
        prior_profile
    } else {
        None
    };

    let effective_risk = opts.risk.as_deref().or(prior_risk);
    let mut resolved = resolve_profile_logic(repo_root, effective_cli_profile, effective_risk)?;
    if resumed && resolved.source == "cli" {
        resolved.source = "resumed".to_string();
    }
    Ok(resolved)
}

#[derive(Debug, Clone, Serialize)]
struct EvalMeta {
    path: String,
    round: u64,
    verdict: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Artifact {
    kind: String,
    stem: String,
    path: String,
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    synthetic: Option<bool>,
    plan_eval: Option<EvalMeta>,
    code_eval: Option<EvalMeta>,
    eval: Option<EvalMeta>,
    has_review_findings: bool,
}

fn parse_status_field(text: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?m)^Status:[ \t]*(.+?)[ \t]*\r?$").unwrap());
    re.captures(text).map(|c| c[1].trim().to_string())
}

fn read_eval_metadata(repo_root: &Path, rel_path: &str) -> Option<EvalMeta> {
    let full = repo_root.join(rel_path);
    let txt = fs::read_to_string(full).ok()?;
    static ROUND_RE: OnceLock<Regex> = OnceLock::new();
    static VERDICT_RE: OnceLock<Regex> = OnceLock::new();
    let round_re =
        ROUND_RE.get_or_init(|| Regex::new(r"(?m)^Round:[ \t]*(\d+)[ \t]*\r?$").unwrap());
    let verdict_re =
        VERDICT_RE.get_or_init(|| Regex::new(r"(?m)^Verdict:[ \t]*(PASS|FAIL)[ \t]*\r?$").unwrap());
    let round = round_re
        .captures(&txt)
        .and_then(|c| c[1].parse::<u64>().ok())
        .unwrap_or(0);
    let verdict = verdict_re.captures(&txt).map(|c| c[1].to_string());
    Some(EvalMeta {
        path: rel_path.to_string(),
        round,
        verdict,
    })
}

fn scan_artifacts(repo_root: &Path) -> Vec<Artifact> {
    let dirs = [
        (".docs/research", "research"),
        (".docs/ADR", "adr"),
        (".docs/spec", "spec"),
        (".docs/slice-plans", "slice-plan"),
    ];
    let mut artifacts = Vec::new();
    for (dir, kind) in dirs {
        let abs_dir = repo_root.join(dir);
        if !abs_dir.is_dir() {
            continue;
        }
        let Ok(rd) = fs::read_dir(&abs_dir) else {
            continue;
        };
        let mut names: Vec<String> = rd
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        names.sort();

        for name in names {
            if name == "README.md" || !name.ends_with(".md") {
                continue;
            }
            let full = abs_dir.join(&name);
            let Ok(meta) = fs::symlink_metadata(&full) else {
                continue;
            };
            if !meta.file_type().is_file() {
                continue;
            }
            let Ok(txt) = fs::read_to_string(&full) else {
                continue;
            };
            let Some(status) = parse_status_field(&txt) else {
                continue;
            };
            if status.is_empty() {
                continue;
            }
            let stem = name[..name.len() - 3].to_string();
            let rel_path = format!("{dir}/{name}");
            let plan_eval = if kind == "slice-plan" {
                read_eval_metadata(repo_root, &format!(".docs/evaluations/{stem}-plan-eval.md"))
            } else {
                read_eval_metadata(repo_root, &format!(".docs/evaluations/{stem}-eval.md"))
            };
            let code_eval = if kind == "slice-plan" {
                read_eval_metadata(repo_root, &format!(".docs/evaluations/{stem}-eval.md"))
            } else {
                None
            };
            let has_review_findings = repo_root
                .join(format!(".docs/evaluations/{stem}-review-findings.md"))
                .exists();
            let eval = code_eval.clone().or_else(|| plan_eval.clone());
            artifacts.push(Artifact {
                kind: kind.to_string(),
                stem,
                path: rel_path,
                status,
                synthetic: None,
                plan_eval,
                code_eval,
                eval,
                has_review_findings,
            });
        }
    }
    artifacts
}

fn resolve_base_sha(
    repo_root: &Path,
    explicit_base: Option<&str>,
    head_sha: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(head) = head_sha else {
        return Ok(None);
    };
    if let Some(base) = explicit_base {
        let arg = format!("{base}^{{commit}}");
        let r = run_git(repo_root, &["rev-parse", "--verify", &arg]);
        if r.code != 0 || r.stdout.is_empty() {
            return Err(format!("invalid --base commit: {base}"));
        }
        return Ok(Some(r.stdout));
    }
    for ref_name in ["origin/main", "main"] {
        let arg = format!("{ref_name}^{{commit}}");
        let r = run_git(repo_root, &["rev-parse", "--verify", &arg]);
        if r.code == 0 && !r.stdout.is_empty() && r.stdout != head {
            let anc = run_git(repo_root, &["merge-base", "--is-ancestor", &r.stdout, head]);
            if anc.code == 0 {
                return Ok(Some(r.stdout));
            }
        }
    }
    let parent_arg = format!("{head}~1");
    let parent = run_git(repo_root, &["rev-parse", "--verify", &parent_arg]);
    if parent.code == 0 && !parent.stdout.is_empty() {
        return Ok(Some(parent.stdout));
    }
    Ok(Some(head.to_string()))
}

fn diff_touches_code(repo_root: &Path, base_sha: &str, head_sha: &str) -> bool {
    if base_sha == head_sha {
        return false;
    }
    let res = run_git(
        repo_root,
        &["diff", "--no-renames", "--name-only", base_sha, head_sha],
    );
    if res.code != 0 || res.stdout.is_empty() {
        return false;
    }
    res.stdout
        .lines()
        .filter(|l| !l.is_empty())
        .any(|p| !p.starts_with(".docs/") && !p.ends_with(".md"))
}

fn has_consecutive_failures(attempts_path: &Path, artifact_path: &str, slice_stem: &str) -> bool {
    let Ok(raw) = fs::read_to_string(attempts_path) else {
        return false;
    };
    let mut verdicts: Vec<(String, u64)> = Vec::new();
    for line in raw.lines() {
        if line.is_empty() {
            continue;
        }
        let Ok(rec) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let matches = rec.get("artifact").and_then(|v| v.as_str()) == Some(artifact_path)
            || rec.get("slice").and_then(|v| v.as_str()) == Some(slice_stem);
        if matches
            && let Some(ev) = rec.get("evalVerdict").and_then(|v| v.as_str())
            && matches!(ev, "FAIL" | "PASS")
        {
            let round = rec.get("round").and_then(|v| v.as_u64()).unwrap_or(0);
            verdicts.push((ev.to_string(), round));
        }
    }
    if verdicts.len() < 2 {
        return false;
    }
    let prev = &verdicts[verdicts.len() - 2];
    let last = &verdicts[verdicts.len() - 1];
    prev.0 == "FAIL" && last.0 == "FAIL" && last.1 >= 1
}

fn is_actionable_for_scope(a: &Artifact, scope: &str) -> bool {
    if matches!(
        a.status.as_str(),
        "Archived" | "Accepted" | "Living" | "Abandoned"
    ) {
        return false;
    }
    if a.status == "Approved" && a.kind != "slice-plan" {
        return false;
    }
    match scope {
        "research" => a.kind == "research",
        "adr" => a.kind == "research" || a.kind == "adr",
        "plan" => matches!(
            a.status.as_str(),
            "Draft" | "Research Review" | "Plan Review" | "Needs Clarification"
        ),
        "implement" => a.status != "Ready to Publish" && a.status != "Landed",
        _ => true,
    }
}

fn select_target(artifacts: &[Artifact], opts: &RunOpts) -> Option<Artifact> {
    if let Some(slice) = opts.slice.as_deref() {
        if let Some(found) = artifacts
            .iter()
            .find(|a| a.kind == "slice-plan" && a.stem == slice)
        {
            return Some(found.clone());
        }
        return Some(Artifact {
            kind: "slice-plan".to_string(),
            stem: slice.to_string(),
            path: format!(".docs/slice-plans/{slice}.md"),
            status: "Draft".to_string(),
            synthetic: Some(true),
            plan_eval: None,
            code_eval: None,
            eval: None,
            has_review_findings: false,
        });
    }

    let priority = [
        "Needs Clarification",
        "Landed",
        "Ready to Publish",
        "Implemented",
        "In Progress",
        "Approved",
        "Plan Review",
        "Research Review",
        "Draft",
    ];
    let actionable: Vec<&Artifact> = artifacts
        .iter()
        .filter(|a| is_actionable_for_scope(a, &opts.scope))
        .collect();
    for st in priority {
        if let Some(m) = actionable.iter().find(|a| a.status == st) {
            return Some((*m).clone());
        }
    }
    None
}

fn is_gate_claimed(claimed: &HashSet<String>, names: &[&str]) -> bool {
    claimed.contains("all") || names.iter().any(|n| claimed.contains(*n))
}

fn compute_next_decision(
    repo_ctx: &RepoContext,
    init_mode: &str,
    profile_info: &ResolveWithPolicyOutput,
    artifacts: &[Artifact],
    opts: &RunOpts,
    base_sha: Option<&str>,
) -> Value {
    let profile = profile_info.selected.as_str();
    let fast_lane_direct = profile == "light" && opts.slice.is_some();

    if init_mode != "initialized" && !fast_lane_direct {
        return json!({
            "action": "init",
            "initMode": init_mode,
            "reason": format!("repository is {init_mode}; run initialization before driving slices"),
            "target": Value::Null,
        });
    }

    let Some(target) = select_target(artifacts, opts) else {
        return json!({
            "action": "done",
            "reason": "no actionable artifacts within scope",
            "target": Value::Null,
        });
    };
    let target_val = serde_json::to_value(&target).unwrap_or(Value::Null);

    if target.status == "Needs Clarification" {
        return json!({
            "action": "escalate",
            "reason": "needs-clarification",
            "target": target_val,
        });
    }

    let active_eval = if matches!(
        target.status.as_str(),
        "Implemented" | "In Progress" | "Ready to Publish"
    ) {
        target.code_eval.as_ref().or(target.plan_eval.as_ref())
    } else {
        target.plan_eval.as_ref()
    };

    if let Some(ev) = active_eval
        && ev.verdict.as_deref() == Some("FAIL")
        && ev.round >= 5
    {
        return json!({
            "action": "escalate",
            "reason": "round-limit-reached",
            "round": ev.round,
            "target": target_val,
        });
    }

    if has_consecutive_failures(&repo_ctx.attempts_path, &target.path, &target.stem) {
        return json!({
            "action": "escalate",
            "reason": "consecutive-fail-escalation",
            "target": target_val,
        });
    }

    if target.kind == "research" {
        return match target.status.as_str() {
            "Draft" => json!({"action": "dispatch", "role": "researcher", "target": target_val}),
            "Research Review" => {
                json!({"action": "dispatch", "role": "plan-evaluator", "target": target_val})
            }
            _ => json!({
                "action": "done",
                "reason": format!("research artifact is {}", target.status),
                "target": target_val,
            }),
        };
    }

    if target.kind == "adr" || target.kind == "spec" {
        return match target.status.as_str() {
            "Draft" => json!({"action": "dispatch", "role": "planner", "target": target_val}),
            "Plan Review" => {
                json!({"action": "dispatch", "role": "plan-evaluator", "target": target_val})
            }
            _ => json!({
                "action": "done",
                "reason": format!("{} artifact is {}", target.kind, target.status),
                "target": target_val,
            }),
        };
    }

    match target.status.as_str() {
        "Draft" | "Plan Review" => {
            if profile == "light" {
                json!({
                    "action": "dispatch",
                    "role": "developer",
                    "note": "light profile skips plan-evaluator",
                    "target": target_val,
                })
            } else {
                let role = if target.status == "Draft" {
                    "planner"
                } else {
                    "plan-evaluator"
                };
                json!({"action": "dispatch", "role": role, "target": target_val})
            }
        }
        "Approved" => {
            if !opts.approve_pause && is_gate_claimed(&opts.claimed_gates, &["plan-approval"]) {
                json!({"action": "pause", "reason": "claimed-gate:plan-approval", "target": target_val})
            } else if !opts.approve_pause && profile == "strict" {
                json!({"action": "pause", "reason": "advisory-pause:before-develop", "target": target_val})
            } else {
                json!({"action": "dispatch", "role": "developer", "target": target_val})
            }
        }
        "In Progress" => {
            json!({"action": "dispatch", "role": "developer", "target": target_val})
        }
        "Implemented" => {
            if profile == "light" {
                if let (Some(b), Some(h)) = (base_sha, repo_ctx.head_sha.as_deref()) {
                    match check_light(&repo_ctx.repo_root, b, h) {
                        Ok(lc) => json!({
                            "action": "dispatch",
                            "role": "code-evaluator",
                            "reviewMode": "profile-light",
                            "lightCheck": lc,
                            "target": target_val,
                        }),
                        Err(detail) => json!({
                            "action": "escalate",
                            "reason": "light-profile-disallowed-paths",
                            "detail": detail,
                            "target": target_val,
                        }),
                    }
                } else {
                    json!({
                        "action": "dispatch",
                        "role": "code-evaluator",
                        "reviewMode": "profile-light",
                        "target": target_val,
                    })
                }
            } else if !target.has_review_findings
                && let (Some(b), Some(h)) = (base_sha, repo_ctx.head_sha.as_deref())
                && b != h
                && diff_touches_code(&repo_ctx.repo_root, b, h)
            {
                json!({
                    "action": "local-review",
                    "reason": "3-finder local review required before code evaluation",
                    "baseSha": b,
                    "headSha": h,
                    "target": target_val,
                })
            } else {
                json!({
                    "action": "dispatch",
                    "role": "code-evaluator",
                    "reviewMode": if target.has_review_findings { "assembled" } else { "docs-only" },
                    "target": target_val,
                })
            }
        }
        "Ready to Publish" => {
            if !opts.approve_pause
                && is_gate_claimed(&opts.claimed_gates, &["publish", "code-eval"])
            {
                json!({"action": "pause", "reason": "claimed-gate:publish", "target": target_val})
            } else if !opts.approve_pause && profile == "strict" {
                json!({"action": "pause", "reason": "advisory-pause:before-publish", "target": target_val})
            } else {
                json!({
                    "action": "land",
                    "history": "squash",
                    "remote": opts.remote,
                    "targetRef": opts.target_ref,
                    "target": target_val,
                })
            }
        }
        "Landed" => json!({
            "action": "finalize",
            "role": "developer",
            "verifyIntegrated": true,
            "target": target_val,
        }),
        _ => json!({
            "action": "done",
            "reason": format!("slice is in status {}", target.status),
            "target": target_val,
        }),
    }
}

fn run_decide_checks(
    bin_dir: &Path,
    repo_ctx: &RepoContext,
    decision: &Value,
    opts: &RunOpts,
) -> Value {
    let env_val = std::env::var("LOOM_SYSTEMONE_ENABLED")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let enabled_by_env = matches!(env_val.as_str(), "1" | "true" | "yes");
    if !opts.decide && !opts.require_decide && !enabled_by_env {
        return json!({"status": "skipped", "reason": "disabled"});
    }

    let req_args: Vec<&str> = if opts.require_decide {
        vec!["--require"]
    } else {
        vec![]
    };
    let mut results = serde_json::Map::new();

    if let Ok(raw) = fs::read_to_string(&repo_ctx.attempts_path)
        && !raw.trim().is_empty()
    {
        let mut args = vec![
            "loop-health".to_string(),
            "--attempts".to_string(),
            repo_ctx.attempts_path.display().to_string(),
        ];
        args.extend(req_args.iter().map(|s| s.to_string()));
        let lh = run_sibling_helper(bin_dir, "loom-decide", &args);
        let parsed: Value = serde_json::from_str(&lh.stdout).unwrap_or_else(
            |_| json!({"status": if lh.code == 0 { "pass" } else { "fail" }, "stderr": lh.stderr}),
        );
        results.insert("loopHealth".to_string(), parsed);
        if lh.code != 0 {
            return json!({
                "status": "fail",
                "gate": "loop-health",
                "detail": Value::Object(results),
                "stderr": lh.stderr,
            });
        }
    }

    if decision.get("action").and_then(|v| v.as_str()) == Some("dispatch")
        && let Some(role) = decision.get("role").and_then(|v| v.as_str())
    {
        let state_doc = repo_ctx.state_dir.join("decide-state.md");
        let _ = fs::create_dir_all(&repo_ctx.state_dir);
        let t_path = decision
            .get("target")
            .and_then(|t| t.get("path"))
            .and_then(|v| v.as_str())
            .unwrap_or("none");
        let t_status = decision
            .get("target")
            .and_then(|t| t.get("status"))
            .and_then(|v| v.as_str())
            .unwrap_or("none");
        let _ = fs::write(
            &state_doc,
            format!(
                "# Loom Run State\n\n## Scope\n- Target: {t_path}\n- Status: {t_status}\n- Role: {role}\n"
            ),
        );
        let mut args = vec![
            "route-role".to_string(),
            "--role".to_string(),
            role.to_string(),
            "--state".to_string(),
            state_doc.display().to_string(),
        ];
        args.extend(req_args.iter().map(|s| s.to_string()));
        let rr = run_sibling_helper(bin_dir, "loom-decide", &args);
        let parsed: Value = serde_json::from_str(&rr.stdout).unwrap_or_else(
            |_| json!({"status": if rr.code == 0 { "pass" } else { "fail" }, "stderr": rr.stderr}),
        );
        results.insert("routeRole".to_string(), parsed);
        if rr.code != 0 {
            return json!({
                "status": "fail",
                "gate": "route-role",
                "detail": Value::Object(results),
                "stderr": rr.stderr,
            });
        }
    }

    let any_active = results.values().any(|r| {
        r.get("status")
            .and_then(|v| v.as_str())
            .is_some_and(|s| s != "skipped")
    });
    json!({
        "status": if any_active { "pass" } else { "skipped" },
        "reason": if any_active { "evaluated" } else { "systemone_disabled" },
        "results": Value::Object(results),
    })
}

fn append_attempt(attempts_path: &Path, record: &Value) {
    if let Some(parent) = attempts_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(attempts_path)
        && let Ok(line) = serde_json::to_string(record)
    {
        let _ = writeln!(f, "{line}");
    }
}

fn resolve_launch_descriptor(
    bin_dir: &Path,
    client: &str,
    role: &str,
    routing_path: &Path,
) -> Value {
    if client == "codex" {
        return json!({
            "client": client,
            "role": role,
            "mode": "cold-exec",
            "command": bin_dir.join("loom-launch-role").display().to_string(),
            "args": ["codex", role, "--routing-file", routing_path.display().to_string()],
        });
    }
    let res = run_sibling_helper(
        bin_dir,
        "loom-launch-role",
        &[
            client.to_string(),
            role.to_string(),
            "--routing-file".to_string(),
            routing_path.display().to_string(),
        ],
    );
    if res.code != 0 {
        let err = if res.stderr.is_empty() {
            format!("loom-launch-role exited {}", res.code)
        } else {
            res.stderr
        };
        return json!({"client": client, "role": role, "error": err});
    }
    serde_json::from_str(&res.stdout)
        .unwrap_or_else(|_| json!({"client": client, "role": role, "raw": res.stdout}))
}

fn run_shell_command(cmd: &str, cwd: &Path, extra_env: &[(&str, &str)]) -> (i32, String) {
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(cmd)
        .current_dir(cwd)
        .stdin(Stdio::null());
    for (k, v) in extra_env {
        command.env(k, v);
    }
    match command.output() {
        Ok(o) => (
            o.status.code().unwrap_or(1),
            String::from_utf8_lossy(&o.stderr).trim().to_string(),
        ),
        Err(e) => (1, e.to_string()),
    }
}

fn default_gate_for_repo(repo_root: &Path, opts: &RunOpts) -> Option<String> {
    if opts.gate_explicit {
        return opts.gate.clone();
    }
    let check_path = repo_root.join("scripts/check");
    if is_executable_regular_file(&check_path) {
        return Some("scripts/check".to_string());
    }
    None
}

fn format_human(summary: &Value) -> String {
    let repo = summary.get("repo").and_then(|v| v.as_str()).unwrap_or("");
    let init_mode = summary
        .get("initMode")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let p = summary.get("profile");
    let p_sel = p
        .and_then(|x| x.get("selected"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let p_src = p
        .and_then(|x| x.get("source"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let p_rec = p
        .and_then(|x| x.get("recommended"))
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let d = summary.get("decision");
    let action = d
        .and_then(|x| x.get("action"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let role_part = d
        .and_then(|x| x.get("role"))
        .and_then(|v| v.as_str())
        .map(|r| format!(" role={r}"))
        .unwrap_or_default();
    let target_part = d
        .and_then(|x| x.get("target"))
        .and_then(|t| {
            let tp = t.get("path")?.as_str()?;
            let ts = t.get("status")?.as_str()?;
            Some(format!(" target={tp} [{ts}]"))
        })
        .unwrap_or_default();

    let mut lines = vec![
        format!("loom run: repo={repo}"),
        format!("  init={init_mode} profile={p_sel} ({p_src}) recommended={p_rec}"),
        format!("  action={action}{role_part}{target_part}"),
    ];
    if let Some(reason) = d.and_then(|x| x.get("reason")).and_then(|v| v.as_str()) {
        lines.push(format!("  reason={reason}"));
    }
    if let Some(rm) = d.and_then(|x| x.get("reviewMode")).and_then(|v| v.as_str()) {
        lines.push(format!("  reviewMode={rm}"));
    }
    if let Some(ds) = summary
        .get("decide")
        .and_then(|x| x.get("status"))
        .and_then(|v| v.as_str())
    {
        lines.push(format!("  decide={ds}"));
    }
    if let Some(es) = summary.get("executionStatus").and_then(|v| v.as_str()) {
        lines.push(format!("  executionStatus={es}"));
    }
    format!("{}\n", lines.join("\n"))
}

pub fn main(args: &[String]) -> i32 {
    let mut opts = parse_args(args);
    let repo_ctx = match inspect_repo(&opts.repo) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("loom run: {e}");
            return 1;
        }
    };

    let effective_gate = default_gate_for_repo(&repo_ctx.repo_root, &opts);
    opts.gate = effective_gate.clone();

    let prior_run = read_json_safe(&repo_ctx.run_state_path);
    let profile_info = match resolve_run_profile(&repo_ctx.repo_root, &opts, prior_run.as_ref()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("loom run: {e}");
            return 1;
        }
    };

    let bin_dir = plugin_bin_dir();
    let mut steps_executed: Vec<Value> = Vec::new();
    let mut final_exit: i32 = 0;
    let initial_exec_status = if opts.execute { "completed" } else { "dry-run" };
    let mut last_summary: Option<Value> = None;

    let max_iter = if opts.execute { opts.max_steps } else { 1 };
    for step in 1..=max_iter {
        let fresh = match inspect_repo(&repo_ctx.repo_root) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("loom run: {e}");
                return 1;
            }
        };
        let init_mode = detect_init_mode(&fresh.repo_root);
        let artifacts = scan_artifacts(&fresh.repo_root);
        let base_sha = match resolve_base_sha(
            &fresh.repo_root,
            opts.base.as_deref(),
            fresh.head_sha.as_deref(),
        ) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("loom run: {e}");
                return 1;
            }
        };
        let decision = compute_next_decision(
            &fresh,
            init_mode,
            &profile_info,
            &artifacts,
            &opts,
            base_sha.as_deref(),
        );
        let decide = run_decide_checks(&bin_dir, &fresh, &decision, &opts);

        let now_iso = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
        let effective_risk = opts.risk.as_deref().or_else(|| {
            prior_run
                .as_ref()
                .and_then(|v| v.get("risk"))
                .and_then(|v| v.as_str())
        });
        let target_summary = decision
            .get("target")
            .filter(|t| !t.is_null())
            .map(|t| {
                json!({
                    "path": t.get("path").cloned().unwrap_or(Value::Null),
                    "status": t.get("status").cloned().unwrap_or(Value::Null),
                })
            })
            .unwrap_or(Value::Null);

        let state_payload = json!({
            "schema": "loom-run-state/v1",
            "updatedAt": now_iso,
            "repo": fresh.repo_root.display().to_string(),
            "branch": fresh.branch,
            "headSha": fresh.head_sha,
            "initMode": init_mode,
            "profile": profile_info.selected,
            "risk": effective_risk,
            "profileSource": profile_info.source,
            "scope": opts.scope,
            "client": opts.client,
            "gate": effective_gate,
            "lastAction": decision.get("action").cloned().unwrap_or(Value::Null),
            "lastRole": decision.get("role").cloned().unwrap_or(Value::Null),
            "target": target_summary,
        });
        if let Err(e) = atomic_write_json(&fresh.run_state_path, &state_payload) {
            eprintln!("loom run: {e}");
            return 1;
        }

        let mut summary = json!({
            "schema": "loom-run-result/v1",
            "repo": fresh.repo_root.display().to_string(),
            "initMode": init_mode,
            "profile": profile_info,
            "decision": decision,
            "decide": decide,
            "stateFile": fresh.run_state_path.display().to_string(),
            "stepsExecuted": steps_executed,
            "executionStatus": initial_exec_status,
        });

        let action = decision
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        if decide.get("status").and_then(|v| v.as_str()) == Some("fail") {
            summary["executionStatus"] = json!("decide-failed");
            last_summary = Some(summary);
            final_exit = 1;
            break;
        }

        if !opts.execute {
            if matches!(action, "pause" | "escalate") {
                final_exit = 3;
            }
            last_summary = Some(summary);
            break;
        }

        if action == "done" {
            summary["executionStatus"] = json!("done");
            last_summary = Some(summary);
            final_exit = 0;
            break;
        }

        if matches!(action, "pause" | "escalate" | "init") {
            summary["executionStatus"] = json!(action);
            last_summary = Some(summary);
            final_exit = 3;
            break;
        }

        if action == "dispatch" {
            let role = decision.get("role").and_then(|v| v.as_str()).unwrap_or("");
            let Some(worker_cmd) = opts.worker_cmd.as_deref() else {
                summary["launchDescriptor"] =
                    resolve_launch_descriptor(&bin_dir, &opts.client, role, &fresh.routing_path);
                summary["executionStatus"] = json!("awaiting-worker");
                last_summary = Some(summary);
                final_exit = 3;
                break;
            };

            let artifact_path = decision
                .get("target")
                .and_then(|t| t.get("path"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let slice_stem = decision
                .get("target")
                .and_then(|t| t.get("stem"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let review_mode = decision
                .get("reviewMode")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let gate_str = effective_gate.as_deref().unwrap_or("");
            let routing_str = fresh.routing_path.display().to_string();
            let repo_str = fresh.repo_root.display().to_string();

            let (worker_exit, worker_stderr) = run_shell_command(
                worker_cmd,
                &fresh.repo_root,
                &[
                    ("LOOM_ROLE", role),
                    ("LOOM_CLIENT", &opts.client),
                    ("LOOM_PROFILE", &profile_info.selected),
                    ("LOOM_ACTION", action),
                    ("LOOM_ARTIFACT", artifact_path),
                    ("LOOM_SLICE", slice_stem),
                    ("LOOM_REVIEW_MODE", review_mode),
                    ("LOOM_ROUTING_FILE", &routing_str),
                    ("LOOM_GATE", gate_str),
                    ("LOOM_REPO", &repo_str),
                ],
            );

            let mut step_rec = json!({
                "step": step,
                "timestamp": Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
                "action": action,
                "role": role,
                "artifact": if artifact_path.is_empty() { Value::Null } else { json!(artifact_path) },
                "slice": if slice_stem.is_empty() { Value::Null } else { json!(slice_stem) },
                "workerExit": worker_exit,
            });

            if worker_exit != 0 {
                append_attempt(&fresh.attempts_path, &step_rec);
                steps_executed.push(step_rec);
                summary["stepsExecuted"] = Value::Array(steps_executed.clone());
                summary["executionStatus"] = json!("worker-failed");
                summary["workerStderr"] = json!(worker_stderr);
                last_summary = Some(summary);
                final_exit = 1;
                break;
            }

            if role == "developer"
                && let Some(gate_cmd) = effective_gate.as_deref()
            {
                let (gate_exit, gate_stderr) = run_shell_command(
                    gate_cmd,
                    &fresh.repo_root,
                    &[("LOOM_ALLOW_ORCHESTRATOR_GATE", "1")],
                );
                step_rec["gateExit"] = json!(gate_exit);
                if gate_exit != 0 {
                    append_attempt(&fresh.attempts_path, &step_rec);
                    steps_executed.push(step_rec);
                    summary["stepsExecuted"] = Value::Array(steps_executed.clone());
                    summary["executionStatus"] = json!("gate-failed");
                    summary["gateStderr"] = json!(gate_stderr);
                    last_summary = Some(summary);
                    final_exit = 1;
                    break;
                }
            }

            append_attempt(&fresh.attempts_path, &step_rec);
            steps_executed.push(step_rec);
            summary["stepsExecuted"] = Value::Array(steps_executed.clone());
            summary["executionStatus"] = json!("step-completed");
            last_summary = Some(summary);
            continue;
        }

        if action == "land" {
            if let (Some(session), Some(evidence), Some(head_sha)) = (
                opts.session.as_deref(),
                opts.evidence.as_deref(),
                fresh.head_sha.as_deref(),
            ) {
                let slice_stem = decision
                    .get("target")
                    .and_then(|t| t.get("stem"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let mut land_args = vec![
                    "--repo".to_string(),
                    fresh.repo_root.display().to_string(),
                    "--remote".to_string(),
                    opts.remote.clone(),
                    "--target-ref".to_string(),
                    opts.target_ref.clone(),
                    "--mode".to_string(),
                    "remote-direct".to_string(),
                    "--slice".to_string(),
                    slice_stem.to_string(),
                    "--session".to_string(),
                    session.to_string(),
                    "--head".to_string(),
                    head_sha.to_string(),
                    "--evidence".to_string(),
                    evidence.to_string(),
                ];
                if let Some(g) = effective_gate.as_deref() {
                    land_args.push("--gate".to_string());
                    land_args.push(g.to_string());
                }
                if let Some(f) = opts.finalize.as_deref() {
                    land_args.push("--finalize".to_string());
                    land_args.push(f.to_string());
                }
                let land_res = run_sibling_helper(&bin_dir, "loom-land", &land_args);
                steps_executed
                    .push(json!({"step": step, "action": "land", "status": land_res.code}));
                summary["stepsExecuted"] = Value::Array(steps_executed.clone());
                if land_res.code != 0 {
                    summary["executionStatus"] = json!("land-failed");
                    summary["landStderr"] = json!(land_res.stderr);
                    last_summary = Some(summary);
                    final_exit = if land_res.code == 3 { 3 } else { 1 };
                    break;
                }
                summary["executionStatus"] = json!("landed");
                last_summary = Some(summary);
                continue;
            }
            let slice_hint = decision
                .get("target")
                .and_then(|t| t.get("stem"))
                .and_then(|v| v.as_str())
                .unwrap_or("<slice>");
            let head_hint = fresh.head_sha.as_deref().unwrap_or("<sha>");
            summary["executionStatus"] = json!("awaiting-landing-inputs");
            summary["landingHint"] = json!(format!(
                "loom-land --repo {} --remote {} --target-ref {} --mode remote-direct --slice {} --session <sid> --head {} --evidence <file>",
                fresh.repo_root.display(),
                opts.remote,
                opts.target_ref,
                slice_hint,
                head_hint
            ));
            last_summary = Some(summary);
            final_exit = 3;
            break;
        }

        summary["executionStatus"] = json!(format!("awaiting-{action}"));
        last_summary = Some(summary);
        final_exit = 3;
        break;
    }

    if let Some(summary) = last_summary {
        if opts.json {
            println!("{}", serde_json::to_string(&summary).unwrap_or_default());
        } else {
            print!("{}", format_human(&summary));
        }
    }
    final_exit
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_slice_and_eval_metadata_parsing() {
        assert!(is_safe_slice_id("fix-1.a_b"));
        assert!(!is_safe_slice_id("../escape"));
        assert!(!is_safe_slice_id(".hidden"));
        assert_eq!(
            parse_status_field("# T\nStatus: Plan Review\n## Context\n"),
            Some("Plan Review".to_string())
        );
    }
}
