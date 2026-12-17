use serde::Serialize;
use serde_json::{Value, json};
use std::path::Path;

use crate::host::{
    ORCA_FLOOR, ORCA_FLOOR_STR, is_authoring_role, is_evaluator_role, is_valid_env_key,
    resolve_orca_bin, sh_quote, verify_cli_floor,
};
use crate::util::run_cmd;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OrcaStatusOut {
    pub handle: Value,
    pub title: Value,
    pub connected: Value,
    pub exit_cause: Value,
    pub worktree_path: Value,
}

fn fail(msg: &str) -> i32 {
    eprintln!("loom-host-orca: {msg}");
    2
}

fn usage() -> i32 {
    eprintln!(
        "usage: loom-host-orca <launch|status|wait|read|events|end|worktree-current|worktree-create|worktree-set|worktree-rm> ..."
    );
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

fn valid_selector(sel: &str) -> bool {
    !sel.is_empty() && !sel.starts_with('-') && !sel.contains(['\n', '\r', '\0'])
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

fn validate_authoring_role(role: &str) -> Result<(), String> {
    if role.is_empty() {
        return Err("--role is required".to_string());
    }
    if is_evaluator_role(role) {
        return Err(format!(
            "forbidden: evaluator role '{role}' cannot launch on orca; evaluators must run in an isolated POSIX workspace (ADR 0034 §2, ADR 0036)"
        ));
    }
    if !is_authoring_role(role) {
        return Err(format!("unsupported or unknown role: '{role}'"));
    }
    Ok(())
}

pub fn launch_terminal(
    worktree_sel: &str,
    role: &str,
    title: &str,
    command: &str,
    extra_env: &[(&str, &str)],
) -> Result<Value, String> {
    validate_authoring_role(role)?;
    if !valid_selector(worktree_sel) {
        return Err("--worktree selector is required and must be valid".to_string());
    }
    if command.trim().is_empty() {
        return Err("--command is required in terminal mode".to_string());
    }

    let mut env_parts = vec![
        format!("LOOM_ROLE={}", sh_quote(role)),
        "LOOM_LAUNCH_ROLE_ACTIVE=1".to_string(),
    ];
    for (k, v) in extra_env {
        if !is_valid_env_key(k) {
            return Err(format!("invalid environment key: '{k}'"));
        }
        if *k == "LOOM_ROLE" || *k == "LOOM_LAUNCH_ROLE_ACTIVE" {
            continue;
        }
        env_parts.push(format!("{k}={}", sh_quote(v)));
    }
    let wrapped = format!(
        "exec env {} /bin/sh -c {}",
        env_parts.join(" "),
        sh_quote(command)
    );

    let bin = resolve_orca_bin();
    let orca_ver = verify_cli_floor(&bin, ORCA_FLOOR, ORCA_FLOOR_STR, "orca")?;

    let eff_title = if title.is_empty() {
        format!("loom:{role}")
    } else {
        title.to_string()
    };
    let res = run_cmd(
        &bin,
        &[
            "terminal",
            "create",
            "--worktree",
            worktree_sel,
            "--title",
            &eff_title,
            "--command",
            &wrapped,
            "--json",
        ],
        None,
    );
    if res.code != 0 {
        return Err(format!(
            "orca terminal create exited with status {}",
            res.code
        ));
    }
    let v: Value = serde_json::from_str(&res.stdout)
        .map_err(|_| "failed to parse orca terminal create JSON".to_string())?;
    if v.get("ok") != Some(&Value::Bool(true)) {
        return Err("orca terminal create returned ok=false".to_string());
    }
    let handle = v
        .get("result")
        .and_then(|r| r.get("terminal"))
        .and_then(|t| t.get("handle"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if !valid_handle(handle) {
        return Err("orca terminal create did not return a valid terminal handle".to_string());
    }

    Ok(json!({
        "schema": "loom-host-launch/v1",
        "host": "orca",
        "mode": "terminal",
        "role": role,
        "handle": handle,
        "worktree": worktree_sel,
        "orcaVersion": orca_ver,
    }))
}

pub fn launch_agent(
    worktree_sel: &str,
    role: &str,
    agent: &str,
    model: Option<&str>,
    effort: Option<&str>,
    prompt: Option<&str>,
    surface: &str,
) -> Result<Value, String> {
    validate_authoring_role(role)?;
    if !valid_selector(worktree_sel) {
        return Err("--worktree selector is required and must be valid".to_string());
    }
    if !matches!(agent, "claude" | "codex" | "antigravity") {
        return Err(format!(
            "--agent is required in agent mode (claude|codex|antigravity), got '{agent}'"
        ));
    }
    if !matches!(surface, "terminal" | "chat") {
        return Err(format!(
            "invalid --surface '{surface}' (expected terminal or chat)"
        ));
    }
    if effort.is_some() && model.is_none() {
        return Err("--effort requires --model in agent mode".to_string());
    }
    if let Some(ef) = effort
        && !matches!(ef, "low" | "medium" | "high")
    {
        return Err(format!(
            "invalid --effort '{ef}' (expected low|medium|high)"
        ));
    }

    let bin = resolve_orca_bin();
    let orca_ver = verify_cli_floor(&bin, ORCA_FLOOR, ORCA_FLOOR_STR, "orca")?;

    let mut argv = vec![
        "agent".to_string(),
        "launch".to_string(),
        "--agent".to_string(),
        agent.to_string(),
        "--worktree".to_string(),
        worktree_sel.to_string(),
        "--surface".to_string(),
        surface.to_string(),
    ];
    if let Some(m) = model {
        argv.push("--model".to_string());
        argv.push(m.to_string());
    }
    if let Some(e) = effort {
        argv.push("--effort".to_string());
        argv.push(e.to_string());
    }
    if let Some(p) = prompt {
        argv.push("--prompt".to_string());
        argv.push(p.to_string());
    }
    argv.push("--json".to_string());

    let arg_refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let res = run_cmd(&bin, &arg_refs, None);
    if res.code != 0 {
        return Err(format!("orca agent launch exited with status {}", res.code));
    }
    let v: Value = serde_json::from_str(&res.stdout)
        .map_err(|_| "failed to parse orca agent launch JSON".to_string())?;
    if v.get("ok") != Some(&Value::Bool(true)) {
        return Err("orca agent launch returned ok=false".to_string());
    }
    let res_obj = v.get("result").unwrap_or(&Value::Null);
    let handle = res_obj
        .get("terminal")
        .and_then(|t| t.get("handle"))
        .and_then(Value::as_str)
        .or_else(|| res_obj.get("handle").and_then(Value::as_str))
        .or_else(|| res_obj.get("sessionId").and_then(Value::as_str))
        .or_else(|| res_obj.get("agentSessionId").and_then(Value::as_str))
        .unwrap_or("");
    if handle.is_empty() {
        return Err("orca agent launch response missing handle or session identifier".to_string());
    }

    Ok(json!({
        "schema": "loom-host-launch/v1",
        "host": "orca",
        "mode": "agent",
        "role": role,
        "agent": agent,
        "surface": surface,
        "handle": handle,
        "worktree": worktree_sel,
        "orcaVersion": orca_ver,
    }))
}

pub fn status_handle(handle: &str) -> Result<OrcaStatusOut, String> {
    if !valid_handle(handle) {
        return Err(format!("invalid terminal handle: '{handle}'"));
    }
    let bin = resolve_orca_bin();
    let res = run_cmd(
        &bin,
        &["terminal", "show", "--terminal", handle, "--json"],
        None,
    );
    if res.code == 1
        && let Ok(v) = serde_json::from_str::<Value>(&res.stdout)
        && is_stale_error(&v)
    {
        return Err("not_found".to_string());
    }
    if res.code != 0 {
        return Err(format!(
            "orca terminal show exited with status {}",
            res.code
        ));
    }
    let v: Value = serde_json::from_str(&res.stdout)
        .map_err(|_| "failed to parse orca terminal show JSON".to_string())?;
    let term = v
        .get("result")
        .and_then(|r| r.get("terminal"))
        .unwrap_or(&Value::Null);
    Ok(OrcaStatusOut {
        handle: jq_truthy_or_null(term.get("handle")),
        title: jq_truthy_or_null(term.get("title")),
        connected: match term.get("connected") {
            Some(c) if !c.is_null() => c.clone(),
            _ => Value::Null,
        },
        exit_cause: jq_truthy_or_null(term.get("exitCause").and_then(|e| e.get("kind"))),
        worktree_path: jq_truthy_or_null(term.get("worktreePath")),
    })
}

pub fn wait_handle(handle: &str, timeout_secs: u32) -> Result<Value, (i32, String)> {
    if !valid_handle(handle) {
        return Err((2, format!("invalid terminal handle: '{handle}'")));
    }
    if timeout_secs == 0 || timeout_secs > 3600 {
        return Err((1, format!("invalid timeout seconds: {timeout_secs}")));
    }
    let bin = resolve_orca_bin();
    let timeout_ms = (timeout_secs * 1000).to_string();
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
        let parsed = serde_json::from_str::<Value>(&res.stdout).unwrap_or_else(|_| json!({}));
        Ok(parsed)
    } else {
        Err((
            4,
            format!(
                "degraded: wait did not return (orca exit {}); not completion",
                res.code
            ),
        ))
    }
}

pub fn end_handle(handle: &str) -> Result<(), String> {
    if !valid_handle(handle) {
        return Err(format!("invalid terminal handle: '{handle}'"));
    }
    let bin = resolve_orca_bin();
    let close_res = run_cmd(
        &bin,
        &["terminal", "close", "--terminal", handle, "--tab", "--json"],
        None,
    );
    let close_json: Value = serde_json::from_str(&close_res.stdout)
        .map_err(|_| "failed to parse orca terminal close JSON".to_string())?;
    if close_res.code == 0 {
        let confirmed = close_json.get("ok") == Some(&Value::Bool(true))
            && close_json
                .get("result")
                .and_then(|r| r.get("close"))
                .and_then(|c| c.get("handle"))
                .and_then(Value::as_str)
                == Some(handle);
        if !confirmed {
            return Err(format!(
                "orca terminal close response did not confirm handle {handle}"
            ));
        }
    } else if close_res.code == 1 {
        if !is_stale_error(&close_json) {
            return Err("orca terminal close exited with status 1 but was not stale".to_string());
        }
    } else {
        return Err(format!(
            "orca terminal close exited with status {}",
            close_res.code
        ));
    }

    let show_res = run_cmd(
        &bin,
        &["terminal", "show", "--terminal", handle, "--json"],
        None,
    );
    let show_json: Value = serde_json::from_str(&show_res.stdout)
        .map_err(|_| "failed to parse orca terminal show JSON".to_string())?;
    if show_res.code == 1 && is_stale_error(&show_json) {
        return Ok(());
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
            return Ok(());
        }
    }
    Err("orca terminal show after close did not confirm terminal termination".to_string())
}

pub fn worktree_current(repo: Option<&Path>) -> Result<Value, String> {
    let bin = resolve_orca_bin();
    let res = run_cmd(&bin, &["worktree", "current", "--json"], repo);
    if res.code != 0 {
        return Err(format!(
            "orca worktree current exited with status {}",
            res.code
        ));
    }
    let v: Value = serde_json::from_str(&res.stdout)
        .map_err(|_| "failed to parse orca worktree current JSON".to_string())?;
    if v.get("ok") != Some(&Value::Bool(true)) {
        return Err("orca worktree current returned ok=false".to_string());
    }
    let wt = v
        .get("result")
        .and_then(|r| r.get("worktree"))
        .ok_or_else(|| "orca worktree current missing result.worktree".to_string())?;
    Ok(json!({
        "id": wt.get("id").cloned().unwrap_or(Value::Null),
        "identityKey": wt.get("identity").and_then(|i| i.get("key")).cloned().unwrap_or(Value::Null),
        "path": wt.get("path").cloned().unwrap_or(Value::Null),
        "branch": wt.get("branch").cloned().unwrap_or(Value::Null),
        "workspaceStatus": wt.get("workspaceStatus").cloned().unwrap_or(Value::Null),
        "comment": wt.get("comment").cloned().unwrap_or(Value::Null),
    }))
}

pub fn worktree_create(
    name: &str,
    branch: Option<&str>,
    base_branch: Option<&str>,
    repo_sel: Option<&str>,
    comment: Option<&str>,
    setup: &str,
) -> Result<Value, String> {
    if !valid_handle(name) {
        return Err(format!("invalid worktree name: '{name}'"));
    }
    if !matches!(setup, "run" | "skip" | "inherit") {
        return Err(format!(
            "invalid --setup '{setup}' (expected run|skip|inherit)"
        ));
    }
    if let Some(sel) = repo_sel
        && !valid_selector(sel)
    {
        return Err(format!("invalid --repo selector: '{sel}'"));
    }
    let bin = resolve_orca_bin();
    let _ver = verify_cli_floor(&bin, ORCA_FLOOR, ORCA_FLOOR_STR, "orca")?;

    let mut argv = vec![
        "worktree".to_string(),
        "create".to_string(),
        "--name".to_string(),
        name.to_string(),
        "--setup".to_string(),
        setup.to_string(),
    ];
    if let Some(b) = branch {
        argv.push("--branch".to_string());
        argv.push(b.to_string());
    }
    if let Some(bb) = base_branch {
        argv.push("--base-branch".to_string());
        argv.push(bb.to_string());
    }
    if let Some(rs) = repo_sel {
        argv.push("--repo".to_string());
        argv.push(rs.to_string());
    }
    if let Some(c) = comment {
        argv.push("--comment".to_string());
        argv.push(c.to_string());
    }
    argv.push("--json".to_string());

    let arg_refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let res = run_cmd(&bin, &arg_refs, None);
    if res.code != 0 {
        return Err(format!(
            "orca worktree create exited with status {}",
            res.code
        ));
    }
    let v: Value = serde_json::from_str(&res.stdout)
        .map_err(|_| "failed to parse orca worktree create JSON".to_string())?;
    if v.get("ok") != Some(&Value::Bool(true)) {
        return Err("orca worktree create returned ok=false".to_string());
    }
    let wt = v
        .get("result")
        .and_then(|r| r.get("worktree"))
        .ok_or_else(|| "orca worktree create missing result.worktree".to_string())?;
    let path = wt
        .get("path")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "orca worktree create returned empty path".to_string())?;
    Ok(json!({
        "schema": "loom-host-worktree/v1",
        "host": "orca",
        "name": name,
        "id": wt.get("id").cloned().unwrap_or(Value::Null),
        "path": path,
        "branch": wt.get("branch").cloned().unwrap_or(Value::Null),
    }))
}

pub fn worktree_set(
    worktree_sel: &str,
    comment: Option<&str>,
    workspace_status: Option<&str>,
    unread: Option<bool>,
) -> Result<Value, String> {
    if !valid_selector(worktree_sel) {
        return Err(format!("invalid --worktree selector: '{worktree_sel}'"));
    }
    if comment.is_none() && workspace_status.is_none() && unread.is_none() {
        return Err(
            "worktree-set requires at least one of --comment, --workspace-status, --unread, or --read"
                .to_string(),
        );
    }
    let bin = resolve_orca_bin();
    let mut argv = vec![
        "worktree".to_string(),
        "set".to_string(),
        "--worktree".to_string(),
        worktree_sel.to_string(),
    ];
    if let Some(c) = comment {
        argv.push("--comment".to_string());
        argv.push(c.to_string());
    }
    if let Some(ws) = workspace_status {
        argv.push("--workspace-status".to_string());
        argv.push(ws.to_string());
    }
    match unread {
        Some(true) => argv.push("--unread".to_string()),
        Some(false) => argv.push("--read".to_string()),
        None => {}
    }
    argv.push("--json".to_string());

    let arg_refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let res = run_cmd(&bin, &arg_refs, None);
    if res.code != 0 {
        return Err(format!("orca worktree set exited with status {}", res.code));
    }
    let v: Value = serde_json::from_str(&res.stdout)
        .map_err(|_| "failed to parse orca worktree set JSON".to_string())?;
    if v.get("ok") != Some(&Value::Bool(true)) {
        return Err("orca worktree set returned ok=false".to_string());
    }
    Ok(json!({
        "ok": true,
        "worktree": worktree_sel,
        "comment": comment,
        "workspaceStatus": workspace_status,
        "unread": unread,
    }))
}

pub fn worktree_rm(worktree_sel: &str, force: bool, delete_branch: bool) -> Result<Value, String> {
    if !valid_selector(worktree_sel) {
        return Err(format!("invalid --worktree selector: '{worktree_sel}'"));
    }
    if matches!(worktree_sel, "current" | "active") {
        return Err(format!(
            "refusing worktree-rm with relative selector '{worktree_sel}'; pass an explicit path or id selector"
        ));
    }
    let bin = resolve_orca_bin();
    let mut argv = vec![
        "worktree".to_string(),
        "rm".to_string(),
        "--worktree".to_string(),
        worktree_sel.to_string(),
    ];
    if force {
        argv.push("--force".to_string());
    }
    if delete_branch {
        argv.push("--delete-branch".to_string());
    }
    argv.push("--json".to_string());

    let arg_refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    let res = run_cmd(&bin, &arg_refs, None);
    if res.code != 0 {
        return Err(format!("orca worktree rm exited with status {}", res.code));
    }
    let v: Value = serde_json::from_str(&res.stdout)
        .map_err(|_| "failed to parse orca worktree rm JSON".to_string())?;
    if v.get("ok") != Some(&Value::Bool(true)) {
        return Err("orca worktree rm returned ok=false".to_string());
    }
    Ok(json!({
        "ok": true,
        "worktree": worktree_sel,
        "result": v.get("result").cloned().unwrap_or(Value::Null),
    }))
}

fn cmd_launch(rest: &[String]) -> i32 {
    let mut role = String::new();
    let mut worktree = String::new();
    let mut mode = "terminal".to_string();
    let mut title = String::new();
    let mut command = String::new();
    let mut env_pairs: Vec<(String, String)> = Vec::new();
    let mut agent = String::new();
    let mut model: Option<String> = None;
    let mut effort: Option<String> = None;
    let mut prompt: Option<String> = None;
    let mut surface = "terminal".to_string();

    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i].as_str();
        let mut need_val = |flag: &str| -> Result<String, i32> {
            if i + 1 >= rest.len() {
                eprintln!("loom-host-orca: {flag} requires a value");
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
            "--worktree" => match need_val("--worktree") {
                Ok(v) => worktree = v,
                Err(c) => return c,
            },
            "--mode" => match need_val("--mode") {
                Ok(v) => mode = v,
                Err(c) => return c,
            },
            "--title" => match need_val("--title") {
                Ok(v) => title = v,
                Err(c) => return c,
            },
            "--command" => match need_val("--command") {
                Ok(v) => command = v,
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
            "--agent" => match need_val("--agent") {
                Ok(v) => agent = v,
                Err(c) => return c,
            },
            "--model" => match need_val("--model") {
                Ok(v) => model = Some(v),
                Err(c) => return c,
            },
            "--effort" => match need_val("--effort") {
                Ok(v) => effort = Some(v),
                Err(c) => return c,
            },
            "--prompt" => match need_val("--prompt") {
                Ok(v) => prompt = Some(v),
                Err(c) => return c,
            },
            "--surface" => match need_val("--surface") {
                Ok(v) => surface = v,
                Err(c) => return c,
            },
            other => return fail(&format!("unknown launch option: '{other}'")),
        }
        i += 1;
    }

    let out = match mode.as_str() {
        "terminal" => {
            let env_refs: Vec<(&str, &str)> = env_pairs
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            launch_terminal(&worktree, &role, &title, &command, &env_refs)
        }
        "agent" => launch_agent(
            &worktree,
            &role,
            &agent,
            model.as_deref(),
            effort.as_deref(),
            prompt.as_deref(),
            &surface,
        ),
        other => Err(format!(
            "invalid --mode '{other}' (expected terminal or agent)"
        )),
    };
    match out {
        Ok(val) => {
            println!("{}", serde_json::to_string(&val).expect("serialize launch"));
            0
        }
        Err(msg) => fail(&msg),
    }
}

fn cmd_worktree_create(rest: &[String]) -> i32 {
    let mut name = String::new();
    let mut branch: Option<String> = None;
    let mut base_branch: Option<String> = None;
    let mut repo_sel: Option<String> = None;
    let mut comment: Option<String> = None;
    let mut setup = "inherit".to_string();

    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i].as_str();
        let mut need_val = |flag: &str| -> Result<String, i32> {
            if i + 1 >= rest.len() {
                eprintln!("loom-host-orca: {flag} requires a value");
                return Err(2);
            }
            i += 1;
            Ok(rest[i].clone())
        };
        match arg {
            "--name" => match need_val("--name") {
                Ok(v) => name = v,
                Err(c) => return c,
            },
            "--branch" => match need_val("--branch") {
                Ok(v) => branch = Some(v),
                Err(c) => return c,
            },
            "--base-branch" => match need_val("--base-branch") {
                Ok(v) => base_branch = Some(v),
                Err(c) => return c,
            },
            "--repo" => match need_val("--repo") {
                Ok(v) => repo_sel = Some(v),
                Err(c) => return c,
            },
            "--comment" => match need_val("--comment") {
                Ok(v) => comment = Some(v),
                Err(c) => return c,
            },
            "--setup" => match need_val("--setup") {
                Ok(v) => setup = v,
                Err(c) => return c,
            },
            other => return fail(&format!("unknown worktree-create option: '{other}'")),
        }
        i += 1;
    }

    match worktree_create(
        &name,
        branch.as_deref(),
        base_branch.as_deref(),
        repo_sel.as_deref(),
        comment.as_deref(),
        &setup,
    ) {
        Ok(val) => {
            println!(
                "{}",
                serde_json::to_string(&val).expect("serialize worktree create")
            );
            0
        }
        Err(msg) => fail(&msg),
    }
}

