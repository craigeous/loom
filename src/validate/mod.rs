pub mod markdown;
pub mod schema;
pub mod yaml;

use regex::Regex;
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use crate::util::{run_git, run_git_raw, sha256_bytes};
use schema::{CompiledSchema, deep_equal, json_type};

const USAGE_TEXT: &str = "usage: validate-repository [--root PATH] (--metadata|--links|--all) [--baseline REF] [--release VERSION]";

const INDEPENDENT_EVALUATION_CLAIM: &str =
    "independent cold-agent evaluation with controlled inputs";
const CLIENT_VISIBLE_CLAIM_SURFACES: &[&str] = &[
    "README.md",
    ".claude-plugin/marketplace.json",
    ".agents/plugins/marketplace.json",
    "plugins/loom/.claude-plugin/plugin.json",
    "plugins/loom/.codex-plugin/plugin.json",
];
const ALLOWLIST_PATH: &str = "scripts/validation/relative-link-allowlist.txt";
const PROBLEM_DOCUMENT: &str = ".docs/repository-improvement-plan.md";
const HANDOFF_LINE_CAP: usize = 150;
const THIN_ADAPTER_MAX_LINES: usize = 20;

const MIT_LICENSE: &str = "\
MIT License

Copyright (c) 2026 Craig Pfeiffer

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the \"Software\"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED \"AS IS\", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Metadata,
    Links,
    All,
}

impl Mode {
    fn as_str(self) -> &'static str {
        match self {
            Mode::Metadata => "metadata",
            Mode::Links => "links",
            Mode::All => "all",
        }
    }
}

#[derive(Debug, Clone)]
enum JsonCache {
    Ok(Value),
    Fail,
}

#[derive(Debug, Clone)]
struct EvalRecord {
    relative: String,
    identity: String,
    round: usize,
    verdict: String,
    non_merits: bool,
    plan_eval: bool,
    reset_text: String,
    commit: Option<String>,
    sha: Option<String>,
}

#[derive(Debug, Clone)]
struct DocArtifact {
    relative: String,
    kind: &'static str,
    status: Option<String>,
    archived: bool,
}

#[derive(Debug, Clone)]
struct BaselineArtifact {
    relative: String,
    status: String,
    archived: bool,
}

struct Validator {
    root: PathBuf,
    mode: Mode,
    baseline_commit: Option<String>,
    release_version: Option<String>,
    files: Vec<String>,
    json_cache: HashMap<String, JsonCache>,
    compiled_schemas: HashMap<String, Option<CompiledSchema>>,
    diagnostics: Vec<String>,
    unsafe_reports: HashSet<String>,
    allowlist: BTreeMap<String, String>,
    rule_exceptions: BTreeMap<String, String>,
    rule_exceptions_used: HashSet<String>,
    evaluation_records: Vec<EvalRecord>,
    notes_stderr: Vec<String>,
    first_parent_pos: OnceLock<HashMap<String, usize>>,
    commit_cache: RefCell<HashMap<String, Option<String>>>,
    ancestor_cache: RefCell<HashMap<(String, String), bool>>,
}

impl Validator {
    fn new(
        root: PathBuf,
        mode: Mode,
        baseline_commit: Option<String>,
        release_version: Option<String>,
    ) -> Self {
        let mut v = Self {
            root,
            mode,
            baseline_commit,
            release_version,
            files: Vec::new(),
            json_cache: HashMap::new(),
            compiled_schemas: HashMap::new(),
            diagnostics: Vec::new(),
            unsafe_reports: HashSet::new(),
            allowlist: BTreeMap::new(),
            rule_exceptions: BTreeMap::new(),
            rule_exceptions_used: HashSet::new(),
            evaluation_records: Vec::new(),
            notes_stderr: Vec::new(),
            first_parent_pos: OnceLock::new(),
            commit_cache: RefCell::new(HashMap::new()),
            ancestor_cache: RefCell::new(HashMap::new()),
        };
        v.files = v.discover();
        v
    }

    fn report(&mut self, file: &str, msg: &str) {
        self.diagnostics.push(format!("{file}: {msg}"));
    }

    fn report_unsafe(&mut self, rel: &str, msg: &str) {
        let key = format!("{rel}\0{msg}");
        if self.unsafe_reports.insert(key) {
            self.report(rel, msg);
        }
    }

    fn rule_report(&mut self, file: &str, rule: &str, msg: &str) {
        let key = format!("{file}\trule:{rule}");
        if self.rule_exceptions.contains_key(&key) {
            self.rule_exceptions_used.insert(key);
        } else {
            self.report(file, &format!("{msg} [{rule}]"));
        }
    }

    fn git_bytes(&self, args: &[&str]) -> Result<Vec<u8>, i32> {
        let (code, bytes, _) = run_git_raw(&self.root, args);
        if code == 0 { Ok(bytes) } else { Err(code) }
    }

