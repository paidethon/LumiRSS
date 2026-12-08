use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::{self, Metadata, OpenOptions};
use std::io::{self, Cursor, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::Utc;
use uuid::Uuid;
use zip::write::SimpleFileOptions;

use crate::agent::FencedStoreView;
use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::models::{
    CitationAnchor, CitationState, CitedStatement, DailyDigestRecord, DirectoryExportReport,
    ExportConflictKind, ExportConflictRecord, ExportTargetKind, ExportedMarkdownFile,
    KnowledgeEdge, KnowledgeGraphSnapshot, SynthesisExportBundle, SynthesisExportRequest,
};

use super::{
    citation_link, citation_uri, get_knowledge_graph, markdown_inline, sha256, url_segment,
};

const BEGIN: &str = "<!-- LUMI:MANAGED:BEGIN sha256=";
const END: &str = "<!-- LUMI:MANAGED:END -->";
const MANAGED_KEYS: &[&str] = &[
    "lumi_schema",
    "lumi_id",
    "lumi_kind",
    "lumi_content_sha256",
    "lumi_spoiler_risk",
    "lumi_coordinates",
];
const NAME_ATTEMPTS: usize = 8;

struct ManagedFile {
    id: String,
    kind: &'static str,
    path: String,
    fields: String,
    block: String,
    hash: String,
    spoiler_risk: bool,
}

impl ManagedFile {
    fn new(
        id: &str,
        kind: &'static str,
        path: String,
        body: String,
        anchors: &AnchorRefs<'_>,
        spoiler_risk: bool,
    ) -> Self {
        // Make the delimiters unambiguous even if a note contains an example of the format.
        let safe = body
            .replace("\r\n", "\n")
            .replace("<!-- LUMI:MANAGED:", "&lt;!-- LUMI:MANAGED:");
        let body = format!("{}\n", safe.trim_end_matches('\n'));
        let hash = sha256(&body);
        let mut fields = format!(
            "lumi_schema: 2\nlumi_id: {}\nlumi_kind: {kind}\nlumi_content_sha256: {hash}\nlumi_spoiler_risk: {spoiler_risk}\n",
            yaml_string(id),
        );
        if anchors.is_empty() {
            fields.push_str("lumi_coordinates: []\n");
        } else {
            fields.push_str("lumi_coordinates:\n");
            let coords: BTreeSet<_> = anchors.iter().map(|a| citation_uri(a)).collect();
            for uri in coords {
                let _ = writeln!(fields, "  - {}", yaml_string(&uri));
            }
        }
        let block = format!("{BEGIN}{hash} -->\n{body}{END}\n");
        Self {
            id: id.to_owned(),
            kind,
            path,
            fields,
            block,
            hash,
            spoiler_risk,
        }
    }

    fn content(&self) -> String {
        format!("---\n{}---\n{}", self.fields, self.block)
    }

    fn item_id(&self) -> String {
        format!("{}:{}", self.kind, self.id)
    }
}

type AnchorRefs<'a> = BTreeSet<&'a CitationAnchor>;

struct ExportContents {
    files: Vec<ManagedFile>,
    entity_count: usize,
    note_count: usize,
    digest_count: usize,
}

pub fn render_export_bundle(
    view: &FencedStoreView<'_>,
    req: &SynthesisExportRequest,
) -> LumiResult<SynthesisExportBundle> {
    let contents = render_files(view, req)?;
    Ok(SynthesisExportBundle {
        format: req.format,
        files: contents
            .files
            .into_iter()
            .map(|file| ExportedMarkdownFile {
                content: file.content(),
                rel_path: file.path,
                content_sha256: file.hash,
                spoiler_risk: file.spoiler_risk,
            })
            .collect(),
        entity_count: contents.entity_count,
        note_count: contents.note_count,
        digest_count: contents.digest_count,
        generated_at: Utc::now().timestamp_millis(),
    })
}

pub fn render_export_zip(
    view: &FencedStoreView<'_>,
    req: &SynthesisExportRequest,
) -> LumiResult<Vec<u8>> {
    let contents = render_files(view, req)?;
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .last_modified_time(zip::DateTime::default())
        .unix_permissions(0o644);
    for file in contents.files {
        zip.start_file(&file.path, options).map_err(zip_error)?;
        zip.write_all(file.content().as_bytes())?;
    }
    Ok(zip.finish().map_err(zip_error)?.into_inner())
}

fn zip_error(err: zip::result::ZipError) -> LumiError {
    LumiError::new(
        ErrorCode::StorageError,
        format!("Could not write synthesis ZIP: {err}"),
    )
}

fn render_files(
    view: &FencedStoreView<'_>,
    req: &SynthesisExportRequest,
) -> LumiResult<ExportContents> {
    let graph = get_knowledge_graph(view)?;
    let mut digests = if req.include_digests {
        view.list_daily_digests(i64::MAX as usize)?
    } else {
        Vec::new()
    };
    digests.sort_by(|a, b| {
        a.digest_date
            .cmp(&b.digest_date)
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut names = BTreeSet::new();
    let entity_paths = graph
        .entities
        .iter()
        .map(|entity| {
            Ok((
                entity.id.as_str(),
                allocate_path("entities", &entity.canonical_name, &entity.id, &mut names)?,
            ))
        })
        .collect::<LumiResult<BTreeMap<_, _>>>()?;
    let note_paths = graph
        .notes
        .iter()
        .map(|note| {
            Ok((
                note.id.as_str(),
                allocate_path("notes", &note.title, &note.id, &mut names)?,
            ))
        })
        .collect::<LumiResult<BTreeMap<_, _>>>()?;
    let digest_paths = digests
        .iter()
        .map(|digest| {
            Ok((
                digest.id.as_str(),
                allocate_path("digests", &digest.digest_date, &digest.id, &mut names)?,
            ))
        })
        .collect::<LumiResult<BTreeMap<_, _>>>()?;
    let all_anchors: AnchorRefs<'_> = graph
        .edges
        .iter()
        .flat_map(|edge| &edge.evidence)
        .chain(graph.notes.iter().flat_map(|note| &note.anchors))
        .chain(
            digests
                .iter()
                .flat_map(|digest| digest.statements.iter().flat_map(|s| &s.anchors)),
        )
        .collect();
    let verified = currently_verified(view, &all_anchors)?;
    let is_risky = |anchors: &AnchorRefs<'_>| anchors.iter().any(|a| !verified.contains(*a));

    let mut files = Vec::new();
    let entity_titles: BTreeMap<_, _> = graph
        .entities
        .iter()
        .map(|e| (e.id.as_str(), e.canonical_name.as_str()))
        .collect();
    let mut outgoing = BTreeMap::<&str, Vec<&KnowledgeEdge>>::new();
    let mut incoming = BTreeMap::<&str, Vec<&KnowledgeEdge>>::new();
    for edge in &graph.edges {
        outgoing.entry(&edge.from_entity_id).or_default().push(edge);
        incoming.entry(&edge.to_entity_id).or_default().push(edge);
    }
    let mut note_links = BTreeMap::<&str, BTreeSet<(&str, &str)>>::new();
    for note in &graph.notes {
        for id in &note.entity_ids {
            note_links
                .entry(id)
                .or_default()
                .insert((&note.id, &note.title));
        }
    }

    for entity in &graph.entities {
        let id = entity.id.as_str();
        let path = &entity_paths[id];
        let mut body = format!("# {}\n\n", markdown_inline(&entity.canonical_name));
        let _ = writeln!(body, "Kind: {}\n", entity.entity_kind.as_str());
        if !entity.aliases.is_empty() {
            let aliases = entity
                .aliases
                .iter()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .map(|s| markdown_inline(s))
                .collect::<Vec<_>>()
                .join(", ");
            let _ = writeln!(body, "Aliases: {aliases}\n");
        }
        if !entity.description.trim().is_empty() {
            let _ = writeln!(body, "{}\n", markdown_inline(&entity.description));
        }
        let mut anchors = AnchorRefs::new();
        body.push_str("## Relations\n\n");
        for edge in outgoing.get(id).into_iter().flatten() {
            let peer = edge.to_entity_id.as_str();
            let link = file_link(req.format, path, &entity_paths[peer], entity_titles[peer]);
            let _ = writeln!(body, "- {} → {link}", edge.relation.as_str());
            anchors.extend(&edge.evidence);
        }
        body.push_str("\n## Backlinks\n\n");
        for edge in incoming.get(id).into_iter().flatten() {
            let peer = edge.from_entity_id.as_str();
            let link = file_link(req.format, path, &entity_paths[peer], entity_titles[peer]);
            let _ = writeln!(body, "- {link} → {}", edge.relation.as_str());
            anchors.extend(&edge.evidence);
        }
        for &(note, title) in note_links.get(id).into_iter().flatten() {
            let _ = writeln!(
                body,
                "- {}",
                file_link(req.format, path, &note_paths[note], title)
            );
        }
        write_anchors(&mut body, &anchors);
        files.push(ManagedFile::new(
            id,
            "entity",
            path.clone(),
            body,
            &anchors,
            is_risky(&anchors),
        ));
    }

    for note in &graph.notes {
        let path = &note_paths[note.id.as_str()];
        let mut body = format!(
            "# {}\n\n{}\n\n## Relations\n\n",
            markdown_inline(&note.title),
            note.markdown.trim_end()
        );
        for id in note.entity_ids.iter().collect::<BTreeSet<_>>() {
            if let Some(peer) = entity_paths.get(id.as_str()) {
                let _ = writeln!(
                    body,
                    "- {}",
                    file_link(req.format, path, peer, entity_titles[id.as_str()])
                );
            }
        }
        let anchors: AnchorRefs<'_> = note.anchors.iter().collect();
        write_anchors(&mut body, &anchors);
        files.push(ManagedFile::new(
            &note.id,
            "note",
            path.clone(),
            body,
            &anchors,
            is_risky(&anchors) || (note.provenance.is_some() && anchors.is_empty()),
        ));
    }

    for digest in &digests {
        let path = &digest_paths[digest.id.as_str()];
        let anchors: AnchorRefs<'_> = digest.statements.iter().flat_map(|s| &s.anchors).collect();
        let mut body = digest.markdown.clone();
        if body.trim().is_empty() {
            body = format!("# {}\n", markdown_inline(&digest.title));
        }
        write_anchors(&mut body, &anchors);
        files.push(ManagedFile::new(
            &digest.id,
            "daily_digest",
            path.clone(),
            body,
            &anchors,
            is_risky(&anchors)
                || digest
                    .statements
                    .iter()
                    .any(|s| s.state != CitationState::Verified || s.anchors.is_empty()),
        ));
    }

    let index = render_index(
        req.format,
        &graph,
        &digests,
        &entity_paths,
        &note_paths,
        &digest_paths,
    );
    let index_risk = files.iter().any(|f| f.spoiler_risk);
    files.push(ManagedFile::new(
        "_index",
        "index",
        "_index.md".into(),
        index,
        &AnchorRefs::new(),
        index_risk,
    ));
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(ExportContents {
        files,
        entity_count: graph.entities.len(),
        note_count: graph.notes.len(),
        digest_count: digests.len(),
    })
}

fn currently_verified(
    view: &FencedStoreView<'_>,
    anchors: &AnchorRefs<'_>,
) -> LumiResult<BTreeSet<CitationAnchor>> {
    let mut by_document = BTreeMap::<&str, Vec<_>>::new();
    for &anchor in anchors {
        by_document
            .entry(&anchor.document_id)
            .or_default()
            .push(CitedStatement {
                text: anchor.bracket_tag(),
                anchors: vec![anchor.clone()],
                state: CitationState::Verified,
            });
    }
    let mut verified = BTreeSet::new();
    for (doc, mut statements) in by_document {
        let fence = match view.resolve_anchor(doc, None) {
            Ok(anchor) if anchor.is_enabled() => anchor,
            Ok(_) => continue,
            Err(err) if err.code() == ErrorCode::NotFound => continue,
            Err(err) => return Err(err),
        };
        view.verify_citations(&fence, true, &mut statements)?;
        verified.extend(
            statements
                .into_iter()
                .filter(|statement| statement.state == CitationState::Verified)
                .flat_map(|statement| statement.anchors),
        );
    }
    Ok(verified)
}

fn render_index(
    format: ExportTargetKind,
    graph: &KnowledgeGraphSnapshot,
    digests: &[DailyDigestRecord],
    entities: &BTreeMap<&str, String>,
    notes: &BTreeMap<&str, String>,
    digest_paths: &BTreeMap<&str, String>,
) -> String {
    const INDEX: &str = "_index.md";
    let mut body = String::from("# LumiRSS knowledge index\n\n## Entities\n\n");
    for entity in &graph.entities {
        let _ = writeln!(
            body,
            "- {}",
            file_link(
                format,
                INDEX,
                &entities[entity.id.as_str()],
                &entity.canonical_name
            )
        );
    }
    body.push_str("\n## Notes\n\n");
    for note in &graph.notes {
        let _ = writeln!(
            body,
            "- {}",
            file_link(format, INDEX, &notes[note.id.as_str()], &note.title)
        );
    }
    if !digests.is_empty() {
        body.push_str("\n## Daily digests\n\n");
        for digest in digests {
            let _ = writeln!(
                body,
                "- {}",
                file_link(
                    format,
                    INDEX,
                    &digest_paths[digest.id.as_str()],
                    &digest.title
                )
            );
        }
    }
    body.push_str("\n## Topic clusters\n\n");
    let titles: BTreeMap<_, _> = graph
        .entities
        .iter()
        .map(|e| (e.id.as_str(), e.canonical_name.as_str()))
        .collect();
    for cluster in &graph.clusters {
        let _ = writeln!(body, "### {}\n", markdown_inline(&cluster.label));
        for id in cluster.entity_ids.iter().collect::<BTreeSet<_>>() {
            if let Some(path) = entities.get(id.as_str()) {
                let _ = writeln!(
                    body,
                    "- {}",
                    file_link(format, INDEX, path, titles[id.as_str()])
                );
            }
        }
        body.push('\n');
    }
    body.push_str("\n## Knowledge graph\n\n```mermaid\ngraph LR\n");
    let mut mermaid_ids = BTreeMap::new();
    for (i, entity) in graph.entities.iter().enumerate() {
        mermaid_ids.insert(entity.id.as_str(), i);
        let label = mermaid_label(&entity.canonical_name);
        let _ = writeln!(body, "  n{i}[\"{label}\"]");
    }
    for edge in &graph.edges {
        let from = mermaid_ids[edge.from_entity_id.as_str()];
        let to = mermaid_ids[edge.to_entity_id.as_str()];
        let arrow = if edge.relation.is_symmetric() {
            "---"
        } else {
            "-->"
        };
        let _ = writeln!(body, "  n{from} {arrow} n{to}");
    }
    body.push_str("```\n");
    body
}

fn mermaid_label(value: &str) -> String {
    let text = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut label = String::new();
    for character in text.chars() {
        if matches!(character, '"' | '#' | '<' | '>' | '&' | '`' | '\\' | '%') {
            let _ = write!(label, "#{};", character as u32);
        } else if !character.is_control() {
            label.push(character);
        }
    }
    label
}

fn write_anchors(body: &mut String, anchors: &AnchorRefs<'_>) {
    if !anchors.is_empty() {
        body.push_str("\n\n## Sources\n\n");
        for anchor in anchors {
            let _ = writeln!(body, "- {}", citation_link(anchor));
        }
    }
}

fn yaml_string(value: &str) -> String {
    // A JSON double-quoted scalar is compatible with YAML. Escape Unicode line separators
    // to keep the generated scalar confined to a single physical line in either format.
    serde_json::Value::String(value.to_owned())
        .to_string()
        .replace('\u{0085}', "\\u0085")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

fn file_link(format: ExportTargetKind, from: &str, to: &str, title: &str) -> String {
    match format {
        ExportTargetKind::ObsidianVault => {
            let target = to.strip_suffix(".md").unwrap_or(to);
            format!(
                "[[{target}|{}]]",
                markdown_inline(title).replace("\\|", "&#124;")
            )
        }
        ExportTargetKind::MarkdownDir => {
            let (folder, _) = from.rsplit_once('/').unwrap_or(("", from));
            let relative = if folder.is_empty() {
                to.to_owned()
            } else if let Some(file) = to
                .strip_prefix(folder)
                .and_then(|value| value.strip_prefix('/'))
            {
                file.to_owned()
            } else {
                format!("../{to}")
            };
            let encoded = relative
                .split('/')
                .map(url_segment)
                .collect::<Vec<_>>()
                .join("/");
            format!("[{}]({encoded})", markdown_inline(title))
        }
    }
}

fn allocate_path(
    folder: &str,
    title: &str,
    id: &str,
    used: &mut BTreeSet<String>,
) -> LumiResult<String> {
    let name = sanitize_stem(title);
    let hash = sha256(id);
    for attempt in 0..NAME_ATTEMPTS {
        let path = match attempt {
            0 => format!("{folder}/{name}.md"),
            1 => format!("{folder}/{name}-{}.md", &hash[..12]),
            n => format!("{folder}/{name}-{}-{n}.md", &hash[..12]),
        };
        if used.insert(path.to_lowercase()) {
            return Ok(path);
        }
    }
    Err(LumiError::new(
        ErrorCode::Conflict,
        "Could not allocate a unique synthesis export filename",
    ))
}

fn sanitize_stem(title: &str) -> String {
    let mut name = String::new();
    for c in title.trim().chars() {
        if c.is_control()
            || matches!(
                c,
                '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '[' | ']' | '#' | '^'
            )
        {
            continue;
        }
        if name.len() + c.len_utf8() > 112 {
            break;
        }
        name.push(c);
    }
    let name = name.trim_start().trim_end_matches(['.', ' ']);
    if name.is_empty() {
        return "untitled".into();
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        });
    if reserved {
        format!("_{name}")
    } else {
        name.to_owned()
    }
}

pub fn export_to_directory(
    view: &FencedStoreView<'_>,
    root_dir: &Path,
    req: &SynthesisExportRequest,
) -> LumiResult<DirectoryExportReport> {
    let files = render_files(view, req)?.files;
    fs::create_dir_all(root_dir)?;
    let root = fs::canonicalize(root_dir)?;
    // Both formats share the same paths when exported into one directory.
    let target_id = sha256(root.to_string_lossy().as_bytes());
    let mut report = DirectoryExportReport {
        root_path: root_dir.to_string_lossy().into_owned(),
        written_files: 0,
        skipped_unchanged: 0,
        preserved_user_sections: 0,
        conflicts: Vec::new(),
    };
    for file in files {
        let path = target_path(&root, &file.path)?;
        let item_id = file.item_id();
        let existing = match read_existing(&path)? {
            Existing::Missing => {
                match write_new(&path, &file.content()) {
                    Ok(()) => {
                        report.written_files += 1;
                        view.upsert_export_state_hash(
                            &target_id, &item_id, &file.path, &file.hash, false,
                        )?;
                        continue;
                    }
                    // A file may have appeared since the initial read. Check ownership again.
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => read_existing(&path)?,
                    Err(e) => return Err(e.into()),
                }
            }
            other => other,
        };
        let Existing::Text(existing) = existing else {
            report.conflicts.push(not_owned(&file));
            continue;
        };
        let Some(front) = frontmatter(&existing) else {
            report.conflicts.push(not_owned(&file));
            continue;
        };
        if !owns_file(&front, &file) {
            report.conflicts.push(not_owned(&file));
            continue;
        }
        let baseline = view.get_export_state_hash(&target_id, &item_id)?;
        let (content, preserves) = merge_managed(&front, &file);
        if user_modified(&front, baseline.as_deref(), &file.hash) && !req.overwrite_conflicts {
            let sidecar = write_sidecar(&root, &file.path, &content)?;
            report.conflicts.push(ExportConflictRecord {
                rel_path: file.path.clone(),
                kind: ExportConflictKind::UserModified,
                sidecar_path: Some(sidecar),
            });
            if let Some(hash) = baseline
                .as_deref()
                .or_else(|| managed_block(front.rest).and_then(|block| block.hash))
            {
                view.upsert_export_state_hash(&target_id, &item_id, &file.path, hash, true)?;
            }
            continue;
        }
        if content == existing {
            report.skipped_unchanged += 1;
        } else {
            atomic_replace(&path, &content)?;
            report.written_files += 1;
        }
        report.preserved_user_sections += usize::from(preserves);
        view.upsert_export_state_hash(&target_id, &item_id, &file.path, &file.hash, false)?;
    }
    Ok(report)
}

fn not_owned(file: &ManagedFile) -> ExportConflictRecord {
    ExportConflictRecord {
        rel_path: file.path.clone(),
        kind: ExportConflictKind::NotLumiOwned,
        sidecar_path: None,
    }
}

struct Frontmatter<'a> {
    opening: &'a str,
    fields: &'a str,
    rest: &'a str,
}

fn line_value(line: &str) -> &str {
    line.trim_end_matches(['\r', '\n'])
}

fn frontmatter(content: &str) -> Option<Frontmatter<'_>> {
    let mut lines = content.split_inclusive('\n');
    let opening = lines.next()?;
    if line_value(opening).trim_start_matches('\u{feff}') != "---" {
        return None;
    }
    let mut offset = opening.len();
    for line in lines {
        if line_value(line) == "---" {
            return Some(Frontmatter {
                opening,
                fields: &content[opening.len()..offset],
                rest: &content[offset + line.len()..],
            });
        }
        offset += line.len();
    }
    None
}

fn field_pair(line: &str) -> Option<(&str, &str)> {
    if line.starts_with([' ', '\t']) {
        return None;
    }
    let (key, value) = line.split_once(':')?;
    Some((key.trim_end(), value.trim()))
}

fn read_scalar(value: &str) -> Option<String> {
    if value.starts_with('"') {
        let mut values = serde_json::Deserializer::from_str(value).into_iter::<String>();
        let decoded = values.next()?.ok()?;
        let tail = value[values.byte_offset()..].trim_start();
        if tail.is_empty() || tail.starts_with('#') {
            Some(decoded)
        } else {
            None
        }
    } else {
        let value = value
            .split_once(" #")
            .map_or(value, |(prefix, _)| prefix.trim_end());
        if let Some(quoted) = value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) {
            Some(quoted.replace("''", "'"))
        } else if value.is_empty() {
            None
        } else {
            Some(value.to_owned())
        }
    }
}

