import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "..");

const TARGET_DIRS = [
  path.join(repoRoot, "crates", "lumi-core", "src", "agent"),
  path.join(repoRoot, "crates", "lumi-core", "src", "synthesis"),
  path.join(repoRoot, "crates", "lumi-core", "src", "plugin"),
];

const ALLOWLISTED_GATEKEEPER = path.normalize(
  path.join(repoRoot, "crates", "lumi-core", "src", "agent", "raw_access.rs"),
);

const FORBIDDEN_PATTERNS = [
  { re: /\bUserStore\b/, why: "pass &FencedStoreView instead of &UserStore outside raw_access.rs" },
  { re: /\brusqlite\b/, why: "raw SQLite access is restricted to agent/raw_access.rs" },
  { re: /\bConnection\b/, why: "raw SQLite Connection is restricted to agent/raw_access.rs" },
  { re: /\bTransaction\b/, why: "raw SQLite Transaction is restricted to agent/raw_access.rs" },
  { re: /\.conn\b/, why: "locking UserStore connection directly bypasses FencedStoreView" },
  { re: /\bwith_connection\b/, why: "UserStore::with_connection is restricted to agent/raw_access.rs" },
  { re: /\bwith_immediate_tx\b/, why: "UserStore::with_immediate_tx is restricted to agent/raw_access.rs" },
  { re: /\bdocuments_fts\b/, why: "full-book documents_fts contaminates the spoiler fence" },
  { re: /\.search\s*\(/, why: "use FencedStoreView fenced retrieval instead of UserStore::search" },
  { re: /\.get_document\s*\(/, why: "UserStore::get_document exposes unfenced plain_text" },
  { re: /\.get_document_chapter\s*\(/, why: "UserStore::get_document_chapter exposes unfenced chapters" },
  { re: /\.snapshot\s*\(/, why: "UserStore::snapshot exposes unfenced workspace documents" },
  { re: /\bdocument_chapters\b/, why: "document_chapters table must only be queried in agent/raw_access.rs" },
  { re: /\bdocument_chapter_parts\b/, why: "document_chapter_parts table must only be queried in agent/raw_access.rs" },
  { re: /\bdocument_extracted_contents\b/, why: "document_extracted_contents must only be queried in agent/raw_access.rs" },
  { re: /\blibrary_document_meta\b/, why: "library_document_meta (including toc_json) must be gated in agent/raw_access.rs" },
  { re: /\btoc_json\b/, why: "raw toc_json leaks unread chapter/sub-chapter headings" },
  { re: /\btranslation_blocks\b/, why: "translation_blocks is forbidden in agent/synthesis/plugin" },
  { re: /\bretrieval_spans\b/, why: "retrieval_spans SQL access is exclusive to agent/raw_access.rs" },
  { re: /\bspans_fts\b/, why: "spans_fts SQL access is exclusive to agent/raw_access.rs" },
  { re: /\bchapter_anchor_refs\b/, why: "chapter_anchor_refs SQL access is exclusive to agent/raw_access.rs" },
  { re: /\bchapter_fragment_offsets\b/, why: "chapter_fragment_offsets SQL access is exclusive to agent/raw_access.rs" },
  { re: /\bannotations\b/, why: "raw annotations access must go through FencedStoreView::fenced_annotations" },
  { re: /\bvocab_cards\b/, why: "raw vocab_cards access must go through FencedStoreView::fenced_vocab_cards" },
  { re: /\bFROM\s+documents\b/i, why: "raw documents SQL query is restricted to agent/raw_access.rs" },
  { re: /\bplain_text\b/, why: "raw plain_text access is restricted to agent/raw_access.rs" },
  { re: /\bcontent_html\b/, why: "raw content_html access is restricted to agent/raw_access.rs" },
  { re: /\bquote_text\b/, why: "raw quote_text access must go through fenced helpers in agent/raw_access.rs" },
  { re: /\bnote_text\b/, why: "raw note_text access must go through fenced helpers in agent/raw_access.rs" },
  { re: /\bcontext_sentence\b/, why: "raw context_sentence access must go through fenced helpers in agent/raw_access.rs" },
];

function stripCommentsAndProductionOnly(source) {
  // Strip #[cfg(test)] tail module if placed at end of file so unit test fixtures don't trigger prod lint,
  // Wait: even better, strip line comments `//...` and block comments `/*...*/` across the ENTIRE file
  // (including tests!) so tests inside agent/synthesis/plugin ALSO respect the FencedStoreView boundary!
  return source
    .replace(/\/\*[\s\S]*?\*\//g, (match) => match.replace(/[^\n]/g, " "))
    .replace(/\/\/.*$/gm, "");
}

function collectRustFiles(dir, acc = []) {
  if (!fs.existsSync(dir)) return acc;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      collectRustFiles(full, acc);
    } else if (entry.isFile() && entry.name.endsWith(".rs")) {
      acc.push(path.normalize(full));
    }
  }
  return acc;
}

const violations = [];

for (const dir of TARGET_DIRS) {
  for (const file of collectRustFiles(dir)) {
    if (file === ALLOWLISTED_GATEKEEPER) continue;
    const raw = fs.readFileSync(file, "utf8");
    const cleaned = stripCommentsAndProductionOnly(raw);
    const lines = cleaned.split(/\r?\n/);
    lines.forEach((line, index) => {
      for (const rule of FORBIDDEN_PATTERNS) {
        if (rule.re.test(line)) {
          violations.push({
            file: path.relative(repoRoot, file).replace(/\\/g, "/"),
            line: index + 1,
            why: rule.why,
            snippet: line.trim(),
          });
        }
      }
    });
  }
}

if (violations.length > 0) {
  console.error("Agent spoiler-fence boundary violations detected:");
  for (const v of violations) {
    console.error(`  - ${v.file}:${v.line}: ${v.why}\n      ${v.snippet}`);
  }
  process.exit(1);
}

console.log("Agent spoiler-fence boundary check passed.");
