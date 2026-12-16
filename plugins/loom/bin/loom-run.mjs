#!/usr/bin/env node
/**
 * loom-run.mjs — deterministic state-machine driver CLI for the Loom workflow loop.
 *
 * Inspects git + `.docs/` state, resolves workflow profiles (`loom-profile`),
 * enforces Light-profile path guards, runs optional `loom-decide` checks,
 * persists state under `<git-common-dir>/loom/run.json`, and executes bounded
 * worker/gate/landing steps when `--execute` is passed.
 */

import { execFileSync, spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const BIN_DIR = path.dirname(fs.realpathSync(fileURLToPath(import.meta.url)));
const BASH_BIN = process.env.LOOM_TEST_BASH || "/bin/bash";

const VALID_SCOPES = new Set(["research", "adr", "plan", "implement", "slice", "full"]);
const VALID_PROFILES = new Set(["light", "standard", "strict"]);
const VALID_RISKS = new Set(["low", "normal", "high"]);
const VALID_CLIENTS = new Set(["claude", "codex", "antigravity"]);

const USAGE = `usage: loom run [options]
  --repo <path>              Target git repository (default: cwd)
  --slice <name>             Explicit slice name
  --scope <scope>            research|adr|plan|implement|slice|full (default: full)
  --profile <profile>        light|standard|strict
  --risk <risk>              low|normal|high
  --client <client>          claude|codex|antigravity (default: codex)
  --gate <cmd>               Gate command (default: scripts/check if present)
  --base <rev>               Base commit/ref for diff & check-light
  --remote <name>            Remote name for landing (default: origin)
  --target-ref <ref>         Target branch ref (default: refs/heads/main)
  --session <sid>            Session ID for landing
  --evidence <file>          loom-evidence/v1 JSON file for landing
  --finalize <cmd>           Finalizer command for managed loom-land publication
  --claimed-gate <gate>      Claimed gate (repeatable: all, plan-approval, publish)
  --approve-pause            Advance past an advisory or claimed gate pause
  --decide                   Run opt-in loom-decide loop-health / route-role gates
  --require-decide           Fail closed if loom-decide is disabled or rejects
  --execute                  Execute actions instead of dry-run planning
  --loop                     Iterate up to --max-steps (requires --execute)
  --max-steps <N>            Maximum steps per invocation (default: 1, or 10 with --loop)
  --worker-cmd <cmd>         Shell command to execute a dispatched role
  --json                     Emit single structured JSON object
  -h, --help                 Show this help`;

function failUsage(msg) {
  process.stderr.write(`loom run: ${msg}\n${USAGE}\n`);
  process.exit(2);
}

function isSafeSliceId(id) {
  return /^[A-Za-z0-9][A-Za-z0-9._-]*$/.test(id) && !id.includes("..");
}

function parseArgs(argv) {
  const opts = {
    repo: process.cwd(),
    slice: null,
    scope: "full",
    profile: null,
    risk: null,
    client: "codex",
    gate: null,
    gateExplicit: false,
    base: null,
    remote: "origin",
    targetRef: "refs/heads/main",
    session: null,
    evidence: null,
    finalize: null,
    claimedGates: new Set(),
    approvePause: false,
    decide: false,
    requireDecide: false,
    execute: false,
    loop: false,
    maxSteps: null,
    workerCmd: null,
    json: false,
  };

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const needVal = () => {
      if (i + 1 >= argv.length) failUsage(`${arg} requires a value`);
      i += 1;
      return argv[i];
    };
    switch (arg) {
      case "-h":
      case "--help":
        process.stdout.write(`${USAGE}\n`);
        process.exit(0);
        break;
      case "--repo":
        opts.repo = needVal();
        break;
      case "--slice":
        opts.slice = needVal();
        if (!isSafeSliceId(opts.slice)) failUsage(`invalid --slice: ${opts.slice}`);
        break;
      case "--scope":
        opts.scope = needVal();
        if (!VALID_SCOPES.has(opts.scope)) failUsage(`invalid --scope: ${opts.scope}`);
        break;
      case "--profile":
        opts.profile = needVal();
        if (!VALID_PROFILES.has(opts.profile)) failUsage(`invalid --profile: ${opts.profile}`);
        break;
      case "--risk":
        opts.risk = needVal();
        if (!VALID_RISKS.has(opts.risk)) failUsage(`invalid --risk: ${opts.risk}`);
        break;
      case "--client":
        opts.client = needVal();
        if (!VALID_CLIENTS.has(opts.client)) failUsage(`invalid --client: ${opts.client}`);
        break;
      case "--gate":
        opts.gate = needVal();
        opts.gateExplicit = true;
        break;
      case "--base":
        opts.base = needVal();
        break;
      case "--remote":
        opts.remote = needVal();
        break;
      case "--target-ref":
        opts.targetRef = needVal();
        break;
      case "--session":
        opts.session = needVal();
        if (!isSafeSliceId(opts.session)) failUsage(`invalid --session: ${opts.session}`);
        break;
      case "--evidence":
        opts.evidence = needVal();
        break;
      case "--finalize":
        opts.finalize = needVal();
        break;
      case "--claimed-gate":
        opts.claimedGates.add(needVal());
        break;
      case "--approve-pause":
        opts.approvePause = true;
        break;
      case "--decide":
        opts.decide = true;
        break;
      case "--require-decide":
        opts.requireDecide = true;
        opts.decide = true;
        break;
      case "--execute":
        opts.execute = true;
        break;
      case "--loop":
        opts.loop = true;
        break;
      case "--max-steps": {
        const raw = needVal();
        if (!/^[1-9][0-9]*$/.test(raw)) failUsage(`--max-steps must be a positive integer: ${raw}`);
        opts.maxSteps = Number(raw);
        break;
      }
      case "--worker-cmd":
        opts.workerCmd = needVal();
        break;
      case "--json":
        opts.json = true;
        break;
      default:
        failUsage(`unknown argument: ${arg}`);
    }
  }

  if (opts.loop && !opts.execute) {
    failUsage("--loop requires --execute");
  }
  if (opts.maxSteps === null) {
    opts.maxSteps = opts.loop ? 10 : 1;
  }
  return opts;
}

