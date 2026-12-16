use serde::Serialize;
use serde_json::Value;
use std::fs;
use std::path::Path;

use crate::util::{run_git, run_git_raw};

#[derive(Debug, Clone, Serialize)]
pub struct ProfileStages {
    pub research: &'static str,
    pub plan_eval: &'static str,
    pub local_review: &'static str,
    pub gate: &'static str,
    pub code_eval: &'static str,
    pub gate_rerun: &'static str,
    pub advisory_pauses: Vec<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProfileConstraints {
    pub disallowed_paths: Vec<&'static str>,
    pub target_max_loc: Option<u32>,
    pub history_default: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct PolicyOutput {
    pub profile: String,
    pub stages: ProfileStages,
    pub constraints: ProfileConstraints,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResolveOutput {
    pub selected: String,
    pub source: String,
    pub recommended: String,
    pub reason: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct ResolveWithPolicyOutput {
    pub selected: String,
    pub source: String,
    pub recommended: String,
    pub reason: &'static str,
    pub stages: ProfileStages,
    pub constraints: ProfileConstraints,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckLightOutput {
    pub eligible: bool,
    pub profile: &'static str,
    pub files_changed: u64,
    pub churn_loc: u64,
    pub target_max_loc: u64,
    pub advisory_over_budget: bool,
}

fn usage() -> i32 {
    eprintln!(
        "usage: loom-profile resolve REPO [--profile light|standard|strict] [--risk low|normal|high] [--with-policy]"
    );
    eprintln!("       loom-profile policy <light|standard|strict>");
    eprintln!("       loom-profile check-light REPO <base-rev> <head-rev>");
    2
}

fn fail(msg: &str) -> i32 {
    eprintln!("loom-profile: {msg}");
    1
}

pub fn is_valid_profile(p: &str) -> bool {
    matches!(p, "light" | "standard" | "strict")
}

pub fn is_valid_risk(r: &str) -> bool {
    matches!(r, "low" | "normal" | "high")
}

pub fn policy_for(profile: &str) -> Option<PolicyOutput> {
    match profile {
        "light" => Some(PolicyOutput {
            profile: "light".to_string(),
            stages: ProfileStages {
                research: "skip",
                plan_eval: "skip",
                local_review: "skip",
                gate: "required",
                code_eval: "required",
                gate_rerun: "required",
                advisory_pauses: vec![],
            },
            constraints: ProfileConstraints {
                disallowed_paths: vec![".docs/spec/", ".docs/ADR/"],
                target_max_loc: Some(150),
                history_default: "squash",
            },
        }),
        "standard" => Some(PolicyOutput {
            profile: "standard".to_string(),
            stages: ProfileStages {
                research: "optional",
                plan_eval: "required",
                local_review: "required",
                gate: "required",
                code_eval: "required",
                gate_rerun: "required",
                advisory_pauses: vec![],
            },
            constraints: ProfileConstraints {
                disallowed_paths: vec![],
                target_max_loc: None,
                history_default: "squash",
            },
        }),
        "strict" => Some(PolicyOutput {
            profile: "strict".to_string(),
            stages: ProfileStages {
                research: "recommended",
                plan_eval: "required",
                local_review: "required",
                gate: "required",
                code_eval: "required",
                gate_rerun: "required",
                advisory_pauses: vec!["before-develop", "before-publish"],
            },
            constraints: ProfileConstraints {
                disallowed_paths: vec![],
                target_max_loc: None,
                history_default: "squash",
            },
        }),
        _ => None,
    }
}

fn validate_file_profile(repo: &Path) -> Result<Option<String>, String> {
    let cfg = repo.join(".loom/profile.json");
    let meta = match fs::symlink_metadata(&cfg) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(format!(
                "{} must be a regular file, not a symlink or other type",
                cfg.display()
            ));
        }
    };
    if !meta.file_type().is_file() {
        return Err(format!(
            "{} must be a regular file, not a symlink or other type",
            cfg.display()
        ));
    }
    let raw = fs::read_to_string(&cfg).map_err(|_| {
        format!(
            "invalid configuration in {}: expected {{\"profile\": \"light|standard|strict\"}}",
            cfg.display()
        )
    })?;
    let val: Value = serde_json::from_str(&raw).map_err(|_| {
        format!(
            "invalid configuration in {}: expected {{\"profile\": \"light|standard|strict\"}}",
            cfg.display()
        )
    })?;
    let Some(obj) = val.as_object() else {
        return Err(format!(
            "invalid configuration in {}: expected {{\"profile\": \"light|standard|strict\"}}",
            cfg.display()
        ));
    };
    if obj.len() != 1 {
        return Err(format!(
            "invalid configuration in {}: expected {{\"profile\": \"light|standard|strict\"}}",
            cfg.display()
        ));
    }
    match obj.get("profile").and_then(|v| v.as_str()) {
        Some(p) if is_valid_profile(p) => Ok(Some(p.to_string())),
        _ => Err(format!(
            "invalid configuration in {}: expected {{\"profile\": \"light|standard|strict\"}}",
            cfg.display()
        )),
    }
}

pub fn resolve_profile_logic(
    repo: &Path,
    cli_profile: Option<&str>,
    risk: Option<&str>,
) -> Result<ResolveWithPolicyOutput, String> {
    if !repo.is_dir() {
        return Err(format!("REPO is not a directory: {}", repo.display()));
    }
    let file_profile = validate_file_profile(repo)?;

    let (selected, source) = if let Some(cli) = cli_profile {
        if !is_valid_profile(cli) {
            return Err(format!("invalid profile: {cli}"));
        }
        (cli.to_string(), "cli".to_string())
    } else if let Some(fp) = file_profile {
        (fp, "file".to_string())
    } else {
        ("standard".to_string(), "default".to_string())
    };

    let (recommended, reason) = match risk {
        Some("low") => ("light", "low risk"),
        Some("high") => ("strict", "high risk"),
        Some("normal") => ("standard", "normal risk"),
        None => ("standard", "risk unspecified"),
        Some(other) => return Err(format!("invalid risk: {other}")),
    };

    let pol =
        policy_for(&selected).ok_or_else(|| format!("cannot resolve policy for {selected}"))?;

    Ok(ResolveWithPolicyOutput {
        selected,
        source,
        recommended: recommended.to_string(),
        reason,
        stages: pol.stages,
        constraints: pol.constraints,
    })
}

pub fn check_light(
    repo: &Path,
    base_rev: &str,
    head_rev: &str,
) -> Result<CheckLightOutput, String> {
    if !repo.is_dir() {
        return Err(format!("REPO is not a directory: {}", repo.display()));
    }
    let top_res = run_git(repo, &["rev-parse", "--show-toplevel"]);
    if top_res.code != 0 || top_res.stdout.is_empty() {
        return Err(format!("REPO is not a git repository: {}", repo.display()));
    }
    let repo_top = Path::new(&top_res.stdout);

    let base_arg = format!("{base_rev}^{{commit}}");
    let base_res = run_git(repo_top, &["rev-parse", "--verify", "--quiet", &base_arg]);
    if base_res.code != 0 || base_res.stdout.is_empty() {
        return Err(format!("invalid base commit: {base_rev}"));
    }
    let base_sha = base_res.stdout;

    let head_arg = format!("{head_rev}^{{commit}}");
    let head_res = run_git(repo_top, &["rev-parse", "--verify", "--quiet", &head_arg]);
    if head_res.code != 0 || head_res.stdout.is_empty() {
        return Err(format!("invalid head commit: {head_rev}"));
    }
    let head_sha = head_res.stdout;

    let anc_res = run_git(
        repo_top,
        &["merge-base", "--is-ancestor", &base_sha, &head_sha],
    );
    if anc_res.code != 0 {
        return Err(format!(
            "base {base_rev} is not an ancestor of head {head_rev}"
        ));
    }

    let (diff_code, diff_bytes, _) = run_git_raw(
        repo_top,
        &[
            "diff",
            "--no-renames",
            "--name-only",
            "-z",
            &base_sha,
            &head_sha,
        ],
    );
    if diff_code != 0 {
        return Err("failed to inspect changed paths".to_string());
    }

    let mut files_changed: u64 = 0;
    for chunk in diff_bytes.split(|b| *b == 0) {
        if chunk.is_empty() {
            continue;
        }
        let path_str = String::from_utf8_lossy(chunk);
        if path_str.starts_with(".docs/spec/")
            || path_str.starts_with(".docs/ADR/")
            || path_str.starts_with(".docs/adr/")
        {
            return Err(format!(
                "light profile is disallowed for spec or ADR changes: {path_str}"
            ));
        }
        files_changed += 1;
    }

    let numstat_res = run_git(
        repo_top,
        &["diff", "--no-renames", "--numstat", &base_sha, &head_sha],
    );
    let mut churn_loc: u64 = 0;
    if numstat_res.code == 0 {
        for line in numstat_res.stdout.lines() {
            let mut parts = line.split_whitespace();
            let add = parts.next().and_then(|s| s.parse::<u64>().ok());
            let del = parts.next().and_then(|s| s.parse::<u64>().ok());
            if let (Some(a), Some(d)) = (add, del) {
                churn_loc += a + d;
            }
        }
    }

    let advisory_over_budget = churn_loc > 150;
    Ok(CheckLightOutput {
        eligible: true,
        profile: "light",
        files_changed,
        churn_loc,
        target_max_loc: 150,
        advisory_over_budget,
    })
}

fn cmd_resolve(args: &[String]) -> i32 {
    if args.is_empty() {
        return usage();
    }
    let repo = Path::new(&args[0]);
    let mut cli_profile: Option<&str> = None;
    let mut risk: Option<&str> = None;
    let mut with_policy = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--profile" => {
                if cli_profile.is_some() || i + 1 >= args.len() {
                    return usage();
                }
                let val = args[i + 1].as_str();
                if !is_valid_profile(val) {
                    return usage();
                }
                cli_profile = Some(val);
                i += 2;
            }
            "--risk" => {
                if risk.is_some() || i + 1 >= args.len() {
                    return usage();
                }
                let val = args[i + 1].as_str();
                if !is_valid_risk(val) {
                    return usage();
                }
                risk = Some(val);
                i += 2;
            }
            "--with-policy" => {
                if with_policy {
                    return usage();
                }
                with_policy = true;
                i += 1;
            }
            _ => return usage(),
        }
    }

