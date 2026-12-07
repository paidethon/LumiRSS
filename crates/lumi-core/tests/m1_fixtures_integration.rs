use lumi_core::{
    coordinates::build_coordinates,
    feed::parse_feed,
    models::{EventActor, SourceKind},
    opml::{export_opml, parse_opml, plan_opml_import_commands},
    readability::extract_article,
    UserStore,
};
use tempfile::tempdir;
use url::Url;

const RSS2_SAMPLE: &str = include_str!("fixtures/rss2_sample.xml");
const ATOM1_SAMPLE: &str = include_str!("fixtures/atom1_sample.xml");
const JSONFEED_SAMPLE: &str = include_str!("fixtures/jsonfeed_sample.json");
const OPML_NESTED: &str = include_str!("fixtures/opml_nested.xml");
const MALFORMED_XML: &str = include_str!("fixtures/malformed_entities.xml");
const ARTICLE_HTML: &str = include_str!("fixtures/article_readability.html");

#[test]
fn parses_rss2_atom1_and_jsonfeed_fixtures_with_url_completion_and_sanitization() {
    let rss_base = Url::parse("https://rss.example.org/feed.xml").unwrap();
    let rss = parse_feed(
        RSS2_SAMPLE.as_bytes(),
        Some(&rss_base),
        "src_rss",
        1_700_000_000_000,
    )
    .unwrap();
    assert_eq!(rss.kind, SourceKind::Rss);
    assert_eq!(rss.entries.len(), 3);
    assert!(!rss.entries[0].content_html.contains("<script"));
    assert!(rss.entries[0]
        .content_html
        .contains("https://rss.example.org/posts/1"));
    assert_eq!(rss.entries[0].author.as_deref(), Some("Alice Chen"));

    let atom_base = Url::parse("https://atom.example.org/blog/feed.xml").unwrap();
    let atom = parse_feed(
        ATOM1_SAMPLE.as_bytes(),
        Some(&atom_base),
        "src_atom",
        1_700_000_000_000,
    )
    .unwrap();
    assert_eq!(atom.kind, SourceKind::Atom);
    assert_eq!(atom.entries.len(), 2);
    assert_eq!(
        atom.entries[0].canonical_url.as_deref(),
        Some("https://atom.example.org/blog/2026/entry-1.html")
    );
    assert_eq!(
        atom.entries[1].canonical_url.as_deref(),
        Some("https://atom.example.org/blog/2026/entry-2.html")
    );

    let jf_base = Url::parse("https://jsonfeed.example.org/feed.json").unwrap();
    let jf = parse_feed(
        JSONFEED_SAMPLE.as_bytes(),
        Some(&jf_base),
        "src_jf",
        1_700_000_000_000,
    )
    .unwrap();
    assert_eq!(jf.kind, SourceKind::JsonFeed);
    assert_eq!(jf.entries.len(), 2);
    assert!(jf.entries[0]
        .content_html
        .contains("https://jsonfeed.example.org/docs/guide"));
    assert!(jf.entries[1].plain_text.contains('\u{200D}'));
    let coords = build_coordinates(0, &jf.entries[1].plain_text);
    assert!(!coords.sentence_offsets.is_empty());
}

#[test]
fn rejects_malformed_xml_without_panicking() {
    let res = parse_feed(MALFORMED_XML.as_bytes(), None, "src_bad", 1_700_000_000_000);
    assert!(res.is_err());
}

#[test]
fn opml_fixture_filters_unsafe_urls_and_roundtrips_idempotently() {
    let dir = tempdir().unwrap();
    let store = UserStore::open_empty(dir.path().join("opml.sqlite")).unwrap();

    let parsed = parse_opml(OPML_NESTED, "默认分组").unwrap();
    assert_eq!(parsed.feeds.len(), 2);
    assert_eq!(parsed.skipped_invalid, 1);
    assert_eq!(parsed.feeds[0].folder, "Engineering / Rust");
    assert_eq!(parsed.feeds[1].folder, "默认分组");
    assert!(parsed.feeds[1]
        .normalized_feed_url
        .contains("amp=1&format=rss"));

    let snap0 = store.snapshot().unwrap();
    let (cmds1, imported1, skipped1) = plan_opml_import_commands(&parsed, &snap0);
    assert_eq!(imported1, 2);
    assert_eq!(skipped1, 0);
    store.commit_events(EventActor::User, &cmds1).unwrap();

    let snap1 = store.snapshot().unwrap();
    let exported = export_opml(&snap1, "Fixture Export").unwrap();
    assert_eq!(exported.subscription_count, 2);
    assert!(exported.opml_xml.contains("&amp;format=rss"));

    let reparsed = parse_opml(&exported.opml_xml, "默认分组").unwrap();
    let (cmds2, imported2, skipped2) = plan_opml_import_commands(&reparsed, &snap1);
    assert!(cmds2.is_empty());
    assert_eq!(imported2, 0);
    assert_eq!(skipped2, 2);
}

#[test]
fn readability_fixture_strips_nav_sidebar_footer_and_preserves_bilingual_coordinates() {
    let base = Url::parse("https://example.org/articles/2026/deep-reading.html").unwrap();
    let article = extract_article(ARTICLE_HTML, Some(&base)).unwrap();
    assert!(!article.content_html.contains("Buy now"));
    assert!(!article.content_html.contains("window.tracker"));
    assert!(article
        .content_html
        .contains("https://example.org/posts/related"));
    assert!(article
        .content_html
        .contains("https://example.org/articles/2026/images/inline.png"));
    assert!(article.coordinates.block_offsets.len() >= 3);
}