function runGit(repoDir, args) {
  try {
    const out = execFileSync("git", ["-C", repoDir, ...args], {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
    });
    return { ok: true, stdout: out.trim() };
  } catch (err) {
    return {
      ok: false,
      stdout: (err.stdout || "").toString().trim(),
      stderr: (err.stderr || "").toString().trim(),
    };
  }
}

function runHelper(helperName, args) {
  const helperPath = path.join(BIN_DIR, helperName);
  const res = spawnSync(BASH_BIN, [helperPath, ...args], {
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  });
  return {
    status: res.status ?? 1,
    stdout: (res.stdout || "").trim(),
    stderr: (res.stderr || "").trim(),
  };
}

function atomicWriteJson(targetPath, data) {
  fs.mkdirSync(path.dirname(targetPath), { recursive: true });
  const tmpPath = `${targetPath}.tmp.${process.pid}`;
  fs.writeFileSync(tmpPath, `${JSON.stringify(data, null, 2)}\n`, "utf8");
  fs.renameSync(tmpPath, targetPath);
}

function readJsonSafe(filePath) {
  try {
    if (!fs.existsSync(filePath)) return null;
    return JSON.parse(fs.readFileSync(filePath, "utf8"));
  } catch {
    return null;
  }
}

function inspectRepo(repoArg) {
  if (!fs.existsSync(repoArg) || !fs.statSync(repoArg).isDirectory()) {
    throw new Error(`--repo is not a directory: ${repoArg}`);
  }
  const top = runGit(repoArg, ["rev-parse", "--show-toplevel"]);
  if (!top.ok || !top.stdout) {
    throw new Error(`not a git repository: ${repoArg}`);
  }
  const repoRoot = fs.realpathSync(top.stdout);
  const common = runGit(repoRoot, ["rev-parse", "--path-format=absolute", "--git-common-dir"]);
  if (!common.ok || !common.stdout) {
    throw new Error(`cannot resolve git common dir for ${repoRoot}`);
  }
  const gitCommonDir = common.stdout;
  const headRes = runGit(repoRoot, ["rev-parse", "--verify", "HEAD"]);
  const headSha = headRes.ok ? headRes.stdout : null;
  const branchRes = runGit(repoRoot, ["rev-parse", "--abbrev-ref", "HEAD"]);
  const branch = branchRes.ok ? branchRes.stdout : "HEAD";
  const dirtyRes = runGit(repoRoot, ["status", "--porcelain"]);
  const dirty = dirtyRes.ok && dirtyRes.stdout.length > 0;
  const stateDir = path.join(gitCommonDir, "loom");
  return {
    repoRoot,
    gitCommonDir,
    branch,
    headSha,
    dirty,
    stateDir,
    runStatePath: path.join(stateDir, "run.json"),
    attemptsPath: path.join(stateDir, "run-attempts.jsonl"),
    routingPath: path.join(stateDir, "routing.json"),
  };
}

