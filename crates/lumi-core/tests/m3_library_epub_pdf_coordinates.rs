//! M3 integration tests for tenant-isolated CAS blobs, hardened EPUB 2/3, PDF, Markdown,
//! and RFC 822 `.eml` ingestion, Unicode scalar coordinate invariants, adversarial archive/XML
//! rejection, multi-part chapter slicing, out-of-order replay, and `rebuild_projections()`
//! convergence.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{Cursor, Write};

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document as PdfDocument, Object, ObjectId, Stream};
use lumi_core::blobs::CasBlobStore;
use lumi_core::coordinates::{
    block_sha256, block_text, build_coordinates, chapter_content_sha256, normalize_plain_text,
    reanchor_quote_coordinates, COORD_ALGO_VERSION,
};
use lumi_core::db::now_ms;
use lumi_core::library::{
    build_import_commands, import_library_file, parse_epub, parse_markdown, parse_pdf,
    reject_dangerous_xml_dtd, sanitize_book_chapter_html, strip_dangerous_pdf_actions,
    ParsedChapter, MAX_SINGLE_EVENT_JSON_BYTES,
};
use lumi_core::mailbox::{
    build_newsletter_import_batch, parse_rfc822_eml, NewsletterImportOptions,
};
use lumi_core::models::{
    BlobObjectState, BlobUploadInitRequest, DocumentChapterView, DocumentCoordinates, DocumentKind,
    DomainCommand, DomainEvent, EventActor, ImportLibraryFileRequest, LibraryFormat, ReadingCursor,
    TocEntry,
};
use lumi_core::{ErrorCode, UserStore};
use rusqlite::{params, OptionalExtension};
use sha2::{Digest, Sha256};
use tempfile::{tempdir, TempDir};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

const TINY_1X1_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

const CONTAINER_XML: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;

const MAX_RENDER_DOM_DEPTH: usize = 128;

fn setup_tenant() -> (TempDir, UserStore, CasBlobStore) {
    let dir = tempdir().expect("temp dir");
    let store = UserStore::open_empty(dir.path().join("lumi.sqlite")).expect("open user store");
    let cas = CasBlobStore::new(dir.path().join("blobs")).expect("open cas store");
    (dir, store, cas)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn build_zip(entries: &[(&str, &[u8], CompressionMethod)]) -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut cursor);
        for &(name, data, method) in entries {
            let opts = SimpleFileOptions::default().compression_method(method);
            writer.start_file(name, opts).expect("start zip entry");
            writer.write_all(data).expect("write zip entry");
        }
        writer.finish().expect("finish zip");
    }
    cursor.into_inner()
}

fn patch_bytes_same_len(buf: &mut [u8], from: &[u8], to: &[u8]) -> usize {
    assert_eq!(from.len(), to.len());
    let mut count = 0usize;
    let mut idx = 0usize;
    while idx + from.len() <= buf.len() {
        if &buf[idx..idx + from.len()] == from {
            buf[idx..idx + from.len()].copy_from_slice(to);
            count += 1;
            idx += from.len();
        } else {
            idx += 1;
        }
    }
    count
}

fn build_epub2_archive(
    ch1_xhtml: &[u8],
    ch1_method: CompressionMethod,
    extra_entries: &[(&str, &[u8], CompressionMethod)],
) -> Vec<u8> {
    let opf = br#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" unique-identifier="bookid" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf">
    <dc:title>Dual-Habitat Archival Reader</dc:title>
    <dc:creator>Ada Lovelace</dc:creator>
    <dc:language>zh-CN</dc:language>
    <dc:publisher>Lumi Press</dc:publisher>
    <dc:description>Long-form EPUB 2 edition&mdash;with footnotes.</dc:description>
    <dc:identifier id="bookid" opf:scheme="ISBN">978-0-13-110362-7</dc:identifier>
  </metadata>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="fn" href="notes.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch2" href="ch2.xhtml" media-type="application/xhtml+xml"/>
    <item id="dot" href="images/dot.png" media-type="image/png"/>
  </manifest>
  <spine toc="ncx">
    <itemref idref="fn" linear="no"/>
    <itemref idref="ch1"/>
    <itemref idref="ch2" linear="yes"/>
  </spine>
</package>"#;

    let ncx = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE ncx PUBLIC "-//NISO//DTD ncx 2005-1//EN" "http://www.daisy.org/z3986/2005/ncx-2005-1.dtd">
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1">
  <navMap>
    <navPoint id="np1" playOrder="1">
      <navLabel><text>Chapter One: Origins</text></navLabel>
      <content src="ch1.xhtml"/>
      <navPoint id="np1a" playOrder="2">
        <navLabel><text>Intro Anchor</text></navLabel>
        <content src="ch1.xhtml#intro"/>
      </navPoint>
    </navPoint>
    <navPoint id="np2" playOrder="3">
      <navLabel><text>Chapter Two: Practice</text></navLabel>
      <content src="ch2.xhtml"/>
    </navPoint>
  </navMap>
</ncx>"#;

    let ch2 = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.1//EN" "http://www.w3.org/TR/xhtml11/DTD/xhtml11.dtd">
<html xmlns="http://www.w3.org/1999/xhtml">
  <head><title>Chapter Two</title></head>
  <body>
    <h1 id="sec2">Chapter Two: Practice</h1>
    <p>Second chapter &ldquo;quoted&rdquo;&hellip; &copy; 2026. 第二章非零章节检索词。</p>
  </body>
</html>"#
        .as_bytes();

    let notes = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.1//EN" "http://www.w3.org/TR/xhtml11/DTD/xhtml11.dtd">
<html xmlns="http://www.w3.org/1999/xhtml">
  <head><title>Footnotes</title></head>
  <body>
    <aside id="fn1"><p>Footnote detail about analytical engines.</p></aside>
  </body>
</html>"#;

    let mut entries: Vec<(&str, &[u8], CompressionMethod)> = vec![
        (
            "mimetype",
            b"application/epub+zip",
            CompressionMethod::Stored,
        ),
        (
            "META-INF/container.xml",
            CONTAINER_XML,
            CompressionMethod::Deflated,
        ),
        ("OEBPS/content.opf", opf, CompressionMethod::Deflated),
        ("OEBPS/toc.ncx", ncx, CompressionMethod::Deflated),
        ("OEBPS/ch1.xhtml", ch1_xhtml, ch1_method),
        ("OEBPS/ch2.xhtml", ch2, CompressionMethod::Deflated),
        ("OEBPS/notes.xhtml", notes, CompressionMethod::Deflated),
        (
            "OEBPS/images/dot.png",
            TINY_1X1_PNG,
            CompressionMethod::Stored,
        ),
    ];
    entries.extend_from_slice(extra_entries);
    build_zip(&entries)
}

fn build_epub3_archive() -> Vec<u8> {
    let opf = br#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>EPUB 3 Bilingual Monograph</dc:title>
    <dc:creator>Grace Hopper</dc:creator>
    <dc:language>en</dc:language>
  </metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="c1" href="Text/ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="c2" href="Text/ch2.xhtml" media-type="application/xhtml+xml"/>
    <item id="fn" href="Text/footnotes.xhtml" media-type="application/xhtml+xml"/>
    <item id="thumb" href="Images/thumb.png" media-type="image/png"/>
  </manifest>
  <spine>
    <itemref idref="c1"/>
    <itemref idref="fn" linear="no"/>
    <itemref idref="c2"/>
  </spine>
</package>"#;

    let nav = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
  <head><title>Table of Contents</title></head>
  <body>
    <nav epub:type="toc">
      <ol>
        <li>
          <a href="Text/ch1.xhtml">第一卷：架构</a>
          <ol>
            <li><a href="Text/ch1.xhtml#sub1">1.1 Coordinates</a></li>
          </ol>
        </li>
        <li><a href="Text/ch2.xhtml">第二卷：同步</a></li>
        <li><a href="Text/footnotes.xhtml#fn_ep3">Endnotes</a></li>
      </ol>
    </nav>
  </body>
</html>"#
        .as_bytes();

    let ch1 = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html>
<html xmlns="http://www.w3.org/1999/xhtml">
  <body>
    <h1 id="sub1">第一卷：架构</h1>
    <p>Unified&nbsp;coordinates&mdash;read <a href="ch2.xhtml">Sync Chapter</a> and <a href="footnotes.xhtml#fn_ep3">endnote</a>.</p>
    <img src="../Images/thumb.png" alt="thumb"/>
  </body>
</html>"#
        .as_bytes();

    let ch2 = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html>
<html xmlns="http://www.w3.org/1999/xhtml">
  <body>
    <h1>第二卷：同步</h1>
    <p>Deterministic EpubThreeSyncToken 与端到端加密日志。</p>
  </body>
</html>"#
        .as_bytes();

    let footnotes = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html>
<html xmlns="http://www.w3.org/1999/xhtml">
  <body>
    <aside id="fn_ep3"><p>Nonlinear EPUB 3 endnote reference.</p></aside>
  </body>
</html>"#;

    build_zip(&[
        (
            "mimetype",
            b"application/epub+zip",
            CompressionMethod::Stored,
        ),
        (
            "META-INF/container.xml",
            CONTAINER_XML,
            CompressionMethod::Deflated,
        ),
        ("OEBPS/content.opf", opf, CompressionMethod::Deflated),
        ("OEBPS/nav.xhtml", nav, CompressionMethod::Deflated),
        ("OEBPS/Text/ch1.xhtml", ch1, CompressionMethod::Deflated),
        ("OEBPS/Text/ch2.xhtml", ch2, CompressionMethod::Deflated),
        (
            "OEBPS/Text/footnotes.xhtml",
            footnotes,
            CompressionMethod::Deflated,
        ),
        (
            "OEBPS/Images/thumb.png",
            TINY_1X1_PNG,
            CompressionMethod::Stored,
        ),
    ])
}

fn assert_coordinate_invariants(chapter: &DocumentChapterView) {
    let version = COORD_ALGO_VERSION;
    assert_eq!(version, 1);
    assert_eq!(chapter.coordinates.chapter_index, chapter.chapter_index);
    assert_eq!(
        chapter.content_sha256,
        chapter_content_sha256(&chapter.plain_text)
    );
    assert_eq!(
        chapter.coordinates,
        build_coordinates(chapter.chapter_index, &chapter.plain_text)
    );
    assert_offsets_valid(&chapter.plain_text, &chapter.coordinates);
}

fn assert_offsets_valid(plain_text: &str, coords: &DocumentCoordinates) {
    assert!(!coords.block_offsets.is_empty());
    assert!(!coords.sentence_offsets.is_empty());
    assert_eq!(coords.block_offsets[0], 0);
    assert_eq!(coords.sentence_offsets[0], 0);

    let char_count = plain_text.chars().count() as u32;
    if plain_text.trim().is_empty() {
        assert_eq!(coords.block_offsets, vec![0]);
        assert_eq!(coords.sentence_offsets, vec![0]);
        return;
    }

    for pair in coords.block_offsets.windows(2) {
        assert!(pair[0] < pair[1], "block_offsets must strictly increase");
    }
    for pair in coords.sentence_offsets.windows(2) {
        assert!(pair[0] < pair[1], "sentence_offsets must strictly increase");
    }
    for &off in &coords.block_offsets {
        assert!(off < char_count, "block offset out of Unicode scalar range");
        assert!(
            coords.sentence_offsets.contains(&off),
            "every block start must begin a sentence"
        );
    }
    for &off in &coords.sentence_offsets {
        assert!(
            off < char_count,
            "sentence offset out of Unicode scalar range"
        );
    }
}