fn cmd_worktree_set(rest: &[String]) -> i32 {
    let mut worktree = String::new();
    let mut comment: Option<String> = None;
    let mut workspace_status: Option<String> = None;
    let mut unread: Option<bool> = None;

    let mut i = 0;
    while i < rest.len() {
        let arg = rest[i].as_str();
        match arg {
            "--worktree" => {
                if i + 1 >= rest.len() {
                    return fail("--worktree requires a value");
                }
                i += 1;
                worktree = rest[i].clone();
            }
            "--comment" => {
                if i + 1 >= rest.len() {
                    return fail("--comment requires a value");
                }
                i += 1;
                comment = Some(rest[i].clone());
            }
            "--workspace-status" => {
                if i + 1 >= rest.len() {
                    return fail("--workspace-status requires a value");
                }
                i += 1;
                workspace_status = Some(rest[i].clone());
            }
            "--unread" => unread = Some(true),
            "--read" => unread = Some(false),
            other => return fail(&format!("unknown worktree-set option: '{other}'")),
        }
        i += 1;
    }

    match worktree_set(
        &worktree,
        comment.as_deref(),
        workspace_status.as_deref(),
        unread,
    ) {
        Ok(val) => {
            println!(
                "{}",
                serde_json::to_string(&val).expect("serialize worktree set")
            );
            0
        }
        Err(msg) => fail(&msg),
    }
}