function detectInitMode(repoRoot) {
  const requiredInitialized = [
    ".docs/spec/README.md",
    ".docs/status/progress.md",
    ".docs/status/handoff.md",
    ".docs/status/roadmap.md",
  ];
  if (requiredInitialized.every((rel) => fs.existsSync(path.join(repoRoot, rel)))) {
    return "initialized";
  }
  if (!fs.existsSync(path.join(repoRoot, ".docs"))) {
    const allowedEmpty = new Set(["README.md", "LICENSE", "LICENSE.md"]);
    const entries = fs
      .readdirSync(repoRoot)
      .filter((name) => !name.startsWith(".") && !allowedEmpty.has(name));
    if (entries.length === 0) {
      return "greenfield";
    }
  }
  return "unaligned";
}

function resolveProfile(repoRoot, opts, priorRun) {
  const args = ["resolve", repoRoot];
  const hasFileCfg = fs.existsSync(path.join(repoRoot, ".loom", "profile.json"));
  let resumed = false;
  if (opts.profile) {
    args.push("--profile", opts.profile);
  } else if (!hasFileCfg && priorRun && VALID_PROFILES.has(priorRun.profile)) {
    args.push("--profile", priorRun.profile);
    resumed = true;
  }
  if (opts.risk) {
    args.push("--risk", opts.risk);
  } else if (priorRun && VALID_RISKS.has(priorRun.risk)) {
    args.push("--risk", priorRun.risk);
  }
  args.push("--with-policy");

  const res = runHelper("loom-profile", args);
  if (res.status !== 0) {
    throw new Error(res.stderr || `loom-profile resolve failed (exit ${res.status})`);
  }
  const parsed = JSON.parse(res.stdout);
  if (resumed && parsed.source === "cli") {
    parsed.source = "resumed";
  }
  return parsed;
}

function parseFirstField(text, regex) {
  const m = text.match(regex);
  return m ? m[1].trim() : null;
}

function readEvalMetadata(repoRoot, relPath) {
  const full = path.join(repoRoot, relPath);
  if (!fs.existsSync(full)) return null;
  const txt = fs.readFileSync(full, "utf8");
  const roundRaw = parseFirstField(txt, /^Round:\s*(\d+)\s*$/m);
  const verdict = parseFirstField(txt, /^Verdict:\s*(PASS|FAIL)\s*$/m);
  return {
    path: relPath,
    round: roundRaw !== null ? Number(roundRaw) : 0,
    verdict,
  };
}

function scanArtifacts(repoRoot) {
  const dirs = [
    { dir: ".docs/research", kind: "research" },
    { dir: ".docs/ADR", kind: "adr" },
    { dir: ".docs/spec", kind: "spec" },
    { dir: ".docs/slice-plans", kind: "slice-plan" },
  ];
  const artifacts = [];
  for (const { dir, kind } of dirs) {
    const absDir = path.join(repoRoot, dir);
    if (!fs.existsSync(absDir) || !fs.statSync(absDir).isDirectory()) continue;
    const names = fs.readdirSync(absDir).sort();
    for (const name of names) {
      if (name === "README.md" || !name.endsWith(".md")) continue;
      const full = path.join(absDir, name);
      const st = fs.lstatSync(full);
      if (!st.isFile() || st.isSymbolicLink()) continue;
      const txt = fs.readFileSync(full, "utf8");
      const status = parseFirstField(txt, /^Status:\s*(.+?)\s*$/m);
      if (!status) continue;
      const stem = name.slice(0, -3);
      const relPath = `${dir}/${name}`;
      const planEval =
        kind === "slice-plan"
          ? readEvalMetadata(repoRoot, `.docs/evaluations/${stem}-plan-eval.md`)
          : readEvalMetadata(repoRoot, `.docs/evaluations/${stem}-eval.md`);
      const codeEval =
        kind === "slice-plan"
          ? readEvalMetadata(repoRoot, `.docs/evaluations/${stem}-eval.md`)
          : null;
      const hasReviewFindings = fs.existsSync(
        path.join(repoRoot, `.docs/evaluations/${stem}-review-findings.md`),
      );
      artifacts.push({
        kind,
        stem,
        path: relPath,
        status,
        planEval,
        codeEval,
        eval: codeEval || planEval,
        hasReviewFindings,
      });
    }
  }
  return artifacts;
}

