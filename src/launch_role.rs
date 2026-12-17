use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use std::cmp::Ordering;
use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::util::{
    atomic_write_json, is_executable_regular_file, plugin_bin_dir, run_cmd, run_git_cwd,
    sha256_file,
};

pub const DEFAULT_COMPATIBILITY_RELEASE: &str = "0.3.0";

const ROLES: &[&str] = &[
    "researcher",
    "planner",
    "plan-evaluator",
    "developer",
    "code-evaluator",
];
const CLIENTS: &[&str] = &["claude", "codex", "antigravity"];
const VENDOR_OVERRIDE_VARS: &[&str] = &[
    "CODEX_MODEL",
    "MODEL_REASONING_EFFORT",
    "OPENAI_MODEL",
    "ANTHROPIC_MODEL",
    "CLAUDE_MODEL",
    "LOOM_LAUNCH_ROLE_MODEL",
    "LOOM_LAUNCH_ROLE_EFFORT",
    "LOOM_LAUNCH_ROLE_SELECTOR",
];
const AGY_CACHE_TTL: i64 = 86400;

#[derive(Debug)]
struct LaunchErr {
    code: i32,
    msg: Option<String>,
}

impl LaunchErr {
    fn usage() -> Self {
        Self { code: 1, msg: None }
    }

    fn fail(msg: impl Into<String>) -> Self {
        Self {
            code: 2,
            msg: Some(msg.into()),
        }
    }
}

type LResult<T> = Result<T, LaunchErr>;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeConfig {
    selector: String,
    agent_capability: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CodexConfig {
    model: String,
    effort: String,
    sandbox: &'static str,
    web_search: bool,
    argv: Vec<String>,
}

#[derive(Serialize)]
struct AgyEnv {
    #[serde(rename = "LOOM_ROLE")]
    loom_role: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AgyConfig {
    subagent_name: String,
    model: String,
    enable_subagent_tools: bool,
    enable_write_tools: bool,
    role_prompt_path: String,
    role_prompt_sha256: String,
    environment: AgyEnv,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LaunchPayload<T: Serialize> {
    schema: &'static str,
    client: String,
    role: String,
    profile: String,
    cold_id: String,
    cold: bool,
    delegation: bool,
    permissions: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    author_client: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    author_family: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    evaluator_family: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cross_family_verified: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    claude: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    codex: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    antigravity: Option<T>,
}

fn usage() {
    eprintln!(
        "usage: loom-launch-role claude|codex|antigravity|auto researcher|planner|plan-evaluator|developer|code-evaluator [--release X.Y.Z (must equal the product release)] [--author-client claude|codex|antigravity] [--author-model id] [--routing-file /abs/path] [--model id] [--effort low|medium|high]"
    );
}

fn is_symlink_path(p: &Path) -> bool {
    fs::symlink_metadata(p)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

fn model_family(client: &str, model: &str) -> Option<&'static str> {
    match client {
        "claude" => Some("anthropic"),
        "codex" => Some("openai"),
        "antigravity" => {
            if matches!(model, "flash" | "inherit" | "pro" | "") {
                return None;
            }
            if model.starts_with("claude-") {
                Some("anthropic")
            } else if model.starts_with("gpt-6")
                || model.starts_with("gpt-5.6")
                || model.starts_with("openai")
            {
                Some("openai")
            } else if model.starts_with("gemini-") {
                Some("google")
            } else if model.starts_with("gpt-oss-") {
                Some("oss")
            } else {
                None
            }
        }
        _ => None,
    }
}

fn role_key(role: &str) -> &str {
    match role {
        "plan-evaluator" => "plan evaluator",
        "code-evaluator" => "code evaluator",
        _ => role,
    }
}

fn next_client_in_cycle(author: &str, author_family: &str) -> Option<&'static str> {
    match author {
        "claude" => Some("codex"),
        "codex" => Some("claude"),
        "antigravity" => match author_family {
            "anthropic" | "google" => Some("codex"),
            "openai" => Some("claude"),
            _ => None,
        },
        _ => None,
    }
}

fn valid_model(client: &str, id: &str) -> bool {
    static CODEX_RE: OnceLock<Regex> = OnceLock::new();
    static AGY_RE: OnceLock<Regex> = OnceLock::new();
    match client {
        "claude" => matches!(id, "haiku" | "sonnet" | "opus"),
        "codex" => {
            let re = CODEX_RE.get_or_init(|| {
                Regex::new(r"^(gpt-6(\.[0-9]+)?(-[a-z0-9]+)?|gpt-5\.6(-[a-z0-9]+)?)$")
                    .expect("codex model re")
            });
            re.is_match(id)
        }
        "antigravity" => {
            let re = AGY_RE
                .get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]*$").expect("agy model re"));
            re.is_match(id)
        }
        _ => false,
    }
}

fn valid_effort(e: &str) -> bool {
    matches!(e, "low" | "medium" | "high")
}

fn semver_ge(v: &str, req: (u64, u64, u64)) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^([0-9]+)\.([0-9]+)\.([0-9]+)").expect("semver re"));
    let Some(caps) = re.captures(v) else {
        return false;
    };
    let Ok(maj) = caps[1].parse::<u64>() else {
        return false;
    };
    let Ok(min) = caps[2].parse::<u64>() else {
        return false;
    };
    let Ok(patch) = caps[3].parse::<u64>() else {
        return false;
    };
    (maj, min, patch) >= req
}

fn cold_id() -> LResult<String> {
    let mut raw = [0u8; 24];
    if let Ok(mut f) = fs::File::open("/dev/urandom")
        && f.read_exact(&mut raw).is_ok()
    {
        const ALPHA: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        let mut s = String::with_capacity(16);
        for b in &raw[..16] {
            s.push(ALPHA[(*b as usize) % ALPHA.len()] as char);
        }
        return Ok(s);
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Ok(format!("cold-{}-{}", std::process::id(), nanos))
}

fn frontmatter_field(path: &Path, key: &str) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    let prefix = format!("{key}: ");
    let mut in_fm = false;
    for line in content.lines() {
        if !in_fm {
            if line == "---" {
                in_fm = true;
                continue;
            }
            return None;
        }
        if line == "---" {
            return None;
        }
        if let Some(rest) = line.strip_prefix(&prefix) {
            return Some(rest.to_string());
        }
    }
    None
}

