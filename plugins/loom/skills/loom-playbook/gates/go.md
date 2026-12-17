# Gate: Go

Status: Verified

Detected by: a `go.mod` at the repo root (or workspace root), **and no `Cargo.toml`**
at the repo root (`Cargo.toml` short-circuits to [`rust.md`](rust.md)).

Run in this order before a slice is marked `Implemented`; all must pass:

| Step   | Command                          |
|--------|----------------------------------|
| format | `test -z "$(gofmt -l .)"`        |
| lint   | `go vet ./...`                   |
| test   | `go test ./...`                  |

Notes:
- `gofmt -l .` prints unformatted filenames without failing on exit code, so wrapping it
  with `test -z "$(gofmt -l .)"` fails closed on any formatting drift.
- Repositories configured with `golangci-lint` (`.golangci.yml` / `.golangci.yaml`)
  may upgrade the lint step to `golangci-lint run` in their project `CLAUDE.md` once
  verified green.
- The code evaluator **re-runs** this gate in an isolated workspace with pinned `GOCACHE`
  and `GOPATH` (`loom-eval-workspace gate-rerun`); it does not trust the recorded
  result. For offline evaluation reruns, vendor modules (`go mod vendor`) or declare
  the Go module cache via `--dependency`.
- Rust ([rust.md](rust.md)), Shell ([shell.md](shell.md)), Go, Node / TypeScript
  ([node.md](node.md)), and Python ([python.md](python.md)) are the verified gates that
  ship with loom. New stacks get a gate created during init and recorded as
  `gates/<stack>.md`.