function resolveBaseSha(repoRoot, explicitBase, headSha) {
  if (!headSha) return null;
  if (explicitBase) {
    const r = runGit(repoRoot, ["rev-parse", "--verify", `${explicitBase}^{commit}`]);
    if (!r.ok || !r.stdout) {
      throw new Error(`invalid --base commit: ${explicitBase}`);
    }
    return r.stdout;
  }
  for (const ref of ["origin/main", "main"]) {
    const r = runGit(repoRoot, ["rev-parse", "--verify", `${ref}^{commit}`]);
    if (r.ok && r.stdout !== headSha) {
      const anc = runGit(repoRoot, ["merge-base", "--is-ancestor", r.stdout, headSha]);
      if (anc.ok) return r.stdout;
    }
  }
  const parent = runGit(repoRoot, ["rev-parse", "--verify", `${headSha}~1`]);
  if (parent.ok) return parent.stdout;
  return headSha;
}

function diffTouchesCode(repoRoot, baseSha, headSha) {
  if (!baseSha || !headSha || baseSha === headSha) return false;
  const res = runGit(repoRoot, ["diff", "--no-renames", "--name-only", baseSha, headSha]);
  if (!res.ok || !res.stdout) return false;
  const paths = res.stdout.split("\n").filter(Boolean);
  return paths.some((p) => !p.startsWith(".docs/") && !p.endsWith(".md"));
}

function hasConsecutiveFailures(attemptsPath, artifactPath, sliceStem) {
  if (!fs.existsSync(attemptsPath)) return false;
  const lines = fs.readFileSync(attemptsPath, "utf8").split("\n").filter(Boolean);
  const evalVerdicts = [];
  for (const line of lines) {
    try {
      const rec = JSON.parse(line);
      const matches =
        (artifactPath && rec.artifact === artifactPath) ||
        (sliceStem && rec.slice === sliceStem);
      if (matches && (rec.evalVerdict === "FAIL" || rec.evalVerdict === "PASS")) {
        evalVerdicts.push({ verdict: rec.evalVerdict, round: Number(rec.round ?? 0) });
      }
    } catch {
      // Ignore corrupt trailing lines.
    }
  }
  if (evalVerdicts.length < 2) return false;
  const prev = evalVerdicts[evalVerdicts.length - 2];
  const last = evalVerdicts[evalVerdicts.length - 1];
  return prev.verdict === "FAIL" && last.verdict === "FAIL" && last.round >= 1;
}

function isActionableForScope(artifact, scope) {
  const terminal = new Set(["Archived", "Accepted", "Living", "Abandoned"]);
  if (terminal.has(artifact.status)) return false;
  if (artifact.status === "Approved" && artifact.kind !== "slice-plan") return false;

  if (scope === "research") return artifact.kind === "research";
  if (scope === "adr") return artifact.kind === "research" || artifact.kind === "adr";
  if (scope === "plan") {
    return (
      artifact.status === "Draft" ||
      artifact.status === "Research Review" ||
      artifact.status === "Plan Review" ||
      artifact.status === "Needs Clarification"
    );
  }
  if (scope === "implement") {
    return artifact.status !== "Ready to Publish" && artifact.status !== "Landed";
  }
  return true;
}

function selectTarget(artifacts, opts) {
  if (opts.slice) {
    const found = artifacts.find(
      (a) => a.kind === "slice-plan" && a.stem === opts.slice,
    );
    if (found) return found;
    return {
      kind: "slice-plan",
      stem: opts.slice,
      path: `.docs/slice-plans/${opts.slice}.md`,
      status: "Draft",
      synthetic: true,
      planEval: null,
      codeEval: null,
      eval: null,
      hasReviewFindings: false,
    };
  }

  const priority = [
    "Needs Clarification",
    "Landed",
    "Ready to Publish",
    "Implemented",
    "In Progress",
    "Approved",
    "Plan Review",
    "Research Review",
    "Draft",
  ];
  const actionable = artifacts.filter((a) => isActionableForScope(a, opts.scope));
  for (const status of priority) {
    const match = actionable.find((a) => a.status === status);
    if (match) return match;
  }
  return null;
}

