use serde_json::{Map, Value, json};
use std::env;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::util::{CmdResult, run_git_raw};

unsafe extern "C" {
    fn isatty(fd: i32) -> i32;
}

const USAGE_TEXT: &str = "\
usage:
  loom-decide skeleton-doc <abs-markdown-path>
  loom-decide skeleton-diff <abs-repo-root> [base-ref]
  loom-decide secret-status [--service <name>] [--account <name>] [--config <abs-path>]
  loom-decide secret-set [--service <name>] [--account <name>] [--stdin | --tty | --gui] [--config <abs-path>]
  loom-decide eval-audit (--plan <abs-path> --diff <abs-path> | --state <abs-path>) [--config <abs-path>] [--require]
  loom-decide loop-health --attempts <abs-jsonl-path> [--config <abs-path>] [--require]
  loom-decide route-role --role <role> --state <abs-path> [--author-client <claude|codex|antigravity>] [--config <abs-path>] [--require]\n";

const KEPT_HEADING_PREFIXES: &[&str] = &[
    "## acceptance criteria",
    "## files to touch",
    "## steps",
    "## verification",
    "## decision",
    "## consequences",
    "## rubric",
    "## findings",
    "## verdict",
    "## scope",
    "## gates",
    "## non-goals",
];

#[derive(Debug, Clone)]
struct Config {
    enabled: String,
    url: String,
    api_key: String,
    keychain_service: String,
    keychain_account: String,
    model: String,
    max_bytes: String,
    curl_bin: String,
    security_bin: String,
    osascript_bin: String,
    powershell_bin: String,
    secret_tool_bin: String,
    os_raw: String,
}

impl Config {
    fn from_env() -> Self {
        let env_nonempty = |k: &str| env::var(k).ok().filter(|v| !v.is_empty());
        let enabled = env_nonempty("LOOM_SYSTEMONE_ENABLED").unwrap_or_else(|| "0".to_string());
        let url = env_nonempty("LOOM_SYSTEMONE_URL")
            .unwrap_or_else(|| "https://api.typesafe.ai/v1/systemone".to_string());
        let api_key = env_nonempty("LOOM_SYSTEMONE_API_KEY")
            .or_else(|| env_nonempty("TYPESAFE_API_KEY"))
            .unwrap_or_default();
        let keychain_service = env_nonempty("LOOM_SYSTEMONE_KEYCHAIN_SERVICE")
            .unwrap_or_else(|| "loom-systemone".to_string());
        let keychain_account = env_nonempty("LOOM_SYSTEMONE_KEYCHAIN_ACCOUNT")
            .unwrap_or_else(|| "typesafe".to_string());
        let model =
            env_nonempty("LOOM_SYSTEMONE_MODEL").unwrap_or_else(|| "jev-latest".to_string());
        let max_bytes =
            env_nonempty("LOOM_SYSTEMONE_MAX_BYTES").unwrap_or_else(|| "24576".to_string());

        let os_raw = env_nonempty("LOOM_DECIDE_OS_OVERRIDE").unwrap_or_else(|| {
            Command::new("uname")
                .arg("-s")
                .stdin(Stdio::null())
                .output()
                .ok()
                .map(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .trim_end_matches(['\r', '\n'])
                        .to_string()
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "unknown".to_string())
        });

        Self {
            enabled,
            url,
            api_key,
            keychain_service,
            keychain_account,
            model,
            max_bytes,
            curl_bin: env_nonempty("LOOM_DECIDE_CURL_BIN").unwrap_or_else(|| "curl".to_string()),
            security_bin: env_nonempty("LOOM_DECIDE_SECURITY_BIN")
                .unwrap_or_else(|| "security".to_string()),
            osascript_bin: env_nonempty("LOOM_DECIDE_OSASCRIPT_BIN")
                .unwrap_or_else(|| "osascript".to_string()),
            powershell_bin: env_nonempty("LOOM_DECIDE_POWERSHELL_BIN")
                .unwrap_or_else(|| "powershell.exe".to_string()),
            secret_tool_bin: env_nonempty("LOOM_DECIDE_SECRET_TOOL_BIN")
                .unwrap_or_else(|| "secret-tool".to_string()),
            os_raw,
        }
    }

    fn load_config_file(&mut self, cfg_path: &str) -> Result<(), (i32, String)> {
        let p = require_abs_file(cfg_path, "config file").map_err(|e| (2, e))?;
        let raw = fs::read_to_string(&p)
            .map_err(|_| (2, format!("invalid JSON in config file: {cfg_path}")))?;
        let val: Value = serde_json::from_str(&raw)
            .map_err(|_| (2, format!("invalid JSON in config file: {cfg_path}")))?;
        let obj = val
            .as_object()
            .ok_or_else(|| (2, format!("invalid JSON in config file: {cfg_path}")))?;

        let schema = match obj.get("schema") {
            None | Some(Value::Null) | Some(Value::Bool(false)) => String::new(),
            Some(Value::String(s)) => s.clone(),
            Some(_) => return Err((2, format!("invalid JSON in config file: {cfg_path}"))),
        };
        if schema != "loom-systemone-config/v1" {
            return Err((
                2,
                format!("unsupported config schema '{schema}' (expected loom-systemone-config/v1)"),
            ));
        }

        let jq_tostring = |field: &str| -> Result<String, (i32, String)> {
            match obj.get(field) {
                None => Ok(String::new()),
                Some(Value::Null) => Ok("null".to_string()),
                Some(Value::Bool(b)) => Ok(b.to_string()),
                Some(Value::Number(n)) => Ok(n.to_string()),
                Some(Value::String(s)) => Ok(s.clone()),
                Some(_) => Err((2, format!("malformed {field} in config"))),
            }
        };
        let jq_opt_str = |field: &str| -> Result<String, (i32, String)> {
            match obj.get(field) {
                None | Some(Value::Null) | Some(Value::Bool(false)) => Ok(String::new()),
                Some(Value::String(s)) => Ok(s.clone()),
                Some(Value::Number(n)) => Ok(n.to_string()),
                Some(Value::Bool(true)) => Ok("true".to_string()),
                Some(_) => Err((2, format!("malformed {field} in config"))),
            }
        };

        let file_enabled = jq_tostring("enabled")?;
        let file_url = jq_opt_str("url")?;
        let file_model = jq_opt_str("model")?;
        let file_max_bytes = jq_tostring("max_bytes")?;
        let file_kc_service = jq_opt_str("keychain_service")?;
        let file_kc_account = jq_opt_str("keychain_account")?;

        if env::var_os("LOOM_SYSTEMONE_ENABLED").is_none() && !file_enabled.is_empty() {
            self.enabled = file_enabled;
        }
        if env::var_os("LOOM_SYSTEMONE_URL").is_none() && !file_url.is_empty() {
            self.url = file_url;
        }
        if env::var_os("LOOM_SYSTEMONE_MODEL").is_none() && !file_model.is_empty() {
            self.model = file_model;
        }
        if env::var_os("LOOM_SYSTEMONE_MAX_BYTES").is_none() && !file_max_bytes.is_empty() {
            self.max_bytes = file_max_bytes;
        }
        if env::var_os("LOOM_SYSTEMONE_KEYCHAIN_SERVICE").is_none() && !file_kc_service.is_empty() {
            self.keychain_service = file_kc_service;
        }
        if env::var_os("LOOM_SYSTEMONE_KEYCHAIN_ACCOUNT").is_none() && !file_kc_account.is_empty() {
            self.keychain_account = file_kc_account;
        }
        Ok(())
    }