    match resolve_profile_logic(repo, cli_profile, risk) {
        Ok(res) => {
            let line = if with_policy {
                serde_json::to_string(&res).expect("serialize ResolveWithPolicyOutput")
            } else {
                let plain = ResolveOutput {
                    selected: res.selected,
                    source: res.source,
                    recommended: res.recommended,
                    reason: res.reason,
                };
                serde_json::to_string(&plain).expect("serialize ResolveOutput")
            };
            println!("{line}");
            0
        }
        Err(msg) => fail(&msg),
    }
}

fn cmd_policy(args: &[String]) -> i32 {
    if args.len() != 1 {
        return usage();
    }
    let Some(pol) = policy_for(&args[0]) else {
        return usage();
    };
    println!(
        "{}",
        serde_json::to_string(&pol).expect("serialize PolicyOutput")
    );
    0
}

fn cmd_check_light(args: &[String]) -> i32 {
    if args.len() != 3 {
        return usage();
    }
    match check_light(Path::new(&args[0]), &args[1], &args[2]) {
        Ok(out) => {
            println!(
                "{}",
                serde_json::to_string(&out).expect("serialize CheckLightOutput")
            );
            0
        }
        Err(msg) => fail(&msg),
    }
}

pub fn main(args: &[String]) -> i32 {
    if args.is_empty() {
        return usage();
    }
    match args[0].as_str() {
        "resolve" => cmd_resolve(&args[1..]),
        "policy" => cmd_policy(&args[1..]),
        "check-light" => cmd_check_light(&args[1..]),
        _ => usage(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_keys_follow_last_key_wins() {
        let dir = std::env::temp_dir().join(format!("loom-prof-ut-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".loom")).unwrap();
        fs::write(
            dir.join(".loom/profile.json"),
            r#"{"profile":"light","profile":"strict"}"#,
        )
        .unwrap();
        let res = resolve_profile_logic(&dir, None, None).unwrap();
        assert_eq!(res.selected, "strict");
        assert_eq!(res.source, "file");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_concatenated_json_objects() {
        let dir = std::env::temp_dir().join(format!("loom-prof-ut2-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".loom")).unwrap();
        fs::write(
            dir.join(".loom/profile.json"),
            r#"{"profile":"light"}{"profile":"light"}"#,
        )
        .unwrap();
        assert!(resolve_profile_logic(&dir, None, None).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
