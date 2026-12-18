# loom

**loom** is a multi-client, spec-driven AI development workflow that breaks work across five specialist roles — *researcher, planner, plan evaluator, developer, and code evaluator* — running each step in a fresh (cold) session and passing state through committed git files so work survives context resets and is verified by independent cold-agent evaluation with controlled inputs.

loom runs across:
- **Claude Code** (`plugins/loom`, `.claude-plugin/marketplace.json`)
- **Codex CLI** (`plugins/loom`, `.agents/plugins/marketplace.json`)
- **Antigravity CLI** (`.agents/skills/` thin adapters routing to `plugins/loom/skills/`)
- **Host harnesses** **Orca** and **Herdr (`hc`)** ([ADR 0034](.docs/ADR/0034-admit-antigravity-orca-and-herdr-to-v0.3-scope.md))

A thin orchestrator (or the deterministic `loom run` CLI) selects the workflow profile, spawns each role cleanly on its target model tier, keeps producing roles separate from evaluators across model families, records durable decisions in `.docs/`, verifies a passing mechanical gate (`format → lint → test`), and publishes via verified remote single-commit squash landing.

## Why loom

- **Survives context resets** — durable plans, specs, decisions, and handoff state live in `.docs/`, not in chat memory, so any new session resumes cleanly from disk.
- **Controlled independent evaluation** — evaluators read only a sanitized snapshot and diff, run the project's test gate themselves, and never approve their own model family's output.
- **Right-sized ceremony (`light` / `standard` / `strict`)** — use `light` for fast bugfixes and small refactors, `standard` for normal features, and `strict` for specs, ADRs, and high-risk changes.
- **Clean git history by default** — slices land as one author-neutral squashed commit verified against the remote branch (`loom-land --history squash`).
- **Fail-closed safety guards** — PreToolUse hooks guard git author identity and role boundaries without blocking non-Loom repos, while git-ref locks and claims coordinate concurrent sessions.

---

## Quick Start (macOS)

### Prerequisites & Supported Platforms

- **OS:** macOS 14+ on Apple silicon (`arm64`) for `v0.2.0`, `v0.3.0`, `v0.4.0`, and `v0.4.1`. Ubuntu 22.04/24.04 x86-64 CI remains deferred (`M10`); macOS Intel, Native Windows, PowerShell, Git Bash/MSYS2, Cygwin, and WSL are unsupported.
- **Runtime tools:** Native Rust binary ([`Cargo.toml`](Cargo.toml)) for all `loom` subcommands and hooks (`doctor`, `host`, `run`, `decide`, `validate`, `profile`, `verify-identity`, `resolve-helper`, `hook`, `land`, `launch-role`, `host-hc`, `host-orca`, `coord`, `review`, `eval-workspace`); **Bash 3.2+**, **Git 2.34+**, and **jq 1.6+** for thin wrapper shims (zero Node.js or Bats required).
- **Clients & hosts:** Claude Code `>= 2.1.216`, Codex CLI `>= 0.144.6`, Antigravity CLI `>= 1.4.12`, plus hosts Orca `>= 1.4.250` and Herdr (`hc`) `>= 0.1.16` ([ADR 0034](.docs/ADR/0034-admit-antigravity-orca-and-herdr-to-v0.3-scope.md)). Newer client versions require release evidence per [spec 10](.docs/spec/10-packaging.md).
- **Plugin dependencies:** none (zero external plugin dependencies).

### 1. Install `loom` CLI to `~/.local/bin/loom` (Recommended)

Build and install the native Rust `loom` binary into `~/.local/bin/loom` so `loom doctor`, `loom run`, and plugin shims work from any terminal directory (assuming `~/.local/bin` is in your `$PATH`):

```sh
cargo install --path /Users/craig/git/loom --root ~/.local --force
loom doctor
```

*(Replace `/Users/craig/git/loom` if your checkout lives elsewhere.)*