    fn git_utf8(&self, args: &[&str]) -> Result<String, i32> {
        let bytes = self.git_bytes(args)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn safe_node(
        &mut self,
        relative: &str,
        report_missing: bool,
        regular_file: bool,
    ) -> Option<(PathBuf, fs::Metadata)> {
        if relative.is_empty() || relative.contains('\0') || relative.starts_with('/') {
            self.report_unsafe(relative, "unsafe path is not a repository-relative name");
            return None;
        }
        let lexical = normalize_lexical(&self.root.join(relative));
        if !is_inside(&self.root, &lexical) {
            self.report_unsafe(relative, "unsafe path escapes repository root");
            return None;
        }
        let rel_from_root = lexical.strip_prefix(&self.root).ok()?;
        let mut cursor = self.root.clone();
        for comp in rel_from_root.components() {
            if let Component::Normal(c) = comp {
                cursor.push(c);
                let st = match fs::symlink_metadata(&cursor) {
                    Ok(m) => m,
                    Err(e) => {
                        if e.kind() == io::ErrorKind::NotFound {
                            if report_missing {
                                self.report(relative, "required file is missing");
                            }
                            return None;
                        }
                        self.report_unsafe(relative, &format!("cannot inspect path safely ({e})"));
                        return None;
                    }
                };
                if st.file_type().is_symlink() {
                    let rel_sym = cursor
                        .strip_prefix(&self.root)
                        .map(|p| p.to_string_lossy().replace('\\', "/"))
                        .unwrap_or_else(|_| relative.to_string());
                    self.report_unsafe(
                        relative,
                        &format!("unsafe path contains symlink: {rel_sym}"),
                    );
                    return None;
                }
            }
        }
        let physical = match fs::canonicalize(&lexical) {
            Ok(p) => p,
            Err(e) => {
                if report_missing {
                    self.report(relative, &format!("cannot resolve path safely ({e})"));
                }
                return None;
            }
        };
        if !is_inside(&self.root, &physical) {
            self.report_unsafe(relative, "unsafe physical path escapes repository root");
            return None;
        }
        let meta = match fs::symlink_metadata(&physical) {
            Ok(m) => m,
            Err(e) => {
                self.report_unsafe(relative, &format!("cannot inspect physical path ({e})"));
                return None;
            }
        };
        if regular_file && !meta.is_file() {
            self.report_unsafe(relative, "unsafe input is not a regular file");
            return None;
        }
        Some((physical, meta))
    }

    fn read_text(&mut self, relative: &str) -> Option<String> {
        let (physical, _) = self.safe_node(relative, true, true)?;
        match fs::read_to_string(&physical) {
            Ok(t) => Some(t),
            Err(e) => {
                self.report(relative, &format!("cannot read file safely ({e})"));
                None
            }
        }
    }

    fn read_bytes(&mut self, relative: &str) -> Option<Vec<u8>> {
        let (physical, _) = self.safe_node(relative, true, true)?;
        match fs::read(&physical) {
            Ok(b) => Some(b),
            Err(e) => {
                self.report(relative, &format!("cannot read file safely ({e})"));
                None
            }
        }
    }

    fn discover(&mut self) -> Vec<String> {
        let mut has_root_git_marker = false;
        match fs::symlink_metadata(self.root.join(".git")) {
            Ok(marker) => {
                has_root_git_marker = true;
                if !marker.is_file() && !marker.is_dir() {
                    self.report(
                        ".",
                        "unsafe Git root marker is not a regular file or directory",
                    );
                    return Vec::new();
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                self.report(".", &format!("cannot inspect Git root marker safely ({e})"));
                return Vec::new();
            }
        }

        let top_res = run_git(&self.root, &["rev-parse", "--show-toplevel"]);
        if top_res.code != 0 {
            if has_root_git_marker {
                self.report(
                    ".",
                    &format!("tracked Git discovery failed closed ({})", top_res.code),
                );
                return Vec::new();
            }
        } else if !top_res.stdout.is_empty() {
            let Ok(canon_top) = fs::canonicalize(&top_res.stdout) else {
                self.report(".", "cannot canonicalize detected Git root");
                return Vec::new();
            };
            if canon_top == self.root {
                let (ls_code, ls_bytes, _) = run_git_raw(&self.root, &["ls-files", "-z"]);
                if ls_code != 0 {
                    self.report(
                        ".",
                        &format!("tracked Git discovery failed closed ({ls_code})"),
                    );
                    return Vec::new();
                }
                let mut tracked: Vec<String> = ls_bytes
                    .split(|b| *b == 0)
                    .filter(|s| !s.is_empty())
                    .map(|s| String::from_utf8_lossy(s).into_owned())
                    .collect();
                tracked.sort();
                return tracked;
            }
            if has_root_git_marker {
                self.report(
                    ".",
                    "Git root marker does not resolve to the explicit canonical root",
                );
                return Vec::new();
            }
        }

        let mut found = Vec::new();
        walk_non_git(&self.root, &self.root, &mut found);
        found.sort();
        found
    }

    fn read_json(&mut self, relative: &str) -> Option<Value> {
        if let Some(cached) = self.json_cache.get(relative) {
            return match cached {
                JsonCache::Ok(v) => Some(v.clone()),
                JsonCache::Fail => None,
            };
        }
        let Some(text) = self.read_text(relative) else {
            self.json_cache
                .insert(relative.to_string(), JsonCache::Fail);
            return None;
        };
        match serde_json::from_str::<Value>(&text) {
            Ok(v) => {
                self.json_cache
                    .insert(relative.to_string(), JsonCache::Ok(v.clone()));
                Some(v)
            }
            Err(e) => {
                self.report(relative, &format!("invalid JSON: {e}"));
                self.json_cache
                    .insert(relative.to_string(), JsonCache::Fail);
                None
            }
        }
    }

    fn get_or_compile_schema(&mut self, schema_path: &str) -> Option<CompiledSchema> {
        if let Some(entry) = self.compiled_schemas.get(schema_path) {
            return entry.clone();
        }
        let Some(schema_val) = self.read_json(schema_path) else {
            self.compiled_schemas.insert(schema_path.to_string(), None);
            return None;
        };
        if !schema_val.is_object() {
            self.report(
                schema_path,
                &format!(
                    "invalid JSON Schema: expected object, got {}",
                    json_type(&schema_val)
                ),
            );
            self.compiled_schemas.insert(schema_path.to_string(), None);
            return None;
        }
        match CompiledSchema::compile(&schema_val) {
            Ok(cs) => {
                self.compiled_schemas
                    .insert(schema_path.to_string(), Some(cs.clone()));
                Some(cs)
            }
            Err(e) => {
                self.report(schema_path, &format!("invalid JSON Schema: {e}"));
                self.compiled_schemas.insert(schema_path.to_string(), None);
                None
            }
        }
    }

    fn validate_value(&mut self, target: &str, value: &Value, schema_path: &str) -> bool {
        let Some(cs) = self.get_or_compile_schema(schema_path) else {
            return false;
        };
        let errors = cs.validate(value);
        if errors.is_empty() {
            return true;
        }
        for (ptr, msg) in errors {
            let shown_ptr = if ptr.is_empty() { "/" } else { ptr.as_str() };
            self.report(target, &format!("schema {shown_ptr} {msg}"));
        }
        false
    }

    fn validate_json(&mut self, target: &str, schema_path: &str) -> bool {
        if self.safe_node(target, true, true).is_none() {
            return false;
        }
        if self.safe_node(schema_path, true, true).is_none() {
            self.report(
                target,
                &format!("schema reference is missing or unsafe: {schema_path}"),
            );
            return false;
        }
        let Some(val) = self.read_json(target) else {
            return false;
        };
        if !self.compiled_schemas.contains_key(schema_path) {
            // Ensure schema is valid JSON/object too
            if self.read_json(schema_path).is_none() {
                return false;
            }
        }
        self.validate_value(target, &val, schema_path)
    }

    fn parse_frontmatter(&mut self, relative: &str) -> Option<Value> {
        let text = self.read_text(relative)?;
        if !text.starts_with("---\n") {
            self.report(relative, "missing YAML frontmatter");
            return None;
        }
        let Some(rel_end) = text[4..].find("\n---\n") else {
            self.report(relative, "unterminated YAML frontmatter");
            return None;
        };
        let body = &text[4..4 + rel_end];
        match yaml::parse_yaml_mapping(body) {
            Ok(v) => Some(v),
            Err(e) => {
                self.report(relative, &format!("invalid YAML frontmatter: {e}"));
                None
            }
        }
    }

    fn load_allowlist(&mut self) {
        let Some(text) = self.read_text(ALLOWLIST_PATH) else {
            return;
        };
        let mut seen = BTreeMap::new();
        for (idx, raw_line) in text.split('\n').enumerate() {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let fields: Vec<&str> = line.split('\t').collect();
            if fields.len() != 3 || fields.iter().any(|f| f.is_empty()) {
                self.report(
                    ALLOWLIST_PATH,
                    &format!("malformed allowlist record at line {}", idx + 1),
                );
                continue;
            }
            let key = format!("{}\t{}", fields[0], fields[1]);
            use std::collections::btree_map::Entry;
            match seen.entry(key) {
                Entry::Occupied(e) => {
                    let dup_key = e.key().clone();
                    self.report(
                        ALLOWLIST_PATH,
                        &format!("duplicate allowlist record at line {}: {dup_key}", idx + 1),
                    );
                }
                Entry::Vacant(e) => {
                    e.insert(fields[2].to_string());
                }
            }
        }
        for (k, reason) in seen {
            if k.split('\t').nth(1).is_some_and(|t| t.starts_with("rule:")) {
                self.rule_exceptions.insert(k, reason);
            } else {
                self.allowlist.insert(k, reason);
            }
        }
    }

    fn validate_client_visible_claims(&mut self) -> bool {
        let mut valid = true;
        let mut surfaces: Vec<String> = CLIENT_VISIBLE_CLAIM_SURFACES
            .iter()
            .map(|s| s.to_string())
            .collect();
        for f in &self.files {
            if (f.starts_with("plugins/loom/adapters/fixtures/v0.2.0/metadata/")
                || f.starts_with("plugins/loom/adapters/fixtures/v0.3.0/metadata/")
                || f.starts_with("plugins/loom/adapters/fixtures/v0.4.0/metadata/")
                || f.starts_with("plugins/loom/adapters/fixtures/v0.4.1/metadata/"))
                && f.ends_with(".json")
            {
                surfaces.push(f.clone());
            }
        }
        surfaces.sort();
        surfaces.dedup();

        for rel in surfaces {
            if rel.ends_with(".json") {
                if let Some(val) = self.read_json(&rel)
                    && has_unqualified_claim_in_json(&val)
                {
                    self.report(
                        &rel,
                        &format!(
                            "prohibited unqualified evaluation claim; use '{INDEPENDENT_EVALUATION_CLAIM}'"
                        ),
                    );
                    valid = false;
                }
            } else if let Some(text) = self.read_text(&rel)
                && has_unqualified_claim_in_str(&text)
            {
                self.report(
                    &rel,
                    &format!(
                        "prohibited unqualified evaluation claim; use '{INDEPENDENT_EVALUATION_CLAIM}'"
                    ),
                );
                valid = false;
            }
        }
        valid
    }

    fn validate_thin_adapters(&mut self) -> bool {
        let mut valid = true;
        let tracked = self.files.clone();
        for rel in tracked {
            let Some((pointer, _)) = match_thin_adapter(&rel) else {
                continue;
            };
            let Some(text) = self.read_text(&rel) else {
                continue;
            };
            let line_count = text.split('\n').count();
            if line_count > THIN_ADAPTER_MAX_LINES {
                self.report(
                    &rel,
                    &format!(
                        "thin adapter exceeds {THIN_ADAPTER_MAX_LINES} lines ({line_count}); a client adapter must route to its shared canonical body, not copy it"
                    ),
                );
                valid = false;
            }
            if !text.contains(&pointer) {
                self.report(
                    &rel,
                    &format!(
                        "thin adapter does not route to its shared canonical body: missing reference to {pointer}"
                    ),
                );
                valid = false;
            } else {
                let target_rel = format!("plugins/loom/{pointer}");
                if self.safe_node(&target_rel, false, true).is_none() {
                    self.report(
                        &rel,
                        &format!(
                            "thin adapter routes to a shared canonical body that does not exist: {pointer}"
                        ),
                    );
                    valid = false;
                }
            }
        }
        valid
    }

    fn validate_metadata(&mut self) {
        let mut structurally_valid = true;
        let json_files: Vec<String> = self
            .files
            .iter()
            .filter(|f| f.ends_with(".json"))
            .cloned()
            .collect();
        for rel in &json_files {
            if self.read_json(rel).is_none() {
                structurally_valid = false;
            }
        }

        if !self.validate_client_visible_claims() {
            structurally_valid = false;
        }
        if !self.validate_thin_adapters() {
            structurally_valid = false;
        }

        let authorized_catalogs: HashSet<&str> = [
            ".claude-plugin/marketplace.json",
            ".agents/plugins/marketplace.json",
            "plugins/loom/adapters/fixtures/v0.2.0/metadata/claude-marketplace.json",
            "plugins/loom/adapters/fixtures/v0.2.0/metadata/codex-marketplace.json",
        ]
        .into_iter()
        .collect();
        for rel in &json_files {
            if let Some(val) = self.read_json(rel)
                && is_catalog_shaped(&val)
                && !authorized_catalogs.contains(rel.as_str())
            {
                self.report(
                    rel,
                    "catalog-shaped JSON is not at an authorized live or release-fixture path",
                );
                structurally_valid = false;
            }
        }

        let schema_files: Vec<String> = self
            .files
            .iter()
            .filter(|f| f.ends_with(".schema.json"))
            .cloned()
            .collect();
        for rel in &schema_files {
            if self.get_or_compile_schema(rel).is_none() {
                structurally_valid = false;
            }
        }

        let schema_bindings = [
            (
                "plugins/loom/.claude-plugin/plugin.json",
                "scripts/schemas/claude-plugin-2.1.216.schema.json",
            ),
            (
                ".claude-plugin/marketplace.json",
                "scripts/schemas/claude-marketplace-2.1.216.schema.json",
            ),
            (
                "plugins/loom/.codex-plugin/plugin.json",
                "scripts/schemas/codex-plugin-0.144.6.schema.json",
            ),
            (
                ".agents/plugins/marketplace.json",
                "scripts/schemas/codex-marketplace-0.144.6.schema.json",
            ),
            (
                "plugins/loom/adapters/compatibility/v0.2.0.json",
                "plugins/loom/schemas/loom-compatibility-matrix-v1.schema.json",
            ),
            (
                "plugins/loom/adapters/compatibility/v0.3.0.json",
                "plugins/loom/schemas/loom-compatibility-matrix-v1.schema.json",
            ),
            (
                "plugins/loom/adapters/compatibility/v0.4.0.json",
                "plugins/loom/schemas/loom-compatibility-matrix-v1.schema.json",
            ),
            (
                "plugins/loom/adapters/compatibility/v0.4.1.json",
                "plugins/loom/schemas/loom-compatibility-matrix-v1.schema.json",
            ),
            (
                "plugins/loom/adapters/roots/claude-plugin-root-v1.json",
                "plugins/loom/schemas/loom-installed-root-binding-v1.schema.json",
            ),
            (
                "plugins/loom/adapters/roots/codex-skill-source-v1.json",
                "plugins/loom/schemas/loom-installed-root-binding-v1.schema.json",
            ),
            (
                "plugins/loom/adapters/roots/antigravity-plugin-root-v1.json",
                "plugins/loom/schemas/loom-installed-root-binding-v1.schema.json",
            ),
            (
                "plugins/loom/adapters/hosts/hc-host-v1.json",
                "plugins/loom/schemas/loom-host-binding-v1.schema.json",
            ),
            (
                "plugins/loom/adapters/hosts/orca-host-v1.json",
                "plugins/loom/schemas/loom-host-binding-v1.schema.json",
            ),
        ];
        let mut schema_results: HashMap<&str, bool> = HashMap::new();
        for (target, schema_path) in schema_bindings {
            let valid = self.validate_json(target, schema_path);
            schema_results.insert(target, valid);
            if !valid {
                structurally_valid = false;
            }
        }

        let dogfood_evidence = ".docs/evaluations/macos-dual-client-dogfood-evidence.json";
        if self.safe_node(dogfood_evidence, false, true).is_some()
            && !self.validate_json(
                dogfood_evidence,
                "plugins/loom/schemas/loom-dogfood-evidence-v1.schema.json",
            )
        {
            structurally_valid = false;
        }

        if !self.validate_release_evidence_chain() {
            structurally_valid = false;
        }

        if let Some(readme) = self.read_text("README.md") {
            static FLOOR_RE: OnceLock<Regex> = OnceLock::new();
            let re = FLOOR_RE.get_or_init(|| {
                Regex::new(r"The exact supported client floors are\s+Claude Code 2\.1\.216 and Codex CLI 0\.144\.6\.").unwrap()
            });
            if !re.is_match(&readme) {
                self.report(
                    "README.md",
                    "missing exact supported client-floor statement: Claude Code 2.1.216 and Codex CLI 0.144.6",
                );
                structurally_valid = false;
            }
        }

        let v041_fixtures = [
            (
                "plugins/loom/adapters/fixtures/v0.4.1/metadata/claude-manifest.json",
                "plugins/loom/.claude-plugin/plugin.json",
                "scripts/schemas/claude-plugin-2.1.216.schema.json",
            ),
            (
                "plugins/loom/adapters/fixtures/v0.4.1/metadata/codex-manifest.json",
                "plugins/loom/.codex-plugin/plugin.json",
                "scripts/schemas/codex-plugin-0.144.6.schema.json",
            ),
            (
                "plugins/loom/adapters/fixtures/v0.4.1/metadata/compatibility.json",
                "plugins/loom/adapters/compatibility/v0.4.1.json",
                "plugins/loom/schemas/loom-compatibility-matrix-v1.schema.json",
            ),
        ];
        for (fixture, live, schema_path) in v041_fixtures {
            if !self.validate_json(fixture, schema_path) {
                structurally_valid = false;
                continue;
            }
            if !schema_results.get(live).copied().unwrap_or(false) {
                continue;
            }
            if let (Some(left), Some(right)) = (self.read_json(fixture), self.read_json(live))
                && !deep_equal(&left, &right)
            {
                self.report(fixture, &format!("release fixture differs from {live}"));
            }
        }

        let historical_fixtures = [
            (
                "plugins/loom/adapters/fixtures/v0.4.0/metadata/claude-manifest.json",
                "scripts/schemas/claude-plugin-2.1.216.schema.json",
            ),
            (
                "plugins/loom/adapters/fixtures/v0.4.0/metadata/codex-manifest.json",
                "scripts/schemas/codex-plugin-0.144.6.schema.json",
            ),
            (
                "plugins/loom/adapters/fixtures/v0.4.0/metadata/compatibility.json",
                "plugins/loom/schemas/loom-compatibility-matrix-v1.schema.json",
            ),
            (
                "plugins/loom/adapters/fixtures/v0.4.0/metadata/host-hc.json",
                "plugins/loom/schemas/loom-host-binding-v1.schema.json",
            ),
            (
                "plugins/loom/adapters/fixtures/v0.4.0/metadata/host-orca.json",
                "plugins/loom/schemas/loom-host-binding-v1.schema.json",
            ),
            (
                "plugins/loom/adapters/fixtures/v0.4.0/metadata/root-antigravity.json",
                "plugins/loom/schemas/loom-installed-root-binding-v1.schema.json",
            ),
            (
                "plugins/loom/adapters/fixtures/v0.3.0/metadata/claude-manifest.json",
                "scripts/schemas/claude-plugin-2.1.216.schema.json",
            ),
            (
                "plugins/loom/adapters/fixtures/v0.3.0/metadata/codex-manifest.json",
                "scripts/schemas/codex-plugin-0.144.6.schema.json",
            ),
            (
                "plugins/loom/adapters/fixtures/v0.3.0/metadata/compatibility.json",
                "plugins/loom/schemas/loom-compatibility-matrix-v1.schema.json",
            ),
            (
                "plugins/loom/adapters/fixtures/v0.3.0/metadata/host-hc.json",
                "plugins/loom/schemas/loom-host-binding-v1.schema.json",
            ),
            (
                "plugins/loom/adapters/fixtures/v0.3.0/metadata/host-orca.json",
                "plugins/loom/schemas/loom-host-binding-v1.schema.json",
            ),
            (
                "plugins/loom/adapters/fixtures/v0.3.0/metadata/root-antigravity.json",
                "plugins/loom/schemas/loom-installed-root-binding-v1.schema.json",
            ),
            (
                "plugins/loom/adapters/fixtures/v0.2.0/metadata/claude-manifest.json",
                "scripts/schemas/claude-plugin-2.1.216.schema.json",
            ),
            (
                "plugins/loom/adapters/fixtures/v0.2.0/metadata/claude-marketplace.json",
                "scripts/schemas/claude-marketplace-2.1.216.schema.json",
            ),
            (
                "plugins/loom/adapters/fixtures/v0.2.0/metadata/codex-manifest.json",
                "scripts/schemas/codex-plugin-0.144.6.schema.json",
            ),
            (
                "plugins/loom/adapters/fixtures/v0.2.0/metadata/codex-marketplace.json",
                "scripts/schemas/codex-marketplace-0.144.6.schema.json",
            ),
            (
                "plugins/loom/adapters/fixtures/v0.2.0/metadata/compatibility.json",
                "plugins/loom/schemas/loom-compatibility-matrix-v1.schema.json",
            ),
            (
                "plugins/loom/adapters/fixtures/v0.2.0/metadata/claude-root.json",
                "plugins/loom/schemas/loom-installed-root-binding-v1.schema.json",
            ),
            (
                "plugins/loom/adapters/fixtures/v0.2.0/metadata/codex-root.json",
                "plugins/loom/schemas/loom-installed-root-binding-v1.schema.json",
            ),
        ];
        for (fixture, schema_path) in historical_fixtures {
            if !self.validate_json(fixture, schema_path) {
                structurally_valid = false;
            }
        }

        let mut names: HashMap<&'static str, HashMap<String, String>> = HashMap::from([
            ("command", HashMap::new()),
            ("agent", HashMap::new()),
            ("skill", HashMap::new()),
            ("antigravitySkill", HashMap::new()),
        ]);
        let tracked = self.files.clone();
        for rel in tracked {
            let Some((schema_path, kind)) = match_frontmatter_schema(&rel) else {
                continue;
            };
            let Some(val) = self.parse_frontmatter(&rel) else {
                continue;
            };
            self.validate_value(&rel, &val, schema_path);
            let comp_name = val
                .get("name")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or_else(|| {
                    if kind == "command" {
                        Path::new(&rel)
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .map(|s| s.to_string())
                    } else {
                        None
                    }
                });
            if let Some(cname) = comp_name {
                let bucket = names.get_mut(kind).unwrap();
                if let Some(prev) = bucket.get(&cname) {
                    self.report(
                        &rel,
                        &format!("duplicate {kind} name '{cname}' (also {prev})"),
                    );
                } else {
                    bucket.insert(cname, rel);
                }
            }
        }

        if structurally_valid {
            self.semantic_metadata();
        }
        self.validate_host_binding();
        self.validate_antigravity_root();
    }

