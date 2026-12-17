use serde::Serialize;
use serde_json::Value;

use crate::util::run_cmd;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HcStatusOut {
    name: Value,
    state: Value,
    status: Value,
    reported: Value,
    exit_code: Value,
}

fn fail(msg: &str) -> i32 {
    eprintln!("loom-host-hc: {msg}");
    2
}

fn usage() -> i32 {
    eprintln!("usage: loom-host-hc <launch|status|wait|events|end> ...");
    1
}

fn valid_name(name: &str) -> bool {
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

fn hc_bin() -> String {
    std::env::var("LOOM_HC_BIN")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "hc".to_string())
}

pub fn main(args: &[String]) -> i32 {
    if args.is_empty() {
        return usage();
    }
    let cmd = args[0].as_str();
    let rest = &args[1..];
    let bin = hc_bin();

    match cmd {
        "launch" => {
            eprintln!(
                "unsupported: role launch on hc requires the owner-recorded probes (ADR 0031 section 6)"
            );
            2
        }
        "status" => {
            if rest.len() != 1 {
                return usage();
            }
            let name = &rest[0];
            if !valid_name(name) {
                return fail(&format!("invalid terminal name: '{name}'"));
            }
            let res = run_cmd(&bin, &["get", name, "--json"], None);
            if res.code == 3 {
                println!("not_found");
                return 2;
            }
            if res.code != 0 {
                return fail(&format!("hc get exited with status {}", res.code));
            }
            let Ok(val) = serde_json::from_str::<Value>(&res.stdout) else {
                return fail("failed to parse hc get JSON");
            };
            let Some(obj) = val.as_object() else {
                return fail("failed to parse hc get JSON");
            };
            let out = HcStatusOut {
                name: obj.get("name").cloned().unwrap_or(Value::Null),
                state: obj.get("state").cloned().unwrap_or(Value::Null),
                status: obj.get("status").cloned().unwrap_or(Value::Null),
                reported: obj.get("reported").cloned().unwrap_or(Value::Null),
                exit_code: obj.get("exit_code").cloned().unwrap_or(Value::Null),
            };
            println!(
                "{}",
                serde_json::to_string(&out).expect("serialize HcStatusOut")
            );
            0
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
            if parse_pos_range(ts, 3600).is_none() {
                return usage();
            }
            let res = run_cmd(&bin, &["wait", name, "--timeout", ts], None);
            if res.code == 0 {
                println!("returned: read the committed artifact");
                0
            } else {
                println!(
                    "degraded: wait did not return (hc exit {}); not completion",
                    res.code
                );
                4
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
        "end" => {
            if rest.len() != 1 {
                return usage();
            }
            let name = &rest[0];
            if !valid_name(name) {
                return fail(&format!("invalid terminal name: '{name}'"));
            }
            let kill_res = run_cmd(&bin, &["kill", name], None);
            if kill_res.code != 0 && kill_res.code != 11 {
                return fail(&format!("hc kill exited with status {}", kill_res.code));
            }
            let rm_res = run_cmd(&bin, &["rm", name], None);
            if rm_res.code != 0 {
                return fail(&format!("hc rm exited with status {}", rm_res.code));
            }
            let get_res = run_cmd(&bin, &["get", name, "--json"], None);
            if get_res.code == 3 {
                0
            } else {
                fail(&format!(
                    "hc get after rm did not return exit 3 (got {})",
                    get_res.code
                ))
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
}
