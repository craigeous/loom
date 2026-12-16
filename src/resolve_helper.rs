use serde_json::Value;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use crate::util::{is_executable_regular_file, is_strictly_contained, is_valid_semver};

const EXPECTED_NAME: &str = "loom";
const ALLOWED_HELPERS: &[&str] = &[
    "loom-coord",
    "loom-verify-identity",
    "loom-review",
    "loom-eval-workspace",
    "loom-doctor",
    "loom-profile",
];

fn usage() -> i32 {
    eprintln!("usage: loom-resolve-helper claude <helper>");
    eprintln!("       loom-resolve-helper codex <absolute-skill-source-path> <helper>");
    eprintln!("       loom-resolve-helper antigravity <absolute-skill-source-path> <helper>");
    1
}

fn fail(msg: &str) -> i32 {
    eprintln!("loom-resolve-helper: {msg}");
    2
}

fn is_allowed_helper(helper: &str) -> bool {
    ALLOWED_HELPERS.contains(&helper)
}

fn frontmatter_name(path: &Path) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let mut in_fm = false;
    let mut name: Option<String> = None;
    for raw_line in raw.lines() {
        let line = raw_line.trim_end_matches('\r');
        if !in_fm {
            if line == "---" {
                in_fm = true;
                continue;
            }
            return None;
        }
        if line == "---" {
            break;
        }
        if let Some(rest) = line.strip_prefix("name: ") {
            name = Some(rest.to_string());
        } else if let Some(rest) = line.strip_prefix("name:") {
            name = Some(rest.to_string());
        }
    }
    name.filter(|s| !s.is_empty())
}

fn validate_manifest(root: &Path, relpath: &str) -> Result<(), String> {
    let manifest_path = root.join(relpath);
    if fs::symlink_metadata(&manifest_path).is_err() {
        return Err(format!("manifest not found: {relpath}"));
    }
    let canon_manifest = fs::canonicalize(&manifest_path)
        .map_err(|_| format!("manifest cannot be canonicalized: {relpath}"))?;
    if !is_strictly_contained(&canon_manifest, root) {
        return Err(format!("manifest escapes plugin root: {relpath}"));
    }
    let meta = fs::metadata(&canon_manifest)
        .map_err(|_| format!("manifest is not a regular file: {relpath}"))?;
    if !meta.is_file() {
        return Err(format!("manifest is not a regular file: {relpath}"));
    }
    let text = fs::read_to_string(&canon_manifest)
        .map_err(|_| format!("manifest is not valid JSON: {relpath}"))?;
    let val: Value = serde_json::from_str(&text)
        .map_err(|_| format!("manifest is not valid JSON: {relpath}"))?;
    let name = val.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let version = val.get("version").and_then(|v| v.as_str()).unwrap_or("");
    if name != EXPECTED_NAME {
        return Err(format!("manifest name mismatch: {relpath}"));
    }
    if !is_valid_semver(version) {
        return Err(format!("manifest version mismatch: {relpath}"));
    }
    Ok(())
}

fn resolve_helper_path(root: &Path, helper: &str) -> Result<PathBuf, String> {
    if !is_allowed_helper(helper) {
        return Err(format!("helper not allowlisted: {helper}"));
    }
    let bin_dir = root.join("bin");
    if !bin_dir.is_dir() {
        return Err("helper directory missing".to_string());
    }
    let canon_bin = fs::canonicalize(&bin_dir)
        .map_err(|_| "helper directory cannot be canonicalized".to_string())?;
    if !is_strictly_contained(&canon_bin, root) {
        return Err("helper directory escapes plugin root".to_string());
    }
    let helper_path = root.join("bin").join(helper);
    if fs::symlink_metadata(&helper_path).is_err() {
        return Err(format!("helper not found: {helper}"));
    }
    let canon_helper = fs::canonicalize(&helper_path)
        .map_err(|_| format!("helper cannot be canonicalized: {helper}"))?;
    if canon_helper.parent() != Some(canon_bin.as_path()) {
        return Err(format!("helper is not a direct child of bin/: {helper}"));
    }
    if !is_strictly_contained(&canon_helper, root) {
        return Err(format!("helper escapes plugin root: {helper}"));
    }
    let meta = fs::metadata(&canon_helper)
        .map_err(|_| format!("helper is not a regular file: {helper}"))?;
    if !meta.is_file() {
        return Err(format!("helper is not a regular file: {helper}"));
    }
    if !is_executable_regular_file(&canon_helper) {
        return Err(format!("helper is not executable: {helper}"));
    }
    Ok(canon_helper)
}