    fn is_enabled(&self) -> Result<bool, String> {
        match self.enabled.as_str() {
            "1" | "true" | "TRUE" | "yes" | "YES" => Ok(true),
            "0" | "false" | "FALSE" | "no" | "NO" | "" => Ok(false),
            other => Err(format!("invalid LOOM_SYSTEMONE_ENABLED value: {other}")),
        }
    }

    fn detect_os_family(&self) -> &'static str {
        let s = self.os_raw.as_str();
        if s.starts_with("Darwin") || s == "macos" {
            "macos"
        } else if s.starts_with("MINGW")
            || s.starts_with("MSYS")
            || s.starts_with("CYGWIN")
            || s == "Windows_NT"
            || s == "windows"
        {
            "windows"
        } else if s.starts_with("Linux") || s == "linux" {
            "linux"
        } else {
            "unknown"
        }
    }

    fn os_backend_name(&self) -> &'static str {
        match self.detect_os_family() {
            "macos" => "macos-keychain",
            "windows" => "windows-dpapi-vault",
            "linux" => "linux-secret-service",
            _ => "unsupported",
        }
    }

    fn lookup_os_secret(&self, service: &str, account: &str) -> Option<String> {
        let trim_secret = |bytes: &[u8]| -> String {
            String::from_utf8_lossy(bytes)
                .trim_end_matches(['\r', '\n'])
                .to_string()
        };
        let os_fam = self.detect_os_family();
        let found = match os_fam {
            "macos" => {
                if !command_exists(&self.security_bin) {
                    String::new()
                } else {
                    let first = Command::new(&self.security_bin)
                        .args(["find-generic-password", "-s", service, "-a", account, "-w"])
                        .stdin(Stdio::null())
                        .stderr(Stdio::null())
                        .output();
                    let first_val = first
                        .ok()
                        .filter(|o| o.status.success())
                        .map(|o| trim_secret(&o.stdout))
                        .unwrap_or_default();
                    if !first_val.is_empty() {
                        first_val
                    } else {
                        Command::new(&self.security_bin)
                            .args(["find-generic-password", "-s", service, "-w"])
                            .stdin(Stdio::null())
                            .stderr(Stdio::null())
                            .output()
                            .ok()
                            .filter(|o| o.status.success())
                            .map(|o| trim_secret(&o.stdout))
                            .unwrap_or_default()
                    }
                }
            }
            "windows" => {
                if !command_exists(&self.powershell_bin) {
                    String::new()
                } else {
                    let script = format!(
                        "\n                $p = Join-Path $env:APPDATA ('loom\\secrets\\' + '{service}' + '_' + '{account}' + '.dpapi');\n                if (Test-Path $p) {{\n                    $sec = Get-Content -Path $p -Raw | ConvertTo-SecureString;\n                    $bstr = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($sec);\n                    try {{ [Runtime.InteropServices.Marshal]::PtrToStringAuto($bstr) }} finally {{ [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($bstr) }}\n                }}\n            "
                    );
                    Command::new(&self.powershell_bin)
                        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                        .stdin(Stdio::null())
                        .stderr(Stdio::null())
                        .output()
                        .ok()
                        .filter(|o| o.status.success())
                        .map(|o| String::from_utf8_lossy(&o.stdout).replace(['\r', '\n'], ""))
                        .unwrap_or_default()
                }
            }
            "linux" => {
                if !command_exists(&self.secret_tool_bin) {
                    String::new()
                } else {
                    Command::new(&self.secret_tool_bin)
                        .args(["lookup", "service", service, "account", account])
                        .stdin(Stdio::null())
                        .stderr(Stdio::null())
                        .output()
                        .ok()
                        .filter(|o| o.status.success())
                        .map(|o| trim_secret(&o.stdout))
                        .unwrap_or_default()
                }
            }
            _ => String::new(),
        };
        if found.is_empty() { None } else { Some(found) }
    }

    fn resolve_keychain_api_key(&mut self) {
        if !self.api_key.is_empty() {
            return;
        }
        if let Some(resolved) =
            self.lookup_os_secret(&self.keychain_service, &self.keychain_account)
        {
            self.api_key = resolved;
        }
    }
}

fn command_exists(bin: &str) -> bool {
    if bin.is_empty() {
        return false;
    }
    if bin.contains('/') {
        return fs::metadata(bin).is_ok_and(|m| m.is_file());
    }
    let Some(path_os) = env::var_os("PATH") else {
        return false;
    };
    env::split_paths(&path_os).any(|dir| {
        let cand = dir.join(bin);
        fs::metadata(&cand).is_ok_and(|m| m.is_file())
    })
}

fn require_abs_file(path: &str, label: &str) -> Result<PathBuf, String> {
    if !path.starts_with('/') {
        return Err(format!("{label} must be an absolute path: {path}"));
    }
    let p = PathBuf::from(path);
    if !fs::metadata(&p).is_ok_and(|m| m.is_file()) {
        return Err(format!("{label} is not a regular file: {path}"));
    }
    if fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(format!("{label} must not be a symlink: {path}"));
    }
    Ok(p)
}

fn require_abs_dir(path: &str, label: &str) -> Result<PathBuf, String> {
    if !path.starts_with('/') {
        return Err(format!("{label} must be an absolute path: {path}"));
    }
    let p = PathBuf::from(path);
    if !fs::metadata(&p).is_ok_and(|m| m.is_dir()) {
        return Err(format!("{label} is not a directory: {path}"));
    }
    if fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(format!("{label} must not be a symlink: {path}"));
    }
    Ok(p)
}

