use regex::Regex;
use serde::Serialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use crate::util::run_cmd;

pub const ORCA_FLOOR: (u64, u64, u64) = (1, 4, 250);
pub const ORCA_FLOOR_STR: &str = "1.4.250";
pub const HC_FLOOR: (u64, u64, u64) = (0, 1, 16);
pub const HC_FLOOR_STR: &str = "0.1.16";

const USAGE: &str = "usage: loom host <detect|status> [--repo <path>] [--json]";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostDetection {
    pub schema: &'static str,
    pub active_host: &'static str,
    pub detection_source: &'static str,
    pub evaluator_isolation: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostEnvSummary {
    pub orca_cli_command: Option<String>,
    pub orca_app_version: Option<String>,
    pub orca_agent_session_id: Option<String>,
    pub orca_terminal_handle: Option<String>,
    pub orca_structured_session: Option<String>,
    pub hc_terminal_id: Option<String>,
}

fn non_empty_env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|s| !s.is_empty())
}

pub fn resolve_orca_bin_from(loom_orca_bin: Option<&str>, orca_cli_cmd: Option<&str>) -> String {
    if let Some(v) = loom_orca_bin.filter(|s| !s.is_empty()) {
        return v.to_string();
    }
    if let Some(v) = orca_cli_cmd.filter(|s| !s.is_empty()) {
        return v.to_string();
    }
    "orca".to_string()
}

pub fn resolve_orca_bin() -> String {
    resolve_orca_bin_from(
        non_empty_env("LOOM_ORCA_BIN").as_deref(),
        non_empty_env("ORCA_CLI_COMMAND").as_deref(),
    )
}

pub fn resolve_hc_bin() -> String {
    non_empty_env("LOOM_HC_BIN").unwrap_or_else(|| "hc".to_string())
}

pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"([0-9]+)\.([0-9]+)\.([0-9]+)").expect("semver regex"));
    let caps = re.captures(raw)?;
    let maj = caps[1].parse::<u64>().ok()?;
    let min = caps[2].parse::<u64>().ok()?;
    let patch = caps[3].parse::<u64>().ok()?;
    Some((maj, min, patch))
}

pub fn semver_at_least(raw: &str, floor: (u64, u64, u64)) -> bool {
    parse_semver(raw).is_some_and(|v| v >= floor)
}

pub fn verify_cli_floor(
    bin: &str,
    floor: (u64, u64, u64),
    floor_str: &str,
    label: &str,
) -> Result<String, String> {
    let res = run_cmd(bin, &["--version"], None);
    if res.code != 0 {
        let detail = if res.stderr.is_empty() {
            format!("exited {}", res.code)
        } else {
            res.stderr
        };
        return Err(format!("{label} CLI unavailable ({bin}): {detail}"));
    }
    let combined = if res.stdout.is_empty() {
        res.stderr
    } else {
        res.stdout
    };
    let Some(parsed) = parse_semver(&combined) else {
        return Err(format!(
            "cannot parse {label} version from '{}'",
            combined.trim()
        ));
    };
    if parsed < floor {
        return Err(format!(
            "{label} version {}.{}.{} is below required floor {floor_str}",
            parsed.0, parsed.1, parsed.2
        ));
    }
    Ok(format!("{}.{}.{}", parsed.0, parsed.1, parsed.2))
}

pub fn is_authoring_role(role: &str) -> bool {
    matches!(role, "researcher" | "planner" | "developer")
}

pub fn is_evaluator_role(role: &str) -> bool {
    matches!(role, "plan-evaluator" | "code-evaluator")
}

pub fn is_known_role(role: &str) -> bool {
    is_authoring_role(role) || is_evaluator_role(role)
}

pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub fn is_valid_env_key(k: &str) -> bool {
    if k.is_empty() {
        return false;
    }
    let bytes = k.as_bytes();
    if !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_') {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

/// Remove host control handles, session tokens, and daemon pointers before spawning an evaluator.
pub fn apply_evaluator_env_scrub(cmd: &mut Command) {
    for (k, _) in std::env::vars_os() {
        let name = k.to_string_lossy();
        if name.starts_with("ORCA_")
            || name.starts_with("HC_")
            || name.starts_with("HERDR_")
            || name == "LOOM_ORCA_BIN"
            || name == "LOOM_HC_BIN"
        {
            cmd.env_remove(&k);
        }
    }
    for fixed in [
        "ORCA_CLI_COMMAND",
        "ORCA_AGENT_SESSION_ID",
        "ORCA_TERMINAL_HANDLE",
        "ORCA_APP_VERSION",
        "ORCA_STRUCTURED_SESSION",
        "ORCA_AGENT_SESSION_SPAWN_TOKEN",
        "ORCA_PAIRING_CODE",
        "HC_TERMINAL_ID",
        "HC_SESSION",
    ] {
        cmd.env_remove(fixed);
    }
}

pub fn detect_host_from<'a, F>(get: F) -> HostDetection
where
    F: Fn(&str) -> Option<&'a str>,
{
    let has_orca = [
        "ORCA_AGENT_SESSION_ID",
        "ORCA_TERMINAL_HANDLE",
        "ORCA_CLI_COMMAND",
        "ORCA_APP_VERSION",
        "ORCA_STRUCTURED_SESSION",
    ]
    .iter()
    .any(|k| get(k).is_some_and(|v| !v.is_empty()));

    if has_orca {
        return HostDetection {
            schema: "loom-host-detect/v1",
            active_host: "orca",
            detection_source: "env:orca",
            evaluator_isolation: "isolated-posix",
        };
    }

    if get("HC_TERMINAL_ID").is_some_and(|v| !v.is_empty()) {
        return HostDetection {
            schema: "loom-host-detect/v1",
            active_host: "hc",
            detection_source: "env:hc",
            evaluator_isolation: "isolated-posix",
        };
    }

    HostDetection {
        schema: "loom-host-detect/v1",
        active_host: "direct",
        detection_source: "default",
        evaluator_isolation: "isolated-posix",
    }
}

pub fn detect_host() -> HostDetection {
    let vars: [(&str, Option<String>); 6] = [
        (
            "ORCA_AGENT_SESSION_ID",
            non_empty_env("ORCA_AGENT_SESSION_ID"),
        ),
        (
            "ORCA_TERMINAL_HANDLE",
            non_empty_env("ORCA_TERMINAL_HANDLE"),
        ),
        ("ORCA_CLI_COMMAND", non_empty_env("ORCA_CLI_COMMAND")),
        ("ORCA_APP_VERSION", non_empty_env("ORCA_APP_VERSION")),
        (
            "ORCA_STRUCTURED_SESSION",
            non_empty_env("ORCA_STRUCTURED_SESSION"),
        ),
        ("HC_TERMINAL_ID", non_empty_env("HC_TERMINAL_ID")),
    ];
    detect_host_from(|key| {
        vars.iter()
            .find(|(k, _)| *k == key)
            .and_then(|(_, v)| v.as_deref())
    })
}

fn collect_env_summary() -> HostEnvSummary {
    HostEnvSummary {
        orca_cli_command: non_empty_env("ORCA_CLI_COMMAND"),
        orca_app_version: non_empty_env("ORCA_APP_VERSION"),
        orca_agent_session_id: non_empty_env("ORCA_AGENT_SESSION_ID"),
        orca_terminal_handle: non_empty_env("ORCA_TERMINAL_HANDLE"),
        orca_structured_session: non_empty_env("ORCA_STRUCTURED_SESSION"),
        hc_terminal_id: non_empty_env("HC_TERMINAL_ID"),
    }
}

fn probe_orca(repo: Option<&Path>) -> Value {
    let bin = resolve_orca_bin();
    let ver_res = run_cmd(&bin, &["--version"], None);
    let available = ver_res.code == 0;
    let version = if available {
        let raw = if ver_res.stdout.is_empty() {
            ver_res.stderr.as_str()
        } else {
            ver_res.stdout.as_str()
        };
        parse_semver(raw).map(|(a, b, c)| format!("{a}.{b}.{c}"))
    } else {
        None
    };
    let meets_floor = version
        .as_deref()
        .is_some_and(|v| semver_at_least(v, ORCA_FLOOR));

    let mut reachable = false;
    let mut worktree = Value::Null;
    if available {
        let status_res = run_cmd(&bin, &["status", "--json"], None);
        if status_res.code == 0
            && let Ok(v) = serde_json::from_str::<Value>(&status_res.stdout)
            && v.get("ok") == Some(&Value::Bool(true))
            && v.get("result")
                .and_then(|r| r.get("runtime"))
                .and_then(|rt| rt.get("reachable"))
                == Some(&Value::Bool(true))
        {
            reachable = true;
        }
    }

    if reachable {
        let cwd_buf = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let work_dir = repo.unwrap_or(&cwd_buf);
        if let Ok(wt) = crate::host_orca::worktree_current(Some(work_dir)) {
            worktree = wt;
        }
    }

    json!({
        "bin": bin,
        "available": available,
        "version": version,
        "floor": ORCA_FLOOR_STR,
        "meetsFloor": meets_floor,
        "reachable": reachable,
        "worktree": worktree,
    })
}

fn probe_hc() -> Value {
    let bin = resolve_hc_bin();
    let ver_res = run_cmd(&bin, &["--version"], None);
    let available = ver_res.code == 0;
    let version = if available {
        let raw = if ver_res.stdout.is_empty() {
            ver_res.stderr.as_str()
        } else {
            ver_res.stdout.as_str()
        };
        parse_semver(raw).map(|(a, b, c)| format!("{a}.{b}.{c}"))
    } else {
        None
    };
    let meets_floor = version
        .as_deref()
        .is_some_and(|v| semver_at_least(v, HC_FLOOR));

    let mut reachable = false;
    let mut live_terminals = Value::Null;
    if available {
        let status_res = run_cmd(&bin, &["server", "status", "--json"], None);
        if status_res.code == 0
            && let Ok(v) = serde_json::from_str::<Value>(&status_res.stdout)
            && v.is_object()
        {
            reachable = true;
            if let Some(live) = v.get("live").filter(|x| !x.is_null()) {
                live_terminals = live.clone();
            }
        }
    }

    json!({
        "bin": bin,
        "available": available,
        "version": version,
        "floor": HC_FLOOR_STR,
        "meetsFloor": meets_floor,
        "reachable": reachable,
        "liveTerminals": live_terminals,
    })
}

pub fn probe_host_status(repo: Option<&Path>) -> Value {
    let det = detect_host();
    let env_summary = collect_env_summary();
    let orca = probe_orca(repo);
    let hc = probe_hc();
    json!({
        "schema": "loom-host-status/v1",
        "activeHost": det.active_host,
        "detectionSource": det.detection_source,
        "evaluatorIsolation": det.evaluator_isolation,
        "env": env_summary,
        "hosts": {
            "orca": orca,
            "hc": hc,
        }
    })
}

fn parse_host_opts(args: &[String]) -> Result<(Option<PathBuf>, bool), i32> {
    let mut repo: Option<PathBuf> = None;
    let mut json_flag = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--repo" => {
                if i + 1 >= args.len() {
                    eprintln!("loom host: --repo requires a path\n{USAGE}");
                    return Err(2);
                }
                let p = PathBuf::from(&args[i + 1]);
                if !p.is_dir() {
                    eprintln!("loom host: --repo is not a directory: {}", p.display());
                    return Err(2);
                }
                repo = Some(p);
                i += 2;
            }
            "--json" => {
                json_flag = true;
                i += 1;
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return Err(0);
            }
            other => {
                eprintln!("loom host: unknown option '{other}'\n{USAGE}");
                return Err(2);
            }
        }
    }
    Ok((repo, json_flag))
}

