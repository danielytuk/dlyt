use crate::model::{Provider, TrackMeta};
use regex::Regex;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

static RE_FILENAME_INVALID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"[<>:"/\\|?*]+"#).unwrap());
static RE_WHITESPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());
static RE_PUNCTUATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\(\)\[\]\{\}\-–—_:;,.!/?\\|]+").unwrap());
static RE_FEAT_TAIL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\s*\(?(feat\.|featuring|ft\.)\s+.+?\)?\s*$").unwrap());
static RE_FEAT_SPLIT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\s*(feat\.|featuring|ft\.)\s+").unwrap());
static RE_BRACKET_VERSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\s*[\(\[]([^\)\]]+)[\)\]]").unwrap());
static RE_TITLE_VERSION_SUFFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\s*[-–—]\s*((remix|remaster(?:ed)?|live|acoustic|demo|edit|version|mix|cover|instrumental|karaoke|extended|radio|sped|slowed|nightcore|reverb).*)$").unwrap()
});
static VERSION_WORD_RES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    VERSION_WORDS
        .iter()
        .map(|word| Regex::new(&format!(r"\b{}\b", regex::escape(word))).unwrap())
        .collect()
});
static RE_SOFT_PARENS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s*[\(\[].*?[\)\]]\s*").unwrap());
static RE_ALBUM_SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\s*[-–—]\s*(single|ep|album)\s*$").unwrap());
static RE_TITLE_SPLITTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s[-–—]\s").unwrap());
static RE_TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[a-z0-9']+").unwrap());
static SORTED_MARKETING_WORDS: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    let mut sorted = MARKETING_BAD_WORDS.to_vec();
    sorted.sort_by_key(|x| std::cmp::Reverse(x.len()));
    sorted
});
static MARKETING_BAD_TOKENS: LazyLock<BTreeSet<String>> = LazyLock::new(|| {
    MARKETING_BAD_WORDS
        .iter()
        .flat_map(|p| p.split_whitespace().map(|x| x.to_lowercase()))
        .collect()
});

const MARKETING_BAD_WORDS: &[&str] = &[
    "official",
    "lyrics",
    "audio",
    "video",
    "music video",
    "visualizer",
    "free download",
    "4k",
    "4k remaster",
    "4k remastered",
    "official video",
    "official audio",
    "official music video",
];
const KEEP_IF_REMIX_WORDS: &[&str] = &[
    "remix",
    "mix",
    "edit",
    "bootleg",
    "rework",
    "remaster",
    "remastered",
];
const GENERIC_CONNECTORS: &[&str] = &["and", "with", "feat", "featuring", "ft", "vs", "x"];
const VERSION_WORDS: &[&str] = &[
    "remix",
    "mix",
    "edit",
    "bootleg",
    "rework",
    "remaster",
    "remastered",
    "live",
    "cover",
    "karaoke",
    "instrumental",
    "acoustic",
    "demo",
    "extended",
    "radio",
    "deluxe",
    "version",
    "edition",
    "original",
    "sped",
    "slowed",
    "nightcore",
    "reverb",
];

pub fn sanitize_filename(name: &str) -> String {
    sanitize_filename_len(name, 180)
}

pub fn sanitize_filename_len(name: &str, max_len: usize) -> String {
    let mut s = name.trim().to_string();
    s = RE_FILENAME_INVALID.replace_all(&s, "_").to_string();
    s = RE_WHITESPACE
        .replace_all(&s, " ")
        .trim()
        .trim_matches(|c| c == '.' || c == ' ')
        .to_string();
    if s.is_empty() {
        s = "audio".to_string();
    }
    if s.chars().count() > max_len {
        s = s
            .chars()
            .take(max_len)
            .collect::<String>()
            .trim_end()
            .to_string();
    }
    s
}

pub fn unique_path(dest_dir: &Path, base_name: &str, extension: &str) -> anyhow::Result<PathBuf> {
    unique_path_reserve(dest_dir, base_name, extension, None)
}