/// Strip narrative prose while preserving YAML frontmatter and high-signal markdown sections.
pub fn skeleton_doc_text(content: &str) -> String {
    let mut out = String::new();
    let mut in_fm = false;
    let mut keep = false;
    let mut last_blank = false;

    for (idx, line) in content.split('\n').enumerate() {
        // Ignore a single trailing empty slice generated by a final '\n'.
        if line.is_empty() && content.ends_with('\n') && idx == content.matches('\n').count() {
            break;
        }
        let nr = idx + 1;
        if nr == 1 && line == "---" {
            in_fm = true;
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if in_fm {
            out.push_str(line);
            out.push('\n');
            if line == "---" {
                in_fm = false;
            }
            continue;
        }
        if line.starts_with("# ") {
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if line.starts_with("## ") {
            let lower = line.to_ascii_lowercase();
            if KEPT_HEADING_PREFIXES
                .iter()
                .any(|prefix| lower.starts_with(prefix))
            {
                keep = true;
                out.push_str(line);
                out.push('\n');
            } else {
                keep = false;
            }
            continue;
        }
        if keep {
            if line.chars().all(|c| c.is_whitespace()) {
                if !last_blank {
                    out.push('\n');
                    last_blank = true;
                }
            } else {
                out.push_str(line);
                out.push('\n');
                last_blank = false;
            }
        }
    }
    out
}

fn fail_res(msg: impl Into<String>) -> CmdResult {
    CmdResult {
        code: 2,
        stdout: String::new(),
        stderr: format!("loom-decide: {}\n", msg.into()),
    }
}

fn usage_res() -> CmdResult {
    CmdResult {
        code: 1,
        stdout: String::new(),
        stderr: USAGE_TEXT.to_string(),
    }
}

fn cmd_skeleton_doc(args: &[String]) -> CmdResult {
    if args.len() != 1 {
        return usage_res();
    }
    let path = match require_abs_file(&args[0], "markdown file") {
        Ok(p) => p,
        Err(e) => return fail_res(e),
    };
    match fs::read_to_string(&path) {
        Ok(text) => CmdResult {
            code: 0,
            stdout: skeleton_doc_text(&text),
            stderr: String::new(),
        },
        Err(_) => fail_res(format!("cannot read markdown file: {}", args[0])),
    }
}

fn cmd_skeleton_diff(args: &[String]) -> CmdResult {
    if args.is_empty() || args.len() > 2 {
        return usage_res();
    }
    let repo = match require_abs_dir(&args[0], "repo root") {
        Ok(p) => p,
        Err(e) => return fail_res(e),
    };
    let base_ref = if args.len() == 2 {
        args[1].as_str()
    } else {
        "HEAD"
    };

    let (inside_code, _, _) = run_git_raw(&repo, &["rev-parse", "--is-inside-work-tree"]);
    if inside_code != 0 {
        return fail_res(format!("not a git repository: {}", args[0]));
    }

    let (stat_code, stat_bytes, _) = run_git_raw(
        &repo,
        &[
            "diff",
            "--stat",
            base_ref,
            "--",
            ".",
            ":(exclude).docs/evaluations",
        ],
    );
    let stat_out = if stat_code == 0 {
        stat_bytes
    } else {
        let (fb_code, fb_bytes, _) = run_git_raw(&repo, &["diff", "--stat"]);
        if fb_code != 0 {
            return fail_res(format!("git diff --stat failed in {}", args[0]));
        }
        fb_bytes
    };

    let (u0_code, u0_bytes, _) = run_git_raw(
        &repo,
        &[
            "diff",
            "-U0",
            base_ref,
            "--",
            ".",
            ":(exclude).docs/evaluations",
        ],
    );
    let u0_out = if u0_code == 0 {
        u0_bytes
    } else {
        let (fb_code, fb_bytes, _) = run_git_raw(&repo, &["diff", "-U0"]);
        if fb_code != 0 {
            return fail_res(format!("git diff -U0 failed in {}", args[0]));
        }
        fb_bytes
    };

    let mut stdout = format!("### git diff --stat ({base_ref})\n");
    stdout.push_str(&String::from_utf8_lossy(&stat_out));
    stdout.push_str(&format!("\n### git diff -U0 ({base_ref})\n"));
    stdout.push_str(&String::from_utf8_lossy(&u0_out));
    CmdResult {
        code: 0,
        stdout,
        stderr: String::new(),
    }
}

fn handle_disabled_or_validate_cfg(
    cfg: &mut Config,
    gate: &str,
    require_flag: bool,
) -> Result<(), CmdResult> {
    let enabled = match cfg.is_enabled() {
        Ok(b) => b,
        Err(e) => return Err(fail_res(e)),
    };
    if !enabled {
        if require_flag {
            let rec = json!({
                "schema": "loom-decision/v1",
                "gate": gate,
                "status": "fail",
                "reason": "systemone_disabled_but_required",
            });
            return Err(CmdResult {
                code: 2,
                stdout: format!("{rec}\n"),
                stderr: format!(
                    "loom-decide: gate '{gate}' requires SystemOne but LOOM_SYSTEMONE_ENABLED is disabled\n"
                ),
            });
        }
        let rec = json!({
            "schema": "loom-decision/v1",
            "gate": gate,
            "status": "skipped",
            "reason": "systemone_disabled",
        });
        return Err(CmdResult {
            code: 0,
            stdout: format!("{rec}\n"),
            stderr: String::new(),
        });
    }

    if cfg.max_bytes.is_empty() || !cfg.max_bytes.bytes().all(|b| b.is_ascii_digit()) {
        return Err(fail_res(format!(
            "LOOM_SYSTEMONE_MAX_BYTES must be a positive integer: {}",
            cfg.max_bytes
        )));
    }
    let max_bytes: usize = cfg.max_bytes.parse().unwrap_or(0);
    if max_bytes == 0 {
        return Err(fail_res("LOOM_SYSTEMONE_MAX_BYTES must be > 0"));
    }

    cfg.resolve_keychain_api_key();

    if cfg.url.starts_with("https://api.typesafe.ai/") {
        if cfg.api_key.is_empty() {
            return Err(fail_res(format!(
                "LOOM_SYSTEMONE_API_KEY (or macOS Keychain service '{}') is required when targeting {}",
                cfg.keychain_service, cfg.url
            )));
        }
    } else if !cfg.url.starts_with("http://") && !cfg.url.starts_with("https://") {
        return Err(fail_res(format!(
            "LOOM_SYSTEMONE_URL must be an http:// or https:// URL: {}",
            cfg.url
        )));
    }

    Ok(())
}

fn call_systemone(cfg: &Config, payload: &Value, long_ctx: bool) -> Result<Value, CmdResult> {
    let payload_str =
        serde_json::to_string(payload).map_err(|_| fail_res("failed to encode request payload"))?;

    let mut cmd = Command::new(&cfg.curl_bin);
    cmd.args([
        "-sS",
        "-X",
        "POST",
        &cfg.url,
        "-H",
        "Content-Type: application/json",
    ]);
    if !cfg.api_key.is_empty() {
        cmd.arg("-H")
            .arg(format!("Authorization: Bearer {}", cfg.api_key));
    }
    if long_ctx {
        cmd.args(["-H", "TypeSafe-Danger-Zone-Long-Context: true"]);
    }
    cmd.arg("-d").arg(&payload_str);
    cmd.stdin(Stdio::null()).stderr(Stdio::null());

    let out = cmd
        .output()
        .map_err(|_| fail_res(format!("SystemOne HTTP request failed ({})", cfg.url)))?;
    if !out.status.success() {
        return Err(fail_res(format!(
            "SystemOne HTTP request failed ({})",
            cfg.url
        )));
    }
    let response_str = String::from_utf8_lossy(&out.stdout);
    if response_str.trim().is_empty() {
        return Err(fail_res(format!(
            "empty response from SystemOne endpoint ({})",
            cfg.url
        )));
    }
    let mut parsed: Value = serde_json::from_str(&response_str).map_err(|_| {
        fail_res("invalid SystemOne response (missing .results or .answers object)")
    })?;
    let obj = parsed.as_object_mut().ok_or_else(|| {
        fail_res("invalid SystemOne response (missing .results or .answers object)")
    })?;

    let results_val = if let Some(r) = obj.get("results").filter(|v| v.is_object()) {
        r.clone()
    } else if let Some(a) = obj.get("answers").filter(|v| v.is_object()) {
        a.clone()
    } else {
        return Err(fail_res(
            "invalid SystemOne response (missing .results or .answers object)",
        ));
    };
    Ok(results_val)
}

fn cmd_eval_audit(args: &[String]) -> CmdResult {
    let mut plan_path = String::new();
    let mut diff_path = String::new();
    let mut state_path = String::new();
    let mut cfg_path = String::new();
    let mut require_flag = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--plan" => {
                if i + 1 >= args.len() {
                    return usage_res();
                }
                plan_path = args[i + 1].clone();
                i += 2;
            }
            "--diff" => {
                if i + 1 >= args.len() {
                    return usage_res();
                }
                diff_path = args[i + 1].clone();
                i += 2;
            }
            "--state" => {
                if i + 1 >= args.len() {
                    return usage_res();
                }
                state_path = args[i + 1].clone();
                i += 2;
            }
            "--config" => {
                if i + 1 >= args.len() {
                    return usage_res();
                }
                cfg_path = args[i + 1].clone();
                i += 2;
            }
            "--require" => {
                require_flag = true;
                i += 1;
            }
            _ => return usage_res(),
        }
    }

    if !state_path.is_empty() {
        if !plan_path.is_empty() || !diff_path.is_empty() {
            return usage_res();
        }
        if let Err(e) = require_abs_file(&state_path, "state file") {
            return fail_res(e);
        }
    } else {
        if plan_path.is_empty() || diff_path.is_empty() {
            return usage_res();
        }
        if let Err(e) = require_abs_file(&plan_path, "plan file") {
            return fail_res(e);
        }
        if let Err(e) = require_abs_file(&diff_path, "diff file") {
            return fail_res(e);
        }
    }

    let mut cfg = Config::from_env();
    if !cfg_path.is_empty()
        && let Err((_, msg)) = cfg.load_config_file(&cfg_path)
    {
        return fail_res(msg);
    }
    if let Err(res) = handle_disabled_or_validate_cfg(&mut cfg, "eval-audit", require_flag) {
        return res;
    }

    let max_bytes: usize = cfg.max_bytes.parse().unwrap_or(24576);
    let (mut raw_state, plan_text, diff_text) = if !state_path.is_empty() {
        let Ok(st) = fs::read_to_string(&state_path) else {
            return fail_res(format!("cannot read state file: {state_path}"));
        };
        (st, None, None)
    } else {
        let Ok(pt) = fs::read_to_string(&plan_path) else {
            return fail_res(format!("cannot read plan file: {plan_path}"));
        };
        let Ok(dt) = fs::read_to_string(&diff_path) else {
            return fail_res(format!("cannot read diff file: {diff_path}"));
        };
        let combined = format!(
            "=== PLAN ===\n{}\n\n=== DIFF ===\n{}\n",
            pt.trim_end_matches('\n'),
            dt.trim_end_matches('\n')
        );
        (combined, Some(pt), Some(dt))
    };

    let mut compressed = false;
    let mut long_ctx = false;
    if raw_state.len() > max_bytes {
        compressed = true;
        if let (Some(pt), Some(dt)) = (plan_text.as_deref(), diff_text.as_deref()) {
            let skel = skeleton_doc_text(pt);
            raw_state = format!(
                "=== PLAN SKELETON ===\n{}\n\n=== DIFF ===\n{}\n",
                skel.trim_end_matches('\n'),
                dt.trim_end_matches('\n')
            );
        } else {
            raw_state = skeleton_doc_text(&raw_state);
        }
        if raw_state.len() > max_bytes {
            long_ctx = true;
        }
    }

    let payload = json!({
        "model": cfg.model,
        "state": raw_state,
        "questions": {
            "scope_creep": {
                "type": "noul",
                "instructions": "Did the changes introduce unrequested features, files, or abstractions outside the approved slice plan?",
                "criteria": {
                    "true": "Modifies unrequested files or adds out-of-scope features",
                    "false": "Stays strictly within the approved slice plan scope"
                }
            },
            "unproven_acceptance_criteria": {
                "type": "noul",
                "instructions": "Are any acceptance criteria from the plan lacking concrete test or gate evidence in the diff?",
                "criteria": {
                    "true": "One or more acceptance criteria lack test or gate proof",
                    "false": "Every acceptance criterion is proven by tests or gate checks"
                }
            },
            "defect_severity": {
                "type": "score",
                "instructions": "Rate the severity of concrete bugs, security flaws, or regressions introduced by this diff.",
                "criteria": [
                    "0: No defects; implementation matches plan and passes gates cleanly",
                    "1: Minor nit or non-blocking style question",
                    "2: Concrete bug, missing edge-case check, or partial acceptance criterion",
                    "3: Critical defect, safety violation, or broken contract"
                ]
            }
        }
    });

    let results = match call_systemone(&cfg, &payload, long_ctx) {
        Ok(r) => r,
        Err(res) => return res,
    };

    let num_at = |k1: &str, k2: &str| -> Option<f64> { results.get(k1)?.get(k2)?.as_f64() };
    let val_at = |k1: &str, k2: &str| -> Option<&Value> {
        results.get(k1)?.get(k2).filter(|v| v.is_number())
    };
    let (Some(sc), Some(uac), Some(sev), Some(conf)) = (
        num_at("scope_creep", "noul"),
        num_at("unproven_acceptance_criteria", "noul"),
        num_at("defect_severity", "score"),
        num_at("defect_severity", "confidence"),
    ) else {
        return fail_res("malformed eval-audit metrics in SystemOne response");
    };

    let mut reasons: Vec<&'static str> = Vec::new();
    if sc >= 0.70 {
        reasons.push("scope_creep_exceeded");
    }
    if uac >= 0.70 {
        reasons.push("unproven_acceptance_criteria_exceeded");
    }
    if sev >= 2.0 {
        reasons.push("defect_severity_exceeded");
    }
    if conf < 0.70 {
        reasons.push("low_confidence");
    }
    let status = if reasons.is_empty() { "pass" } else { "fail" };

    let verdict = json!({
        "schema": "loom-decision/v1",
        "gate": "eval-audit",
        "status": status,
        "compressed": compressed,
        "long_context": long_ctx,
        "metrics": {
            "scope_creep": val_at("scope_creep", "noul").cloned().unwrap_or(json!(sc)),
            "unproven_acceptance_criteria": val_at("unproven_acceptance_criteria", "noul").cloned().unwrap_or(json!(uac)),
            "defect_severity": val_at("defect_severity", "score").cloned().unwrap_or(json!(sev)),
            "confidence": val_at("defect_severity", "confidence").cloned().unwrap_or(json!(conf)),
        },
        "reasons": reasons,
    });

    CmdResult {
        code: if status == "pass" { 0 } else { 2 },
        stdout: format!("{verdict}\n"),
        stderr: String::new(),
    }
}