fn reference_blob_in_meta(store: &UserStore, doc_id: &str, sha256: &str, byte_length: u64) {
    store
        .commit_events(
            EventActor::User,
            &[DomainCommand::ImportLibraryDocument {
                document_id: doc_id.to_string(),
                source_id: None,
                format: LibraryFormat::Pdf,
                title: format!("Doc {doc_id}"),
                author: None,
                summary: "Referenced CAS document.".to_string(),
                published_at: 1_700_000_000_000,
                blob_sha256: Some(sha256.to_string()),
                blob_mime: Some("application/pdf".to_string()),
                blob_bytes: Some(byte_length),
                total_chapters: 1,
                linear_chapters: 1,
                toc: vec![TocEntry {
                    title: "Page 1".to_string(),
                    chapter_index: 0,
                    block_index: Some(0),
                    level: 1,
                    href: None,
                }],
                language: None,
                isbn: None,
                publisher: None,
                revision_id: format!("rev_{doc_id}"),
            }],
        )
        .expect("commit reference document");
}

fn count_rows(store: &UserStore, sql: &str) -> i64 {
    store
        .with_connection(|conn| {
            conn.query_row(sql, [], |row| row.get(0))
                .map_err(Into::into)
        })
        .expect("count query")
}

fn pull_all_events(store: &UserStore) -> (Vec<DomainEvent>, BTreeMap<String, String>) {
    let mut events = Vec::new();
    let mut raw_commands = BTreeMap::new();
    let mut after_seq = 0i64;
    loop {
        let page = store.pull_events(after_seq, 500).expect("pull events");
        if page.events.is_empty() {
            break;
        }
        if let Some(raw_map) = page.raw_commands {
            raw_commands.extend(raw_map);
        }
        after_seq = page.events.last().map_or(after_seq, |ev| ev.seq);
        events.extend(page.events);
        if after_seq >= page.head_seq {
            break;
        }
    }
    (events, raw_commands)
}

fn splitmix64_next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn deterministic_shuffle<T>(items: &mut [T], seed: u64) {
    let mut rng = seed;
    for i in (1..items.len()).rev() {
        let j = (splitmix64_next(&mut rng) as usize) % (i + 1);
        items.swap(i, j);
    }
}

fn build_multipage_pdf_with_dangerous_actions() -> Vec<u8> {
    let mut doc = PdfDocument::with_version("1.5");
    let pages_id = doc.new_object_id();

    let mut font_dict = Dictionary::new();
    font_dict.set("Type", Object::Name(b"Font".to_vec()));
    font_dict.set("Subtype", Object::Name(b"Type1".to_vec()));
    font_dict.set("BaseFont", Object::Name(b"Helvetica".to_vec()));
    font_dict.set("Encoding", Object::Name(b"WinAnsiEncoding".to_vec()));
    let font_id = doc.add_object(Object::Dictionary(font_dict));

    let mut font_map = Dictionary::new();
    font_map.set("F1", Object::Reference(font_id));
    let mut resources = Dictionary::new();
    resources.set("Font", Object::Dictionary(font_map));
    let resources_id = doc.add_object(Object::Dictionary(resources));

    let make_page = |doc: &mut PdfDocument, ops: Vec<Operation>, add_aa: bool| -> ObjectId {
        let content = Content { operations: ops };
        let stream = Stream::new(Dictionary::new(), content.encode().expect("encode pdf ops"));
        let content_id = doc.add_object(Object::Stream(stream));

        let mut page = Dictionary::new();
        page.set("Type", Object::Name(b"Page".to_vec()));
        page.set("Parent", Object::Reference(pages_id));
        page.set(
            "MediaBox",
            Object::Array(vec![
                Object::Integer(0),
                Object::Integer(0),
                Object::Integer(612),
                Object::Integer(792),
            ]),
        );
        page.set("Resources", Object::Reference(resources_id));
        page.set("Contents", Object::Reference(content_id));
        if add_aa {
            let mut aa = Dictionary::new();
            aa.set("O", Object::Name(b"Launch".to_vec()));
            page.set("AA", Object::Dictionary(aa));
        }
        doc.add_object(Object::Dictionary(page))
    };

    let p1_ops = vec![
        Operation::new("BT", vec![]),
        Operation::new(
            "Tf",
            vec![Object::Name(b"F1".to_vec()), Object::Integer(12)],
        ),
        Operation::new("Td", vec![Object::Integer(50), Object::Integer(700)]),
        Operation::new(
            "Tj",
            vec![Object::string_literal("First archival PDF page content.")],
        ),
        Operation::new("ET", vec![]),
    ];
    let p2_ops = vec![
        Operation::new("BT", vec![]),
        Operation::new(
            "Tf",
            vec![Object::Name(b"F1".to_vec()), Object::Integer(12)],
        ),
        Operation::new("Td", vec![Object::Integer(50), Object::Integer(700)]),
        Operation::new(
            "TJ",
            vec![Object::Array(vec![
                Object::string_literal("Second "),
                Object::Integer(-20),
                Object::string_literal("PDF "),
                Object::Integer(10),
                Object::string_literal("page via PdfTjSearchToken."),
            ])],
        ),
        Operation::new("ET", vec![]),
    ];

    let p1_id = make_page(&mut doc, p1_ops, true);
    let p2_id = make_page(&mut doc, p2_ops, false);

    let mut pages = Dictionary::new();
    pages.set("Type", Object::Name(b"Pages".to_vec()));
    pages.set(
        "Kids",
        Object::Array(vec![Object::Reference(p1_id), Object::Reference(p2_id)]),
    );
    pages.set("Count", Object::Integer(2));
    doc.objects.insert(pages_id, Object::Dictionary(pages));

    let mut js_action = Dictionary::new();
    js_action.set("S", Object::Name(b"JavaScript".to_vec()));
    js_action.set("JS", Object::string_literal("app.alert('pwned')"));
    let js_action_id = doc.add_object(Object::Dictionary(js_action));

    let mut o2 = Dictionary::new();
    o2.set("Title", Object::string_literal("Page Two Outline"));
    o2.set(
        "Dest",
        Object::Array(vec![
            Object::Reference(p2_id),
            Object::Name(b"Fit".to_vec()),
        ]),
    );
    let o2_id = doc.add_object(Object::Dictionary(o2));

    let mut o1 = Dictionary::new();
    o1.set("Title", Object::string_literal("Page One Outline"));
    o1.set("Next", Object::Reference(o2_id));
    o1.set(
        "Dest",
        Object::Array(vec![
            Object::Reference(p1_id),
            Object::Name(b"Fit".to_vec()),
        ]),
    );
    let o1_id = doc.add_object(Object::Dictionary(o1));

    let mut outlines = Dictionary::new();
    outlines.set("Type", Object::Name(b"Outlines".to_vec()));
    outlines.set("First", Object::Reference(o1_id));
    outlines.set("Last", Object::Reference(o2_id));
    let outlines_id = doc.add_object(Object::Dictionary(outlines));

    let mut catalog = Dictionary::new();
    catalog.set("Type", Object::Name(b"Catalog".to_vec()));
    catalog.set("Pages", Object::Reference(pages_id));
    catalog.set("Outlines", Object::Reference(outlines_id));
    catalog.set("OpenAction", Object::Reference(js_action_id));
    let catalog_id = doc.add_object(Object::Dictionary(catalog));

    let mut info = Dictionary::new();
    info.set("Title", Object::string_literal("Hardened PDF Monograph"));
    info.set("Author", Object::string_literal("Barbara Liskov"));
    info.set("Subject", Object::string_literal("Safe text extraction."));
    let info_id = doc.add_object(Object::Dictionary(info));

    doc.trailer.set("Root", Object::Reference(catalog_id));
    doc.trailer.set("Info", Object::Reference(info_id));

    let mut out = Vec::new();
    doc.save_to(&mut out).expect("serialize pdf");
    out
}

