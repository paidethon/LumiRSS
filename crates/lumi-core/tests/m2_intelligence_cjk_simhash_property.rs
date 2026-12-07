//! Property checks for on-device mixed-script intelligence.
//!
//! `tokenize_mixed` emits overlapping bigrams for a contiguous CJK run (Unified,
//! Extension A, Hiragana, Katakana, and Hangul share one class) and keeps a
//! one-character run. Latin tokens are lowercased, exact-match stopwords are
//! dropped, and a longest-suffix stemmer runs only when three characters remain.
//! Simhash stays inside a Hamming band of 12 for syndicate boilerplate and
//! sentence reordering, and unrelated topics stay above 14. Clustering refuses
//! same-source follow-ups and copies outside the inclusive 72-hour window.
//! Anti-bubble scores are finite values in `[0.0, 100.0]`.

#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::iter;
use std::time::{Duration, Instant};

use lumi_core::intelligence::{
    cluster_cross_source_stories, compute_document_simhash, hamming_distance_u64,
    rerank_anti_bubble, tokenize_mixed, ClusteredDocumentEntry, RankableDocument,
};

const T0: i64 = 1_700_000_000_000;
const HOUR_MS: i64 = 3_600_000;
const WINDOW_MS: i64 = 72 * HOUR_MS;
const NEAR_DUPLICATE_MAX: u32 = 12;
const UNRELATED_MIN: u32 = 15;
const SCORE_MAX: f64 = 100.0;

const ENGLISH_STOPWORDS: &[&str] = &[
    "the", "and", "for", "with", "that", "this", "from", "are", "was", "were", "have", "has",
    "had", "not", "but", "you", "all", "can", "her", "his", "its", "our", "out", "who", "will",
    "into", "about", "after", "over",
];

const WIRE_TITLE: &str = "Federal Reserve holds interest rates steady";
const WIRE_BODY: &str = "Rates stayed unchanged across the desk copy.";
const BILINGUAL_TITLE: &str = "端侧人工智能模型 Rust2024 sqlite3 发布";
const BILINGUAL_SUMMARY: &str = "本地推理保持离线可复现";
const BILINGUAL_PLAIN: &str =
    "The on-device model runs beside sqlite wal. 人工智能大模型持续推理。";

const RUST_INTEREST: &[&str] = &[
    "rustlang",
    "borrow",
    "checker",
    "ownership",
    "sqlite",
    "walmode",
];
const GOSSIP_INTEREST: &[&str] = &[
    "celebrity",
    "premiere",
    "wardrobe",
    "scandal",
    "handbag",
    "tourbus",
];

fn article(
    id: &str,
    source: &str,
    title: &str,
    summary: &str,
    plain_text: &str,
    published_at: i64,
) -> RankableDocument {
    RankableDocument {
        id: id.to_string(),
        source_id: Some(source.to_string()),
        source_title: Some(format!("{source} wire")),
        canonical_url: Some(format!("https://{source}.example/{id}")),
        title: title.to_string(),
        summary: summary.to_string(),
        plain_text: plain_text.to_string(),
        published_at,
        is_read: false,
        is_starred: false,
        simhash: None,
    }
}

fn expect_tokens(text: &str, expected: &[&str]) {
    let actual = tokenize_mixed(text);
    let wanted: Vec<String> = expected.iter().copied().map(str::to_string).collect();
    assert_eq!(actual, wanted, "tokens for {text}");
}

fn simhash_distance(left_title: &str, left_body: &str, right_title: &str, right_body: &str) -> u32 {
    hamming_distance_u64(
        compute_document_simhash(left_title, left_body),
        compute_document_simhash(right_title, right_body),
    )
}

fn topic_body(blurb: &str, marker: &str) -> String {
    let repeated = format!("{marker} ").repeat(120);
    format!("{blurb} {repeated}")
}

