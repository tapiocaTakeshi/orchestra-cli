#!/usr/bin/env node
// Packs the Orchestra CLI npm tarballs.
//
//   node scripts/pack_orchestra_npm.mjs platform <target> <native-dir> <out-dir>
//     The native binaries of one platform: he-ro-orchestra-cli@<version>-<platform>.
//   node scripts/pack_orchestra_npm.mjs main <out-dir>
//     The package users install: he-ro-orchestra-cli@<version>, with the launcher and
//     every platform package as an optional dependency (npm installs the one that
//     matches the machine).
//   node scripts/pack_orchestra_npm.mjs smoke <main-tgz> <platform-tgz> <target>
//     Lays both out as npm would and runs the launcher.
//
// Platform packages share the package name and differ by version suffix, so one npm
// trusted publisher covers them all (the same scheme as the upstream Codex package).

import { execFileSync } from "node:child_process";
import {
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const repoRoot = path.resolve(
  path.dirname(fileURLToPath(import.meta.url)),
  "..",
);
const manifestPath = path.join(repoRoot, "orchestra-npm", "package.json");

// Keep in sync with PLATFORMS in orchestra-npm/bin/orchestra.js.
export const PLATFORMS = {
  "x86_64-unknown-linux-musl": {
    platform: "linux-x64",
    os: "linux",
    cpu: "x64",
  },
  "aarch64-unknown-linux-musl": {
    platform: "linux-arm64",
    os: "linux",
    cpu: "arm64",
  },
  "x86_64-apple-darwin": { platform: "darwin-x64", os: "darwin", cpu: "x64" },
  "aarch64-apple-darwin": {
    platform: "darwin-arm64",
    os: "darwin",
    cpu: "arm64",
  },
  "x86_64-pc-windows-msvc": { platform: "win32-x64", os: "win32", cpu: "x64" },
};

const npm = process.platform === "win32" ? "npm.cmd" : "npm";

function fail(message) {
  console.error(message);
  process.exit(1);
}

function readManifest() {
  return JSON.parse(readFileSync(manifestPath, "utf8"));
}

function platformOf(target) {
  const entry = PLATFORMS[target];
  if (!entry) {
    fail(
      `Unknown target ${target}. Known: ${Object.keys(PLATFORMS).join(", ")}`,
    );
  }
  return entry;
}

function pack(staging, outDir) {
  mkdirSync(outDir, { recursive: true });
  const output = execFileSync(
    npm,
    ["pack", staging, "--pack-destination", path.resolve(outDir), "--json"],
    { encoding: "utf8", shell: process.platform === "win32" },
  );
  const [{ filename }] = JSON.parse(output);
  const tarball = path.join(path.resolve(outDir), filename);
  console.log(tarball);
  return tarball;
}

function packPlatform(target, nativeDir, outDir) {
  const { platform, os, cpu } = platformOf(target);
  const manifest = readManifest();
  const exe = os === "win32" ? ".exe" : "";
  for (const executable of [
    `bin/codex${exe}`,
    `bin/codex-code-mode-host${exe}`,
    `bin/codex-exec-server${exe}`,
    `codex-path/rg${exe}`,
  ]) {
    if (!existsSync(path.join(nativeDir, executable))) {
      fail(`Missing native executable: ${executable}`);
    }
  }
  const native = JSON.parse(
    readFileSync(path.join(nativeDir, "codex-package.json"), "utf8"),
  );
  if (native.version !== manifest.version) {
    fail(
      `Native package version ${native.version} does not match ${manifest.version}`,
    );
  }
  if (native.target !== target || native.variant !== "codex") {
    fail(
      `Expected the ${target} CLI package, got ${native.target} ${native.variant}`,
    );
  }

  const staging = mkdtempSync(path.join(tmpdir(), "orchestra-npm-"));
  try {
    cpSync(nativeDir, path.join(staging, "native"), { recursive: true });
    cpSync(path.join(repoRoot, "LICENSE"), path.join(staging, "LICENSE"));
    cpSync(path.join(repoRoot, "NOTICE"), path.join(staging, "NOTICE"));
    const platformManifest = {
      name: manifest.name,
      version: `${manifest.version}-${platform}`,
      description: `Native binaries of ${manifest.name} for ${platform}.`,
      license: manifest.license,
      os: [os],
      cpu: [cpu],
      files: ["native", "LICENSE", "NOTICE"],
      repository: manifest.repository,
    };
    writeFileSync(
      path.join(staging, "package.json"),
      `${JSON.stringify(platformManifest, null, 2)}\n`,
    );
    return pack(staging, outDir);
  } finally {
    rmSync(staging, { recursive: true, force: true });
  }
}

export function mainManifest(manifest) {
  const main = { ...manifest };
  delete main.private;
  main.optionalDependencies = Object.fromEntries(
    Object.values(PLATFORMS).map(({ platform }) => [
      `${manifest.name}-${platform}`,
      `npm:${manifest.name}@${manifest.version}-${platform}`,
    ]),
  );
  return main;
}

function packMain(outDir) {
  const staging = mkdtempSync(path.join(tmpdir(), "orchestra-npm-"));
  try {
    cpSync(
      path.join(repoRoot, "orchestra-npm", "bin"),
      path.join(staging, "bin"),
      {
        recursive: true,
      },
    );
    for (const file of ["README.md", "LICENSE", "NOTICE"]) {
      cpSync(path.join(repoRoot, file), path.join(staging, file));
    }
    writeFileSync(
      path.join(staging, "package.json"),
      `${JSON.stringify(mainManifest(readManifest()), null, 2)}\n`,
    );
    return pack(staging, outDir);
  } finally {
    rmSync(staging, { recursive: true, force: true });
  }
}

function extract(tarball, dest) {
  mkdirSync(dest, { recursive: true });
  // npm tarballs hold everything under package/. On Windows a relative path
  // keeps GNU tar from reading "C:" as a remote host; elsewhere use the
  // absolute path, since a relative one breaks when the temp dir is a symlink
  // (as on the macOS runners).
  const source =
    process.platform === "win32"
      ? path.relative(realpathSync(dest), realpathSync(tarball))
      : tarball;
  execFileSync("tar", ["-xzf", source, "--strip-components=1"], {
    cwd: dest,
    stdio: "inherit",
  });
}

function run(args, cwd) {
  return execFileSync(process.execPath, args, { cwd, encoding: "utf8" });
}

function smoke(mainTarball, platformTarball, target) {
  const { platform } = platformOf(target);
  const manifest = readManifest();
  const root = mkdtempSync(path.join(tmpdir(), "orchestra-smoke-"));
  try {
    const modules = path.join(root, "node_modules");
    extract(path.resolve(mainTarball), path.join(modules, manifest.name));
    extract(
      path.resolve(platformTarball),
      path.join(modules, `${manifest.name}-${platform}`),
    );
    const launcher = path.join(modules, manifest.name, "bin", "orchestra.js");

    const version = run([launcher, "--version"], root).trim();
    if (version !== `orchestra ${manifest.version}`) {
      fail(`Unexpected version output: ${version}`);
    }
    // The CLI refuses to start its background server when its package version
    // and the executable's own version disagree.
    const exe = path.join(
      modules,
      `${manifest.name}-${platform}`,
      "native",
      "bin",
      platform.startsWith("win32") ? "codex.exe" : "codex",
    );
    const binaryVersion = execFileSync(exe, ["--version"], {
      encoding: "utf8",
    }).trim();
    if (binaryVersion.split(/\s+/).pop() !== manifest.version) {
      fail(
        `The executable reports ${binaryVersion}, expected version ${manifest.version}`,
      );
    }
    for (const args of [
      ["--help"],
      ["exec", "--help"],
      ["division", "--help"],
    ]) {
      const output = run([launcher, ...args], root);
      if (!output.trim()) {
        fail(`No output from orchestra ${args.join(" ")}`);
      }
      console.log(`orchestra ${args.join(" ")}: ok`);
    }
    console.log(`Smoke test passed for ${platform}: ${version}`);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

const isMain =
  process.argv[1] &&
  path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) {
  const [command, ...rest] = process.argv.slice(2);
  switch (command) {
    case "platform":
      if (rest.length !== 3)
        fail("Usage: platform <target> <native-dir> <out-dir>");
      packPlatform(rest[0], path.resolve(rest[1]), rest[2]);
      break;
    case "main":
      if (rest.length !== 1) fail("Usage: main <out-dir>");
      packMain(rest[0]);
      break;
    case "smoke":
      if (rest.length !== 3)
        fail("Usage: smoke <main-tgz> <platform-tgz> <target>");
      smoke(rest[0], rest[1], rest[2]);
      break;
    default:
      fail("Usage: pack_orchestra_npm.mjs platform|main|smoke ...");
  }
}