pub fn main(args: &[String]) -> i32 {
    if args.is_empty() {
        eprintln!("{USAGE}");
        return 2;
    }
    let sub = args[0].as_str();
    if matches!(sub, "-h" | "--help") {
        println!("{USAGE}");
        return 0;
    }
    if !matches!(sub, "detect" | "status") {
        eprintln!("loom host: unknown subcommand '{sub}'\n{USAGE}");
        return 2;
    }
    let (repo, json_flag) = match parse_host_opts(&args[1..]) {
        Ok(v) => v,
        Err(code) => return code,
    };

    match sub {
        "detect" => {
            let det = detect_host();
            if json_flag {
                println!("{}", serde_json::to_string(&det).unwrap_or_default());
            } else {
                println!(
                    "activeHost={} detectionSource={} evaluatorIsolation={}",
                    det.active_host, det.detection_source, det.evaluator_isolation
                );
            }
            0
        }
        "status" => {
            let st = probe_host_status(repo.as_deref());
            if json_flag {
                println!("{}", serde_json::to_string(&st).unwrap_or_default());
            } else {
                let active = st.get("activeHost").and_then(Value::as_str).unwrap_or("");
                let src = st
                    .get("detectionSource")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let orca = &st["hosts"]["orca"];
                let hc = &st["hosts"]["hc"];
                println!(
                    "loom host status: active={active} ({src}) evaluatorIsolation=isolated-posix"
                );
                println!(
                    "  orca: bin={} version={} floor>={ORCA_FLOOR_STR}({}) reachable={}",
                    orca["bin"].as_str().unwrap_or(""),
                    orca["version"].as_str().unwrap_or("unavailable"),
                    orca["meetsFloor"].as_bool().unwrap_or(false),
                    orca["reachable"].as_bool().unwrap_or(false),
                );
                println!(
                    "  hc:   bin={} version={} floor>={HC_FLOOR_STR}({}) reachable={}",
                    hc["bin"].as_str().unwrap_or(""),
                    hc["version"].as_str().unwrap_or("unavailable"),
                    hc["meetsFloor"].as_bool().unwrap_or(false),
                    hc["reachable"].as_bool().unwrap_or(false),
                );
            }
            0
        }
        _ => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_parsing_and_floor_checks() {
        assert_eq!(parse_semver("1.4.311"), Some((1, 4, 311)));
        assert_eq!(parse_semver("hc 0.1.16"), Some((0, 1, 16)));
        assert!(semver_at_least("1.4.250", ORCA_FLOOR));
        assert!(!semver_at_least("1.4.249", ORCA_FLOOR));
        assert!(semver_at_least("0.1.16", HC_FLOOR));
        assert!(!semver_at_least("0.1.15", HC_FLOOR));
    }

    #[test]
    fn sh_quote_escapes_single_quotes_safely() {
        assert_eq!(sh_quote("echo hi"), "'echo hi'");
        assert_eq!(sh_quote("it's $(rm -rf)"), "'it'\\''s $(rm -rf)'");
    }

    #[test]
    fn role_and_env_key_helpers() {
        assert!(is_authoring_role("developer"));
        assert!(is_authoring_role("planner"));
        assert!(is_authoring_role("researcher"));
        assert!(!is_authoring_role("code-evaluator"));
        assert!(is_evaluator_role("code-evaluator"));
        assert!(is_evaluator_role("plan-evaluator"));
        assert!(!is_evaluator_role("developer"));
        assert!(is_valid_env_key("LOOM_ROLE"));
        assert!(!is_valid_env_key("1BAD"));
        assert!(!is_valid_env_key("BAD=KEY"));
    }

    #[test]
    fn resolve_orca_bin_precedence() {
        assert_eq!(
            resolve_orca_bin_from(Some("/stub/orca"), Some("/app/orca")),
            "/stub/orca"
        );
        assert_eq!(resolve_orca_bin_from(None, Some("/app/orca")), "/app/orca");
        assert_eq!(resolve_orca_bin_from(Some(""), Some("")), "orca");
        assert_eq!(resolve_orca_bin_from(None, None), "orca");
    }

    #[test]
    fn detect_host_prefers_orca_then_hc_then_direct() {
        let orca = detect_host_from(|k| match k {
            "ORCA_AGENT_SESSION_ID" => Some("sid-1"),
            "HC_TERMINAL_ID" => Some("t7"),
            _ => None,
        });
        assert_eq!(orca.active_host, "orca");
        assert_eq!(orca.detection_source, "env:orca");
        assert_eq!(orca.evaluator_isolation, "isolated-posix");

        let hc = detect_host_from(|k| match k {
            "HC_TERMINAL_ID" => Some("t7"),
            _ => None,
        });
        assert_eq!(hc.active_host, "hc");
        assert_eq!(hc.detection_source, "env:hc");

        let direct = detect_host_from(|_| None);
        assert_eq!(direct.active_host, "direct");
        assert_eq!(direct.detection_source, "default");
    }
}
