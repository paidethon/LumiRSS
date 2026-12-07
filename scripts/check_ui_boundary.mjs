import fs from "node:fs";
import path from "node:path";

const root = process.cwd();
const webSrc = path.join(root, "apps", "web", "src");

function walk(dir) {
  const entries = fs.readdirSync(dir, { withFileTypes: true });
  const files = [];
  for (const e of entries) {
    const full = path.join(dir, e.name);
    if (e.isDirectory()) {
      files.push(...walk(full));
    } else if (/\.(ts|tsx|js|jsx)$/.test(e.name)) {
      files.push(full);
    }
  }
  return files;
}

const violations = [];
for (const file of walk(webSrc)) {
  const content = fs.readFileSync(file, "utf8");
  if (content.includes("@base-ui/react")) {
    violations.push(path.relative(root, file));
  }
}

if (violations.length > 0) {
  console.error(
    "UI boundary violation: @base-ui/react may only be imported inside packages/ui.\nOffending files:\n" +
      violations.map((v) => `  - ${v}`).join("\n"),
  );
  process.exit(1);
}

console.log("UI boundary check passed.");