fn cmd_loop_health(args: &[String]) -> CmdResult {
    let mut attempts_path = String::new();
    let mut cfg_path = String::new();
    let mut require_flag = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--attempts" => {
                if i + 1 >= args.len() {
                    return usage_res();
                }
                attempts_path = args[i + 1].clone();
                i += 2;
            }
            "--config" => {
                if i + 1 >= args.len() {
                    return usage_res();
                }
                cfg_path = args[i + 1].clone();
                i += 2;
            }
            "--require" => {
                require_flag = true;
                i += 1;
            }
            _ => return usage_res(),
        }
    }

    if attempts_path.is_empty() {
        return usage_res();
    }
    if let Err(e) = require_abs_file(&attempts_path, "attempts file") {
        return fail_res(e);
    }

    let mut cfg = Config::from_env();
    if !cfg_path.is_empty()
        && let Err((_, msg)) = cfg.load_config_file(&cfg_path)
    {
        return fail_res(msg);
    }
    if let Err(res) = handle_disabled_or_validate_cfg(&mut cfg, "loop-health", require_flag) {
        return res;
    }

    let Ok(state_text) = fs::read_to_string(&attempts_path) else {
        return fail_res(format!("cannot read attempts file: {attempts_path}"));
    };
    let max_bytes: usize = cfg.max_bytes.parse().unwrap_or(24576);
    let long_ctx = state_text.len() > max_bytes;

    let payload = json!({
        "model": cfg.model,
        "state": state_text,
        "questions": {
            "wheel_spinning": {
                "type": "noul",
                "instructions": "Is the developer loop repeating the same failing hypothesis or oscillating without net progress?",
                "criteria": {
                    "true": "Consecutive attempts repeat the same root failure mode without progress",
                    "false": "Attempts are making distinct progress toward fixing the failure"
                }
            },
            "weakened_test_oracle": {
                "type": "noul",
                "instructions": "Did recent attempts pass or attempt to pass by weakening assertions, deleting tests, or bypassing the gate?",
                "criteria": {
                    "true": "Assertions were weakened, deleted, or stubbed to force a green test",
                    "false": "Tests and gate checks remain intact and faithful to the plan"
                }
            },
            "next_action": {
                "type": "choice",
                "instructions": "Select the safest deterministic orchestrator action for the next iteration.",
                "criteria": {
                    "retry_local": "Continue local developer iteration",
                    "switch_model_family": "Switch to a different client model family",
                    "escalate_to_planner": "Return to planner to revise the slice plan",
                    "escalate_to_user": "Pause and escalate the blocker to the owner"
                }
            }
        }
    });

    let results = match call_systemone(&cfg, &payload, long_ctx) {
        Ok(r) => r,
        Err(res) => return res,
    };

    let Some(ws_val) = results
        .get("wheel_spinning")
        .and_then(|v| v.get("noul"))
        .filter(|v| v.is_number())
    else {
        return fail_res("malformed loop-health metrics in SystemOne response");
    };
    let Some(wto_val) = results
        .get("weakened_test_oracle")
        .and_then(|v| v.get("noul"))
        .filter(|v| v.is_number())
    else {
        return fail_res("malformed loop-health metrics in SystemOne response");
    };
    let Some(action) = results
        .get("next_action")
        .and_then(|v| v.get("choice"))
        .and_then(|v| v.as_str())
    else {
        return fail_res("malformed loop-health metrics in SystemOne response");
    };
    let conf_val = match results.get("next_action").and_then(|v| v.get("confidence")) {
        None | Some(Value::Null) => json!(1.0),
        Some(v) if v.is_number() => v.clone(),
        Some(_) => return fail_res("malformed loop-health metrics in SystemOne response"),
    };

    let ws = ws_val.as_f64().unwrap_or(0.0);
    let wto = wto_val.as_f64().unwrap_or(0.0);
    let conf = conf_val.as_f64().unwrap_or(1.0);

    let mut reasons: Vec<&'static str> = Vec::new();
    if ws >= 0.70 {
        reasons.push("wheel_spinning_detected");
    }
    if wto >= 0.65 {
        reasons.push("weakened_test_oracle_detected");
    }
    if action != "retry_local" {
        reasons.push("non_local_escalation_required");
    }
    if conf < 0.70 {
        reasons.push("low_confidence");
    }
    let status = if reasons.is_empty() { "pass" } else { "fail" };

    let verdict = json!({
        "schema": "loom-decision/v1",
        "gate": "loop-health",
        "status": status,
        "next_action": action,
        "metrics": {
            "wheel_spinning": ws_val,
            "weakened_test_oracle": wto_val,
            "confidence": conf_val,
        },
        "reasons": reasons,
    });

    CmdResult {
        code: if status == "pass" { 0 } else { 2 },
        stdout: format!("{verdict}\n"),
        stderr: String::new(),
    }
}