#[test]
fn cas_chunked_upload_enforces_offsets_and_verifies_sha256() {
    let (_dir, store, cas) = setup_tenant();

    // 1. Corrupt hash rejected on complete_upload and staging cleaned up.
    let expected_good = b"expected-payload";
    let tampered = b"tampered-payload";
    assert_eq!(expected_good.len(), tampered.len());
    let good_sha = sha256_hex(expected_good);
    let bad_session = cas
        .init_upload(
            &store,
            &BlobUploadInitRequest {
                sha256: good_sha,
                byte_length: tampered.len() as u64,
                mime: "application/octet-stream".to_string(),
            },
        )
        .expect("init corrupt upload");
    assert_eq!(bad_session.state, BlobObjectState::Incoming);
    let bad_part = cas
        .root()
        .join(".incoming")
        .join(format!("{}.part", bad_session.upload_id));
    assert!(bad_part.is_file());

    cas.write_chunk(&store, &bad_session.upload_id, Some(0), tampered)
        .expect("write tampered bytes");
    let hash_err = cas
        .complete_upload(&store, &bad_session.upload_id)
        .expect_err("corrupt hash must fail");
    assert_eq!(hash_err.code(), ErrorCode::ValidationFailed);
    assert!(!bad_part.exists(), "corrupt .part file must be removed");
    assert_eq!(
        count_rows(&store, "SELECT COUNT(*) FROM blob_upload_sessions"),
        0
    );
    assert_eq!(count_rows(&store, "SELECT COUNT(*) FROM blob_objects"), 0);

    // 2. Valid multi-chunk upload with sequential offset enforcement.
    let mut payload = Vec::new();
    payload.extend_from_slice(b"chunk-alpha-header:");
    payload.extend(std::iter::repeat_n(b'Z', 70 * 1024));
    payload.extend_from_slice(b":chunk-omega-trailer");
    let sha = sha256_hex(&payload);
    let total_len = payload.len() as u64;

    let session = cas
        .init_upload(
            &store,
            &BlobUploadInitRequest {
                sha256: sha.clone(),
                byte_length: total_len,
                mime: "application/epub+zip".to_string(),
            },
        )
        .expect("init multi-chunk upload");
    assert_eq!(session.received_bytes, 0);
    assert_eq!(session.state, BlobObjectState::Incoming);

    let split1 = 19usize;
    let split2 = 40 * 1024;
    let s1 = cas
        .write_chunk(&store, &session.upload_id, Some(0), &payload[..split1])
        .expect("write chunk 1");
    assert_eq!(s1.received_bytes, split1 as u64);

    // Stale and future offsets must both be rejected with Conflict without advancing progress.
    let stale_err = cas
        .write_chunk(
            &store,
            &session.upload_id,
            Some(0),
            &payload[split1..split2],
        )
        .expect_err("stale offset must conflict");
    assert_eq!(stale_err.code(), ErrorCode::Conflict);

    let future_err = cas
        .write_chunk(
            &store,
            &session.upload_id,
            Some(split1 as u64 + 5),
            &payload[split1..split2],
        )
        .expect_err("future offset must conflict");
    assert_eq!(future_err.code(), ErrorCode::Conflict);

    // Premature completion fails without wiping the active staging session.
    let incomplete_err = cas
        .complete_upload(&store, &session.upload_id)
        .expect_err("incomplete upload must fail");
    assert_eq!(incomplete_err.code(), ErrorCode::ValidationFailed);

    // Oversized write past declared byte_length fails with QuotaExceeded.
    let overflow = vec![b'X'; payload.len() - split1 + 1];
    let overflow_err = cas
        .write_chunk(&store, &session.upload_id, Some(split1 as u64), &overflow)
        .expect_err("overflow chunk must fail");
    assert_eq!(overflow_err.code(), ErrorCode::QuotaExceeded);

    // Finish sequential upload and promote atomically to ready.
    let s2 = cas
        .write_chunk(
            &store,
            &session.upload_id,
            Some(split1 as u64),
            &payload[split1..split2],
        )
        .expect("write chunk 2");
    assert_eq!(s2.received_bytes, split2 as u64);

    let s3 = cas
        .write_chunk(
            &store,
            &session.upload_id,
            Some(split2 as u64),
            &payload[split2..],
        )
        .expect("write chunk 3");
    assert_eq!(s3.received_bytes, total_len);

    let meta = cas
        .complete_upload(&store, &session.upload_id)
        .expect("complete upload");
    assert_eq!(meta.sha256, sha);
    assert_eq!(meta.byte_length, total_len);
    assert_eq!(meta.mime, "application/epub+zip");
    assert_eq!(meta.state, BlobObjectState::Ready);

    let final_path = cas.blob_path(&sha).expect("blob path");
    assert!(final_path.is_file());
    assert_eq!(fs::read(&final_path).expect("read final blob"), payload);
    assert!(!cas
        .root()
        .join(".incoming")
        .join(format!("{}.part", session.upload_id))
        .exists());
    assert_eq!(
        count_rows(&store, "SELECT COUNT(*) FROM blob_upload_sessions"),
        0
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&final_path)
            .expect("blob metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Re-calling complete_upload and init_upload on a ready blob is idempotent.
    let idempotent = cas
        .complete_upload(&store, &session.upload_id)
        .expect("idempotent complete");
    assert_eq!(idempotent.state, BlobObjectState::Ready);
    assert_eq!(idempotent.sha256, sha);

    let already_ready = cas
        .init_upload(
            &store,
            &BlobUploadInitRequest {
                sha256: sha.clone(),
                byte_length: total_len,
                mime: "application/epub+zip".to_string(),
            },
        )
        .expect("re-init ready blob");
    assert_eq!(already_ready.state, BlobObjectState::Ready);
    assert_eq!(already_ready.received_bytes, total_len);

    let mismatch_len = cas
        .init_upload(
            &store,
            &BlobUploadInitRequest {
                sha256: sha,
                byte_length: total_len + 1,
                mime: "application/epub+zip".to_string(),
            },
        )
        .expect_err("mismatched length on ready blob must conflict");
    assert_eq!(mismatch_len.code(), ErrorCode::Conflict);
}

#[test]
fn cas_authorize_and_read_range_enforces_tenant_references_and_blob_missing() {
    let (_dir_a, store_a, cas_a) = setup_tenant();
    let (_dir_b, store_b, cas_b) = setup_tenant();

    let payload = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let meta = cas_a
        .put_verified_bytes(&store_a, payload, "application/pdf")
        .expect("put verified bytes");
    let total = payload.len() as u64;

    // Unreferenced ready blob must return non-retryable Forbidden.
    assert!(!store_a.is_blob_referenced(&meta.sha256).expect("check ref"));
    let unref_err = cas_a
        .authorize_and_read_range(&store_a, &meta.sha256, None)
        .expect_err("unreferenced blob must be forbidden");
    assert_eq!(unref_err.code(), ErrorCode::Forbidden);
    assert!(!unref_err.to_payload().retryable);

    // Cross-tenant store cannot access tenant A's blob.
    let cross_unref = cas_b
        .authorize_and_read_range(&store_b, &meta.sha256, None)
        .expect_err("cross-tenant unreferenced blob must be forbidden");
    assert_eq!(cross_unref.code(), ErrorCode::Forbidden);

    reference_blob_in_meta(&store_b, "doc_tenant_b", &meta.sha256, total);
    let cross_missing = cas_b
        .authorize_and_read_range(&store_b, &meta.sha256, None)
        .expect_err("cross-tenant claim without local blob must report BlobMissing");
    let cross_payload = cross_missing.to_payload();
    assert_eq!(cross_payload.code, ErrorCode::BlobMissing);
    assert!(cross_payload.retryable);

    // Authorize tenant A via library_document_meta and verify full + partial range reads.
    reference_blob_in_meta(&store_a, "doc_tenant_a", &meta.sha256, total);
    assert!(store_a.is_blob_referenced(&meta.sha256).expect("check ref"));

    let full = cas_a
        .authorize_and_read_range(&store_a, &meta.sha256, None)
        .expect("full range read");
    assert!(!full.is_partial);
    assert_eq!(full.sha256, meta.sha256);
    assert_eq!(full.total_bytes, total);
    assert_eq!(full.start, 0);
    assert_eq!(full.end_inclusive, total - 1);
    assert_eq!(full.bytes, payload);

    let mid = cas_a
        .authorize_and_read_range(&store_a, &meta.sha256, Some((10, Some(19))))
        .expect("mid range read");
    assert!(mid.is_partial);
    assert_eq!(mid.start, 10);
    assert_eq!(mid.end_inclusive, 19);
    assert_eq!(mid.bytes, &payload[10..=19]);

    let first_byte = cas_a
        .authorize_and_read_range(&store_a, &meta.sha256, Some((0, Some(0))))
        .expect("single byte range");
    assert!(first_byte.is_partial);
    assert_eq!(first_byte.bytes, b"0");

    let tail = cas_a
        .authorize_and_read_range(&store_a, &meta.sha256, Some((total - 6, None)))
        .expect("open tail range");
    assert!(tail.is_partial);
    assert_eq!(tail.start, total - 6);
    assert_eq!(tail.end_inclusive, total - 1);
    assert_eq!(tail.bytes, &payload[(payload.len() - 6)..]);

    let clamped = cas_a
        .authorize_and_read_range(&store_a, &meta.sha256, Some((total - 4, Some(total + 500))))
        .expect("clamped tail range");
    assert!(clamped.is_partial);
    assert_eq!(clamped.end_inclusive, total - 1);
    assert_eq!(clamped.bytes, &payload[(payload.len() - 4)..]);

    assert_eq!(
        cas_a
            .authorize_and_read_range(&store_a, &meta.sha256, Some((total, None)))
            .expect_err("start at EOF must fail")
            .code(),
        ErrorCode::ValidationFailed
    );
    assert_eq!(
        cas_a
            .authorize_and_read_range(&store_a, &meta.sha256, Some((20, Some(10))))
            .expect_err("inverted range must fail")
            .code(),
        ErrorCode::ValidationFailed
    );

    // Delete on-disk blob while referenced -> retryable BlobMissing.
    fs::remove_file(cas_a.blob_path(&meta.sha256).expect("blob path")).expect("remove disk blob");
    let disk_err = cas_a
        .authorize_and_read_range(&store_a, &meta.sha256, None)
        .expect_err("missing disk blob must return BlobMissing");
    let disk_payload = disk_err.to_payload();
    assert_eq!(disk_payload.code, ErrorCode::BlobMissing);
    assert!(disk_payload.retryable);
}

#[test]
fn cas_gc_orphan_staging_prunes_stale_parts_and_sessions_preserving_ready() {
    let (_dir, store, cas) = setup_tenant();

    let ready_bytes = b"persisted-ready-blob-contents";
    let ready_meta = cas
        .put_verified_bytes(&store, ready_bytes, "application/epub+zip")
        .expect("store ready blob");

    let stale_sha = sha256_hex(b"stale-session-payload");
    let stale = cas
        .init_upload(
            &store,
            &BlobUploadInitRequest {
                sha256: stale_sha.clone(),
                byte_length: 21,
                mime: "application/epub+zip".to_string(),
            },
        )
        .expect("init stale upload");
    cas.write_chunk(&store, &stale.upload_id, Some(0), b"stale")
        .expect("write partial stale chunk");

    let fresh_sha = sha256_hex(b"fresh-session-payload");
    let fresh = cas
        .init_upload(
            &store,
            &BlobUploadInitRequest {
                sha256: fresh_sha.clone(),
                byte_length: 21,
                mime: "application/epub+zip".to_string(),
            },
        )
        .expect("init fresh upload");

    let two_hours_ago = now_ms() - 2 * 60 * 60 * 1_000;
    store
        .with_immediate_tx(|tx| {
            tx.execute(
                "UPDATE blob_upload_sessions SET updated_at = ?1 WHERE upload_id = ?2",
                params![two_hours_ago, stale.upload_id],
            )?;
            Ok(())
        })
        .expect("backdate stale session");

    let incoming_dir = cas.root().join(".incoming");
    let stale_part = incoming_dir.join(format!("{}.part", stale.upload_id));
    let fresh_part = incoming_dir.join(format!("{}.part", fresh.upload_id));
    let orphan_part = incoming_dir.join("upl_orphan_stray_01.part");
    fs::write(&orphan_part, b"untracked-staging-bytes").expect("write orphan part");

    // 1-hour TTL removes only the backdated session + its staging file + its incoming metadata.
    let removed_1h = cas
        .gc_orphan_staging(&store, 60 * 60 * 1_000)
        .expect("gc 1h");
    assert_eq!(removed_1h, 1);
    assert!(!stale_part.exists());
    assert!(fresh_part.exists());
    assert!(orphan_part.exists());
    assert_eq!(
        count_rows(&store, "SELECT COUNT(*) FROM blob_upload_sessions"),
        1
    );

    let stale_obj_present: Option<i64> = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT 1 FROM blob_objects WHERE sha256 = ?1",
                params![stale_sha],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
        })
        .expect("query stale blob_objects");
    assert!(stale_obj_present.is_none());

    // 0-ms TTL sweeps remaining fresh session and stray orphan .part, preserving ready blob.
    let removed_zero = cas.gc_orphan_staging(&store, 0).expect("gc 0ms");
    assert_eq!(removed_zero, 2);
    assert!(!fresh_part.exists());
    assert!(!orphan_part.exists());
    assert_eq!(
        count_rows(&store, "SELECT COUNT(*) FROM blob_upload_sessions"),
        0
    );
    assert_eq!(
        count_rows(
            &store,
            "SELECT COUNT(*) FROM blob_objects WHERE state = 'incoming'"
        ),
        0
    );
    assert!(cas.blob_path(&ready_meta.sha256).expect("path").is_file());
    assert_eq!(
        cas.read_local_blob_bytes(&store, &ready_meta.sha256)
            .expect("read ready blob"),
        ready_bytes
    );

    let fresh_obj_present: Option<i64> = store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT 1 FROM blob_objects WHERE sha256 = ?1",
                params![fresh_sha],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
        })
        .expect("query fresh blob_objects");
    assert!(fresh_obj_present.is_none());
}