pub fn unique_path_reserve(
    dest_dir: &Path,
    base_name: &str,
    extension: &str,
    reserved: Option<&BTreeSet<PathBuf>>,
) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(dest_dir)?;
    let safe = sanitize_filename(base_name);
    let ext = extension.trim_start_matches('.');
    let dest = dest_dir.join(format!("{safe}.{ext}"));
    let occupied = |p: &PathBuf| p.exists() || reserved.map(|r| r.contains(p)).unwrap_or(false);
    if !occupied(&dest) {
        return Ok(dest);
    }
    let mut i = 2usize;
    loop {
        let cand = dest_dir.join(format!("{safe} ({i}).{ext}"));
        if !occupied(&cand) {
            return Ok(cand);
        }
        i += 1;
    }
}

pub fn normalize_text(s: &str) -> String {
    let decomposed: String = s.nfkd().collect();
    let stripped: String = decomposed
        .chars()
        .filter(|c| !is_combining_mark(*c))
        .collect();
    let lowered = stripped.to_lowercase();
    let a = RE_PUNCTUATION.replace_all(&lowered, " ").to_string();
    RE_WHITESPACE.replace_all(a.trim(), " ").to_string()
}

fn is_combining_mark(c: char) -> bool {
    ('\u{0300}'..='\u{036F}').contains(&c) || ('\u{1AB0}'..='\u{1AFF}').contains(&c)
}

pub fn compact_isrc(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_uppercase()
}

pub fn token_jaccard(a: &str, b: &str) -> f32 {
    token_jaccard_normalized(&normalize_text(a), &normalize_text(b))
}

fn token_jaccard_normalized(an: &str, bn: &str) -> f32 {
    let ta: BTreeSet<&str> = an.split_whitespace().collect();
    let tb: BTreeSet<&str> = bn.split_whitespace().collect();
    if ta.is_empty() && tb.is_empty() {
        return 1.0;
    }
    if ta.is_empty() || tb.is_empty() {
        return 0.0;
    }
    let inter = ta.intersection(&tb).count() as f32;
    let union = ta.union(&tb).count() as f32;
    inter / union.max(1.0)
}

pub fn text_similarity(a: &str, b: &str) -> f32 {
    let an = normalize_text(a);
    let bn = normalize_text(b);
    if an.is_empty() || bn.is_empty() {
        return 0.0;
    }
    if an == bn {
        return 1.0;
    }
    let jaccard = token_jaccard_normalized(&an, &bn);
    let lev = strsim::normalized_levenshtein(&an, &bn) as f32;
    let jaro = strsim::jaro_winkler(&an, &bn) as f32;
    // Conservative: require some lexical overlap or close full-string matching.
    let best = jaccard.max(lev).max(jaro * 0.96);
    if jaccard == 0.0 && lev < 0.82 && jaro < 0.90 {
        best * 0.85
    } else {
        best
    }
}

pub fn title_similarity(a: &str, b: &str) -> f32 {
    let (a_base, a_versions) = split_title_version(a);
    let (b_base, b_versions) = split_title_version(b);
    let base = text_similarity(&a_base, &b_base);
    if !versions_compatible(&a_versions, &b_versions) {
        return base.min(0.45);
    }
    if a_versions == b_versions {
        base
    } else if a_versions.is_empty() || b_versions.is_empty() {
        base * 0.94
    } else {
        base * 0.80
    }
}

pub fn artist_similarity(a: &str, b: &str) -> f32 {
    let an = normalize_artist(a);
    let bn = normalize_artist(b);
    if an.is_empty() || bn.is_empty() {
        return 0.0;
    }
    text_similarity(&an, &bn).max(token_jaccard(&an, &bn))
}

pub fn normalize_artist(s: &str) -> String {
    let s = s.replace(" - Topic", "").replace(" – Topic", "");
    let s = RE_FEAT_TAIL.replace(&s, "").to_string();
    let s = s.replace(" &amp; ", " & ");

    RE_FEAT_SPLIT
        .split(&s)
        .next()
        .unwrap_or(&s)
        .trim()
        .to_string()
}

pub fn split_title_version(title: &str) -> (String, Vec<String>) {
    let versions = version_tags(title);
    let mut base = title.to_string();
    // Remove explicit bracketed version suffixes only; version words in the base title are retained.
    let bracket = &*RE_BRACKET_VERSION;
    for cap in bracket
        .captures_iter(title)
        .map(|c| c[1].to_string())
        .collect::<Vec<_>>()
    {
        let inside_tags = version_tags(&cap);
        if !inside_tags.is_empty() {
            base = base
                .replace(&format!("({cap})"), "")
                .replace(&format!("[{cap}]"), "");
        }
    }
    let suffix = &*RE_TITLE_VERSION_SUFFIX;
    if suffix.is_match(&base) {
        base = suffix.replace(&base, "").trim().to_string();
    }
    (base.trim().to_string(), versions)
}