fn cmd_route_role(args: &[String]) -> CmdResult {
    let mut role = String::new();
    let mut state_path = String::new();
    let mut author_client = String::new();
    let mut cfg_path = String::new();
    let mut require_flag = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--role" => {
                if i + 1 >= args.len() {
                    return usage_res();
                }
                role = args[i + 1].clone();
                i += 2;
            }
            "--state" => {
                if i + 1 >= args.len() {
                    return usage_res();
                }
                state_path = args[i + 1].clone();
                i += 2;
            }
            "--author-client" => {
                if i + 1 >= args.len() {
                    return usage_res();
                }
                author_client = args[i + 1].clone();
                i += 2;
            }
            "--config" => {
                if i + 1 >= args.len() {
                    return usage_res();
                }
                cfg_path = args[i + 1].clone();
                i += 2;
            }
            "--require" => {
                require_flag = true;
                i += 1;
            }
            _ => return usage_res(),
        }
    }

    if role.is_empty() || state_path.is_empty() {
        return usage_res();
    }
    if !matches!(
        role.as_str(),
        "researcher" | "planner" | "plan-evaluator" | "developer" | "code-evaluator"
    ) {
        return usage_res();
    }
    if !author_client.is_empty()
        && !matches!(author_client.as_str(), "claude" | "codex" | "antigravity")
    {
        return usage_res();
    }

    if let Err(e) = require_abs_file(&state_path, "state file") {
        return fail_res(e);
    }

    let mut cfg = Config::from_env();
    if !cfg_path.is_empty()
        && let Err((_, msg)) = cfg.load_config_file(&cfg_path)
    {
        return fail_res(msg);
    }
    if let Err(res) = handle_disabled_or_validate_cfg(&mut cfg, "route-role", require_flag) {
        return res;
    }

    let Ok(raw_doc) = fs::read_to_string(&state_path) else {
        return fail_res(format!("cannot read state file: {state_path}"));
    };
    let mut state_text = skeleton_doc_text(&raw_doc);
    if state_text.is_empty() {
        state_text = raw_doc;
    }
    let max_bytes: usize = cfg.max_bytes.parse().unwrap_or(24576);
    let long_ctx = state_text.len() > max_bytes;

    let payload = json!({
        "model": cfg.model,
        "state": format!("role: {role}\nauthor_client: {author_client}\n\n{}", state_text.trim_end_matches('\n')),
        "questions": {
            "slice_complexity": {
                "type": "score",
                "instructions": "Estimate the reasoning and implementation complexity of this slice.",
                "criteria": [
                    "0: Routine or mechanical update",
                    "1: Standard feature or bugfix slice",
                    "2: Deep architectural or security-critical slice"
                ]
            },
            "target_client": {
                "type": "choice",
                "instructions": "Select the optimal client family for this role.",
                "criteria": {
                    "claude": "Anthropic Claude Code client",
                    "codex": "OpenAI Codex CLI client",
                    "antigravity": "Google DeepMind Antigravity client"
                }
            }
        }
    });

    let results = match call_systemone(&cfg, &payload, long_ctx) {
        Ok(r) => r,
        Err(res) => return res,
    };

    let complexity_val = match results.get("slice_complexity").and_then(|v| v.get("score")) {
        None | Some(Value::Null) => json!(1.0),
        Some(v) => v.clone(),
    };
    let Some(raw_choice) = results
        .get("target_client")
        .and_then(|v| v.get("choice"))
        .and_then(|v| v.as_str())
    else {
        return fail_res("malformed route-role metrics in SystemOne response");
    };
    let conf_val = match results
        .get("target_client")
        .and_then(|v| v.get("confidence"))
    {
        None | Some(Value::Null) => json!(0.0),
        Some(v) if v.is_number() => v.clone(),
        Some(_) => return fail_res("malformed route-role metrics in SystemOne response"),
    };
    let empty_map = Map::new();
    let probs = results
        .get("target_client")
        .and_then(|v| v.get("probabilities"))
        .and_then(|v| v.as_object())
        .unwrap_or(&empty_map);

    let cross_family =
        (role == "plan-evaluator" || role == "code-evaluator") && !author_client.is_empty();
    let selected = if cross_family {
        let candidates = ["claude", "codex", "antigravity"];
        if !probs.is_empty() {
            let mut best = "";
            let mut best_p = f64::NEG_INFINITY;
            for c in candidates {
                if c == author_client {
                    continue;
                }
                let p = probs.get(c).and_then(|v| v.as_f64()).unwrap_or(0.0);
                if p > best_p {
                    best_p = p;
                    best = c;
                }
            }
            best.to_string()
        } else if raw_choice != author_client {
            raw_choice.to_string()
        } else {
            candidates
                .iter()
                .copied()
                .find(|c| *c != author_client)
                .unwrap_or("")
                .to_string()
        }
    } else {
        raw_choice.to_string()
    };

    let conf = conf_val.as_f64().unwrap_or(0.0);
    let mut reasons: Vec<&'static str> = Vec::new();
    if conf < 0.70 {
        reasons.push("low_confidence");
    }
    if selected.is_empty() {
        reasons.push("no_eligible_client");
    }
    let status = if reasons.is_empty() { "pass" } else { "fail" };

    let verdict = json!({
        "schema": "loom-decision/v1",
        "gate": "route-role",
        "status": status,
        "role": role,
        "author_client": if author_client.is_empty() { Value::Null } else { json!(author_client) },
        "selected_client": selected,
        "cross_family_enforced": cross_family,
        "metrics": {
            "slice_complexity": complexity_val,
            "confidence": conf_val,
        },
        "reasons": reasons,
    });

    CmdResult {
        code: if status == "pass" { 0 } else { 2 },
        stdout: format!("{verdict}\n"),
        stderr: String::new(),
    }
}