fn field(fields: &str, name: &str) -> Option<String> {
    let mut matches = fields
        .lines()
        .filter_map(field_pair)
        .filter(|(key, _)| *key == name);
    let (_, first) = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    read_scalar(first)
}

fn owns_file(front: &Frontmatter<'_>, file: &ManagedFile) -> bool {
    field(front.fields, "lumi_id").as_deref() == Some(&file.id)
        && field(front.fields, "lumi_kind").is_none_or(|kind| kind == file.kind)
}

struct ManagedBlock<'a> {
    before: &'a str,
    body: &'a str,
    after: &'a str,
    hash: Option<&'a str>,
}

fn managed_block(rest: &str) -> Option<ManagedBlock<'_>> {
    let mut offset = 0;
    let mut start = None;
    for line in rest.split_inclusive('\n') {
        let end = offset + line.len();
        let value = line_value(line);
        if let Some(hash) = value.strip_prefix(BEGIN) {
            let hash = hash
                .strip_suffix(" -->")
                .filter(|hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()));
            start = Some((offset, end, hash));
        } else if value == END {
            if let Some((before, body, hash)) = start {
                return Some(ManagedBlock {
                    before: &rest[..before],
                    body: &rest[body..offset],
                    after: &rest[end..],
                    hash,
                });
            }
        }
        offset = end;
    }
    None
}