function isGateClaimed(claimedGates, ...names) {
  if (claimedGates.has("all")) return true;
  return names.some((n) => claimedGates.has(n));
}

function computeNextDecision({ repoCtx, initMode, profileInfo, artifacts, opts, baseSha }) {
  const profile = profileInfo.selected;
  const fastLaneDirect = profile === "light" && Boolean(opts.slice);

  if (initMode !== "initialized" && !fastLaneDirect) {
    return {
      action: "init",
      initMode,
      reason: `repository is ${initMode}; run initialization before driving slices`,
      target: null,
    };
  }

  const target = selectTarget(artifacts, opts);
  if (!target) {
    return {
      action: "done",
      reason: "no actionable artifacts within scope",
      target: null,
    };
  }

  if (target.status === "Needs Clarification") {
    return {
      action: "escalate",
      reason: "needs-clarification",
      target,
    };
  }

  const activeEval =
    target.status === "Implemented" ||
    target.status === "In Progress" ||
    target.status === "Ready to Publish"
      ? target.codeEval || target.planEval
      : target.planEval;

  if (activeEval && activeEval.verdict === "FAIL" && activeEval.round >= 5) {
    return {
      action: "escalate",
      reason: "round-limit-reached",
      round: activeEval.round,
      target,
    };
  }

  if (hasConsecutiveFailures(repoCtx.attemptsPath, target.path, target.stem)) {
    return {
      action: "escalate",
      reason: "consecutive-fail-escalation",
      target,
    };
  }

  if (target.kind === "research") {
    if (target.status === "Draft") {
      return { action: "dispatch", role: "researcher", target };
    }
    if (target.status === "Research Review") {
      return { action: "dispatch", role: "plan-evaluator", target };
    }
    return { action: "done", reason: `research artifact is ${target.status}`, target };
  }

  if (target.kind === "adr" || target.kind === "spec") {
    if (target.status === "Draft") {
      return { action: "dispatch", role: "planner", target };
    }
    if (target.status === "Plan Review") {
      return { action: "dispatch", role: "plan-evaluator", target };
    }
    return { action: "done", reason: `${target.kind} artifact is ${target.status}`, target };
  }

  // Slice-plan transitions
  switch (target.status) {
    case "Draft":
      if (profile === "light") {
        return {
          action: "dispatch",
          role: "developer",
          note: "light profile skips plan-evaluator",
          target,
        };
      }
      return { action: "dispatch", role: "planner", target };

    case "Plan Review":
      if (profile === "light") {
        return {
          action: "dispatch",
          role: "developer",
          note: "light profile skips plan-evaluator",
          target,
        };
      }
      return { action: "dispatch", role: "plan-evaluator", target };

    case "Approved":
      if (!opts.approvePause && isGateClaimed(opts.claimedGates, "plan-approval")) {
        return { action: "pause", reason: "claimed-gate:plan-approval", target };
      }
      if (!opts.approvePause && profile === "strict") {
        return { action: "pause", reason: "advisory-pause:before-develop", target };
      }
      return { action: "dispatch", role: "developer", target };

    case "In Progress":
      return { action: "dispatch", role: "developer", target };

    case "Implemented": {
      if (profile === "light") {
        if (baseSha && repoCtx.headSha) {
          const chk = runHelper("loom-profile", [
            "check-light",
            repoCtx.repoRoot,
            baseSha,
            repoCtx.headSha,
          ]);
          if (chk.status !== 0) {
            return {
              action: "escalate",
              reason: "light-profile-disallowed-paths",
              detail: chk.stderr || "light profile disallowed on diff",
              target,
            };
          }
          return {
            action: "dispatch",
            role: "code-evaluator",
            reviewMode: "profile-light",
            lightCheck: JSON.parse(chk.stdout),
            target,
          };
        }
        return {
          action: "dispatch",
          role: "code-evaluator",
          reviewMode: "profile-light",
          target,
        };
      }

      if (
        !target.hasReviewFindings &&
        baseSha &&
        repoCtx.headSha &&
        baseSha !== repoCtx.headSha &&
        diffTouchesCode(repoCtx.repoRoot, baseSha, repoCtx.headSha)
      ) {
        return {
          action: "local-review",
          reason: "3-finder local review required before code evaluation",
          baseSha,
          headSha: repoCtx.headSha,
          target,
        };
      }

      return {
        action: "dispatch",
        role: "code-evaluator",
        reviewMode: target.hasReviewFindings ? "assembled" : "docs-only",
        target,
      };
    }

    case "Ready to Publish":
      if (!opts.approvePause && isGateClaimed(opts.claimedGates, "publish", "code-eval")) {
        return { action: "pause", reason: "claimed-gate:publish", target };
      }
      if (!opts.approvePause && profile === "strict") {
        return { action: "pause", reason: "advisory-pause:before-publish", target };
      }
      return {
        action: "land",
        history: "squash",
        remote: opts.remote,
        targetRef: opts.targetRef,
        target,
      };

    case "Landed":
      return {
        action: "finalize",
        role: "developer",
        verifyIntegrated: true,
        target,
      };

    default:
      return {
        action: "done",
        reason: `slice is in status ${target.status}`,
        target,
      };
  }
}

