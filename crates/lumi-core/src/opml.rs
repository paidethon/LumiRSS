//! OPML 2.0 import planning and escaped export.
//!
//! Outline elements are read from both `Event::Empty` (`<outline .../>`) and
//! `Event::Start` / `Event::End` pairs. Quick-xml does not expand custom DTD entities.

use std::collections::{BTreeMap, HashMap, HashSet};

use quick_xml::escape::escape;
use quick_xml::events::{BytesDecl, BytesEnd, BytesStart, BytesText, Event};
use quick_xml::Reader;
use quick_xml::Writer;

use crate::error::{ErrorCode, LumiError, LumiResult};
use crate::feed::{deterministic_source_id, deterministic_subscription_id, normalize_feed_url};
use crate::models::{
    DomainCommand, OpmlExportResponse, Source, SourceKind, Subscription, ViewMode,
    WorkspaceSnapshot,
};
use crate::readability::sanitize_link_url;

pub const MAX_OPML_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_OPML_OUTLINES: usize = 5_000;
pub const MAX_OPML_DEPTH: usize = 16;

const MAX_OPML_ERRORS: usize = 20;

#[derive(Debug, Clone)]
pub struct OpmlOutlineFeed {
    pub title: String,
    pub feed_url: String,
    pub normalized_feed_url: String,
    pub site_url: Option<String>,
    pub folder: String,
    pub kind: SourceKind,
}

#[derive(Debug, Clone)]
pub struct ParsedOpmlDocument {
    pub title: Option<String>,
    pub feeds: Vec<OpmlOutlineFeed>,
    pub skipped_invalid: usize,
    pub errors: Vec<String>,
}

struct OutlineFrame {
    is_folder: bool,
}

struct OpmlState {
    title: Option<String>,
    feeds: Vec<OpmlOutlineFeed>,
    skipped_invalid: usize,
    errors: Vec<String>,
    seen: HashSet<String>,
    folders: Vec<String>,
    frames: Vec<OutlineFrame>,
    in_head: bool,
    outline_count: usize,
    default_folder: String,
}

pub fn parse_opml(raw_xml: &str, default_folder: &str) -> LumiResult<ParsedOpmlDocument> {
    if raw_xml.len() > MAX_OPML_BYTES {
        return Err(validation_failed("OPML document exceeds size limit"));
    }
    let default_name = {
        let trimmed = default_folder.trim();
        if trimmed.is_empty() {
            "默认分组".to_string()
        } else {
            trimmed.to_string()
        }
    };
    let mut reader = Reader::from_str(raw_xml);
    reader.config_mut().trim_text(false);
    reader.config_mut().expand_empty_elements = false;
    reader.config_mut().check_end_names = true;
    let mut buf = Vec::new();
    let mut state = OpmlState {
        title: None,
        feeds: Vec::new(),
        skipped_invalid: 0,
        errors: Vec::new(),
        seen: HashSet::new(),
        folders: Vec::new(),
        frames: Vec::new(),
        in_head: false,
        outline_count: 0,
        default_folder: default_name,
    };
    loop {
        let mut owned: Option<OwnedTag> = None;
        let mut ended: Option<String> = None;
        match next_event(&mut reader, &mut buf)? {
            Event::Start(element) => owned = Some(owned_tag(&element, false)?),
            Event::Empty(element) => owned = Some(owned_tag(&element, true)?),
            Event::End(element) => {
                ended = Some(qname_local(element.name().as_ref()));
            }
            Event::Eof => break,
            _ => {}
        }
        if let Some(local) = ended {
            state.handle_end(&local);
        }
        if let Some(tag) = owned {
            state.dispatch(&mut reader, &mut buf, &tag.local, &tag.attrs, tag.empty)?;
        }
    }
    Ok(ParsedOpmlDocument {
        title: state.title,
        feeds: state.feeds,
        skipped_invalid: state.skipped_invalid,
        errors: state.errors,
    })
}