fn resolve_claude(helper: &str) -> i32 {
    let input = std::env::var("CLAUDE_PLUGIN_ROOT").unwrap_or_default();
    if input.is_empty() {
        return fail("CLAUDE_PLUGIN_ROOT is empty or unset");
    }
    if !input.starts_with('/') {
        return fail("CLAUDE_PLUGIN_ROOT is not absolute");
    }
    let input_path = Path::new(&input);
    if !input_path.is_dir() {
        return fail("CLAUDE_PLUGIN_ROOT is not a directory");
    }
    let Ok(root) = fs::canonicalize(input_path) else {
        return fail("CLAUDE_PLUGIN_ROOT cannot be canonicalized");
    };
    if let Err(e) = validate_manifest(&root, ".claude-plugin/plugin.json") {
        return fail(&e);
    }
    match resolve_helper_path(&root, helper) {
        Ok(p) => {
            println!("{}", p.display());
            0
        }
        Err(e) => fail(&e),
    }
}

struct ParsedSkill {
    skill_name: String,
    canon_skill: PathBuf,
    skill_dir: PathBuf,
}

fn parse_and_validate_skill(source: &str) -> Result<ParsedSkill, String> {
    if !source.starts_with('/') {
        return Err("skill source path is not absolute".to_string());
    }
    let Some((_, after_skills)) = source.rsplit_once("/skills/") else {
        return Err("skill source path does not end in skills/<skill>/SKILL.md".to_string());
    };
    let Some(skill_name) = after_skills.strip_suffix("/SKILL.md") else {
        return Err("skill source path does not end in skills/<skill>/SKILL.md".to_string());
    };
    if skill_name.is_empty() || skill_name.contains('/') {
        return Err("skill source path has a malformed skill segment".to_string());
    }
    let src_path = Path::new(source);
    if fs::symlink_metadata(src_path).is_err() {
        return Err("skill source path does not exist".to_string());
    }
    let canon_skill = fs::canonicalize(src_path)
        .map_err(|_| "skill source cannot be canonicalized".to_string())?;
    let meta =
        fs::metadata(&canon_skill).map_err(|_| "skill source is not a regular file".to_string())?;
    if !meta.is_file() {
        return Err("skill source is not a regular file".to_string());
    }
    let skill_dir = canon_skill
        .parent()
        .ok_or_else(|| "skill directory identity mismatch after canonicalization".to_string())?
        .to_path_buf();
    if skill_dir.file_name() != Some(OsStr::new(skill_name)) {
        return Err("skill directory identity mismatch after canonicalization".to_string());
    }
    let fm_name = frontmatter_name(&canon_skill)
        .ok_or_else(|| "skill frontmatter has no name".to_string())?;
    if fm_name != skill_name {
        return Err("skill frontmatter name does not match directory".to_string());
    }
    Ok(ParsedSkill {
        skill_name: skill_name.to_string(),
        canon_skill,
        skill_dir,
    })
}

fn resolve_codex(source: &str, helper: &str) -> i32 {
    // Intentionally never reads CLAUDE_PLUGIN_ROOT, PLUGIN_ROOT, CODEX_HOME, or PATH.
    let parsed = match parse_and_validate_skill(source) {
        Ok(p) => p,
        Err(e) => return fail(&e),
    };
    let Some(root_candidate) = parsed.skill_dir.parent().and_then(|p| p.parent()) else {
        return fail("plugin root candidate is not a directory");
    };
    if !root_candidate.is_dir() {
        return fail("plugin root candidate is not a directory");
    }
    let Ok(root) = fs::canonicalize(root_candidate) else {
        return fail("plugin root cannot be canonicalized");
    };
    let expected_skill = root
        .join("skills")
        .join(&parsed.skill_name)
        .join("SKILL.md");
    if fs::symlink_metadata(&expected_skill).is_err() {
        return fail("resolved root does not contain the selected skill");
    }
    let Ok(canon_expected_skill) = fs::canonicalize(&expected_skill) else {
        return fail("resolved skill path cannot be canonicalized");
    };
    if canon_expected_skill != parsed.canon_skill {
        return fail("resolved root does not physically contain the selected skill");
    }
    if let Err(e) = validate_manifest(&root, ".codex-plugin/plugin.json") {
        return fail(&e);
    }
    match resolve_helper_path(&root, helper) {
        Ok(p) => {
            println!("{}", p.display());
            0
        }
        Err(e) => fail(&e),
    }
}