fn cmd_worktree_rm(rest: &[String]) -> i32 {
    let mut worktree = String::new();
    let mut force = false;
    let mut delete_branch = false;

    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--worktree" => {
                if i + 1 >= rest.len() {
                    return fail("--worktree requires a value");
                }
                i += 1;
                worktree = rest[i].clone();
            }
            "--force" => force = true,
            "--delete-branch" => delete_branch = true,
            other => return fail(&format!("unknown worktree-rm option: '{other}'")),
        }
        i += 1;
    }

    match worktree_rm(&worktree, force, delete_branch) {
        Ok(val) => {
            println!(
                "{}",
                serde_json::to_string(&val).expect("serialize worktree rm")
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
    let cmd = args[0].as_str();
    let rest = &args[1..];
    let bin = resolve_orca_bin();

    match cmd {
        "launch" => cmd_launch(rest),
        "status" => {
            if rest.len() != 1 {
                return usage();
            }
            let handle = &rest[0];
            match status_handle(handle) {
                Ok(val) => {
                    println!(
                        "{}",
                        serde_json::to_string(&val).expect("serialize OrcaStatusOut")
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
            match wait_handle(handle, timeout) {
                Ok(_) => {
                    println!("returned: read the committed artifact");
                    0
                }
                Err((4, msg)) => {
                    println!("{msg}");
                    4
                }
                Err((code, msg)) => {
                    eprintln!("loom-host-orca: {msg}");
                    code
                }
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
            match end_handle(handle) {
                Ok(()) => 0,
                Err(msg) => fail(&msg),
            }
        }
        "worktree-current" => {
            let mut repo: Option<std::path::PathBuf> = None;
            let mut i = 0;
            while i < rest.len() {
                if rest[i] == "--repo" {
                    if i + 1 >= rest.len() {
                        return fail("--repo requires a path");
                    }
                    let p = std::path::PathBuf::from(&rest[i + 1]);
                    if !p.is_dir() {
                        return fail(&format!("--repo is not a directory: {}", p.display()));
                    }
                    repo = Some(p);
                    i += 2;
                } else {
                    return usage();
                }
            }
            match worktree_current(repo.as_deref()) {
                Ok(val) => {
                    println!(
                        "{}",
                        serde_json::to_string(&val).expect("serialize worktree current")
                    );
                    0
                }
                Err(msg) => fail(&msg),
            }
        }
        "worktree-create" => cmd_worktree_create(rest),
        "worktree-set" => cmd_worktree_set(rest),
        "worktree-rm" => cmd_worktree_rm(rest),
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

    #[test]
    fn authoring_role_validation_refuses_evaluators() {
        assert!(validate_authoring_role("developer").is_ok());
        assert!(validate_authoring_role("planner").is_ok());
        assert!(validate_authoring_role("researcher").is_ok());
        let err = validate_authoring_role("code-evaluator").unwrap_err();
        assert!(err.contains("forbidden: evaluator role"));
        let err2 = validate_authoring_role("plan-evaluator").unwrap_err();
        assert!(err2.contains("forbidden: evaluator role"));
    }
}