fn csv_contains(csv: &str, item: &str) -> bool {
    csv.split(',')
        .map(|tok| tok.strip_prefix(' ').unwrap_or(tok))
        .any(|tok| tok == item)
}

fn cmd_exists(bin: &str) -> bool {
    if bin.is_empty() {
        return false;
    }
    if bin.contains('/') {
        return is_executable_regular_file(Path::new(bin));
    }
    if let Ok(path_env) = env::var("PATH") {
        for dir in path_env.split(':') {
            let base = if dir.is_empty() {
                Path::new(".")
            } else {
                Path::new(dir)
            };
            if is_executable_regular_file(&base.join(bin)) {
                return true;
            }
        }
    }
    false
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedRoleLaunch {
    pub client: String,
    pub role: String,
    pub profile: String,
    pub cold_id: String,
    pub model: String,
    pub effort: String,
    pub role_prompt_path: String,
    pub author_client: Option<String>,
    pub author_family: Option<String>,
    pub evaluator_family: Option<String>,
    pub cross_family_verified: Option<bool>,
}

fn repo_field_at(repo_root: &Path, client: &str, field: &str) -> LResult<Option<String>> {
    let cfg = repo_root.join(".docs/loom-models.json");
    if !cfg.is_file() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&cfg).map_err(|_| {
        LaunchErr::fail("repository model config is not valid JSON: .docs/loom-models.json")
    })?;
    let val: Value = serde_json::from_str(&raw).map_err(|_| {
        LaunchErr::fail("repository model config is not valid JSON: .docs/loom-models.json")
    })?;
    Ok(val
        .get(client)
        .and_then(Value::as_object)
        .and_then(|o| o.get(field))
        .and_then(Value::as_str)
        .map(|s| s.to_string()))
}

fn repo_field(client: &str, field: &str) -> LResult<Option<String>> {
    let top_res = run_git_cwd(&["rev-parse", "--show-toplevel"]);
    let top = if top_res.code == 0 && !top_res.stdout.is_empty() {
        PathBuf::from(top_res.stdout)
    } else {
        env::current_dir().map_err(|_| LaunchErr::fail("cannot determine cwd"))?
    };
    repo_field_at(&top, client, field)
}

fn codex_ambient_field(key: &str) -> Option<Result<String, ()>> {
    let home = env::var("HOME").ok().filter(|s| !s.is_empty())?;
    let cfg = PathBuf::from(home).join(".codex/config.toml");
    if !cfg.is_file() {
        return None;
    }
    let raw = fs::read_to_string(&cfg).ok()?;
    for line in raw.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('[') {
            break;
        }
        if let Some(after_key) = trimmed.strip_prefix(key) {
            let after_ws = after_key.trim_start();
            if let Some(after_eq) = after_ws.strip_prefix('=') {
                let val_part = after_eq.trim_start();
                if let Some(inner) = val_part.strip_prefix('"')
                    && let Some(end) = inner.find('"')
                {
                    return Some(Ok(inner[..end].to_string()));
                }
                return Some(Err(()));
            }
        }
    }
    None
}

fn codex_ambient_model() -> LResult<Option<String>> {
    match codex_ambient_field("model") {
        None => Ok(None),
        Some(Err(())) => Err(LaunchErr::fail(
            "ambient Codex model is malformed in config.toml",
        )),
        Some(Ok(val)) => {
            if val.is_empty() {
                return Err(LaunchErr::fail(
                    "ambient Codex model is malformed in config.toml",
                ));
            }
            if !valid_model("codex", &val) {
                return Err(LaunchErr::fail(format!(
                    "ambient Codex model is unsupported: {val}"
                )));
            }
            Ok(Some(val))
        }
    }
}

fn codex_ambient_effort() -> LResult<Option<String>> {
    match codex_ambient_field("model_reasoning_effort") {
        None => Ok(None),
        Some(Err(())) => Err(LaunchErr::fail(
            "ambient Codex model_reasoning_effort is invalid in config.toml",
        )),
        Some(Ok(val)) => {
            if !valid_effort(&val) {
                return Err(LaunchErr::fail(
                    "ambient Codex model_reasoning_effort is invalid in config.toml",
                ));
            }
            Ok(Some(val))
        }
    }
}

fn check_agy_version() -> LResult<()> {
    let bin = env::var("LOOM_LAUNCH_ROLE_AGY_BIN")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "agy".to_string());
    if !cmd_exists(&bin) {
        return Ok(());
    }
    let res = run_cmd(&bin, &["--version"], None);
    if res.code != 0 {
        return Err(LaunchErr::fail("cannot determine Antigravity version"));
    }
    let v = res.stdout;
    if !semver_ge(&v, (1, 4, 12)) {
        return Err(LaunchErr::fail(format!(
            "Antigravity CLI version below floor 1.4.12: {v}"
        )));
    }
    Ok(())
}

fn agy_models() -> LResult<Option<Vec<String>>> {
    let cache_root = env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            env::var("HOME")
                .ok()
                .filter(|s| !s.is_empty())
                .map(|h| format!("{h}/.cache"))
        });
    let cache = cache_root.map(|r| PathBuf::from(r).join("loom/agy-models.json"));
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    if let Some(ref cp) = cache
        && let Ok(meta) = fs::symlink_metadata(cp)
        && meta.is_file()
        && !meta.file_type().is_symlink()
        && (meta.mode() & 0o077) == 0
        && let Ok(raw) = fs::read_to_string(cp)
        && let Ok(val) = serde_json::from_str::<Value>(&raw)
        && let Some(fetched) = val.get("fetchedAt").and_then(Value::as_i64)
        && let Some(arr) = val.get("models").and_then(Value::as_array)
    {
        let age = now - fetched;
        if (0..=AGY_CACHE_TTL).contains(&age) {
            let ids: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect();
            return Ok(Some(ids));
        }
    }

    let bin = env::var("LOOM_LAUNCH_ROLE_AGY_BIN")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "agy".to_string());
    if !cmd_exists(&bin) {
        return Ok(None);
    }
    check_agy_version()?;
    let res = run_cmd(&bin, &["models"], None);
    if res.code != 0 {
        return Ok(None);
    }
    static ID_RE: OnceLock<Regex> = OnceLock::new();
    let id_re = ID_RE.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9._-]*$").expect("agy id re"));
    let ids: Vec<String> = res
        .stdout
        .lines()
        .filter_map(|line| {
            let mut cols = line.split('\t');
            let first = cols.next()?;
            let _second = cols.next()?;
            if id_re.is_match(first) {
                Some(first.to_string())
            } else {
                None
            }
        })
        .collect();
    if ids.is_empty() {
        return Ok(None);
    }

    if let Some(ref cp) = cache
        && let Some(dir) = cp.parent()
    {
        let _ = fs::create_dir_all(dir);
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        let tmp = dir.join(format!("agy-models.tmp.{}", std::process::id()));
        let doc = serde_json::json!({ "fetchedAt": now, "models": ids });
        if let Ok(mut text) = serde_json::to_string_pretty(&doc) {
            text.push('\n');
            if fs::write(&tmp, text.as_bytes()).is_ok()
                && fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600)).is_ok()
                && fs::rename(&tmp, cp).is_ok()
            {
                // persisted cleanly
            } else {
                let _ = fs::remove_file(&tmp);
            }
        }
    }

    Ok(Some(ids))
}

