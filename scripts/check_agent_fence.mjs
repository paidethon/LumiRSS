import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "..");

const TARGET_DIRS = [
  path.join(repoRoot, "crates", "lumi-core", "src", "agent"),
  path.join(repoRoot, "crates", "lumi-core", "src", "synthesis"),
  path.join(repoRoot, "crates", "lumi-core", "src", "plugin"),
  path.join(repoRoot, "crates", "lumi-core", "src", "mcp"),
];

const ALLOWLISTED_GATEKEEPER = path.normalize(
  path.join(repoRoot, "crates", "lumi-core", "src", "agent", "raw_access.rs"),
);

const MCP_DIR_PREFIX = path.normalize(
  path.join(repoRoot, "crates", "lumi-core", "src", "mcp") + path.sep,
);
const WASM_HOST_FILE = path.normalize(
  path.join(repoRoot, "crates", "lumi-core", "src", "plugin", "wasm_host.rs"),
);

const FORBIDDEN_PATTERNS = [
  { re: /\bUserStore\b/, why: "pass &FencedStoreView / &ScopedFencedView instead of &UserStore outside raw_access.rs" },
  { re: /\bControlStore\b/, why: "ControlStore SQLite access is forbidden inside fenced agent/synthesis/plugin/mcp modules" },
  { re: /\bopen_wal_connection\b/, why: "opening SQLite connections directly is forbidden inside fenced modules" },
  { re: /(?:\bcrate|\bsuper)\s*::\s*(?:db\b|\{[^}]*\bdb\b)/, why: "importing crate::db / super::db is restricted to agent/raw_access.rs" },
  { re: /\binclude(?:_str|_bytes)?\s*!/, why: "include! / include_str! / include_bytes! macros (with any delimiter) are forbidden in fenced modules to prevent bypassing static scan" },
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
  { re: /\btranslation_blocks\b/, why: "translation_blocks is forbidden in agent/synthesis/plugin/mcp" },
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

const ZERO_PRIVILEGE_MUTATOR_PATTERNS = [
  { re: /\bcommit_user_commands\b/, why: "direct domain event commits are forbidden in MCP and WASM sandbox modules" },
  { re: /\bcommit_agent_commands\b/, why: "direct agent event commits are forbidden in MCP and WASM sandbox modules" },
  { re: /\bset_agent_proposal_state\b/, why: "confirming/discarding proposals is forbidden in MCP and WASM sandbox modules" },
  { re: /\bdiscard_agent_proposal_cas\b/, why: "discarding proposals is forbidden in MCP and WASM sandbox modules" },
  { re: /\bconfirm_agent_proposal\b/, why: "confirming proposals is forbidden in MCP and WASM sandbox modules" },
  { re: /\bconfirm_agent_proposal_atomic\b/, why: "confirming proposals atomically is forbidden in MCP and WASM sandbox modules" },
  { re: /\bupsert_ai_egress_grant\b/, why: "granting egress permissions is forbidden in MCP and WASM sandbox modules" },
  { re: /\bdelete_ai_egress_grant\b/, why: "modifying egress permissions is forbidden in MCP and WASM sandbox modules" },
  { re: /\bupdate_fence_settings\b/, why: "modifying spoiler-fence settings is forbidden in MCP and WASM sandbox modules" },
  { re: /\bupsert_ai_provider\b/, why: "modifying AI providers is forbidden in MCP and WASM sandbox modules" },
  { re: /\bdelete_ai_provider\b/, why: "deleting AI providers is forbidden in MCP and WASM sandbox modules" },
  { re: /\bget_ai_provider\b/, why: "reading decrypted AI provider configs is forbidden in MCP and WASM host modules" },
  { re: /\blist_ai_providers\b/, why: "listing AI providers directly is forbidden in MCP and WASM host modules" },
  { re: /\bset_plugin_grants\b/, why: "granting plugin capabilities is forbidden in MCP and WASM sandbox modules" },
  { re: /\bupsert_plugin_manifest\b/, why: "installing plugin manifests is forbidden in MCP and WASM sandbox modules" },
  { re: /\bupsert_plugin_package_record\b/, why: "installing plugin packages is forbidden in MCP and WASM sandbox modules" },
  { re: /\bdisable_plugin_and_clear_grants\b/, why: "mutating plugin enable/grant state directly is forbidden in MCP and WASM host modules" },
  { re: /\badd_local_plugin_trust_root\b/, why: "mutating plugin trust roots is forbidden in MCP and WASM sandbox modules" },
  { re: /\brevoke_local_plugin_trust_root\b/, why: "revoking plugin trust roots is forbidden in MCP and WASM sandbox modules" },
  { re: /\badvance_registry_watermark\b/, why: "mutating registry watermarks is forbidden in MCP and WASM host modules" },
  { re: /\bdelete_plugin_record\b/, why: "deleting plugin records is forbidden in MCP and WASM sandbox modules" },
  { re: /\bsave_agent_turn\b/, why: "direct save_agent_turn is forbidden in MCP and WASM host modules" },
  { re: /\bupsert_daily_digest\b/, why: "direct upsert_daily_digest is forbidden in MCP and WASM host modules" },
  { re: /\bsave_topic_clusters\b/, why: "direct save_topic_clusters is forbidden in MCP and WASM host modules" },
  { re: /\bupsert_export_state_hash\b/, why: "direct upsert_export_state_hash is forbidden in MCP and WASM host modules" },
  { re: /\binsert_agent_proposal\b/, why: "direct insert_agent_proposal is forbidden; route via broker or ScopedFencedView" },
  { re: /\blist_knowledge_entities\b/, why: "unfenced list_knowledge_entities is forbidden in MCP and WASM host modules" },
  { re: /\blist_knowledge_edges\b/, why: "unfenced list_knowledge_edges is forbidden in MCP and WASM host modules" },
  { re: /\blist_synthesis_notes\b/, why: "unfenced list_synthesis_notes is forbidden in MCP and WASM host modules" },
  { re: /\blist_agent_proposals\b/, why: "unfenced list_agent_proposals is forbidden in MCP and WASM host modules" },
];

const MCP_ONLY_BANS = [
  { re: /\bFencedStoreView\b/, why: "mcp/** must accept &ScopedFencedView instead of unrestricted &FencedStoreView" },
  { re: /\bAiProviderService\b/, why: "mcp/** must route completions exclusively through ScopedFencedView" },
  { re: /\bsynthesis\s*::/, why: "mcp/** must route operations exclusively through ScopedFencedView" },
  { re: /\bappend_plugin_audit\b/, why: "mcp/** must not write plugin capability audit rows directly" },
];

/**
 * Fail-closed Rust comment stripper: preserves string literals (`"..."`, `b"..."`,
 * `r#"..."#`, `br#"..."#`) intact (so URLs like `"lumi://..."` never trigger `//`
 * comment stripping AND SQL tokens inside string literals remain visible to regexes!)
 * while replacing `//` line comments and nested block comments with spaces
 * (preserving exact line numbers and character offsets).
 */
function stripRustCommentsPreserveStrings(source, relFile) {
  const len = source.length;
  const out = source.split("");
  let i = 0;

  while (i < len) {
    const ch = source[i];
    const next = i + 1 < len ? source[i + 1] : "";

    // Line comment `//...`
    if (ch === "/" && next === "/") {
      out[i] = " ";
      out[i + 1] = " ";
      i += 2;
      while (i < len && source[i] !== "\n") {
        if (source[i] !== "\r") out[i] = " ";
        i++;
      }
      continue;
    }

    // Nested block comment `/* ... */`
    if (ch === "/" && next === "*") {
      let depth = 1;
      out[i] = " ";
      out[i + 1] = " ";
      i += 2;
      while (i < len && depth > 0) {
        if (source[i] === "/" && i + 1 < len && source[i + 1] === "*") {
          depth++;
          out[i] = " ";
          out[i + 1] = " ";
          i += 2;
        } else if (source[i] === "*" && i + 1 < len && source[i + 1] === "/") {
          depth--;
          out[i] = " ";
          out[i + 1] = " ";
          i += 2;
        } else {
          if (source[i] !== "\n" && source[i] !== "\r") out[i] = " ";
          i++;
        }
      }
      if (depth !== 0) {
        throw new Error(`${relFile}: unterminated Rust block comment (fail-closed)`);
      }
      continue;
    }

    // Raw string `r"..."`, `r#"..."#`, `br"..."`, `br#"..."#`, `cr#"..."#`
    if (
      (ch === "r" && (next === '"' || next === "#")) ||
      ((ch === "b" || ch === "c") && next === "r" && i + 2 < len && (source[i + 2] === '"' || source[i + 2] === "#"))
    ) {
      const prefixLen = ch === "r" ? 1 : 2;
      let j = i + prefixLen;
      let hashes = 0;
      while (j < len && source[j] === "#") {
        hashes++;
        j++;
      }
      if (j < len && source[j] === '"') {
        i = j + 1;
        let closed = false;
        while (i < len) {
          if (source[i] === '"') {
            let k = 0;
            while (k < hashes && i + 1 + k < len && source[i + 1 + k] === "#") {
              k++;
            }
            if (k === hashes) {
              i += 1 + hashes;
              closed = true;
              break;
            }
          }
          i++;
        }
        if (!closed) {
          throw new Error(`${relFile}: unterminated Rust raw string literal (fail-closed)`);
        }
        continue;
      }
    }

    // Normal string `"..."` or byte/c string `b"..."` / `c"..."`
    if (ch === '"' || ((ch === "b" || ch === "c") && next === '"')) {
      i += ch === '"' ? 1 : 2;
      let closed = false;
      while (i < len) {
        if (source[i] === "\\") {
          i += 2;
          continue;
        }
        if (source[i] === '"') {
          i++;
          closed = true;
          break;
        }
        i++;
      }
      if (!closed) {
        throw new Error(`${relFile}: unterminated Rust string literal (fail-closed)`);
      }
      continue;
    }

    // Char literal `'c'`, `'\''`, `'\x7f'`, `'\u{1234}'`, `b'c'` vs lifetime `'a`
    if (ch === "'" || (ch === "b" && next === "'")) {
      const startQuote = ch === "'" ? i : i + 1;
      let j = startQuote + 1;
      if (j < len && source[j] === "\\") {
        j += 2;
        if (j - 1 < len && source[j - 1] === "u" && j < len && source[j] === "{") {
          while (j < len && source[j] !== "}" && source[j] !== "\n") j++;
          if (j < len && source[j] === "}") j++;
        } else if (j - 1 < len && source[j - 1] === "x") {
          j += 2;
        }
        if (j < len && source[j] === "'") {
          i = j + 1;
          continue;
        }
      } else if (j + 1 < len && source[j] !== "'" && source[j] !== "\n" && source[j + 1] === "'") {
        i = j + 2;
        continue;
      }
      // Otherwise it is a Rust lifetime like `'a` or `'static`; advance past `'`
      i = startQuote + 1;
      continue;
    }

    i++;
  }

  return out.join("");
}

function lineNumberAt(text, offset) {
  let line = 1;
  for (let i = 0; i < offset && i < text.length; i++) {
    if (text[i] === "\n") line++;
  }
  return line;
}

function lineSnippetAt(lines, lineNum) {
  return (lines[lineNum - 1] || "").trim();
}

function collectRustFiles(dir, acc = []) {
  if (!fs.existsSync(dir)) return acc;
  const dirStat = fs.lstatSync(dir);
  if (dirStat.isSymbolicLink()) {
    throw new Error(`${dir}: symbolic link directory is forbidden inside fenced modules`);
  }
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    const st = fs.lstatSync(full);
    if (st.isSymbolicLink()) {
      throw new Error(`${full}: symbolic link is forbidden inside fenced modules`);
    }
    if (st.isDirectory()) {
      collectRustFiles(full, acc);
    } else if (st.isFile() && entry.name.endsWith(".rs")) {
      acc.push(path.normalize(full));
    }
  }
  return acc;
}

