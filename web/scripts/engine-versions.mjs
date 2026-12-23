// Use the same pins as the distributed sources. Only --check contacts GitHub.
import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";

const read = (path) => readFileSync(new URL("../public/engines/" + path, import.meta.url), "utf8").trim();
const git = (...args) => execFileSync("git", args, { cwd: new URL("../", import.meta.url), encoding: "utf8" }).trim();
const hash = /^[0-9a-f]{40}$/;
const rapfi = read("rapfi/NOTICE.md");
const classic = read("classic/NOTICE.md");
const pin = (notice, repo) => notice.split("https://github.com/" + repo + "/tree/")[1]?.slice(0, 40);
const sources = {
  "dhbloo/rapfi": pin(rapfi, "dhbloo/rapfi"),
  "dhbloo/rapfi-networks": read("rapfi/networks-commit.txt"),
  "wind23/SlowRenju": pin(classic, "wind23/SlowRenju"),
  "plastovicka/Piskvork": pin(classic, "plastovicka/Piskvork"),
};
for (const [repo, revision] of Object.entries(sources)) {
  if (!hash.test(revision)) throw new Error("Invalid source revision for " + repo);
}
if (!rapfi.includes(sources["dhbloo/rapfi-networks"])) throw new Error("Rapfi model pin differs from NOTICE.md");

function checkout() {
  if (hash.test(process.env.VERCEL_GIT_COMMIT_SHA)) return process.env.VERCEL_GIT_COMMIT_SHA;
  try {
    if (!git("status", "--porcelain", "--", "../crates/engine", "../crates/wasm", "../Cargo.toml", "../Cargo.lock"))
      return git("rev-parse", "HEAD");
  } catch {
    // A source archive may not include Git metadata.
  }
  return null;
}

if (process.argv.includes("--check")) {
  for (const [repo, revision] of Object.entries(sources)) {
    const head = git("ls-remote", "https://github.com/" + repo + ".git", "HEAD").split(/\s/)[0];
    console.log(repo, revision, head === revision ? "current" : "upstream " + head);
    if (head !== revision) process.exitCode = 1;
  }
} else {
  const revisions = { "SXKA/tengen": checkout(), ...sources };
  writeFileSync(new URL("../src/engine/revisions.json", import.meta.url), JSON.stringify(revisions, null, 2) + "\n");
}