#[test]
fn epub2_ncx_import_nonlinear_footnotes_inline_images_and_cursor_guard() {
    let (_dir, store, cas) = setup_tenant();

    let ch1 = concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
        "<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.1//EN\" ",
        "\"http://www.w3.org/TR/xhtml11/DTD/xhtml11.dtd\">\n",
        "<html xmlns=\"http://www.w3.org/1999/xhtml\">\n",
        "  <head><title>Chapter One</title></head>\n",
        "  <body>\n",
        "    <h1 id=\"intro\">第一章：启程</h1>\n",
        "    <p>中文段落第一句。English&nbsp;clause&mdash;see ",
        "<a href=\"notes.xhtml#fn1\">note 1</a>, ",
        "<a href=\"ch2.xhtml\">next chapter</a>, and ",
        "<a href=\"ch2.xhtml#sec2\">section 2</a>.</p>\n",
        "    <p>Emoji 🚀 and ZWJ 👨‍👩‍👧‍👦 stay aligned.</p>\n",
        "    <img src=\"images/dot.png\" alt=\"inline dot\"/>\n",
        "  </body>\n",
        "</html>",
    )
    .as_bytes();

    let epub_bytes = build_epub2_archive(ch1, CompressionMethod::Deflated, &[]);
    let expected_sha = sha256_hex(&epub_bytes);
    let expected_png_uri = format!(
        "data:image/png;base64,{}",
        BASE64_STANDARD.encode(TINY_1X1_PNG)
    );

    let imported = import_library_file(
        &store,
        &cas,
        &ImportLibraryFileRequest {
            filename: "dual-habitat.epub".to_string(),
            mime: Some("application/epub+zip".to_string()),
            data_base64: Some(BASE64_STANDARD.encode(&epub_bytes)),
            blob_sha256: None,
            title_override: None,
            author_override: None,
            folder: Some("Bookshelf".to_string()),
        },
    )
    .expect("import epub 2");

    assert_eq!(imported.chapters_count, 3);
    assert_eq!(imported.meta.total_chapters, 3);
    assert_eq!(imported.meta.linear_chapters, 2);
    assert_eq!(imported.meta.format, LibraryFormat::Epub);
    assert_eq!(imported.blob_sha256.as_deref(), Some(expected_sha.as_str()));
    assert_eq!(imported.document.kind, DocumentKind::LibraryItem);
    assert_eq!(imported.document.title, "Dual-Habitat Archival Reader");
    assert_eq!(imported.document.author.as_deref(), Some("Ada Lovelace"));
    assert_eq!(imported.meta.language.as_deref(), Some("zh-CN"));
    assert_eq!(imported.meta.publisher.as_deref(), Some("Lumi Press"));
    assert_eq!(imported.meta.isbn.as_deref(), Some("978-0-13-110362-7"));
    assert!(!imported.document.state.is_read);
    assert!(imported.document.state.cursor.is_none());

    // Inline upload persisted into CAS and is authorized via library_document_meta.
    let stored_blob = cas
        .authorize_and_read_range(&store, &expected_sha, None)
        .expect("read imported epub blob");
    assert_eq!(stored_blob.bytes, epub_bytes);

    // Nested NCX TOC mapped to post-partition linear indices (0 and 1).
    assert_eq!(imported.meta.toc.len(), 3);
    assert_eq!(imported.meta.toc[0].title, "Chapter One: Origins");
    assert_eq!(imported.meta.toc[0].level, 1);
    assert_eq!(imported.meta.toc[0].chapter_index, 0);
    assert_eq!(imported.meta.toc[1].title, "Intro Anchor");
    assert_eq!(imported.meta.toc[1].level, 2);
    assert_eq!(imported.meta.toc[1].chapter_index, 0);
    assert_eq!(
        imported.meta.toc[1].href.as_deref(),
        Some("OEBPS/ch1.xhtml#intro")
    );
    assert_eq!(imported.meta.toc[2].title, "Chapter Two: Practice");
    assert_eq!(imported.meta.toc[2].level, 1);
    assert_eq!(imported.meta.toc[2].chapter_index, 1);

    // Spine partitioning: linear chapters 0..2 first, nonlinear footnote placed at index 2.
    let doc_id = &imported.document.id;
    let summaries = store
        .list_document_chapter_summaries(doc_id)
        .expect("chapter summaries");
    assert_eq!(summaries.len(), 3);
    assert!(!summaries[0].is_nonlinear);
    assert!(!summaries[1].is_nonlinear);
    assert!(summaries[2].is_nonlinear);

    let c0 = store
        .get_document_chapter(doc_id, 0)
        .expect("load ch0")
        .expect("ch0 exists");
    let c1 = store
        .get_document_chapter(doc_id, 1)
        .expect("load ch1")
        .expect("ch1 exists");
    let c2 = store
        .get_document_chapter(doc_id, 2)
        .expect("load ch2")
        .expect("ch2 exists");

    assert_coordinate_invariants(&c0);
    assert_coordinate_invariants(&c1);
    assert_coordinate_invariants(&c2);

    assert!(c0.content_html.contains(&expected_png_uri));
    assert!(c0
        .content_html
        .contains("href=\"#fn1\" data-lumi-chapter=\"2\""));
    assert!(c0
        .content_html
        .contains("href=\"#lumi-ch-1\" data-lumi-chapter=\"1\""));
    assert!(c0
        .content_html
        .contains("href=\"#sec2\" data-lumi-chapter=\"1\""));
    assert!(c0
        .plain_text
        .contains("English clause\u{2014}see note 1, next chapter, and section 2."));
    assert!(c1
        .plain_text
        .contains("\u{201C}quoted\u{201D}\u{2026} \u{00A9} 2026"));
    assert!(c2.is_nonlinear);
    assert!(c2.content_html.contains("id=\"fn1\""));

    // Verify Unicode scalar value (code-point) offsets differ from UTF-8 bytes & UTF-16 units.
    assert_eq!(c0.coordinates.block_offsets.len(), 3);
    assert_eq!(c0.coordinates.block_offsets[0], 0);
    assert_eq!(c0.coordinates.block_offsets[1], 8);
    assert_eq!(
        block_text(&c0.plain_text, &c0.coordinates, 0).as_deref(),
        Some("第一章：启程")
    );
    assert_eq!(
        block_text(&c0.plain_text, &c0.coordinates, 2).as_deref(),
        Some("Emoji 🚀 and ZWJ 👨‍👩‍👧‍👦 stay aligned.")
    );
    assert!(c0.plain_text.chars().count() < c0.plain_text.encode_utf16().count());
    assert!(c0.plain_text.encode_utf16().count() < c0.plain_text.len());
    assert_eq!(
        reanchor_quote_coordinates(
            &c0.plain_text,
            &c0.coordinates,
            "English clause\u{2014}see note 1"
        ),
        Some((1, 2, 1, 2))
    );

    // Reject nonlinear footnote cursor (chapter_index >= linear_chapters) and out-of-range cursor.
    for bad_chapter in [2u32, 99u32] {
        let err = store
            .commit_events(
                EventActor::User,
                &[DomainCommand::SetDocumentState {
                    document_id: doc_id.clone(),
                    is_read: None,
                    is_starred: None,
                    read_later: None,
                    progress_observed_at: Some(1_700_000_000_100),
                    cursor: Some(ReadingCursor {
                        chapter_index: bad_chapter,
                        block_index: 0,
                        sentence_index: 0,
                        scroll_ratio: 0.25,
                        media_position_ms: None,
                        revision_id: Some(imported.meta.revision_id.clone()),
                    }),
                    rule_id: None,
                }],
            )
            .expect_err("nonlinear or out-of-range cursor must be rejected");
        assert_eq!(err.code(), ErrorCode::ValidationFailed);
    }

    let untouched = store
        .get_document(doc_id)
        .expect("get doc")
        .expect("doc exists");
    assert!(!untouched.state.is_read);
    assert!(untouched.state.cursor.is_none());

    // Valid linear chapter cursor succeeds without mutating is_read.
    store
        .commit_events(
            EventActor::User,
            &[DomainCommand::SetDocumentState {
                document_id: doc_id.clone(),
                is_read: None,
                is_starred: None,
                read_later: None,
                progress_observed_at: Some(1_700_000_000_500),
                cursor: Some(ReadingCursor {
                    chapter_index: 1,
                    block_index: 1,
                    sentence_index: 1,
                    scroll_ratio: 0.42,
                    media_position_ms: None,
                    revision_id: Some(imported.meta.revision_id.clone()),
                }),
                rule_id: None,
            }],
        )
        .expect("valid linear chapter cursor");

    let updated = store
        .get_document(doc_id)
        .expect("get doc")
        .expect("doc exists");
    assert!(!updated.state.is_read, "cursor update must not mark read");
    let cursor = updated.state.cursor.expect("cursor saved");
    assert_eq!(cursor.chapter_index, 1);
    assert_eq!(cursor.block_index, 1);
    assert_eq!(cursor.sentence_index, 1);
    assert!((cursor.scroll_ratio - 0.42).abs() < 1e-9);

    // Attempting to overwrite the linear cursor with nonlinear footnote index 2 keeps index 1.
    let overwrite_err = store
        .commit_events(
            EventActor::User,
            &[DomainCommand::SetDocumentState {
                document_id: doc_id.clone(),
                is_read: None,
                is_starred: None,
                read_later: None,
                progress_observed_at: Some(1_700_000_009_999),
                cursor: Some(ReadingCursor {
                    chapter_index: 2,
                    block_index: 0,
                    sentence_index: 0,
                    scroll_ratio: 0.9,
                    media_position_ms: None,
                    revision_id: Some(imported.meta.revision_id.clone()),
                }),
                rule_id: None,
            }],
        )
        .expect_err("nonlinear overwrite must fail");
    assert_eq!(overwrite_err.code(), ErrorCode::ValidationFailed);

    let still_linear = store
        .get_document(doc_id)
        .expect("get doc")
        .expect("doc exists");
    assert!(!still_linear.state.is_read);
    assert_eq!(
        still_linear
            .state
            .cursor
            .expect("cursor kept")
            .chapter_index,
        1
    );
}

