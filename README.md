# loom

**loom** weaves a development loop out of five specialist roles —
*researcher, planner, plan evaluator, developer, code evaluator* — and drives
them through a file-based, spec-driven process so that work survives context
resets and is reviewed through independent cold-agent evaluation with controlled
inputs.

loom provides its behavioral workflow across multiple client environments:
- **Claude Code** (`plugins/loom`, `.claude-plugin/marketplace.json`)
- **Codex CLI** (`plugins/loom`, `.agents/plugins/marketplace.json`)
- **Antigravity / Gemini CLI** (`.agents/skills/`, `.gemini/skills/`)

Inside a repository, loom detects how aligned that repo is with loom's conventions
and either bootstraps, migrates, or resumes work. A thin orchestrator spawns each
role as a **cold agent** on the model best suited to its job, enforces
cross-family evaluation routing so evaluators never approve their own model family's
work, hands off work through durable files in `.docs/`, and stops at the scope boundary
or human checkpoint you declare.

## Why

- **Context drift** — long sessions lose the thread. loom keeps durable memory in
  `.docs/` so any cold agent can resume from files alone.
- **Controlled evaluation** — independent cold-agent evaluation with controlled,
  sanitized inputs separates producing and evaluating invocations and prohibits
  self-approval.
- **Token-smart automation** — each role runs on the model best suited to its job;
  judgment-heavy evaluation roles use the strongest model from an independent family.
- **Fail-closed safety** — strict identity guards, per-session write-ahead backstops,
  and atomic git-ref coordination prevent repo corruption and accidental commits.

## Status

Current milestone: M10

**Milestones M0 through M9 complete; M10 in progress.**

- **M0 — Baseline & Multi-Client Proof**: Reproducible local gate (`scripts/check`),
  four-cell hosted CI, static Claude Code / Codex packaging contracts, and verified
  native lifecycle (install, hook wire, helper resolution, uninstall).
- **M1 — Coordinator Safety**: Centralized identifier validation, ABA-safe git-ref CAS
  locking (`refs/loom/lock`), atomic claims (`refs/loom/claims/<sha1>`), ownership
  re-adoption, and background lease renewal (`plugins/loom/bin/loom-coord`).
- **M2 — Remote Publication Landing Boundary**: Remote publication as the sole landing
  authority via `plugins/loom/bin/loom-land`, atomic push-destination verification,
  receipt binding, and untracked session coordination state.
- **M3 — Identity Guards & PreCompact Backstop**: Raw-command identity scanning
  (`git-identity-guard.sh`), post-command verification (`loom-verify-identity`), and
  per-session write-ahead PreCompact backstops (`precompact-write-ahead-backstop.sh`).
- **M4 — Local Review Orchestration**: Loom-owned review finders, deterministic findings
  assembly (`loom-review`), and complete local review loop without external plugins.
- **M5 — Evaluation Trust Model**: Sanitized evaluation workspaces, bounded gate reruns in
  isolated scratch workspaces, and schema-valid evaluation recording (`loom-eval-workspace`).
- **M6 — Executable Checks & Living Document Shape**: Foundation diagnostics (`loom doctor`),
  mechanical documentation state validation (`validate-repository.mjs --all`), and living
  document shape and milestone synchronization rules.
- **M7 — Packaging Conformance & README Refresh**: Canonical MIT license, version [0.2.0] CHANGELOG,
  CommonMark code fence tracking, supported platforms/prerequisites, multi-client installation/upgrade
  guides, end-to-end example, tier expectations table, and 947 Bats tests snapshot.
- **M8 — Process Cost & Repository Noise**: Paired workflow benchmark harness (`scripts/workflow-benchmark.sh`),
  owner-selected workflow profiles and recommendations (`plugins/loom/bin/loom-profile`), and provisional
  landing history policy with squash publication and durable tracked evidence (ADR 0028).
- **M9 — Client Compatibility & Native App Integration**: Full five-harness matrix support across Claude Code CLI,
  Codex CLI, Antigravity CLI, Orca host, and Herdr (`hc`) host; host evaluator delegation to isolated cold POSIX
  workspaces (ADR 0034); cross-family evaluation invariant enforcement; and published v0.3.0 live proof with release evidence record.

Authoritative design lives in [`.docs/spec/`](.docs/spec/README.md) — start with
[`00-overview.md`](.docs/spec/00-overview.md); architecture decisions are in
[`.docs/ADR/`](.docs/ADR/README.md); active progress is recorded in
[`.docs/status/progress.md`](.docs/status/progress.md) and
[`.docs/status/roadmap.md`](.docs/status/roadmap.md).

## Supported Platforms & Prerequisites

- **Hosts:** macOS 14+ on Apple silicon (arm64) for v0.2.0 and v0.3.0; Ubuntu 22.04/24.04
  x86-64 moves to v0.4.0; macOS Intel is not supported. Native Windows, PowerShell,
  Git Bash/MSYS2, Cygwin, and WSL are unsupported.
