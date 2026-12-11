#!/usr/bin/env node
// Entry point of the Orchestra CLI npm package. The native binaries come from a
// platform package that npm installs as an optional dependency: the same npm
// package published with a version suffix per platform (e.g. 0.2.0-darwin-arm64).

import { spawn } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { constants } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const packageRoot = path.join(path.dirname(fileURLToPath(import.meta.url)), "..");

// Keep in sync with PLATFORMS in scripts/pack_orchestra_npm.mjs.
const PLATFORMS = {
  "linux-x64": "x86_64-unknown-linux-musl",
  "linux-arm64": "aarch64-unknown-linux-musl",
  "darwin-x64": "x86_64-apple-darwin",
  "darwin-arm64": "aarch64-apple-darwin",
  "win32-x64": "x86_64-pc-windows-msvc",
};

function readManifest() {
  return JSON.parse(readFileSync(path.join(packageRoot, "package.json"), "utf8"));
}

const args = process.argv.slice(2);

if (args.length === 1 && ["--version", "-V"].includes(args[0])) {
  console.log(`orchestra ${readManifest().version}`);
  process.exit(0);
}

const platform = process.platform === "android" ? "linux" : process.platform;
const key = `${platform}-${process.arch}`;
if (!PLATFORMS[key]) {
  console.error(
    `Orchestra CLI does not support ${process.platform} (${process.arch}). ` +
      `Supported: ${Object.keys(PLATFORMS).join(", ")}.`,
  );
  process.exit(1);
}

function findNativeRoot() {
  const candidates = [];
  try {
    const manifest = require.resolve(`he-ro-orchestra-cli-${key}/package.json`);
    candidates.push(path.join(path.dirname(manifest), "native"));
  } catch {
    // Not installed as a dependency: fall back to a bundled copy.
  }
  candidates.push(path.join(packageRoot, "native"));
  return candidates.find((dir) =>
    existsSync(path.join(dir, "codex-package.json")),
  );
}

const nativeRoot = findNativeRoot();
if (!nativeRoot) {
  console.error(
    `The Orchestra CLI binaries for ${key} are missing. Reinstall with: ` +
      "npm install -g he-ro-orchestra-cli@latest\n" +
      "(npm must not skip optional dependencies, e.g. --omit=optional.)",
  );
  process.exit(1);
}

const executable = path.join(
  nativeRoot,
  "bin",
  process.platform === "win32" ? "codex.exe" : "codex",
);

// Replace this process where Node can (Unix, Node 22.15+/23.11+), so signals
// and the terminal go straight to the native CLI.
if (process.platform !== "win32" && typeof process.execve === "function") {
  process.execve(executable, [executable, ...args], process.env);
}

const child = spawn(executable, args, { stdio: "inherit", env: process.env });

const forward = (signal) => {
  if (!child.killed) {
    try {
      child.kill(signal);
    } catch {
      // The child already exited.
    }
  }
};
// Ctrl+C reaches the child from the terminal itself; only keep Node from exiting.
process.on("SIGINT", () => {});
for (const signal of ["SIGTERM", "SIGHUP"]) {
  process.on(signal, () => forward(signal));
}

child.on("error", (err) => {
  console.error(`Could not start ${executable}: ${err.message}`);
  process.exit(1);
});

child.on("exit", (code, signal) => {
  if (signal) {
    process.exit(128 + (constants.signals[signal] ?? 1));
  }
  process.exit(code ?? 1);
});
