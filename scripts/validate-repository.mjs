#!/usr/bin/env node

import { spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));

function isNativeLoom(candidate) {
  if (!candidate) return null;
  try {
    const resolved = fs.realpathSync(candidate);
    const stat = fs.statSync(resolved);
    if (!stat.isFile()) return null;
    fs.accessSync(resolved, fs.constants.X_OK);
    const buf = Buffer.alloc(2);
    const fd = fs.openSync(resolved, "r");
    try {
      const n = fs.readSync(fd, buf, 0, 2, 0);
      if (n === 2 && buf[0] === 0x23 && buf[1] === 0x21) return null;
    } finally {
      fs.closeSync(fd);
    }
    return resolved;
  } catch {
    return null;
  }
}

function findLoomBinary() {
  const home = process.env.HOME || "";
  const candidates = [
    process.env.LOOM_BIN || "",
    path.resolve(SCRIPT_DIR, "../target/release/loom"),
    path.resolve(SCRIPT_DIR, "../target/debug/loom"),
    home ? path.join(home, ".local/bin/loom") : "",
    home ? path.join(home, ".cargo/bin/loom") : "",
  ];
  for (const cand of candidates) {
    const ok = isNativeLoom(cand);
    if (ok) return ok;
  }
  for (const entry of (process.env.PATH || "").split(path.delimiter)) {
    const dir = entry || ".";
    const ok = isNativeLoom(path.join(dir, "loom"));
    if (ok) return ok;
  }
  return null;
}

const loomBin = findLoomBinary();
if (!loomBin) {
  console.error("validate-repository: Rust binary not found; install with: cargo install --path . --root ~/.local --force");
  process.exit(2);
}

const res = spawnSync(loomBin, ["validate", ...process.argv.slice(2)], {
  stdio: "inherit",
  env: { ...process.env, LOOM_VALIDATE_SCRIPT_DIR: SCRIPT_DIR },
});
if (res.error) {
  console.error(`validate-repository: failed to invoke ${loomBin}: ${res.error.message}`);
  process.exit(2);
}
process.exit(res.status ?? 2);