fn resolve_antigravity(source: &str, helper: &str) -> i32 {
    let parsed = match parse_and_validate_skill(source) {
        Ok(p) => p,
        Err(e) => return fail(&e),
    };
    let Some(parent_candidate) = parsed.skill_dir.parent().and_then(|p| p.parent()) else {
        return fail("skill container root is not a directory");
    };
    if !parent_candidate.is_dir() {
        return fail("skill container root is not a directory");
    }
    let Ok(parent_root) = fs::canonicalize(parent_candidate) else {
        return fail("skill container root cannot be canonicalized");
    };

    let root = if parent_root.file_name() == Some(OsStr::new(".agents")) {
        let Some(repo_parent) = parent_root.parent() else {
            return fail("repository root cannot be canonicalized");
        };
        let Ok(repo_root) = fs::canonicalize(repo_parent) else {
            return fail("repository root cannot be canonicalized");
        };
        let candidate = repo_root.join("plugins").join("loom");
        if !candidate.is_dir() {
            return fail("plugin root candidate is not a directory");
        }
        let Ok(canon_plugin) = fs::canonicalize(&candidate) else {
            return fail("plugin root cannot be canonicalized");
        };
        if !is_strictly_contained(&parsed.canon_skill, &repo_root.join(".agents")) {
            return fail("skill source escapes .agents root");
        }
        canon_plugin
    } else {
        parent_root
    };

    let expected_skill = root
        .join("skills")
        .join(&parsed.skill_name)
        .join("SKILL.md");
    if fs::symlink_metadata(&expected_skill).is_err() {
        return fail("resolved root does not contain the selected skill");
    }
    let Ok(canon_expected_skill) = fs::canonicalize(&expected_skill) else {
        return fail("resolved skill path cannot be canonicalized");
    };
    if !is_strictly_contained(&canon_expected_skill, &root) {
        return fail("resolved skill escapes plugin root");
    }
    if let Err(e) = validate_manifest(&root, ".codex-plugin/plugin.json") {
        return fail(&e);
    }
    if let Err(e) = validate_manifest(&root, ".claude-plugin/plugin.json") {
        return fail(&e);
    }
    match resolve_helper_path(&root, helper) {
        Ok(p) => {
            println!("{}", p.display());
            0
        }
        Err(e) => fail(&e),
    }
}

pub fn main(args: &[String]) -> i32 {
    if args.is_empty() {
        return usage();
    }
    match args[0].as_str() {
        "claude" => {
            if args.len() != 2 {
                return usage();
            }
            resolve_claude(&args[1])
        }
        "codex" => {
            if args.len() != 3 {
                return usage();
            }
            resolve_codex(&args[1], &args[2])
        }
        "antigravity" => {
            if args.len() != 3 {
                return usage();
            }
            resolve_antigravity(&args[1], &args[2])
        }
        _ => usage(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_and_usage_reject_unknown_modes() {
        assert!(is_allowed_helper("loom-coord"));
        assert!(is_allowed_helper("loom-profile"));
        assert!(!is_allowed_helper("loom-host-hc"));
        assert_eq!(main(&["herdr".to_string(), "loom-coord".to_string()]), 1);
    }

    #[test]
    fn resolves_real_repo_antigravity_and_codex_paths() {
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let ag_skill = repo.join(".agents/skills/loom-run/SKILL.md");
        assert_eq!(
            main(&[
                "antigravity".to_string(),
                ag_skill.display().to_string(),
                "loom-coord".to_string()
            ]),
            0
        );
        let codex_skill = repo.join("plugins/loom/skills/loom-run/SKILL.md");
        assert_eq!(
            main(&[
                "codex".to_string(),
                codex_skill.display().to_string(),
                "loom-profile".to_string()
            ]),
            0
        );
    }
}