/// Version-aware comparison akin to GNU `sort -V` (digit runs compared numerically).
fn version_cmp(a: &str, b: &str) -> Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let mut i = 0;
    let mut j = 0;
    while i < ab.len() && j < bb.len() {
        if ab[i].is_ascii_digit() && bb[j].is_ascii_digit() {
            let mut ai = i;
            while ai < ab.len() && ab[ai].is_ascii_digit() {
                ai += 1;
            }
            let mut bj = j;
            while bj < bb.len() && bb[bj].is_ascii_digit() {
                bj += 1;
            }
            let aslice = a[i..ai].trim_start_matches('0');
            let bslice = b[j..bj].trim_start_matches('0');
            match aslice.len().cmp(&bslice.len()) {
                Ordering::Equal => match aslice.cmp(bslice) {
                    Ordering::Equal => {
                        i = ai;
                        j = bj;
                    }
                    ord => return ord,
                },
                ord => return ord,
            }
        } else {
            match ab[i].cmp(&bb[j]) {
                Ordering::Equal => {
                    i += 1;
                    j += 1;
                }
                ord => return ord,
            }
        }
    }
    ab.len().cmp(&bb.len())
}

fn agy_pick(models: &[String], profile: &str, effort: &str) -> Option<String> {
    let family = match profile {
        "Economy" => "flash",
        "Standard" => "sonnet",
        "Deep review" => "opus",
        _ => return None,
    };
    let pat = Regex::new(&format!(r"{family}.*-{}$", regex::escape(effort))).ok()?;
    let mut matches: Vec<&String> = models.iter().filter(|m| pat.is_match(m)).collect();
    matches.sort_by(|a, b| version_cmp(b, a));
    matches.first().map(|s| (*s).clone())
}