### 2. Install or Refresh Your Client Plugin

#### Claude Code

```sh
/plugin marketplace add craigeous/loom     # or: /plugin marketplace add /path/to/loom (local checkout)
/plugin install loom@loom
```

To upgrade from a newer checkout or remote:

```sh
/plugin uninstall loom@loom
/plugin install loom@loom
```

#### Codex CLI

```sh
codex plugin marketplace add /absolute/path/to/loom
codex plugin add loom@loom
```

To upgrade after updating your checkout:

```sh
codex plugin remove loom@loom
codex plugin add loom@loom
```

If Codex prompts that hook contents changed (`plugin contents changed; hook approval required`), review and approve them with `/hooks` inside Codex CLI. Codex syntax follows the checked-in fixtures and [spec 10](.docs/spec/10-packaging.md).

#### Antigravity CLI

Antigravity CLI (`>= 1.4.12`) is verified on macOS 14+ Apple silicon ([ADR 0034](.docs/ADR/0034-admit-antigravity-orca-and-herdr-to-v0.3-scope.md)) and discovers `.agents/skills/loom-*/SKILL.md` adapters routing to `plugins/loom/skills/loom-*/SKILL.md` ([ADR 0027](.docs/ADR/0027-client-model-matrix-modernization-and-ambient-inheritance.md)). Refresh by updating the checkout so `.agents/skills/` stays synced with `plugins/loom/`.

### 3. Initialize a Target Repository

Inside any git repository you want Loom to manage:

1. Make sure git has a real author name and email (Loom blocks `@localhost` fallbacks):
   ```sh
   git config user.name "Your Name"
   git config user.email "you@example.com"
   ```
2. Run a health check:
   ```sh
   loom doctor
   ```
3. In your AI client, run the init workflow:
   - **Claude Code:** `/loom:init`
   - **Codex CLI:** `$loom-init`
   - **Antigravity:** ask the agent to run the `loom-init` skill

Loom classifies the repo (**Greenfield**, **Unaligned**, or **Initialized**), scaffolds `.docs/`, confirms or learns your `format → lint → test` gate (verified gates ship for [Rust](plugins/loom/skills/loom-playbook/gates/rust.md), [Shell](plugins/loom/skills/loom-playbook/gates/shell.md), [Go](plugins/loom/skills/loom-playbook/gates/go.md), [Node / TypeScript](plugins/loom/skills/loom-playbook/gates/node.md), and [Python](plugins/loom/skills/loom-playbook/gates/python.md)), and leaves the repo ready to run. Existing tracked `.docs/` state is untouched across plugin upgrades.

---

## Workflow Profiles & Landing Policy

Choose how much process a task needs while keeping core safety guarantees intact:

| Profile | Best For | Plan Eval | 3-Finder Local Review | Mechanical Gate + Cold Cross-Family Code Eval | Advisory Human Pauses |
|---|---|---|---|---|---|
| **`light`** | Bugfixes, hotfixes, small refactors (`<= ~150` LOC advisory) | **Skipped** | **Skipped** | **Required** | None |
| **`standard`** *(default)* | Normal multi-file features and regular slices | Required | Required | **Required** | None (unless `--claimed-gate`) |
| **`strict`** | Specs, ADRs, security/governance, high-risk changes | Required | Required | **Required** | Before developer dispatch & publication |

**Rules across all profiles:**
- Touching `.docs/spec/` or `.docs/ADR/` is **disallowed under `light`** and fails closed (`loom-profile check-light` / `loom-eval-workspace prepare --profile-light`). Use `standard` or `strict`.
- Every profile still requires the full mechanical gate, independent cold-agent evaluation with controlled inputs from another model family + independent gate rerun, author-neutral commits, and verified remote landing.
- **How a profile is chosen:** `--profile` CLI flag overrides `<repo>/.loom/profile.json` (e.g. `{"profile":"light"}`), which overrides the `standard` default. Passing `--risk low|normal|high` prints a recommendation without overriding your selection.

