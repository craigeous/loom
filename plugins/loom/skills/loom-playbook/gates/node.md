# Gate: Node / TypeScript

Status: Verified

Detected by: a `package.json` at the repo root (or workspace root), **and no
`Cargo.toml`** at the repo root (`Cargo.toml` short-circuits to [`rust.md`](rust.md)).

Run in this order before a slice is marked `Implemented`; all must pass:

| Step   | Command               |
|--------|-----------------------|
| format | `npm run format:check` |
| lint   | `npm run lint`        |
| test   | `npm test`            |

Notes:
- Bind each script in `package.json` explicitly without `--if-present` so missing tools
  fail closed rather than passing silently:
  - `format:check`: e.g., `prettier --check .`, `biome check .`, or a check script.
  - `lint`: e.g., `eslint .` + `tsc --noEmit` (for TypeScript) or `node --check <files>`.
  - `test`: e.g., `node --test`, `vitest run`, or `jest` (non-watch, single-run mode).
- Repositories using `pnpm` or `bun` substitute the matching workspace commands in their
  project `CLAUDE.md` once run green under `gate-learning.md`.
- The code evaluator **re-runs** this gate in an isolated workspace with pinned
  `npm_config_cache` (`loom-eval-workspace gate-rerun`); it does not trust the recorded
  result. Keep a committed lockfile and declare `node_modules` / cache dependencies via
  `--dependency` if offline evaluation reruns require installed packages.
- Rust ([rust.md](rust.md)), Shell ([shell.md](shell.md)), Go ([go.md](go.md)), Node /
  TypeScript, and Python ([python.md](python.md)) are the verified gates that ship with
  loom. New stacks get a gate created during init and recorded as `gates/<stack>.md`.