    fn semantic_metadata(&mut self) {
        let claude_m = self.read_json("plugins/loom/.claude-plugin/plugin.json");
        let codex_m = self.read_json("plugins/loom/.codex-plugin/plugin.json");
        let claude_cat = self.read_json(".claude-plugin/marketplace.json");
        let codex_cat = self.read_json(".agents/plugins/marketplace.json");
        let matrix_path = "plugins/loom/adapters/compatibility/v0.2.0.json";
        let matrix = self.read_json(matrix_path);
        let root_paths = [
            "plugins/loom/adapters/roots/claude-plugin-root-v1.json",
            "plugins/loom/adapters/roots/codex-skill-source-v1.json",
        ];
        let roots: Vec<Option<Value>> = root_paths.iter().map(|p| self.read_json(p)).collect();

        for (rel, val) in [
            ("plugins/loom/.claude-plugin/plugin.json", &claude_m),
            ("plugins/loom/.codex-plugin/plugin.json", &codex_m),
        ] {
            if let Some(v) = val
                && (v.get("name").and_then(|x| x.as_str()) != Some("loom")
                    || v.get("version").and_then(|x| x.as_str()) != Some("0.4.1")
                    || v.get("license").and_then(|x| x.as_str()) != Some("MIT")
                    || v.get("repository").and_then(|x| x.as_str())
                        != Some("https://github.com/craigeous/loom"))
            {
                self.report(
                    rel,
                    "product name, exact SemVer, license, or repository identity drift",
                );
            }
        }

        if let (Some(cm), Some(xm)) = (&claude_m, &codex_m) {
            let fields = [
                "name",
                "version",
                "description",
                "homepage",
                "license",
                "repository",
            ];
            if fields.iter().any(|f| {
                !deep_equal(
                    cm.get(f).unwrap_or(&Value::Null),
                    xm.get(f).unwrap_or(&Value::Null),
                )
            }) {
                self.report(
                    "plugins/loom/.codex-plugin/plugin.json",
                    "manifest identity differs from Claude manifest",
                );
            }
        }

        for (rel, cat_opt, req_ver) in [
            (".claude-plugin/marketplace.json", &claude_cat, true),
            (".agents/plugins/marketplace.json", &codex_cat, false),
        ] {
            let Some(cat) = cat_opt else { continue };
            let Some(entries) = cat.get("plugins").and_then(|v| v.as_array()) else {
                continue;
            };
            let uniq: HashSet<&str> = entries
                .iter()
                .filter_map(|e| e.get("name").and_then(|n| n.as_str()))
                .collect();
            if uniq.len() != entries.len() {
                self.report(rel, "duplicate catalog component name");
            }
            let entry = entries
                .iter()
                .find(|e| e.get("name").and_then(|n| n.as_str()) == Some("loom"));
            if let Some(ent) = entry {
                let src = ent.get("source").and_then(|v| v.as_str()).unwrap_or("");
                if src != "./plugins/loom" {
                    self.report(rel, "catalog source identity drift");
                }
                if req_ver && ent.get("version").and_then(|v| v.as_str()) != Some("0.4.1") {
                    self.report(rel, "catalog release provenance drift");
                }
                if let Some(s) = ent.get("source").and_then(|v| v.as_str()) {
                    self.validate_catalog_source(rel, s);
                }
            } else {
                self.report(rel, "catalog is missing loom client manifest");
            }
        }

        if let Some(m) = &matrix {
            let expected_floors = json!({ "claude": "2.1.216", "codex": "0.144.6" });
            if !deep_equal(
                m.get("clientFloors").unwrap_or(&Value::Null),
                &expected_floors,
            ) {
                self.report(matrix_path, "client floor drift");
            }
            let expected_profiles = json!([
                { "profile": "Economy", "consumers": ["researcher"], "claude": { "selector": "haiku" }, "codex": { "model": "gpt-5.6-terra", "effort": "low" } },
                { "profile": "Standard", "consumers": ["developer", "orchestrator"], "claude": { "selector": "sonnet" }, "codex": { "model": "gpt-5.6", "effort": "medium" } },
                { "profile": "Deep review", "consumers": ["planner", "plan evaluator", "code evaluator"], "claude": { "selector": "opus" }, "codex": { "model": "gpt-5.6", "effort": "high" } }
            ]);
            if !deep_equal(
                m.get("profiles").unwrap_or(&Value::Null),
                &expected_profiles,
            ) {
                self.report(matrix_path, "profile mapping drift");
            }
            let expected_bindings = [
                json!({ "id": "claude-plugin-root/v1", "path": root_paths[0] }),
                json!({ "id": "codex-skill-source/v1", "path": root_paths[1] }),
            ];
            let mut norm_actual: Vec<Value> = m
                .get("rootBindings")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            norm_actual.sort_by(|a, b| {
                let ia = a.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let ib = b.get("id").and_then(|v| v.as_str()).unwrap_or("");
                ia.cmp(ib)
            });
            let mut norm_expected = expected_bindings.to_vec();
            norm_expected.sort_by(|a, b| {
                let ia = a.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let ib = b.get("id").and_then(|v| v.as_str()).unwrap_or("");
                ia.cmp(ib)
            });
            if norm_actual.len() != norm_expected.len()
                || !norm_actual
                    .iter()
                    .zip(norm_expected.iter())
                    .all(|(a, b)| deep_equal(a, b))
            {
                self.report(matrix_path, "root binding ID/path pair drift");
            }

            for b in &expected_bindings {
                let p = b.get("path").and_then(|v| v.as_str()).unwrap_or("");
                let id = b.get("id").and_then(|v| v.as_str()).unwrap_or("");
                if self.safe_node(p, false, true).is_none() {
                    self.report(
                        matrix_path,
                        &format!("root binding reference is missing or unsafe: {p}"),
                    );
                } else if self
                    .read_json(p)
                    .and_then(|v| {
                        v.get("schema")
                            .and_then(|s| s.as_str())
                            .map(|s| s.to_string())
                    })
                    .as_deref()
                    != Some(id)
                {
                    self.report(p, &format!("binding-reference drift from {id}"));
                }
            }
        }

        let expected_roots = [
            json!({
                "schema": "claude-plugin-root/v1", "client": "claude", "binding": "CLAUDE_PLUGIN_ROOT",
                "inputMustBeAbsolute": true, "invocationMustBeAbsolute": true, "canonicalizeInput": true,
                "canonicalRootRequired": true, "manifest": ".claude-plugin/plugin.json", "manifestMustBeCanonical": true,
                "manifestMustBeRegularFile": true, "expectedName": "loom", "expectedVersion": "0.2.0",
                "helperDirectory": "bin", "helperDirectoryMustBeDirectChild": true,
                "allowedHelpers": ["loom-coord", "loom-verify-identity", "loom-review", "loom-eval-workspace", "loom-doctor", "loom-profile"],
                "helperMustBeRegularFile": true, "helperMustBeExecutable": true
            }),
            json!({
                "schema": "codex-skill-source/v1", "client": "codex", "inputMustBeAbsolute": true,
                "invocationMustBeAbsolute": true, "skillSuffix": "skills/<skill>/SKILL.md", "skillMustBeCanonical": true,
                "skillMustBeRegularFile": true, "skillIdentitySource": "frontmatter.name", "skillIdentityMustMatchDirectory": true,
                "pluginRootAscent": "../..", "pluginRootMustBeCanonical": true, "ascendToManifest": ".codex-plugin/plugin.json",
                "manifestMustBeCanonical": true, "manifestMustBeRegularFile": true, "expectedName": "loom", "expectedVersion": "0.2.0",
                "helperDirectory": "bin", "helperDirectoryMustBeDirectChild": true,
                "allowedHelpers": ["loom-coord", "loom-verify-identity", "loom-review", "loom-eval-workspace", "loom-doctor", "loom-profile"],
                "helperMustBeRegularFile": true, "helperMustBeExecutable": true,
                "forbiddenWorkflowRootGuesses": ["CLAUDE_PLUGIN_ROOT", "PLUGIN_ROOT", "CODEX_HOME", "PATH"],
                "hookBinding": "PLUGIN_ROOT", "hookManifest": "./hooks/hooks.json"
            }),
        ];
        for (idx, binding_opt) in roots.iter().enumerate() {
            if let Some(binding) = binding_opt
                && !deep_equal(binding, &expected_roots[idx])
            {
                self.report(root_paths[idx], "installed-root contract drift");
            }
        }

        let hook_manifests: Vec<String> = self
            .files
            .iter()
            .filter(|f| {
                f.starts_with("plugins/loom/hooks/")
                    && f.ends_with(".json")
                    && !f["plugins/loom/hooks/".len()..].contains('/')
            })
            .cloned()
            .collect();
        if hook_manifests != vec!["plugins/loom/hooks/hooks.json".to_string()] {
            let found = if hook_manifests.is_empty() {
                "none".to_string()
            } else {
                hook_manifests.join(", ")
            };
            self.report(
                "plugins/loom/hooks/hooks.json",
                &format!("expected exactly one shared hook manifest, found: {found}"),
            );
        }

        for finder in [
            "review-correctness-v1",
            "review-tests-v1",
            "review-security-v1",
        ] {
            let rel = format!("plugins/loom/finders/{finder}.md");
            if let Some((_, meta)) = self.safe_node(&rel, true, true)
                && meta.len() == 0
            {
                self.report(&rel, "finder prompt asset is empty");
            }
        }
    }

    fn validate_catalog_source(&mut self, catalog_path: &str, source: &str) {
        let rel = normalize_posix_rel(source);
        let Some((phys, _)) = self.safe_node(&rel, false, false) else {
            self.report(
                catalog_path,
                &format!("catalog source is missing, escaped, or unsafe: {source}"),
            );
            return;
        };
        let Some((expected_phys, _)) = self.safe_node("plugins/loom", false, false) else {
            return;
        };
        if phys != expected_phys {
            self.report(
                catalog_path,
                &format!("catalog source resolves to different physical plugin root: {source}"),
            );
        }
    }