### Single-Commit Squash Landing ([ADR 0028](.docs/ADR/0028-landing-history-policy.md))

By default, `loom-land` uses `--history squash`:
- Builds one clean, author-neutral commit on top of the fetched remote target branch (instead of merging multi-commit per-round churn directly onto `main`).
- Runs the gate and optional `--finalize` step against that candidate, pushes without force, verifies remote state, and writes a tree-bound publication receipt.
- Cleanup afterward uses read-only `loom-land --verify-integrated` so branches/worktrees can be removed cleanly even when slice commits were squashed.
- Pass `--history granular` if you intentionally want merge + finalize commits preserved on the target branch.

### Spec & Slice-Plan Authoring

Loom treats specs and slice-plans as compact, testable engineering contracts rather than open-ended prose:

- **Clarify before drafting:** On new specs or major amendments, the planner surfaces the 3–5 highest-leverage unresolved ambiguities (`Status: Needs Clarification`) for owner answers before drafting.
- **Concrete contracts & `AC-*` criteria:** Specs define exact interfaces/schemas/exit codes, numbered mechanically testable acceptance criteria (`AC-1`, `AC-2`, …), and explicit failure modes so slice-plan tests map 1:1 to requirements.
- **Compact size budgets (`<= 250` lines):** Both specs and slice-plans target `<= 250` lines (splitting larger subsystems), and slice-plans carry an explicit implementation LOC budget (`Target size: <= <N> LOC`).
- **Tiered ADR authority:** ADRs are required for durable architectural choices (runtime, storage, security boundaries, shared contracts); routine feature specs may ground directly on an owner brief or approved research note.
- **Frozen specs with fast in-place amendments:** Developers never edit specs during implementation, while planning updates specs/plans **in place** with a one-line `## Revision Log` entry instead of append-only round churn.

---

## How to Use loom

### Cross-Client Command Reference

| Workflow | Claude Code | Codex CLI | Antigravity | What it does |
|---|---|---|---|---|
| **Run loop** | `/loom:run [scope]` | `$loom-run [scope]` | `loom-run` | Detect state, pick profile/scope, drive the full loop |
| **Init repo** | `/loom:init` | `$loom-init` | `loom-init` | Scaffold or align `.docs/`, verify identity & gate |
| **Diagnostics** | `/loom:doctor` | `$loom-doctor` | `loom-doctor` | Read-only environment, git, and `.docs/` check |
| **Status scan** | `/loom:status` | `$loom-status` | `loom-status` | Summarize `.docs/` artifact statuses without editing anything |
| **Research** | `/loom:research <topic>` | `$loom-research <topic>` | `loom-research` | One-off Economy-tier cited research note into `.docs/research/` |
| **Plan** | `/loom:plan [focus]` | `$loom-plan [focus]` | `loom-plan` | One-off Deep-review pass to draft/revise ADR, spec, or slice-plan |
| **Eval plan** | `/loom:eval-plan [path]` | `$loom-eval-plan [path]` | `loom-eval-plan` | One-off plan evaluation against specs/ADRs |
| **Develop** | `/loom:develop [slice]` | `$loom-develop [slice]` | `loom-develop` | One-off implementation of an approved slice-plan + gate |
| **Eval code** | `/loom:eval-code [slice]` | `$loom-eval-code [slice]` | `loom-eval-code` | One-off code evaluation + isolated gate rerun |

### Everyday Examples

**1. Fast bugfix (`light` fast lane):**
- Option A — save `{"profile":"light"}` in `<repo>/.loom/profile.json` for bugfix work, or ask for the `light` profile when starting `/loom:run fix-cache-race` / `$loom-run fix-cache-race`.
- Loom runs implementation + full gate, skips plan-eval and 3-finder review, runs one independent cross-family code evaluation + gate rerun, and squash-lands one clean commit.