- **Runtime tools:** Bash 3.2+, Git 2.34+, jq 1.6+.
- **Clients & hosts:** Claude Code >= 2.1.216; Codex CLI >= 0.144.6;
  Antigravity CLI >= 1.4.12; plus host harnesses Orca >= 1.4.250 and Herdr
  (`hc`) >= 0.1.16 ([ADR 0034](.docs/ADR/0034-admit-antigravity-orca-and-herdr-to-v0.3-scope.md)).
  Newer client versions require release evidence per spec 10.
- **Plugin dependencies:** none. loom declares no external plugin dependencies in its
  manifests or catalogs; Bash, Git, and jq are system tools, and Claude Code, Codex
  CLI, and Antigravity CLI are the supported client runtimes.

## Verifying release evidence

A release record (such as `.docs/evaluations/release-evidence/v0.2.0.json`
or `.docs/evaluations/release-evidence/v0.3.0.json`) names sanitized logs by
path and SHA-256. The logs live in an archive attached to the GitHub Release, not in the
repository. A reviewer verifies the archive against the record with the commands below
(`ARCHIVE` and `RECORD` are local paths). Verification needs no credentials and reads only
hashes; each check is silent on success.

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

## Repository layout

```
loom/                                    # this repo = loom core + client bindings
├── .claude-plugin/marketplace.json      # Claude plugin marketplace catalog
├── .agents/                             # Codex catalog and Antigravity client skills
│   ├── plugins/marketplace.json
│   └── skills/                          # Antigravity skill adapters
├── .gemini/skills/                      # Gemini CLI skill adapters
├── plugins/loom/                        # the shippable plugin
│   ├── .claude-plugin/plugin.json
│   ├── .codex-plugin/plugin.json
│   ├── adapters/                        # compatibility matrices and installed-root bindings
│   ├── commands/                        # /loom:run, /loom:doctor, /loom:plan, etc.
│   ├── agents/                          # thin client adapters over roles/*.md contracts
│   ├── roles/                           # canonical role contracts
│   ├── finders/                         # local review finders (correctness, tests, security)
│   ├── bin/                             # unified CLI and helpers
│   │   ├── loom                         # top-level CLI entry point (doctor, run, decide)
│   │   ├── loom-run.mjs                 # deterministic state-machine driver CLI
│   │   ├── loom-doctor                  # read-only diagnostics helper
│   │   ├── loom-profile                 # workflow profile policy & light-eligibility helper
│   │   ├── loom-decide                  # optional SystemOne/Jev decision helper
│   │   ├── loom-coord                   # multi-session coordination CLI
│   │   ├── loom-land                    # remote-first landing helper
│   │   ├── loom-review                  # local review protocol runner
│   │   ├── loom-eval-workspace          # sanitized evaluation workspace helper
│   │   ├── loom-launch-role             # cross-family client role launcher
│   │   ├── loom-resolve-helper          # installed-root helper resolution
│   │   └── loom-verify-identity         # post-commit author identity verifier
│   ├── hooks/                           # git-identity-guard.sh, precompact-write-ahead-backstop.sh
│   ├── schemas/                         # JSON Schemas for manifests, reviews, outputs
│   └── skills/loom-playbook/            # templates, rubrics, conventions, gates
├── scripts/check                        # pinned, reproducible local gate (947 Bats tests, a snapshot count)
└── .docs/                               # loom's own design memory (dogfooding)
```

## CLI & Helper Usage

Loom provides a unified CLI entry point at `plugins/loom/bin/loom` (accessible directly
or through client commands):

```sh
# Run repository and environment diagnostics
loom doctor [--json] [--repo <path>]

# Deterministic driver loop state inspection or execution
loom run [--repo <path>] [--profile light|standard|strict] [--json]

# Optional SystemOne/Jev pre-compression and decision gates
loom decide <skeleton-doc|skeleton-diff|loop-health|route-role> [args...]

# Multi-session coordination
loom coord lock-acquire
loom coord claim-acquire <slice-name>
loom coord checkpoint-write --session <id>
loom coord lock-release

# Local 3-finder code review
loom review prepare --base <commit> --head <commit>
loom review validate
loom review assemble --out <path>

# Sanitized evaluation workspace
loom eval-workspace prepare --manifest <manifest.json> --out-dir <scratch>
loom eval-workspace gate-rerun --manifest <manifest.json>
loom eval-workspace record --output <eval-output.json>
```

## Installation & Upgrade

### Claude Code

```sh
/plugin marketplace add craigeous/loom     # or: /plugin marketplace add ./loom (local checkout)
/plugin install loom@loom
```

To upgrade, refresh the marketplace from the matching checkout or remote and
reinstall: `/plugin uninstall loom@loom` then `/plugin install loom@loom`.
Tracked project state under `.docs/` is untouched by upgrades.

### Codex CLI

Run these from a shell, pointing at a local checkout (or the remote repo):

```sh
codex plugin marketplace add /absolute/path/to/loom
codex plugin add loom@loom
```

