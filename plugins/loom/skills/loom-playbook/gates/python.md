# Gate: Python

Status: Verified

Detected by: a `pyproject.toml`, `setup.cfg`, or `requirements.txt` at the repo root (or
workspace root), **and no `Cargo.toml`** at the repo root (`Cargo.toml` short-circuits to
[`rust.md`](rust.md)).

Run in this order before a slice is marked `Implemented`; all must pass:

| Step   | Command                        |
|--------|--------------------------------|
| format | `python3 -m tabnanny .`        |
| lint   | `python3 -m compileall -q -f .` |
| test   | `pytest`                       |

Notes:
- This baseline requires only standard library Python (`tabnanny`, `compileall`) plus
  `pytest`. Projects that pin `ruff`, `black`, `flake8`, or `mypy` in their toolchain /
  CI should upgrade the table in their project `CLAUDE.md` (for example
  `ruff format --check .`, `ruff check .`, and `pytest`) once verified green.
- Never silently skip a failing or missing tool; invoke inside the project's pinned
  virtual environment (`uv run ...` or `.venv/bin/...`) when dependencies are isolated.
- The code evaluator **re-runs** this gate in an isolated workspace with pinned
  `PIP_CACHE_DIR` (`loom-eval-workspace gate-rerun`); it does not trust the recorded
  result.
- Rust ([rust.md](rust.md)), Shell ([shell.md](shell.md)), Go ([go.md](go.md)), Node /
  TypeScript ([node.md](node.md)), and Python are the verified gates that ship with
  loom. New stacks get a gate created during init and recorded as `gates/<stack>.md`.