pub fn version_tags(text: &str) -> Vec<String> {
    let n = normalize_text(text);
    let mut out = BTreeSet::new();
    for (word, re) in VERSION_WORDS.iter().zip(VERSION_WORD_RES.iter()) {
        if re.is_match(&n) {
            out.insert((*word).to_string());
        }
    }
    // Canonical aliases.
    if out.contains("remastered") {
        out.insert("remaster".to_string());
    }
    if out.contains("mix") && !out.contains("remix") {
        out.insert("remix".to_string());
    }
    out.remove("original");
    out.into_iter().collect()
}

pub fn versions_compatible(a: &[String], b: &[String]) -> bool {
    if a.is_empty() || b.is_empty() {
        // One-sided identity versions are a mismatch: a source explicitly
        // titled "(X Remix)"/"(Live)"/"(Acoustic)" is not the original
        // recording, and vice versa. Soft tags (remaster, radio, edition)
        // may be omitted by a provider without contradicting the source.
        let other = if a.is_empty() { b } else { a };
        return !other.iter().any(|w| is_identity_version_word(w));
    }
    let aset: BTreeSet<_> = a.iter().collect();
    let bset: BTreeSet<_> = b.iter().collect();
    // Hard contradictions for mutually exclusive identity types.
    const CONFLICTS: &[&[&str]] = &[
        &[
            "cover",
            "remix",
            "live",
            "karaoke",
            "instrumental",
            "acoustic",
            "demo",
        ],
        &[
            "remix", "remaster", "edit", "extended", "radio", "version", "mix", "bootleg", "rework",
        ],
    ];
    for group in CONFLICTS {
        let acount = group
            .iter()
            .filter(|w| aset.iter().any(|x| x.as_str() == **w))
            .count();
        let bcount = group
            .iter()
            .filter(|w| bset.iter().any(|x| x.as_str() == **w))
            .count();
        if acount > 0 && bcount > 0 && aset != bset {
            return false;
        }
    }
    let shared = aset.intersection(&bset).count();
    shared > 0 || aset.is_subset(&bset) || bset.is_subset(&aset) || aset == bset
}

pub fn has_blocking_version_conflict(a: &str, b: &str) -> bool {
    if remixer_names_conflict(a, b) {
        return true;
    }
    let av = version_tags(a);
    let bv = version_tags(b);
    !versions_compatible(&av, &bv)
}

/// Version words that change a recording's identity (a remix, live take,
/// acoustic version, cover...). Kept distinct from soft descriptors such as
/// "remastered" or "radio edit" metadata that providers often omit.
pub fn is_identity_version_word(word: &str) -> bool {
    matches!(
        word,
        "remix"
            | "mix"
            | "edit"
            | "bootleg"
            | "rework"
            | "live"
            | "cover"
            | "karaoke"
            | "instrumental"
            | "acoustic"
            | "demo"
            | "extended"
            | "sped"
            | "slowed"
            | "nightcore"
            | "reverb"
    )
}

pub fn identity_version_tags(text: &str) -> Vec<String> {
    version_tags(text)
        .into_iter()
        .filter(|w| is_identity_version_word(w))
        .collect()
}

fn remixer_names_conflict(a: &str, b: &str) -> bool {
    match (extract_remixer(a), extract_remixer(b)) {
        (Some(x), Some(y)) => normalize_text(&x) != normalize_text(&y),
        _ => false,
    }
}

/// Extract the remixer named in a trailing version segment, e.g.
/// "Song (Avicii Remix)" -> "Avicii", "Song - Tiesto Bootleg" -> "Tiesto".
/// Generic segments ("(Extended Mix)", "(Remix)") yield `None`.
pub fn extract_remixer(title: &str) -> Option<String> {
    let segment = trailing_version_segment(title, true)?;
    clean_remixer_segment(&segment)
}

const REMIXER_STRIP_WORDS: &[&str] = &[
    "remix",
    "mix",
    "edit",
    "bootleg",
    "rework",
    "extended",
    "radio",
    "version",
    "original",
    "instrumental",
    "sped",
    "up",
    "slowed",
    "nightcore",
    "reverb",
    "deluxe",
    "edition",
    "remaster",
    "remastered",
    "by",
];

