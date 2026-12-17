use serde::Serialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

use crate::host::{
    HC_FLOOR, HC_FLOOR_STR, is_authoring_role, is_evaluator_role, is_valid_env_key, resolve_hc_bin,
    verify_cli_floor,
};
use crate::util::run_cmd;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HcStatusOut {
    pub name: Value,
    pub state: Value,
    pub status: Value,
    pub reported: Value,
    pub exit_code: Value,
}

fn fail(msg: &str) -> i32 {
    eprintln!("loom-host-hc: {msg}");
    2
}

fn usage() -> i32 {
    eprintln!("usage: loom-host-hc <launch|status|wait|read|events|label|end> ...");
    1
}

pub fn valid_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 32 || name.starts_with('-') {
        return false;
    }
    let bytes = name.as_bytes();
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
}

fn valid_label(entry: &str) -> bool {
    let Some((k, v)) = entry.split_once('=') else {
        return false;
    };
    if k.is_empty() {
        return false;
    }
    let key_ok = k
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
    let val_ok = !v.bytes().any(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'));
    key_ok && val_ok
}

fn parse_pos_range(s: &str, max: u32) -> Option<u32> {
    if s.is_empty() || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let val = s.parse::<u32>().ok()?;
    if val >= 1 && val <= max {
        Some(val)
    } else {
        None
    }
}

fn validate_authoring_role(role: &str) -> Result<(), String> {
    if role.is_empty() {
        return Err("--role is required".to_string());
    }
    if is_evaluator_role(role) {
        return Err(format!(
            "forbidden: evaluator role '{role}' cannot launch on hc; evaluators must run in an isolated POSIX workspace (ADR 0031 §5, ADR 0034 §2, ADR 0036)"
        ));
    }
    if !is_authoring_role(role) {
        return Err(format!("unsupported or unknown role: '{role}'"));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn launch_terminal(
    name: &str,
    role: &str,
    cwd: &Path,
    slice: Option<&str>,
    extra_labels: &[String],
    extra_env: &[(&str, &str)],
    argv: &[String],
    no_parent: bool,
    outlive_parent: bool,
) -> Result<Value, String> {
    validate_authoring_role(role)?;
    if !valid_name(name) {
        return Err(format!(
            "--name is required and must be 1..=32 chars of [a-z0-9_-]: '{name}'"
        ));
    }
    let cwd_str = cwd.to_string_lossy();
    if !cwd.is_absolute() || cwd_str.contains(['\n', '\r', '\0']) {
        return Err(format!(
            "--cwd must be an absolute path without control chars: '{cwd_str}'"
        ));
    }
    if let Some(s) = slice
        && !s.is_empty()
        && !valid_label(&format!("loom_slice={s}"))
    {
        return Err(format!("invalid --slice label value: '{s}'"));
    }
    for l in extra_labels {
        if !valid_label(l) {
            return Err(format!("invalid --label entry (expected k=v): '{l}'"));
        }
    }
    for (k, _) in extra_env {
        if !is_valid_env_key(k) {
            return Err(format!("invalid environment key: '{k}'"));
        }
    }
    if argv.is_empty() || argv[0].is_empty() {
        return Err("missing command after '--' for hc run".to_string());
    }

    let bin = resolve_hc_bin();
    let hc_ver = verify_cli_floor(&bin, HC_FLOOR, HC_FLOOR_STR, "hc")?;

    let mut hc_args = vec![
        "run".to_string(),
        "--bg".to_string(),
        "--json".to_string(),
        "--name".to_string(),
        name.to_string(),
        "--cwd".to_string(),
        cwd_str.to_string(),
        "--no-notify".to_string(),
        "--label".to_string(),
        format!("loom_role={role}"),
    ];
    if let Some(s) = slice
        && !s.is_empty()
    {
        hc_args.push("--label".to_string());
        hc_args.push(format!("loom_slice={s}"));
    }
    for l in extra_labels {
        hc_args.push("--label".to_string());
        hc_args.push(l.clone());
    }
    if no_parent {
        hc_args.push("--no-parent".to_string());
    }
    if outlive_parent {
        hc_args.push("--outlive-parent".to_string());
    }

    hc_args.push("env".to_string());
    hc_args.push(format!("LOOM_ROLE={role}"));
    hc_args.push("LOOM_LAUNCH_ROLE_ACTIVE=1".to_string());
    for (k, v) in extra_env {
        if *k == "LOOM_ROLE" || *k == "LOOM_LAUNCH_ROLE_ACTIVE" {
            continue;
        }
        hc_args.push(format!("{k}={v}"));
    }
    hc_args.extend(argv.iter().cloned());

    let arg_refs: Vec<&str> = hc_args.iter().map(String::as_str).collect();
    let res = run_cmd(&bin, &arg_refs, None);
    if res.code != 0 {
        return Err(format!("hc run exited with status {}", res.code));
    }
    let val: Value =
        serde_json::from_str(&res.stdout).map_err(|_| "failed to parse hc run JSON".to_string())?;
    let Some(obj) = val.as_object() else {
        return Err("failed to parse hc run JSON".to_string());
    };
    if obj
        .get("first_message")
        .and_then(|fm| fm.get("sent"))
        .and_then(Value::as_bool)
        == Some(false)
    {
        return Err("hc run failed: first_message_not_sent".to_string());
    }
    let address = obj
        .get("address")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(name);

    Ok(json!({
        "schema": "loom-host-launch/v1",
        "host": "hc",
        "role": role,
        "name": name,
        "address": address,
        "cwd": cwd_str,
        "hcVersion": hc_ver,
    }))
}

pub fn status_terminal(name: &str) -> Result<HcStatusOut, String> {
    if !valid_name(name) {
        return Err(format!("invalid terminal name: '{name}'"));
    }
    let bin = resolve_hc_bin();
    let res = run_cmd(&bin, &["get", name, "--json"], None);
    if res.code == 3 {
        return Err("not_found".to_string());
    }
    if res.code != 0 {
        return Err(format!("hc get exited with status {}", res.code));
    }
    let val: Value =
        serde_json::from_str(&res.stdout).map_err(|_| "failed to parse hc get JSON".to_string())?;
    let Some(obj) = val.as_object() else {
        return Err("failed to parse hc get JSON".to_string());
    };
    Ok(HcStatusOut {
        name: obj.get("name").cloned().unwrap_or(Value::Null),
        state: obj.get("state").cloned().unwrap_or(Value::Null),
        status: obj.get("status").cloned().unwrap_or(Value::Null),
        reported: obj.get("reported").cloned().unwrap_or(Value::Null),
        exit_code: obj.get("exit_code").cloned().unwrap_or(Value::Null),
    })
}

pub fn wait_terminal(name: &str, timeout_secs: u32) -> Result<String, (i32, String)> {
    if !valid_name(name) {
        return Err((2, format!("invalid terminal name: '{name}'")));
    }
    if timeout_secs == 0 || timeout_secs > 3600 {
        return Err((1, format!("invalid timeout seconds: {timeout_secs}")));
    }
    let bin = resolve_hc_bin();
    let ts = timeout_secs.to_string();
    let res = run_cmd(&bin, &["wait", name, "--timeout", &ts], None);
    if res.code == 0 {
        Ok("returned: read the committed artifact".to_string())
    } else {
        Err((
            4,
            format!(
                "degraded: wait did not return (hc exit {}); not completion",
                res.code
            ),
        ))
    }
}

pub fn read_terminal(name: &str, lines: u32) -> Result<Vec<String>, String> {
    if !valid_name(name) {
        return Err(format!("invalid terminal name: '{name}'"));
    }
    if lines == 0 || lines > 500 {
        return Err(format!("invalid --lines range (1..=500): {lines}"));
    }
    let bin = resolve_hc_bin();
    let limit_str = lines.to_string();
    let res = run_cmd(&bin, &["read", name, "--lines", &limit_str], None);
    if res.code != 0 {
        return Err(format!("hc read exited with status {}", res.code));
    }
    Ok(res
        .stdout
        .lines()
        .take(lines as usize)
        .map(ToString::to_string)
        .collect())
}

pub fn label_terminal(name: &str, labels: &[String]) -> Result<(), String> {
    if !valid_name(name) {
        return Err(format!("invalid terminal name: '{name}'"));
    }
    if labels.is_empty() {
        return Err("label requires at least one k=v argument".to_string());
    }
    for l in labels {
        if !valid_label(l) {
            return Err(format!("invalid label entry (expected k=v): '{l}'"));
        }
    }
    let bin = resolve_hc_bin();
    let mut args = vec!["label", name];
    for l in labels {
        args.push(l.as_str());
    }
    let res = run_cmd(&bin, &args, None);
    if res.code != 0 {
        return Err(format!("hc label exited with status {}", res.code));
    }
    Ok(())
}

pub fn end_terminal(name: &str) -> Result<(), String> {
    if !valid_name(name) {
        return Err(format!("invalid terminal name: '{name}'"));
    }
    let bin = resolve_hc_bin();
    let kill_res = run_cmd(&bin, &["kill", name], None);
    if kill_res.code != 0 && kill_res.code != 11 {
        return Err(format!("hc kill exited with status {}", kill_res.code));
    }
    let rm_res = run_cmd(&bin, &["rm", name], None);
    if rm_res.code != 0 {
        return Err(format!("hc rm exited with status {}", rm_res.code));
    }
    let get_res = run_cmd(&bin, &["get", name, "--json"], None);
    if get_res.code == 3 {
        Ok(())
    } else {
        Err(format!(
            "hc get after rm did not return exit 3 (got {})",
            get_res.code
        ))
    }
}

fn cmd_launch(rest: &[String]) -> i32 {
    let mut role = String::new();
    let mut name = String::new();
    let mut cwd = PathBuf::new();
    let mut slice: Option<String> = None;
    let mut labels: Vec<String> = Vec::new();
    let mut env_pairs: Vec<(String, String)> = Vec::new();
    let mut no_parent = false;
    let mut outlive_parent = false;
    let mut prog_argv: Vec<String> = Vec::new();

    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i].as_str();
        if arg == "--" {
            prog_argv = rest[i + 1..].to_vec();
            break;
        }
        let mut need_val = |flag: &str| -> Result<String, i32> {
            if i + 1 >= rest.len() {
                eprintln!("loom-host-hc: {flag} requires a value");
                return Err(2);
            }
            i += 1;
            Ok(rest[i].clone())
        };
        match arg {
            "--role" => match need_val("--role") {
                Ok(v) => role = v,
                Err(c) => return c,
            },
            "--name" => match need_val("--name") {
                Ok(v) => name = v,
                Err(c) => return c,
            },
            "--cwd" => match need_val("--cwd") {
                Ok(v) => cwd = PathBuf::from(v),
                Err(c) => return c,
            },
            "--slice" => match need_val("--slice") {
                Ok(v) => slice = Some(v),
                Err(c) => return c,
            },
            "--label" => match need_val("--label") {
                Ok(v) => labels.push(v),
                Err(c) => return c,
            },
            "--env" => {
                let raw = match need_val("--env") {
                    Ok(v) => v,
                    Err(c) => return c,
                };
                let Some((k, v)) = raw.split_once('=') else {
                    return fail(&format!("invalid --env entry (expected KEY=VAL): '{raw}'"));
                };
                if !is_valid_env_key(k) {
                    return fail(&format!("invalid environment key: '{k}'"));
                }
                env_pairs.push((k.to_string(), v.to_string()));
            }
            "--no-parent" => no_parent = true,
            "--outlive-parent" => outlive_parent = true,
            other => return fail(&format!("unknown launch option: '{other}'")),
        }
        i += 1;
    }

    let env_refs: Vec<(&str, &str)> = env_pairs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    match launch_terminal(
        &name,
        &role,
        &cwd,
        slice.as_deref(),
        &labels,
        &env_refs,
        &prog_argv,
        no_parent,
        outlive_parent,
    ) {
        Ok(val) => {
            println!("{}", serde_json::to_string(&val).expect("serialize launch"));
            0
        }
        Err(msg) => fail(&msg),
    }
}

pub fn main(args: &[String]) -> i32 {
    if args.is_empty() {
        return usage();
    }
    let cmd = args[0].as_str();
    let rest = &args[1..];
    let bin = resolve_hc_bin();

    match cmd {
        "launch" => cmd_launch(rest),
        "status" => {
            if rest.len() != 1 {
                return usage();
            }
            match status_terminal(&rest[0]) {
                Ok(val) => {
                    println!(
                        "{}",
                        serde_json::to_string(&val).expect("serialize HcStatusOut")
                    );
                    0
                }
                Err(msg) if msg == "not_found" => {
                    println!("not_found");
                    2
                }
                Err(msg) => fail(&msg),
            }
        }
        "wait" => {
            if rest.is_empty() {
                return usage();
            }
            let name = &rest[0];
            if !valid_name(name) {
                return fail(&format!("invalid terminal name: '{name}'"));
            }
            let mut timeout_str: Option<&str> = None;
            let mut i = 1;
            while i < rest.len() {
                let arg = rest[i].as_str();
                if arg == "--timeout" {
                    if i + 1 >= rest.len() {
                        return usage();
                    }
                    timeout_str = Some(rest[i + 1].as_str());
                    i += 2;
                } else if let Some(val) = arg.strip_prefix("--timeout=") {
                    timeout_str = Some(val);
                    i += 1;
                } else {
                    return usage();
                }
            }
            let Some(ts) = timeout_str else {
                return usage();
            };
            let Some(timeout) = parse_pos_range(ts, 3600) else {
                return usage();
            };
            match wait_terminal(name, timeout) {
                Ok(msg) => {
                    println!("{msg}");
                    0
                }
                Err((4, msg)) => {
                    println!("{msg}");
                    4
                }
                Err((code, msg)) => {
                    eprintln!("loom-host-hc: {msg}");
                    code
                }
            }
        }
        "read" => {
            if rest.is_empty() {
                return usage();
            }
            let name = &rest[0];
            if !valid_name(name) {
                return fail(&format!("invalid terminal name: '{name}'"));
            }
            let mut lines_str = "500";
            let mut i = 1;
            while i < rest.len() {
                let arg = rest[i].as_str();
                if arg == "--lines" {
                    if i + 1 >= rest.len() {
                        return usage();
                    }
                    lines_str = rest[i + 1].as_str();
                    i += 2;
                } else if let Some(val) = arg.strip_prefix("--lines=") {
                    lines_str = val;
                    i += 1;
                } else {
                    return usage();
                }
            }
            let Some(limit) = parse_pos_range(lines_str, 500) else {
                return usage();
            };
            match read_terminal(name, limit) {
                Ok(lines) => {
                    for line in lines {
                        println!("{line}");
                    }
                    0
                }
                Err(msg) => fail(&msg),
            }
        }
        "events" => {
            if rest.is_empty() {
                return usage();
            }
            let name = &rest[0];
            if !valid_name(name) {
                return fail(&format!("invalid terminal name: '{name}'"));
            }
            let mut lines_str = "500";
            let mut i = 1;
            while i < rest.len() {
                let arg = rest[i].as_str();
                if arg == "--lines" {
                    if i + 1 >= rest.len() {
                        return usage();
                    }
                    lines_str = rest[i + 1].as_str();
                    i += 2;
                } else if let Some(val) = arg.strip_prefix("--lines=") {
                    lines_str = val;
                    i += 1;
                } else {
                    return usage();
                }
            }
            let Some(limit) = parse_pos_range(lines_str, 500) else {
                return usage();
            };
            let res = run_cmd(&bin, &["events", "--terminal", name], None);
            for line in res.stdout.lines().take(limit as usize) {
                println!("{line}");
            }
            0
        }
        "label" => {
            if rest.len() < 2 {
                return usage();
            }
            let name = &rest[0];
            let labels = &rest[1..];
            match label_terminal(name, labels) {
                Ok(()) => 0,
                Err(msg) => fail(&msg),
            }
        }
        "end" => {
            if rest.len() != 1 {
                return usage();
            }
            match end_terminal(&rest[0]) {
                Ok(()) => 0,
                Err(msg) => fail(&msg),
            }
        }
        _ => usage(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_name_matches_hc_rules() {
        assert!(valid_name("my-term_1"));
        assert!(!valid_name("-x"));
        assert!(!valid_name("A"));
        assert!(!valid_name("abcdefghijklmnopqrstuvwxyz0123456"));
        assert!(!valid_name("a b"));
    }

    #[test]
    fn valid_label_and_role_checks() {
        assert!(valid_label("loom_role=developer"));
        assert!(valid_label("loom_slice="));
        assert!(!valid_label("noequals"));
        assert!(!valid_label("=emptykey"));
        assert!(!valid_label("k=bad val"));
        let err = validate_authoring_role("code-evaluator").unwrap_err();
        assert!(err.contains("forbidden: evaluator role"));
    }
}