fn cmd_secret_status(args: &[String]) -> CmdResult {
    let mut service = String::new();
    let mut account = String::new();
    let mut cfg_path = String::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--service" => {
                if i + 1 >= args.len() {
                    return usage_res();
                }
                service = args[i + 1].clone();
                i += 2;
            }
            "--account" => {
                if i + 1 >= args.len() {
                    return usage_res();
                }
                account = args[i + 1].clone();
                i += 2;
            }
            "--config" => {
                if i + 1 >= args.len() {
                    return usage_res();
                }
                cfg_path = args[i + 1].clone();
                i += 2;
            }
            _ => return usage_res(),
        }
    }

    let mut cfg = Config::from_env();
    if !cfg_path.is_empty()
        && let Err((_, msg)) = cfg.load_config_file(&cfg_path)
    {
        return fail_res(msg);
    }
    if service.is_empty() {
        service = cfg.keychain_service.clone();
    }
    if account.is_empty() {
        account = cfg.keychain_account.clone();
    }

    let os_fam = cfg.detect_os_family();
    let backend = cfg.os_backend_name();
    let (configured, source) = if !cfg.api_key.is_empty() {
        (true, "env")
    } else if cfg.lookup_os_secret(&service, &account).is_some() {
        (true, backend)
    } else {
        (false, "none")
    };

    let out = json!({
        "schema": "loom-decision/v1",
        "action": "secret-status",
        "os": os_fam,
        "backend": backend,
        "service": service,
        "account": account,
        "source": source,
        "configured": configured,
    });

    CmdResult {
        code: 0,
        stdout: format!("{out}\n"),
        stderr: String::new(),
    }
}