**2. Normal feature (`standard` default):**
```text
/loom:init                      # Claude Code (once per repo)
/loom:run add-login-form        # Codex: $loom-run add-login-form · Antigravity: loom-run
```
Loom confirms scope and any owner `--claimed-gate` pauses, drafts and evaluates the slice-plan, implements with the gate, runs 3-finder local review, runs cross-family code evaluation, finalizes `.docs/status/`, and squash-lands to the remote branch. If interrupted, re-run `/loom:run` / `$loom-run` or `loom run` to resume from `.docs/` and `.git/loom/run.json`.

**3. Inspect or drive the state machine from your terminal (`loom run`):**
```sh
# Dry-run inspection (safe, read-only plan + persisted state snapshot in .git/loom/run.json)
loom run --repo /path/to/repo --profile light --json

# Automated step/loop execution inside Orca, Herdr (hc), or direct CLI
loom run --repo /path/to/repo --slice my-fix --profile light \
  --gate "npm test" --host auto --execute --loop

# Same with Orca worktree creation and custom runner override
loom run --repo /path/to/repo --slice my-fix --profile light \
  --host orca --worktree --gate "npm test" --execute --loop --worker-cmd "<your-agent-runner>"

# Resume past a Strict advisory pause or --claimed-gate checkpoint
loom run --repo /path/to/repo --approve-pause --execute
```

### Using Loom Inside Orca & Herdr (`hc`) ([ADR 0036](.docs/ADR/0036-host-aware-orca-and-herdr-execution.md))

- **Automatic host detection & diagnostics:**
  ```sh
  loom host detect --json
  loom host status --repo /path/to/repo --json
  ```
  When running inside Orca (`ORCA_*` set) or Herdr (`HC_TERMINAL_ID` set), `--host auto` automatically routes authoring roles (`researcher`, `planner`, `developer`) to `loom-host-orca` or `loom-host-hc` terminals, optionally creates Orca slice worktrees (`--worktree`), and pushes best-effort Orca sidebar comments/statuses (`in-progress` / `in-review` / `completed`).
- **Mandatory evaluator isolation:** Evaluator roles (`plan-evaluator`, `code-evaluator`) NEVER execute inside Orca or `hc` terminals; `loom run` tears down host author terminals, strips all `ORCA_*`/`HC_*`/`HERDR_*` variables, and runs evaluators cross-family in isolated POSIX processes.
- **Role-governance guards:** Non-orchestrator roles are mechanically blocked from calling either `hc` or `orca` directly.

---

## CLI & Standalone Helper Reference

### Top-Level `loom` CLI ([`plugins/loom/bin/loom`](plugins/loom/bin/loom))

`loom` provides five primary user-facing subcommands:

```sh
# 1. Read-only foundation & repo diagnostics
loom doctor [--json]

# 2. Host detection & live Orca / Herdr (hc) diagnostics
loom host <detect|status> [--repo <path>] [--json]

# 3. Deterministic state-machine driver (dry-run by default; add --execute / --loop to run steps)
loom run [--repo <path>] [--slice <name>] [--scope research|adr|plan|implement|slice|full] \
         [--profile light|standard|strict] [--risk low|normal|high] \
         [--client claude|codex|antigravity] [--host auto|direct|orca|hc] \
         [--host-surface terminal|agent] [--worktree] [--worker-timeout <secs>] [--no-host-status] \
         [--eval-workspace auto|on|off] [--no-eval-workspace] [--finder-cmd <cmd>] \
         [--gate <cmd>] [--base <rev>] [--remote <name>] [--target-ref <ref>] [--session <sid>] \
         [--evidence <file>] [--finalize <cmd>] [--claimed-gate <gate>] [--approve-pause] \
         [--decide | --require-decide] [--execute [--loop] [--max-steps <N>] [--worker-cmd <cmd>]] [--json]

# 4. Optional SystemOne / Jev pre-compression & decision gates (off by default)
loom decide <skeleton-doc|skeleton-diff|secret-status|secret-set|eval-audit|loop-health|route-role> [args...]

# 5. Native repository metadata, link, docs-state, packaging, and digest validator
loom validate [--root <path>] (--metadata|--links|--all) [--baseline <ref>] [--release <ver>]
```