#[test]
fn epub3_nav_import_via_cas_blob_preserves_nested_toc_and_cursor_guard() {
    let (_dir, store, cas) = setup_tenant();

    let epub3_bytes = build_epub3_archive();
    let sha = sha256_hex(&epub3_bytes);
    let mid = epub3_bytes.len() / 2;

    // Pre-upload via chunked CAS workflow, then import strictly by blob_sha256.
    let sess = cas
        .init_upload(
            &store,
            &BlobUploadInitRequest {
                sha256: sha.clone(),
                byte_length: epub3_bytes.len() as u64,
                mime: "application/epub+zip".to_string(),
            },
        )
        .expect("init epub3 upload");
    cas.write_chunk(&store, &sess.upload_id, Some(0), &epub3_bytes[..mid])
        .expect("write first half");
    cas.write_chunk(
        &store,
        &sess.upload_id,
        Some(mid as u64),
        &epub3_bytes[mid..],
    )
    .expect("write second half");
    let blob_meta = cas
        .complete_upload(&store, &sess.upload_id)
        .expect("finalize epub3 blob");
    assert_eq!(blob_meta.state, BlobObjectState::Ready);

    let imported = import_library_file(
        &store,
        &cas,
        &ImportLibraryFileRequest {
            filename: "monograph-v3.epub".to_string(),
            mime: Some("application/epub+zip".to_string()),
            data_base64: None,
            blob_sha256: Some(sha.clone()),
            title_override: None,
            author_override: None,
            folder: None,
        },
    )
    .expect("import epub 3 via cas blob");

    assert_eq!(imported.meta.total_chapters, 3);
    assert_eq!(imported.meta.linear_chapters, 2);
    assert_eq!(imported.blob_sha256.as_deref(), Some(sha.as_str()));
    assert_eq!(imported.document.title, "EPUB 3 Bilingual Monograph");
    assert_eq!(imported.document.author.as_deref(), Some("Grace Hopper"));
    assert!(!imported.document.state.is_read);

    // Verify EPUB 3 nav.xhtml nested <ol> TOC levels & resolved chapter indices.
    assert_eq!(imported.meta.toc.len(), 4);
    assert_eq!(imported.meta.toc[0].title, "第一卷：架构");
    assert_eq!(imported.meta.toc[0].level, 1);
    assert_eq!(imported.meta.toc[0].chapter_index, 0);
    assert_eq!(imported.meta.toc[1].title, "1.1 Coordinates");
    assert_eq!(imported.meta.toc[1].level, 2);
    assert_eq!(imported.meta.toc[1].chapter_index, 0);
    assert_eq!(
        imported.meta.toc[1].href.as_deref(),
        Some("OEBPS/Text/ch1.xhtml#sub1")
    );
    assert_eq!(imported.meta.toc[2].title, "第二卷：同步");
    assert_eq!(imported.meta.toc[2].level, 1);
    assert_eq!(imported.meta.toc[2].chapter_index, 1);
    assert_eq!(imported.meta.toc[3].title, "Endnotes");
    assert_eq!(imported.meta.toc[3].level, 1);
    assert_eq!(imported.meta.toc[3].chapter_index, 2);

    let doc_id = &imported.document.id;
    let c0 = store
        .get_document_chapter(doc_id, 0)
        .expect("ch0")
        .expect("ch0 exists");
    let c1 = store
        .get_document_chapter(doc_id, 1)
        .expect("ch1")
        .expect("ch1 exists");
    let c2 = store
        .get_document_chapter(doc_id, 2)
        .expect("ch2")
        .expect("ch2 exists");

    assert_coordinate_invariants(&c0);
    assert_coordinate_invariants(&c1);
    assert_coordinate_invariants(&c2);
    assert!(c0.content_html.contains("data:image/png;base64,"));
    assert!(c0
        .content_html
        .contains("href=\"#lumi-ch-1\" data-lumi-chapter=\"1\""));
    assert!(c0
        .content_html
        .contains("href=\"#fn_ep3\" data-lumi-chapter=\"2\""));
    assert!(c0.plain_text.contains("Unified coordinates\u{2014}read"));
    assert!(c2.is_nonlinear);

    // FTS5 hits non-zero chapter 1 in both English and CJK.
    let en_hits = store.search("EpubThreeSyncToken", 10).expect("search en");
    assert_eq!(en_hits.len(), 1);
    assert_eq!(en_hits[0].document_id, *doc_id);
    let cjk_hits = store.search("端到端加密日志", 10).expect("search cjk");
    assert_eq!(cjk_hits.len(), 1);
    assert_eq!(cjk_hits[0].document_id, *doc_id);

    // Reject nonlinear chapter index 2, allow linear index 1 without marking read.
    let bad = store
        .commit_events(
            EventActor::User,
            &[DomainCommand::SetDocumentState {
                document_id: doc_id.clone(),
                is_read: None,
                is_starred: None,
                read_later: None,
                progress_observed_at: Some(1_700_000_001_000),
                cursor: Some(ReadingCursor {
                    chapter_index: 2,
                    block_index: 0,
                    sentence_index: 0,
                    scroll_ratio: 0.1,
                    media_position_ms: None,
                    revision_id: Some(imported.meta.revision_id.clone()),
                }),
                rule_id: None,
            }],
        )
        .expect_err("nonlinear endnote cursor rejected");
    assert_eq!(bad.code(), ErrorCode::ValidationFailed);

    store
        .commit_events(
            EventActor::User,
            &[DomainCommand::SetDocumentState {
                document_id: doc_id.clone(),
                is_read: None,
                is_starred: None,
                read_later: None,
                progress_observed_at: Some(1_700_000_002_000),
                cursor: Some(ReadingCursor {
                    chapter_index: 1,
                    block_index: 0,
                    sentence_index: 0,
                    scroll_ratio: 0.5,
                    media_position_ms: None,
                    revision_id: Some(imported.meta.revision_id.clone()),
                }),
                rule_id: None,
            }],
        )
        .expect("linear cursor accepted");
    let doc = store
        .get_document(doc_id)
        .expect("get doc")
        .expect("doc exists");
    assert!(!doc.state.is_read);
    assert_eq!(doc.state.cursor.expect("cursor").chapter_index, 1);
}

#[test]
fn adversarial_epub_archives_and_xml_dtd_xxe_are_rejected() {
    let safe_ch1 = b"<html><body><p>Safe baseline chapter.</p></body></html>";

    // 1. High-compression-ratio ZIP bomb (> 100:1) rejected without OOM.
    let bomb_html = format!(
        "<html><body><p>{}</p></body></html>",
        "A".repeat(256 * 1024)
    );
    let ratio_bomb = build_epub2_archive(bomb_html.as_bytes(), CompressionMethod::Deflated, &[]);
    let ratio_err = parse_epub(&ratio_bomb, None).expect_err("zip ratio bomb must fail");
    assert_eq!(ratio_err.code(), ErrorCode::QuotaExceeded);

    // 2. Oversized uncompressed XML/HTML entry (> 8 MiB at 1:1 Stored ratio) rejected cleanly.
    let mut oversized_html = Vec::with_capacity(8 * 1024 * 1024 + 256);
    oversized_html.extend_from_slice(b"<html><body><p>");
    oversized_html.resize(8 * 1024 * 1024 + 128, b'B');
    oversized_html.extend_from_slice(b"</p></body></html>");
    let oversized_zip = build_epub2_archive(&oversized_html, CompressionMethod::Stored, &[]);
    let size_err = parse_epub(&oversized_zip, None).expect_err("oversized entry must fail");
    assert_eq!(size_err.code(), ErrorCode::QuotaExceeded);

    // 3. ZIP path traversal (`../evil.xhtml`, nested `..`, leading `/`, backslash `\`).
    for (placeholder, malicious) in [
        ("aa/evil.xhtml", "../evil.xhtml"),
        ("OEBPS/aa/bb/secret", "OEBPS/../../secret"),
        ("xetc/passwd", "/etc/passwd"),
        ("OEBPS/bad.txt", "OEBPS\\bad.txt"),
    ] {
        let mut zip_bytes = build_epub2_archive(
            safe_ch1,
            CompressionMethod::Deflated,
            &[(placeholder, b"evil", CompressionMethod::Stored)],
        );
        let patched =
            patch_bytes_same_len(&mut zip_bytes, placeholder.as_bytes(), malicious.as_bytes());
        assert!(patched >= 2, "expected LFH + CD patches for {malicious}");
        let err = parse_epub(&zip_bytes, None).expect_err("traversal entry must fail");
        assert_eq!(
            err.code(),
            ErrorCode::ParseFailed,
            "expected ParseFailed for {malicious}"
        );
    }

    // 4. Duplicate Central Directory entries rejected before ZipArchive map shadowing.
    let mut dup_zip = build_epub2_archive(
        safe_ch1,
        CompressionMethod::Deflated,
        &[
            ("OEBPS/dup1.xhtml", b"first", CompressionMethod::Stored),
            ("OEBPS/dup2.xhtml", b"second", CompressionMethod::Stored),
        ],
    );
    let patched_dup = patch_bytes_same_len(&mut dup_zip, b"OEBPS/dup2.xhtml", b"OEBPS/dup1.xhtml");
    assert!(patched_dup >= 2);
    assert_eq!(
        parse_epub(&dup_zip, None)
            .expect_err("duplicate CD entry must fail")
            .code(),
        ErrorCode::ParseFailed
    );

    // 5. Case-colliding ZIP entries (`Text/ch1.xhtml` vs `text/CH1.xhtml`) rejected.
    let case_zip = build_epub2_archive(
        safe_ch1,
        CompressionMethod::Deflated,
        &[
            ("Text/ch1.xhtml", b"<html/>", CompressionMethod::Stored),
            ("text/CH1.xhtml", b"<html/>", CompressionMethod::Stored),
        ],
    );
    assert_eq!(
        parse_epub(&case_zip, None)
            .expect_err("case-colliding entries must fail")
            .code(),
        ErrorCode::ParseFailed
    );

    // 6. XML XXE (`<!ENTITY` and internal DTD subset `[`) rejected in chapter, container, and OPF.
    let xxe_ch1 = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html [
  <!ENTITY xxe SYSTEM "file:///etc/passwd">
]>
<html><body><p>&xxe;</p></body></html>"#;
    let xxe_epub = build_epub2_archive(xxe_ch1, CompressionMethod::Deflated, &[]);
    assert_eq!(
        parse_epub(&xxe_epub, None)
            .expect_err("chapter XXE must fail")
            .code(),
        ErrorCode::ParseFailed
    );

    let xxe_container = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE container [ <!ENTITY leak SYSTEM "http://169.254.169.254/latest/meta-data/"> ]>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;
    let xxe_container_zip = build_zip(&[
        (
            "mimetype",
            b"application/epub+zip",
            CompressionMethod::Stored,
        ),
        (
            "META-INF/container.xml",
            xxe_container,
            CompressionMethod::Deflated,
        ),
        (
            "OEBPS/content.opf",
            b"<package/>",
            CompressionMethod::Stored,
        ),
    ]);
    assert_eq!(
        parse_epub(&xxe_container_zip, None)
            .expect_err("container.xml XXE must fail")
            .code(),
        ErrorCode::ParseFailed
    );

    let xxe_opf = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE package [ <!ELEMENT package ANY> ]>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0"/>"#;
    let xxe_opf_zip = build_zip(&[
        (
            "mimetype",
            b"application/epub+zip",
            CompressionMethod::Stored,
        ),
        (
            "META-INF/container.xml",
            CONTAINER_XML,
            CompressionMethod::Deflated,
        ),
        ("OEBPS/content.opf", xxe_opf, CompressionMethod::Deflated),
    ]);
    assert_eq!(
        parse_epub(&xxe_opf_zip, None)
            .expect_err("OPF internal DTD subset must fail")
            .code(),
        ErrorCode::ParseFailed
    );

    for bad_xml in [
        "<!ENTITY xxe SYSTEM \"file:///etc/passwd\"><root/>",
        "<!entity lower \"boom\"><root/>",
        "<!DOCTYPE html [ <!ELEMENT p ANY> ]><html/>",
    ] {
        assert_eq!(
            reject_dangerous_xml_dtd(bad_xml)
                .expect_err("dangerous DTD must fail")
                .code(),
            ErrorCode::ParseFailed
        );
    }

    let safe_doctype = concat!(
        "<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.1//EN\" ",
        "\"http://www.w3.org/TR/xhtml11/DTD/xhtml11.dtd\"><html/>",
    );
    assert!(reject_dangerous_xml_dtd(safe_doctype).is_ok());

    // End-to-end import rejects XXE without mutating domain document projections.
    let (_dir, store, cas) = setup_tenant();
    let import_err = import_library_file(
        &store,
        &cas,
        &ImportLibraryFileRequest {
            filename: "xxe.epub".to_string(),
            mime: Some("application/epub+zip".to_string()),
            data_base64: Some(BASE64_STANDARD.encode(&xxe_epub)),
            blob_sha256: None,
            title_override: None,
            author_override: None,
            folder: None,
        },
    )
    .expect_err("import must reject XXE epub");
    assert_eq!(import_err.code(), ErrorCode::ParseFailed);
    assert!(store.snapshot().expect("snapshot").documents.is_empty());
    assert_eq!(
        count_rows(&store, "SELECT COUNT(*) FROM library_document_meta"),
        0
    );
}

