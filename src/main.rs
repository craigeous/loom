use std::process::{Command, Stdio};

fn usage() -> i32 {
    eprintln!("usage: loom doctor [--json]");
    eprintln!("       loom run [options]");
    eprintln!("       loom profile <resolve|policy|check-light> ...");
    eprintln!("       loom verify-identity <baseline-sha|unborn>");
    eprintln!("       loom resolve-helper <claude|codex|antigravity> ...");
    eprintln!("       loom coord <subcommand> [args...]");
    eprintln!("       loom land [options...]");
    eprintln!("       loom review <prepare|validate|assemble|status|clean> [args...]");
    eprintln!(
        "       loom eval-workspace <prepare|verify|gate-rerun|record|status|clean> [args...]"
    );
    eprintln!("       loom launch-role <client> <role> [options...]");
    eprintln!(
        "       loom hook <git-identity-guard|role-governance-guard|precompact-write-ahead-backstop>"
    );
    eprintln!("       loom host-hc <launch|status|wait|events|end> ...");
    eprintln!("       loom host-orca <launch|status|wait|read|events|end> ...");
    eprintln!("       loom decide <subcommand> [args...]");
    2
}

fn dispatch_decide(args: &[String]) -> i32 {
    let bash = std::env::var("LOOM_TEST_BASH")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/bin/bash".to_string());
    let helper = loom::util::plugin_bin_dir().join("loom-decide");
    match Command::new(bash)
        .arg(&helper)
        .args(args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
    {
        Ok(s) => s.code().unwrap_or(2),
        Err(e) => {
            eprintln!("loom: failed to invoke {}: {e}", helper.display());
            2
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        std::process::exit(usage());
    }
    let sub = args[1].as_str();
    let rest = &args[2..];
    let code = match sub {
        "doctor" => loom::doctor::main(rest),
        "run" => loom::run::main(rest),
        "profile" => loom::profile::main(rest),
        "verify-identity" => loom::verify_identity::main(rest),
        "resolve-helper" => loom::resolve_helper::main(rest),
        "coord" => loom::coord::main(rest),
        "land" => loom::land::main(rest),
        "review" => loom::review::main(rest),
        "eval-workspace" => loom::eval_workspace::main(rest),
        "launch-role" => loom::launch_role::main(rest),
        "hook" => loom::hooks::main(rest),
        "host-hc" => loom::host_hc::main(rest),
        "host-orca" => loom::host_orca::main(rest),
        "decide" => dispatch_decide(rest),
        _ => usage(),
    };
    std::process::exit(code);
}