pub fn plan_opml_import_commands(
    parsed: &ParsedOpmlDocument,
    snapshot: &WorkspaceSnapshot,
) -> (Vec<DomainCommand>, usize, usize) {
    let mut by_norm: HashMap<String, String> = HashMap::new();
    for source in &snapshot.sources {
        let Some(feed_url) = source.feed_url.as_deref() else {
            continue;
        };
        let Ok(normalized) = normalize_feed_url(feed_url) else {
            continue;
        };
        by_norm
            .entry(normalized)
            .or_insert_with(|| source.id.clone());
    }
    let source_ids: HashSet<&str> = snapshot
        .sources
        .iter()
        .map(|source| source.id.as_str())
        .collect();
    let subscribed: HashSet<&str> = snapshot
        .subscriptions
        .iter()
        .map(|sub| sub.source_id.as_str())
        .collect();
    let mut next_sort = snapshot
        .subscriptions
        .iter()
        .map(|sub| sub.sort_order)
        .max()
        .unwrap_or(-1)
        .saturating_add(1);
    let mut commands = Vec::new();
    let mut imported_sources = 0usize;
    let mut skipped_existing = 0usize;
    let mut planned = HashSet::new();

    for feed in &parsed.feeds {
        if !planned.insert(feed.normalized_feed_url.clone()) {
            continue;
        }
        let det_id = deterministic_source_id(&feed.normalized_feed_url);
        let existing = by_norm.get(&feed.normalized_feed_url).cloned().or_else(|| {
            if source_ids.contains(det_id.as_str()) {
                Some(det_id.clone())
            } else {
                None
            }
        });
        let already = existing
            .as_ref()
            .is_some_and(|id| subscribed.contains(id.as_str()))
            || subscribed.contains(det_id.as_str());
        if already {
            skipped_existing += 1;
            continue;
        }
        let source_id = existing.clone().unwrap_or_else(|| det_id.clone());
        if existing.is_none() {
            let title = if feed.title.trim().is_empty() {
                feed.normalized_feed_url.clone()
            } else {
                feed.title.clone()
            };
            commands.push(DomainCommand::UpsertSource {
                id: source_id.clone(),
                kind: feed.kind,
                title,
                site_url: feed.site_url.clone(),
                feed_url: Some(feed.normalized_feed_url.clone()),
            });
            imported_sources += 1;
        }
        commands.push(DomainCommand::UpsertSubscription {
            id: deterministic_subscription_id(&source_id),
            source_id,
            folder: feed.folder.clone(),
            title_override: None,
            view_mode: ViewMode::Article,
            is_muted: false,
            is_paused: false,
            sort_order: next_sort,
        });
        next_sort = next_sort.saturating_add(1);
    }
    (commands, imported_sources, skipped_existing)
}

pub fn export_opml(
    snapshot: &WorkspaceSnapshot,
    doc_title: &str,
) -> LumiResult<OpmlExportResponse> {
    let sources: HashMap<&str, &Source> = snapshot
        .sources
        .iter()
        .map(|source| (source.id.as_str(), source))
        .collect();
    let mut groups: BTreeMap<String, Vec<&Subscription>> = BTreeMap::new();
    for sub in &snapshot.subscriptions {
        if source_feed(sub, &sources).is_none() {
            continue;
        }
        groups.entry(sub.folder.clone()).or_default().push(sub);
    }
    for subs in groups.values_mut() {
        subs.sort_by(|left, right| {
            left.sort_order
                .cmp(&right.sort_order)
                .then_with(|| left.id.cmp(&right.id))
        });
    }

    let mut writer = Writer::new(Vec::new());
    write_event(
        &mut writer,
        Event::Decl(BytesDecl::new("1.0", Some("UTF-8"), None)),
    )?;
    let mut opml = BytesStart::new("opml");
    opml.push_attribute(("version", "2.0"));
    write_event(&mut writer, Event::Start(opml))?;
    write_event(&mut writer, Event::Start(BytesStart::new("head")))?;
    write_event(&mut writer, Event::Start(BytesStart::new("title")))?;
    write_event(
        &mut writer,
        Event::Text(BytesText::from_escaped(escape(doc_title))),
    )?;
    write_event(&mut writer, Event::End(BytesEnd::new("title")))?;
    write_event(&mut writer, Event::End(BytesEnd::new("head")))?;
    write_event(&mut writer, Event::Start(BytesStart::new("body")))?;

    let mut subscription_count = 0usize;
    for (folder, subs) in &groups {
        let mut folder_tag = BytesStart::new("outline");
        folder_tag.push_attribute(("text", folder.as_str()));
        write_event(&mut writer, Event::Start(folder_tag))?;
        for sub in subs {
            let Some(source) = sources.get(sub.source_id.as_str()).copied() else {
                continue;
            };
            let Some(feed_url) = source_feed(sub, &sources) else {
                continue;
            };
            let title = subscription_title(sub, source);
            let mut outline = BytesStart::new("outline");
            outline.push_attribute(("type", "rss"));
            outline.push_attribute(("text", title.as_str()));
            outline.push_attribute(("title", title.as_str()));
            outline.push_attribute(("xmlUrl", feed_url));
            if let Some(site) = source
                .site_url
                .as_deref()
                .map(str::trim)
                .filter(|site| !site.is_empty())
            {
                outline.push_attribute(("htmlUrl", site));
            }
            write_event(&mut writer, Event::Empty(outline))?;
            subscription_count += 1;
        }
        write_event(&mut writer, Event::End(BytesEnd::new("outline")))?;
    }
    write_event(&mut writer, Event::End(BytesEnd::new("body")))?;
    write_event(&mut writer, Event::End(BytesEnd::new("opml")))?;
    let bytes = writer.into_inner();
    let opml_xml = String::from_utf8(bytes).map_err(|err| {
        LumiError::new(
            ErrorCode::Internal,
            format!("OPML export was not UTF-8: {err}"),
        )
    })?;
    Ok(OpmlExportResponse {
        filename: "lumirss-subscriptions.opml".to_string(),
        opml_xml,
        subscription_count,
    })
}

