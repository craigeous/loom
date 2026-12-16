# GEMINI.md — loom (Antigravity Adapter)

<!-- loom:project-instructions begin schema=loom-project-instructions/v1 sha256=fdd622f404c88ed901f8c76fd2c664a529fbfd9153f8514c5c6e02eb35e289bd -->
## Loom project instructions

- Read `.docs/spec/README.md`, `.docs/status/handoff.md`, progress, then roadmap.
- Five cold roles use committed artifacts; no self-review; only root delegates.
- Workflow profiles (`light` / `standard` / `strict`) tune ceremony while keeping gate,
  cross-family cold evaluation + gate rerun, author-neutral commits, and verified remote
  landing mandatory (`loom-land` defaults to single-commit squash).
- Specs change only through planner + cold plan evaluation. Remote verification and
  receipt establish `Landed`; never force-push a target.
- Keep shared policy portable and client adapters thin. A (platform, harness)
  pair is supported only in a release whose compatibility matrix lists it with
  complete conformance evidence; there is no private or partial support tier. Evidence
  from one platform or harness is not conformance for another.
- Run `scripts/check`; shell runtime floors are Bash 3.2+, Git 2.34+, and jq 1.6+
  (Node.js 22+ for `loom run` and repository validation).
- Antigravity workflows use `.agents/skills/loom-<name>/SKILL.md` routing to
  `plugins/loom/skills/loom-<name>/SKILL.md`; see specs 03, 04, 07, 08, and 10.
<!-- loom:project-instructions end -->

## Antigravity Deterministic Adapter Binding

Use absolute paths from `<repo-root>` (fail closed; never rely on `$PATH` or relative invocations):

### 1. Deterministic Helper Resolution (`loom-resolve-helper antigravity`)

Resolve allowlisted helpers (`loom-coord`, `loom-verify-identity`, `loom-review`, `loom-eval-workspace`, `loom-doctor`, `loom-profile`) from the loaded `.agents/skills/` skill path:

```sh
<repo-root>/plugins/loom/bin/loom-resolve-helper antigravity \
  "<repo-root>/.agents/skills/<skill>/SKILL.md" <helper>
```

Verifies physical containment, non-symlink regular files, YAML frontmatter identity (`name`), and SemVer (`X.Y.Z`, currently `0.3.0`) in both `.claude-plugin/plugin.json` and `.codex-plugin/plugin.json`.

### 2. Deterministic Cold Role Launch (`loom-launch-role antigravity <role>`)

Before spawning any role (`researcher`, `planner`, `plan-evaluator`, `developer`, `code-evaluator`), run:

```sh
<repo-root>/plugins/loom/bin/loom-launch-role antigravity <role>
```

For cross-family evaluation, pass `auto <evaluator-role> --routing-file <abs-path>`. `loom-launch-role` rejects nested delegation (`LOOM_LAUNCH_ROLE_ACTIVE`), validates [`plugins/loom/adapters/compatibility/v0.3.0.json`](plugins/loom/adapters/compatibility/v0.3.0.json), resolves the model (`CLI > .docs/loom-models.json > agy models cache > matrix fallback`), hashes [`plugins/loom/roles/`](plugins/loom/roles/) prompts, and outputs `loom-role-launch/v1` JSON (`subagentName`, `model`, `enableSubagentTools: false`, `enableWriteTools: true`, `rolePromptPath`, `rolePromptSha256`, `environment.LOOM_ROLE`).

### 3. Workflows, Profiles & CLI

- **Workflows & Profiles:** `.agents/skills/loom-*` thin adapters (`<= 20` lines) route to `plugins/loom/skills/loom-*/SKILL.md`. Choose `light` (skips plan-eval and 3-finder review on non-spec/non-ADR changes), `standard` (default), or `strict` (adds advisory pauses). Slices squash-land cleanly by default via `loom-land`.
- **CLI & Hooks:** `<repo-root>/plugins/loom/bin/loom` dispatches `doctor`, `run` (`.git/loom/run.json` state machine), and `decide` (optional SystemOne/Jev gate, off by default). `scripts/validate-repository.mjs --all` checks thin adapters, schemas, links, and instruction digests; git/PreToolUse hooks enforce author-neutral commits and role bounds.
- **Gates:** Verified gates ship in `plugins/loom/skills/loom-playbook/gates/` (`rust.md`, `shell.md`). Iterate on touched shell files with `shfmt`, `shellcheck`, `bash -n`, and `TMPDIR=/private/tmp bats ... </dev/null`; run `TMPDIR=/private/tmp LOOM_BATS_JOBS=4 scripts/check </dev/null` on candidates.
