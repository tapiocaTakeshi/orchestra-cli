#!/usr/bin/env node

import { readFileSync } from "node:fs";
import { execve } from "node:process";
import { fileURLToPath } from "node:url";

const args = process.argv.slice(2);

if (args.length === 1 && ["--version", "-V"].includes(args[0])) {
  const manifest = new URL("../package.json", import.meta.url);
  const { version } = JSON.parse(readFileSync(manifest, "utf8"));
  console.log(`orchestra ${version}`);
} else {
  const executable = fileURLToPath(
    new URL("../native/bin/codex", import.meta.url),
  );
  execve(executable, [executable, ...args], process.env);
}