impl OpmlState {
    fn handle_end(&mut self, local: &str) {
        match local {
            "head" => self.in_head = false,
            "outline" => {
                if let Some(frame) = self.frames.pop() {
                    if frame.is_folder {
                        self.folders.pop();
                    }
                }
            }
            _ => {}
        }
    }

    fn dispatch(
        &mut self,
        reader: &mut Reader<&[u8]>,
        buf: &mut Vec<u8>,
        local: &str,
        attrs: &[(String, String)],
        empty: bool,
    ) -> LumiResult<()> {
        match local {
            "head" => {
                if !empty {
                    self.in_head = true;
                }
                Ok(())
            }
            "title" if self.in_head && self.title.is_none() => {
                if empty {
                    return Ok(());
                }
                let text = consume_text(reader, buf)?;
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    self.title = Some(trimmed.to_string());
                }
                Ok(())
            }
            "outline" => self.read_outline(attrs, empty),
            "opml" | "body" | "title" => Ok(()),
            _ if empty => Ok(()),
            _ => skip_element(reader, buf),
        }
    }

    fn read_outline(&mut self, attrs: &[(String, String)], empty: bool) -> LumiResult<()> {
        self.outline_count += 1;
        if self.outline_count > MAX_OPML_OUTLINES {
            return Err(validation_failed("OPML outline limit exceeded"));
        }
        if self.frames.len() >= MAX_OPML_DEPTH {
            return Err(validation_failed("OPML outline depth limit exceeded"));
        }
        let xml_url = attr_value(attrs, "xmlurl")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(xml_url) = xml_url {
            self.push_feed(attrs, xml_url);
            if !empty {
                self.frames.push(OutlineFrame { is_folder: false });
            }
            return Ok(());
        }
        if empty {
            return Ok(());
        }
        let label = attr_value(attrs, "text")
            .or_else(|| attr_value(attrs, "title"))
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("未命名分组");
        self.folders.push(label.to_string());
        self.frames.push(OutlineFrame { is_folder: true });
        Ok(())
    }

    fn push_feed(&mut self, attrs: &[(String, String)], xml_url: &str) {
        match normalize_feed_url(xml_url) {
            Ok(normalized) => {
                if !self.seen.insert(normalized.clone()) {
                    return;
                }
                let title = attr_value(attrs, "title")
                    .or_else(|| attr_value(attrs, "text"))
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .unwrap_or(normalized.as_str())
                    .to_string();
                let site_url =
                    attr_value(attrs, "htmlurl").and_then(|url| sanitize_link_url(url, None));
                self.feeds.push(OpmlOutlineFeed {
                    title,
                    feed_url: xml_url.to_string(),
                    normalized_feed_url: normalized,
                    site_url,
                    folder: self.folder_path(),
                    kind: kind_from_type(attr_value(attrs, "type")),
                });
            }
            Err(err) => {
                self.skipped_invalid += 1;
                if self.errors.len() < MAX_OPML_ERRORS {
                    self.errors.push(format!("{xml_url}: {err}"));
                }
            }
        }
    }

    fn folder_path(&self) -> String {
        if self.folders.is_empty() {
            self.default_folder.clone()
        } else {
            self.folders.join(" / ")
        }
    }
}