fn user_modified(front: &Frontmatter<'_>, baseline: Option<&str>, new_hash: &str) -> bool {
    let Some(block) = managed_block(front.rest) else {
        return true;
    };
    let observed = sha256(block.body.replace("\r\n", "\n"));
    block.hash != Some(&observed)
        || field(front.fields, "lumi_content_sha256").is_some_and(|saved| saved != observed)
        || (observed != new_hash && baseline.is_some_and(|saved| saved != observed))
}

fn user_yaml(raw: &str) -> String {
    let mut result = String::new();
    let mut continuation = false;
    for line in raw.split_inclusive('\n') {
        let value = line.trim();
        if value.is_empty() || value.starts_with('#') {
            // Comments and whitespace are kept with the custom properties.
            result.push_str(line);
            continue;
        }
        if field_pair(line).is_some_and(|(key, _)| MANAGED_KEYS.contains(&key)) {
            continuation = true;
            continue;
        }
        if continuation && (line.starts_with([' ', '\t']) || value.starts_with("- ")) {
            continue;
        }
        continuation = false;
        result.push_str(line);
    }
    result
}

fn merge_managed(front: &Frontmatter<'_>, file: &ManagedFile) -> (String, bool) {
    let crlf = front.opening.ends_with("\r\n");
    let eol = if crlf { "\r\n" } else { "\n" };
    let custom = user_yaml(front.fields);
    let block = managed_block(front.rest);
    let (before, after) = block.map_or((front.rest, ""), |block| (block.before, block.after));
    let has_user_sections =
        !custom.trim().is_empty() || !before.trim().is_empty() || !after.trim().is_empty();
    let mut result = front.opening.to_owned();
    if crlf {
        result.push_str(&file.fields.replace('\n', "\r\n"));
    } else {
        result.push_str(&file.fields);
    }
    result.push_str(&custom);
    result.push_str("---");
    result.push_str(eol);
    result.push_str(before);
    if !result.ends_with('\n') {
        result.push_str(eol);
    }
    if crlf {
        result.push_str(&file.block.replace('\n', "\r\n"));
    } else {
        result.push_str(&file.block);
    }
    result.push_str(after);
    (result, has_user_sections)
}