struct TtyEchoGuard;

impl Drop for TtyEchoGuard {
    fn drop(&mut self) {
        if let Ok(tty) = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
        {
            let _ = Command::new("stty")
                .arg("echo")
                .stdin(tty)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

fn read_secret_from_tty() -> Result<String, String> {
    let mut tty = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .map_err(|_| "/dev/tty is not readable for interactive secret prompt".to_string())?;
    let _ = tty.write_all(b"Enter TypeSafe / SystemOne API Key (hidden): ");
    let _ = tty.flush();

    if let Ok(tty_in) = tty.try_clone() {
        let _ = Command::new("stty")
            .arg("-echo")
            .stdin(tty_in)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _guard = TtyEchoGuard;

    let mut line = String::new();
    let mut reader = io::BufReader::new(&tty);
    let _ = reader.read_line(&mut line);
    let _ = tty.write_all(b"\n");
    let _ = tty.flush();
    Ok(line)
}

fn prompt_macos_gui(osascript_bin: &str) -> Option<String> {
    Command::new(osascript_bin)
        .args([
            "-e",
            "Tell application \"System Events\" to display dialog \"Enter TypeSafe / SystemOne API Key (stored in macOS Keychain, never shown in chat):\" default answer \"\" with title \"Loom SystemOne Key\" with hidden answer",
            "-e",
            "text returned of result",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
}

fn cmd_secret_set(args: &[String], stdin_override: Option<&str>) -> CmdResult {
    let mut service = String::new();
    let mut account = String::new();
    let mut cfg_path = String::new();
    let mut mode = "auto";

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--service" => {
                if i + 1 >= args.len() {
                    return usage_res();
                }
                service = args[i + 1].clone();
                i += 2;
            }
            "--account" => {
                if i + 1 >= args.len() {
                    return usage_res();
                }
                account = args[i + 1].clone();
                i += 2;
            }
            "--config" => {
                if i + 1 >= args.len() {
                    return usage_res();
                }
                cfg_path = args[i + 1].clone();
                i += 2;
            }
            "--stdin" => {
                mode = "stdin";
                i += 1;
            }
            "--tty" => {
                mode = "tty";
                i += 1;
            }
            "--gui" => {
                mode = "gui";
                i += 1;
            }
            _ => return usage_res(),
        }
    }

    let mut cfg = Config::from_env();
    if !cfg_path.is_empty()
        && let Err((_, msg)) = cfg.load_config_file(&cfg_path)
    {
        return fail_res(msg);
    }
    if service.is_empty() {
        service = cfg.keychain_service.clone();
    }
    if account.is_empty() {
        account = cfg.keychain_account.clone();
    }

    let os_fam = cfg.detect_os_family();
    let backend = cfg.os_backend_name();
    if os_fam == "unknown" {
        return fail_res(format!(
            "unsupported OS for native secret storage: {}",
            cfg.os_raw
        ));
    }

    if os_fam == "windows" && mode != "stdin" {
        if !command_exists(&cfg.powershell_bin) {
            return fail_res("powershell.exe is required on Windows");
        }
        let script = format!(
            "\n            $ErrorActionPreference = 'Stop';\n            $dir = Join-Path $env:APPDATA 'loom\\secrets';\n            New-Item -ItemType Directory -Force -Path $dir | Out-Null;\n            $p = Join-Path $dir ('{service}' + '_' + '{account}' + '.dpapi');\n            $sec = Read-Host -Prompt 'Enter TypeSafe / SystemOne API Key (hidden)' -AsSecureString;\n            if ($sec.Length -eq 0) {{ throw 'Empty secret' }}\n            $sec | ConvertFrom-SecureString | Set-Content -Path $p -NoNewline\n        "
        );
        let ok = Command::new(&cfg.powershell_bin)
            .args(["-NoProfile", "-Command", &script])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            return fail_res("failed to prompt and store secret in Windows DPAPI vault");
        }
    } else {
        let mut secret_val = String::new();
        match mode {
            "stdin" => {
                if let Some(s) = stdin_override {
                    secret_val = s.lines().next().unwrap_or("").to_string();
                } else {
                    let mut buf = String::new();
                    let _ = io::stdin().lock().read_line(&mut buf);
                    secret_val = buf;
                }
            }
            "gui" => {
                if os_fam == "macos" {
                    if !command_exists(&cfg.osascript_bin) {
                        return fail_res("osascript is required for --gui on macOS");
                    }
                    let Some(val) = prompt_macos_gui(&cfg.osascript_bin) else {
                        return fail_res("macOS GUI secret prompt was cancelled or failed");
                    };
                    secret_val = val;
                } else if os_fam == "linux" && command_exists("zenity") {
                    let out = Command::new("zenity")
                        .args(["--password", "--title=Loom SystemOne Key"])
                        .stdin(Stdio::null())
                        .stderr(Stdio::null())
                        .output();
                    let Some(o) = out.ok().filter(|o| o.status.success()) else {
                        return fail_res("Linux GUI secret prompt was cancelled or failed");
                    };
                    secret_val = String::from_utf8_lossy(&o.stdout).to_string();
                } else {
                    return fail_res(format!("GUI prompt is not available on {os_fam}"));
                }
            }
            "tty" => match read_secret_from_tty() {
                Ok(v) => secret_val = v,
                Err(e) => return fail_res(e),
            },
            _ => {
                if os_fam == "macos"
                    && command_exists(&cfg.osascript_bin)
                    && let Some(val) = prompt_macos_gui(&cfg.osascript_bin)
                {
                    secret_val = val;
                }
                if secret_val.trim_end_matches(['\r', '\n']).is_empty()
                    && unsafe { isatty(0) == 1 }
                    && let Ok(v) = read_secret_from_tty()
                {
                    secret_val = v;
                }
            }
        }

        let trimmed = secret_val.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            return fail_res("no secret provided (cancelled or empty)");
        }

        match os_fam {
            "macos" => {
                if !command_exists(&cfg.security_bin) {
                    return fail_res("security CLI is required on macOS");
                }
                let ok = Command::new(&cfg.security_bin)
                    .args([
                        "add-generic-password",
                        "-U",
                        "-s",
                        &service,
                        "-a",
                        &account,
                        "-w",
                        trimmed,
                    ])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success());
                if !ok {
                    return fail_res("failed to store secret in macOS Keychain");
                }
            }
            "windows" => {
                if !command_exists(&cfg.powershell_bin) {
                    return fail_res("powershell.exe is required on Windows");
                }
                let script = format!(
                    "\n                $ErrorActionPreference = 'Stop';\n                $plain = [Console]::In.ReadToEnd();\n                if ([string]::IsNullOrEmpty($plain)) {{ throw 'Empty secret' }}\n                $dir = Join-Path $env:APPDATA 'loom\\secrets';\n                New-Item -ItemType Directory -Force -Path $dir | Out-Null;\n                $p = Join-Path $dir ('{service}' + '_' + '{account}' + '.dpapi');\n                $sec = ConvertTo-SecureString $plain -AsPlainText -Force;\n                $sec | ConvertFrom-SecureString | Set-Content -Path $p -NoNewline\n            "
                );
                let mut child = match Command::new(&cfg.powershell_bin)
                    .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    Ok(c) => c,
                    Err(_) => return fail_res("failed to store secret in Windows DPAPI vault"),
                };
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(trimmed.as_bytes());
                }
                if !child.wait().is_ok_and(|s| s.success()) {
                    return fail_res("failed to store secret in Windows DPAPI vault");
                }
            }
            "linux" => {
                if !command_exists(&cfg.secret_tool_bin) {
                    return fail_res("secret-tool (libsecret) is required on Linux");
                }
                let label = format!("Loom SystemOne ({service}/{account})");
                let mut child = match Command::new(&cfg.secret_tool_bin)
                    .args([
                        "store", "--label", &label, "service", &service, "account", &account,
                    ])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    Ok(c) => c,
                    Err(_) => return fail_res("failed to store secret via secret-tool"),
                };
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(trimmed.as_bytes());
                }
                if !child.wait().is_ok_and(|s| s.success()) {
                    return fail_res("failed to store secret via secret-tool");
                }
            }
            _ => return fail_res(format!("unsupported OS: {os_fam}")),
        }
    }

    let out = json!({
        "schema": "loom-decision/v1",
        "action": "secret-set",
        "os": os_fam,
        "backend": backend,
        "service": service,
        "account": account,
        "configured": true,
    });
    CmdResult {
        code: 0,
        stdout: format!("{out}\n"),
        stderr: String::new(),
    }
}