fn kind_from_type(raw: Option<&str>) -> SourceKind {
    let value = raw.unwrap_or("").to_ascii_lowercase();
    if value.contains("atom") {
        SourceKind::Atom
    } else if value.contains("json") {
        SourceKind::JsonFeed
    } else {
        SourceKind::Rss
    }
}

fn source_feed<'a>(sub: &Subscription, sources: &HashMap<&str, &'a Source>) -> Option<&'a str> {
    let source = sources.get(sub.source_id.as_str()).copied()?;
    let trimmed = source.feed_url.as_deref()?.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn subscription_title(sub: &Subscription, source: &Source) -> String {
    if let Some(title) = sub.title_override.as_deref() {
        let title = title.trim();
        if !title.is_empty() {
            return title.to_string();
        }
    }
    let title = source.title.trim();
    if title.is_empty() {
        source.feed_url.as_deref().unwrap_or("").trim().to_string()
    } else {
        title.to_string()
    }
}

fn write_event(writer: &mut Writer<Vec<u8>>, event: Event<'_>) -> LumiResult<()> {
    writer
        .write_event(event)
        .map_err(|err| LumiError::new(ErrorCode::Internal, format!("OPML export failed: {err}")))
}

fn validation_failed(message: impl Into<String>) -> LumiError {
    LumiError::new(ErrorCode::ValidationFailed, message)
}

fn parse_failed(message: impl Into<String>) -> LumiError {
    LumiError::new(ErrorCode::ParseFailed, message)
}

struct OwnedTag {
    local: String,
    attrs: Vec<(String, String)>,
    empty: bool,
}

fn owned_tag(element: &BytesStart<'_>, empty: bool) -> LumiResult<OwnedTag> {
    Ok(OwnedTag {
        local: bytes_local(element.local_name().as_ref()),
        attrs: collect_attrs(element)?,
        empty,
    })
}

fn bytes_local(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).to_ascii_lowercase()
}

fn qname_local(name: &[u8]) -> String {
    let start = name
        .iter()
        .position(|byte| *byte == b':')
        .map_or(0, |index| index + 1);
    bytes_local(&name[start..])
}

fn collect_attrs(element: &BytesStart<'_>) -> LumiResult<Vec<(String, String)>> {
    let mut attrs = Vec::new();
    for attr in element.attributes() {
        let attr = attr.map_err(|err| parse_failed(format!("Invalid XML attribute: {err}")))?;
        let key = String::from_utf8_lossy(attr.key.as_ref()).to_ascii_lowercase();
        let value = attr
            .unescape_value()
            .map_err(|err| parse_failed(format!("Invalid XML attribute value: {err}")))?
            .into_owned();
        attrs.push((key, value));
    }
    Ok(attrs)
}

fn attr_value<'a>(attrs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

fn next_event<'a>(reader: &mut Reader<&[u8]>, buf: &'a mut Vec<u8>) -> LumiResult<Event<'a>> {
    buf.clear();
    reader
        .read_event_into(buf)
        .map_err(|err| parse_failed(format!("XML parse error: {err}")))
}

fn consume_text(reader: &mut Reader<&[u8]>, buf: &mut Vec<u8>) -> LumiResult<String> {
    let mut out = String::new();
    let mut depth = 1usize;
    loop {
        match next_event(reader, buf)? {
            Event::Start(_) => depth += 1,
            Event::End(_) => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    break;
                }
            }
            Event::Text(text) => match text.unescape() {
                Ok(value) => out.push_str(&value),
                Err(_) => out.push_str(&String::from_utf8_lossy(text.as_ref())),
            },
            Event::CData(data) => out.push_str(&String::from_utf8_lossy(&data)),
            Event::Eof => return Err(parse_failed("Truncated XML element")),
            _ => {}
        }
    }
    Ok(out)
}

