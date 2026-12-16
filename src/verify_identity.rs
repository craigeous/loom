use regex::Regex;
use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use crate::util::run_git_cwd;

fn err(msg: &str) {
    eprintln!("loom-verify-identity: {msg}");
}

fn die(msg: &str) -> i32 {
    err(msg);
    1
}

fn is_sha_prefix(s: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^[0-9a-fA-F]{7,64}$").expect("valid sha regex"));
    re.is_match(s)
}

fn is_localhost_email(email: &str) -> bool {
    if let Some((_, domain)) = email.rsplit_once('@') {
        domain == "localhost" || domain.starts_with("localhost.")
    } else {
        false
    }
}

pub fn main(args: &[String]) -> i32 {
    if args.len() != 1 {
        eprintln!("usage: loom-verify-identity <baseline-sha|unborn>");
        return 1;
    }
    let baseline = &args[0];
    if baseline != "unborn" && !is_sha_prefix(baseline) {
        return die(&format!(
            "invalid baseline '{baseline}' (expected a commit SHA or 'unborn')"
        ));
    }

    if run_git_cwd(&["rev-parse", "--git-dir"]).code != 0 {
        return die("not inside a git repository");
    }

    let name_res = run_git_cwd(&["config", "--get", "user.name"]);
    let cfg_name = if name_res.code == 0 {
        name_res.stdout
    } else {
        String::new()
    };
    let email_res = run_git_cwd(&["config", "--get", "user.email"]);
    let cfg_email = if email_res.code == 0 {
        email_res.stdout
    } else {
        String::new()
    };

    if cfg_name.is_empty() || cfg_email.is_empty() {
        return die(
            "user.name and user.email must both be configured; stop and ask the owner to configure a real identity",
        );
    }
    if is_localhost_email(&cfg_email) {
        return die(&format!(
            "configured user.email '{cfg_email}' is a localhost fallback; stop and ask the owner to configure a real identity"
        ));
    }

    let head_res = run_git_cwd(&["rev-parse", "--verify", "-q", "HEAD^{commit}"]);
    let head_sha = if head_res.code == 0 {
        head_res.stdout
    } else {
        String::new()
    };

    if head_sha.is_empty() {
        let sym_res = run_git_cwd(&["symbolic-ref", "-q", "HEAD"]);
        if sym_res.code != 0 || sym_res.stdout.is_empty() {
            return die("HEAD is unreadable or corrupt");
        }
        let head_ref = sym_res.stdout;
        let ref_res = run_git_cwd(&["rev-parse", "--git-path", &head_ref]);
        if ref_res.code != 0 || ref_res.stdout.is_empty() {
            return die("unable to locate HEAD ref");
        }
        let packed_res = run_git_cwd(&["rev-parse", "--git-path", "packed-refs"]);
        if packed_res.code != 0 || packed_res.stdout.is_empty() {
            return die("unable to locate packed refs");
        }
        let ref_path = Path::new(&ref_res.stdout);
        let packed_path = Path::new(&packed_res.stdout);
        let packed_has_ref = packed_path.exists()
            && fs::read_to_string(packed_path)
                .map(|c| c.contains(&format!(" {head_ref}")))
                .unwrap_or(false);
        if fs::symlink_metadata(ref_path).is_ok() || packed_has_ref {
            return die(&format!(
                "HEAD ref '{head_ref}' exists but is unreadable or corrupt"
            ));
        }
    }

    let range: Vec<String> = if baseline == "unborn" {
        if head_sha.is_empty() {
            return 0;
        }
        vec!["HEAD".to_string()]
    } else {
        let base_arg = format!("{baseline}^{{commit}}");
        let base_res = run_git_cwd(&["rev-parse", "--verify", "-q", &base_arg]);
        if base_res.code != 0 || base_res.stdout.is_empty() {
            return die(&format!(
                "baseline '{baseline}' is not a commit in this repository"
            ));
        }
        let base_sha = base_res.stdout;
        if head_sha.is_empty() {
            return die("HEAD is unreadable or unborn but a baseline was given");
        }
        if head_sha == base_sha {
            return 0;
        }
        vec!["HEAD".to_string(), format!("^{base_sha}")]
    };

    let mut rev_args = vec!["rev-list"];
    for r in &range {
        rev_args.push(r.as_str());
    }
    let commits_res = run_git_cwd(&rev_args);
    if commits_res.code != 0 {
        return die("unable to read commit history");
    }
    if commits_res.stdout.is_empty() {
        return 0;
    }

    let mut bad = false;
    for sha in commits_res.stdout.lines() {
        if sha.is_empty() {
            continue;
        }
        let ident_res = run_git_cwd(&["log", "-1", "--format=%an%x09%ae%x09%cn%x09%ce", sha]);
        if ident_res.code != 0 {
            return die(&format!("unable to read commit {sha}"));
        }
        let fields: Vec<&str> = ident_res.stdout.splitn(4, '\t').collect();
        if fields.len() < 4 {
            return die(&format!("unable to read commit {sha}"));
        }
        let (an, ae, cn, ce) = (fields[0], fields[1], fields[2], fields[3]);

        let reason = if an.is_empty() || ae.is_empty() || cn.is_empty() || ce.is_empty() {
            Some("missing author or committer identity".to_string())
        } else if is_localhost_email(ae) {
            Some(format!("author email '{ae}' is a localhost fallback"))
        } else if is_localhost_email(ce) {
            Some(format!("committer email '{ce}' is a localhost fallback"))
        } else if an != cfg_name || ae != cfg_email {
            Some(format!(
                "author '{an} <{ae}>' does not match configured identity"
            ))
        } else if cn != cfg_name || ce != cfg_email {
            Some(format!(
                "committer '{cn} <{ce}>' does not match configured identity"
            ))
        } else {
            None
        };

        if let Some(r) = reason {
            bad = true;
            err(&format!("identity violation in commit {sha}: {r}"));
        }
    }

    if bad {
        err(&format!(
            "STOP the workflow. Configured identity: '{cfg_name} <{cfg_email}>'."
        ));
        err(
            "For an unpushed commit, once safe, remediate with: git commit --amend --reset-author --no-edit (then re-run this verifier).",
        );
        err("Escalate published commits to the owner; this tool never rewrites history.");
        return 2;
    }

    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn localhost_detection_matches_bash_patterns() {
        assert!(is_localhost_email("loom@localhost"));
        assert!(is_localhost_email("u@localhost.localdomain"));
        assert!(!is_localhost_email("real@example.com"));
        assert!(!is_localhost_email("localhost@example.com"));
    }

    #[test]
    fn sha_validation_matches_regex() {
        assert!(is_sha_prefix("abcdef1"));
        assert!(is_sha_prefix("0123456789abcdefABCDEF0123456789abcdef01"));
        assert!(!is_sha_prefix("abc123"));
        assert!(!is_sha_prefix("not-a-sha"));
    }
}