    fn validate_release_evidence(&mut self, target: &str) {
        let Some(record) = self.read_json(target) else {
            return;
        };
        let matrix_path = record
            .get("matrix")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let Some(matrix) = self.read_json(&matrix_path) else {
            return;
        };
        if !matrix.is_object() {
            return;
        }
        let empty_obj = Map::new();
        let floors = matrix
            .get("clientFloors")
            .and_then(|v| v.as_object())
            .unwrap_or(&empty_obj);
        let host_floors = matrix
            .get("hostFloors")
            .and_then(|v| v.as_object())
            .unwrap_or(&empty_obj);
        let empty_arr = Vec::new();
        let bindings = matrix
            .get("rootBindings")
            .and_then(|v| v.as_array())
            .unwrap_or(&empty_arr);

        let candidate = record
            .get("candidate")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let pairs = record
            .get("pairs")
            .and_then(|v| v.as_array())
            .unwrap_or(&empty_arr);

        for (idx, pair) in pairs.iter().enumerate() {
            let harness = pair.get("harness").and_then(|v| v.as_str()).unwrap_or("");
            let client = pair.get("client").and_then(|v| v.as_str()).unwrap_or("");
            let floor = pair.get("floor").and_then(|v| v.as_str()).unwrap_or("");
            let at = format!("pairs[{idx}] ({harness})");

            if let Some(mf) = floors.get(client).and_then(|v| v.as_str()) {
                if floor != mf {
                    self.report(
                        target,
                        &format!("{at}.floor '{floor}' differs from {matrix_path} clientFloors.{client} '{mf}'"),
                    );
                }
            } else if let Some(h_entry) = host_floors.get(client) {
                let hf = h_entry
                    .get("floor")
                    .and_then(|v| v.as_str())
                    .unwrap_or("undefined");
                if floor != hf {
                    self.report(
                        target,
                        &format!("{at}.floor '{floor}' differs from {matrix_path} hostFloors.{client}.floor '{hf}'"),
                    );
                }
            } else {
                self.report(
                    target,
                    &format!("{at}.client '{client}' is not a client in {matrix_path}"),
                );
            }

            let e1_entry = pair
                .get("e1")
                .and_then(|v| v.get("entry"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if e1_entry != client {
                self.report(
                    target,
                    &format!("{at}.e1.entry '{e1_entry}' must equal client '{client}'"),
                );
            }

            let e2_binding = pair
                .get("e2")
                .and_then(|v| v.get("binding"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let binding = bindings.iter().find(|item| {
                item.get("id")
                    .and_then(|v| v.as_str())
                    .is_some_and(|id| id.starts_with(&format!("{client}-")))
            });
            if let Some(b) = binding {
                let bid = b.get("id").and_then(|v| v.as_str()).unwrap_or("");
                if e2_binding != bid {
                    self.report(
                        target,
                        &format!("{at}.e2.binding '{e2_binding}' differs from the {matrix_path} rootBindings id for {client}"),
                    );
                }
            } else if client == "hc" || client == "orca" {
                let expected_host_binding = format!("{client}-host/v1");
                if e2_binding != expected_host_binding {
                    self.report(
                        target,
                        &format!("{at}.e2.binding '{e2_binding}' differs from expected host binding '{expected_host_binding}'"),
                    );
                }
            }

            let prior = pair
                .get("e4")
                .and_then(|v| v.get("d_lifecycle"))
                .and_then(|v| v.get("priorCandidate"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if prior == candidate {
                self.report(
                    target,
                    &format!("{at}.e4.d_lifecycle.priorCandidate must differ from candidate"),
                );
            }
        }

        let ack_cand = record
            .get("ownerAck")
            .and_then(|v| v.get("candidate"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if ack_cand != candidate {
            self.report(target, "ownerAck.candidate must equal candidate");
        }
    }

    fn validate_release_evidence_chain(&mut self) -> bool {
        let mut all_valid = true;
        let dir = ".docs/evaluations/release-evidence/";
        let releases: Vec<String> = match &self.release_version {
            Some(v) => vec![v.clone()],
            None => vec![
                "0.2.0".to_string(),
                "0.3.0".to_string(),
                "0.4.0".to_string(),
                "0.4.1".to_string(),
            ],
        };
        let tracked = self.files.clone();

        for ver in releases {
            let original = format!("{dir}v{ver}.json");
            let original_present = self.safe_node(&original, false, true).is_some();
            let corr_re =
                Regex::new(&format!(r"^v{}\.corr([0-9]+)\.json$", regex::escape(&ver))).unwrap();

            let mut corrections: Vec<(String, usize)> = Vec::new();
            for rel in &tracked {
                if let Some(rest) = rel.strip_prefix(dir)
                    && let Some(caps) = corr_re.captures(rest)
                    && let Ok(n) = caps[1].parse::<usize>()
                {
                    corrections.push((rel.clone(), n));
                }
            }
            corrections.sort_by_key(|(_, n)| *n);

            if !original_present && corrections.is_empty() {
                if self.release_version.as_deref() == Some(ver.as_str()) {
                    self.report(
                        &original,
                        &format!("release evidence record is required for --release {ver}"),
                    );
                    all_valid = false;
                }
                continue;
            }
            if !original_present {
                self.report(
                    &corrections[0].0,
                    &format!("correction record requires {original}"),
                );
                all_valid = false;
            }

            let mut chain: Vec<(String, usize)> = Vec::new();
            if original_present {
                chain.push((original.clone(), 0));
            }
            for (idx, (rel, n)) in corrections.iter().enumerate() {
                if *n != idx + 1 {
                    self.report(
                        rel,
                        &format!(
                            "correction numbers must run 1..N without gaps or leading zeros (expected corr{})",
                            idx + 1
                        ),
                    );
                    all_valid = false;
                }
                chain.push((rel.clone(), *n));
            }

            let schema_path = "plugins/loom/schemas/loom-release-evidence-v1.schema.json";
            let mut loaded: Vec<(String, usize)> = Vec::new();
            for (rel, n) in chain {
                if self.safe_node(&rel, false, true).is_none() {
                    all_valid = false;
                    continue;
                }
                if self.validate_json(&rel, schema_path) {
                    self.validate_release_evidence(&rel);
                    loaded.push((rel, n));
                } else {
                    all_valid = false;
                }
            }

            for (rel, n) in loaded {
                let Some(record) = self.read_json(&rel) else {
                    continue;
                };
                if n == 0 {
                    if record.get("supersedes").is_some() {
                        self.report(&rel, "the original record must not carry supersedes");
                    }
                    continue;
                }
                let predecessor = if n == 1 {
                    original.clone()
                } else {
                    format!("{dir}v{ver}.corr{}.json", n - 1)
                };
                let Some(sup) = record.get("supersedes").and_then(|v| v.as_object()) else {
                    self.report(
                        &rel,
                        &format!("correction must carry supersedes naming {predecessor}"),
                    );
                    continue;
                };
                let sup_path = sup.get("path").and_then(|v| v.as_str()).unwrap_or("");
                if sup_path != predecessor {
                    self.report(
                        &rel,
                        &format!(
                            "supersedes.path '{sup_path}' must name its immediate predecessor {predecessor}"
                        ),
                    );
                }
                let Some(pred_bytes) = self.read_bytes(&predecessor) else {
                    continue;
                };
                let actual = sha256_bytes(&pred_bytes);
                let sup_sha = sup.get("sha256").and_then(|v| v.as_str()).unwrap_or("");
                if sup_sha != actual {
                    self.report(
                        &rel,
                        &format!("supersedes.sha256 does not match the SHA-256 of {predecessor}"),
                    );
                }
                if let Some(base) = self.read_json(&original)
                    && base.is_object()
                    && base.get("candidate") != record.get("candidate")
                {
                    self.report(
                        &rel,
                        &format!(
                            "a correction never changes the candidate (differs from {original})"
                        ),
                    );
                }
            }
        }

        all_valid
    }

    fn validate_host_binding(&mut self) {
        let v041_path = "plugins/loom/adapters/compatibility/v0.4.1.json";
        self.validate_json(
            v041_path,
            "plugins/loom/schemas/loom-compatibility-matrix-v1.schema.json",
        );
        let v041 = self.read_json(v041_path);

        let hosts = [
            (
                "hc",
                "plugins/loom/adapters/hosts/hc-host-v1.json",
                "plugins/loom/adapters/fixtures/v0.4.1/metadata/host-hc.json",
                "plugins/loom/bin/loom-host-hc",
                "0.1.16",
                "loom-host-hc",
            ),
            (
                "orca",
                "plugins/loom/adapters/hosts/orca-host-v1.json",
                "plugins/loom/adapters/fixtures/v0.4.1/metadata/host-orca.json",
                "plugins/loom/bin/loom-host-orca",
                "1.4.250",
                "loom-host-orca",
            ),
        ];

        let mut host_files: Vec<String> = self
            .files
            .iter()
            .filter(|f| f.starts_with("plugins/loom/adapters/hosts/"))
            .cloned()
            .collect();
        host_files.sort();
        let mut expected_host_files: Vec<String> = hosts.iter().map(|h| h.1.to_string()).collect();
        expected_host_files.sort();
        if host_files != expected_host_files {
            self.report(
                "plugins/loom/adapters/hosts/",
                &format!(
                    "hosts/ directory must hold exactly '{}', found [{}]",
                    expected_host_files.join(", "),
                    host_files.join(", ")
                ),
            );
        }

        let resolver_text = self.read_text("plugins/loom/bin/loom-resolve-helper");
        let root_paths = [
            "plugins/loom/adapters/roots/claude-plugin-root-v1.json",
            "plugins/loom/adapters/roots/codex-skill-source-v1.json",
            "plugins/loom/adapters/roots/antigravity-plugin-root-v1.json",
        ];
        let root_jsons: Vec<(&str, Option<Value>)> =
            root_paths.iter().map(|p| (*p, self.read_json(p))).collect();

        for (key, live_path, fixture_path, helper_path, expected_floor, helper_name) in hosts {
            let live_binding = self.read_json(live_path);

            let hf_entry = v041
                .as_ref()
                .and_then(|v| v.get("hostFloors"))
                .and_then(|h| h.get(key));
            if let Some(hf) = hf_entry {
                if let Some(lb) = &live_binding
                    && lb.is_object()
                {
                    let hf_floor = hf.get("floor").and_then(|v| v.as_str()).unwrap_or("");
                    let lb_floor = lb.get("floor").and_then(|v| v.as_str()).unwrap_or("");
                    if hf_floor != lb_floor {
                        self.report(
                            v041_path,
                            &format!("hostFloors.{key}.floor '{hf_floor}' does not match host binding floor '{lb_floor}'"),
                        );
                    }
                    let hf_helper = hf.get("helper").and_then(|v| v.as_str()).unwrap_or("");
                    let lb_helper = lb.get("helper").and_then(|v| v.as_str()).unwrap_or("");
                    if hf_helper != lb_helper {
                        self.report(
                            v041_path,
                            &format!("hostFloors.{key}.helper '{hf_helper}' does not match host binding helper '{lb_helper}'"),
                        );
                    }
                }
            } else {
                self.report(v041_path, &format!("missing hostFloors.{key} entry"));
            }

            if let Some(lb) = &live_binding
                && lb.is_object()
            {
                let lb_floor = lb.get("floor").and_then(|v| v.as_str()).unwrap_or("");
                if lb_floor != expected_floor {
                    self.report(
                        live_path,
                        &format!(
                            "host binding floor must be '{expected_floor}', found '{lb_floor}'"
                        ),
                    );
                }
            }

            if self.safe_node(fixture_path, false, true).is_none() {
                let stem = Path::new(fixture_path)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("");
                self.report(
                    fixture_path,
                    &format!("missing v0.4.1 {stem} metadata fixture"),
                );
            } else {
                self.validate_json(
                    fixture_path,
                    "plugins/loom/schemas/loom-host-binding-v1.schema.json",
                );
                let fix = self.read_json(fixture_path);
                if let (Some(lb), Some(f)) = (&live_binding, &fix)
                    && !deep_equal(lb, f)
                {
                    self.report(
                        fixture_path,
                        &format!("release fixture differs from {live_path}"),
                    );
                }
            }

            if let Some((_, meta)) = self.safe_node(helper_path, false, true) {
                if meta.permissions().mode() & 0o111 == 0 {
                    self.report(helper_path, "helper is not executable");
                }
            } else {
                self.report(helper_path, "missing regular executable helper file");
            }

            if let Some(ref rt) = resolver_text {
                let helper_re = Regex::new(&format!(
                    r"ALLOWED_HELPERS=\([^)]*\b{}\b[^)]*\)",
                    regex::escape(helper_name)
                ))
                .unwrap();
                if helper_re.is_match(rt) {
                    self.report(
                        "plugins/loom/bin/loom-resolve-helper",
                        &format!("{helper_name} must not appear in ALLOWED_HELPERS"),
                    );
                }
            }
            for (rpath, rval) in &root_jsons {
                if let Some(rv) = rval
                    && let Some(ah) = rv.get("allowedHelpers").and_then(|v| v.as_array())
                    && ah.iter().any(|x| x.as_str() == Some(helper_name))
                {
                    self.report(
                        rpath,
                        &format!("{helper_name} must not appear in root allowedHelpers"),
                    );
                }
            }
        }
    }

    fn validate_antigravity_root(&mut self) {
        let root_path = "plugins/loom/adapters/roots/antigravity-plugin-root-v1.json";
        let fixture_path = "plugins/loom/adapters/fixtures/v0.4.1/metadata/root-antigravity.json";
        let v041_path = "plugins/loom/adapters/compatibility/v0.4.1.json";

        let live_ok = self.safe_node(root_path, false, true).is_some();
        let fixture_ok = self.safe_node(fixture_path, false, true).is_some();
        if !live_ok {
            self.report(root_path, "missing live antigravity root descriptor");
        }
        if !fixture_ok {
            self.report(
                fixture_path,
                "missing v0.4.1 root-antigravity metadata fixture",
            );
        }
        if live_ok && fixture_ok {
            self.validate_json(
                fixture_path,
                "plugins/loom/schemas/loom-installed-root-binding-v1.schema.json",
            );
            if let (Some(lr), Some(fr)) = (self.read_json(root_path), self.read_json(fixture_path))
                && !deep_equal(&lr, &fr)
            {
                self.report(
                    fixture_path,
                    &format!("release fixture differs from {root_path}"),
                );
            }
        }

        if let Some(v041) = self.read_json(v041_path)
            && v041.is_object()
            && v041
                .get("clientFloors")
                .and_then(|c| c.get("antigravity"))
                .and_then(|v| v.as_str())
                != Some("1.4.12")
        {
            self.report(
                v041_path,
                "missing or invalid clientFloors.antigravity entry (expected '1.4.12')",
            );
        }

        let baseline_files = [
            "plugins/loom/adapters/compatibility/v0.2.0.json",
            "plugins/loom/adapters/fixtures/v0.2.0/metadata/compatibility.json",
            "plugins/loom/adapters/fixtures/v0.2.0/metadata/claude-manifest.json",
            "plugins/loom/adapters/fixtures/v0.2.0/metadata/codex-manifest.json",
            "plugins/loom/adapters/roots/claude-plugin-root-v1.json",
            "plugins/loom/adapters/roots/codex-skill-source-v1.json",
        ];
        let has_tag = self
            .git_utf8(&["rev-parse", "--verify", "--quiet", "refs/tags/v0.2.0"])
            .is_ok();
        if has_tag {
            for rel_path in baseline_files {
                let Some(live_bytes) = self.read_bytes(rel_path) else {
                    continue;
                };
                match self.git_bytes(&["show", &format!("v0.2.0:{rel_path}")]) {
                    Ok(baseline_bytes) => {
                        if live_bytes != baseline_bytes {
                            self.report(rel_path, "file differs from v0.2.0 baseline");
                        }
                    }
                    Err(_) => {
                        self.report(rel_path, "failed to read v0.2.0 baseline for comparison");
                    }
                }
            }
        }
    }

    fn validate_links(&mut self) {
        let is_historical = |rel: &str| {
            rel.starts_with(".docs/evaluations/") || rel.starts_with(".docs/slice-plans/archive/")
        };
        let markdown_files: Vec<String> = self
            .files
            .iter()
            .filter(|f| f.ends_with(".md") && (self.mode == Mode::All || !is_historical(f)))
            .cloned()
            .collect();
        let scanned: HashSet<&str> = markdown_files.iter().map(|s| s.as_str()).collect();
        let mut used: HashSet<String> = HashSet::new();

        static SCHEME_RE: OnceLock<Regex> = OnceLock::new();
        let scheme_re = SCHEME_RE.get_or_init(|| Regex::new(r"^[a-zA-Z][a-zA-Z0-9+.-]*:").unwrap());

        for source in &markdown_files {
            let Some(text) = self.read_text(source) else {
                continue;
            };
            for target in markdown::extract_links(&text) {
                if target.is_empty() || scheme_re.is_match(&target) || target.starts_with("//") {
                    continue;
                }
                if let Some(err) = self.check_link(source, &target) {
                    let key = format!("{source}\t{target}");
                    if self.allowlist.contains_key(&key) {
                        used.insert(key);
                    } else {
                        self.report(source, &format!("{err}: {target}"));
                    }
                }
            }
        }

        let keys: Vec<String> = self.allowlist.keys().cloned().collect();
        for key in keys {
            let src = key.split('\t').next().unwrap_or("");
            if !used.contains(&key) && (self.mode == Mode::All || scanned.contains(src)) {
                self.report(ALLOWLIST_PATH, &format!("stale allowlist record: {key}"));
            }
        }
    }

    fn check_link(&mut self, source: &str, target: &str) -> Option<&'static str> {
        let (raw_path, raw_fragment) = match target.split_once('#') {
            Some((p, f)) => (p, f),
            None => (target, ""),
        };
        let Ok(decoded_path) = decode_uri_component(raw_path) else {
            return Some("malformed percent encoding in link");
        };
        let Ok(fragment) = decode_uri_component(raw_fragment) else {
            return Some("malformed percent encoding in link");
        };
        let source_dir = posix_dirname(source);
        let repo_rel = if decoded_path.is_empty() {
            source.to_string()
        } else {
            posix_join_normalize(source_dir, &decoded_path)
        };
        if source.starts_with(".docs/")
            && (source.starts_with(".docs/evaluations/")
                || source.starts_with(".docs/slice-plans/archive/"))
            && (repo_rel == ".." || repo_rel.starts_with("../"))
        {
            return Some("missing or unsafe relative-link target");
        }
        let Some((phys, meta)) = self.safe_node(&repo_rel, false, false) else {
            return Some("missing or unsafe relative-link target");
        };
        if meta.is_dir() {
            return if fragment.is_empty() {
                None
            } else {
                Some("fragment target is a directory")
            };
        }
        if !meta.is_file() {
            return Some("missing or unsafe relative-link target");
        }
        if fragment.is_empty() {
            return None;
        }
        if !phys
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("md"))
        {
            return Some("fragment target is not Markdown");
        }
        let Some(text) = self.read_text(&repo_rel) else {
            return Some("missing or unsafe relative-link target");
        };
        let slugs = markdown::heading_slugs(&text);
        if !slugs.contains(&fragment) {
            return Some("missing Markdown fragment");
        }
        None
    }

    fn resolve_href(&mut self, source: &str, href: &str) -> Option<String> {
        let raw_path = href.split('#').next().unwrap_or("");
        let decoded = decode_uri_component(raw_path).ok()?;
        let target = posix_join_normalize(posix_dirname(source), &decoded);
        if target == ".." || target.starts_with("../") || target.starts_with('/') {
            return None;
        }
        if self.safe_node(&target, false, true).is_some() {
            Some(target)
        } else {
            None
        }
    }

    fn require_heading(&mut self, relative: &str, text: &str, heading: &str) {
        let wanted = heading.to_ascii_lowercase();
        let count = markdown::heading_texts(text)
            .into_iter()
            .filter(|entry| {
                entry == &wanted
                    || entry.starts_with(&format!("{wanted} "))
                    || entry.starts_with(&format!("{wanted}:"))
                    || entry.starts_with(&format!("{wanted} ("))
            })
            .count();
        let rule = format!("heading-{}", slug_rule(heading));
        if count == 0 {
            self.rule_report(
                relative,
                &rule,
                &format!("missing required heading '{heading}'"),
            );
        } else if count > 1 && is_living_doc_path(relative) {
            self.rule_report(
                relative,
                &rule,
                &format!(
                    "duplicate required heading '{heading}' ({count} occurrences; expected exactly one)"
                ),
            );
        }
    }

    fn status_of(&mut self, relative: &str) -> Option<String> {
        let text = self.read_text(relative)?;
        status_field(&text).into_iter().next()
    }

    fn artifact_identities(&self) -> HashSet<String> {
        let mut found = HashSet::new();
        static STRIP_RE: OnceLock<Regex> = OnceLock::new();
        let strip_re = STRIP_RE.get_or_init(|| Regex::new(r"^(?:\d+|\d{4}-\d{2}-\d{2})-").unwrap());
        static RES_RE: OnceLock<Regex> = OnceLock::new();
        let res_re = RES_RE.get_or_init(|| Regex::new(r"^\.docs/research/[^/]+\.md$").unwrap());

        for f in &self.files {
            let k = doc_kind(f);
            if k == Some("plan") {
                found.insert(plan_identity(f));
            } else if k.is_some() || res_re.is_match(f) {
                let base = Path::new(f)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_string();
                let stripped = strip_re.replace(&base, "").into_owned();
                found.insert(base);
                found.insert(stripped);
            }
        }
        found
    }

    fn check_authority(&mut self, relative: &str, kind: &str, text: &str) {
        let hrefs = markdown::extract_relative_hrefs(text);
        let targets: Vec<String> = hrefs
            .iter()
            .filter_map(|h| self.resolve_href(relative, h))
            .collect();

        static SPEC_RE: OnceLock<Regex> = OnceLock::new();
        let spec_re = SPEC_RE.get_or_init(|| Regex::new(r"^\.docs/spec/\d\d-[^/]+\.md$").unwrap());
        static ADR_RE: OnceLock<Regex> = OnceLock::new();
        let adr_re = ADR_RE.get_or_init(|| Regex::new(r"^\.docs/ADR/\d{4}-[^/]+\.md$").unwrap());
        static RES_RE: OnceLock<Regex> = OnceLock::new();
        let res_re = RES_RE.get_or_init(|| Regex::new(r"^\.docs/research/[^/]+\.md$").unwrap());

        if kind == "spec" {
            let sec = section_text(text, "Authority");
            let sec_hrefs = markdown::extract_relative_hrefs(&sec);
            let adrs: Vec<String> = sec_hrefs
                .iter()
                .filter_map(|h| self.resolve_href(relative, h))
                .filter(|t| adr_re.is_match(t))
                .collect();
            if adrs.is_empty() {
                self.rule_report(
                    relative,
                    "authority",
                    "Authority section must link at least one existing ADR",
                );
            } else if !adrs
                .iter()
                .any(|t| self.status_of(t).as_deref() == Some("Accepted"))
            {
                self.rule_report(
                    relative,
                    "authority",
                    "Authority section must link at least one accepted ADR",
                );
            }
        } else if kind == "adr" {
            let mut has_grounding = false;
            let mut has_prior = false;
            for t in &targets {
                let st = self.status_of(t);
                if (res_re.is_match(t) || t == PROBLEM_DOCUMENT)
                    && matches!(st.as_deref(), Some("Approved") | Some("Accepted"))
                {
                    has_grounding = true;
                }
                if t != relative
                    && ((t.starts_with(".docs/ADR/") && st.as_deref() == Some("Accepted"))
                        || (t.starts_with(".docs/spec/") && st.as_deref() == Some("Approved")))
                {
                    has_prior = true;
                }
            }
            if !has_grounding {
                self.rule_report(
                    relative,
                    "authority",
                    "body must link existing approved research or a problem statement",
                );
            }
            if !has_prior {
                self.rule_report(
                    relative,
                    "authority",
                    "body must link accepted prior authority (an accepted ADR or approved spec)",
                );
            }
        } else if kind == "plan" {
            let header = header_lines(text).join("\n");
            static HEADER_SPEC_RE: OnceLock<Regex> = OnceLock::new();
            let hspec =
                HEADER_SPEC_RE.get_or_init(|| Regex::new(r"\b(\d\d-[a-z0-9-]+\.md)\b").unwrap());
            static HEADER_ADR_RE: OnceLock<Regex> = OnceLock::new();
            let hadr =
                HEADER_ADR_RE.get_or_init(|| Regex::new(r"(?i)\bADR[ -]?(\d{4})\b").unwrap());

            let mut identified: Vec<String> = targets
                .into_iter()
                .filter(|t| {
                    spec_re.is_match(t)
                        || adr_re.is_match(t)
                        || t.starts_with(".docs/spec/")
                        || t.starts_with(".docs/ADR/")
                })
                .collect();
            let mut unresolved = 0usize;
            for cap in hspec.captures_iter(&header) {
                let cand = format!(".docs/spec/{}", &cap[1]);
                if self.files.iter().any(|f| f == &cand) {
                    identified.push(cand);
                } else {
                    unresolved += 1;
                }
            }
            for cap in hadr.captures_iter(&header) {
                let prefix = format!(".docs/ADR/{}-", &cap[1]);
                if let Some(found) = self.files.iter().find(|f| f.starts_with(&prefix)) {
                    identified.push(found.clone());
                } else {
                    unresolved += 1;
                }
            }
            let uniq_identified: HashSet<String> = identified.into_iter().collect();
            if uniq_identified.is_empty() && unresolved == 0 {
                self.rule_report(
                    relative,
                    "authority",
                    "plan must identify target specs or accepted ADRs in metadata or body links",
                );
            } else if unresolved > 0 {
                self.rule_report(
                    relative,
                    "authority",
                    "plan identifies a spec or ADR that does not exist",
                );
            }
            let mut sorted_targets: Vec<String> = uniq_identified.into_iter().collect();
            sorted_targets.sort();
            for t in sorted_targets {
                let wanted = if t.starts_with(".docs/spec/") {
                    "Approved"
                } else {
                    "Accepted"
                };
                let got = self.status_of(&t).unwrap_or_else(|| "none".to_string());
                if got != wanted {
                    self.rule_report(
                        relative,
                        "authority",
                        &format!("plan target {t} must be {wanted}, found '{got}'"),
                    );
                }
            }
        }
    }

    fn check_evaluation_identification(&mut self, relative: &str, text: &str, identity: &str) {
        let artifact_field = identification_lines(text, "Artifact").join(" ");
        let authority_field = identification_lines(text, "Reviewed against").join(" ");
        let identities = self.artifact_identities();
        let artifact_links = markdown::extract_relative_hrefs(&artifact_field);

        static STRIP_RE: OnceLock<Regex> = OnceLock::new();
        let strip_re = STRIP_RE.get_or_init(|| Regex::new(r"^(?:\d+|\d{4}-\d{2}-\d{2})-").unwrap());
        let strip = |s: &str| -> String { strip_re.replace(s, "").into_owned() };
        let stripped_id = strip(identity);

        let artifact_ok = if !artifact_links.is_empty() {
            artifact_links.iter().all(|href| {
                let Some(target) = self.resolve_href(relative, href) else {
                    return false;
                };
                if target.starts_with(".docs/evaluations/") {
                    return false;
                }
                let base = Path::new(&target)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("");
                let pid = plan_identity(&target);
                let sbase = strip(base);
                [identity, stripped_id.as_str()]
                    .iter()
                    .any(|&n| n == pid || n == base || n == sbase)
            })
        } else {
            identities.contains(identity) || identities.contains(&stripped_id)
        };

        if !artifact_ok {
            let shown = if artifact_field.is_empty() {
                identity
            } else {
                artifact_field.as_str()
            };
            self.rule_report(
                relative,
                "authority",
                &format!("evaluation does not identify a resolvable reviewed artifact: {shown}"),
            );
        }
        if authority_field.is_empty() {
            self.rule_report(
                relative,
                "authority",
                "evaluation header must identify the reviewed artifact and authority ('Artifact:' or 'Reviewed against:')",
            );
            return;
        }

        let authority_links = markdown::extract_relative_hrefs(&authority_field);
        let mut resolved = Vec::new();
        let mut any_unresolved_link = false;
        for href in authority_links {
            if let Some(t) = self.resolve_href(relative, &href) {
                resolved.push(t);
            } else {
                any_unresolved_link = true;
            }
        }
        if any_unresolved_link {
            self.rule_report(
                relative,
                "authority",
                &format!(
                    "evaluation authority links must resolve to local files: {authority_field}"
                ),
            );
            return;
        }

        static ADR_SEQ_RE: OnceLock<Regex> = OnceLock::new();
        let adr_seq_re = ADR_SEQ_RE.get_or_init(|| {
            Regex::new(r"(?i)\bADRs?\s+((?:\d{4}(?:\s*[,/\u{2013}-]\s*|\s+and\s+)?)+)").unwrap()
        });
        static FOUR_DIGITS_RE: OnceLock<Regex> = OnceLock::new();
        let four_re = FOUR_DIGITS_RE.get_or_init(|| Regex::new(r"\d{4}").unwrap());
        let mut adr_nums: Vec<String> = Vec::new();
        for cap in adr_seq_re.captures_iter(&authority_field) {
            for m in four_re.find_iter(&cap[1]) {
                adr_nums.push(m.as_str().to_string());
            }
        }
        let missing_adrs: Vec<String> = adr_nums
            .iter()
            .filter(|n| {
                !self
                    .files
                    .iter()
                    .any(|f| f.starts_with(&format!(".docs/ADR/{n}-")))
            })
            .cloned()
            .collect();
        if !missing_adrs.is_empty() {
            self.rule_report(
                relative,
                "authority",
                &format!(
                    "evaluation authority names an ADR that does not exist: {}",
                    missing_adrs.join(", ")
                ),
            );
            return;
        }

        let mut unresolved_names: Vec<String> = Vec::new();
        static SPEC_NUM_RE: OnceLock<Regex> = OnceLock::new();
        let spec_num_re =
            SPEC_NUM_RE.get_or_init(|| Regex::new(r"(?i)\bspecs?\s+(\d\d)\b").unwrap());
        for cap in spec_num_re.captures_iter(&authority_field) {
            let num = &cap[1];
            if !self
                .files
                .iter()
                .any(|f| f.starts_with(&format!(".docs/spec/{num}-")))
            {
                unresolved_names.push(format!("spec {num}"));
            }
        }

        static SPEC_FILE_RE: OnceLock<Regex> = OnceLock::new();
        let spec_file_re =
            SPEC_FILE_RE.get_or_init(|| Regex::new(r"(?i)(\d\d-[a-z][a-z0-9-]*\.md)\b").unwrap());
        let mut has_named_spec_file = false;
        for m in spec_file_re.find_iter(&authority_field) {
            if preceding_is_word_or_path_sep(&authority_field, m.start()) {
                continue;
            }
            has_named_spec_file = true;
            let name = m.as_str();
            if !self
                .files
                .iter()
                .any(|f| f == &format!(".docs/spec/{name}"))
            {
                unresolved_names.push(name.to_string());
            }
        }

        static PLAN_PATH_RE: OnceLock<Regex> = OnceLock::new();
        let plan_path_re = PLAN_PATH_RE
            .get_or_init(|| Regex::new(r"(?i)\.docs/slice-plans/[\w./-]+\.md").unwrap());
        for m in plan_path_re.find_iter(&authority_field) {
            let p = m.as_str();
            let archived = p.replace("/slice-plans/", "/slice-plans/archive/");
            if !self.files.iter().any(|f| f == p || f == &archived) {
                unresolved_names.push(p.to_string());
            }
        }

        if !unresolved_names.is_empty() {
            self.rule_report(
                relative,
                "authority",
                &format!(
                    "evaluation authority names a file that does not exist: {}",
                    unresolved_names.join(", ")
                ),
            );
            return;
        }

        let plan_eval = relative.ends_with("-plan-eval.md");
        let has_plan = [identity, stripped_id.as_str()].iter().any(|&n| {
            self.files.iter().any(|f| {
                f == &format!(".docs/slice-plans/{n}.md")
                    || f == &format!(".docs/slice-plans/archive/{n}.md")
            })
        });
        let rubric_path = format!(
            "plugins/loom/skills/loom-playbook/references/{}-eval-rubric.md",
            if plan_eval { "plan" } else { "code" }
        );
        let has_rubric = self.files.iter().any(|f| f == &rubric_path);
        let has_research = [identity, stripped_id.as_str()].iter().any(|&n| {
            self.files
                .iter()
                .any(|f| f == &format!(".docs/research/{n}.md"))
        });

        static GEN_PLAN_RE: OnceLock<Regex> = OnceLock::new();
        let gen_plan_re =
            GEN_PLAN_RE.get_or_init(|| Regex::new(r"(?i)\bslice[- ]plans?\b").unwrap());
        static GEN_RUBRIC_RE: OnceLock<Regex> = OnceLock::new();
        let gen_rubric_re = GEN_RUBRIC_RE.get_or_init(|| Regex::new(r"(?i)\brubric\b").unwrap());
        static GEN_RES_RE: OnceLock<Regex> = OnceLock::new();
        let gen_res_re = GEN_RES_RE.get_or_init(|| {
            Regex::new(r"(?i)\bresearch notes?\b|\b(?:approved|accepted)\b[^;]*\bresearch\b")
                .unwrap()
        });
        static GEN_IMPR_RE: OnceLock<Regex> = OnceLock::new();
        let gen_impr_re = GEN_IMPR_RE
            .get_or_init(|| Regex::new(r"(?i)\brepository[- ]improvement[- ]plan\b").unwrap());
        static GEN_PLAYBOOK_RE: OnceLock<Regex> = OnceLock::new();
        let gen_playbook_re =
            GEN_PLAYBOOK_RE.get_or_init(|| Regex::new(r"(?i)\bplaybook\b").unwrap());

        let mut generic = Vec::new();
        if gen_plan_re.is_match(&authority_field) && !has_plan {
            generic.push("slice plan");
        }
        if gen_rubric_re.is_match(&authority_field) && !has_rubric {
            generic.push("rubric");
        }
        if gen_res_re.is_match(&authority_field) && !has_research {
            generic.push("research");
        }

        let named = !adr_nums.is_empty()
            || spec_num_re.is_match(&authority_field)
            || has_named_spec_file
            || (gen_impr_re.is_match(&authority_field)
                && self.files.iter().any(|f| f == PROBLEM_DOCUMENT))
            || (gen_res_re.is_match(&authority_field) && has_research)
            || (gen_rubric_re.is_match(&authority_field) && has_rubric)
            || (gen_playbook_re.is_match(&authority_field)
                && self
                    .files
                    .iter()
                    .any(|f| f == "plugins/loom/skills/loom-playbook/SKILL.md"))
            || (gen_plan_re.is_match(&authority_field) && has_plan)
            || plan_path_re.is_match(&authority_field);

        static BACKTICK_RE: OnceLock<Regex> = OnceLock::new();
        let backtick_re = BACKTICK_RE.get_or_init(|| Regex::new(r"`([^`\s]+)`").unwrap());
        let mut combined = resolved;
        for cap in backtick_re.captures_iter(&authority_field) {
            let cand = cap[1].strip_prefix("./").unwrap_or(&cap[1]);
            if self.files.iter().any(|f| f == cand) {
                combined.push(cand.to_string());
            }
        }
        static AUTH_ROOT_RE: OnceLock<Regex> = OnceLock::new();
        let auth_root_re = AUTH_ROOT_RE.get_or_init(|| {
            Regex::new(r"^(?:\.docs/(?:spec|ADR|research|slice-plans)/\S+\.md$|plugins/loom/skills/loom-playbook/references/[^/]*rubric[^/]*\.md$)").unwrap()
        });
        let applicable = combined.iter().any(|t| auth_root_re.is_match(t));

        if !applicable && !named {
            let detail = if generic.is_empty() {
                String::new()
            } else {
                format!(
                    " (generic {} reference does not resolve to this artifact's applicable file)",
                    generic.join(", ")
                )
            };
            self.rule_report(
                relative,
                "authority",
                &format!(
                    "evaluation authority must reference applicable specs, ADRs, research, plan or rubric: {authority_field}{detail}"
                ),
            );
        }
    }

    fn validate_living_docs(&mut self) {
        let living_paths = [
            ("readme", "README.md"),
            ("handoff", ".docs/status/handoff.md"),
            ("progress", ".docs/status/progress.md"),
            ("roadmap", ".docs/status/roadmap.md"),
        ];
        let mut texts: HashMap<&str, Option<String>> = HashMap::new();
        for (k, rel) in living_paths {
            let t = self.read_text(rel);
            if t.is_none() && fs::symlink_metadata(self.root.join(rel)).is_err() {
                self.rule_report(
                    rel,
                    "living-doc-missing",
                    "required living document is missing",
                );
            }
            texts.insert(k, t);
        }

        static MILESTONE_RE: OnceLock<Regex> = OnceLock::new();
        let m_re = MILESTONE_RE.get_or_init(|| Regex::new(r"^Current milestone: (M\d+)$").unwrap());
        let mut markers: Vec<(&str, String)> = Vec::new();
        for (k, rel) in living_paths {
            let Some(Some(t)) = texts.get(k) else {
                continue;
            };
            let found: Vec<&str> = t
                .split('\n')
                .map(|l| l.strip_suffix('\r').unwrap_or(l))
                .filter(|l| l.starts_with("Current milestone:"))
                .collect();
            if found.len() == 1
                && let Some(caps) = m_re.captures(found[0])
            {
                markers.push((rel, caps[1].to_string()));
            } else {
                let desc = if found.len() == 1 {
                    format!("malformed '{}'", found[0])
                } else {
                    found.len().to_string()
                };
                self.rule_report(
                    rel,
                    "milestone-marker",
                    &format!("expected exactly one 'Current milestone: M<N>' line, found {desc}"),
                );
            }
        }
        let milestone: Option<String> =
            if !markers.is_empty() && markers.iter().all(|(_, v)| v == &markers[0].1) {
                Some(markers[0].1.clone())
            } else {
                None
            };
        if !markers.is_empty() && milestone.is_none() {
            let summary = markers
                .iter()
                .map(|(n, v)| format!("{n}={v}"))
                .collect::<Vec<_>>()
                .join(", ");
            for (rel, v) in &markers {
                self.rule_report(
                    rel,
                    "milestone-mismatch",
                    &format!(
                        "milestone marker '{v}' does not match across living documents ({summary})"
                    ),
                );
            }
        }

        if let Some(Some(handoff)) = texts.get("handoff").cloned() {
            for h in ["Start here each session", "Where things stand"] {
                self.require_heading(".docs/status/handoff.md", &handoff, h);
            }
            let line_count = handoff.lines().count();
            if line_count > HANDOFF_LINE_CAP {
                self.rule_report(
                    ".docs/status/handoff.md",
                    "handoff-size",
                    &format!("handoff has {line_count} lines; maximum is {HANDOFF_LINE_CAP}"),
                );
            }
        }

        if let Some(Some(progress)) = texts.get("progress").cloned() {
            self.require_heading(".docs/status/progress.md", &progress, "Action history");
            let action_sec = section_text(&progress, "Action history");
            let entries: Vec<&str> = action_sec
                .split('\n')
                .map(|l| l.strip_suffix('\r').unwrap_or(l))
                .filter(|l| l.trim_start().starts_with("- ") || l.trim_start() == "-")
                .collect();
            static STD_ENTRY_RE: OnceLock<Regex> = OnceLock::new();
            let std_re =
                STD_ENTRY_RE.get_or_init(|| Regex::new(r"^- \d{4}-\d{2}-\d{2} — \S").unwrap());
            if entries.is_empty() {
                self.rule_report(
                    ".docs/status/progress.md",
                    "action-history-entry",
                    "Action history needs at least one '- YYYY-MM-DD — <action>' entry",
                );
            }
            for entry in entries {
                if !std_re.is_match(entry) {
                    self.rule_report(
                        ".docs/status/progress.md",
                        "action-history-entry",
                        &format!("malformed Action history entry '{entry}'"),
                    );
                }
            }
        }

        if let Some(Some(roadmap)) = texts.get("roadmap").cloned() {
            self.require_heading(
                ".docs/status/roadmap.md",
                &roadmap,
                "Repository improvement program (2026)",
            );
            let lines: Vec<&str> = roadmap
                .split('\n')
                .map(|l| l.strip_suffix('\r').unwrap_or(l))
                .collect();
            static PROG_HEAD_RE: OnceLock<Regex> = OnceLock::new();
            let head_re = PROG_HEAD_RE.get_or_init(|| {
                Regex::new(r"^##\s+Repository improvement program \(2026\)").unwrap()
            });
            static SUB_HEAD_RE: OnceLock<Regex> = OnceLock::new();
            let sub_re = SUB_HEAD_RE.get_or_init(|| Regex::new(r"^##\s").unwrap());
            static ACTIVE_RE: OnceLock<Regex> = OnceLock::new();
            let active_re = ACTIVE_RE
                .get_or_init(|| Regex::new(r"^- \[ \] \*\*(M\d+)\b.*\(in progress\)").unwrap());

            let program: &[&str] =
                if let Some(start) = lines.iter().position(|l| head_re.is_match(l)) {
                    let rest = &lines[start + 1..];
                    let end = rest
                        .iter()
                        .position(|l| sub_re.is_match(l))
                        .unwrap_or(rest.len());
                    &rest[..end]
                } else {
                    &[]
                };
            let active: Vec<String> = program
                .iter()
                .filter_map(|l| active_re.captures(l).map(|c| c[1].to_string()))
                .collect();
            if active.len() != 1 {
                self.rule_report(
                    ".docs/status/roadmap.md",
                    "roadmap-in-progress",
                    &format!(
                        "expected exactly one unchecked '(in progress)' milestone, found {}",
                        active.len()
                    ),
                );
            } else if let Some(ref ms) = milestone
                && &active[0] != ms
            {
                self.rule_report(
                    ".docs/status/roadmap.md",
                    "roadmap-in-progress",
                    &format!(
                        "in-progress milestone '{}' does not match marker '{ms}'",
                        active[0]
                    ),
                );
            }
        }
    }

    fn first_parent_positions(&self) -> &HashMap<String, usize> {
        self.first_parent_pos.get_or_init(|| {
            let mut map = HashMap::new();
            if let Ok(out) = self.git_utf8(&["rev-list", "--first-parent", "HEAD"]) {
                for (idx, line) in out.lines().enumerate() {
                    let sha = line.trim();
                    if sha.len() == 40 {
                        map.insert(sha.to_ascii_lowercase(), idx);
                    }
                }
            }
            map
        })
    }

    fn event_commit(&self, commit_hint: Option<&str>) -> Option<String> {
        let c = commit_hint?;
        if c.len() == 40 && c.bytes().all(|b| b.is_ascii_hexdigit()) {
            let lower = c.to_ascii_lowercase();
            if self.first_parent_positions().contains_key(&lower) {
                return Some(lower);
            }
        }
        if let Some(cached) = self.commit_cache.borrow().get(c) {
            return cached.clone();
        }
        let arg = format!("{c}^{{commit}}");
        let resolved = self
            .git_utf8(&["rev-parse", "--verify", "--quiet", "--end-of-options", &arg])
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self.commit_cache
            .borrow_mut()
            .insert(c.to_string(), resolved.clone());
        resolved
    }

    fn is_ancestor(&self, left: &str, right: &str) -> bool {
        if left == right {
            return true;
        }
        let fp = self.first_parent_positions();
        if let (Some(&lp), Some(&rp)) = (fp.get(left), fp.get(right)) {
            return lp >= rp;
        }
        let key = (left.to_string(), right.to_string());
        if let Some(&cached) = self.ancestor_cache.borrow().get(&key) {
            return cached;
        }
        let ans = run_git(&self.root, &["merge-base", "--is-ancestor", left, right]).code == 0;
        self.ancestor_cache.borrow_mut().insert(key, ans);
        ans
    }

    fn validate_evaluations(&mut self) {
        static RELEASE_PATH_RE: OnceLock<Regex> = OnceLock::new();
        let rel_path_re = RELEASE_PATH_RE.get_or_init(|| {
            Regex::new(r"^release-evidence/v0\.(?:[23]\.0|4\.[01])(?:\.corr[0-9]+)?\.json$")
                .unwrap()
        });
        static COMPANION_RE: OnceLock<Regex> = OnceLock::new();
        let comp_re = COMPANION_RE
            .get_or_init(|| Regex::new(r"^.+-(?:review-findings|acceptance)\.md$").unwrap());
        static DATED_RE: OnceLock<Regex> = OnceLock::new();
        let dated_re = DATED_RE.get_or_init(|| Regex::new(r"^(\d{4})-(\d{2})-(\d{2})-").unwrap());
        static EVAL_NAME_RE: OnceLock<Regex> = OnceLock::new();
        let eval_name_re = EVAL_NAME_RE.get_or_init(|| {
            Regex::new(r"^(?:\d{4}-\d{2}-\d{2}-)?(.+?)(-plan)?-eval\.md$").unwrap()
        });
        static SHA_IN_FIELD_RE: OnceLock<Regex> = OnceLock::new();
        let sha_re = SHA_IN_FIELD_RE.get_or_init(|| Regex::new(r"[0-9a-f]{7,40}").unwrap());
        static DIGITS_ONLY_RE: OnceLock<Regex> = OnceLock::new();
        let digits_re = DIGITS_ONLY_RE.get_or_init(|| Regex::new(r"^\d+$").unwrap());

        let eval_files: Vec<String> = self
            .files
            .iter()
            .filter(|f| f.starts_with(".docs/evaluations/"))
            .cloned()
            .collect();
        let mut events: BTreeMap<String, Vec<EvalRecord>> = BTreeMap::new();

        for rel in eval_files {
            let name = &rel[".docs/evaluations/".len()..];
            if rel_path_re.is_match(name) {
                continue;
            }
            if name.contains('/') {
                self.rule_report(
                    &rel,
                    "eval-name",
                    "unexpected nested path under .docs/evaluations",
                );
                continue;
            }
            if name == "README.md" || name == "macos-dual-client-dogfood-evidence.json" {
                continue;
            }
            if comp_re.is_match(name) {
                continue;
            }
            if let Some(dcap) = dated_re.captures(name) {
                let month: u32 = dcap[2].parse().unwrap_or(0);
                let day: u32 = dcap[3].parse().unwrap_or(0);
                if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
                    self.rule_report(
                        &rel,
                        "eval-name",
                        &format!("invalid date prefix '{}'", &dcap[0]),
                    );
                    continue;
                }
            }
            let Some(mcap) = eval_name_re.captures(name) else {
                self.rule_report(
                    &rel,
                    "eval-name",
                    "name is not <artifact>-eval.md, <artifact>-plan-eval.md, a dated form, a companion, or static evidence",
                );
                continue;
            };
            let Some(text) = self.read_text(&rel) else {
                continue;
            };
            if !status_field(&text).is_empty() {
                self.rule_report(
                    &rel,
                    "eval-status-field",
                    "evaluation must not carry a 'Status:' field; use Verdict",
                );
            }
            for h in ["Summary", "Findings"] {
                self.require_heading(&rel, &text, h);
            }
            let identity = mcap[1].to_string();
            let plan_eval = mcap.get(2).is_some();
            self.check_evaluation_identification(&rel, &text, &identity);

            let rounds = field_values(&text, "Round");
            let verdicts = field_values(&text, "Verdict");
            let mut round: Option<usize> = None;
            if rounds.len() != 1 {
                self.rule_report(
                    &rel,
                    "eval-round",
                    &format!(
                        "expected exactly one top-level 'Round:' field, found {}",
                        rounds.len()
                    ),
                );
            } else if !digits_re.is_match(&rounds[0]) {
                self.rule_report(
                    &rel,
                    "eval-round",
                    &format!(
                        "Round must be a nonnegative decimal integer, found '{}'",
                        rounds[0]
                    ),
                );
            } else {
                round = rounds[0].parse().ok();
            }

            if verdicts.len() != 1 {
                self.rule_report(
                    &rel,
                    "eval-verdict",
                    &format!(
                        "expected exactly one top-level 'Verdict:' field, found {}",
                        verdicts.len()
                    ),
                );
            } else if verdicts[0] != "PASS" && verdicts[0] != "FAIL" {
                self.rule_report(
                    &rel,
                    "eval-verdict",
                    &format!("Verdict must be PASS or FAIL, found '{}'", verdicts[0]),
                );
            }

            let Some(r_num) = round else { continue };
            if verdicts.len() != 1 || (verdicts[0] != "PASS" && verdicts[0] != "FAIL") {
                continue;
            }
            let run_classes = field_values(&text, "Run-Status");
            let run_class = run_classes.first().map(|s| s.as_str());
            let mut non_merits = false;
            if let Some(rc) = run_class {
                if rc == "invalid" || rc == "infrastructure-blocked" {
                    non_merits = true;
                } else {
                    self.rule_report(
                        &rel,
                        "eval-sequence",
                        &format!("Run-Status must be one of invalid, infrastructure-blocked, found '{rc}'"),
                    );
                }
            }
            let commit_vals = {
                let mut c = field_values(&text, "Commit");
                c.extend(field_values(&text, "Reviewed commit"));
                c
            };
            let commit = commit_vals
                .first()
                .and_then(|s| sha_re.find(s).map(|m| m.as_str().to_string()));
            let ev = EvalRecord {
                relative: rel,
                identity: identity.clone(),
                round: r_num,
                verdict: verdicts[0].clone(),
                non_merits,
                plan_eval,
                reset_text: field_values(&text, "Owner-Reset").join(" "),
                commit,
                sha: None,
            };
            events.entry(identity).or_default().push(ev.clone());
            self.evaluation_records.push(ev);
        }

        static OWNER_DEC_RE: OnceLock<Regex> = OnceLock::new();
        let owner_dec_re = OWNER_DEC_RE.get_or_init(|| {
            Regex::new(r"(?i)\bowner\b[^.;]*\b(?:decision|decided|directed|approved)\b|\b(?:decision|decided|directed|approved)\b[^.;]*\bowner\b").unwrap()
        });
        static DIR_RE: OnceLock<Regex> = OnceLock::new();
        let dir_re =
            DIR_RE.get_or_init(|| Regex::new(r"(?i)\bmaterially\s+new\s+direction\b").unwrap());
        static RESET_RE: OnceLock<Regex> = OnceLock::new();
        let reset_re = RESET_RE
            .get_or_init(|| Regex::new(r"(?i)\breset\b[^.;]*\b0\b|\b0\b[^.;]*\breset\b").unwrap());

        for (identity, mut group) in events {
            for ev in group.iter().filter(|e| !e.reset_text.is_empty()) {
                let t = &ev.reset_text;
                let valid = ev.round == 0
                    && t.to_ascii_lowercase()
                        .contains(&identity.to_ascii_lowercase())
                    && owner_dec_re.is_match(t)
                    && dir_re.is_match(t)
                    && reset_re.is_match(t);
                if !valid {
                    self.rule_report(
                        &ev.relative,
                        "eval-sequence",
                        &format!(
                            "Owner-Reset must record an owner decision naming '{identity}', a materially new direction and a reset to 0, with Round: 0"
                        ),
                    );
                }
            }

            if group.len() < 2 {
                if group[0].round != 0 && group[0].reset_text.is_empty() {
                    let rel0 = group[0].relative.clone();
                    let r0 = group[0].round;
                    self.rule_report(
                        &rel0,
                        "eval-sequence",
                        &format!("first evaluation of '{identity}' must be Round: 0, found {r0}"),
                    );
                }
                continue;
            }

            for ev in &mut group {
                ev.sha = self.event_commit(ev.commit.as_deref());
            }
            let unordered: Vec<String> = group
                .iter()
                .filter(|e| e.sha.is_none())
                .map(|e| e.relative.clone())
                .collect();
            if !unordered.is_empty() {
                for rel in unordered {
                    self.rule_report(
                        &rel,
                        "eval-sequence",
                        "cannot order evaluations: the recorded reviewed 'Commit:' is missing or not a commit",
                    );
                }
                continue;
            }

            group.sort_by(|left, right| {
                let l = left.sha.as_deref().unwrap();
                let r = right.sha.as_deref().unwrap();
                if l == r {
                    std::cmp::Ordering::Equal
                } else if self.is_ancestor(l, r) {
                    std::cmp::Ordering::Less
                } else if self.is_ancestor(r, l) {
                    std::cmp::Ordering::Greater
                } else {
                    std::cmp::Ordering::Equal
                }
            });

            if group[0].round != 0 && group[0].reset_text.is_empty() {
                let rel0 = group[0].relative.clone();
                let r0 = group[0].round;
                self.rule_report(
                    &rel0,
                    "eval-sequence",
                    &format!("first evaluation of '{identity}' must be Round: 0, found {r0}"),
                );
            }

            for idx in 1..group.len() {
                let earlier = &group[idx - 1];
                let later = &group[idx];
                let lsha = earlier.sha.as_deref().unwrap();
                let rsha = later.sha.as_deref().unwrap();
                if lsha == rsha || !self.is_ancestor(lsha, rsha) {
                    self.rule_report(
                        &later.relative,
                        "eval-sequence",
                        &format!("ordering is ambiguous against {}", earlier.relative),
                    );
                    continue;
                }
                if !later.reset_text.is_empty() {
                    continue;
                }
                let expected = if earlier.verdict == "FAIL" && !earlier.non_merits {
                    earlier.round + 1
                } else {
                    earlier.round
                };
                if later.round != expected {
                    self.rule_report(
                        &later.relative,
                        "eval-sequence",
                        &format!(
                            "round {} follows {} (round {} {}); expected exactly {expected}, and a reset needs an 'Owner-Reset:' decision",
                            later.round, earlier.relative, earlier.round, earlier.verdict
                        ),
                    );
                }
            }
        }
    }

    fn status_at(&self, sha: &str, relative: &str) -> Option<String> {
        let obj = format!("{sha}:{relative}");
        let text = self.git_utf8(&["show", &obj]).ok()?;
        let statuses = status_field(&text);
        if statuses.len() == 1 {
            Some(statuses[0].clone())
        } else {
            None
        }
    }

    fn status_sequence(
        &self,
        baseline_commit: &str,
        before: &BaselineArtifact,
        artifact: &DocArtifact,
    ) -> Vec<(String, Option<String>)> {
        let range = format!("{baseline_commit}..HEAD");
        let log = self
            .git_utf8(&[
                "log",
                "--reverse",
                "--format=%H",
                &range,
                "--",
                &before.relative,
                &artifact.relative,
            ])
            .unwrap_or_default();
        let mut seq: Vec<(String, Option<String>)> =
            vec![(before.status.clone(), Some(baseline_commit.to_string()))];
        for sha in log.lines().filter(|s| !s.is_empty()) {
            let seen = self
                .status_at(sha, &artifact.relative)
                .or_else(|| self.status_at(sha, &before.relative));
            if let Some(s) = seen {
                seq.push((s, Some(sha.to_string())));
            }
        }
        if let Some(ref st) = artifact.status {
            seq.push((st.clone(), None));
        }
        let mut dedup: Vec<(String, Option<String>)> = Vec::with_capacity(seq.len());
        for item in seq {
            if dedup.last().is_none_or(|prev| prev.0 != item.0) {
                dedup.push(item);
            }
        }
        dedup
    }

    fn prior_status(&self, baseline_commit: &str, relative: &str) -> Option<String> {
        let log = self
            .git_utf8(&["log", "--format=%H", baseline_commit, "--", relative])
            .ok()?;
        for sha in log.lines().filter(|s| !s.is_empty()) {
            if let Some(seen) = self.status_at(sha, relative)
                && seen != "Needs Clarification"
            {
                return Some(seen);
            }
        }
        None
    }

    fn fail_evidence(
        &self,
        artifact: &DocArtifact,
        from: &str,
        entered: Option<&str>,
        returned: Option<&str>,
    ) -> Option<&'static str> {
        static NUM_PFX_RE: OnceLock<Regex> = OnceLock::new();
        let num_pfx = NUM_PFX_RE.get_or_init(|| Regex::new(r"^\d+-").unwrap());
        let base = Path::new(&artifact.relative)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let pid = plan_identity(&artifact.relative);
        let base_s = base.to_string();
        let stripped_s = num_pfx.replace(base, "").into_owned();

        let want_plan_eval = if artifact.kind == "plan" {
            Some(from == "Plan Review")
        } else {
            None
        };
        let candidates: Vec<&EvalRecord> = self
            .evaluation_records
            .iter()
            .filter(|rec| {
                rec.verdict == "FAIL"
                    && !rec.non_merits
                    && (rec.identity == pid || rec.identity == base_s || rec.identity == stripped_s)
                    && want_plan_eval.is_none_or(|w| rec.plan_eval == w)
            })
            .collect();
        if candidates.is_empty() {
            return Some("fail-evidence");
        }
        let mut ambiguous = false;
        for rec in candidates {
            let Some(sha) = self.event_commit(rec.commit.as_deref()) else {
                ambiguous = true;
                continue;
            };
            let Some(ent) = entered else {
                ambiguous = true;
                continue;
            };
            if !self.is_ancestor(&sha, "HEAD") {
                ambiguous = true;
                continue;
            }
            if self.is_ancestor(ent, &sha) && returned.is_none_or(|ret| self.is_ancestor(&sha, ret))
            {
                return None;
            }
        }
        if ambiguous {
            Some("fail-ambiguous")
        } else {
            Some("fail-evidence")
        }
    }

    fn check_transitions(
        &self,
        baseline_commit: &str,
        before: &BaselineArtifact,
        artifact: &DocArtifact,
    ) -> Option<&'static str> {
        let seq = self.status_sequence(baseline_commit, before, artifact);
        let mut prior = if before.status == "Needs Clarification" {
            self.prior_status(baseline_commit, &before.relative)
        } else {
            None
        };
        for idx in 1..seq.len() {
            let (from, entered) = (&seq[idx - 1].0, seq[idx - 1].1.as_deref());
            let (to, returned) = (&seq[idx].0, seq[idx].1.as_deref());
            match legal_step(artifact.kind, from, to, prior.as_deref()) {
                LegalStep::Ambiguous => return Some("ambiguous"),
                LegalStep::Illegal => return Some("illegal"),
                LegalStep::Legal => {}
            }
            if to == "Needs Clarification" {
                prior = Some(from.clone());
            }
            if is_fail_return(artifact.kind, from, to)
                && let Some(problem) = self.fail_evidence(artifact, from, entered, returned)
            {
                return Some(problem);
            }
        }
        None
    }

    fn validate_baseline(&mut self, current: &[DocArtifact]) {
        let Some(base_sha) = self.baseline_commit.clone() else {
            self.notes_stderr.push(
                "validate-repository: snapshot checks only; status transitions were not verified (pass --baseline <ref>)"
                    .to_string(),
            );
            return;
        };

        let mut baseline: HashMap<String, BaselineArtifact> = HashMap::new();
        let listing = self
            .git_utf8(&["ls-tree", "-r", "--name-only", &base_sha, "--", ".docs"])
            .unwrap_or_default();
        for rel in listing.lines().filter(|name| doc_kind(name).is_some()) {
            let obj = format!("{base_sha}:{rel}");
            let Ok(text) = self.git_utf8(&["show", &obj]) else {
                continue;
            };
            let statuses = status_field(&text);
            if statuses.len() != 1 {
                continue;
            }
            let kind = doc_kind(rel).unwrap();
            let key = if kind == "plan" {
                format!("plan:{}", plan_identity(rel))
            } else {
                rel.to_string()
            };
            baseline.insert(
                key,
                BaselineArtifact {
                    relative: rel.to_string(),
                    status: statuses[0].clone(),
                    archived: rel.starts_with(".docs/slice-plans/archive/"),
                },
            );
        }

        for art in current {
            let Some(ref st) = art.status else { continue };
            let key = if art.kind == "plan" {
                format!("plan:{}", plan_identity(&art.relative))
            } else {
                art.relative.clone()
            };
            let Some(before) = baseline.get(&key) else {
                continue;
            };
            let arrow = format!(
                "{} '{}' -> {} '{st}'",
                before.relative, before.status, art.relative
            );
            if before.archived && !art.archived {
                self.report(
                    &art.relative,
                    &format!("baseline: archived plan was reactivated ({arrow})"),
                );
                continue;
            }
            if !before.archived
                && art.archived
                && before.status != "Landed"
                && before.status != "Abandoned"
            {
                self.report(
                    &art.relative,
                    &format!("baseline: archive rename before landing ({arrow})"),
                );
                continue;
            }
            match self.check_transitions(&base_sha, before, art) {
                Some("illegal") => self.report(
                    &art.relative,
                    &format!("baseline: illegal status transition ({arrow})"),
                ),
                Some("ambiguous") => self.report(
                    &art.relative,
                    &format!("baseline: ambiguous clarification restoration; the status before Needs Clarification cannot be established ({arrow})"),
                ),
                Some("fail-ambiguous") => self.report(
                    &art.relative,
                    &format!("baseline: FAIL return evidence cannot be ordered; a matching FAIL evaluation needs a recorded reviewed 'Commit:' at or after the rejected status ({arrow})"),
                ),
                Some("fail-evidence") => self.report(
                    &art.relative,
                    &format!("baseline: FAIL return without a recorded FAIL evaluation ({arrow})"),
                ),
                _ => {}
            }
        }
    }

    fn validate_docs_state(&mut self) {
        let mut artifacts: Vec<DocArtifact> = Vec::new();
        let tracked = self.files.clone();
        for rel in tracked {
            let Some(kind) = doc_kind(&rel) else {
                continue;
            };
            if !rel.ends_with(".md") {
                continue;
            }
            let Some(text) = self.read_text(&rel) else {
                continue;
            };
            let statuses = status_field(&text);
            let status = if statuses.len() == 1 {
                Some(statuses[0].clone())
            } else {
                None
            };
            let archived = rel.starts_with(".docs/slice-plans/archive/");

            if statuses.len() != 1 {
                self.rule_report(
                    &rel,
                    "status-field",
                    &format!(
                        "expected exactly one 'Status:' field, found {}",
                        statuses.len()
                    ),
                );
            } else if let Some(ref st) = status {
                let legal = legal_statuses(kind);
                if !legal.contains(&st.as_str()) {
                    self.rule_report(
                        &rel,
                        "status-token",
                        &format!("illegal {kind} status '{st}'; legal: {}", legal.join(", ")),
                    );
                } else if archived && st != "Landed" && st != "Archived" {
                    self.rule_report(
                        &rel,
                        "archive-status",
                        &format!("archived plan must be Landed or Archived, found '{st}'"),
                    );
                }
            }

            for h in required_doc_headings(kind) {
                self.require_heading(&rel, &text, h);
            }
            self.check_authority(&rel, kind, &text);
            artifacts.push(DocArtifact {
                relative: rel,
                kind,
                status,
                archived,
            });
        }

        let mut plan_groups: BTreeMap<String, Vec<&DocArtifact>> = BTreeMap::new();
        for art in &artifacts {
            if art.kind == "plan" {
                plan_groups
                    .entry(plan_identity(&art.relative))
                    .or_default()
                    .push(art);
            }
        }
        for (identity, plans) in plan_groups {
            let active: Vec<&str> = plans
                .iter()
                .filter(|p| !p.archived)
                .map(|p| p.relative.as_str())
                .collect();
            if active.len() > 1 {
                let mut sorted = active;
                sorted.sort();
                let list = sorted.join(", ");
                for p in &sorted {
                    self.rule_report(
                        p,
                        "plan-identity",
                        &format!("slice '{identity}' has more than one active plan ({list})"),
                    );
                }
            }
        }

        self.validate_living_docs();
        self.validate_evaluations();
        self.validate_baseline(&artifacts);

        let keys: Vec<String> = self.rule_exceptions.keys().cloned().collect();
        for key in keys {
            if !self.rule_exceptions_used.contains(&key) {
                self.report(ALLOWLIST_PATH, &format!("stale rule exception: {key}"));
            }
        }
    }

    fn validate_packaging(&mut self) {
        if let Some(license) = self.read_text("LICENSE") {
            let norm_actual = license.strip_suffix('\n').unwrap_or(&license);
            let norm_expected = MIT_LICENSE.strip_suffix('\n').unwrap_or(MIT_LICENSE);
            if norm_actual != norm_expected {
                self.report(
                    "LICENSE",
                    "must exactly match the canonical MIT license text with 'Copyright (c) 2026 Craig Pfeiffer'",
                );
            }
        }

        let Some(changelog) = self.read_text("CHANGELOG.md") else {
            return;
        };
        let lines: Vec<&str> = changelog
            .split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l))
            .collect();
        let mut outside_fence = Vec::with_capacity(lines.len());
        let mut fence: Option<(char, usize)> = None;
        for line in &lines {
            let marker = parse_fence_line(line);
            if let Some((fc, flen)) = fence {
                outside_fence.push(false);
                if let Some((mc, mlen, mrest)) = marker
                    && mc == fc
                    && mlen >= flen
                    && mrest.trim().is_empty()
                {
                    fence = None;
                }
            } else if let Some((mc, mlen, mrest)) = marker
                && !(mc == '`' && mrest.contains('`'))
            {
                fence = Some((mc, mlen));
                outside_fence.push(false);
            } else {
                outside_fence.push(true);
            }
        }

        let has_041 = lines
            .iter()
            .enumerate()
            .any(|(i, l)| outside_fence[i] && *l == "## [0.4.1]");
        let has_040 = lines
            .iter()
            .enumerate()
            .any(|(i, l)| outside_fence[i] && *l == "## [0.4.0]");
        let has_030 = lines
            .iter()
            .enumerate()
            .any(|(i, l)| outside_fence[i] && *l == "## [0.3.0]");
        let target_heading = if self.release_version.as_deref() == Some("0.4.1")
            || (self.release_version.is_none() && has_041)
        {
            "## [0.4.1]"
        } else if self.release_version.as_deref() == Some("0.4.0")
            || (self.release_version.is_none() && has_040)
        {
            "## [0.4.0]"
        } else if self.release_version.as_deref() == Some("0.3.0") || has_030 {
            "## [0.3.0]"
        } else {
            "## [0.2.0]"
        };
        let headings: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter_map(|(i, l)| {
                if outside_fence[i] && *l == target_heading {
                    Some(i)
                } else {
                    None
                }
            })
            .collect();
        if headings.len() != 1 {
            self.report(
                "CHANGELOG.md",
                &format!(
                    "must contain exactly one '{target_heading}' heading (found {})",
                    headings.len()
                ),
            );
            return;
        }

        static SUB_H2_RE: OnceLock<Regex> = OnceLock::new();
        let sub_h2 = SUB_H2_RE.get_or_init(|| Regex::new(r"^##\s").unwrap());
        static LIST_ITEM_RE: OnceLock<Regex> = OnceLock::new();
        let list_item =
            LIST_ITEM_RE.get_or_init(|| Regex::new(r"^\s*(?:[-*+]|\d+[.)])\s+\S").unwrap());

        let mut has_item = false;
        for idx in (headings[0] + 1)..lines.len() {
            if !outside_fence[idx] {
                continue;
            }
            if sub_h2.is_match(lines[idx]) {
                break;
            }
            if list_item.is_match(lines[idx]) {
                has_item = true;
                break;
            }
        }
        if !has_item {
            self.report(
                "CHANGELOG.md",
                &format!("'{target_heading}' section must contain at least one nonblank Markdown list item"),
            );
        }
    }

    fn validate_instruction_adapters(&mut self) {
        let digest_path = ".docs/status/project-instructions.md";
        let adapters = ["CLAUDE.md", "AGENTS.md", "GEMINI.md"];
        let present = |v: &mut Validator, p: &str| v.safe_node(p, false, true).is_some();

        let mut active = present(self, digest_path);
        if !active {
            for p in adapters {
                if present(self, p)
                    && self
                        .read_text(p)
                        .is_some_and(|t| t.contains("loom:project-instructions"))
                {
                    active = true;
                    break;
                }
            }
        }
        if !active {
            return;
        }

        let Some(digest) = self.read_text(digest_path) else {
            return;
        };
        let norm_cr = digest.replace("\r\n", "\n").replace('\r', "\n");
        let mut normalized = norm_cr.trim_end_matches('\n').to_string();
        normalized.push('\n');
        let expected = sha256_bytes(normalized.as_bytes());

        static BEGIN_RE: OnceLock<Regex> = OnceLock::new();
        let begin_re = BEGIN_RE.get_or_init(|| {
            Regex::new(r"^<!-- loom:project-instructions begin schema=loom-project-instructions/v1 sha256=([0-9a-f]{64}) -->$").unwrap()
        });
        let end_marker = "<!-- loom:project-instructions end -->";
        let mut claude_shared: Option<String> = None;

        for file in adapters {
            if file == "GEMINI.md" && !present(self, file) {
                continue;
            }
            let Some(text) = self.read_text(file) else {
                continue;
            };
            let lines: Vec<&str> = text
                .split('\n')
                .map(|l| l.strip_suffix('\r').unwrap_or(l))
                .collect();
            let begins: Vec<usize> = lines
                .iter()
                .enumerate()
                .filter_map(|(i, l)| if begin_re.is_match(l) { Some(i) } else { None })
                .collect();
            let ends: Vec<usize> = lines
                .iter()
                .enumerate()
                .filter_map(|(i, l)| if *l == end_marker { Some(i) } else { None })
                .collect();
            if begins.len() != 1 || ends.len() != 1 || ends[0] < begins[0] {
                self.report(
                    file,
                    &format!(
                        "expected exactly one loom:project-instructions begin marker followed by one end marker (found {} begin, {} end)",
                        begins.len(),
                        ends.len()
                    ),
                );
                continue;
            }
            let actual = &begin_re.captures(lines[begins[0]]).unwrap()[1];
            if actual != expected {
                self.report(
                    file,
                    &format!(
                        "loom:project-instructions sha256 {actual} does not match canonical digest sha256 {expected}"
                    ),
                );
            }
            let body = &lines[begins[0] + 1..ends[0]];
            let last_bullet = body.iter().rposition(|l| l.starts_with("- "));
            let shared = body[..last_bullet.unwrap_or(body.len())].join("\n");
            if file == "CLAUDE.md" {
                claude_shared = Some(shared);
            } else if let Some(ref cs) = claude_shared
                && &shared != cs
            {
                self.report(
                    file,
                    "loom:project-instructions shared lines differ from CLAUDE.md (only the final client-specific bullet may differ)",
                );
            }
        }
    }
}

fn parse_fence_line(line: &str) -> Option<(char, usize, &str)> {
    let leading = line.bytes().take_while(|b| *b == b' ').count();
    if leading > 3 {
        return None;
    }
    let rest = &line[leading..];
    let first = rest.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = rest.bytes().take_while(|b| *b == (first as u8)).count();
    if count < 3 {
        return None;
    }
    Some((first, count, &rest[count..]))
}

fn is_living_doc_path(rel: &str) -> bool {
    matches!(
        rel,
        "README.md"
            | ".docs/status/handoff.md"
            | ".docs/status/progress.md"
            | ".docs/status/roadmap.md"
    )
}

fn preceding_is_word_or_path_sep(s: &str, byte_idx: usize) -> bool {
    let Some(prev) = s[..byte_idx].chars().next_back() else {
        return false;
    };
    prev.is_alphanumeric() || matches!(prev, '_' | '/' | '.' | '-')
}

fn match_thin_adapter(rel: &str) -> Option<(String, &'static str)> {
    static CMD_RE: OnceLock<Regex> = OnceLock::new();
    let cmd_re = CMD_RE.get_or_init(|| Regex::new(r"^plugins/loom/commands/([^/]+)\.md$").unwrap());
    static AGT_RE: OnceLock<Regex> = OnceLock::new();
    let agt_re = AGT_RE.get_or_init(|| Regex::new(r"^plugins/loom/agents/([^/]+)\.md$").unwrap());
    static AG_SK_RE: OnceLock<Regex> = OnceLock::new();
    let ag_sk_re =
        AG_SK_RE.get_or_init(|| Regex::new(r"^\.agents/skills/(loom-[^/]+)/SKILL\.md$").unwrap());

    if let Some(c) = cmd_re.captures(rel) {
        return Some((format!("skills/loom-{}/SKILL.md", &c[1]), "command"));
    }
    if let Some(c) = agt_re.captures(rel) {
        return Some((format!("roles/{}.md", &c[1]), "agent"));
    }
    if let Some(c) = ag_sk_re.captures(rel) {
        return Some((format!("skills/{}/SKILL.md", &c[1]), "antigravitySkill"));
    }
    None
}

fn match_frontmatter_schema(rel: &str) -> Option<(&'static str, &'static str)> {
    static CMD_RE: OnceLock<Regex> = OnceLock::new();
    let cmd_re = CMD_RE.get_or_init(|| Regex::new(r"^plugins/loom/commands/[^/]+\.md$").unwrap());
    static AGT_RE: OnceLock<Regex> = OnceLock::new();
    let agt_re = AGT_RE.get_or_init(|| Regex::new(r"^plugins/loom/agents/[^/]+\.md$").unwrap());
    static SK_RE: OnceLock<Regex> = OnceLock::new();
    let sk_re = SK_RE.get_or_init(|| Regex::new(r"^plugins/loom/skills/.+/SKILL\.md$").unwrap());
    static AG_RE: OnceLock<Regex> = OnceLock::new();
    let ag_re = AG_RE.get_or_init(|| Regex::new(r"^\.agents/skills/.+/SKILL\.md$").unwrap());

    if cmd_re.is_match(rel) {
        Some((
            "scripts/schemas/command-frontmatter-v1.schema.json",
            "command",
        ))
    } else if agt_re.is_match(rel) {
        Some(("scripts/schemas/agent-frontmatter-v1.schema.json", "agent"))
    } else if sk_re.is_match(rel) {
        Some(("scripts/schemas/skill-frontmatter-v1.schema.json", "skill"))
    } else if ag_re.is_match(rel) {
        Some((
            "scripts/schemas/skill-frontmatter-v1.schema.json",
            "antigravitySkill",
        ))
    } else {
        None
    }
}

fn has_unqualified_claim_in_str(text: &str) -> bool {
    static PROHIBITED_RE: OnceLock<Regex> = OnceLock::new();
    let proh = PROHIBITED_RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:self-favoring\s+is\s+impossible|blind(?:-reviewed)?(?:\s+evaluation)?|impartial(?:ity)?(?:\s+by\s+construction)?|anonymous(?:ly)?(?:\s+evaluator)?|impossible)\b").unwrap()
    });
    static QUAL_RE: OnceLock<Regex> = OnceLock::new();
    let qual = QUAL_RE.get_or_init(|| {
        let escaped = regex::escape(INDEPENDENT_EVALUATION_CLAIM);
        Regex::new(&format!(r"(?i)^[ \t:;,()\[\]—–-]*{escaped}")).unwrap()
    });
    for m in proh.find_iter(text) {
        if !qual.is_match(&text[m.end()..]) {
            return true;
        }
    }
    false
}