fn clean_remixer_segment(segment: &str) -> Option<String> {
    let mut tokens: Vec<&str> = segment
        .split_whitespace()
        .map(|t| t.trim_matches(|c: char| c.is_ascii_punctuation() && c != '&'))
        .filter(|t| !t.is_empty())
        .collect();
    while tokens
        .last()
        .is_some_and(|t| REMIXER_STRIP_WORDS.contains(&t.to_ascii_lowercase().as_str()))
    {
        tokens.pop();
    }
    while !tokens.is_empty()
        && REMIXER_STRIP_WORDS.contains(&tokens[0].to_ascii_lowercase().as_str())
    {
        tokens.remove(0);
    }
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" "))
    }
}

/// The trailing bracketed/dashed identity-version segment of a title,
/// normalised to bracket form, e.g. "Song - X Remix" -> "(X Remix)".
pub fn source_version_suffix(title: &str) -> Option<String> {
    let segment = trailing_version_segment(title, false)?;
    let cleaned = segment.trim().trim_matches(|c: char| c.is_whitespace());
    if cleaned.is_empty() {
        None
    } else {
        Some(format!("({cleaned})"))
    }
}

/// Remove a trailing identity-version segment, e.g. "Song (DJ X Remix)" ->
/// "Song", "Song - DJ X Remix" -> "Song". Titles without such a segment are
/// returned unchanged (trimmed).
pub fn strip_identity_version_suffix(title: &str) -> String {
    let trimmed = title.trim();
    if trimmed.ends_with(')') || trimmed.ends_with(']') {
        let open = if trimmed.ends_with(')') { '(' } else { '[' };
        if let Some(idx) = trimmed[..trimmed.len() - 1].rfind(open) {
            let inside = &trimmed[idx + 1..trimmed.len() - 1];
            if !identity_version_tags(inside).is_empty() {
                return trimmed[..idx]
                    .trim_end()
                    .trim_end_matches('-')
                    .trim()
                    .to_string();
            }
        }
        return trimmed.to_string();
    }
    if let Some(segment) = trailing_version_segment(trimmed, false)
        && let Some(base) = trimmed.strip_suffix(segment.trim())
    {
        return base.trim_end().trim_end_matches('-').trim().to_string();
    }
    trimmed.to_string()
}

/// Return the inside text of a trailing bracketed segment, or the tail after
/// the last " - " separator, when it declares a version. With `remix_only`
/// only remix-family segments qualify.
fn trailing_version_segment(title: &str, remix_only: bool) -> Option<String> {
    let qualifies = |segment: &str| -> bool {
        if segment.trim().is_empty() {
            return false;
        }
        if remix_only {
            let lower = segment.to_ascii_lowercase();
            ["remix", "mix", "bootleg", "rework", "edit"]
                .iter()
                .any(|w| {
                    lower
                        .split(|c: char| !c.is_ascii_alphanumeric())
                        .any(|t| t == *w)
                })
        } else {
            !identity_version_tags(segment).is_empty()
        }
    };

    let trimmed = title.trim();
    if trimmed.ends_with(')') || trimmed.ends_with(']') {
        let open = if trimmed.ends_with(')') { '(' } else { '[' };
        if let Some(idx) = trimmed[..trimmed.len() - 1].rfind(open) {
            let inside = &trimmed[idx + 1..trimmed.len() - 1];
            if qualifies(inside) {
                return Some(inside.trim().to_string());
            }
        }
        return None;
    }

    let splitter = &*RE_TITLE_SPLITTER;
    let last = splitter.find_iter(trimmed).last()?;
    let tail = trimmed[last.end()..].trim();
    qualifies(tail).then(|| tail.to_string())
}

pub fn drop_feat_tail(s: &str) -> String {
    RE_FEAT_TAIL.replace(s, "").trim().to_string()
}

pub fn strip_parens_soft(s: &str) -> String {
    if s.is_empty() {
        return String::new();
    }
    let lowered = s.to_lowercase();
    if KEEP_IF_REMIX_WORDS.iter().any(|w| lowered.contains(w)) {
        return s.to_string();
    }
    RE_SOFT_PARENS.replace(s, " ").trim().to_string()
}

