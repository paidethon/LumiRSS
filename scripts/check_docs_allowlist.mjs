import fs from "node:fs";
import path from "node:path";

const ALLOWLIST = new Set([
  "AGENTS.md",
  "README.md",
  "docs/architecture.md",
  "docs/roadmap.md",
]);

const IGNORED_DIRS = new Set([".git", "node_modules", "target", "dist", "data"]);

function walkMarkdown(dir, root) {
  const found = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (IGNORED_DIRS.has(entry.name)) continue;
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      found.push(...walkMarkdown(full, root));
    } else if (entry.name.endsWith(".md")) {
      found.push(path.relative(root, full).split(path.sep).join("/"));
    }
  }
  return found;
}

const root = process.cwd();
const unexpected = walkMarkdown(root, root).filter((rel) => !ALLOWLIST.has(rel));

if (unexpected.length > 0) {
  console.error(
    "Docs allowlist violation: unapproved Markdown files detected.\n" +
      unexpected.map((f) => `  - ${f}`).join("\n"),
  );
  process.exit(1);
}

console.log("Docs allowlist check passed.");