fn pad_chars(text: &str, chars: usize) -> String {
    let width = text.chars().count();
    if width >= chars {
        return text.to_string();
    }
    let extra = chars - width;
    let mut padded = String::with_capacity(text.len() + extra);
    padded.push_str(text);
    padded.extend(iter::repeat_n(' ', extra));
    padded
}

fn interest_copy(words: &[&str]) -> (String, String) {
    let title = words.join(" ");
    let repeated = iter::repeat_n(title.as_str(), 8)
        .collect::<Vec<_>>()
        .join(" ");
    let body = pad_chars(&repeated, 4_000);
    (title, body)
}

fn shared_wire_summary() -> String {
    (0..40)
        .map(|index| format!("term{index:02}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn lead_ids(entries: &[ClusteredDocumentEntry]) -> Vec<&str> {
    entries.iter().map(|entry| entry.lead_id.as_str()).collect()
}

fn duplicate_ids(entry: &ClusteredDocumentEntry) -> Vec<&str> {
    match &entry.cluster {
        Some(cluster) => cluster
            .duplicates
            .iter()
            .map(|item| item.document_id.as_str())
            .collect(),
        None => Vec::new(),
    }
}

fn position_of(ranked: &[(String, f64)], id: &str) -> usize {
    ranked
        .iter()
        .position(|(doc_id, _)| doc_id == id)
        .expect(id)
}

fn assert_bounded_ranking(ranked: &[(String, f64)]) {
    assert!(!ranked.is_empty());
    for (_, score) in ranked {
        assert!(score.is_finite(), "score {score}");
        assert!(*score >= 0.0, "score {score}");
        assert!(*score <= SCORE_MAX, "score {score}");
    }
    for pair in ranked.windows(2) {
        assert!(pair[0].1.total_cmp(&pair[1].1) != Ordering::Less);
    }
}

fn assert_same_ranking(left: &[(String, f64)], right: &[(String, f64)]) {
    assert_eq!(left.len(), right.len());
    for (index, (lhs, rhs)) in left.iter().zip(right).enumerate() {
        assert_eq!(lhs.0, rhs.0, "id at {index}");
        assert!(
            lhs.1.total_cmp(&rhs.1) == Ordering::Equal,
            "score at {index}"
        );
    }
}

fn bilingual_firehose(count: usize) -> Vec<RankableDocument> {
    (0..count)
        .map(|index| {
            let source = index % 10;
            article(
                &format!("d{index:04}"),
                &format!("s{source}"),
                BILINGUAL_TITLE,
                BILINGUAL_SUMMARY,
                BILINGUAL_PLAIN,
                T0,
            )
        })
        .collect()
}

#[test]
fn tokenize_cjk_bigrams_and_kana_hangul_scripts() {
    expect_tokens(
        "人工智能大模型",
        &["人工", "工智", "智能", "能大", "大模", "模型"],
    );
    expect_tokens("猫", &["猫"]);
    expect_tokens("智", &["智"]);
    expect_tokens("かな", &["かな"]);
    expect_tokens("あ", &["あ"]);
    expect_tokens("カタカナ", &["カタ", "タカ", "カナ"]);
    expect_tokens("ア", &["ア"]);
    expect_tokens("한글", &["한글"]);
    expect_tokens("한", &["한"]);
    expect_tokens("한국어", &["한국", "국어"]);
    expect_tokens("㐀", &["㐀"]);
    expect_tokens("㐀㐁", &["㐀㐁"]);
    // Hiragana, katakana, and hangul share one CJK class, so a contiguous mix is one run.
    expect_tokens("かなカタ한글", &["かな", "なカ", "カタ", "タ한", "한글"]);
    expect_tokens("A中B", &["a", "中", "b"]);
    expect_tokens("AI革命", &["ai", "革命"]);
    expect_tokens(
        "人工智能，大模型",
        &["人工", "工智", "智能", "大模", "模型"],
    );
    expect_tokens("甲尾", &["甲尾"]);
    expect_tokens("尾", &["尾"]);
    expect_tokens(
        BILINGUAL_TITLE,
        &[
            "端侧", "侧人", "人工", "工智", "智能", "能模", "模型", "rust2024", "sqlite3", "发布",
        ],
    );
    expect_tokens(
        BILINGUAL_SUMMARY,
        &[
            "本地", "地推", "推理", "理保", "保持", "持离", "离线", "线可", "可复", "复现",
        ],
    );
    // English function words drop; CJK function characters stay indexable grams.
    expect_tokens("的", &["的"]);
    expect_tokens("了", &["了"]);
    expect_tokens("是", &["是"]);
    expect_tokens("的是", &["的是"]);
    expect_tokens(
        "the 人工智能 and universities",
        &["人工", "工智", "智能", "universiti"],
    );
}

#[test]
fn tokenize_stops_after_32768_scalars() {
    let mut text = "甲".repeat(32_768);
    text.push('尾');
    let tokens = tokenize_mixed(&text);
    assert_eq!(tokens.len(), 32_767);
    assert!(tokens.iter().all(|token| token == "甲甲"));
}

#[test]
fn tokenize_stems_stopwords_tech_tokens_and_ignores_punctuation() {
    // Longest listed suffix wins, and only when three or more characters remain.
    // "er" and "y" are not stripped, so "runner" and "university" stay intact.
    let stems = [
        ("running", &["runn"][..]),
        ("runs", &["run"][..]),
        ("runner", &["runner"][..]),
        ("universities", &["universiti"][..]),
        ("university", &["university"][..]),
        ("governments", &["govern"][..]),
        ("government", &["govern"][..]),
        ("INFORMATION", &["informa"][..]),
        ("happiness", &["happi"][..]),
        ("quickly", &["quick"][..]),
        ("walked", &["walk"][..]),
    ];
    for (text, expected) in stems {
        expect_tokens(text, expected);
    }
    expect_tokens(
        "The governments and the government were running",
        &["govern", "govern", "runn"],
    );

    for word in ENGLISH_STOPWORDS {
        expect_tokens(word, &[]);
    }
    expect_tokens(&ENGLISH_STOPWORDS.join(" "), &[]);
    expect_tokens("to", &["to"]);
    expect_tokens("out", &[]);
    expect_tokens("output", &["output"]);
    expect_tokens("can", &[]);
    expect_tokens("canary", &["canary"]);
    expect_tokens("into", &[]);
    expect_tokens("internal", &["internal"]);

    expect_tokens("7", &[]);
    expect_tokens("42", &["42"]);
    expect_tokens("Rust2024", &["rust2024"]);
    expect_tokens("GPT4", &["gpt4"]);
    expect_tokens("SQLite3", &["sqlite3"]);
    expect_tokens("IPv6", &["ipv6"]);
    expect_tokens("GPT-4", &["gpt"]);
    expect_tokens(
        "The rust2024 gpt4 sqlite3 and ipv6",
        &["rust2024", "gpt4", "sqlite3", "ipv6"],
    );
    expect_tokens("(rust2024)", &["rust2024"]);

    let clean = ["runn", "hors", "sqlite3"];
    expect_tokens("running horses sqlite3", &clean);
    expect_tokens("Running, horses! sqlite3?", &clean);
    expect_tokens("\"running\" horses sqlite3", &clean);
    expect_tokens("running\thorses\nsqlite3", &clean);
    expect_tokens("<p>Running horses</p>", &["p", "runn", "hors", "p"]);
    expect_tokens("Running&amp;horses", &["runn", "amp", "hors"]);
    expect_tokens(
        BILINGUAL_PLAIN,
        &[
            "on", "device", "model", "run", "beside", "sqlite", "wal", "人工", "工智", "智能",
            "能大", "大模", "模型", "型持", "持续", "续推", "推理",
        ],
    );

    let noisy = "<div>人工智能，大模型</div> Running &amp; GPT4!!!";
    assert_eq!(tokenize_mixed(noisy), tokenize_mixed(noisy));
}

#[test]
fn simhash_is_deterministic_and_stable_under_syndicate_edits() {
    let title = "本地设备完成大模型推理";
    let body = format!(
        "人工智能系统在本地设备上完成推理。{}",
        "luminance ".repeat(180)
    );
    let hash = compute_document_simhash(title, &body);
    assert_eq!(hamming_distance_u64(hash, hash), 0);
    assert!((0..8).all(|_| compute_document_simhash(title, &body) == hash));

    let prefixed_title = format!("【快讯】{title}");
    let suffixed_body = format!("{body}（记者 张三 报道）");
    assert_ne!(title, prefixed_title);
    assert_ne!(body, suffixed_body);
    assert!(simhash_distance(&prefixed_title, &body, title, &body) <= NEAR_DUPLICATE_MAX);
    assert!(simhash_distance(title, &body, title, &suffixed_body) <= NEAR_DUPLICATE_MAX);
    assert!(simhash_distance(&prefixed_title, &suffixed_body, title, &body) <= NEAR_DUPLICATE_MAX);

    let swap_title = "多段编译笔记";
    let closing = "luminance ".repeat(160);
    let first = "Compiler pipelines lower MIR into LLVM. ";
    let second = "Borrow checking rejects aliased mutable captures. ";
    let third = "美联储维持政策利率不变。";
    let forward = format!("{first}{second}{third}{closing}");
    let swap_one = format!("{second}{first}{third}{closing}");
    let swap_two = format!("{third}{second}{first}{closing}");
    assert_ne!(forward, swap_one);
    assert_ne!(forward, swap_two);
    assert!(simhash_distance(swap_title, &forward, swap_title, &swap_one) <= NEAR_DUPLICATE_MAX);
    assert!(simhash_distance(swap_title, &forward, swap_title, &swap_two) <= NEAR_DUPLICATE_MAX);
}

#[test]
fn simhash_unrelated_topics_stay_far_apart() {
    let rust_title = "Rust compiler internals";
    let sea_title = "Marine biology survey";
    let bank_title = "Central bank monetary policy";
    let rust_body = topic_body("Compiler internals lower MIR through LLVM.", "rustc");
    let sea_body = topic_body("Kelp forests shelter coastal fish and plankton.", "kelp");
    let bank_body = topic_body("Open market desks adjust the policy rate.", "monetary");

    assert_eq!(
        simhash_distance(rust_title, &rust_body, rust_title, &rust_body),
        0
    );
    let rust_sea = simhash_distance(rust_title, &rust_body, sea_title, &sea_body);
    let rust_bank = simhash_distance(rust_title, &rust_body, bank_title, &bank_body);
    let sea_bank = simhash_distance(sea_title, &sea_body, bank_title, &bank_body);
    assert!(rust_sea >= UNRELATED_MIN, "rust/marine {rust_sea}");
    assert!(rust_bank >= UNRELATED_MIN, "rust/policy {rust_bank}");
    assert!(sea_bank >= UNRELATED_MIN, "marine/policy {sea_bank}");
    assert_eq!(
        rust_sea,
        simhash_distance(sea_title, &sea_body, rust_title, &rust_body)
    );
    assert_eq!(
        rust_bank,
        simhash_distance(bank_title, &bank_body, rust_title, &rust_body)
    );
}

#[test]
fn cluster_same_source_followups_never_collapse() {
    // Both copies sit inside 72 hours. Source identity is what keeps them apart.
    let docs = vec![
        article("follow-early", "desk", WIRE_TITLE, "", WIRE_BODY, T0),
        article(
            "follow-later",
            "desk",
            WIRE_TITLE,
            "",
            WIRE_BODY,
            T0 + 2 * HOUR_MS,
        ),
        article(
            "other-wire",
            "broadcast",
            WIRE_TITLE,
            "",
            WIRE_BODY,
            T0 + HOUR_MS,
        ),
    ];
    let clustered = cluster_cross_source_stories(&docs);
    assert_eq!(lead_ids(&clustered), vec!["follow-early", "follow-later"]);
    assert_eq!(duplicate_ids(&clustered[0]), vec!["other-wire"]);
    let cross = clustered[0].cluster.as_ref().expect("cross-source copy");
    assert_eq!(cross.duplicate_count, 1);
    assert_eq!(cross.duplicates[0].source_id.as_deref(), Some("broadcast"));
    assert!(clustered[1].cluster.is_none());
}

#[test]
fn cluster_rejects_copies_outside_the_seventy_two_hour_window() {
    // Exactly 72 hours still matches. One millisecond past the window does not.
    let edge = cluster_cross_source_stories(&[
        article("early", "wire-a", WIRE_TITLE, "", WIRE_BODY, T0),
        article("edge", "wire-b", WIRE_TITLE, "", WIRE_BODY, T0 + WINDOW_MS),
    ]);
    assert_eq!(lead_ids(&edge), vec!["early"]);
    assert_eq!(duplicate_ids(&edge[0]), vec!["edge"]);

    let stale = cluster_cross_source_stories(&[
        article("early", "wire-a", WIRE_TITLE, "", WIRE_BODY, T0),
        article(
            "late",
            "wire-b",
            WIRE_TITLE,
            "",
            WIRE_BODY,
            T0 + WINDOW_MS + 1,
        ),
    ]);
    assert_eq!(lead_ids(&stale), vec!["early", "late"]);
    assert!(stale.iter().all(|entry| entry.cluster.is_none()));
}

#[test]
fn cluster_four_wires_fold_under_the_newest_lead() {
    // Shared lead terms keep Jaccard above 0.28 while the headlines stay distinct.
    // The repeated body token outweighs those title differences inside simhash.
    let summary = shared_wire_summary();
    let body = "luminance ".repeat(220);
    let newest = T0 + 30 * HOUR_MS;
    let tied = T0 + 20 * HOUR_MS;
    let older = T0 + 5 * HOUR_MS;
    let docs = vec![
        article(
            "lead-nyt",
            "nyt",
            "On-device reasoning model ships to phones",
            &summary,
            &body,
            newest,
        ),
        article(
            "wire-xinhua",
            "xinhua",
            "端侧推理模型正式发布",
            &summary,
            &body,
            tied,
        ),
        article(
            "wire-reuters",
            "reuters",
            "Bilingual on-device model reaches production",
            &summary,
            &body,
            tied,
        ),
        article(
            "wire-nhk",
            "nhk",
            "端末向け推論モデルが公開",
            &summary,
            &body,
            older,
        ),
    ];

    let lead_hash = compute_document_simhash(&docs[0].title, &docs[0].plain_text);
    for doc in docs.iter().skip(1) {
        let distance = hamming_distance_u64(
            lead_hash,
            compute_document_simhash(&doc.title, &doc.plain_text),
        );
        assert!(
            distance <= NEAR_DUPLICATE_MAX,
            "{} distance {distance}",
            doc.id
        );
    }

    let clustered = cluster_cross_source_stories(&docs);
    assert_eq!(lead_ids(&clustered), vec!["lead-nyt"]);
    let cluster = clustered[0].cluster.as_ref().expect("four-wire fold");
    assert_eq!(cluster.cluster_id, "cluster_lead-nyt");
    assert_eq!(cluster.duplicate_count, 3);
    assert_eq!(cluster.duplicate_count, cluster.duplicates.len());
    // Same timestamp breaks by document id ascending after published_at descending.
    assert_eq!(
        duplicate_ids(&clustered[0]),
        vec!["wire-reuters", "wire-xinhua", "wire-nhk"]
    );
    assert_eq!(cluster.duplicates[0].published_at, tied);
    assert_eq!(cluster.duplicates[1].published_at, tied);
    assert_eq!(cluster.duplicates[2].published_at, older);
    assert!(cluster
        .duplicates
        .iter()
        .all(|item| item.published_at < newest));
    assert_eq!(cluster.duplicates[0].source_id.as_deref(), Some("reuters"));
    assert_eq!(
        cluster.duplicates[0].source_title.as_deref(),
        Some("reuters wire")
    );
    assert_eq!(
        cluster.duplicates[0].canonical_url.as_deref(),
        Some("https://reuters.example/wire-reuters")
    );
}

#[test]
fn cluster_shared_breaking_prefix_does_not_merge_unrelated_headlines() {
    let headlines = [
        "Breaking News: Rust compiler internals land",
        "Breaking News: Deep sea marine biology survey",
        "Breaking News: Central bank monetary policy shift",
    ];
    let docs: Vec<RankableDocument> = headlines
        .iter()
        .enumerate()
        .map(|(index, title)| {
            article(
                &format!("break-{index}"),
                &format!("wire-{index}"),
                title,
                "",
                "",
                T0,
            )
        })
        .collect();
    let clustered = cluster_cross_source_stories(&docs);
    assert_eq!(clustered.len(), headlines.len());
    assert!(clustered.iter().all(|entry| entry.cluster.is_none()));

    let identical = cluster_cross_source_stories(&[
        article("left", "wire-a", headlines[0], "", "", T0),
        article("right", "wire-b", headlines[0], "", "", T0),
    ]);
    assert_eq!(lead_ids(&identical), vec!["left"]);
    assert_eq!(duplicate_ids(&identical[0]), vec!["right"]);
}

#[test]
fn rerank_quiet_source_outranks_later_firehose_items() {
    let body = pad_chars(
        "shared harbor notebook with comparable relevance and recency",
        1_800,
    );
    let mut docs: Vec<RankableDocument> = (1..=40)
        .map(|index| {
            article(
                &format!("noise-{index:02}"),
                "firehose",
                "Harbor note",
                "",
                &body,
                T0,
            )
        })
        .collect();
    docs.insert(
        20,
        article("calm-essay", "field-notes", "Harbor note", "", &body, T0),
    );

    let ranked = rerank_anti_bubble(&docs, &[], T0);
    let again = rerank_anti_bubble(&docs, &[], T0);
    assert_eq!(ranked.len(), 41);
    assert_eq!(ranked[0].0, "calm-essay");
    assert!(ranked[30].0.starts_with("noise-"));
    assert!(position_of(&ranked, "calm-essay") < position_of(&ranked, "noise-30"));
    assert!(ranked[0].1.total_cmp(&ranked[30].1) == Ordering::Greater);
    assert_bounded_ranking(&ranked);
    assert_same_ranking(&ranked, &again);
}

#[test]
fn rerank_starred_centroid_prefers_rust_over_gossip() {
    let (rust_title, rust_body) = interest_copy(RUST_INTEREST);
    let (gossip_title, gossip_body) = interest_copy(GOSSIP_INTEREST);
    let mut star_a = article(
        "star-a",
        "saved",
        &rust_title,
        "",
        &rust_body,
        T0 - 86_400_000,
    );
    let mut star_b = article(
        "star-b",
        "saved",
        &rust_title,
        "",
        &rust_body,
        T0 - 2 * 86_400_000,
    );
    star_a.is_starred = true;
    star_b.is_starred = true;
    let rust_doc = article("a-rust", "systems-blog", &rust_title, "", &rust_body, T0);
    let gossip_doc = article("z-gossip", "tabloid", &gossip_title, "", &gossip_body, T0);
    assert!(!rust_doc.is_read && !rust_doc.is_starred);
    assert!(!gossip_doc.is_read && !gossip_doc.is_starred);
    assert_eq!(rust_doc.published_at, gossip_doc.published_at);

    // `z-gossip` wins an id tie, so a higher rank for `a-rust` is the centroid.
    let candidates = [gossip_doc, rust_doc];
    let starred = [star_a, star_b];
    let ranked = rerank_anti_bubble(&candidates, &starred, T0);
    assert_eq!(ranked[0].0, "a-rust");
    assert_eq!(ranked[1].0, "z-gossip");
    assert!(ranked[0].1.total_cmp(&ranked[1].1) == Ordering::Greater);
    assert_bounded_ranking(&ranked);
    assert_same_ranking(&ranked, &rerank_anti_bubble(&candidates, &starred, T0));
}

#[test]
fn rerank_cold_start_scores_are_finite_and_bounded() {
    // Depth can lift the unit blend above 1. `finite_score` still rounds into [0.0, 100.0].
    assert!(rerank_anti_bubble(&[], &[], T0).is_empty());

    let long_body = "luminance ".repeat(1_300);
    let mut oldest = article("oldest", "archive", "note", "", "luminance", i64::MIN);
    oldest.source_id = None;
    oldest.source_title = None;
    oldest.canonical_url = None;
    let docs = vec![
        oldest,
        article("newest", "live", "note", "", "luminance", i64::MAX),
        article("blank", "blank-src", "", "", "", T0),
        article(
            "stops",
            "stops-src",
            "the and for",
            "with that this",
            "was were have",
            T0,
        ),
        article("digit", "digit-src", "7", "", "7", T0),
        article("cjk", "cjk-src", "猫", "", "人工智能", T0),
        article("tech", "tech-src", "rust2024", "", "gpt4 sqlite3 ipv6", T0),
        article("long", "long-src", "luminance", "", &long_body, T0),
    ];
    assert!(docs.iter().all(|doc| !doc.is_starred));

    let ranked = rerank_anti_bubble(&docs, &[], T0);
    let again = rerank_anti_bubble(&docs, &[], T0);
    assert_eq!(ranked.len(), docs.len());
    assert_bounded_ranking(&ranked);
    assert!(ranked.iter().all(|(_, score)| *score > 0.0));
    assert!(ranked[position_of(&ranked, "long")].1 > 1.0);
    assert_same_ranking(&ranked, &again);
}

#[test]
fn rerank_and_cluster_one_thousand_bilingual_docs_within_budget() {
    let corpus = bilingual_firehose(1_000);
    assert_eq!(corpus.len(), 1_000);

    let started = Instant::now();
    let clustered = cluster_cross_source_stories(&corpus);
    let ranked = rerank_anti_bubble(&corpus, &[], T0);
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(500),
        "rerank and cluster of 1000 docs took {}ms",
        elapsed.as_millis()
    );

    let expected_leads: Vec<String> = (0..100).map(|slot| format!("d{:04}", slot * 10)).collect();
    let expected_dups: Vec<String> = (0..1_000)
        .filter(|index| index % 10 != 0)
        .map(|index| format!("d{index:04}"))
        .collect();
    assert_eq!(
        lead_ids(&clustered),
        expected_leads
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
    );
    let folded = clustered[0].cluster.as_ref().expect("cross-source fold");
    assert_eq!(folded.duplicate_count, 900);
    assert_eq!(folded.duplicate_count, folded.duplicates.len());
    assert_eq!(
        duplicate_ids(&clustered[0]),
        expected_dups.iter().map(String::as_str).collect::<Vec<_>>()
    );
    assert!(folded
        .duplicates
        .iter()
        .all(|item| item.source_id.as_deref() != Some("s0")));
    assert!(clustered
        .iter()
        .skip(1)
        .all(|entry| entry.cluster.is_none()));

    assert_eq!(ranked.len(), 1_000);
    assert_bounded_ranking(&ranked);

    let clustered_again = cluster_cross_source_stories(&corpus);
    let ranked_again = rerank_anti_bubble(&corpus, &[], T0);
    assert_eq!(lead_ids(&clustered), lead_ids(&clustered_again));
    assert_eq!(
        duplicate_ids(&clustered[0]),
        duplicate_ids(&clustered_again[0])
    );
    assert_same_ranking(&ranked, &ranked_again);
}