fn has_unqualified_claim_in_json(val: &Value) -> bool {
    match val {
        Value::String(s) => has_unqualified_claim_in_str(s),
        Value::Array(arr) => arr.iter().any(has_unqualified_claim_in_json),
        Value::Object(map) => map.values().any(has_unqualified_claim_in_json),
        _ => false,
    }
}

fn is_catalog_shaped(val: &Value) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    obj.get("name").is_some_and(|v| v.is_string())
        && obj.get("owner").is_some_and(|v| v.is_object())
        && obj.get("plugins").is_some_and(|v| v.is_array())
}

fn walk_non_git(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name();
        if name == ".git" || name == ".check-cache" || name == "node_modules" {
            continue;
        }
        let full = entry.path();
        let rel = full
            .strip_prefix(root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let Ok(st) = fs::symlink_metadata(&full) else {
            continue;
        };
        if st.file_type().is_symlink() {
            out.push(rel);
        } else if st.is_dir() {
            walk_non_git(root, &full, out);
        } else if st.is_file() {
            out.push(rel);
        }
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !path.is_absolute() {
                    out.push("..");
                }
            }
            c => out.push(c),
        }
    }
    out
}

fn is_inside(parent: &Path, child: &Path) -> bool {
    child == parent || child.starts_with(parent)
}

