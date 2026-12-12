import fs from "node:fs";

// CHANGELOG.md is the source for both bundled history and GitHub release notes.
const tag = process.argv[2];
if (!/^v\d+\.\d+\.\d+$/.test(tag ?? "")) throw new Error("Expected a vX.Y.Z tag.");
const version = tag.slice(1);
const pkg = JSON.parse(fs.readFileSync("package.json", "utf8"));
const config = JSON.parse(fs.readFileSync("src-tauri/tauri.conf.json", "utf8"));
const cargo = fs.readFileSync("src-tauri/Cargo.toml", "utf8").match(/^version = "([^"]+)"/m)?.[1];
if ([pkg.version, config.version, cargo].some(value => value !== version)) {
  throw new Error("The tag and application versions must match.");
}
const lines = fs.readFileSync("CHANGELOG.md", "utf8").split(/\r?\n/);
let active = false;
let found = false;
let fence = "";
const notes = [];
for (const line of lines) {
  const marker = line.trimStart().match(/^(`{3,}|~{3,})/)?.[1];
  if (marker) {
    if (!fence) fence = marker;
    else if (marker[0] === fence[0] && marker.length >= fence.length) fence = "";
  }
  if (!fence && line.startsWith("## ")) {
    active = line.startsWith(`## [${version}] - `);
    if (active) {
      if (found) throw new Error("Duplicate changelog version.");
      if (!/^## \[\d+\.\d+\.\d+\] - \d{4}-\d{2}-\d{2}$/.test(line)) throw new Error("Invalid changelog heading.");
      found = true;
    }
    continue;
  }
  if (active) notes.push(line);
}
if (!found || !notes.join("\n").trim()) throw new Error("Missing changelog notes for this version.");
process.stdout.write(`${notes.join("\n").trim()}\n`);
