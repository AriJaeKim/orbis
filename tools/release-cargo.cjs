#!/usr/bin/env node
// Release-only Cargo runner for both the native archives and Tauri.
const { spawnSync } = require("node:child_process");
const { homedir } = require("node:os");
const { resolve } = require("node:path");

const [command, ...args] = process.argv.slice(2);
if (command !== "build" || !args.includes("--release") || !args.includes("--locked")) {
  throw new Error("Expected build --release --locked");
}

// Encoded flags preserve spaces in checkout paths and override ambient RUSTFLAGS.
// Rustc uses the last matching prefix, so put more specific paths last.
const home = homedir();
const paths = [
  [home, "/home/builder"],
  [resolve(process.env.CARGO_HOME || resolve(home, ".cargo")), "/cargo"],
  [resolve(__dirname, ".."), "/orbis"],
];
const flags = paths.map(([path, stable]) => `--remap-path-prefix=${path}=${stable}`);
const result = spawnSync("cargo", ["auditable", "build", ...args], {
  stdio: "inherit",
  env: { ...process.env, CARGO_ENCODED_RUSTFLAGS: flags.join("\x1f") },
});
if (result.error) throw result.error;
process.exitCode = result.status ?? 1;