fn normalize_posix_rel(raw: &str) -> String {
    let mut stack: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if stack.last().is_some_and(|s| *s != "..") {
                stack.pop();
            } else {
                stack.push("..");
            }
        } else {
            stack.push(seg);
        }
    }
    if stack.is_empty() {
        ".".to_string()
    } else {
        stack.join("/")
    }
}

fn posix_dirname(p: &str) -> &str {
    match p.rfind('/') {
        None => ".",
        Some(0) => "/",
        Some(idx) => &p[..idx],
    }
}

fn posix_join_normalize(dir: &str, rel: &str) -> String {
    if rel.starts_with('/') {
        return rel.to_string();
    }
    let joined = if dir == "." || dir.is_empty() {
        rel.to_string()
    } else if dir == "/" {
        format!("/{rel}")
    } else {
        format!("{dir}/{rel}")
    };
    normalize_posix_rel(&joined)
}

fn decode_uri_component(raw: &str) -> Result<String, ()> {
    let bytes = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(());
            }
            let h = from_hex(bytes[i + 1]).ok_or(())?;
            let l = from_hex(bytes[i + 2]).ok_or(())?;
            out.push((h << 4) | l);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| ())
}

fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn doc_kind(rel: &str) -> Option<&'static str> {
    static SPEC_RE: OnceLock<Regex> = OnceLock::new();
    let spec_re = SPEC_RE.get_or_init(|| Regex::new(r"^\.docs/spec/\d\d-[^/]+\.md$").unwrap());
    static ADR_RE: OnceLock<Regex> = OnceLock::new();
    let adr_re = ADR_RE.get_or_init(|| Regex::new(r"^\.docs/ADR/\d{4}-[^/]+\.md$").unwrap());
    static PLAN_RE: OnceLock<Regex> = OnceLock::new();
    let plan_re =
        PLAN_RE.get_or_init(|| Regex::new(r"^\.docs/slice-plans/(?:archive/)?[^/]+\.md$").unwrap());

    if spec_re.is_match(rel) {
        Some("spec")
    } else if adr_re.is_match(rel) {
        Some("adr")
    } else if plan_re.is_match(rel) && !rel.ends_with("/README.md") {
        Some("plan")
    } else {
        None
    }
}