**Notes on `loom run` and `loom decide`:**
- `loom run` inspects git + `.docs/`, resolves profile rules via `loom-profile`, enforces Light-profile path rules (failing closed on `.docs/spec/` or `.docs/ADR/`), persists state in `<git-common-dir>/loom/run.json`, pauses on round limits (`>= 5` FAILs), clarification needs, or 2 consecutive FAILs, and—with `--execute`—dispatches authoring roles via built-in cross-family runners (or `--worker-cmd`) on `--host auto|direct|orca|hc` while keeping evaluators strictly isolated and env-scrubbed.
- `loom decide` is **disabled by default** (`LOOM_SYSTEMONE_ENABLED=0` / unset), returning `{ "status": "skipped", "reason": "systemone_disabled" }` with exit `0` so normal offline work is never blocked. To enable it, store an API token securely in macOS Keychain via `loom decide secret-set`, set `LOOM_SYSTEMONE_ENABLED=1` (or pass `--require` / `--require-decide` to fail closed on rejection or missing service).

### Standalone Helpers (`plugins/loom/bin/loom-*`)

Internal and advanced helpers live in [`plugins/loom/bin/`](plugins/loom/bin/) as **hyphenated executables** (on `$PATH` inside enabled plugin sessions, or invoked via `loom-resolve-helper` / absolute path — **not** via `loom <subcommand>`):

```sh
# Profile inspection & Light-mode diff check
plugins/loom/bin/loom-profile policy light
plugins/loom/bin/loom-profile resolve /path/to/repo --profile light --risk low --with-policy
plugins/loom/bin/loom-profile check-light /path/to/repo <base-sha> <head-sha>

# Multi-session coordination locks & slice claims
loom-coord lock-acquire
loom-coord claim <slice-name>
loom-coord checkpoint-write --session <id> "<next action>"
loom-coord lock-release

# Local 3-finder code review (Standard / Strict)
loom-review prepare --slice <name> --base <sha> --head <sha> --plan <path> --gate-evidence <path>
loom-review validate <run-dir|run-id>
loom-review assemble <run-dir|run-id> --out <path>

# Sanitized evaluation workspace & independent gate rerun
loom-eval-workspace prepare --type code --head <sha> --base <sha> --artifact <plan-path> --gate-evidence <file> --profile-light
loom-eval-workspace gate-rerun <run-dir|run-id>
loom-eval-workspace record <run-dir|run-id>

# Remote-first publication (must be invoked by absolute path)
/path/to/loom/plugins/loom/bin/loom-land --repo <path> --remote origin --target-ref refs/heads/main \
  --mode remote-direct --slice <name> --session <sid> --head <sha> --history squash --evidence <file>

# Role launcher, helper resolver, and identity verifier
plugins/loom/bin/loom-launch-role <claude|codex|antigravity|auto> <role>
plugins/loom/bin/loom-resolve-helper <claude|codex|antigravity> [abs-skill-path] <helper>
plugins/loom/bin/loom-verify-identity <baseline-sha|unborn>
```

---

## Repository Layout