fn skip_element(reader: &mut Reader<&[u8]>, buf: &mut Vec<u8>) -> LumiResult<()> {
    let mut depth = 1usize;
    loop {
        match next_event(reader, buf)? {
            Event::Start(_) => depth += 1,
            Event::End(_) => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Ok(());
                }
            }
            Event::Eof => return Err(parse_failed("Truncated XML element")),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::error::ErrorCode;
    use crate::models::{
        DomainCommand, Source, SourceFetchStatus, SourceKind, Subscription, ViewMode,
        WorkspaceSnapshot,
    };

    use super::*;

    fn empty_snapshot() -> WorkspaceSnapshot {
        WorkspaceSnapshot {
            head_seq: 0,
            sources: Vec::new(),
            subscriptions: Vec::new(),
            documents: Vec::new(),
            annotations: Vec::new(),
            capture_rules: None,
            filter_rules: None,
            vocab_cards: None,
            library_metas: None,
            knowledge_entities: None,
            knowledge_edges: None,
            synthesis_notes: None,
        }
    }

    fn sample_source(id: &str, title: &str, feed_url: &str, site_url: Option<&str>) -> Source {
        Source {
            id: id.to_string(),
            kind: SourceKind::Rss,
            title: title.to_string(),
            site_url: site_url.map(str::to_string),
            feed_url: Some(feed_url.to_string()),
            etag: None,
            last_modified: None,
            backoff_until: None,
            fetch_status: None::<SourceFetchStatus>,
            created_at: 0,
            updated_at: 0,
        }
    }

    fn sample_sub(id: &str, source_id: &str, folder: &str, sort_order: i32) -> Subscription {
        Subscription {
            id: id.to_string(),
            source_id: source_id.to_string(),
            folder: folder.to_string(),
            title_override: None,
            view_mode: ViewMode::Article,
            is_muted: false,
            is_paused: false,
            sort_order,
            created_at: 0,
            updated_at: 0,
        }
    }

    fn snapshot_from_commands(commands: &[DomainCommand]) -> WorkspaceSnapshot {
        let mut snapshot = empty_snapshot();
        for command in commands {
            match command {
                DomainCommand::UpsertSource {
                    id,
                    kind,
                    title,
                    site_url,
                    feed_url,
                } => snapshot.sources.push(Source {
                    id: id.clone(),
                    kind: *kind,
                    title: title.clone(),
                    site_url: site_url.clone(),
                    feed_url: feed_url.clone(),
                    etag: None,
                    last_modified: None,
                    backoff_until: None,
                    fetch_status: None,
                    created_at: 0,
                    updated_at: 0,
                }),
                DomainCommand::UpsertSubscription {
                    id,
                    source_id,
                    folder,
                    title_override,
                    view_mode,
                    is_muted,
                    is_paused,
                    sort_order,
                } => snapshot.subscriptions.push(Subscription {
                    id: id.clone(),
                    source_id: source_id.clone(),
                    folder: folder.clone(),
                    title_override: title_override.clone(),
                    view_mode: *view_mode,
                    is_muted: *is_muted,
                    is_paused: *is_paused,
                    sort_order: *sort_order,
                    created_at: 0,
                    updated_at: 0,
                }),
                _ => {}
            }
        }
        snapshot
    }

    #[test]
    fn parses_nested_flat_self_closing_and_open_outlines() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <opml version="2.0">
          <head><title>My OPML</title></head>
          <body>
            <outline text="Tech">
              <outline text="Rust" title="Rust Lang">
                <outline type="rss" text="Blog text" title="Blog &amp; Title" xmlUrl="https://Example.COM/rss" htmlUrl="https://example.com"/>
              </outline>
            </outline>
            <outline type="atom" text="Flat" xmlUrl="https://flat.example/feed.xml"></outline>
            <outline type="rss" text="Self" title="Self Closing" xmlUrl="https://self.example/feed" />
            <outline type="json" text="JSON" xmlUrl="https://json.example/feed.json"/>
            <outline text="Bad JS" xmlUrl="javascript:alert(1)"/>
            <outline text="Bad File" xmlUrl="file:///tmp/x.xml"/>
            <outline text="Dup" xmlUrl="https://example.com/rss"/>
          </body>
        </opml>"#;
        let parsed = parse_opml(xml, "  Inbox  ").unwrap();
        assert_eq!(parsed.title.as_deref(), Some("My OPML"));
        assert_eq!(parsed.skipped_invalid, 2);
        assert_eq!(parsed.errors.len(), 2);
        assert!(parsed.errors.iter().any(|err| err.contains("javascript:")));
        assert!(parsed.errors.iter().any(|err| err.contains("file:")));
        assert_eq!(parsed.feeds.len(), 4);
        assert_eq!(parsed.feeds[0].title, "Blog & Title");
        assert_eq!(parsed.feeds[0].folder, "Tech / Rust");
        assert_eq!(parsed.feeds[0].kind, SourceKind::Rss);
        assert_eq!(
            parsed.feeds[0].normalized_feed_url,
            "https://example.com/rss"
        );
        assert_eq!(
            parsed.feeds[0].site_url.as_deref(),
            Some("https://example.com/")
        );
        assert_eq!(parsed.feeds[1].title, "Flat");
        assert_eq!(parsed.feeds[1].folder, "Inbox");
        assert_eq!(parsed.feeds[1].kind, SourceKind::Atom);
        assert_eq!(parsed.feeds[2].title, "Self Closing");
        assert_eq!(parsed.feeds[2].folder, "Inbox");
        assert_eq!(parsed.feeds[3].kind, SourceKind::JsonFeed);
        assert!(parsed
            .feeds
            .iter()
            .all(|feed| !feed.feed_url.starts_with("javascript:")));
        assert!(parsed
            .feeds
            .iter()
            .all(|feed| !feed.feed_url.starts_with("file:")));

        let blank = parse_opml(
            r#"<opml><body><outline text="Only" xmlUrl="https://only.example/a"/></body></opml>"#,
            "   ",
        )
        .unwrap();
        assert_eq!(blank.feeds[0].folder, "默认分组");
    }

    #[test]
    fn plans_new_sources_repairs_missing_subscriptions_and_skips_existing() {
        let xml = r#"<opml><body>
            <outline text="One" title="One" xmlUrl="https://one.example/rss" htmlUrl="https://one.example"/>
            <outline text="Two" xmlUrl="https://two.example/rss"/>
        </body></opml>"#;
        let parsed = parse_opml(xml, "Inbox").unwrap();
        let (commands, imported, skipped) = plan_opml_import_commands(&parsed, &empty_snapshot());
        assert_eq!(imported, 2);
        assert_eq!(skipped, 0);
        assert_eq!(commands.len(), 4);
        let source_id = deterministic_source_id(&parsed.feeds[0].normalized_feed_url);
        match &commands[0] {
            DomainCommand::UpsertSource {
                id,
                kind,
                feed_url,
                title,
                ..
            } => {
                assert_eq!(id, &source_id);
                assert_eq!(*kind, SourceKind::Rss);
                assert_eq!(title, "One");
                assert_eq!(
                    feed_url.as_deref(),
                    Some(parsed.feeds[0].normalized_feed_url.as_str())
                );
            }
            other => panic!("expected source, got {other:?}"),
        }
        match &commands[1] {
            DomainCommand::UpsertSubscription {
                id,
                source_id: sid,
                folder,
                view_mode,
                sort_order,
                is_muted,
                is_paused,
                title_override,
            } => {
                assert_eq!(sid, &source_id);
                assert_eq!(id, &deterministic_subscription_id(&source_id));
                assert_eq!(folder, "Inbox");
                assert_eq!(*view_mode, ViewMode::Article);
                assert_eq!(*sort_order, 0);
                assert!(!*is_muted && !*is_paused && title_override.is_none());
            }
            other => panic!("expected subscription, got {other:?}"),
        }
        match &commands[3] {
            DomainCommand::UpsertSubscription { sort_order, .. } => assert_eq!(*sort_order, 1),
            other => panic!("expected subscription, got {other:?}"),
        }

        let norm = parsed.feeds[0].normalized_feed_url.clone();
        let mut source_only = empty_snapshot();
        source_only
            .sources
            .push(sample_source(&source_id, "One", &norm, None));
        let (repair, imported, skipped) = plan_opml_import_commands(&parsed, &source_only);
        assert_eq!(imported, 1);
        assert_eq!(skipped, 0);
        let repairs_existing = repair.iter().any(|cmd| match cmd {
            DomainCommand::UpsertSubscription { source_id: sid, .. } => sid == &source_id,
            _ => false,
        });
        let recreates_existing = repair.iter().any(|cmd| match cmd {
            DomainCommand::UpsertSource { id, .. } => id == &source_id,
            _ => false,
        });
        assert!(repairs_existing);
        assert!(!recreates_existing);

        source_only
            .subscriptions
            .push(sample_sub("sub_existing", &source_id, "Inbox", 5));
        let (skipped_cmds, imported, skipped) = plan_opml_import_commands(&parsed, &source_only);
        assert_eq!(imported, 1);
        assert_eq!(skipped, 1);
        assert!(skipped_cmds.iter().all(|cmd| !matches!(
            cmd,
            DomainCommand::UpsertSubscription { source_id: sid, .. } if sid == &source_id
        )));
        match skipped_cmds.last() {
            Some(DomainCommand::UpsertSubscription { sort_order, .. }) => {
                assert_eq!(*sort_order, 6);
            }
            other => panic!("expected appended subscription, got {other:?}"),
        }
    }

    #[test]
    fn export_roundtrip_escapes_and_second_plan_is_idempotent() {
        let xml = r#"<opml><body>
            <outline text="Tech">
              <outline type="rss" text="ignored" title="Tom &amp; &quot;Jerry&quot;" xmlUrl="https://example.com/feed?a=1&amp;b=2" htmlUrl="https://example.com"/>
            </outline>
            <outline text="Second &amp; Feed" xmlUrl="https://second.example/rss"/>
        </body></opml>"#;
        let parsed = parse_opml(xml, "Inbox").unwrap();
        assert_eq!(parsed.feeds[0].title, "Tom & \"Jerry\"");
        assert_eq!(
            parsed.feeds[0].normalized_feed_url,
            "https://example.com/feed?a=1&b=2"
        );
        let (commands, imported, skipped) = plan_opml_import_commands(&parsed, &empty_snapshot());
        assert_eq!((imported, skipped), (2, 0));
        let snapshot = snapshot_from_commands(&commands);
        let exported = export_opml(&snapshot, "Tom's \"List\" & Co <tag>").unwrap();
        assert_eq!(exported.filename, "lumirss-subscriptions.opml");
        assert_eq!(exported.subscription_count, 2);
        assert!(exported
            .opml_xml
            .contains("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
        assert!(exported.opml_xml.contains("<opml version=\"2.0\">"));
        assert!(exported.opml_xml.contains("&amp;"));
        assert!(exported.opml_xml.contains("&quot;"));
        assert!(exported.opml_xml.contains("&apos;"));
        assert!(exported.opml_xml.contains("&lt;"));
        assert!(exported.opml_xml.contains("&gt;"));
        assert!(!exported.opml_xml.contains("a=1&b=2"));
        assert!(exported.opml_xml.contains("a=1&amp;b=2"));

        let reparsed = parse_opml(&exported.opml_xml, "Inbox").unwrap();
        assert_eq!(reparsed.skipped_invalid, 0);
        assert_eq!(reparsed.feeds.len(), 2);
        assert!(reparsed
            .feeds
            .iter()
            .any(|feed| feed.title == "Tom & \"Jerry\""));
        assert!(reparsed
            .feeds
            .iter()
            .any(|feed| feed.normalized_feed_url == "https://example.com/feed?a=1&b=2"));
        let (_again, imported2, skipped2) = plan_opml_import_commands(&reparsed, &snapshot);
        assert_eq!(imported2, 0);
        assert_eq!(skipped2, 2);
    }

    #[test]
    fn rejects_oversize_and_overdeep_opml() {
        let mut deep = String::from("<opml><body>");
        for _ in 0..MAX_OPML_DEPTH {
            deep.push_str("<outline text=\"L\">");
        }
        deep.push_str("<outline text=\"TooDeep\" xmlUrl=\"https://example.com/deep.xml\"/>");
        for _ in 0..MAX_OPML_DEPTH {
            deep.push_str("</outline>");
        }
        deep.push_str("</body></opml>");
        let err = parse_opml(&deep, "Inbox").unwrap_err();
        assert_eq!(err.code(), ErrorCode::ValidationFailed);

        let mut wide = String::from("<opml><body>");
        for index in 0..=MAX_OPML_OUTLINES {
            wide.push_str(&format!(
                "<outline text=\"F{index}\" xmlUrl=\"https://wide.example/{index}.xml\"/>"
            ));
        }
        wide.push_str("</body></opml>");
        let err = parse_opml(&wide, "Inbox").unwrap_err();
        assert_eq!(err.code(), ErrorCode::ValidationFailed);

        let big = " ".repeat(MAX_OPML_BYTES + 1);
        let err = parse_opml(&big, "Inbox").unwrap_err();
        assert_eq!(err.code(), ErrorCode::ValidationFailed);

        let err = parse_opml("<opml><outline text=\"x\"></opml>", "Inbox").unwrap_err();
        assert_eq!(err.code(), ErrorCode::ParseFailed);
    }
}