function runDecideChecks(repoCtx, decision, opts) {
  const envVal = (process.env.LOOM_SYSTEMONE_ENABLED || "").toLowerCase();
  const enabledByEnv = envVal === "1" || envVal === "true" || envVal === "yes";
  if (!opts.decide && !opts.requireDecide && !enabledByEnv) {
    return { status: "skipped", reason: "disabled" };
  }

  const reqArgs = opts.requireDecide ? ["--require"] : [];
  const results = {};

  if (
    fs.existsSync(repoCtx.attemptsPath) &&
    fs.readFileSync(repoCtx.attemptsPath, "utf8").trim().length > 0
  ) {
    const lh = runHelper("loom-decide", [
      "loop-health",
      "--attempts",
      repoCtx.attemptsPath,
      ...reqArgs,
    ]);
    let parsed = null;
    try {
      parsed = JSON.parse(lh.stdout);
    } catch {
      parsed = null;
    }
    results.loopHealth = parsed || { status: lh.status === 0 ? "pass" : "fail", stderr: lh.stderr };
    if (lh.status !== 0) {
      return { status: "fail", gate: "loop-health", detail: results, stderr: lh.stderr };
    }
  }

  if (decision.action === "dispatch" && decision.role) {
    const stateDocPath = path.join(repoCtx.stateDir, "decide-state.md");
    fs.mkdirSync(repoCtx.stateDir, { recursive: true });
    fs.writeFileSync(
      stateDocPath,
      `# Loom Run State\n\n## Scope\n- Target: ${decision.target?.path || "none"}\n- Status: ${decision.target?.status || "none"}\n- Role: ${decision.role}\n`,
      "utf8",
    );
    const rr = runHelper("loom-decide", [
      "route-role",
      "--role",
      decision.role,
      "--state",
      stateDocPath,
      ...reqArgs,
    ]);
    let parsed = null;
    try {
      parsed = JSON.parse(rr.stdout);
    } catch {
      parsed = null;
    }
    results.routeRole = parsed || { status: rr.status === 0 ? "pass" : "fail", stderr: rr.stderr };
    if (rr.status !== 0) {
      return { status: "fail", gate: "route-role", detail: results, stderr: rr.stderr };
    }
  }

  const anyActive = Object.values(results).some((r) => r && r.status && r.status !== "skipped");
  return {
    status: anyActive ? "pass" : "skipped",
    reason: anyActive ? "evaluated" : "systemone_disabled",
    results,
  };
}

function appendAttempt(attemptsPath, record) {
  fs.mkdirSync(path.dirname(attemptsPath), { recursive: true });
  fs.appendFileSync(attemptsPath, `${JSON.stringify(record)}\n`, "utf8");
}

function resolveLaunchDescriptor(client, role, routingPath) {
  if (client === "codex") {
    return {
      client,
      role,
      mode: "cold-exec",
      command: path.join(BIN_DIR, "loom-launch-role"),
      args: ["codex", role, "--routing-file", routingPath],
    };
  }
  const res = runHelper("loom-launch-role", [client, role, "--routing-file", routingPath]);
  if (res.status !== 0) {
    return { client, role, error: res.stderr || `loom-launch-role exited ${res.status}` };
  }
  try {
    return JSON.parse(res.stdout);
  } catch {
    return { client, role, raw: res.stdout };
  }
}

function runShellCommand(cmd, cwd, extraEnv = {}) {
  return spawnSync("/bin/sh", ["-c", cmd], {
    cwd,
    env: { ...process.env, ...extraEnv },
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  });
}

