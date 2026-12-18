use crate::common;

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

const SHIM_REL_PATH: &str = "plugins/loom/bin/loom-resolve-helper";

struct PluginFixture {
    _dir: common::TempDir,
    root: PathBuf,
    skill: PathBuf,
}

impl PluginFixture {
    fn new() -> Self {
        let dir = common::TempDir::new("loom-resolve-helper");
        let root = dir.path().to_path_buf();
        common::write_file(
            &root.join(".claude-plugin/plugin.json"),
            r#"{"name":"loom","version":"0.2.0"}"#,
        );
        common::write_file(
            &root.join(".codex-plugin/plugin.json"),
            r#"{"name":"loom","version":"0.2.0"}"#,
        );
        let skill = root.join("skills/loom-run/SKILL.md");
        common::write_file(&skill, "---\nname: loom-run\ndescription: x\n---\nbody\n");
        common::write_executable(
            &root.join("bin/loom-coord"),
            "#!/usr/bin/env bash\necho hi\n",
        );
        for helper in [
            "loom-verify-identity",
            "loom-review",
            "loom-eval-workspace",
            "loom-doctor",
        ] {
            common::write_executable(
                &root.join("bin").join(helper),
                "#!/usr/bin/env bash\nexit 0\n",
            );
        }
        Self {
            _dir: dir,
            root,
            skill,
        }
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn root_str(&self) -> &str {
        self.root.to_str().expect("UTF-8 fixture root path")
    }

    fn skill_path(&self) -> &Path {
        &self.skill
    }

    fn skill_str(&self) -> &str {
        self.skill.to_str().expect("UTF-8 fixture skill path")
    }

    fn bin_path(&self, helper: &str) -> PathBuf {
        self.root.join("bin").join(helper)
    }

    fn claude_manifest(&self) -> PathBuf {
        self.root.join(".claude-plugin/plugin.json")
    }

    fn codex_manifest(&self) -> PathBuf {
        self.root.join(".codex-plugin/plugin.json")
    }
}

struct AgentsRepoFixture {
    _dir: common::TempDir,
    root: PathBuf,
    agents_skill: PathBuf,
}

impl AgentsRepoFixture {
    fn new(
        claude_ver: &str,
        codex_ver: &str,
        agents_skill_name: &str,
        with_plugin_skill: bool,
    ) -> Self {
        let dir = common::TempDir::new("loom-resolve-agents");
        let root = dir.path().to_path_buf();
        common::write_file(
            &root.join("plugins/loom/.claude-plugin/plugin.json"),
            &format!(r#"{{"name":"loom","version":"{claude_ver}"}}"#),
        );
        common::write_file(
            &root.join("plugins/loom/.codex-plugin/plugin.json"),
            &format!(r#"{{"name":"loom","version":"{codex_ver}"}}"#),
        );
        let agents_skill = root.join(".agents/skills/loom-run/SKILL.md");
        common::write_file(
            &agents_skill,
            &format!("---\nname: {agents_skill_name}\ndescription: x\n---\nbody\n"),
        );
        if with_plugin_skill {
            common::write_file(
                &root.join("plugins/loom/skills/loom-run/SKILL.md"),
                "---\nname: loom-run\ndescription: x\n---\nbody\n",
            );
        }
        common::write_executable(
            &root.join("plugins/loom/bin/loom-coord"),
            "#!/usr/bin/env bash\necho hi\n",
        );
        Self {
            _dir: dir,
            root,
            agents_skill,
        }
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn agents_skill_str(&self) -> &str {
        self.agents_skill.to_str().expect("UTF-8 agents skill path")
    }
}

fn resolve(args: &[&str], cwd: Option<&Path>, envs: &[(&str, Option<&str>)]) -> common::CmdOutput {
    let shim_out = common::run_shim(SHIM_REL_PATH, args, cwd, envs, None);
    let mut loom_args = Vec::with_capacity(args.len() + 1);
    loom_args.push("resolve-helper");
    loom_args.extend_from_slice(args);
    let direct_out = common::run_loom(&loom_args, cwd, envs, None);
    assert_eq!(
        shim_out.status, direct_out.status,
        "shim vs direct status mismatch for args {args:?}: shim={} ({:?}) vs direct={} ({:?})",
        shim_out.status, shim_out.combined, direct_out.status, direct_out.combined
    );
    assert_eq!(
        shim_out.stdout, direct_out.stdout,
        "shim vs direct stdout mismatch for args {args:?}"
    );
    assert_eq!(
        shim_out.stderr, direct_out.stderr,
        "shim vs direct stderr mismatch for args {args:?}"
    );
    shim_out
}

fn assert_status(out: &common::CmdOutput, expected: i32, context: &str) {
    assert_eq!(
        out.status, expected,
        "{context}: expected exit {expected}, got {}\nstdout: {}\nstderr: {}",
        out.status, out.stdout, out.stderr
    );
}

fn assert_resolved_path(out: &common::CmdOutput, expected: &Path) {
    assert_status(out, 0, "expected helper resolution to succeed");
    let expected_str = expected.to_str().expect("UTF-8 expected helper path");
    assert_eq!(
        out.trimmed_stdout(),
        expected_str,
        "unexpected resolved helper path; stderr: {}",
        out.stderr
    );
}

fn assert_resolves_claude(helper: &str) {
    let fixture = PluginFixture::new();
    let out = resolve(
        &["claude", helper],
        None,
        &[("CLAUDE_PLUGIN_ROOT", Some(fixture.root_str()))],
    );
    assert_resolved_path(&out, &fixture.bin_path(helper));
}

fn assert_resolves_codex(helper: &str) {
    let fixture = PluginFixture::new();
    let out = resolve(&["codex", fixture.skill_str(), helper], None, &[]);
    assert_resolved_path(&out, &fixture.bin_path(helper));
}

fn set_non_executable(path: &Path) {
    let mut perms = fs::metadata(path)
        .unwrap_or_else(|e| panic!("failed to stat {}: {e}", path.display()))
        .permissions();
    perms.set_mode(perms.mode() & !0o111);
    fs::set_permissions(path, perms)
        .unwrap_or_else(|e| panic!("failed to chmod {}: {e}", path.display()));
}

fn extract_rust_fn_body(src: &str, fn_name: &str) -> String {
    let needle = format!("fn {fn_name}(");
    let start = src
        .find(&needle)
        .unwrap_or_else(|| panic!("could not find `{needle}` in source"));
    let bytes = src.as_bytes();
    let mut i = start;
    let mut depth: usize = 0;
    let mut entered = false;

    while i < bytes.len() {
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i += 2;
            continue;
        }
        if bytes[i] == b'"' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'\'' {
            // Skip char literals like `'/'`; lifetimes like `'a` won't have closing `'`.
            if i + 2 < bytes.len() && bytes[i + 1] != b'\\' && bytes[i + 2] == b'\'' {
                i += 3;
                continue;
            }
            if i + 3 < bytes.len() && bytes[i + 1] == b'\\' && bytes[i + 3] == b'\'' {
                i += 4;
                continue;
            }
        }
        if bytes[i] == b'{' {
            depth += 1;
            entered = true;
        } else if bytes[i] == b'}' && entered {
            depth -= 1;
            if depth == 0 {
                return src[start..=i].to_string();
            }
        }
        i += 1;
    }
    panic!("unterminated function body for `{fn_name}`");
}

fn strip_rust_comments(code: &str) -> String {
    let bytes = code.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i += 2;
            out.push(b' ');
            continue;
        }
        if bytes[i] == b'"' {
            out.push(bytes[i]);
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    out.push(bytes[i]);
                    out.push(bytes[i + 1]);
                    i += 2;
                    continue;
                }
                out.push(bytes[i]);
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).expect("valid UTF-8 after comment stripping")
}

fn contains_ident(haystack: &str, ident: &str) -> bool {
    let bytes = haystack.as_bytes();
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut start = 0;
    while let Some(rel_idx) = haystack[start..].find(ident) {
        let idx = start + rel_idx;
        let end = idx + ident.len();
        let left_ok = idx == 0 || !is_word(bytes[idx - 1]);
        let right_ok = end == bytes.len() || !is_word(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

// ---------------------------------------------------------------------------
// Success paths (10 tests)
// ---------------------------------------------------------------------------

#[test]
fn claude_resolves_loom_coord_from_valid_claude_plugin_root() {
    assert_resolves_claude("loom-coord");
}

#[test]
fn claude_resolves_loom_verify_identity_from_valid_claude_plugin_root() {
    assert_resolves_claude("loom-verify-identity");
}

#[test]
fn codex_resolves_loom_verify_identity_from_valid_skill_source_path() {
    assert_resolves_codex("loom-verify-identity");
}

#[test]
fn claude_resolves_loom_review_from_valid_claude_plugin_root() {
    assert_resolves_claude("loom-review");
}

#[test]
fn codex_resolves_loom_review_from_valid_skill_source_path() {
    assert_resolves_codex("loom-review");
}

#[test]
fn claude_resolves_loom_eval_workspace_from_valid_claude_plugin_root() {
    assert_resolves_claude("loom-eval-workspace");
}

#[test]
fn claude_resolves_loom_doctor_from_valid_claude_plugin_root() {
    assert_resolves_claude("loom-doctor");
}

#[test]
fn codex_resolves_loom_doctor_from_valid_skill_source_path() {
    assert_resolves_codex("loom-doctor");
}

#[test]
fn codex_resolves_loom_eval_workspace_from_valid_skill_source_path() {
    assert_resolves_codex("loom-eval-workspace");
}

#[test]
fn codex_resolves_loom_coord_from_valid_skill_source_path() {
    assert_resolves_codex("loom-coord");
}

// ---------------------------------------------------------------------------
// Usage errors (exit 1) (4 tests)
// ---------------------------------------------------------------------------

#[test]
fn usage_unknown_client_fails_closed_with_usage_error() {
    let out = resolve(&["bogus", "loom-coord"], None, &[]);
    assert_status(&out, 1, "unknown client");
}

#[test]
fn usage_missing_arguments_fails_with_usage_error() {
    let out = resolve(&["claude"], None, &[]);
    assert_status(&out, 1, "missing claude helper arg");
}

#[test]
fn usage_codex_missing_skill_source_argument_fails_with_usage_error() {
    let out = resolve(&["codex"], None, &[]);
    assert_status(&out, 1, "missing codex args");
}

#[test]
fn usage_extra_arguments_fail_with_usage_error() {
    let fixture = PluginFixture::new();
    let out = resolve(
        &["claude", "loom-coord", "extra"],
        None,
        &[("CLAUDE_PLUGIN_ROOT", Some(fixture.root_str()))],
    );
    assert_status(&out, 1, "extra claude arg");
}

// ---------------------------------------------------------------------------
// Claude negative paths (13 tests)
// ---------------------------------------------------------------------------

#[test]
fn claude_unset_claude_plugin_root_fails_closed() {
    let out = resolve(
        &["claude", "loom-coord"],
        None,
        &[("CLAUDE_PLUGIN_ROOT", None)],
    );
    assert_status(&out, 2, "unset CLAUDE_PLUGIN_ROOT");
}

#[test]
fn claude_relative_claude_plugin_root_fails_closed() {
    let out = resolve(
        &["claude", "loom-coord"],
        None,
        &[("CLAUDE_PLUGIN_ROOT", Some("relative/path"))],
    );
    assert_status(&out, 2, "relative CLAUDE_PLUGIN_ROOT");

    // Also verify a relative path that physically exists from cwd still fails closed.
    let fixture = PluginFixture::new();
    let parent = fixture.root().parent().expect("fixture parent");
    let rel_name = fixture
        .root()
        .file_name()
        .expect("fixture dir name")
        .to_str()
        .expect("UTF-8 dir name");
    let existing_rel = resolve(
        &["claude", "loom-coord"],
        Some(parent),
        &[("CLAUDE_PLUGIN_ROOT", Some(rel_name))],
    );
    assert_status(&existing_rel, 2, "existing relative CLAUDE_PLUGIN_ROOT");
}

#[test]
fn claude_helper_not_allowlisted_fails_closed() {
    let fixture = PluginFixture::new();
    let out = resolve(
        &["claude", "some-other-tool"],
        None,
        &[("CLAUDE_PLUGIN_ROOT", Some(fixture.root_str()))],
    );
    assert_status(&out, 2, "non-allowlisted claude helper");
}

#[test]
fn claude_wrong_manifest_name_fails_closed() {
    let fixture = PluginFixture::new();
    common::write_file(
        &fixture.claude_manifest(),
        r#"{"name":"not-loom","version":"0.2.0"}"#,
    );
    let out = resolve(
        &["claude", "loom-coord"],
        None,
        &[("CLAUDE_PLUGIN_ROOT", Some(fixture.root_str()))],
    );
    assert_status(&out, 2, "claude wrong manifest name");
}

#[test]
fn claude_wrong_manifest_version_fails_closed() {
    for bad_ver in ["not-a-version", "", "0.3"] {
        let fixture = PluginFixture::new();
        common::write_file(
            &fixture.claude_manifest(),
            &format!(r#"{{"name":"loom","version":"{bad_ver}"}}"#),
        );
        let out = resolve(
            &["claude", "loom-coord"],
            None,
            &[("CLAUDE_PLUGIN_ROOT", Some(fixture.root_str()))],
        );
        assert_status(
            &out,
            2,
            &format!("claude wrong manifest version `{bad_ver}`"),
        );
    }
}

#[test]
fn claude_malformed_manifest_json_fails_closed() {
    let fixture = PluginFixture::new();
    common::write_file(&fixture.claude_manifest(), "not json");
    let out = resolve(
        &["claude", "loom-coord"],
        None,
        &[("CLAUDE_PLUGIN_ROOT", Some(fixture.root_str()))],
    );
    assert_status(&out, 2, "claude malformed manifest JSON");
}

#[test]
fn claude_missing_manifest_fails_closed() {
    let fixture = PluginFixture::new();
    fs::remove_file(fixture.claude_manifest()).expect("remove claude manifest");
    let out = resolve(
        &["claude", "loom-coord"],
        None,
        &[("CLAUDE_PLUGIN_ROOT", Some(fixture.root_str()))],
    );
    assert_status(&out, 2, "claude missing manifest");
}

#[test]
fn claude_manifest_symlink_escaping_root_fails_closed() {
    let fixture = PluginFixture::new();
    let outside = common::TempDir::new("loom-outside-manifest");
    let outside_manifest = outside.path().join("plugin.json");
    common::write_file(&outside_manifest, r#"{"name":"loom","version":"0.2.0"}"#);
    fs::remove_file(fixture.claude_manifest()).expect("remove claude manifest");
    symlink(&outside_manifest, fixture.claude_manifest()).expect("symlink escaping manifest");
    let out = resolve(
        &["claude", "loom-coord"],
        None,
        &[("CLAUDE_PLUGIN_ROOT", Some(fixture.root_str()))],
    );
    assert_status(&out, 2, "claude escaping manifest symlink");
}

#[test]
fn claude_absent_helper_fails_closed() {
    let fixture = PluginFixture::new();
    fs::remove_file(fixture.bin_path("loom-coord")).expect("remove loom-coord");
    let out = resolve(
        &["claude", "loom-coord"],
        None,
        &[("CLAUDE_PLUGIN_ROOT", Some(fixture.root_str()))],
    );
    assert_status(&out, 2, "claude absent helper");
}

#[test]
fn claude_non_executable_helper_fails_closed() {
    let fixture = PluginFixture::new();
    set_non_executable(&fixture.bin_path("loom-coord"));
    let out = resolve(
        &["claude", "loom-coord"],
        None,
        &[("CLAUDE_PLUGIN_ROOT", Some(fixture.root_str()))],
    );
    assert_status(&out, 2, "claude non-executable helper");
}

#[test]
fn claude_helper_symlink_escaping_root_fails_closed() {
    let fixture = PluginFixture::new();
    let outside = common::TempDir::new("loom-outside-helper");
    let outside_helper = outside.path().join("loom-coord");
    common::write_executable(&outside_helper, "#!/usr/bin/env bash\necho hi\n");
    let helper_link = fixture.bin_path("loom-coord");
    fs::remove_file(&helper_link).expect("remove bin/loom-coord");
    symlink(&outside_helper, &helper_link).expect("symlink escaping helper");
    let out = resolve(
        &["claude", "loom-coord"],
        None,
        &[("CLAUDE_PLUGIN_ROOT", Some(fixture.root_str()))],
    );
    assert_status(&out, 2, "claude escaping helper symlink");
}

#[test]
fn claude_helper_directory_symlink_escaping_root_fails_closed() {
    let fixture = PluginFixture::new();
    let outside = common::TempDir::new("loom-outside-bindir");
    common::write_executable(
        &outside.path().join("loom-coord"),
        "#!/usr/bin/env bash\necho hi\n",
    );
    let bin_dir = fixture.root().join("bin");
    fs::remove_dir_all(&bin_dir).expect("remove bin dir");
    symlink(outside.path(), &bin_dir).expect("symlink escaping bin dir");
    let out = resolve(
        &["claude", "loom-coord"],
        None,
        &[("CLAUDE_PLUGIN_ROOT", Some(fixture.root_str()))],
    );
    assert_status(&out, 2, "claude escaping bin directory symlink");
}

#[test]
fn claude_helper_found_only_as_nested_non_direct_child_fails_closed() {
    let fixture = PluginFixture::new();
    let nested_dir = fixture.root().join("bin/nested");
    fs::create_dir_all(&nested_dir).expect("create bin/nested");
    let nested_helper = nested_dir.join("loom-coord");
    let direct_helper = fixture.bin_path("loom-coord");
    fs::rename(&direct_helper, &nested_helper).expect("move helper to nested");
    symlink("nested/loom-coord", &direct_helper).expect("symlink relative nested helper");
    let out = resolve(
        &["claude", "loom-coord"],
        None,
        &[("CLAUDE_PLUGIN_ROOT", Some(fixture.root_str()))],
    );
    assert_status(&out, 2, "claude nested non-direct helper");
}

// ---------------------------------------------------------------------------
// Codex negative paths + static check (16 tests)
// ---------------------------------------------------------------------------

#[test]
fn codex_relative_skill_source_path_fails_closed() {
    let fixture = PluginFixture::new();
    // Run from fixture root so the relative path resolves to an existing valid file on disk.
    let out = resolve(
        &["codex", "skills/loom-run/SKILL.md", "loom-coord"],
        Some(fixture.root()),
        &[],
    );
    assert_status(&out, 2, "codex relative skill source path");
}

#[test]
fn codex_empty_skill_source_path_fails_closed() {
    let out = resolve(&["codex", "", "loom-coord"], None, &[]);
    assert_status(&out, 2, "codex empty skill source path");
}

#[test]
fn codex_missing_skill_source_file_fails_closed() {
    let fixture = PluginFixture::new();
    let missing = fixture.root().join("skills/loom-run/MISSING.md");
    let missing_str = missing.to_str().expect("UTF-8 missing path");
    let out = resolve(&["codex", missing_str, "loom-coord"], None, &[]);
    assert_status(&out, 2, "codex missing skill source file");
}

#[test]
fn codex_wrong_suffix_not_skills_skill_md_fails_closed() {
    let fixture = PluginFixture::new();
    let renamed = fixture.root().join("skills/loom-run/NOTASKILL.md");
    fs::rename(fixture.skill_path(), &renamed).expect("rename SKILL.md");
    let renamed_str = renamed.to_str().expect("UTF-8 renamed path");
    let out = resolve(&["codex", renamed_str, "loom-coord"], None, &[]);
    assert_status(&out, 2, "codex wrong skill filename suffix");
}

#[test]
fn codex_nested_skill_segment_extra_path_component_fails_closed() {
    let fixture = PluginFixture::new();
    let nested_skill = fixture.root().join("skills/loom-run/nested/SKILL.md");
    fs::create_dir_all(nested_skill.parent().expect("nested parent")).expect("mkdir nested");
    fs::copy(fixture.skill_path(), &nested_skill).expect("copy SKILL.md to nested");
    let nested_str = nested_skill.to_str().expect("UTF-8 nested skill path");
    let out = resolve(&["codex", nested_str, "loom-coord"], None, &[]);
    assert_status(&out, 2, "codex nested skill segment");
}

#[test]
fn codex_frontmatter_name_mismatched_with_directory_fails_closed() {
    let fixture = PluginFixture::new();
    common::write_file(
        fixture.skill_path(),
        "---\nname: wrong-name\ndescription: x\n---\nbody\n",
    );
    let out = resolve(&["codex", fixture.skill_str(), "loom-coord"], None, &[]);
    assert_status(&out, 2, "codex frontmatter name mismatch");
}

#[test]
fn codex_manifest_name_mismatch_fails_closed() {
    let fixture = PluginFixture::new();
    common::write_file(
        &fixture.codex_manifest(),
        r#"{"name":"not-loom","version":"0.2.0"}"#,
    );
    let out = resolve(&["codex", fixture.skill_str(), "loom-coord"], None, &[]);
    assert_status(&out, 2, "codex manifest name mismatch");
}

#[test]
fn codex_manifest_version_mismatch_fails_closed() {
    for bad_ver in ["not-a-version", "", "0.3"] {
        let fixture = PluginFixture::new();
        common::write_file(
            &fixture.codex_manifest(),
            &format!(r#"{{"name":"loom","version":"{bad_ver}"}}"#),
        );
        let out = resolve(&["codex", fixture.skill_str(), "loom-coord"], None, &[]);
        assert_status(
            &out,
            2,
            &format!("codex manifest version mismatch `{bad_ver}`"),
        );
    }
}

#[test]
fn codex_missing_manifest_fails_closed() {
    let fixture = PluginFixture::new();
    fs::remove_file(fixture.codex_manifest()).expect("remove codex manifest");
    let out = resolve(&["codex", fixture.skill_str(), "loom-coord"], None, &[]);
    assert_status(&out, 2, "codex missing manifest");
}

#[test]
fn codex_skill_source_symlink_escaping_root_fails_closed() {
    let fixture = PluginFixture::new();
    let outside = common::TempDir::new("loom-outside-skill");
    let outside_skill = outside.path().join("skills/loom-run/SKILL.md");
    common::write_file(
        &outside_skill,
        "---\nname: loom-run\ndescription: x\n---\nbody\n",
    );
    fs::remove_file(fixture.skill_path()).expect("remove fixture SKILL.md");
    symlink(&outside_skill, fixture.skill_path()).expect("symlink escaping SKILL.md");
    // Pass the raw unresolved symlink path inside fixture root.
    let out = resolve(&["codex", fixture.skill_str(), "loom-coord"], None, &[]);
    assert_status(&out, 2, "codex escaping skill symlink");
}

#[test]
fn codex_absent_helper_fails_closed() {
    let fixture = PluginFixture::new();
    fs::remove_file(fixture.bin_path("loom-coord")).expect("remove loom-coord");
    let out = resolve(&["codex", fixture.skill_str(), "loom-coord"], None, &[]);
    assert_status(&out, 2, "codex absent helper");
}

#[test]
fn codex_non_executable_helper_fails_closed() {
    let fixture = PluginFixture::new();
    set_non_executable(&fixture.bin_path("loom-coord"));
    let out = resolve(&["codex", fixture.skill_str(), "loom-coord"], None, &[]);
    assert_status(&out, 2, "codex non-executable helper");
}

#[test]
fn codex_helper_not_allowlisted_fails_closed() {
    let fixture = PluginFixture::new();
    let out = resolve(
        &["codex", fixture.skill_str(), "some-other-tool"],
        None,
        &[],
    );
    assert_status(&out, 2, "codex non-allowlisted helper");
}

#[test]
fn codex_never_consults_claude_plugin_root_plugin_root_codex_home() {
    let fixture = PluginFixture::new();
    let out = resolve(
        &["codex", fixture.skill_str(), "loom-coord"],
        None,
        &[
            ("CLAUDE_PLUGIN_ROOT", Some("/nonexistent-claude-root")),
            ("PLUGIN_ROOT", Some("/nonexistent-plugin-root")),
            ("CODEX_HOME", Some("/nonexistent-codex-home")),
        ],
    );
    assert_resolved_path(&out, &fixture.bin_path("loom-coord"));
}

#[test]
fn static_codex_resolution_path_never_references_env_vars_for_root_identity() {
    let repo = common::repo_root();
    let rust_src =
        fs::read_to_string(repo.join("src/resolve_helper.rs")).expect("read src/resolve_helper.rs");
    for fn_name in [
        "resolve_codex",
        "parse_and_validate_skill",
        "frontmatter_name",
        "validate_manifest",
        "resolve_helper_path",
    ] {
        let body = extract_rust_fn_body(&rust_src, fn_name);
        let stripped = strip_rust_comments(&body);
        for forbidden in ["CLAUDE_PLUGIN_ROOT", "PLUGIN_ROOT", "CODEX_HOME", "PATH"] {
            assert!(
                !contains_ident(&stripped, forbidden),
                "Rust function `{fn_name}` must not reference `{forbidden}`:\n{stripped}"
            );
        }
        for env_api in ["env::var", "env::vars", "option_env!", "env!"] {
            assert!(
                !stripped.contains(env_api),
                "Rust function `{fn_name}` must not read environment via `{env_api}`:\n{stripped}"
            );
        }
    }

    let shim_src = fs::read_to_string(repo.join(SHIM_REL_PATH)).expect("read shim script");
    assert!(
        shim_src.contains("exec \"$_bin\" resolve-helper \"$@\""),
        "shim must delegate directly to `loom resolve-helper`"
    );
    for forbidden in ["CLAUDE_PLUGIN_ROOT", "PLUGIN_ROOT", "CODEX_HOME"] {
        assert!(
            !shim_src.contains(forbidden),
            "shim script must not consult `{forbidden}`"
        );
    }
}

#[test]
fn codex_forbidden_environment_only_guess_cannot_substitute_for_missing_source() {
    let fixture = PluginFixture::new();
    let out = resolve(
        &["codex"],
        None,
        &[("PLUGIN_ROOT", Some(fixture.root_str()))],
    );
    assert_status(&out, 1, "codex missing source with PLUGIN_ROOT set");
}

// ---------------------------------------------------------------------------
// Working-directory independence (2 tests)
// ---------------------------------------------------------------------------

#[test]
fn claude_resolution_is_independent_of_callers_working_directory() {
    let fixture = PluginFixture::new();
    let out = resolve(
        &["claude", "loom-coord"],
        Some(Path::new("/tmp")),
        &[("CLAUDE_PLUGIN_ROOT", Some(fixture.root_str()))],
    );
    assert_resolved_path(&out, &fixture.bin_path("loom-coord"));
}

#[test]
fn codex_resolution_is_independent_of_callers_working_directory() {
    let fixture = PluginFixture::new();
    let out = resolve(
        &["codex", fixture.skill_str(), "loom-coord"],
        Some(Path::new("/tmp")),
        &[],
    );
    assert_resolved_path(&out, &fixture.bin_path("loom-coord"));
}

// ---------------------------------------------------------------------------
// RED-GREEN sentinels (1 test)
// ---------------------------------------------------------------------------

#[test]
fn red_green_allowlisted_helper_vs_non_allowlisted_helper() {
    let fixture = PluginFixture::new();
    let ok = resolve(
        &["claude", "loom-coord"],
        None,
        &[("CLAUDE_PLUGIN_ROOT", Some(fixture.root_str()))],
    );
    assert_status(&ok, 0, "sanity check for allowlisted loom-coord");

    let rejected = resolve(
        &["claude", "not-allowlisted"],
        None,
        &[("CLAUDE_PLUGIN_ROOT", Some(fixture.root_str()))],
    );
    assert_status(&rejected, 2, "rejected non-allowlisted helper");
}

// ---------------------------------------------------------------------------
// Antigravity positive & negative paths + SemVer (4 tests)
// ---------------------------------------------------------------------------

#[test]
fn antigravity_resolves_loom_coord_from_plugins_loom_skills() {
    let fixture = PluginFixture::new();
    let out = resolve(
        &["antigravity", fixture.skill_str(), "loom-coord"],
        None,
        &[],
    );
    assert_resolved_path(&out, &fixture.bin_path("loom-coord"));
}

#[test]
fn antigravity_resolves_loom_coord_from_agents_skills_in_repo_root() {
    let repo = AgentsRepoFixture::new("0.2.0", "0.2.0", "loom-run", true);
    let out = resolve(
        &["antigravity", repo.agents_skill_str(), "loom-coord"],
        None,
        &[],
    );
    assert_resolved_path(&out, &repo.root().join("plugins/loom/bin/loom-coord"));
}

#[test]
fn antigravity_frontmatter_name_mismatch_in_agents_skills_fails_closed() {
    let repo = AgentsRepoFixture::new("0.2.0", "0.2.0", "wrong-name", false);
    let out = resolve(
        &["antigravity", repo.agents_skill_str(), "loom-coord"],
        None,
        &[],
    );
    assert_status(&out, 2, "antigravity .agents frontmatter mismatch");
}

#[test]
fn semver_claude_codex_and_antigravity_accept_semver_versions() {
    for ver in ["0.3.0", "0.4.0", "1.0.0-rc.1"] {
        let fixture = PluginFixture::new();
        let manifest = format!(r#"{{"name":"loom","version":"{ver}"}}"#);
        common::write_file(&fixture.claude_manifest(), &manifest);
        common::write_file(&fixture.codex_manifest(), &manifest);

        let expected = fixture.bin_path("loom-coord");
        let claude_out = resolve(
            &["claude", "loom-coord"],
            None,
            &[("CLAUDE_PLUGIN_ROOT", Some(fixture.root_str()))],
        );
        assert_resolved_path(&claude_out, &expected);

        let codex_out = resolve(&["codex", fixture.skill_str(), "loom-coord"], None, &[]);
        assert_resolved_path(&codex_out, &expected);

        let ag_out = resolve(
            &["antigravity", fixture.skill_str(), "loom-coord"],
            None,
            &[],
        );
        assert_resolved_path(&ag_out, &expected);
    }

    let repo = AgentsRepoFixture::new("0.4.0", "1.0.0-rc.1", "loom-run", true);
    let ag_repo_out = resolve(
        &["antigravity", repo.agents_skill_str(), "loom-coord"],
        None,
        &[],
    );
    assert_resolved_path(
        &ag_repo_out,
        &repo.root().join("plugins/loom/bin/loom-coord"),
    );
}

// ---------------------------------------------------------------------------
// Herdr retired (1 test)
// ---------------------------------------------------------------------------

#[test]
fn herdr_retired_mode_is_usage_error_even_with_valid_herdr_plugin_root() {
    let fixture = PluginFixture::new();
    let out = resolve(
        &["herdr", "loom-coord"],
        None,
        &[("HERDR_PLUGIN_ROOT", Some(fixture.root_str()))],
    );
    assert_status(&out, 1, "retired herdr mode");
}
