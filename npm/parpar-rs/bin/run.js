#!/usr/bin/env node
// Shared launcher for all parpar-rs bin entries. Resolves the native
// binary from the platform-specific optional dependency and re-executes
// it with identical arguments, stdio and exit status.
//
// The par2create/par2verify/par2repair entry points forward to `par2`
// with the equivalent subcommand inserted as the first argument - the
// exact code path the native argv[0] dispatch maps to, but portable to
// Windows where argv[0] rewriting is unreliable.
"use strict";

const { spawnSync } = require("child_process");
const path = require("path");
const fs = require("fs");

const PLATFORM_PACKAGES = {
  "linux x64": "parpar-rs-linux-x64",
  "linux arm64": "parpar-rs-linux-arm64",
  "darwin x64": "parpar-rs-darwin-x64",
  "darwin arm64": "parpar-rs-darwin-arm64",
  "win32 x64": "parpar-rs-win32-x64",
};

function platformKey() {
  return `${process.platform} ${process.arch}`;
}

function resolveBinary(binary) {
  const pkg = PLATFORM_PACKAGES[platformKey()];
  if (!pkg) {
    throw new Error(
      `parpar-rs: unsupported platform ${platformKey()} ` +
        `(supported: ${Object.keys(PLATFORM_PACKAGES).join(", ")})`
    );
  }
  const exe = process.platform === "win32" ? `${binary}.exe` : binary;
  // resolve through node's module algorithm so flat AND nested
  // node_modules layouts both work, then step into the package's bin dir
  try {
    const pkgJson = require.resolve(`${pkg}/package.json`, {
      paths: [__dirname],
    });
    const bin = path.join(path.dirname(pkgJson), "bin", exe);
    if (fs.existsSync(bin)) return bin;
  } catch (e) {
    // fall through to the error below
  }
  throw new Error(
    `parpar-rs: platform package ${pkg} is not installed. ` +
      "Reinstall without --no-optional or check your npm version."
  );
}

function run(command, binary, subcommand) {
  let binPath;
  try {
    binPath = resolveBinary(binary);
  } catch (e) {
    console.error(e.message);
    process.exit(1);
  }
  const args = process.argv.slice(2);
  if (subcommand) args.unshift(subcommand);
  const result = spawnSync(binPath, args, {
    stdio: "inherit",
    // match unix tool semantics: die through the same signal rather than
    // reporting node-level success when the child is killed
    killSignal: "SIGTERM",
  });
  if (result.error) {
    console.error(`parpar-rs: failed to launch ${binPath}: ${result.error.message}`);
    process.exit(1);
  }
  if (result.signal) {
    // child died by signal: re-raise against ourselves so callers see
    // the signal death, not exit 0
    process.kill(process.pid, result.signal);
    return;
  }
  process.exit(result.status === null ? 1 : result.status);
}

module.exports = { run };