function defaultGateForRepo(repoRoot, opts) {
  if (opts.gateExplicit) return opts.gate;
  const checkPath = path.join(repoRoot, "scripts", "check");
  if (fs.existsSync(checkPath)) {
    try {
      fs.accessSync(checkPath, fs.constants.X_OK);
      return "scripts/check";
    } catch {
      return null;
    }
  }
  return null;
}

function formatHuman(summary) {
  const lines = [
    `loom run: repo=${summary.repo}`,
    `  init=${summary.initMode} profile=${summary.profile.selected} (${summary.profile.source}) recommended=${summary.profile.recommended}`,
    `  action=${summary.decision.action}${summary.decision.role ? ` role=${summary.decision.role}` : ""}${summary.decision.target ? ` target=${summary.decision.target.path} [${summary.decision.target.status}]` : ""}`,
  ];
  if (summary.decision.reason) lines.push(`  reason=${summary.decision.reason}`);
  if (summary.decision.reviewMode) lines.push(`  reviewMode=${summary.decision.reviewMode}`);
  if (summary.decide) lines.push(`  decide=${summary.decide.status}`);
  if (summary.executionStatus) lines.push(`  executionStatus=${summary.executionStatus}`);
  return `${lines.join("\n")}\n`;
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  let repoCtx;
  try {
    repoCtx = inspectRepo(opts.repo);
  } catch (err) {
    process.stderr.write(`loom run: ${err.message}\n`);
    process.exit(1);
  }

  const effectiveGate = defaultGateForRepo(repoCtx.repoRoot, opts);
  opts.gate = effectiveGate;

  const priorRun = readJsonSafe(repoCtx.runStatePath);
  let profileInfo;
  try {
    profileInfo = resolveProfile(repoCtx.repoRoot, opts, priorRun);
  } catch (err) {
    process.stderr.write(`loom run: ${err.message}\n`);
    process.exit(1);
  }

  const stepsExecuted = [];
  let finalExit = 0;
  let finalExecutionStatus = opts.execute ? "completed" : "dry-run";
  let lastSummary = null;

  const maxIter = opts.execute ? opts.maxSteps : 1;
  for (let step = 1; step <= maxIter; step += 1) {
    const freshRepoCtx = inspectRepo(repoCtx.repoRoot);
    const initMode = detectInitMode(freshRepoCtx.repoRoot);
    const artifacts = scanArtifacts(freshRepoCtx.repoRoot);
    let baseSha;
    try {
      baseSha = resolveBaseSha(freshRepoCtx.repoRoot, opts.base, freshRepoCtx.headSha);
    } catch (err) {
      process.stderr.write(`loom run: ${err.message}\n`);
      process.exit(1);
    }
    const decision = computeNextDecision({
      repoCtx: freshRepoCtx,
      initMode,
      profileInfo,
      artifacts,
      opts,
      baseSha,
    });
    const decide = runDecideChecks(freshRepoCtx, decision, opts);

    const statePayload = {
      schema: "loom-run-state/v1",
      updatedAt: new Date().toISOString(),
      repo: freshRepoCtx.repoRoot,
      branch: freshRepoCtx.branch,
      headSha: freshRepoCtx.headSha,
      initMode,
      profile: profileInfo.selected,
      risk: opts.risk || (priorRun && priorRun.risk) || null,
      profileSource: profileInfo.source,
      scope: opts.scope,
      client: opts.client,
      gate: effectiveGate,
      lastAction: decision.action,
      lastRole: decision.role || null,
      target: decision.target ? { path: decision.target.path, status: decision.target.status } : null,
    };
    atomicWriteJson(freshRepoCtx.runStatePath, statePayload);

    lastSummary = {
      schema: "loom-run-result/v1",
      repo: freshRepoCtx.repoRoot,
      initMode,
      profile: profileInfo,
      decision,
      decide,
      stateFile: freshRepoCtx.runStatePath,
      stepsExecuted,
      executionStatus: finalExecutionStatus,
    };

    if (decide.status === "fail") {
      lastSummary.executionStatus = "decide-failed";
      finalExit = 1;
      break;
    }

    if (!opts.execute) {
      if (decision.action === "pause" || decision.action === "escalate") {
        finalExit = 3;
      }
      break;
    }

    if (decision.action === "done") {
      lastSummary.executionStatus = "done";
      finalExit = 0;
      break;
    }

    if (decision.action === "pause" || decision.action === "escalate" || decision.action === "init") {
      lastSummary.executionStatus = decision.action;
      finalExit = 3;
      break;
    }

    if (decision.action === "dispatch") {
      if (!opts.workerCmd) {
        lastSummary.launchDescriptor = resolveLaunchDescriptor(
          opts.client,
          decision.role,
          freshRepoCtx.routingPath,
        );
        lastSummary.executionStatus = "awaiting-worker";
        finalExit = 3;
        break;
      }

      const workerRes = runShellCommand(opts.workerCmd, freshRepoCtx.repoRoot, {
        LOOM_ROLE: decision.role,
        LOOM_CLIENT: opts.client,
        LOOM_PROFILE: profileInfo.selected,
        LOOM_ACTION: decision.action,
        LOOM_ARTIFACT: decision.target?.path || "",
        LOOM_SLICE: decision.target?.stem || "",
        LOOM_REVIEW_MODE: decision.reviewMode || "",
        LOOM_ROUTING_FILE: freshRepoCtx.routingPath,
        LOOM_GATE: effectiveGate || "",
        LOOM_REPO: freshRepoCtx.repoRoot,
      });

      const stepRec = {
        step,
        timestamp: new Date().toISOString(),
        action: decision.action,
        role: decision.role,
        artifact: decision.target?.path || null,
        slice: decision.target?.stem || null,
        workerExit: workerRes.status ?? 1,
      };

      if ((workerRes.status ?? 1) !== 0) {
        appendAttempt(freshRepoCtx.attemptsPath, stepRec);
        stepsExecuted.push(stepRec);
        lastSummary.executionStatus = "worker-failed";
        lastSummary.workerStderr = (workerRes.stderr || "").trim();
        finalExit = 1;
        break;
      }

      if (decision.role === "developer" && effectiveGate) {
        const gateRes = runShellCommand(effectiveGate, freshRepoCtx.repoRoot, {
          LOOM_ALLOW_ORCHESTRATOR_GATE: "1",
        });
        stepRec.gateExit = gateRes.status ?? 1;
        if ((gateRes.status ?? 1) !== 0) {
          appendAttempt(freshRepoCtx.attemptsPath, stepRec);
          stepsExecuted.push(stepRec);
          lastSummary.executionStatus = "gate-failed";
          lastSummary.gateStderr = (gateRes.stderr || "").trim();
          finalExit = 1;
          break;
        }
      }

      appendAttempt(freshRepoCtx.attemptsPath, stepRec);
      stepsExecuted.push(stepRec);
      lastSummary.executionStatus = "step-completed";
      continue;
    }

    if (decision.action === "land") {
      if (opts.session && opts.evidence && freshRepoCtx.headSha) {
        const landArgs = [
          "--repo",
          freshRepoCtx.repoRoot,
          "--remote",
          opts.remote,
          "--target-ref",
          opts.targetRef,
          "--mode",
          "remote-direct",
          "--slice",
          decision.target.stem,
          "--session",
          opts.session,
          "--head",
          freshRepoCtx.headSha,
          "--evidence",
          opts.evidence,
        ];
        if (effectiveGate) landArgs.push("--gate", effectiveGate);
        if (opts.finalize) landArgs.push("--finalize", opts.finalize);
        const landRes = runHelper("loom-land", landArgs);
        stepsExecuted.push({ step, action: "land", status: landRes.status });
        if (landRes.status !== 0) {
          lastSummary.executionStatus = "land-failed";
          lastSummary.landStderr = landRes.stderr;
          finalExit = landRes.status === 3 ? 3 : 1;
          break;
        }
        lastSummary.executionStatus = "landed";
        continue;
      }
      lastSummary.executionStatus = "awaiting-landing-inputs";
      lastSummary.landingHint = `loom-land --repo ${freshRepoCtx.repoRoot} --remote ${opts.remote} --target-ref ${opts.targetRef} --mode remote-direct --slice ${decision.target?.stem || "<slice>"} --session <sid> --head ${freshRepoCtx.headSha || "<sha>"} --evidence <file>`;
      finalExit = 3;
      break;
    }

    lastSummary.executionStatus = `awaiting-${decision.action}`;
    finalExit = 3;
    break;
  }

  if (opts.json) {
    process.stdout.write(`${JSON.stringify(lastSummary)}\n`);
  } else {
    process.stdout.write(formatHuman(lastSummary));
  }
  process.exit(finalExit);
}

main();
