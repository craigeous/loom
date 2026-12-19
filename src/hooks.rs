use chrono::Utc;
use regex::Regex;
use serde_json::Value;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::util::run_git;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Client {
    Claude,
    Codex,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HookEvent {
    PreToolUse,
    PreCompact,
}

impl HookEvent {
    fn invalid_reason(self) -> &'static str {
        match self {
            HookEvent::PreToolUse => "Loom hook input invalid for pre-tool-use.",
            HookEvent::PreCompact => "Loom hook input invalid for pre-compact.",
        }
    }
}

fn validate_root(candidate: &str, relpath: &str) -> Option<PathBuf> {
    if candidate.is_empty() || !candidate.starts_with('/') {
        return None;
    }
    let path = Path::new(candidate);
    if !path.is_dir() {
        return None;
    }
    let canon = fs::canonicalize(path).ok()?;
    let manifest = canon.join(relpath);
    if !manifest.is_file() {
        return None;
    }
    let raw = fs::read_to_string(&manifest).ok()?;
    let json: Value = serde_json::from_str(&raw).ok()?;
    let obj = json.as_object()?;
    let name = obj.get("name")?.as_str()?;
    let version = obj.get("version")?.as_str()?;
    if name != "loom" {
        return None;
    }
    static VER_RE: OnceLock<Regex> = OnceLock::new();
    let ver_re = VER_RE.get_or_init(|| {
        Regex::new(r"^[0-9][^.]*\.[0-9][^.]*\.[0-9]").expect("valid version regex")
    });
    if !ver_re.is_match(version) {
        return None;
    }
    Some(canon)
}

fn select_client() -> Option<Client> {
    let plugin_root = std::env::var("PLUGIN_ROOT").unwrap_or_default();
    let claude_root = std::env::var("CLAUDE_PLUGIN_ROOT").unwrap_or_default();
    let codex_canon = validate_root(&plugin_root, ".codex-plugin/plugin.json");
    let claude_canon = validate_root(&claude_root, ".claude-plugin/plugin.json");

    match (codex_canon, claude_canon) {
        (Some(_), None) => Some(Client::Codex),
        (None, Some(_)) => Some(Client::Claude),
        (Some(c1), Some(c2)) if c1 == c2 => Some(Client::Codex),
        _ => None,
    }
}

fn sanitize_reason(reason: &str) -> &str {
    if reason.contains('\n') || reason.bytes().any(|b| b < 0x20 || b == 0x7f) || reason.len() > 512
    {
        return "Loom hook policy returned an invalid reason.";
    }
    reason
}

fn allow() -> i32 {
    0
}

fn block(client: Client, event: HookEvent, raw_reason: &str) -> i32 {
    let reason = sanitize_reason(raw_reason);
    match client {
        Client::Codex => {
            let reason_json =
                serde_json::to_string(reason).expect("valid UTF-8 string JSON serialization");
            match event {
                HookEvent::PreToolUse => {
                    println!(
                        "{{\"hookSpecificOutput\":{{\"hookEventName\":\"PreToolUse\",\"permissionDecision\":\"deny\",\"permissionDecisionReason\":{reason_json}}}}}"
                    );
                }
                HookEvent::PreCompact => {
                    println!("{{\"continue\":false,\"stopReason\":{reason_json}}}");
                }
            }
            0
        }
        Client::Claude => {
            eprintln!("{reason}");
            2
        }
    }
}

fn read_stdin_string() -> String {
    let mut buf = Vec::new();
    let _ = io::stdin().read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

fn extract_tool_command(val: &Value) -> Result<Option<String>, ()> {
    match val {
        Value::Null => Ok(None),
        Value::Object(root) => match root.get("tool_input") {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Object(ti)) => match ti.get("command") {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(s)) => Ok(Some(s.clone())),
                _ => Err(()),
            },
            Some(_) => Err(()),
        },
        _ => Err(()),
    }
}