fn matrix_field(matrix: &Value, profile: &str, client: &str, key: &str) -> Option<String> {
    matrix
        .get("profiles")?
        .as_array()?
        .iter()
        .find(|p| p.get("profile").and_then(Value::as_str) == Some(profile))
        .and_then(|p| p.get(client))
        .and_then(|c| c.get(key))
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

struct CrossMeta {
    author_client: String,
    author_family: &'static str,
    evaluator_family: &'static str,
}

fn run_launch(args: &[String]) -> LResult<i32> {
    if args.len() < 2 {
        return Err(LaunchErr::usage());
    }
    let mut client = args[0].clone();
    let role = args[1].clone();
    if client != "auto" && !CLIENTS.contains(&client.as_str()) {
        return Err(LaunchErr::usage());
    }
    if !ROLES.contains(&role.as_str()) {
        return Err(LaunchErr::usage());
    }

    let mut author_client = env::var("LOOM_AUTHOR_CLIENT").unwrap_or_default();
    let mut author_model = env::var("LOOM_AUTHOR_MODEL").unwrap_or_default();
    let mut routing_file = env::var("LOOM_ROUTING_FILE").unwrap_or_default();
    let mut flag_model = String::new();
    let mut flag_effort = String::new();
    let mut flag_model_set = false;
    let mut flag_effort_set = false;
    let mut flag_release = String::new();
    let mut flag_release_set = false;

    let mut i = 2;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--release" => {
                if flag_release_set || i + 1 >= args.len() {
                    return Err(LaunchErr::usage());
                }
                flag_release = args[i + 1].clone();
                flag_release_set = true;
                i += 2;
            }
            "--author-client" => {
                if i + 1 >= args.len() {
                    return Err(LaunchErr::usage());
                }
                author_client = args[i + 1].clone();
                i += 2;
            }
            "--author-model" => {
                if i + 1 >= args.len() {
                    return Err(LaunchErr::usage());
                }
                author_model = args[i + 1].clone();
                i += 2;
            }
            "--routing-file" => {
                if i + 1 >= args.len() {
                    return Err(LaunchErr::usage());
                }
                routing_file = args[i + 1].clone();
                i += 2;
            }
            "--model" => {
                if i + 1 >= args.len() {
                    return Err(LaunchErr::usage());
                }
                flag_model = args[i + 1].clone();
                flag_model_set = true;
                i += 2;
            }
            "--effort" => {
                if i + 1 >= args.len() {
                    return Err(LaunchErr::usage());
                }
                flag_effort = args[i + 1].clone();
                flag_effort_set = true;
                i += 2;
            }
            _ => return Err(LaunchErr::usage()),
        }
    }

    if flag_effort_set && !valid_effort(&flag_effort) {
        return Err(LaunchErr::fail(format!(
            "invalid --effort (expected low, medium, or high): {flag_effort}"
        )));
    }
    if flag_release_set {
        static REL_RE: OnceLock<Regex> = OnceLock::new();
        let rel_re =
            REL_RE.get_or_init(|| Regex::new(r"^[0-9]+\.[0-9]+\.[0-9]+$").expect("release re"));
        if !rel_re.is_match(&flag_release) {
            return Err(LaunchErr::fail(format!(
                "invalid --release value (expected X.Y.Z): {flag_release}"
            )));
        }
        if flag_release != DEFAULT_COMPATIBILITY_RELEASE {
            return Err(LaunchErr::fail(format!(
                "unsupported or mismatched release for this build: --release {flag_release} (this build binds release {DEFAULT_COMPATIBILITY_RELEASE})"
            )));
        }
    }

    if let Ok(inv) = env::var("LOOM_INVOKED_AS")
        && !inv.is_empty()
        && !inv.starts_with('/')
    {
        return Err(LaunchErr::fail("must be invoked by absolute path"));
    }

    if !env::var("LOOM_LAUNCH_ROLE_ACTIVE")
        .unwrap_or_default()
        .is_empty()
    {
        return Err(LaunchErr::fail(
            "descendant launch attempt rejected: role delegation is forbidden",
        ));
    }
    for var in VENDOR_OVERRIDE_VARS {
        if !env::var(var).unwrap_or_default().is_empty() {
            return Err(LaunchErr::fail(format!(
                "environment attempts to override vendor model/effort selection: {var} is set"
            )));
        }
    }
    if let Ok(v) = env::var("LOOM_LAUNCH_ROLE_ALLOW_DELEGATION")
        && !matches!(v.as_str(), "" | "0" | "false" | "no")
    {
        return Err(LaunchErr::fail(
            "delegation feature enabled: LOOM_LAUNCH_ROLE_ALLOW_DELEGATION is set",
        ));
    }

    let mut require_cross_family = !matches!(
        env::var("LOOM_REQUIRE_CROSS_FAMILY_EVAL")
            .unwrap_or_default()
            .as_str(),
        "" | "0" | "false" | "no"
    );

    if !routing_file.is_empty() {
        if !routing_file.starts_with('/') {
            return Err(LaunchErr::fail("routing file must be an absolute path"));
        }
        let rp = Path::new(&routing_file);
        if !rp.is_file() || is_symlink_path(rp) {
            return Err(LaunchErr::fail("routing file is missing or symlinked"));
        }
        let raw =
            fs::read_to_string(rp).map_err(|_| LaunchErr::fail("cannot read routing file"))?;
        let rjson: Value = serde_json::from_str(&raw)
            .map_err(|_| LaunchErr::fail("routing file is not valid JSON"))?;
        if rjson.get("schema").and_then(Value::as_str) != Some("loom-role-routing/v1") {
            return Err(LaunchErr::fail("routing file schema mismatch"));
        }
        if rjson.get("requireCrossFamilyEval") == Some(&Value::Bool(true)) {
            require_cross_family = true;
            if author_client.is_empty() {
                let key = match role.as_str() {
                    "plan-evaluator" => Some("planner"),
                    "code-evaluator" => Some("developer"),
                    _ => None,
                };
                if let Some(k) = key
                    && let Some(ac) = rjson
                        .get("routes")
                        .and_then(|r| r.get(k))
                        .and_then(Value::as_str)
                {
                    author_client = ac.to_string();
                }
            }
        }
        if author_model.is_empty() {
            let key = match role.as_str() {
                "plan-evaluator" => Some("planner-model"),
                "code-evaluator" => Some("developer-model"),
                _ => None,
            };
            if let Some(k) = key
                && let Some(am) = rjson
                    .get("routes")
                    .and_then(|r| r.get(k))
                    .and_then(Value::as_str)
            {
                author_model = am.to_string();
            }
        }
        if client == "auto"
            && let Some(rc) = rjson
                .get("routes")
                .and_then(|r| r.get(&role))
                .and_then(Value::as_str)
            && !rc.is_empty()
        {
            if !CLIENTS.contains(&rc) {
                return Err(LaunchErr::fail(format!(
                    "invalid routed client for role {role}: {rc}"
                )));
            }
            client = rc.to_string();
        }
    }

    if client == "auto" {
        match role.as_str() {
            "plan-evaluator" | "code-evaluator" => {
                if author_client.is_empty() {
                    return Err(LaunchErr::fail(
                        "cross-family evaluation required but no author client was supplied",
                    ));
                }
                let author_family_for_auto = match author_client.as_str() {
                    "claude" => "anthropic",
                    "codex" => "openai",
                    "antigravity" => {
                        if author_model.is_empty()
                            || matches!(author_model.as_str(), "flash" | "inherit" | "pro")
                        {
                            return Err(LaunchErr::fail(
                                "author model must be a concrete model identifier, not an alias",
                            ));
                        }
                        model_family("antigravity", &author_model).ok_or_else(|| {
                            LaunchErr::fail(format!(
                                "cannot deterministically resolve author model family: {author_model}"
                            ))
                        })?
                    }
                    _ => {
                        return Err(LaunchErr::fail(format!(
                            "invalid author client: {author_client}"
                        )));
                    }
                };
                client = next_client_in_cycle(&author_client, author_family_for_auto)
                    .ok_or_else(|| {
                        LaunchErr::fail(format!(
                            "cannot resolve auto client for author: {author_client}"
                        ))
                    })?
                    .to_string();
            }
            _ => {
                return Err(LaunchErr::fail(format!(
                    "auto client requires --routing-file for role: {role}"
                )));
            }
        }
    }

    if !author_client.is_empty() && !CLIENTS.contains(&author_client.as_str()) {
        return Err(LaunchErr::fail(format!(
            "invalid author client: {author_client}"
        )));
    }

    let script_dir = fs::canonicalize(plugin_bin_dir())
        .map_err(|_| LaunchErr::fail("cannot canonicalize script directory"))?;
    let root = script_dir
        .parent()
        .and_then(|p| fs::canonicalize(p).ok())
        .ok_or_else(|| LaunchErr::fail("cannot canonicalize plugin root"))?;

    let matrix_path = root.join(format!(
        "adapters/compatibility/v{DEFAULT_COMPATIBILITY_RELEASE}.json"
    ));
    if !matrix_path.exists() {
        return Err(LaunchErr::fail("compatibility matrix is missing"));
    }
    if is_symlink_path(&matrix_path) {
        return Err(LaunchErr::fail("compatibility matrix is a symlink"));
    }
    let matrix_raw = fs::read_to_string(&matrix_path)
        .map_err(|_| LaunchErr::fail("cannot read compatibility matrix"))?;
    let matrix_json: Value = serde_json::from_str(&matrix_raw)
        .map_err(|_| LaunchErr::fail("compatibility matrix is not valid JSON"))?;
    if matrix_json.get("schema").and_then(Value::as_str) != Some("loom-compatibility-matrix/v1") {
        return Err(LaunchErr::fail("compatibility matrix schema mismatch"));
    }
    if matrix_json.get("version").and_then(Value::as_str) != Some(DEFAULT_COMPATIBILITY_RELEASE) {
        return Err(LaunchErr::fail("compatibility matrix version mismatch"));
    }

    let rk = role_key(&role);
    let profile = matrix_json
        .get("profiles")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter().find(|p| {
                p.get("consumers")
                    .and_then(Value::as_array)
                    .map(|c| c.iter().any(|item| item.as_str() == Some(rk)))
                    .unwrap_or(false)
            })
        })
        .and_then(|p| p.get("profile"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| LaunchErr::fail(format!("no profile mapped for role: {role}")))?
        .to_string();

    let model_in = if flag_model_set {
        if !valid_model(&client, &flag_model) {
            return Err(LaunchErr::fail(format!(
                "invalid --model for {client}: {flag_model}"
            )));
        }
        flag_model
    } else {
        let m = repo_field(&client, "model")?.unwrap_or_default();
        if !m.is_empty() && !valid_model(&client, &m) {
            return Err(LaunchErr::fail(format!(
                "invalid repository model for {client}: {m}"
            )));
        }
        m
    };

    let effort_in = if flag_effort_set {
        flag_effort
    } else {
        let e = repo_field(&client, "effort")?.unwrap_or_default();
        if !e.is_empty() && !valid_effort(&e) {
            return Err(LaunchErr::fail(format!(
                "invalid repository effort for {client}: {e}"
            )));
        }
        e
    };

    let mut selector = String::new();
    let mut model = String::new();
    let mut effort = String::new();
    let mut ag_model = String::new();
    let resolved_model = match client.as_str() {
        "claude" => {
            selector = matrix_field(&matrix_json, &profile, "claude", "selector")
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    LaunchErr::fail(format!("no Claude selector mapped for profile: {profile}"))
                })?;
            if model_in.is_empty() {
                selector.clone()
            } else {
                model_in
            }
        }
        "codex" => {
            model = if !model_in.is_empty() {
                model_in
            } else if let Some(m) = codex_ambient_model()? {
                m
            } else {
                matrix_field(&matrix_json, &profile, "codex", "model").unwrap_or_default()
            };
            effort = if !effort_in.is_empty() {
                effort_in
            } else if let Some(e) = codex_ambient_effort()? {
                e
            } else {
                matrix_field(&matrix_json, &profile, "codex", "effort").unwrap_or_default()
            };
            if model.is_empty() {
                return Err(LaunchErr::fail(format!(
                    "no Codex model mapped for profile: {profile}"
                )));
            }
            if effort.is_empty() {
                return Err(LaunchErr::fail(format!(
                    "no Codex effort mapped for profile: {profile}"
                )));
            }
            model.clone()
        }
        "antigravity" => {
            let ag_effort = if !effort_in.is_empty() {
                effort_in
            } else {
                match profile.as_str() {
                    "Economy" => "low".to_string(),
                    "Standard" => "medium".to_string(),
                    "Deep review" => "high".to_string(),
                    _ => {
                        return Err(LaunchErr::fail(format!(
                            "unsupported profile for Antigravity model mapping: {profile}"
                        )));
                    }
                }
            };
            ag_model = if !model_in.is_empty() {
                model_in
            } else {
                let picked =
                    agy_models()?.and_then(|models| agy_pick(&models, &profile, &ag_effort));
                match picked {
                    Some(p) if !p.is_empty() => p,
                    _ => match profile.as_str() {
                        "Economy" => "flash".to_string(),
                        "Standard" => "inherit".to_string(),
                        _ => "pro".to_string(),
                    },
                }
            };
            ag_model.clone()
        }
        _ => unreachable!(),
    };

    if matches!(role.as_str(), "planner" | "developer" | "researcher") && !routing_file.is_empty() {
        let rp = Path::new(&routing_file);
        let raw = fs::read_to_string(rp)
            .map_err(|_| LaunchErr::fail(format!("cannot update routing file: {routing_file}")))?;
        let mut val: Value = serde_json::from_str(&raw)
            .map_err(|_| LaunchErr::fail(format!("cannot update routing file: {routing_file}")))?;
        let routes = val
            .as_object_mut()
            .and_then(|o| o.get_mut("routes"))
            .and_then(Value::as_object_mut)
            .ok_or_else(|| {
                LaunchErr::fail(format!("cannot update routing file: {routing_file}"))
            })?;
        routes.insert(role.clone(), Value::String(client.clone()));
        routes.insert(
            format!("{role}-model"),
            Value::String(resolved_model.clone()),
        );
        let dir = rp.parent().ok_or_else(|| {
            LaunchErr::fail(format!("cannot update routing file: {routing_file}"))
        })?;
        let tmp = dir.join(format!("routing.tmp.{}", std::process::id()));
        let mut out = serde_json::to_string_pretty(&val)
            .map_err(|_| LaunchErr::fail(format!("cannot update routing file: {routing_file}")))?;
        out.push('\n');
        if fs::write(&tmp, out.as_bytes()).is_err() || fs::rename(&tmp, rp).is_err() {
            let _ = fs::remove_file(&tmp);
            return Err(LaunchErr::fail(format!(
                "cannot update routing file: {routing_file}"
            )));
        }
    }

    let mut cross: Option<CrossMeta> = None;
    if matches!(role.as_str(), "plan-evaluator" | "code-evaluator") {
        if require_cross_family && author_client.is_empty() {
            return Err(LaunchErr::fail(
                "cross-family evaluation required but no author client was supplied",
            ));
        }
        if !author_client.is_empty() {
            if client == author_client {
                return Err(LaunchErr::fail(format!(
                    "cross-family evaluation violation: {role} client ({client}) matches author client ({author_client})"
                )));
            }
            let author_family = match author_client.as_str() {
                "claude" => "anthropic",
                "codex" => "openai",
                "antigravity" => {
                    if author_model.is_empty()
                        || matches!(author_model.as_str(), "flash" | "inherit" | "pro")
                    {
                        return Err(LaunchErr::fail(
                            "author model must be a concrete model identifier, not an alias",
                        ));
                    }
                    model_family("antigravity", &author_model).ok_or_else(|| {
                        LaunchErr::fail(format!(
                            "cannot deterministically resolve author model family: {author_model}"
                        ))
                    })?
                }
                _ => {
                    return Err(LaunchErr::fail(format!(
                        "invalid author client: {author_client}"
                    )));
                }
            };
            let evaluator_family = model_family(&client, &resolved_model).ok_or_else(|| {
                LaunchErr::fail(format!(
                    "cannot deterministically resolve evaluator model family: {resolved_model}"
                ))
            })?;
            if evaluator_family == author_family {
                return Err(LaunchErr::fail(format!(
                    "cross-family evaluation violation: evaluator model family ({evaluator_family}) matches author model family ({author_family})"
                )));
            }
            cross = Some(CrossMeta {
                author_client,
                author_family,
                evaluator_family,
            });
        }
    }

    let cid = cold_id()?;
    let (ac, af, ef, cfv) = match cross {
        Some(c) => (
            Some(c.author_client),
            Some(c.author_family.to_string()),
            Some(c.evaluator_family.to_string()),
            Some(true),
        ),
        None => (None, None, None, None),
    };

    match client.as_str() {
        "claude" => {
            let agent_path = root.join(format!("agents/{role}.md"));
            if !agent_path.is_file() {
                return Err(LaunchErr::fail(format!("agent adapter is missing: {role}")));
            }
            let agent_model = frontmatter_field(&agent_path, "model").ok_or_else(|| {
                LaunchErr::fail(format!("agent adapter has no model field: {role}"))
            })?;
            let tools = frontmatter_field(&agent_path, "tools").ok_or_else(|| {
                LaunchErr::fail(format!("agent adapter has no tools field: {role}"))
            })?;
            if agent_model != selector {
                return Err(LaunchErr::fail(format!(
                    "agent adapter model does not match the compatibility matrix tier: {role}"
                )));
            }
            if csv_contains(&tools, "Agent") {
                return Err(LaunchErr::fail(format!(
                    "agent adapter grants the forbidden Agent capability: {role}"
                )));
            }
            let payload = LaunchPayload {
                schema: "loom-role-launch/v1",
                client,
                role,
                profile,
                cold_id: cid,
                cold: true,
                delegation: false,
                permissions: "one-level",
                author_client: ac,
                author_family: af,
                evaluator_family: ef,
                cross_family_verified: cfv,
                claude: Some(ClaudeConfig {
                    selector: resolved_model,
                    agent_capability: false,
                }),
                codex: None::<ClaudeConfig>,
                antigravity: None::<ClaudeConfig>,
            };
            println!(
                "{}",
                serde_json::to_string(&payload).expect("serialize Claude LaunchPayload")
            );
            Ok(0)
        }
        "codex" => {
            let skill_path = root.join(format!("skills/loom-{role}/SKILL.md"));
            if !skill_path.is_file() {
                return Err(LaunchErr::fail(format!(
                    "codex role skill is missing: {role}"
                )));
            }
            let schema_path = root.join("schemas/loom-role-launch-v1.schema.json");
            if !schema_path.is_file() || is_symlink_path(&schema_path) {
                return Err(LaunchErr::fail("launch descriptor schema is missing"));
            }
            let argv = vec![
                "exec".to_string(),
                "--ephemeral".to_string(),
                "--ignore-user-config".to_string(),
                "--strict-config".to_string(),
                "--disable".to_string(),
                "multi_agent".to_string(),
                "--sandbox".to_string(),
                "read-only".to_string(),
                "--model".to_string(),
                model.clone(),
                "-c".to_string(),
                format!("model_reasoning_effort={effort}"),
                "-c".to_string(),
                "tools.web_search=false".to_string(),
                format!("$loom-{role}"),
            ];
            let payload = LaunchPayload {
                schema: "loom-role-launch/v1",
                client,
                role: role.clone(),
                profile,
                cold_id: cid,
                cold: true,
                delegation: false,
                permissions: "one-level",
                author_client: ac,
                author_family: af,
                evaluator_family: ef,
                cross_family_verified: cfv,
                claude: None::<CodexConfig>,
                codex: Some(CodexConfig {
                    model,
                    effort,
                    sandbox: "read-only",
                    web_search: false,
                    argv: argv.clone(),
                }),
                antigravity: None::<CodexConfig>,
            };
            println!(
                "{}",
                serde_json::to_string(&payload).expect("serialize Codex LaunchPayload")
            );
            let _ = io::stdout().flush();

            let codex_bin = env::var("LOOM_LAUNCH_ROLE_CODEX_BIN")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "codex".to_string());
            let err = Command::new(&codex_bin)
                .args(&argv)
                .env("LOOM_LAUNCH_ROLE_ACTIVE", "1")
                .env("LOOM_ROLE", &role)
                .exec();
            Err(LaunchErr::fail(format!(
                "failed to exec {codex_bin}: {err}"
            )))
        }
        "antigravity" => {
            let roles_dir_raw = root.join("roles");
            if !roles_dir_raw.is_dir() || is_symlink_path(&roles_dir_raw) {
                return Err(LaunchErr::fail("roles directory is missing or symlinked"));
            }
            let roles_dir = fs::canonicalize(&roles_dir_raw)
                .map_err(|_| LaunchErr::fail("cannot canonicalize roles directory"))?;
            let role_path = roles_dir.join(format!("{role}.md"));
            if !role_path.is_file() || is_symlink_path(&role_path) {
                return Err(LaunchErr::fail(format!(
                    "canonical role contract is missing or symlinked: {role}"
                )));
            }
            let role_sha = sha256_file(&role_path).map_err(|_| {
                LaunchErr::fail(format!("cannot hash canonical role contract: {role}"))
            })?;
            let payload = LaunchPayload {
                schema: "loom-role-launch/v1",
                client,
                role: role.clone(),
                profile,
                cold_id: cid,
                cold: true,
                delegation: false,
                permissions: "one-level",
                author_client: ac,
                author_family: af,
                evaluator_family: ef,
                cross_family_verified: cfv,
                claude: None::<AgyConfig>,
                codex: None::<AgyConfig>,
                antigravity: Some(AgyConfig {
                    subagent_name: format!("loom-{role}"),
                    model: ag_model,
                    enable_subagent_tools: false,
                    enable_write_tools: true,
                    role_prompt_path: role_path.to_string_lossy().into_owned(),
                    role_prompt_sha256: role_sha,
                    environment: AgyEnv { loom_role: role },
                }),
            };
            println!(
                "{}",
                serde_json::to_string(&payload).expect("serialize Antigravity LaunchPayload")
            );
            Ok(0)
        }
        _ => unreachable!(),
    }
}