To upgrade, `codex plugin remove loom@loom` and add it again from the updated
checkout. Invoke workflows as `$loom-<name>` (for example `$loom-init`,
`$loom-run`). Syntax follows the checked-in compatibility fixtures
(`plugins/loom/adapters/fixtures/v0.2.0/release-install/`); migration and
unsupported-surface limits are in [spec 10](.docs/spec/10-packaging.md).

### Antigravity CLI

Antigravity CLI (>= 1.4.12) is verified for live conformance in v0.3.0 on macOS 14+
Apple silicon (`.docs/evaluations/release-evidence/v0.3.0.json`,
[ADR 0034](.docs/ADR/0034-admit-antigravity-orca-and-herdr-to-v0.3-scope.md)) and
discovers the repository's `.agents/skills/` adapters; see
[ADR 0027](.docs/ADR/0027-client-model-matrix-modernization-and-ambient-inheritance.md).
Refresh by updating the checkout so the adapters match the canonical files under
`plugins/loom/`, which they depend on. Gemini CLI (`.gemini/skills/`) remains
unverified with no release evidence.

Slash commands (Claude Code):

| Command | What it does |
|---|---|
| `/loom:run [scope]` | the orchestrator — detect state, take scope/gates, drive the roles |
| `/loom:doctor` | run environment and repository diagnostics |
| `/loom:research <topic>` | one-off researcher pass |
| `/loom:plan` | one-off planner pass |
| `/loom:eval-plan [artifact]` | one-off independent cold-agent evaluation with controlled inputs |
| `/loom:develop [slice]` | one-off developer pass |
| `/loom:eval-code [slice]` | one-off independent cold-agent evaluation with controlled inputs |
| `/loom:status` | print `.docs/` state |
| `/loom:init` | initialize/align this repo to loom |

## Example

In a Git repository:

```text
/loom:init                      # classify repo, scaffold .docs/, confirm the gate
/loom:run add-login-form        # scope = slice "add-login-form"; confirm gate (format → lint → test)
```

In Codex the same flow is `$loom-init` then `$loom-run add-login-form`. The
orchestrator asks for scope and gate, then drives planning, independent plan
evaluation, development, the gate, independent code evaluation, and remote
publication. Checkpoints and failures can pause the sequence; resume by running
`/loom:run` (or `$loom-run`) again.

## Artifacts

Tracked, durable project history lives in `.docs/`: `spec/`, `ADR/`, `research/`,
`slice-plans/`, `evaluations/`, and `status/`, plus generated instruction adapters.
Transient local coordination state (claims, checkpoints, locks) lives under
`<git-common-dir>/loom/` (normally `.git/loom/`) and is never committed.

## Expectations

| Tier | Roles | Relative capability and cost |
|---|---|---|
| Economy | researcher | smallest/cheapest model |
| Standard | developer, orchestrator | mid-tier model |
| Deep review | planner, plan evaluator, code evaluator | strongest model, highest cost |

Models vary by client and are resolved in your environment (ADR 0002, 0027). No
reliable time or cost estimate is established: elapsed time and tokens depend on the
slice size, client and model, gate duration, and retries and review rounds, which
each add time and tokens.

## Development Check

Run the complete gate from any working directory with:

```sh
/absolute/path/to/loom/scripts/check
```

The check pins shfmt 3.13.1, ShellCheck 0.11.0, Bats 1.13.0, Node 22.17.0,
Claude Code 2.1.216, Ajv 8.17.1, YAML 2.8.0, markdown-it 14.1.0, and
github-slugger 2.0.0. Bootstrap prerequisites are `curl` and `tar`; production
requires Bash 3.2+, Git 2.34+, and jq 1.6+. The exact supported client floors are
Claude Code 2.1.216 and Codex CLI 0.144.6. In v0.3.0, Antigravity CLI 1.4.12,
Orca host 1.4.250, and Herdr (`hc`) host 0.1.16 are additionally admitted on
macOS 14+ Apple silicon (ADR 0034). 947 Bats tests (a snapshot count, not a
permanent guarantee) verify end-to-end coordination, evaluation workspaces, review
finders, identity guards, and role routing.

The v0.2.0 and v0.3.0 host baseline is macOS 14+ on Apple silicon (arm64) only;
Ubuntu 22.04/24.04 x86-64 moves to v0.4.0 (M10), and Native Windows, PowerShell,
Git Bash/MSYS2, Cygwin, and WSL are unsupported. Bash 5.x is release evidence
(`bashRuns.bash5` in the release record). Live conformance records are checked in at
`.docs/evaluations/release-evidence/v0.2.0.json`
and `.docs/evaluations/release-evidence/v0.3.0.json`.
A (platform, harness) pair is supported only with its complete release record (spec 10).

The preserved file
[`.docs/evaluations/macos-dual-client-dogfood-evidence.json`](.docs/evaluations/macos-dual-client-dogfood-evidence.json)
records a pre-release historical checkpoint (Codex role launch `infrastructure-blocked`)
and confers no support status on its own.