fn is_config_write_line(line: &str) -> bool {
    static CONFIG_RE: OnceLock<Regex> = OnceLock::new();
    static KEY_RE: OnceLock<Regex> = OnceLock::new();
    static WRITE_FLAGS_RE: OnceLock<Regex> = OnceLock::new();
    static READ_FLAGS_RE: OnceLock<Regex> = OnceLock::new();
    static VALUE_RE: OnceLock<Regex> = OnceLock::new();

    let config_re = CONFIG_RE.get_or_init(|| {
        Regex::new(r#"(^|[^A-Za-z0-9_.-])config([ \t]|$|[;&|)"'])"#).expect("config re")
    });
    let key_re = KEY_RE.get_or_init(|| {
        Regex::new(r"(?i)(^|[^A-Za-z0-9_])(user|author|committer)\.(name|email)([^A-Za-z0-9_]|$)")
            .expect("key re")
    });
    let write_flags_re = WRITE_FLAGS_RE.get_or_init(|| {
        Regex::new(r"--(unset|unset-all|replace-all|add|edit)([ \t]|$)|(^|[ \t])-e([ \t]|$)")
            .expect("write flags re")
    });
    let read_flags_re = READ_FLAGS_RE.get_or_init(|| {
        Regex::new(r"--(get|get-all|get-regexp|list)([ \t]|$)|(^|[ \t])-l([ \t]|$)")
            .expect("read flags re")
    });
    let value_re = VALUE_RE.get_or_init(|| {
        Regex::new(
            r"(?i)(^|[^A-Za-z0-9_])(user|author|committer)\.(name|email)(=|[ \t]+[^- \t;&|)])",
        )
        .expect("value re")
    });

    if !config_re.is_match(line) || !key_re.is_match(line) {
        return false;
    }
    if write_flags_re.is_match(line) {
        return true;
    }
    if read_flags_re.is_match(line) {
        return false;
    }
    value_re.is_match(line)
}

fn git_identity_guard() -> i32 {
    let event = HookEvent::PreToolUse;
    let Some(client) = select_client() else {
        return block(Client::Claude, event, event.invalid_reason());
    };

    let input = read_stdin_string();
    let Ok(json) = serde_json::from_str::<Value>(&input) else {
        return block(client, event, event.invalid_reason());
    };
    let Ok(cmd_opt) = extract_tool_command(&json) else {
        return block(client, event, event.invalid_reason());
    };
    let Some(cmd) = cmd_opt else {
        return allow();
    };
    if cmd.is_empty() {
        return allow();
    }

    // Non-Loom repo pass-through when .cwd is supplied and LOOM_ROLE is unset.
    let loom_role = std::env::var("LOOM_ROLE").unwrap_or_default();
    if loom_role.is_empty()
        && let Some(hook_cwd) = json.get("cwd").and_then(Value::as_str)
        && !hook_cwd.is_empty()
    {
        let cwd_path = Path::new(hook_cwd);
        if cwd_path.is_dir() {
            let top = run_git(cwd_path, &["rev-parse", "--show-toplevel"]);
            if top.code == 0 && !top.stdout.is_empty() {
                let root = Path::new(&top.stdout);
                if !root.join(".docs/spec").is_dir() && !root.join(".docs/status").is_dir() {
                    return allow();
                }
            }
        }
    }

    static GIT_WORD_RE: OnceLock<Regex> = OnceLock::new();
    static GIT_ENV_RE: OnceLock<Regex> = OnceLock::new();
    static AUTHOR_FLAG_RE: OnceLock<Regex> = OnceLock::new();
    static CONFIG_KEY_RE: OnceLock<Regex> = OnceLock::new();
    static CONFIG_ENV_RE: OnceLock<Regex> = OnceLock::new();

    let git_word_re = GIT_WORD_RE.get_or_init(|| {
        Regex::new(r#"(^|[^A-Za-z0-9_./-])git([ \t]|$|["'])"#).expect("git word re")
    });
    let git_env_re = GIT_ENV_RE
        .get_or_init(|| Regex::new(r"GIT_(AUTHOR|COMMITTER)_[A-Za-z_]*=").expect("git env re"));
    let author_flag_re = AUTHOR_FLAG_RE
        .get_or_init(|| Regex::new(r#"--author([ \t]|=|$|["'])"#).expect("author flag re"));
    let config_key_re = CONFIG_KEY_RE.get_or_init(|| {
        Regex::new(r#"(?i)(-c[ \t]+|--config-env=)["']?(user|author|committer)\."#)
            .expect("config key re")
    });
    let config_env_re = CONFIG_ENV_RE.get_or_init(|| {
        Regex::new(r#"-c[ \t]+["']?GIT_(AUTHOR|COMMITTER)"#).expect("config env re")
    });

    let is_git = cmd
        .lines()
        .any(|line| git_word_re.is_match(line) || git_env_re.is_match(line));
    if !is_git {
        return allow();
    }

    if cmd.lines().any(|line| author_flag_re.is_match(line)) {
        return block(
            client,
            event,
            "loom identity guard: blocked --author override (ADR 0003 requires the uniform commit identity).",
        );
    }
    if cmd.lines().any(|line| config_key_re.is_match(line)) {
        return block(
            client,
            event,
            "loom identity guard: blocked -c user.*/author.*/committer.* override (ADR 0003 requires the uniform commit identity).",
        );
    }
    if cmd.lines().any(|line| config_env_re.is_match(line)) {
        return block(
            client,
            event,
            "loom identity guard: blocked -c GIT_AUTHOR*/GIT_COMMITTER* override (ADR 0003 requires the uniform commit identity).",
        );
    }
    if cmd.lines().any(|line| git_env_re.is_match(line)) {
        return block(
            client,
            event,
            "loom identity guard: blocked GIT_AUTHOR_*/GIT_COMMITTER_* env override (ADR 0003 requires the uniform commit identity).",
        );
    }

    for stmt in cmd.split(['\n', ';', '&', '|']) {
        if is_config_write_line(stmt) {
            return block(
                client,
                event,
                "loom identity guard: blocked git config write of an identity key (ADR 0003 requires the uniform commit identity).",
            );
        }
    }

    allow()
}

fn normalize_for_cli_scan(cmd: &str) -> String {
    let joined = cmd.replace("\\\\", "").replace("\\\n", "");
    let mut scan = String::with_capacity(joined.len());
    for ch in joined.chars() {
        match ch {
            '"' | '\'' | '\\' => {}
            '`' | '$' | '(' | ')' | ';' | '&' | '|' | '<' | '>' | '{' | '}' => scan.push(' '),
            other => scan.push(other),
        }
    }
    scan
}

fn contains_hc_invocation(cmd: &str) -> bool {
    let scan = normalize_for_cli_scan(cmd);
    static HC_RE: OnceLock<Regex> = OnceLock::new();
    let hc_re = HC_RE.get_or_init(|| {
        Regex::new(r"(^|[ \t])([^ \t]*/)?hc([ \t]|$)").expect("valid hc pattern regex")
    });
    scan.lines().any(|line| hc_re.is_match(line))
}

fn contains_orca_invocation(cmd: &str) -> bool {
    let scan = normalize_for_cli_scan(cmd);
    static ORCA_RE: OnceLock<Regex> = OnceLock::new();
    let orca_re = ORCA_RE.get_or_init(|| {
        Regex::new(r"(^|[ \t])([^ \t]*/)?(orca|orca-dev|orca-ide)([ \t]|$)")
            .expect("valid orca pattern regex")
    });
    scan.lines().any(|line| orca_re.is_match(line))
}

fn dequote_stage_abc(cmd: &str) -> Option<String> {
    static STAGE_B: OnceLock<Regex> = OnceLock::new();
    static STAGE_C1: OnceLock<Regex> = OnceLock::new();
    static STAGE_C2: OnceLock<Regex> = OnceLock::new();
    static STAGE_C3: OnceLock<Regex> = OnceLock::new();
    static STAGE_C4: OnceLock<Regex> = OnceLock::new();

    let stage_b = STAGE_B.get_or_init(|| {
        Regex::new(r#"(^|[;&|(])([ \t]*([A-Za-z_][A-Za-z0-9_]*=[^ \t]*[ \t]+)*["'][^"' ]*) "#)
            .expect("stage B regex")
    });
    let stage_c1 =
        STAGE_C1.get_or_init(|| Regex::new(r"'([^' \t;&|()]*)'").expect("stage C single-word SQ"));
    let stage_c2 = STAGE_C2
        .get_or_init(|| Regex::new(r#""([^" \t;&|()]*)""#).expect("stage C single-word DQ"));
    let stage_c3 = STAGE_C3.get_or_init(|| Regex::new(r"'[^']*'").expect("stage C SQ"));
    let stage_c4 = STAGE_C4.get_or_init(|| Regex::new(r#""[^"]*""#).expect("stage C DQ"));

    let mut out_lines = Vec::new();
    for raw_line in cmd.split('\n') {
        let mut s = raw_line.replace("\\\"", "").replace("\\'", "");
        loop {
            let next = stage_b.replace(&s, "${1}${2}_").into_owned();
            if next == s {
                break;
            }
            s = next;
        }
        s = stage_c1.replace_all(&s, "$1").into_owned();
        s = stage_c2.replace_all(&s, "$1").into_owned();
        s = stage_c3.replace_all(&s, "").into_owned();
        s = stage_c4.replace_all(&s, "").into_owned();
        out_lines.push(s);
    }
    let stripped = out_lines.join("\n");
    let dq = stripped.bytes().filter(|&b| b == b'"').count();
    let sq = stripped.bytes().filter(|&b| b == b'\'').count();
    if dq % 2 != 0 || sq % 2 != 0 {
        return None;
    }
    Some(stripped)
}

fn role_governance_guard() -> i32 {
    let event = HookEvent::PreToolUse;
    let role = std::env::var("LOOM_ROLE").unwrap_or_default();
    if role.is_empty() {
        return allow();
    }

    let Some(client) = select_client() else {
        return block(Client::Claude, event, event.invalid_reason());
    };

    let input = read_stdin_string();
    let Ok(json) = serde_json::from_str::<Value>(&input) else {
        return block(client, event, event.invalid_reason());
    };
    let Ok(cmd_opt) = extract_tool_command(&json) else {
        return block(client, event, event.invalid_reason());
    };
    let Some(cmd) = cmd_opt else {
        return allow();
    };
    if cmd.is_empty() {
        return allow();
    }

    if role != "orchestrator" && contains_hc_invocation(&cmd) {
        return block(
            client,
            event,
            "Loom policy: hc is orchestrator-only; role sessions cannot call hc.",
        );
    }
    if role != "orchestrator" && contains_orca_invocation(&cmd) {
        return block(
            client,
            event,
            "Loom policy: orca is orchestrator-only; role sessions cannot call orca.",
        );
    }

    let Some(stripped) = dequote_stage_abc(&cmd) else {
        return allow();
    };

    const ORCH_REASON: &str = "Loom policy: Orchestrators cannot run test suites directly; delegate to an external worker.";
    const EVAL_REASON: &str =
        "Loom policy: Evaluators are read-only and cannot mutate git history or checkout.";

    static CHECK_RE: OnceLock<Regex> = OnceLock::new();
    static RUNNERS_RE: OnceLock<Regex> = OnceLock::new();
    static EVAL_GIT_RE: OnceLock<Regex> = OnceLock::new();

    let check_re = CHECK_RE.get_or_init(|| {
        Regex::new(
            r"(^|[;&|(])[ \t]*([A-Za-z_][A-Za-z0-9_]*=[^ \t]*[ \t]+)*(bash[ \t]+|sh[ \t]+)?([^ \t]*/)?scripts/check([ \t]|$)",
        )
        .expect("check re")
    });
    let runners_re = RUNNERS_RE.get_or_init(|| {
        Regex::new(
            r"(^|[;&|(])[ \t]*([A-Za-z_][A-Za-z0-9_]*=[^ \t]*[ \t]+)*(([^ \t]*/)?bats|([^ \t]*/)?pytest|cargo[ \t]+test|npm[ \t]+test)([ \t]|$)",
        )
        .expect("runners re")
    });
    let eval_git_re = EVAL_GIT_RE.get_or_init(|| {
        Regex::new(
            r"(^|[;&|(])[ \t]*([A-Za-z_][A-Za-z0-9_]*=[^ \t]*[ \t]+)*git[ \t]+((-C|-c)[ \t]+[^ \t]+[ \t]+|--(git-dir|work-tree|namespace|super-prefix|config-env)([ \t]+|=)[^ \t]+[ \t]+|-[^ \t]+[ \t]+)*(commit|push|merge|rebase|cherry-pick|apply|reset[ \t]+(.*[ \t])?--hard)([ \t]|$)",
        )
        .expect("eval git re")
    });

    match role.as_str() {
        "orchestrator" => {
            if stripped.lines().any(|line| check_re.is_match(line))
                && std::env::var("LOOM_ALLOW_ORCHESTRATOR_GATE").as_deref() != Ok("1")
            {
                return block(client, event, ORCH_REASON);
            }
            if stripped.lines().any(|line| runners_re.is_match(line)) {
                return block(client, event, ORCH_REASON);
            }
        }
        "plan-evaluator" | "code-evaluator"
            if stripped.lines().any(|line| eval_git_re.is_match(line)) =>
        {
            return block(client, event, EVAL_REASON);
        }
        _ => {}
    }

    allow()
}

fn valid_session_id(sid: &str) -> bool {
    if sid.is_empty() || sid.len() > 128 || sid.contains("..") {
        return false;
    }
    let bytes = sid.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn atomic_write_line(path: &Path, content: &str) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("missing parent directory"))?;
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".tmp.{}", std::process::id()));
    let res = fs::write(&tmp, format!("{content}\n")).and_then(|()| fs::rename(&tmp, path));
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

fn parse_log_cap(raw: Option<&str>) -> usize {
    let Some(s) = raw else {
        return 200;
    };
    if s.is_empty() || s.starts_with('0') || !s.bytes().all(|b| b.is_ascii_digit()) {
        return 200;
    }
    match s.parse::<usize>() {
        Ok(n) if n >= 1 => n,
        _ => 200,
    }
}

fn strip_control_chars(line: &str) -> String {
    line.bytes()
        .filter(|&b| !(b <= 0x08 || (0x0b..=0x1f).contains(&b) || b == 0x7f))
        .map(char::from)
        .collect()
}

fn append_bounded_log(path: &Path, line: &str, cap_env: Option<&str>) -> io::Result<()> {
    let cap = parse_log_cap(cap_env);
    let keep = cap.saturating_sub(1);
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("missing parent directory"))?;
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".tmp.{}", std::process::id()));

    let mut content = String::new();
    if keep > 0
        && let Ok(existing) = fs::read_to_string(path)
    {
        let mut tail: Vec<&str> = existing.lines().rev().take(keep).collect();
        tail.reverse();
        for l in tail {
            content.push_str(l);
            content.push('\n');
        }
    }
    content.push_str(&strip_control_chars(line));
    content.push('\n');

    let res = fs::write(&tmp, content.as_bytes()).and_then(|()| fs::rename(&tmp, path));
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

fn precompact_write_ahead_backstop() -> i32 {
    let event = HookEvent::PreCompact;
    let Some(client) = select_client() else {
        return block(Client::Claude, event, event.invalid_reason());
    };

    let raw = read_stdin_string();
    let input = raw.trim_end_matches('\n');
    if input.is_empty() {
        return allow();
    }

    let Ok(json) = serde_json::from_str::<Value>(input) else {
        return block(client, event, event.invalid_reason());
    };

    let Some(trigger) = json.get("trigger").and_then(Value::as_str) else {
        return block(client, event, event.invalid_reason());
    };
    if trigger != "manual" && trigger != "auto" {
        return block(client, event, event.invalid_reason());
    }

    let Some(session) = json.get("session_id").and_then(Value::as_str) else {
        return block(client, event, event.invalid_reason());
    };
    if !valid_session_id(session) {
        return block(client, event, event.invalid_reason());
    }

    let fallback_cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let work_dir = match json.get("cwd").and_then(Value::as_str) {
        Some(c) if !c.is_empty() && Path::new(c).is_dir() => PathBuf::from(c),
        _ => fallback_cwd,
    };

    let top_res = run_git(&work_dir, &["rev-parse", "--show-toplevel"]);
    if top_res.code != 0 || top_res.stdout.is_empty() {
        return allow();
    }
    let repo_root = PathBuf::from(&top_res.stdout);

    let common_res = run_git(&repo_root, &["rev-parse", "--git-common-dir"]);
    let git_dir_raw = if common_res.code == 0 && !common_res.stdout.is_empty() {
        common_res.stdout
    } else {
        let dir_res = run_git(&repo_root, &["rev-parse", "--git-dir"]);
        if dir_res.code != 0 || dir_res.stdout.is_empty() {
            return allow();
        }
        dir_res.stdout
    };
    let git_dir = if Path::new(&git_dir_raw).is_absolute() {
        PathBuf::from(git_dir_raw)
    } else {
        repo_root.join(git_dir_raw)
    };

    let state_dir = git_dir.join("loom/precompact").join(session);
    let marker = state_dir.join("marker");
    let log_path = state_dir.join("log");

    let session_coord_dir = git_dir.join("loom").join(format!("session-{session}"));
    let session_checkpoint = session_coord_dir.join("checkpoint");
    let loom_role = std::env::var("LOOM_ROLE").unwrap_or_default();
    let is_loom_session =
        session_checkpoint.is_file() || session_coord_dir.is_dir() || !loom_role.is_empty();
    if !is_loom_session {
        return allow();
    }
    let (coordinated, cur) = if session_checkpoint.is_file() {
        let chk = session_checkpoint.to_string_lossy();
        let hash_res = run_git(&repo_root, &["hash-object", "--", &chk]);
        if hash_res.code != 0 || hash_res.stdout.is_empty() {
            return allow();
        }
        (true, format!("checkpoint:{}", hash_res.stdout))
    } else if session_coord_dir.is_dir() {
        (true, "checkpoint:none".to_string())
    } else {
        let log_res = run_git(&repo_root, &["log", "-1", "--format=%H", "--", ".docs"]);
        if log_res.stdout.is_empty() {
            return allow();
        }
        (false, log_res.stdout)
    };

    let prev = match fs::read_to_string(&marker) {
        Ok(s) => s.trim_end_matches('\n').to_string(),
        Err(_) => {
            let _ = atomic_write_line(&marker, &cur);
            return allow();
        }
    };

    if cur != prev {
        let _ = atomic_write_line(&marker, &cur);
        return allow();
    }

    if trigger == "manual" {
        if coordinated {
            return block(
                client,
                event,
                &format!(
                    "loom write-ahead backstop: session checkpoint has not advanced before manual compaction (ADR 0013); write an advanced checkpoint via loom-coord checkpoint-write --session {session}, then retry."
                ),
            );
        }
        return block(
            client,
            event,
            "loom write-ahead backstop: .docs/ has not advanced before manual compaction (ADR 0013); commit a .docs/ checkpoint, then retry.",
        );
    }

    let timestamp = Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
    let cap_env = std::env::var("LOOM_PRECOMPACT_LOG_CAP").ok();
    let _ = append_bounded_log(
        &log_path,
        &format!("{timestamp}\t{session}\t{cur}"),
        cap_env.as_deref(),
    );
    allow()
}

pub fn main(args: &[String]) -> i32 {
    if args.len() != 1 {
        eprintln!(
            "usage: loom hook <git-identity-guard|role-governance-guard|precompact-write-ahead-backstop>"
        );
        return 2;
    }
    match args[0].as_str() {
        "git-identity-guard" => git_identity_guard(),
        "role-governance-guard" => role_governance_guard(),
        "precompact-write-ahead-backstop" => precompact_write_ahead_backstop(),
        _ => {
            eprintln!("loom hook: unknown hook '{}'", args[0]);
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_reason_rejects_control_newline_and_oversize() {
        assert_eq!(sanitize_reason("ok reason"), "ok reason");
        assert_eq!(
            sanitize_reason("line1\nline2"),
            "Loom hook policy returned an invalid reason."
        );
        assert_eq!(
            sanitize_reason("bad\x1b[31m"),
            "Loom hook policy returned an invalid reason."
        );
        let big = "a".repeat(513);
        assert_eq!(
            sanitize_reason(&big),
            "Loom hook policy returned an invalid reason."
        );
    }

    #[test]
    fn valid_session_id_enforces_coord_grammar() {
        assert!(valid_session_id("abc-123.XYZ_9"));
        assert!(!valid_session_id(""));
        assert!(!valid_session_id("-abc"));
        assert!(!valid_session_id("a..b"));
        assert!(!valid_session_id("a/b"));
        assert!(!valid_session_id(&"a".repeat(129)));
    }

    #[test]
    fn dequote_stage_abc_handles_quoted_paths_with_spaces() {
        let stripped = dequote_stage_abc(r#"FOO=1 "/tmp/my tools/bats" tests"#).unwrap();
        assert_eq!(stripped, "FOO=1 /tmp/my_tools/bats tests");
        assert!(dequote_stage_abc("git commit -m \"unterminated").is_none());
    }

    #[test]
    fn hc_scan_catches_line_continuation_and_separator_edge_cases() {
        assert!(contains_hc_invocation("h\\\nc ls"));
        assert!(contains_hc_invocation("x\\\\\nhc ls"));
        assert!(contains_hc_invocation("h\"c\" ls"));
        assert!(contains_hc_invocation("h\\c ls"));
        assert!(!contains_hc_invocation("which-hc"));
    }

    #[test]
    fn orca_scan_catches_paths_variants_obfuscation_and_allows_non_invocations() {
        assert!(contains_orca_invocation("orca terminal list"));
        assert!(contains_orca_invocation(
            "/Applications/Orca.app/Contents/Resources/bin/orca status --json"
        ));
        assert!(contains_orca_invocation("orca-dev worktree list"));
        assert!(contains_orca_invocation("orca-ide status"));
        assert!(contains_orca_invocation(r#"sh -c "orca terminal read t1""#));
        assert!(contains_orca_invocation("echo $(orca agent list)"));
        assert!(contains_orca_invocation(r#"o"r"ca status"#));
        assert!(contains_orca_invocation("o\\\nrca status"));
        assert!(!contains_orca_invocation("loom-host-orca status t1"));
        assert!(!contains_orca_invocation("cat src/host_orca.rs"));
        assert!(!contains_orca_invocation(
            "cat plugins/loom/adapters/hosts/orca-host-v1.json"
        ));
        assert!(!contains_orca_invocation("which-orca"));
    }

    #[test]
    fn append_bounded_log_strips_control_chars_and_caps_lines() {
        let dir = std::env::temp_dir().join(format!("loom-hook-ut-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let log = dir.join("log");
        append_bounded_log(&log, "a\x1b[31m\x01b\x7fc\td", Some("5")).unwrap();
        let got = fs::read_to_string(&log).unwrap();
        assert_eq!(got, "a[31mbc\td\n");
        let _ = fs::remove_dir_all(&dir);
    }
}