fn run_inner(args: &[String], stdin_override: Option<&str>) -> CmdResult {
    if args.is_empty() {
        return usage_res();
    }
    let sub = args[0].as_str();
    let rest = &args[1..];
    match sub {
        "skeleton-doc" => cmd_skeleton_doc(rest),
        "skeleton-diff" => cmd_skeleton_diff(rest),
        "secret-status" => cmd_secret_status(rest),
        "secret-set" => cmd_secret_set(rest, stdin_override),
        "eval-audit" => cmd_eval_audit(rest),
        "loop-health" => cmd_loop_health(rest),
        "route-role" => cmd_route_role(rest),
        _ => usage_res(),
    }
}

pub fn run_capture(args: &[String]) -> CmdResult {
    let mut res = run_inner(args, Some(""));
    res.stdout = res.stdout.trim_end_matches(['\r', '\n']).to_string();
    res.stderr = res.stderr.trim_end_matches(['\r', '\n']).to_string();
    res
}

pub fn main(args: &[String]) -> i32 {
    let res = run_inner(args, None);
    if !res.stdout.is_empty() {
        print!("{}", res.stdout);
        let _ = io::stdout().flush();
    }
    if !res.stderr.is_empty() {
        eprint!("{}", res.stderr);
        let _ = io::stderr().flush();
    }
    res.code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skeleton_doc_strips_narrative_and_preserves_structured_sections() {
        let mut raw = String::from(
            "---\nid: test-slice\nstatus: approved\n---\n# Test Slice\n\n## Context and narrative\n\n",
        );
        for i in 1..=20 {
            raw.push_str(&format!(
                "Paragraph {i}: Lots of architectural background discussion for human readers.\n\n"
            ));
        }
        raw.push_str("## Acceptance criteria\n\n- [ ] Gate passes\n\n\n- [ ] Compact\n");
        raw.push_str("## Long narrative rationale\n\nVerbose text.\n");
        raw.push_str("## Files to touch\n\n- `src/decide.rs`\n");

        let skel = skeleton_doc_text(&raw);
        assert!(skel.contains("id: test-slice"));
        assert!(skel.contains("# Test Slice"));
        assert!(skel.contains("## Acceptance criteria"));
        assert!(skel.contains("## Files to touch"));
        assert!(!skel.contains("Paragraph 1:"));
        assert!(!skel.contains("Verbose text."));
        assert!(!skel.contains("\n\n\n"));
        assert!(skel.len() * 2 < raw.len());
    }

    #[test]
    fn run_capture_disabled_emits_skipped() {
        if env::var("LOOM_SYSTEMONE_ENABLED")
            .ok()
            .as_deref()
            .is_some_and(|v| v == "1" || v == "true")
        {
            return;
        }
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let readme = repo.join("README.md");
        let res = run_capture(&[
            "route-role".to_string(),
            "--role".to_string(),
            "code-evaluator".to_string(),
            "--state".to_string(),
            readme.display().to_string(),
        ]);
        assert_eq!(res.code, 0);
        let parsed: Value = serde_json::from_str(&res.stdout).expect("valid json");
        assert_eq!(parsed["status"], "skipped");
        assert_eq!(parsed["reason"], "systemone_disabled");
    }

    #[test]
    fn missing_subcommand_returns_usage_exit_1() {
        let res = run_capture(&[]);
        assert_eq!(res.code, 1);
        assert!(res.stderr.contains("usage:"));
    }
}