fn plan_identity(rel: &str) -> String {
    let stem = Path::new(rel)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    stem.strip_suffix("-plan").unwrap_or(stem).to_string()
}

fn header_lines(text: &str) -> Vec<&str> {
    static FENCE_RE: OnceLock<Regex> = OnceLock::new();
    let fence_re = FENCE_RE.get_or_init(|| Regex::new(r"^\s*(?:```|~~~)").unwrap());
    static H26_RE: OnceLock<Regex> = OnceLock::new();
    let h26_re = H26_RE.get_or_init(|| Regex::new(r"^#{2,6}\s").unwrap());

    let mut out = Vec::new();
    let mut fenced = false;
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if fence_re.is_match(line) {
            fenced = !fenced;
        }
        if !fenced && h26_re.is_match(line) {
            break;
        }
        out.push(line);
    }
    out
}

fn field_values(text: &str, name: &str) -> Vec<String> {
    let prefix = format!("{name}:");
    header_lines(text)
        .into_iter()
        .filter_map(|l| l.strip_prefix(&prefix).map(|rest| rest.trim().to_string()))
        .collect()
}

fn status_field(text: &str) -> Vec<String> {
    field_values(text, "Status")
}

fn section_text(text: &str, name: &str) -> String {
    let start_re = Regex::new(&format!(r"(?i)^##\s+{}\b", regex::escape(name))).unwrap();
    static NEXT_H2_RE: OnceLock<Regex> = OnceLock::new();
    let next_h2 = NEXT_H2_RE.get_or_init(|| Regex::new(r"^##\s").unwrap());
    let lines: Vec<&str> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let Some(start) = lines.iter().position(|l| start_re.is_match(l)) else {
        return String::new();
    };
    let rest = &lines[start + 1..];
    let end = rest
        .iter()
        .position(|l| next_h2.is_match(l))
        .unwrap_or(rest.len());
    rest[..end].join("\n")
}