fn path_is_link(metadata: &Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Directory junctions and other reparse points also redirect file operations.
        const REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn target_path(root: &Path, relative: &str) -> LumiResult<PathBuf> {
    if let Some((folder, _)) = relative.split_once('/') {
        let dir = root.join(folder);
        match fs::create_dir(&dir) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err.into()),
        }
        let metadata = fs::symlink_metadata(&dir)?;
        if !metadata.is_dir() || path_is_link(&metadata) {
            return Err(LumiError::new(
                ErrorCode::Conflict,
                "Export subdirectory is not a regular directory",
            ));
        }
    }
    Ok(root.join(relative))
}

enum Existing {
    Missing,
    Occupied,
    Text(String),
}

fn read_existing(path: &Path) -> io::Result<Existing> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.is_file() || path_is_link(&metadata) => Ok(Existing::Occupied),
        Ok(_) => match fs::read_to_string(path) {
            Ok(value) => Ok(Existing::Text(value)),
            Err(err) if err.kind() == io::ErrorKind::InvalidData => Ok(Existing::Occupied),
            Err(err) => Err(err),
        },
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Existing::Missing),
        Err(err) => Err(err),
    }
}

fn write_new(path: &Path, value: &str) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    let result = file
        .write_all(value.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}

fn atomic_replace(path: &Path, value: &str) -> io::Result<()> {
    let temporary = path.with_file_name(format!(".lumi-{}.tmp", Uuid::new_v4()));
    write_new(&temporary, value)?;
    for attempt in 0..4 {
        match fs::rename(&temporary, path) {
            Ok(()) => return Ok(()),
            Err(err)
                if attempt < 3
                    && matches!(
                        err.kind(),
                        io::ErrorKind::PermissionDenied
                            | io::ErrorKind::WouldBlock
                            | io::ErrorKind::AlreadyExists
                    ) =>
            {
                std::thread::sleep(Duration::from_millis(10 * (attempt + 1)));
            }
            Err(err) => {
                let _ = fs::remove_file(temporary);
                return Err(err);
            }
        }
    }
    unreachable!("last rename attempt returns its result")
}

