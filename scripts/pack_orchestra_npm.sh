#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
native_dir="$(cd -- "${1:?Provide the assembled native package directory}" && pwd)"
output_dir="${2:-.}"

for executable in bin/codex bin/codex-code-mode-host bin/codex-exec-server codex-path/rg codex-resources/bwrap; do
  test -x "$native_dir/$executable" || {
    echo "Missing native executable: $executable" >&2
    exit 1
  }
done

staging="$(mktemp -d)"
trap 'rm -rf -- "$staging"' EXIT
cp -R "$repo_root/orchestra-npm/bin" "$staging/"
cp "$repo_root/README.md" "$repo_root/LICENSE" "$repo_root/NOTICE" "$staging/"
cp -R "$native_dir" "$staging/native"

node --input-type=module - "$repo_root/orchestra-npm/package.json" "$staging" <<'JS'
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const [sourceManifest, staging] = process.argv.slice(2);
const manifest = JSON.parse(readFileSync(sourceManifest, "utf8"));
const native = JSON.parse(readFileSync(join(staging, "native/codex-package.json"), "utf8"));

if (native.version !== manifest.version) {
  throw new Error(`Native package version ${native.version} does not match ${manifest.version}`);
}
if (native.target !== "x86_64-unknown-linux-musl" || native.variant !== "codex") {
  throw new Error("Expected the Linux x86-64 musl CLI package");
}
delete manifest.private;
writeFileSync(join(staging, "package.json"), JSON.stringify(manifest, null, 2) + "\n");
JS

mkdir -p -- "$output_dir"
npm pack "$staging" --pack-destination "$output_dir"