pub fn itunes_search_variants(artist: &str, title: &str) -> Vec<String> {
    let a = artist.trim();
    let t = title.trim();
    let mut variants = Vec::new();
    if !a.is_empty() && !t.is_empty() {
        variants.push(format!("{a} {t}"));
        variants.push(format!("{t} {a}"));
    }
    let a2 = strip_parens_soft(a);
    let t2 = strip_parens_soft(t);
    if !a2.is_empty() && !t2.is_empty() && (a2 != a || t2 != t) {
        variants.push(format!("{a2} {t2}"));
        variants.push(format!("{t2} {a2}"));
    }
    let a3 = drop_feat_tail(if a2.is_empty() { a } else { &a2 });
    let t3 = drop_feat_tail(if t2.is_empty() { t } else { &t2 });
    if !a3.is_empty() && !t3.is_empty() && (a3 != a || t3 != t) {
        variants.push(format!("{a3} {t3}"));
        variants.push(format!("{t3} {a3}"));
    }
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for v in variants {
        let v = v.trim().to_string();
        if !v.is_empty() && seen.insert(v.to_lowercase()) {
            out.push(v);
        }
    }
    out.truncate(4);
    out
}

pub fn clean_album_name(name: &str) -> String {
    RE_ALBUM_SUFFIX.replace(name.trim(), "").trim().to_string()
}

pub fn parse_youtube_title(raw_title: &str) -> (String, String) {
    let mut s = raw_title.trim().to_string();
    if s.is_empty() {
        return (String::new(), String::new());
    }
    s = strip_trailing_marketing(&s);
    s = RE_WHITESPACE.replace_all(s.trim(), " ").to_string();
    if s.is_empty() {
        return (String::new(), String::new());
    }

    let splitter = &*RE_TITLE_SPLITTER;
    let mut artist = String::new();
    let mut title_part = s.clone();
    if let Some(m) = splitter.find(&s) {
        artist = s[..m.start()]
            .trim_matches(|c| c == ' ' || c == '-' || c == '–' || c == '—')
            .to_string();
        title_part = s[m.end()..].trim().to_string();
    }

    if let Some(inner) = title_part
        .strip_prefix('[')
        .and_then(|x| x.strip_suffix(']'))
    {
        title_part = inner.trim().to_string();
    }
    if ((title_part.starts_with('"') && title_part.ends_with('"'))
        || (title_part.starts_with('\'') && title_part.ends_with('\'')))
        && title_part.len() >= 2
    {
        title_part = title_part[1..title_part.len() - 1].trim().to_string();
    }
    (artist, title_part.trim().to_string())
}

fn strip_trailing_marketing(title: &str) -> String {
    let mut s = title.trim().to_string();
    if s.is_empty() {
        return s;
    }

    while s.ends_with(')') || s.ends_with(']') {
        let close_idx = s.len() - 1;
        let open_ch = if s.ends_with(')') { '(' } else { '[' };
        let Some(open_idx) = s[..close_idx].rfind(open_ch) else {
            break;
        };
        let inside = s[open_idx + 1..close_idx].trim().to_lowercase();
        if KEEP_IF_REMIX_WORDS.iter().any(|w| inside.contains(w)) {
            break;
        }
        if MARKETING_BAD_WORDS.iter().any(|w| inside.contains(w)) {
            s = s[..open_idx].trim_end().to_string();
            continue;
        }
        break;
    }

    let lowered = s.to_lowercase();
    for sep in [" - ", " | ", " • "] {
        if let Some(idx) = lowered.rfind(sep) {
            let right = s[idx + sep.len()..].trim();
            if segment_is_marketing(right) {
                s = s[..idx].trim_end().to_string();
                break;
            }
        }
    }

    loop {
        let lowered = s.to_lowercase();
        let mut trimmed = false;
        for phrase in SORTED_MARKETING_WORDS.iter() {
            let pl = phrase.to_lowercase();
            if lowered.ends_with(&pl) {
                let idx = s.len() - pl.len();
                if idx == 0 || s[..idx].ends_with([' ', '[', ']', '(', ')', '-', '•', '|']) {
                    s = s[..idx].trim_end().to_string();
                    trimmed = true;
                    break;
                }
            }
        }
        if !trimmed {
            break;
        }
    }
    s.trim_matches(|c: char| c == '-' || c == '|' || c == '•' || c.is_whitespace())
        .trim()
        .to_string()
}