#[test]
fn deeply_nested_html_and_active_xss_trackers_are_safely_sanitized() {
    let mut deep_body = String::new();
    for _ in 0..200 {
        deep_body.push_str("<div>");
    }
    deep_body.push_str("<p>Deep leaf survivor 深层安全文本</p>");
    for _ in 0..200 {
        deep_body.push_str("</div>");
    }
    deep_body.push_str(concat!(
        "<script>window.pwned = 1;</script>",
        "<svg onload=\"alert(1)\"><script>boom()</script></svg>",
        "<iframe src=\"https://evil.test/frame\"></iframe>",
        "<img src=\"https://tracker.test/pixel.gif\" alt=\"pixel\"/>",
        "<img src=\"/api/v1/auth/me\" alt=\"root-beacon\"/>",
        "<img src=\"../api/v1/admin/users\" alt=\"rel-beacon\"/>",
        "<img src=\"data:image/svg+xml;base64,PHN2Zy8+\" alt=\"svg-data\"/>",
        "<p onclick=\"steal()\" ",
        "style=\"background:url(https://tracker.test/bg.png)\">Clean paragraph</p>",
        "<a href=\"javascript:alert(2)\">neutral link</a>",
    ));

    let direct = sanitize_book_chapter_html(&deep_body, 0, None, None, None);
    let full_doc =
        format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?><html><body>{deep_body}</body></html>");
    let epub_bytes = build_epub2_archive(full_doc.as_bytes(), CompressionMethod::Deflated, &[]);
    let parsed = parse_epub(&epub_bytes, None).expect("deep HTML epub must parse cleanly");

    for (html, plain) in [
        (direct.content_html.as_str(), direct.plain_text.as_str()),
        (
            parsed.chapters[0].content_html.as_str(),
            parsed.chapters[0].plain_text.as_str(),
        ),
    ] {
        let open_divs = html.matches("<div>").count();
        let close_divs = html.matches("</div>").count();
        assert!(
            open_divs <= MAX_RENDER_DOM_DEPTH,
            "expected <= {MAX_RENDER_DOM_DEPTH} <div> tags, got {open_divs}"
        );
        assert_eq!(open_divs, close_divs, "<div> tags must stay balanced");
        assert!(plain.contains("Deep leaf survivor 深层安全文本"));
        assert!(plain.contains("Clean paragraph"));

        for forbidden in [
            "<script",
            "window.pwned",
            "<svg",
            "onload",
            "alert(",
            "boom(",
            "<iframe",
            "tracker.test",
            "/api/v1/",
            "svg+xml",
            "onclick",
            "style=",
            "javascript:",
        ] {
            assert!(
                !html.contains(forbidden),
                "forbidden payload {forbidden:?} leaked into sanitized HTML"
            );
        }
    }
}

#[test]
fn hardened_pdf_extracts_tj_text_strips_dangerous_actions_and_rejects_deep_nesting() {
    let pdf_bytes = build_multipage_pdf_with_dangerous_actions();

    // Direct strip helper removes /OpenAction, /JS, and /AA, and is idempotent.
    let mut raw_doc = PdfDocument::load_mem(&pdf_bytes).expect("load raw pdf");
    assert_eq!(strip_dangerous_pdf_actions(&mut raw_doc), 3);
    assert_eq!(strip_dangerous_pdf_actions(&mut raw_doc), 0);

    let parsed = parse_pdf(&pdf_bytes, None).expect("parse pdf");
    assert_eq!(parsed.format, LibraryFormat::Pdf);
    assert_eq!(parsed.title, "Hardened PDF Monograph");
    assert_eq!(parsed.author.as_deref(), Some("Barbara Liskov"));
    assert!(parsed.stripped_dangerous_actions > 0);
    assert_eq!(parsed.stripped_dangerous_actions, 3);
    assert_eq!(parsed.chapters.len(), 2);
    assert!(parsed.chapters[0]
        .plain_text
        .contains("First archival PDF page content."));
    assert!(parsed.chapters[1]
        .plain_text
        .contains("Second PDF page via PdfTjSearchToken."));
    assert_eq!(parsed.toc.len(), 2);
    assert_eq!(parsed.toc[0].title, "Page One Outline");
    assert_eq!(parsed.toc[0].chapter_index, 0);
    assert_eq!(parsed.toc[1].title, "Page Two Outline");
    assert_eq!(parsed.toc[1].chapter_index, 1);

    for ch in &parsed.chapters {
        for forbidden in ["app.alert", "pwned", "<script", "JavaScript", "OpenAction"] {
            assert!(!ch.content_html.contains(forbidden));
            assert!(!ch.plain_text.contains(forbidden));
        }
    }

    // End-to-end import into UserStore + CasBlobStore with FTS5 across page 2.
    let (_dir, store, cas) = setup_tenant();
    let imported = import_library_file(
        &store,
        &cas,
        &ImportLibraryFileRequest {
            filename: "monograph.pdf".to_string(),
            mime: Some("application/pdf".to_string()),
            data_base64: Some(BASE64_STANDARD.encode(&pdf_bytes)),
            blob_sha256: None,
            title_override: None,
            author_override: None,
            folder: None,
        },
    )
    .expect("import pdf");
    assert_eq!(imported.meta.format, LibraryFormat::Pdf);
    assert_eq!(imported.meta.total_chapters, 2);
    assert_eq!(imported.meta.linear_chapters, 2);
    assert!(!imported.document.state.is_read);

    for idx in 0..2 {
        let ch = store
            .get_document_chapter(&imported.document.id, idx)
            .expect("get pdf chapter")
            .expect("pdf chapter exists");
        assert_coordinate_invariants(&ch);
    }

    let hits = store
        .search("PdfTjSearchToken", 10)
        .expect("search pdf page 2");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].document_id, imported.document.id);

    // Deeply nested PDF arrays, dictionaries, mixed containers, and strings (> 64 levels).
    let mut array_bomb = b"%PDF-1.7\n1 0 obj\n".to_vec();
    array_bomb.extend_from_slice(&[b'['; 80]);
    array_bomb.extend_from_slice(&[b']'; 80]);
    array_bomb.extend_from_slice(b"\nendobj\n%%EOF");

    let mut dict_bomb = b"%PDF-1.7\n1 0 obj\n".to_vec();
    for _ in 0..80 {
        dict_bomb.extend_from_slice(b"<<");
    }
    for _ in 0..80 {
        dict_bomb.extend_from_slice(b">>");
    }
    dict_bomb.extend_from_slice(b"\nendobj\n%%EOF");

    let mut mixed_bomb = b"%PDF-1.7\n1 0 obj\n".to_vec();
    for _ in 0..35 {
        mixed_bomb.extend_from_slice(b"<<[");
    }
    for _ in 0..35 {
        mixed_bomb.extend_from_slice(b"]>>");
    }
    mixed_bomb.extend_from_slice(b"\nendobj\n%%EOF");

    let mut paren_bomb = b"%PDF-1.7\n1 0 obj\n".to_vec();
    paren_bomb.extend_from_slice(&[b'('; 80]);
    paren_bomb.extend_from_slice(&[b')'; 80]);
    paren_bomb.extend_from_slice(b"\nendobj\n%%EOF");

    for payload in [&array_bomb, &dict_bomb, &mixed_bomb, &paren_bomb] {
        assert_eq!(
            parse_pdf(payload, None)
                .expect_err("deeply nested PDF must fail")
                .code(),
            ErrorCode::ParseFailed
        );
    }

    let import_bomb_err = import_library_file(
        &store,
        &cas,
        &ImportLibraryFileRequest {
            filename: "bomb.pdf".to_string(),
            mime: Some("application/pdf".to_string()),
            data_base64: Some(BASE64_STANDARD.encode(&dict_bomb)),
            blob_sha256: None,
            title_override: None,
            author_override: None,
            folder: None,
        },
    )
    .expect_err("import must reject deeply nested PDF");
    assert_eq!(import_bomb_err.code(), ErrorCode::ParseFailed);
}