pub fn resolve_role_launch_in_process(
    client_arg: &str,
    role: &str,
    routing_file: &Path,
    repo_root: &Path,
) -> Result<ResolvedRoleLaunch, String> {
    if client_arg != "auto" && !CLIENTS.contains(&client_arg) {
        return Err(format!("invalid client: {client_arg}"));
    }
    if !ROLES.contains(&role) {
        return Err(format!("invalid role: {role}"));
    }
    if !routing_file.is_absolute() {
        return Err("routing file must be an absolute path".to_string());
    }
    if is_symlink_path(routing_file) {
        return Err("routing file is symlinked".to_string());
    }

    let is_author = matches!(role, "researcher" | "planner" | "developer");
    let is_eval = matches!(role, "plan-evaluator" | "code-evaluator");

    let mut rjson = if routing_file.is_file() {
        let raw = fs::read_to_string(routing_file)
            .map_err(|e| format!("cannot read routing file: {e}"))?;
        let v: Value =
            serde_json::from_str(&raw).map_err(|_| "routing file is not valid JSON".to_string())?;
        if v.get("schema").and_then(Value::as_str) != Some("loom-role-routing/v1") {
            return Err("routing file schema mismatch".to_string());
        }
        v
    } else if is_author {
        serde_json::json!({
            "schema": "loom-role-routing/v1",
            "requireCrossFamilyEval": true,
            "routes": {}
        })
    } else {
        return Err(
            "cross-family evaluation required but routing.json is missing author provenance"
                .to_string(),
        );
    };

    let mut author_client = String::new();
    let mut author_model = String::new();
    if is_eval {
        let routes = rjson.get("routes");
        let author_keys: &[&str] = match role {
            "plan-evaluator" => &["planner", "researcher"],
            "code-evaluator" => &["developer", "planner", "researcher"],
            _ => &[],
        };
        for key in author_keys {
            if let Some(ac) = routes
                .and_then(|r| r.get(*key))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                author_client = ac.to_string();
                if let Some(am) = routes
                    .and_then(|r| r.get(format!("{key}-model")))
                    .and_then(Value::as_str)
                {
                    author_model = am.to_string();
                }
                break;
            }
        }
    }

    let mut client = client_arg.to_string();
    if client == "auto" {
        if let Some(rc) = rjson
            .get("routes")
            .and_then(|r| r.get(role))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            if !CLIENTS.contains(&rc) {
                return Err(format!("invalid routed client for role {role}: {rc}"));
            }
            client = rc.to_string();
        } else if is_eval {
            if author_client.is_empty() {
                return Err(
                    "cross-family evaluation required but no author provenance found in routing.json"
                        .to_string(),
                );
            }
            let author_family_for_auto = match author_client.as_str() {
                "claude" => "anthropic",
                "codex" => "openai",
                "antigravity" => {
                    if author_model.is_empty()
                        || matches!(author_model.as_str(), "flash" | "inherit" | "pro")
                    {
                        return Err(
                            "author model must be a concrete model identifier, not an alias"
                                .to_string(),
                        );
                    }
                    model_family("antigravity", &author_model).ok_or_else(|| {
                        format!(
                            "cannot deterministically resolve author model family: {author_model}"
                        )
                    })?
                }
                _ => return Err(format!("invalid author client: {author_client}")),
            };
            client = next_client_in_cycle(&author_client, author_family_for_auto)
                .ok_or_else(|| format!("cannot resolve auto client for author: {author_client}"))?
                .to_string();
        } else {
            return Err(format!(
                "auto client requires existing route in routing.json for role: {role}"
            ));
        }
    }

    let script_dir = fs::canonicalize(plugin_bin_dir())
        .map_err(|_| "cannot canonicalize script directory".to_string())?;
    let root = script_dir
        .parent()
        .and_then(|p| fs::canonicalize(p).ok())
        .ok_or_else(|| "cannot canonicalize plugin root".to_string())?;

    let matrix_path = root.join(format!(
        "adapters/compatibility/v{DEFAULT_COMPATIBILITY_RELEASE}.json"
    ));
    if !matrix_path.exists() || is_symlink_path(&matrix_path) {
        return Err("compatibility matrix is missing or symlinked".to_string());
    }
    let matrix_raw = fs::read_to_string(&matrix_path)
        .map_err(|_| "cannot read compatibility matrix".to_string())?;
    let matrix_json: Value = serde_json::from_str(&matrix_raw)
        .map_err(|_| "compatibility matrix is not valid JSON".to_string())?;

    let rk = role_key(role);
    let profile = matrix_json
        .get("profiles")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter().find(|p| {
                p.get("consumers")
                    .and_then(Value::as_array)
                    .map(|c| c.iter().any(|item| item.as_str() == Some(rk)))
                    .unwrap_or(false)
            })
        })
        .and_then(|p| p.get("profile"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("no profile mapped for role: {role}"))?
        .to_string();

    let model_in = repo_field_at(repo_root, &client, "model")
        .map_err(|e| e.msg.unwrap_or_else(|| "repo model error".to_string()))?
        .unwrap_or_default();
    if !model_in.is_empty() && !valid_model(&client, &model_in) {
        return Err(format!("invalid repository model for {client}: {model_in}"));
    }
    let effort_in = repo_field_at(repo_root, &client, "effort")
        .map_err(|e| e.msg.unwrap_or_else(|| "repo effort error".to_string()))?
        .unwrap_or_default();
    if !effort_in.is_empty() && !valid_effort(&effort_in) {
        return Err(format!(
            "invalid repository effort for {client}: {effort_in}"
        ));
    }

    let (resolved_model, resolved_effort) = match client.as_str() {
        "claude" => {
            let sel = matrix_field(&matrix_json, &profile, "claude", "selector")
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("no Claude selector mapped for profile: {profile}"))?;
            let m = if model_in.is_empty() { sel } else { model_in };
            (m, effort_in)
        }
        "codex" => {
            let m = if !model_in.is_empty() {
                model_in
            } else if let Some(amb) =
                codex_ambient_model().map_err(|e| e.msg.unwrap_or_default())?
            {
                amb
            } else {
                matrix_field(&matrix_json, &profile, "codex", "model").unwrap_or_default()
            };
            let ef = if !effort_in.is_empty() {
                effort_in
            } else if let Some(amb) =
                codex_ambient_effort().map_err(|e| e.msg.unwrap_or_default())?
            {
                amb
            } else {
                matrix_field(&matrix_json, &profile, "codex", "effort").unwrap_or_default()
            };
            if m.is_empty() || ef.is_empty() {
                return Err(format!(
                    "missing Codex model or effort for profile: {profile}"
                ));
            }
            (m, ef)
        }
        "antigravity" => {
            let ag_effort = if !effort_in.is_empty() {
                effort_in
            } else {
                match profile.as_str() {
                    "Economy" => "low".to_string(),
                    "Standard" => "medium".to_string(),
                    "Deep review" => "high".to_string(),
                    _ => {
                        return Err(format!(
                            "unsupported profile for Antigravity model mapping: {profile}"
                        ));
                    }
                }
            };
            let m = if !model_in.is_empty() {
                model_in
            } else if let Some(picked) = agy_models()
                .map_err(|e| e.msg.unwrap_or_default())?
                .and_then(|models| agy_pick(&models, &profile, &ag_effort))
            {
                picked
            } else {
                matrix_field(&matrix_json, &profile, "antigravity", "model").unwrap_or_default()
            };
            if m.is_empty() || matches!(m.as_str(), "flash" | "inherit" | "pro") {
                return Err(format!(
                    "missing concrete Antigravity model for profile: {profile}"
                ));
            }
            (m, ag_effort)
        }
        _ => unreachable!(),
    };

    if is_author {
        let routes = rjson
            .as_object_mut()
            .and_then(|o| o.get_mut("routes"))
            .and_then(Value::as_object_mut)
            .ok_or_else(|| "cannot update routing file routes object".to_string())?;
        routes.insert(role.to_string(), Value::String(client.clone()));
        routes.insert(
            format!("{role}-model"),
            Value::String(resolved_model.clone()),
        );
        atomic_write_json(routing_file, &rjson)?;
    }

    let mut ac_out = None;
    let mut af_out = None;
    let mut ef_out = None;
    let mut cfv_out = None;
    if is_eval {
        if author_client.is_empty() {
            return Err(
                "cross-family evaluation required but no author client was supplied".to_string(),
            );
        }
        if client == author_client {
            return Err(format!(
                "cross-family evaluation violation: {role} client ({client}) matches author client ({author_client})"
            ));
        }
        let author_family = match author_client.as_str() {
            "claude" => "anthropic",
            "codex" => "openai",
            "antigravity" => model_family("antigravity", &author_model).ok_or_else(|| {
                format!("cannot deterministically resolve author model family: {author_model}")
            })?,
            _ => return Err(format!("invalid author client: {author_client}")),
        };
        let evaluator_family = model_family(&client, &resolved_model).ok_or_else(|| {
            format!("cannot deterministically resolve evaluator model family: {resolved_model}")
        })?;
        if evaluator_family == author_family {
            return Err(format!(
                "cross-family evaluation violation: evaluator model family ({evaluator_family}) matches author model family ({author_family})"
            ));
        }
        ac_out = Some(author_client);
        af_out = Some(author_family.to_string());
        ef_out = Some(evaluator_family.to_string());
        cfv_out = Some(true);
    }

    let roles_dir_raw = root.join("roles");
    let roles_dir = fs::canonicalize(&roles_dir_raw)
        .map_err(|_| "cannot canonicalize roles directory".to_string())?;
    let role_path = roles_dir.join(format!("{role}.md"));
    if !role_path.is_file() || is_symlink_path(&role_path) {
        return Err(format!(
            "canonical role contract is missing or symlinked: {role}"
        ));
    }

    let cid = cold_id().map_err(|e| e.msg.unwrap_or_default())?;
    Ok(ResolvedRoleLaunch {
        client,
        role: role.to_string(),
        profile,
        cold_id: cid,
        model: resolved_model,
        effort: resolved_effort,
        role_prompt_path: role_path.to_string_lossy().into_owned(),
        author_client: ac_out,
        author_family: af_out,
        evaluator_family: ef_out,
        cross_family_verified: cfv_out,
    })
}