fn write_sidecar(root: &Path, rel_path: &str, value: &str) -> LumiResult<String> {
    let base = rel_path.strip_suffix(".md").unwrap_or(rel_path);
    for attempt in 0..NAME_ATTEMPTS {
        let relative = if attempt == 0 {
            format!("{base}.lumi-new.md")
        } else {
            format!("{base}.{attempt}.lumi-new.md")
        };
        let path = target_path(root, &relative)?;
        match read_existing(&path)? {
            Existing::Text(existing) if existing == value => return Ok(relative),
            Existing::Missing => match write_new(&path, value) {
                Ok(()) => return Ok(relative),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err.into()),
            },
            _ => {}
        }
    }
    Err(LumiError::new(
        ErrorCode::Conflict,
        "Could not allocate a synthesis export sidecar",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(body: &str) -> ManagedFile {
        ManagedFile::new(
            "n-1",
            "note",
            "notes/Test.md".into(),
            body.into(),
            &AnchorRefs::new(),
            false,
        )
    }

    #[test]
    fn preserves_yaml_and_handwritten_sections_and_detects_managed_edits() {
        let original = note("Original body");
        let next = note("Updated body");
        let mut existing = format!("---\n{}tags:\n  - reading\nmy_property: |\n  Custom YAML\n---\n# Personal introduction\n{}# Personal ending\n", original.fields, original.block);
        let front = frontmatter(&existing).unwrap();
        assert!(owns_file(&front, &original));
        assert!(!user_modified(&front, Some(&original.hash), &next.hash));
        let (merged, preserved) = merge_managed(&front, &next);
        assert!(preserved);
        assert!(merged.contains("tags:\n  - reading\nmy_property: |\n  Custom YAML\n"));
        assert!(merged.contains("# Personal introduction\n"));
        assert!(merged.ends_with("# Personal ending\n"));
        assert!(merged.contains("Updated body"));
        let front = frontmatter(&merged).unwrap();
        assert_eq!(merge_managed(&front, &next).0, merged);
        existing = existing.replace("Original body", "My edit inside the managed block");
        assert!(user_modified(
            &frontmatter(&existing).unwrap(),
            Some(&original.hash),
            &next.hash
        ));
        assert!(!owns_file(
            &frontmatter("---\nauthor: nobody\n---\n").unwrap(),
            &original
        ));
    }

    #[test]
    fn crlf_and_spoofed_delimiters_do_not_confuse_the_managed_hash() {
        let file = note("Quote:\n<!-- LUMI:MANAGED:END -->\nMore prose");
        let existing = file.content().replace('\n', "\r\n");
        let front = frontmatter(&existing).unwrap();
        assert!(!user_modified(&front, Some(&file.hash), &file.hash));
        assert_eq!(merge_managed(&front, &file).0, existing);
    }

    #[test]
    fn filenames_avoid_windows_devices_traversal_and_case_insensitive_collisions() {
        for (title, expected) in [
            ("..", "untitled"),
            (" NUL. ", "_NUL"),
            ("COM9.txt", "_COM9.txt"),
            ("a:b|c*?", "abc"),
            ("Lpt1.foo", "_Lpt1.foo"),
        ] {
            assert_eq!(sanitize_stem(title), expected);
        }
        let mut used = BTreeSet::new();
        let a = allocate_path("notes", "Example", "a", &mut used).unwrap();
        let b = allocate_path("notes", "example", "b", &mut used).unwrap();
        assert_ne!(a.to_lowercase(), b.to_lowercase());
        assert_eq!(
            file_link(
                ExportTargetKind::MarkdownDir,
                "notes/a.md",
                "entities/Two Words.md",
                "Two Words"
            ),
            "[Two Words](../entities/Two%20Words.md)"
        );
        assert_eq!(
            file_link(
                ExportTargetKind::ObsidianVault,
                "_index.md",
                "entities/Two Words.md",
                "Two Words"
            ),
            "[[entities/Two Words|Two Words]]"
        );
    }
}