fn segment_is_marketing(seg: &str) -> bool {
    let seg_l = seg.to_lowercase();
    if KEEP_IF_REMIX_WORDS.iter().any(|w| seg_l.contains(w)) {
        return false;
    }
    let meaningful: Vec<&str> = RE_TOKEN
        .find_iter(&seg_l)
        .map(|m| m.as_str())
        .filter(|t| !GENERIC_CONNECTORS.contains(t))
        .collect();
    if meaningful.is_empty() {
        return false;
    }
    meaningful.iter().all(|t| MARKETING_BAD_TOKENS.contains(*t))
}

pub fn merge_meta(base: &TrackMeta, incoming: &TrackMeta, prefer_incoming: bool) -> TrackMeta {
    merge_meta_scoped(base, incoming, prefer_incoming, true)
}

pub fn merge_meta_scoped(
    base: &TrackMeta,
    incoming: &TrackMeta,
    prefer_incoming: bool,
    require_match: bool,
) -> TrackMeta {
    let mut out = base.clone();
    if require_match && !meta_match(base, incoming) && !incoming.has_core_identity() {
        return out;
    }
    let fields = [
        "title",
        "artist",
        "album",
        "album_artist",
        "release_date",
        "year",
        "genre",
        "track_number",
        "track_total",
        "disc_number",
        "disc_total",
        "isrc",
        "composer",
        "label",
        "copyright",
        "bpm",
        "key",
        "remixer",
        "lyrics",
        "source_url",
        "artwork_url",
    ];
    for field in fields {
        let a = field_value(&out, field);
        let b = field_value(incoming, field);
        if b.trim().is_empty() {
            continue;
        }
        if a.trim().is_empty() {
            set_field(&mut out, field, b);
            continue;
        }
        if !prefer_incoming {
            continue;
        }
        let strong = matches!(
            field,
            "album"
                | "year"
                | "release_date"
                | "genre"
                | "isrc"
                | "artwork_url"
                | "source_url"
                | "label"
                | "copyright"
                | "composer"
                | "track_total"
                | "disc_total"
        );
        if strong && a != b && !field_conflict_protects(field, &out, incoming) {
            set_field(&mut out, field, b);
        }
    }
    if incoming.artwork.is_some() && out.artwork.is_none() {
        out.artwork = incoming.artwork.clone();
    }
    for (k, v) in &incoming.provider_ids {
        if !v.is_empty() {
            out.provider_ids
                .entry(k.clone())
                .or_insert_with(|| v.clone());
        }
    }
    for (k, v) in &incoming.extra_fields {
        if !v.is_empty() {
            out.extra_fields
                .entry(k.clone())
                .or_insert_with(|| v.clone());
        }
    }
    for (k, v) in &incoming.provenance {
        out.provenance.entry(k.clone()).or_insert_with(|| v.clone());
    }
    for c in &incoming.conflicts {
        if !out.conflicts.contains(c) {
            out.conflicts.push(c.clone());
        }
    }
    out.album = clean_album_name(&out.album);
    if out.album_artist.trim().is_empty() {
        out.album_artist = out.artist.clone();
    }
    if out.release_date.is_empty() && !out.year.is_empty() {
        out.release_date = out.year.clone();
    }
    if out.year.is_empty() && out.release_date.len() >= 4 {
        out.year = out.release_date[..4].to_string();
    }
    out
}

fn field_conflict_protects(_field: &str, _out: &TrackMeta, _incoming: &TrackMeta) -> bool {
    false
}

pub fn field_value(m: &TrackMeta, field: &str) -> String {
    match field {
        "title" => m.title.clone(),
        "artist" => m.artist.clone(),
        "album" => m.album.clone(),
        "album_artist" => m.album_artist.clone(),
        "release_date" => m.release_date.clone(),
        "year" => m.year.clone(),
        "genre" => m.genre.clone(),
        "track_number" => m.track_number.clone(),
        "track_total" => m.track_total.clone(),
        "disc_number" => m.disc_number.clone(),
        "disc_total" => m.disc_total.clone(),
        "isrc" => m.isrc.clone(),
        "composer" => m.composer.clone(),
        "label" => m.label.clone(),
        "copyright" => m.copyright.clone(),
        "bpm" => m.bpm.clone(),
        "key" => m.key.clone(),
        "remixer" => m.remixer.clone(),
        "lyrics" => m.lyrics.clone(),
        "source_url" => m.source_url.clone(),
        "artwork_url" => m.artwork_url.clone(),
        _ => String::new(),
    }
}