fn identification_lines(text: &str, name: &str) -> Vec<String> {
    let hdr = field_values(text, name);
    if !hdr.is_empty() {
        return hdr;
    }
    static FENCE_RE: OnceLock<Regex> = OnceLock::new();
    let fence_re = FENCE_RE.get_or_init(|| Regex::new(r"^\s*(?:```|~~~)").unwrap());
    let line_re = Regex::new(&format!(
        r"(?i)^\s*(?:[-*]\s*)?(?:\*\*)?{}:(?:\*\*)?\s*(.*)$",
        regex::escape(name)
    ))
    .unwrap();
    let mut found = Vec::new();
    let mut fenced = false;
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if fence_re.is_match(line) {
            fenced = !fenced;
        }
        if !fenced && let Some(caps) = line_re.captures(line) {
            found.push(caps[1].trim().to_string());
        }
    }
    found
}

fn slug_rule(value: &str) -> String {
    static NON_ALNUM_RE: OnceLock<Regex> = OnceLock::new();
    let re = NON_ALNUM_RE.get_or_init(|| Regex::new(r"[^a-z0-9]+").unwrap());
    let lower = value.to_ascii_lowercase();
    re.replace_all(&lower, "-").trim_matches('-').to_string()
}

fn legal_statuses(kind: &str) -> &'static [&'static str] {
    match kind {
        "spec" => &[
            "Draft",
            "Plan Review",
            "Approved",
            "Needs Clarification",
            "Abandoned",
        ],
        "adr" => &[
            "Draft",
            "Plan Review",
            "Accepted",
            "Needs Clarification",
            "Abandoned",
        ],
        "plan" => &[
            "Draft",
            "Plan Review",
            "Approved",
            "In Progress",
            "Implemented",
            "Ready to Publish",
            "Landed",
            "Archived",
            "Needs Clarification",
            "Abandoned",
        ],
        _ => &[],
    }
}

fn required_doc_headings(kind: &str) -> &'static [&'static str] {
    match kind {
        "spec" => &["Authority"],
        "adr" => &["Context", "Decision", "Consequences"],
        "plan" => &[
            "Context",
            "Out of Scope & Threat-Model Boundary",
            "Steps",
            "Verification",
            "Revision Log",
        ],
        _ => &[],
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LegalStep {
    Legal,
    Illegal,
    Ambiguous,
}

fn legal_step(kind: &str, from: &str, to: &str, prior: Option<&str>) -> LegalStep {
    if from == to {
        return LegalStep::Legal;
    }
    if matches!(from, "Abandoned" | "Archived" | "Accepted")
        || !legal_statuses(kind).contains(&from)
    {
        return LegalStep::Illegal;
    }
    if to == "Abandoned" || to == "Needs Clarification" {
        return LegalStep::Legal;
    }
    if from == "Needs Clarification" {
        return match prior {
            None => LegalStep::Ambiguous,
            Some(p) => {
                if to == p {
                    LegalStep::Legal
                } else {
                    LegalStep::Illegal
                }
            }
        };
    }
    let ok = match (kind, from) {
        ("spec", "Draft") => to == "Plan Review",
        ("spec", "Plan Review") => to == "Approved" || to == "Draft",
        ("spec", "Approved") => to == "Draft" || to == "Plan Review",
        ("adr", "Draft") => to == "Plan Review",
        ("adr", "Plan Review") => to == "Accepted" || to == "Draft",
        ("plan", "Draft") => to == "Plan Review",
        ("plan", "Plan Review") => to == "Approved" || to == "Draft",
        ("plan", "Approved") => to == "In Progress",
        ("plan", "In Progress") => to == "Implemented",
        ("plan", "Implemented") => to == "Ready to Publish" || to == "In Progress",
        ("plan", "Ready to Publish") => to == "Landed",
        ("plan", "Landed") => to == "Archived",
        _ => false,
    };
    if ok {
        LegalStep::Legal
    } else {
        LegalStep::Illegal
    }
}

fn is_fail_return(kind: &str, from: &str, to: &str) -> bool {
    (from == "Plan Review" && to == "Draft")
        || (kind == "plan" && from == "Implemented" && to == "In Progress")
}

fn resolve_baseline(root: &Path, reference: &str) -> Result<String, String> {
    if reference.contains('\0') || reference.starts_with('-') {
        return Err(format!("invalid baseline ref: {reference}"));
    }
    let exists = |name: &str| {
        Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["show-ref", "--verify", "--quiet", name])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    let namespaces = ["", "refs/tags/", "refs/heads/", "refs/remotes/"]
        .iter()
        .filter(|prefix| exists(&format!("{prefix}{reference}")))
        .count();
    if namespaces > 1 {
        return Err(format!("ambiguous baseline ref: {reference}"));
    }
    let obj = format!("{reference}^{{commit}}");
    let res = run_git(
        root,
        &["rev-parse", "--verify", "--quiet", "--end-of-options", &obj],
    );
    if res.code == 0 && !res.stdout.is_empty() {
        Ok(res.stdout.trim().to_string())
    } else {
        Err(format!("baseline ref is unavailable: {reference}"))
    }
}

pub fn run_captured(args: &[String]) -> (i32, String, String) {
    let mut root_arg: Option<PathBuf> = None;
    let mut mode: Option<Mode> = None;
    let mut baseline_ref: Option<String> = None;
    let mut release_version: Option<String> = None;

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--root" => {
                if root_arg.is_some() {
                    return usage_captured("unknown or repeated argument: --root");
                }
                if i + 1 >= args.len() || args[i + 1].starts_with("--") {
                    return usage_captured("--root requires a path");
                }
                let p = PathBuf::from(&args[i + 1]);
                let abs = if p.is_absolute() {
                    p
                } else {
                    env::current_dir()
                        .unwrap_or_else(|_| PathBuf::from("."))
                        .join(p)
                };
                root_arg = Some(normalize_lexical(&abs));
                i += 2;
            }
            "--baseline" => {
                if baseline_ref.is_some() {
                    return usage_captured("unknown or repeated argument: --baseline");
                }
                if i + 1 >= args.len() || args[i + 1].starts_with('-') {
                    return usage_captured("--baseline requires a Git ref");
                }
                baseline_ref = Some(args[i + 1].clone());
                i += 2;
            }
            "--release" => {
                if release_version.is_some() {
                    return usage_captured("unknown or repeated argument: --release");
                }
                if i + 1 >= args.len() || args[i + 1].starts_with('-') {
                    return usage_captured("--release requires a release version");
                }
                release_version = Some(args[i + 1].clone());
                i += 2;
            }
            "--metadata" | "--links" | "--all" => {
                if mode.is_some() {
                    return usage_captured(&format!("unknown or repeated argument: {a}"));
                }
                mode = Some(match a {
                    "--metadata" => Mode::Metadata,
                    "--links" => Mode::Links,
                    _ => Mode::All,
                });
                i += 1;
            }
            _ => return usage_captured(&format!("unknown or repeated argument: {a}")),
        }
    }

    if mode.is_none() && release_version.is_some() {
        mode = Some(Mode::Metadata);
    }
    let Some(mode) = mode else {
        return usage_captured("exactly one of --metadata, --links, or --all is required");
    };
    if baseline_ref.is_some() && mode != Mode::All {
        return usage_captured("--baseline is only valid with --all");
    }

    let raw_root = match root_arg {
        Some(r) => r,
        None => {
            let probe_dir = env::var("LOOM_VALIDATE_SCRIPT_DIR")
                .ok()
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
            let res = run_git(&probe_dir, &["rev-parse", "--show-toplevel"]);
            if res.code != 0 || res.stdout.is_empty() {
                return usage_captured("cannot resolve Git root; pass --root");
            }
            PathBuf::from(res.stdout.trim())
        }
    };
    let Ok(root) = fs::canonicalize(&raw_root) else {
        return (
            2,
            String::new(),
            format!(
                "validate-repository: cannot canonicalize root: {}\n",
                raw_root.display()
            ),
        );
    };

    let baseline_commit = match baseline_ref.as_deref() {
        Some(r) => match resolve_baseline(&root, r) {
            Ok(sha) => Some(sha),
            Err(msg) => return usage_captured(&msg),
        },
        None => None,
    };

    let mut v = Validator::new(root, mode, baseline_commit, release_version);
    if matches!(mode, Mode::Links | Mode::All) {
        v.load_allowlist();
    }
    if matches!(mode, Mode::Metadata | Mode::All) {
        v.validate_metadata();
    }
    if matches!(mode, Mode::Links | Mode::All) {
        v.validate_links();
    }
    if mode == Mode::All {
        v.validate_docs_state();
        v.validate_packaging();
        v.validate_instruction_adapters();
    }

    let mut stderr = String::new();
    for note in &v.notes_stderr {
        stderr.push_str(note);
        stderr.push('\n');
    }
    v.diagnostics.sort();
    for line in &v.diagnostics {
        stderr.push_str(line);
        stderr.push('\n');
    }
    if !v.diagnostics.is_empty() {
        return (1, String::new(), stderr);
    }
    (
        0,
        format!("Repository {} validation passed\n", mode.as_str()),
        stderr,
    )
}

pub fn main(args: &[String]) -> i32 {
    let (code, stdout, stderr) = run_captured(args);
    if !stderr.is_empty() {
        eprint!("{stderr}");
    }
    if !stdout.is_empty() {
        print!("{stdout}");
        let _ = io::stdout().flush();
    }
    code
}

fn usage_captured(msg: &str) -> (i32, String, String) {
    (
        2,
        String::new(),
        format!("validate-repository: {msg}\n{USAGE_TEXT}\n"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_join_and_uri_decode_handle_relative_and_utf8() {
        assert_eq!(
            posix_join_normalize("docs/sub", "../other.md"),
            "docs/other.md"
        );
        assert_eq!(posix_join_normalize(".", "file.md"), "file.md");
        assert_eq!(
            posix_join_normalize("docs", "../../outside.md"),
            "../outside.md"
        );
        assert_eq!(
            decode_uri_component("caf%C3%A9%20file.md").unwrap(),
            "café file.md"
        );
        assert!(decode_uri_component("other%ZZ.md").is_err());
    }

    #[test]
    fn prohibited_evaluation_claim_checks_immediate_qualification() {
        assert!(has_unqualified_claim_in_str("blind evaluation"));
        assert!(!has_unqualified_claim_in_str(
            "blind evaluation — independent cold-agent evaluation with controlled inputs"
        ));
        assert!(has_unqualified_claim_in_str(
            "blind evaluation\nindependent cold-agent evaluation with controlled inputs"
        ));
    }

    #[test]
    fn eval_filename_regex_handles_plan_and_dated_forms() {
        let re = Regex::new(r"^(?:\d{4}-\d{2}-\d{2}-)?(.+?)(-plan)?-eval\.md$").unwrap();
        let c1 = re.captures("p-plan-eval.md").unwrap();
        assert_eq!(&c1[1], "p");
        assert!(c1.get(2).is_some());
        let c2 = re.captures("2026-01-02-r-eval.md").unwrap();
        assert_eq!(&c2[1], "r");
        assert!(c2.get(2).is_none());
    }
}