#[test]
fn markdown_h1_splitting_unicode_coordinates_and_multichapter_fts5() {
    let md = concat!(
        "# Chapter 1\n\n",
        "星际航行 🚀 与家庭表情 👨‍👩‍👧‍👦 坐标校验。First English sentence.\n\n",
        "```rust\n",
        "# not a heading\n",
        "fn main() {\n",
        "    println!(\"inside backtick fence\");\n",
        "}\n",
        "```\n\n",
        "~~~sh\n",
        "# also not a heading\n",
        "echo ok\n",
        "~~~\n\n",
        "## Subsection 1.1\n\n",
        "<script>alert('xss')</script>\n",
        "<img src=\"https://tracker.test/md-pixel.gif\" alt=\"bad\"/>\n\n",
        "# Chapter 2\n\n",
        "Non-zero chapter payload with HyperbolicMerkleLattice and 量子共识拓扑 🌌。\n\n",
        "# Chapter 3\n\n",
        "Concluding notes carrying FinalArchivalBeacon.\n",
    );

    let (_dir, store, cas) = setup_tenant();
    let imported = import_library_file(
        &store,
        &cas,
        &ImportLibraryFileRequest {
            filename: "handbook.md".to_string(),
            mime: Some("text/markdown".to_string()),
            data_base64: Some(BASE64_STANDARD.encode(md.as_bytes())),
            blob_sha256: None,
            title_override: Some("Systems Handbook".to_string()),
            author_override: Some("Leslie Lamport".to_string()),
            folder: None,
        },
    )
    .expect("import markdown");

    assert_eq!(imported.meta.format, LibraryFormat::Markdown);
    assert_eq!(imported.meta.total_chapters, 3);
    assert_eq!(imported.meta.linear_chapters, 3);
    assert_eq!(imported.document.title, "Systems Handbook");
    assert_eq!(imported.document.author.as_deref(), Some("Leslie Lamport"));
    assert!(!imported.document.state.is_read);
    assert!(imported
        .meta
        .toc
        .iter()
        .any(|entry| entry.title == "Subsection 1.1" && entry.level == 2));

    let doc_id = &imported.document.id;
    let c0 = store
        .get_document_chapter(doc_id, 0)
        .expect("ch0")
        .expect("ch0 exists");
    let c1 = store
        .get_document_chapter(doc_id, 1)
        .expect("ch1")
        .expect("ch1 exists");
    let c2 = store
        .get_document_chapter(doc_id, 2)
        .expect("ch2")
        .expect("ch2 exists");

    assert_eq!(c0.title, "Chapter 1");
    assert_eq!(c1.title, "Chapter 2");
    assert_eq!(c2.title, "Chapter 3");
    assert!(c0.plain_text.contains("# not a heading"));
    assert!(c0.plain_text.contains("# also not a heading"));
    assert!(c0.plain_text.contains('\u{200D}'), "ZWJ must be preserved");
    assert!(!c0.content_html.contains("<script"));
    assert!(!c0.content_html.contains("tracker.test"));

    for ch in [&c0, &c1, &c2] {
        assert_coordinate_invariants(ch);
    }

    // Surrogate-pair emoji make UTF-16 code units exceed Unicode scalar count.
    assert!(c0.plain_text.chars().count() < c0.plain_text.encode_utf16().count());
    assert!(c0.plain_text.encode_utf16().count() < c0.plain_text.len());
    let b0 = block_text(&c0.plain_text, &c0.coordinates, 0).expect("block 0");
    let b1 = block_text(&c0.plain_text, &c0.coordinates, 1).expect("block 1");
    assert_eq!(b0, "Chapter 1");
    assert_eq!(
        b1,
        "星际航行 🚀 与家庭表情 👨‍👩‍👧‍👦 坐标校验。First English sentence."
    );
    assert_ne!(block_sha256(&b0), block_sha256(&b1));
    assert_eq!(
        reanchor_quote_coordinates(&c0.plain_text, &c0.coordinates, "First English sentence."),
        Some((1, 2, 1, 2))
    );

    // FTS5 trigram indexing and short LIKE fallback match non-zero chapters.
    for query in [
        "HyperbolicMerkleLattice",
        "量子共识拓扑",
        "FinalArchivalBeacon",
        "拓扑",
    ] {
        let hits = store.search(query, 10).expect("search query");
        assert_eq!(hits.len(), 1, "expected 1 hit for query {query:?}");
        assert_eq!(hits[0].document_id, *doc_id);
    }
    assert!(store
        .search("NonExistentSearchTokenXYZ", 10)
        .expect("empty search")
        .is_empty());
}

#[test]
fn rfc822_eml_newsletter_decodes_headers_qp_inlines_cid_and_is_idempotent() {
    let subject_b64 = BASE64_STANDARD.encode("双栖阅读周刊 #42");
    let from_b64 = BASE64_STANDARD.encode("Lumi 编辑部");
    let png_b64 = BASE64_STANDARD.encode(TINY_1X1_PNG);
    let svg_b64 = BASE64_STANDARD.encode(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>");

    let raw_eml = format!(
        "Message-ID: <issue-42@newsletter.lumi.test>\r\n\
         Date: Mon, 07 Dec 2026 10:00:00 +0000\r\n\
         From: =?UTF-8?B?{from_b64}?= <editor@lumi.test>\r\n\
         Subject: =?UTF-8?B?{subject_b64}?= =?UTF-8?Q?_Digest=3A_Rust?=\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/related; boundary=\"rel_bound_42\"\r\n\
         \r\n\
         --rel_bound_42\r\n\
         Content-Type: multipart/alternative; boundary=\"alt_bound_42\"\r\n\
         \r\n\
         --alt_bound_42\r\n\
         Content-Type: text/plain; charset=UTF-8\r\n\
         Content-Transfer-Encoding: 8bit\r\n\
         \r\n\
         Fallback plain body.\r\n\
         --alt_bound_42\r\n\
         Content-Type: text/html; charset=UTF-8\r\n\
         Content-Transfer-Encoding: quoted-printable\r\n\
         \r\n\
         <div>\r\n\
           <h1>Issue 42</h1>\r\n\
           <p>Archival news=\r\n\
         letter delivery =E2=80=94 verified with QP=3Dtrue. =\r\n\
         NewsletterUniqueToken.</p>\r\n\
           <img width=3D\"1\" height=3D\"1\" \
         src=3D\"https://tracker.lumi.test/pixel.gif?id=3D42\" alt=3D\"\"/>\r\n\
           <img src=3D\"../api/v1/auth/me\" alt=3D\"beacon\"/>\r\n\
           <img src=3D\"cid:hero-logo@lumi.test\" alt=3D\"Hero Logo\"/>\r\n\
           <img src=3D\"cid:evil-svg@lumi.test\" alt=3D\"Evil SVG\"/>\r\n\
           <a href=3D\"https://lumirss.example/issue-42\">Read online</a>\r\n\
           <a href=3D\"javascript:alert(1)\">Bad link</a>\r\n\
           <script>stealCookies()</script>\r\n\
           <svg onload=3D\"alert(2)\"></svg>\r\n\
         </div>\r\n\
         --alt_bound_42--\r\n\
         --rel_bound_42\r\n\
         Content-Type: image/png; name=\"logo.png\"\r\n\
         Content-Transfer-Encoding: base64\r\n\
         Content-ID: <hero-logo@lumi.test>\r\n\
         \r\n\
         {png_b64}\r\n\
         --rel_bound_42\r\n\
         Content-Type: image/svg+xml; name=\"evil.svg\"\r\n\
         Content-Transfer-Encoding: base64\r\n\
         Content-ID: <evil-svg@lumi.test>\r\n\
         \r\n\
         {svg_b64}\r\n\
         --rel_bound_42--\r\n"
    );
    let raw_bytes = raw_eml.as_bytes();
    let expected_png_uri = format!("data:image/png;base64,{png_b64}");

    let parsed = parse_rfc822_eml(raw_bytes).expect("parse eml");
    assert_eq!(parsed.subject, "双栖阅读周刊 #42 Digest: Rust");
    assert_eq!(parsed.from_author.as_deref(), Some("Lumi 编辑部"));
    assert_eq!(
        parsed.message_id.as_deref(),
        Some("issue-42@newsletter.lumi.test")
    );
    assert_eq!(parsed.published_at, Some(1_796_637_600_000));
    assert!(parsed.plain_text.contains(
        "Archival newsletter delivery \u{2014} verified with QP=true. NewsletterUniqueToken."
    ));
    assert!(parsed.content_html.contains(&expected_png_uri));
    assert!(parsed.content_html.contains("rel=\"noopener noreferrer\""));
    for forbidden in [
        "tracker.lumi.test",
        "/api/v1/",
        "svg+xml",
        "<script",
        "stealCookies",
        "<svg",
        "onload",
        "javascript:",
    ] {
        assert!(!parsed.content_html.contains(forbidden));
    }

    // Command generation is deterministic across repeated runs.
    let opts = NewsletterImportOptions {
        blob_sha256: Some(sha256_hex(raw_bytes)),
        blob_bytes: Some(raw_bytes.len() as u64),
        ..NewsletterImportOptions::default()
    };
    let (meta_1, cmds_1) = build_newsletter_import_batch(&parsed, &opts).expect("batch 1");
    let (meta_2, cmds_2) = build_newsletter_import_batch(&parsed, &opts).expect("batch 2");
    assert_eq!(meta_1, meta_2);
    assert_eq!(
        serde_json::to_string(&cmds_1).expect("json 1"),
        serde_json::to_string(&cmds_2).expect("json 2")
    );

    // Import twice via import_library_file and verify idempotent single document + preserved state.
    let (_dir, store, cas) = setup_tenant();
    let req = ImportLibraryFileRequest {
        filename: "issue-42.eml".to_string(),
        mime: Some("message/rfc822".to_string()),
        data_base64: Some(BASE64_STANDARD.encode(raw_bytes)),
        blob_sha256: None,
        title_override: None,
        author_override: None,
        folder: None,
    };

    let first = import_library_file(&store, &cas, &req).expect("first eml import");
    assert_eq!(first.meta.format, LibraryFormat::Email);
    assert_eq!(first.meta.total_chapters, 1);
    assert_eq!(first.meta.linear_chapters, 1);
    let ch_first = store
        .get_document_chapter(&first.document.id, 0)
        .expect("ch0 first")
        .expect("ch0 exists");
    assert_coordinate_invariants(&ch_first);

    // Star the document before re-importing; honest state must survive idempotent re-import.
    store
        .commit_events(
            EventActor::User,
            &[DomainCommand::SetDocumentState {
                document_id: first.document.id.clone(),
                is_read: None,
                is_starred: Some(true),
                read_later: None,
                progress_observed_at: None,
                cursor: None,
                rule_id: None,
            }],
        )
        .expect("star newsletter");

    let second = import_library_file(&store, &cas, &req).expect("second eml import");
    assert_eq!(second.document.id, first.document.id);
    assert_eq!(second.meta.revision_id, first.meta.revision_id);
    assert_eq!(second.blob_sha256, first.blob_sha256);
    assert_eq!(second.document.title, first.document.title);
    assert_eq!(second.document.published_at, first.document.published_at);
    assert_eq!(second.document.created_at, first.document.created_at);
    assert!(second.document.state.is_starred);
    assert!(!second.document.state.is_read);
    assert_eq!(store.snapshot().expect("snapshot").documents.len(), 1);
    assert_eq!(
        store
            .list_document_chapter_summaries(&first.document.id)
            .expect("summaries")
            .len(),
        1
    );
    let ch_second = store
        .get_document_chapter(&first.document.id, 0)
        .expect("ch0 second")
        .expect("ch0 exists");
    assert_eq!(ch_first, ch_second);

    let hits = store
        .search("NewsletterUniqueToken", 10)
        .expect("search eml");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].document_id, first.document.id);
}