fn set_field(m: &mut TrackMeta, field: &str, value: String) {
    match field {
        "title" => m.title = value,
        "artist" => m.artist = value,
        "album" => m.album = value,
        "album_artist" => m.album_artist = value,
        "release_date" => m.release_date = value,
        "year" => m.year = value,
        "genre" => m.genre = value,
        "track_number" => m.track_number = value,
        "track_total" => m.track_total = value,
        "disc_number" => m.disc_number = value,
        "disc_total" => m.disc_total = value,
        "isrc" => m.isrc = value,
        "composer" => m.composer = value,
        "label" => m.label = value,
        "copyright" => m.copyright = value,
        "bpm" => m.bpm = value,
        "key" => m.key = value,
        "remixer" => m.remixer = value,
        "lyrics" => m.lyrics = value,
        "source_url" => m.source_url = value,
        "artwork_url" => m.artwork_url = value,
        _ => {}
    }
}

pub fn meta_match(a: &TrackMeta, b: &TrackMeta) -> bool {
    let a_isrc = crate::model::nonempty_isrc(&a.isrc);
    let b_isrc = crate::model::nonempty_isrc(&b.isrc);
    if a_isrc.is_some() && a_isrc == b_isrc {
        return true;
    }
    for key in a.provider_ids.keys().chain(b.provider_ids.keys()) {
        if let (Some(av), Some(bv)) = (a.provider_ids.get(key), b.provider_ids.get(key))
            && !av.is_empty()
            && av == bv
        {
            return true;
        }
    }
    let ts = title_similarity(&a.title, &b.title);
    let asim = if !a.artist.is_empty() && !b.artist.is_empty() {
        artist_similarity(&a.artist, &b.artist)
    } else {
        0.6
    };
    ts >= 0.62 && asim >= 0.55
}

pub fn dedup_merge_candidates(cands: Vec<TrackMeta>) -> Vec<TrackMeta> {
    cands.into_iter().fold(Vec::new(), |mut acc, m| {
        insert_dedup(&mut acc, m);
        acc
    })
}

pub fn insert_dedup(acc: &mut Vec<TrackMeta>, m: TrackMeta) {
    let key = candidate_key(&m);
    if let Some(existing) = acc
        .iter_mut()
        .find(|x| candidate_key(x) == key || meta_match(x, &m))
    {
        *existing = merge_meta_scoped(existing, &m, true, false);
        existing.confidence = existing.confidence.max(m.confidence);
        return;
    }
    acc.push(m);
}

pub fn candidate_key(m: &TrackMeta) -> String {
    let isrc = crate::model::nonempty_isrc(&m.isrc);
    if let Some(isrc) = isrc {
        return format!("isrc|{isrc}");
    }
    let provider_ids = m
        .provider_ids
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");
    if !provider_ids.is_empty() {
        return format!("ids|{provider_ids}");
    }
    let title = normalize_text(&m.title);
    let artist = normalize_text(&m.artist);
    let album = normalize_text(&m.album);
    let versions = version_tags(&m.title).join("+");
    let duration_bucket = m
        .extra_fields
        .get("duration_seconds")
        .and_then(|x| x.parse::<f32>().ok())
        .map(|x| (x / 3.0).round() as i32)
        .unwrap_or(0);
    format!("{artist}|{title}|{album}|{versions}|{duration_bucket}")
}

pub fn format_candidate_label(m: &TrackMeta) -> String {
    let base = match (m.artist.trim().is_empty(), m.title.trim().is_empty()) {
        (false, false) => format!("{} — {}", m.artist.trim(), m.title.trim()),
        (false, true) => m.artist.trim().to_string(),
        (true, false) => m.title.trim().to_string(),
        _ => "Unknown".into(),
    };
    let src = if m.source.trim().is_empty() {
        "Unknown"
    } else {
        m.source.trim()
    };
    format!("{base} ({src})")
}

pub fn provider_source_name(provider: Provider) -> &'static str {
    provider.name()
}