```text
loom/                                    # this repo = loom core + client bindings
├── .claude-plugin/marketplace.json      # Claude plugin marketplace catalog
├── .agents/                             # Codex catalog and Antigravity client skills
│   ├── plugins/marketplace.json
│   └── skills/                          # Antigravity thin skill adapters
├── Cargo.toml / src/                    # native Rust CLI (`loom`: doctor, host, run, decide, validate, profile, verify-identity, resolve-helper, hook, land, launch-role, host-*, coord, review, eval-workspace)
├── plugins/loom/                        # shippable plugin & CLI helpers
│   ├── .claude-plugin/plugin.json
│   ├── .codex-plugin/plugin.json
│   ├── adapters/                        # compatibility matrices (v0.2.0, v0.3.0, v0.4.0, v0.4.1) & root/host bindings
│   ├── commands/                        # Claude thin command adapters (/loom:*)
│   ├── agents/                          # Claude thin agent adapters (loom:*)
│   ├── roles/                           # canonical role contracts
│   ├── finders/                         # local review finders (correctness, tests, security)
│   ├── bin/                             # shims to Rust `loom` subcommands
│   │   ├── loom                         # top-level CLI shim -> Rust `loom`
│   │   ├── loom-doctor                  # shim -> Rust `loom doctor`
│   │   ├── loom-profile                 # shim -> Rust `loom profile`
│   │   ├── loom-decide                  # shim -> Rust `loom decide`
│   │   ├── loom-coord                   # shim -> Rust `loom coord`
│   │   ├── loom-land                    # shim -> Rust `loom land`
│   │   ├── loom-review                  # shim -> Rust `loom review`
│   │   ├── loom-eval-workspace          # shim -> Rust `loom eval-workspace`
│   │   ├── loom-launch-role             # shim -> Rust `loom launch-role`
│   │   ├── loom-resolve-helper          # shim -> Rust `loom resolve-helper`
│   │   ├── loom-verify-identity         # shim -> Rust `loom verify-identity`
│   │   ├── loom-host-hc                 # shim -> Rust `loom host-hc`
│   │   └── loom-host-orca               # shim -> Rust `loom host-orca`
│   ├── hooks/                           # thin shims -> Rust `loom hook` (identity, role-governance, precompact)
│   ├── schemas/                         # JSON Schemas for manifests, reviews, launches, evidence
│   └── skills/                          # canonical workflow skills & loom-playbook/
├── scripts/
│   ├── check                            # pinned local gate
│   └── validate-repository              # pure-Bash shim -> Rust `loom validate`
└── .docs/                               # loom's own design memory (specs, ADRs, status)
```

### Tracked vs. Untracked State

- **Tracked (`.docs/`):** `spec/`, `ADR/`, `research/`, `slice-plans/`, `evaluations/`, and `status/` (`handoff.md`, `progress.md`, `roadmap.md`, `project-instructions.md`). Authoritative design lives in [`.docs/spec/`](.docs/spec/README.md) (start with [`00-overview.md`](.docs/spec/00-overview.md)); architecture decisions are in [`.docs/ADR/`](.docs/ADR/README.md); live history is in [`.docs/status/progress.md`](.docs/status/progress.md) and [`.docs/status/roadmap.md`](.docs/status/roadmap.md).
- **Untracked (`<git-common-dir>/loom/`, usually `.git/loom/`):** `run.json`, locks, slice claims, checkpoints, review runs, and publication receipts — never committed.

---

## Expectations & Model Tiers

| Tier | Roles | Relative capability and cost |
|---|---|---|
| Economy | researcher | smallest/cheapest model |
| Standard | developer, orchestrator | mid-tier model |
| Deep review | planner, plan evaluator, code evaluator | strongest model, highest cost |

Concrete model mappings per client live in [`plugins/loom/adapters/compatibility/v0.4.1.json`](plugins/loom/adapters/compatibility/v0.4.1.json) and follow client-native precedence (CLI > `.docs/loom-models.json` > ambient config > matrix fallback, per [ADR 0027](.docs/ADR/0027-client-model-matrix-modernization-and-ambient-inheritance.md)). Elapsed time and tokens scale with slice size, selected profile (`light` vs `standard`/`strict`), gate runtime, and review rounds.

---

## Status

Current milestone: M10

**Milestones M0 through M9 complete; M10 in progress.**