#[test]
fn multipart_chapter_slicing_random_permutation_replay_and_rebuild_convergence() {
    const PARA_BODY: &str = concat!(
        "双栖长文验证 \"quoted\" \\\\ path — 🚀 👨‍👩‍👧‍👦 deterministic slicing. ",
        "第二句包含中文标点、English clauses，以及多字节坐标校验！ ",
        "Third sentence exercises UTF-8 scalar offsets across chunk seams. ",
        "第四句确保随机乱序重放与重建投影达到百分之百字节级一致。"
    );

    let mut md = String::from("# Prologue\n\nOpening note with OriginPrologueToken。\n\n");
    md.push_str("# Giant Chapter\n\n");
    for idx in 0..900usize {
        let marker = match idx {
            0 => " GiantChapterStartMarker",
            450 => " 巨型章节中段锚点",
            899 => " GiantChapterTailMarker",
            _ => "",
        };
        writeln!(md, "段落{idx:04}：{PARA_BODY}{marker}").expect("append paragraph");
        md.push('\n');
    }
    md.push_str("# Epilogue\n\nClosing remarks with EpilogueConvergenceMarker。\n");

    let mut book = parse_markdown(&md, Some("Giant Convergence Monograph")).expect("parse md");
    assert_eq!(book.chapters.len(), 3);
    assert!(
        book.chapters[1].plain_text.len() > 250 * 1024,
        "giant chapter plain_text must exceed 250 KiB (got {} bytes)",
        book.chapters[1].plain_text.len()
    );
    assert!(
        book.chapters[1].content_html.len() > 250 * 1024,
        "giant chapter content_html must exceed 250 KiB (got {} bytes)",
        book.chapters[1].content_html.len()
    );

    // Append a nonlinear footnote chapter to exercise mixed linear + nonlinear replay.
    let note_plain = normalize_plain_text("NonlinearFootnoteMarker: 尾注一致性校验文本。");
    let note_html = format!("<aside id=\"fn_tail\"><p>{note_plain}</p></aside>");
    let note_sha = chapter_content_sha256(&note_plain);
    let note_coords = build_coordinates(3, &note_plain);
    book.chapters.push(ParsedChapter {
        chapter_index: 3,
        title: "Footnotes".to_string(),
        content_html: note_html,
        plain_text: note_plain,
        content_sha256: note_sha,
        is_nonlinear: true,
        source_href: Some("notes.xhtml".to_string()),
        chapter_key: "md:note:3".to_string(),
        coordinates: note_coords,
    });

    let doc_id = "doc_m3_giant_book";
    let blob_sha = sha256_hex(md.as_bytes());
    let (built_meta, commands) = build_import_commands(
        doc_id,
        None,
        Some(blob_sha),
        Some("text/markdown".to_string()),
        Some(md.len() as u64),
        1_733_600_000_000,
        &book,
    )
    .expect("build import commands");

    assert_eq!(built_meta.total_chapters, 4);
    assert_eq!(built_meta.linear_chapters, 3);

    // Verify per-event <= 192 KiB cap and exact ""-join reconstruction for giant Chapter 1.
    let mut ch1_parts_seen = 0u32;
    let mut ch1_total_parts = 0u32;
    let mut joined_html = String::new();
    let mut joined_plain = String::new();
    for cmd in &commands {
        let cmd_json = serde_json::to_string(cmd).expect("serialize cmd");
        assert!(
            cmd_json.len() <= MAX_SINGLE_EVENT_JSON_BYTES,
            "command JSON {} exceeds 192 KiB cap",
            cmd_json.len()
        );
        if let DomainCommand::AttachLibraryChapter {
            chapter_index: 1,
            part_index,
            total_parts,
            content_html_part,
            plain_text_part,
            expected_chapter_sha256,
            expected_char_count,
            ..
        } = cmd
        {
            assert_eq!(*part_index, ch1_parts_seen);
            ch1_total_parts = *total_parts;
            assert_eq!(
                expected_chapter_sha256.as_deref(),
                Some(book.chapters[1].content_sha256.as_str())
            );
            assert_eq!(
                *expected_char_count,
                Some(book.chapters[1].plain_text.chars().count() as u32)
            );
            joined_html.push_str(content_html_part);
            joined_plain.push_str(plain_text_part);
            ch1_parts_seen += 1;
        }
    }
    assert_eq!(ch1_parts_seen, ch1_total_parts);
    assert!(
        ch1_total_parts >= 3,
        "expected >= 3 parts for >250 KiB chapter, got {ch1_total_parts}"
    );
    assert_eq!(joined_plain, book.chapters[1].plain_text);
    assert_eq!(joined_html, book.chapters[1].content_html);

    let (_dir_a, store_a, cas_a) = setup_tenant();
    cas_a
        .put_verified_bytes(&store_a, md.as_bytes(), "text/markdown")
        .expect("store blob");
    let committed = store_a
        .commit_events(EventActor::User, &commands)
        .expect("commit giant book");
    assert_eq!(committed.applied_events.len(), commands.len());

    let (pulled_events, raw_commands) = pull_all_events(&store_a);
    assert_eq!(pulled_events.len(), commands.len());
    assert_eq!(raw_commands.len(), pulled_events.len());
    for ev in &pulled_events {
        let ev_json = serde_json::to_string(ev).expect("serialize event");
        assert!(
            ev_json.len() <= MAX_SINGLE_EVENT_JSON_BYTES,
            "event JSON {} exceeds 192 KiB cap",
            ev_json.len()
        );
    }

    let queries = [
        "OriginPrologueToken",
        "GiantChapterStartMarker",
        "巨型章节中段锚点",
        "GiantChapterTailMarker",
        "EpilogueConvergenceMarker",
        "NonlinearFootnoteMarker",
    ];

    let expected_doc_json = serde_json::to_string(
        &store_a
            .get_document(doc_id)
            .expect("get doc a")
            .expect("doc a exists"),
    )
    .expect("doc a json");
    let expected_meta = store_a
        .get_library_document_meta(doc_id)
        .expect("get meta a")
        .expect("meta a exists");
    let expected_meta_bytes = serde_json::to_vec(&expected_meta).expect("meta a json");
    let expected_chapters: Vec<DocumentChapterView> = (0..4)
        .map(|idx| {
            let ch = store_a
                .get_document_chapter(doc_id, idx)
                .expect("get ch a")
                .expect("ch a exists");
            assert_coordinate_invariants(&ch);
            assert_eq!(ch.plain_text, book.chapters[idx as usize].plain_text);
            assert_eq!(ch.content_html, book.chapters[idx as usize].content_html);
            assert_eq!(
                ch.content_sha256,
                book.chapters[idx as usize].content_sha256
            );
            assert_eq!(ch.coordinates, book.chapters[idx as usize].coordinates);
            ch
        })
        .collect();
    let expected_search: Vec<String> = queries
        .iter()
        .map(|q| {
            let hits = store_a.search(q, 10).expect("search a");
            assert_eq!(hits.len(), 1, "expected 1 FTS hit for {q}");
            assert_eq!(hits[0].document_id, doc_id);
            serde_json::to_string(&hits).expect("hits json")
        })
        .collect();

    // Build deterministic pseudo-random permutation ensuring AttachLibraryChapter parts arrive
    // out-of-order AND strictly before & after ImportLibraryDocument.
    let mut shuffled = pulled_events.clone();
    deterministic_shuffle(&mut shuffled, 0x4C55_4D49_4D33_0042);
    let import_pos = shuffled
        .iter()
        .position(|ev| matches!(ev.command, DomainCommand::ImportLibraryDocument { .. }))
        .expect("import event present");
    if import_pos < 2 || import_pos + 1 >= shuffled.len() {
        let target = shuffled.len() / 2;
        shuffled.swap(import_pos, target);
    }
    let ch1_positions: Vec<(usize, u32)> = shuffled
        .iter()
        .enumerate()
        .filter_map(|(pos, ev)| match ev.command {
            DomainCommand::AttachLibraryChapter {
                chapter_index: 1,
                part_index,
                ..
            } => Some((pos, part_index)),
            _ => None,
        })
        .collect();
    let ch1_part_order: Vec<u32> = ch1_positions.iter().map(|&(_, p)| p).collect();
    let sorted_order: Vec<u32> = (0..ch1_total_parts).collect();
    if ch1_part_order == sorted_order {
        shuffled.swap(ch1_positions[0].0, ch1_positions[1].0);
    }

    let final_import_pos = shuffled
        .iter()
        .position(|ev| matches!(ev.command, DomainCommand::ImportLibraryDocument { .. }))
        .expect("import event present");
    assert!(
        final_import_pos >= 2 && final_import_pos + 1 < shuffled.len(),
        "ImportLibraryDocument must be preceded and followed by chapter parts"
    );
    let final_ids: HashSet<&str> = shuffled.iter().map(|ev| ev.event_id.as_str()).collect();
    assert_eq!(final_ids.len(), pulled_events.len());

    // Also test fully reversed arrival (every AttachLibraryChapter arrives BEFORE Import).
    let mut reversed = pulled_events.clone();
    reversed.reverse();
    assert!(matches!(
        reversed.last().expect("last").command,
        DomainCommand::ImportLibraryDocument { .. }
    ));

    let assert_store_matches = |label: &str, store: &UserStore| {
        let doc = store
            .get_document(doc_id)
            .expect("get doc")
            .expect("doc exists");
        assert_eq!(
            serde_json::to_string(&doc).expect("doc json"),
            expected_doc_json,
            "{label}: DocumentView diverged"
        );
        let meta = store
            .get_library_document_meta(doc_id)
            .expect("get meta")
            .expect("meta exists");
        assert_eq!(meta, expected_meta, "{label}: LibraryDocumentMeta diverged");
        assert_eq!(
            serde_json::to_vec(&meta).expect("meta json"),
            expected_meta_bytes,
            "{label}: LibraryDocumentMeta bytes diverged"
        );
        for (idx, exp_ch) in expected_chapters.iter().enumerate() {
            let actual_ch = store
                .get_document_chapter(doc_id, idx as u32)
                .expect("get chapter")
                .expect("chapter exists");
            assert_eq!(actual_ch.plain_text, exp_ch.plain_text);
            assert_eq!(actual_ch.content_html, exp_ch.content_html);
            assert_eq!(actual_ch.content_sha256, exp_ch.content_sha256);
            assert_eq!(actual_ch.coordinates, exp_ch.coordinates);
            assert_eq!(&actual_ch, exp_ch, "{label}: chapter {idx} diverged");
        }
        for (query, exp_hits_json) in queries.iter().zip(expected_search.iter()) {
            let hits = store.search(query, 10).expect("search");
            assert_eq!(
                &serde_json::to_string(&hits).expect("hits json"),
                exp_hits_json,
                "{label}: FTS5 hits diverged for {query:?}"
            );
        }
    };

    let (_dir_b, store_b, _) = setup_tenant();
    let applied_shuf = store_b
        .apply_remote_events_with_raw(&shuffled, Some(&raw_commands))
        .expect("apply shuffled events");
    assert_eq!(applied_shuf.accepted, pulled_events.len());
    assert!(
        applied_shuf.rejected.is_empty(),
        "{:?}",
        applied_shuf.rejected
    );
    assert_store_matches("store_b shuffled (live)", &store_b);

    // Re-applying identical shuffled batch is an idempotent no-op.
    let reapplied = store_b
        .apply_remote_events_with_raw(&shuffled, Some(&raw_commands))
        .expect("reapply shuffled events");
    assert_eq!(reapplied.accepted, 0);
    assert!(reapplied.rejected.is_empty());

    let (_dir_r, store_rev, _) = setup_tenant();
    let applied_rev = store_rev
        .apply_remote_events_with_raw(&reversed, Some(&raw_commands))
        .expect("apply reversed events");
    assert_eq!(applied_rev.accepted, pulled_events.len());
    assert!(
        applied_rev.rejected.is_empty(),
        "{:?}",
        applied_rev.rejected
    );
    assert_store_matches("store_rev reversed (live)", &store_rev);

    // Run rebuild_projections() on origin and both out-of-order replicas.
    for (label, store) in [
        ("store_a rebuilt", &store_a),
        ("store_b shuffled rebuilt", &store_b),
        ("store_rev reversed rebuilt", &store_rev),
    ] {
        let report = store.rebuild_projections().expect("rebuild projections");
        assert_eq!(report.replayed_events, pulled_events.len() as i64);
        assert_eq!(report.documents_count, 1);
        assert_store_matches(label, store);
    }
}
