use serde::Serialize;
use serde_json::Value;

use crate::util::run_cmd;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OrcaStatusOut {
    handle: Value,
    title: Value,
    connected: Value,
    exit_cause: Value,
    worktree_path: Value,
}

fn fail(msg: &str) -> i32 {
    eprintln!("loom-host-orca: {msg}");
    2
}

fn usage() -> i32 {
    eprintln!("usage: loom-host-orca <launch|status|wait|read|events|end> ...");
    1
}

fn valid_handle(handle: &str) -> bool {
    if handle.is_empty() || handle.len() > 64 || handle.starts_with('-') {
        return false;
    }
    let bytes = handle.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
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

fn orca_bin() -> String {
    std::env::var("LOOM_ORCA_BIN")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "orca".to_string())
}

fn is_stale_error(val: &Value) -> bool {
    val.get("ok") == Some(&Value::Bool(false))
        && val
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(Value::as_str)
            == Some("terminal_handle_stale")
}

fn jq_truthy_or_null(val: Option<&Value>) -> Value {
    match val {
        Some(v) if !v.is_null() && v != &Value::Bool(false) => v.clone(),
        _ => Value::Null,
    }
}

pub fn main(args: &[String]) -> i32 {
    if args.is_empty() {
        return usage();
    }
    let cmd = args[0].as_str();
    let rest = &args[1..];
    let bin = orca_bin();

    match cmd {
        "launch" => {
            eprintln!(
                "unsupported: role launch on orca requires the owner-recorded probes (ADR 0034 sections 1 and 2)"
            );
            2
        }
        "status" => {
            if rest.len() != 1 {
                return usage();
            }
            let handle = &rest[0];
            if !valid_handle(handle) {
                return fail(&format!("invalid terminal handle: '{handle}'"));
            }
            let res = run_cmd(
                &bin,
                &["terminal", "show", "--terminal", handle, "--json"],
                None,
            );
            if res.code == 1
                && let Ok(v) = serde_json::from_str::<Value>(&res.stdout)
                && is_stale_error(&v)
            {
                println!("not_found");
                return 2;
            }
            if res.code != 0 {
                return fail(&format!(
                    "orca terminal show exited with status {}",
                    res.code
                ));
            }
            let Ok(v) = serde_json::from_str::<Value>(&res.stdout) else {
                return fail("failed to parse orca terminal show JSON");
            };
            let term = v
                .get("result")
                .and_then(|r| r.get("terminal"))
                .unwrap_or(&Value::Null);
            let out = OrcaStatusOut {
                handle: jq_truthy_or_null(term.get("handle")),
                title: jq_truthy_or_null(term.get("title")),
                connected: match term.get("connected") {
                    Some(c) if !c.is_null() => c.clone(),
                    _ => Value::Null,
                },
                exit_cause: jq_truthy_or_null(term.get("exitCause").and_then(|e| e.get("kind"))),
                worktree_path: jq_truthy_or_null(term.get("worktreePath")),
            };
            println!(
                "{}",
                serde_json::to_string(&out).expect("serialize OrcaStatusOut")
            );
            0
        }
        "wait" => {
            if rest.is_empty() {
                return usage();
            }
            let handle = &rest[0];
            if !valid_handle(handle) {
                return fail(&format!("invalid terminal handle: '{handle}'"));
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
            let timeout_ms = (timeout * 1000).to_string();
            let res = run_cmd(
                &bin,
                &[
                    "terminal",
                    "wait",
                    "--terminal",
                    handle,
                    "--for",
                    "exit",
                    "--timeout-ms",
                    &timeout_ms,
                    "--json",
                ],
                None,
            );
            if res.code == 0 {
                println!("returned: read the committed artifact");
                0
            } else {
                println!(
                    "degraded: wait did not return (orca exit {}); not completion",
                    res.code
                );
                4
            }
        }
        "read" | "events" => {
            if rest.is_empty() {
                return usage();
            }
            let handle = &rest[0];
            if !valid_handle(handle) {
                return fail(&format!("invalid terminal handle: '{handle}'"));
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
            let limit_str = limit.to_string();
            let res = run_cmd(
                &bin,
                &[
                    "terminal",
                    "read",
                    "--terminal",
                    handle,
                    "--limit",
                    &limit_str,
                    "--json",
                ],
                None,
            );
            if res.code != 0 {
                return fail(&format!(
                    "orca terminal read exited with status {}",
                    res.code
                ));
            }
            let Ok(v) = serde_json::from_str::<Value>(&res.stdout) else {
                return fail("failed to parse orca terminal read JSON");
            };
            if let Some(arr) = v
                .get("result")
                .and_then(|r| r.get("terminal"))
                .and_then(|t| t.get("tail"))
                .and_then(Value::as_array)
            {
                let mut emitted = 0usize;
                for item in arr {
                    if let Some(line) = item.as_str() {
                        for sub in line.split('\n') {
                            if emitted >= limit as usize {
                                break;
                            }
                            println!("{sub}");
                            emitted += 1;
                        }
                    } else if emitted < limit as usize {
                        println!("{item}");
                        emitted += 1;
                    }
                    if emitted >= limit as usize {
                        break;
                    }
                }
            }
            0
        }
        "end" => {
            if rest.len() != 1 {
                return usage();
            }
            let handle = &rest[0];
            if !valid_handle(handle) {
                return fail(&format!("invalid terminal handle: '{handle}'"));
            }
            let close_res = run_cmd(
                &bin,
                &["terminal", "close", "--terminal", handle, "--tab", "--json"],
                None,
            );
            let Ok(close_json) = serde_json::from_str::<Value>(&close_res.stdout) else {
                return fail("failed to parse orca terminal close JSON");
            };
            if close_res.code == 0 {
                let confirmed = close_json.get("ok") == Some(&Value::Bool(true))
                    && close_json
                        .get("result")
                        .and_then(|r| r.get("close"))
                        .and_then(|c| c.get("handle"))
                        .and_then(Value::as_str)
                        == Some(handle.as_str());
                if !confirmed {
                    return fail(&format!(
                        "orca terminal close response did not confirm handle {handle}"
                    ));
                }
            } else if close_res.code == 1 {
                if !is_stale_error(&close_json) {
                    return fail("orca terminal close exited with status 1 but was not stale");
                }
            } else {
                return fail(&format!(
                    "orca terminal close exited with status {}",
                    close_res.code
                ));
            }

            let show_res = run_cmd(
                &bin,
                &["terminal", "show", "--terminal", handle, "--json"],
                None,
            );
            let Ok(show_json) = serde_json::from_str::<Value>(&show_res.stdout) else {
                return fail("failed to parse orca terminal show JSON");
            };
            if show_res.code == 1 && is_stale_error(&show_json) {
                return 0;
            }
            if show_res.code == 0 {
                let term = show_json.get("result").and_then(|r| r.get("terminal"));
                let ok = show_json.get("ok") == Some(&Value::Bool(true))
                    && term.and_then(|t| t.get("connected")) == Some(&Value::Bool(false))
                    && term
                        .and_then(|t| t.get("exitCause"))
                        .and_then(|e| e.get("kind"))
                        .and_then(Value::as_str)
                        == Some("operator_close");
                if ok {
                    return 0;
                }
            }
            fail("orca terminal show after close did not confirm terminal termination")
        }
        _ => usage(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_handle_matches_orca_rules() {
        assert!(valid_handle("term_123-abc"));
        assert!(!valid_handle("-x"));
        assert!(!valid_handle("a b"));
        assert!(!valid_handle(&"a".repeat(65)));
    }
}