pub fn main(args: &[String]) -> i32 {
    match run_launch(args) {
        Ok(rc) => rc,
        Err(LaunchErr { code: 1, .. }) => {
            usage();
            1
        }
        Err(LaunchErr { code, msg }) => {
            if let Some(m) = msg {
                eprintln!("loom-launch-role: {m}");
            }
            code
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_family_maps_all_four_providers_and_rejects_aliases() {
        assert_eq!(model_family("claude", "haiku"), Some("anthropic"));
        assert_eq!(model_family("codex", "gpt-6.1-sol"), Some("openai"));
        assert_eq!(
            model_family("antigravity", "claude-3-7-sonnet"),
            Some("anthropic")
        );
        assert_eq!(model_family("antigravity", "gpt-6.1-terra"), Some("openai"));
        assert_eq!(
            model_family("antigravity", "gemini-4-argon-medium"),
            Some("google")
        );
        assert_eq!(model_family("antigravity", "gpt-oss-12b"), Some("oss"));
        assert_eq!(model_family("antigravity", "inherit"), None);
        assert_eq!(model_family("antigravity", "flash"), None);
        assert_eq!(model_family("antigravity", "pro"), None);
    }

    #[test]
    fn natural_version_sort_prefers_newer_versions() {
        let models = vec![
            "claude-opus-5-9-high".to_string(),
            "claude-opus-5-10-high".to_string(),
            "claude-opus-5-5-low".to_string(),
        ];
        assert_eq!(
            agy_pick(&models, "Deep review", "high").as_deref(),
            Some("claude-opus-5-10-high")
        );
    }

    #[test]
    fn frontmatter_and_cold_id_work() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let agent = root.join("plugins/loom/agents/researcher.md");
        assert_eq!(frontmatter_field(&agent, "model").as_deref(), Some("haiku"));
        let tools = frontmatter_field(&agent, "tools").unwrap();
        assert!(!csv_contains(&tools, "Agent"));
        let id1 = cold_id().unwrap();
        let id2 = cold_id().unwrap();
        assert_ne!(id1, id2);
    }

    #[test]
    fn in_process_launch_rotates_cross_family_via_routing_file() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let tmp = std::env::temp_dir().join(format!("loom-lr-ut-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let routing = tmp.join("routing.json");

        let dev = resolve_role_launch_in_process("codex", "developer", &routing, &root).unwrap();
        assert_eq!(dev.client, "codex");
        assert!(routing.is_file());

        let eval =
            resolve_role_launch_in_process("auto", "code-evaluator", &routing, &root).unwrap();
        assert_eq!(eval.client, "claude");
        assert_eq!(eval.author_family.as_deref(), Some("openai"));
        assert_eq!(eval.evaluator_family.as_deref(), Some("anthropic"));
        assert_eq!(eval.cross_family_verified, Some(true));

        let _ = fs::remove_dir_all(&tmp);
    }
}