- **M0 — Baseline & Multi-Client Proof**: Reproducible local gate (`scripts/check`), four-cell hosted CI, static Claude Code / Codex packaging contracts, and verified native lifecycle (install, hook wire, helper resolution, uninstall).
- **M1 — Coordinator Safety**: Centralized identifier validation, ABA-safe git-ref CAS locking (`refs/loom/lock`), atomic claims (`refs/loom/claims/<sha1>`), ownership re-adoption, and background lease renewal (`plugins/loom/bin/loom-coord`).
- **M2 — Remote Publication Landing Boundary**: Remote publication as the sole landing authority via `plugins/loom/bin/loom-land`, atomic push-destination verification, receipt binding, and untracked session coordination state.
- **M3 — Identity Guards & PreCompact Backstop**: Raw-command identity scanning (`git-identity-guard.sh`), post-command verification (`loom-verify-identity`), role-governance enforcement (`role-governance-guard.sh`), and per-session write-ahead PreCompact backstops (`precompact-write-ahead-backstop.sh`).
- **M4 — Local Review Orchestration**: Loom-owned review finders, deterministic findings assembly (`loom-review`), and complete local review loop without external plugins.
- **M5 — Evaluation Trust Model**: Sanitized evaluation workspaces, bounded gate reruns in isolated scratch workspaces, and schema-valid evaluation recording (`loom-eval-workspace`).
- **M6 — Executable Checks & Living Document Shape**: Foundation diagnostics (`loom doctor`), mechanical documentation state validation (`loom validate --all`), and living document shape and milestone synchronization rules.
- **M7 — Packaging Conformance & README Refresh**: Canonical MIT license, `[0.2.0]` changelog, CommonMark fence tracking, multi-client install guides, and platform documentation.
- **M8 — Process Cost & Repository Noise**: Paired workflow benchmark harness (`scripts/workflow-benchmark.sh`), risk-tiered `light` / `standard` / `strict` workflow profiles (`plugins/loom/bin/loom-profile`), and single-commit squash landing ([ADR 0028](.docs/ADR/0028-landing-history-policy.md)).
- **M9 — Client Compatibility & Native App Integration**: Full five-harness `v0.3.0` matrix across Claude Code CLI, Codex CLI, Antigravity CLI, Orca host, and Herdr (`hc`) host; host evaluator delegation to isolated cold POSIX workspaces ([ADR 0034](.docs/ADR/0034-admit-antigravity-orca-and-herdr-to-v0.3-scope.md)); cross-family evaluation invariant enforcement; and published `v0.3.0` release evidence.
- **M10 — Ergonomics, Automation & Cross-Platform Conformance (`v0.4.0` & `v0.4.1` macOS released; Linux CI deferred)**: Landed and released `v0.4.0` and `v0.4.1` on macOS 14+ Apple silicon (full native Rust migration across all 16 subcommands and hooks, zero-Node `loom validate` and `loom doctor`, clean strict plugin packaging with `icon.png`, Codex identical-root hook shim, SemVer helper resolver, non-Loom hook scoping, default single-commit squash-on-land in `loom-land`, real `light` fast lane in `loom-profile`/`loom-eval-workspace`, `loom decide`, full host-aware Orca/Herdr execution with built-in cross-family runners in `loom run` + `loom host`, verified `go.md` / `node.md` / `python.md` stack gate templates, and native Rust integration test suite). Ubuntu/Linux conformance remains deferred.

---

## Development Check & Verifying Release Evidence

### Repository Gate

Run the complete pinned gate from any working directory (on macOS, set `TMPDIR=/private/tmp` so symlinked temp dirs do not trip canonicalization checks):

```sh
TMPDIR=/private/tmp /absolute/path/to/loom/scripts/check </dev/null
```

For fast local validation while editing docs or metadata (zero Node.js required):

```sh
plugins/loom/bin/loom validate --root /absolute/path/to/loom --all
# or via thin shim:
scripts/validate-repository --root /absolute/path/to/loom --all
```