function checkForbiddenAttributesAndOutOfLineMods(cleaned, file, scannedSet, lines) {
  const errs = [];
  // 1. Scan every `# [ ... ]` / `# ! [ ... ]` balanced attribute block for any `path` redirection
  //    (catches `#[path = "..."]`, `#[cfg_attr(..., path = "...")]`, multiline attributes, etc.).
  const attrStartRe = /#\s*(?:!\s*)?\[/g;
  let m;
  while ((m = attrStartRe.exec(cleaned)) !== null) {
    const startIdx = m.index;
    let i = startIdx + m[0].length;
    let depth = 1;
    while (i < cleaned.length && depth > 0) {
      const ch = cleaned[i];
      if (ch === "[") {
        depth++;
      } else if (ch === "]") {
        depth--;
      } else if (ch === '"') {
        i++;
        while (i < cleaned.length) {
          if (cleaned[i] === "\\") {
            i += 2;
            continue;
          }
          if (cleaned[i] === '"') break;
          i++;
        }
      }
      i++;
    }
    if (depth !== 0) {
      const ln = lineNumberAt(cleaned, startIdx);
      errs.push({
        line: ln,
        why: "unterminated Rust attribute block (fail-closed)",
        snippet: lineSnippetAt(lines, ln),
      });
      break;
    }
    const attrBody = cleaned.slice(startIdx, i);
    if (/\bpath\s*=/.test(attrBody)) {
      const ln = lineNumberAt(cleaned, startIdx);
      errs.push({
        line: ln,
        why: "attribute `path = ...` module redirection (direct or cfg_attr) is forbidden in fenced modules",
        snippet: lineSnippetAt(lines, ln),
      });
    }
  }

  // 2. Verify every out-of-line `mod <ident>;` declaration resolves to a scanned file in TARGET_DIRS.
  const modDeclRe = /\bmod\s+(?:r#)?([A-Za-z_][A-Za-z0-9_]*)\s*;/g;
  const dir = path.dirname(file);
  const base = path.basename(file, ".rs");
  const searchDirs = base === "mod" ? [dir] : [dir, path.join(dir, base)];
  while ((m = modDeclRe.exec(cleaned)) !== null) {
    const modName = m[1];
    const candidates = [];
    for (const d of searchDirs) {
      candidates.push(path.normalize(path.join(d, `${modName}.rs`)));
      candidates.push(path.normalize(path.join(d, modName, "mod.rs")));
    }
    if (!candidates.some((cand) => scannedSet.has(cand))) {
      const ln = lineNumberAt(cleaned, m.index);
      errs.push({
        line: ln,
        why: `out-of-line module \`mod ${modName};\` does not resolve to a scanned file inside fenced directories`,
        snippet: lineSnippetAt(lines, ln),
      });
    }
  }
  return errs;
}

const violations = [];
const allScannedFiles = [];
for (const dir of TARGET_DIRS) {
  collectRustFiles(dir, allScannedFiles);
}
const scannedSet = new Set(allScannedFiles);

for (const file of allScannedFiles) {
  {
    if (file === ALLOWLISTED_GATEKEEPER) continue;
    const relFile = path.relative(repoRoot, file).replace(/\\/g, "/");
    const raw = fs.readFileSync(file, "utf8");
    let cleaned;
    try {
      cleaned = stripRustCommentsPreserveStrings(raw, relFile);
    } catch (err) {
      violations.push({
        file: relFile,
        line: 1,
        why: err.message,
        snippet: "<lexer error>",
      });
      continue;
    }

    const lines = cleaned.split(/\r?\n/);
    const activeRules = [...FORBIDDEN_PATTERNS];
    if (file.startsWith(MCP_DIR_PREFIX) || file === WASM_HOST_FILE) {
      activeRules.push(...ZERO_PRIVILEGE_MUTATOR_PATTERNS);
    }
    if (file.startsWith(MCP_DIR_PREFIX)) {
      activeRules.push(...MCP_ONLY_BANS);
    }

    for (const rule of activeRules) {
      const flags = rule.re.flags.includes("g") ? rule.re.flags : `${rule.re.flags}g`;
      const globalRe = new RegExp(rule.re.source, flags);
      let match;
      while ((match = globalRe.exec(cleaned)) !== null) {
        const ln = lineNumberAt(cleaned, match.index);
        violations.push({
          file: relFile,
          line: ln,
          why: rule.why,
          snippet: lineSnippetAt(lines, ln),
        });
        if (match[0].length === 0) globalRe.lastIndex++;
      }
    }

    for (const extra of checkForbiddenAttributesAndOutOfLineMods(cleaned, file, scannedSet, lines)) {
      violations.push({
        file: relFile,
        line: extra.line,
        why: extra.why,
        snippet: extra.snippet,
      });
    }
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