The pinned `scripts/check` harness uses `shfmt` 3.13.1, `ShellCheck` 0.11.0, Cargo (`cargo fmt` / `cargo clippy` / `cargo test`), native `loom validate`, and `claude plugin validate --strict` when `claude` is installed (zero Node.js or Bats required); runtime commands, hooks, and `loom validate` execute natively via the compiled Rust `loom` binary with Bash 3.2+, Git 2.34+, and jq 1.6+ for thin shims. The exact supported client floors are Claude Code 2.1.216 and Codex CLI 0.144.6. In `v0.3.0`, Antigravity CLI 1.4.12, Orca host 1.4.250, and Herdr (`hc`) host 0.1.16 are additionally admitted on macOS 14+ Apple silicon ([ADR 0034](.docs/ADR/0034-admit-antigravity-orca-and-herdr-to-v0.3-scope.md)). Over 1,080 native Rust unit and integration tests under [`src/`](src) and [`tests/`](tests) verify end-to-end coordination, evaluation workspaces, review finders, identity/role guards, landing, profiles, `loom run`, `loom decide`, `loom validate`, shim parity, `scripts/check` hardening, and role routing.

The `v0.2.0`, `v0.3.0`, `v0.4.0`, and `v0.4.1` host baseline is macOS 14+ on Apple silicon (`arm64`) only; Ubuntu 22.04/24.04 x86-64 CI remains deferred, and Native Windows, PowerShell, Git Bash/MSYS2, Cygwin, and WSL are unsupported. Bash 5.x is release evidence (`bashRuns.bash5` in the release record). Live conformance records are checked in at `.docs/evaluations/release-evidence/v0.2.0.json`, `.docs/evaluations/release-evidence/v0.3.0.json`, `.docs/evaluations/release-evidence/v0.4.0.json`, and `.docs/evaluations/release-evidence/v0.4.1.json`. A (platform, harness) pair is supported only with its complete release record ([spec 10](.docs/spec/10-packaging.md)).

### Verifying Release Evidence

A release record (such as `.docs/evaluations/release-evidence/v0.2.0.json` or `.docs/evaluations/release-evidence/v0.3.0.json`) names sanitized logs by path and SHA-256. The logs live in an archive attached to the GitHub Release, not in the repository. Verify the archive against the record with (`ARCHIVE` and `RECORD` are local paths):

```sh
D=$(mktemp -d) && tar -xzf ARCHIVE -C "$D"
tar -tzf ARCHIVE | grep -v -E '^(\./)?(MANIFEST\.sha256|logs/[a-z0-9][a-z0-9._/-]*\.log)$' && echo 'INVALID ARCHIVE ENTRY'
tar -tzf ARCHIVE | grep -F '..' && echo 'DOTDOT ENTRY'
find "$D/logs" -type f | grep -v -E '\.log$' && echo 'NON-LOG FILE IN ARCHIVE'
find "$D" ! -type f ! -type d | grep . && echo 'SPECIAL FILE IN ARCHIVE'
(cd "$D" && shasum -a 256 -c MANIFEST.sha256 >/dev/null) || echo 'HASH FAIL'
diff <(cd "$D" && find logs -type f | LC_ALL=C sort) <(cut -c67- "$D/MANIFEST.sha256" | LC_ALL=C sort)
shasum -a 256 "$D/MANIFEST.sha256" | cut -c1-64            # equals ownerAck.evidenceSet
comm -23 <(jq -r '..|objects|select(has("logSha256"))|"\(.logSha256)  \(.log)"' RECORD | LC_ALL=C sort) \
  <(LC_ALL=C sort "$D/MANIFEST.sha256")                    # must print nothing
```

The preserved file [`.docs/evaluations/macos-dual-client-dogfood-evidence.json`](.docs/evaluations/macos-dual-client-dogfood-evidence.json) records a pre-release historical checkpoint (Codex role launch `infrastructure-blocked`) and confers no support status on its own.
