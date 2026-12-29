use crate::models::BookMetadataResponse;
use std::collections::HashSet;

pub fn clean_identifier(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect::<String>()
        .to_uppercase()
}

pub fn is_valid_isbn10(raw: &str) -> bool {
    let clean = clean_identifier(raw);
    let bytes = clean.as_bytes();
    if bytes.len() != 10 {
        return false;
    }

    let mut sum: u32 = 0;
    for (idx, &b) in bytes.iter().enumerate() {
        let val = if idx == 9 && b == b'X' {
            10
        } else if b.is_ascii_digit() {
            u32::from(b - b'0')
        } else {
            return false;
        };
        sum += (10 - idx as u32) * val;
    }

    sum.is_multiple_of(11)
}

pub fn is_valid_isbn13(raw: &str) -> bool {
    let clean = clean_identifier(raw);
    if clean.len() != 13 || !(clean.starts_with("978") || clean.starts_with("979")) {
        return false;
    }

    let mut sum: u32 = 0;
    for (idx, &b) in clean.as_bytes().iter().enumerate() {
        if !b.is_ascii_digit() {
            return false;
        }
        let weight = if idx % 2 == 0 { 1 } else { 3 };
        sum += weight * u32::from(b - b'0');
    }

    sum.is_multiple_of(10)
}

pub fn isbn13_to_isbn10(isbn13: &str) -> Option<String> {
    let clean = clean_identifier(isbn13);
    if !is_valid_isbn13(&clean) || !clean.starts_with("978") {
        return None;
    }

    let core = &clean[3..12];
    let mut sum: u32 = 0;
    for (idx, &b) in core.as_bytes().iter().enumerate() {
        sum += (10 - idx as u32) * u32::from(b - b'0');
    }
    let check = (11 - (sum % 11)) % 11;
    let check_char = if check == 10 {
        'X'
    } else {
        char::from(b'0' + check as u8)
    };

    Some(format!("{core}{check_char}"))
}

pub fn isbn10_to_isbn13(isbn10: &str) -> Option<String> {
    let clean = clean_identifier(isbn10);
    if !is_valid_isbn10(&clean) {
        return None;
    }

    let body = format!("978{}", &clean[..9]);
    let mut sum: u32 = 0;
    for (idx, &b) in body.as_bytes().iter().enumerate() {
        let weight = if idx % 2 == 0 { 1 } else { 3 };
        sum += weight * u32::from(b - b'0');
    }
    let check = (10 - (sum % 10)) % 10;

    Some(format!("{body}{check}"))
}

pub fn is_issn(raw: &str) -> bool {
    let clean = clean_identifier(raw);
    let bytes = clean.as_bytes();
    if bytes.len() != 8 {
        return false;
    }

    let mut sum: u32 = 0;
    for (idx, &b) in bytes.iter().enumerate() {
        let val = if idx == 7 && b == b'X' {
            10
        } else if b.is_ascii_digit() {
            u32::from(b - b'0')
        } else {
            return false;
        };
        sum += (8 - idx as u32) * val;
    }

    sum.is_multiple_of(11)
}

pub fn expand_isbn_variants(raw: &str) -> (Option<String>, Option<String>) {
    let clean = clean_identifier(raw);
    if is_valid_isbn13(&clean) {
        let isbn10 = isbn13_to_isbn10(&clean);
        (Some(clean), isbn10)
    } else if is_valid_isbn10(&clean) {
        let isbn13 = isbn10_to_isbn13(&clean);
        (isbn13, Some(clean))
    } else {
        (None, None)
    }
}

fn extract_numbers(raw: &str) -> Vec<f32> {
    let mut numbers = Vec::new();
    let mut token = String::new();

    for ch in raw.chars() {
        if ch.is_ascii_digit()
            || ((ch == '.' || ch == ',') && !token.is_empty() && !token.contains('.'))
        {
            token.push(if ch == ',' { '.' } else { ch });
        } else if !token.is_empty() {
            if let Ok(val) = token.trim_end_matches('.').parse::<f32>()
                && val.is_finite()
                && val > 0.0
            {
                numbers.push(val);
            }
            token.clear();
        }
    }

    if !token.is_empty()
        && let Ok(val) = token.trim_end_matches('.').parse::<f32>()
        && val.is_finite()
        && val > 0.0
    {
        numbers.push(val);
    }

    numbers
}

pub fn parse_weight_grams(raw: &str) -> Option<f32> {
    let lower = raw.to_lowercase();
    let value = extract_numbers(&lower).into_iter().next()?;
    let multiplier = if lower.contains("kg") || lower.contains("kilo") {
        1000.0
    } else if lower.contains("oz") || lower.contains("ounce") {
        28.3495
    } else if lower.contains("lb") || lower.contains("pound") {
        453.592
    } else {
        1.0
    };

    let grams = (value * multiplier * 10.0).round() / 10.0;
    if grams > 0.0 && grams.is_finite() {
        Some(grams)
    } else {
        None
    }
}

pub fn parse_dimensions_cm(raw: &str) -> Option<(Option<f32>, Option<f32>, Option<f32>)> {
    let lower = raw.to_lowercase();
    let nums = extract_numbers(&lower);
    if nums.is_empty() {
        return None;
    }

    let multiplier = if lower.contains("mm") {
        0.1
    } else if lower.contains("in") {
        2.54
    } else {
        1.0
    };

    let convert = |val: f32| -> f32 { (val * multiplier * 100.0).round() / 100.0 };
    let d0 = nums.first().copied().map(convert);
    let d1 = nums.get(1).copied().map(convert);
    let d2 = nums.get(2).copied().map(convert);

    Some((d0, d1, d2))
}

fn fold_latin_char(ch: char) -> Option<&'static str> {
    match ch {
        'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' | 'Á' | 'À' | 'Â' | 'Ä' | 'Ã' | 'Å' => {
            Some("a")
        }
        'é' | 'è' | 'ê' | 'ë' | 'É' | 'È' | 'Ê' | 'Ë' => Some("e"),
        'í' | 'ì' | 'î' | 'ï' | 'Í' | 'Ì' | 'Î' | 'Ï' => Some("i"),
        'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'Ó' | 'Ò' | 'Ô' | 'Ö' | 'Õ' => Some("o"),
        'ú' | 'ù' | 'û' | 'ü' | 'Ú' | 'Ù' | 'Û' | 'Ü' => Some("u"),
        'ñ' | 'Ñ' => Some("n"),
        'ç' | 'Ç' => Some("c"),
        'ý' | 'ÿ' | 'Ý' | 'Ÿ' => Some("y"),
        'ß' => Some("ss"),
        _ => None,
    }
}

fn fold_ascii_lowercase(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if let Some(folded) = fold_latin_char(ch) {
            out.push_str(folded);
        } else {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
        }
    }
    out
}

fn comparable_words(raw: &str) -> Vec<String> {
    fold_ascii_lowercase(raw)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .map(String::from)
        .collect()
}

pub fn texts_equivalent(a: &str, b: &str) -> bool {
    comparable_words(a) == comparable_words(b)
}

fn collapse_whitespace(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strip_trailing_marc_years(raw: &str) -> &str {
    let bytes = raw.as_bytes();
    for i in 0..bytes.len().saturating_sub(4) {
        if i + 5 <= bytes.len()
            && bytes[i..i + 4].iter().all(|b| b.is_ascii_digit())
            && bytes[i + 4] == b'-'
        {
            let preceded_ok = i == 0 || matches!(bytes[i - 1], b' ' | b',' | b'(' | b'[');
            let after_dash = &bytes[i + 5..];
            let end_ok = after_dash.is_empty()
                || after_dash[0] == b')'
                || after_dash[0] == b']'
                || after_dash[0] == b' '
                || (after_dash.len() >= 4
                    && after_dash[..4].iter().all(|b| b.is_ascii_digit())
                    && (after_dash.len() == 4
                        || matches!(after_dash[4], b')' | b']' | b' ' | b',' | b'.')));
            if preceded_ok && end_ok {
                return raw[..i].trim_end_matches([' ', ',', '(', '[']);
            }
        }
    }
    raw
}

fn strip_trailing_role(raw: &str) -> &str {
    let trimmed = raw.trim();
    let roles = [
        "author",
        "autor",
        "translator",
        "traductor",
        "editor",
        "illustrator",
        "ilustrador",
        "prologo",
        "foreword",
        "introduction",
    ];
    for (open, close) in [('(', ')'), ('[', ']')] {
        if let Some(without_close) = trimmed.strip_suffix(close)
            && let Some(open_idx) = without_close.rfind(open)
        {
            let role = fold_ascii_lowercase(without_close[open_idx + 1..].trim());
            if roles.contains(&role.as_str()) {
                return without_close[..open_idx].trim();
            }
        }
    }
    trimmed
}

fn space_packed_initials(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len() + 4);
    for (idx, &ch) in chars.iter().enumerate() {
        out.push(ch);
        if ch == '.'
            && idx >= 1
            && idx + 1 < chars.len()
            && chars[idx - 1].is_alphabetic()
            && chars[idx + 1].is_alphabetic()
        {
            let before_is_alpha = idx >= 2 && chars[idx - 2].is_alphabetic();
            if !before_is_alpha {
                out.push(' ');
            }
        }
    }
    out
}

fn clean_person_name(raw: &str) -> Option<String> {
    let collapsed = collapse_whitespace(raw);
    let without_years = strip_trailing_marc_years(&collapsed);
    let without_role = strip_trailing_role(without_years);
    let mut cleaned = without_role.trim_matches([' ', ',', ';']).to_string();

    if cleaned.ends_with('.') {
        let without_dot = cleaned[..cleaned.len() - 1].trim_end();
        let last_token = without_dot.split_whitespace().next_back().unwrap_or("");
        if last_token.chars().count() > 1 {
            cleaned = without_dot.to_string();
        }
    }

    if cleaned.is_empty() {
        return None;
    }

    let parts: Vec<&str> = cleaned.split(',').collect();
    if parts.len() == 2 {
        let left = parts[0].trim();
        let right = parts[1].trim();
        let right_key = fold_ascii_lowercase(right).replace('.', "");
        let suffixes = ["jr", "sr", "ii", "iii", "iv", "phd", "sa", "inc", "ltd"];
        if !left.is_empty() && !right.is_empty() && !suffixes.contains(&right_key.as_str()) {
            cleaned = format!("{right} {left}");
        }
    }

    let spaced = collapse_whitespace(&space_packed_initials(&cleaned));
    if spaced.is_empty() {
        None
    } else {
        Some(spaced)
    }
}

fn tokenize_person(name: &str) -> Vec<String> {
    fold_ascii_lowercase(name)
        .split(|c: char| c.is_whitespace() || c == '.')
        .map(|token| {
            token
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '-')
                .collect::<String>()
        })
        .filter(|token| !token.is_empty())
        .collect()
}

fn token_matches(a: &str, b: &str) -> (bool, bool) {
    if a == b {
        return (true, false);
    }
    if a.chars().count() == 1 && b.chars().count() > 1 && b.starts_with(a) {
        return (true, true);
    }
    if b.chars().count() == 1 && a.chars().count() > 1 && a.starts_with(b) {
        return (true, true);
    }
    (false, false)
}

fn are_person_tokens_same(a: &[String], b: &[String]) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }

    let (shorter, longer) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if shorter.len() < 2 {
        return false;
    }

    let (first_match, mut used_initial) = token_matches(&shorter[0], &longer[0]);
    if !first_match {
        return false;
    }

    let mut long_idx = 1;
    for short_tok in &shorter[1..] {
        let mut matched = false;
        while long_idx < longer.len() {
            let (is_match, is_init) = token_matches(short_tok, &longer[long_idx]);
            long_idx += 1;
            if is_match {
                if is_init {
                    used_initial = true;
                }
                matched = true;
                break;
            }
        }
        if !matched {
            return false;
        }
    }

    !used_initial || shorter.last() == longer.last()
}

struct PersonEntry {
    name: String,
    tokens: Vec<String>,
    non_initials: usize,
    accented: bool,
}

fn is_richer_person(candidate: &PersonEntry, existing: &PersonEntry) -> bool {
    if candidate.non_initials != existing.non_initials {
        return candidate.non_initials > existing.non_initials;
    }
    if candidate.tokens.len() != existing.tokens.len() {
        return candidate.tokens.len() > existing.tokens.len();
    }
    candidate.accented && !existing.accented
}

pub fn merge_person_lists(a: Option<Vec<String>>, b: Option<Vec<String>>) -> Option<Vec<String>> {
    let mut kept: Vec<PersonEntry> = Vec::new();

    for list in [a, b].into_iter().flatten() {
        for raw in list {
            let Some(cleaned) = clean_person_name(&raw) else {
                continue;
            };
            let tokens = tokenize_person(&cleaned);
            if tokens.is_empty() {
                continue;
            }

            let candidate = PersonEntry {
                non_initials: tokens.iter().filter(|t| t.chars().count() > 1).count(),
                accented: cleaned.chars().any(|c| fold_latin_char(c).is_some()),
                tokens,
                name: cleaned,
            };

            if let Some(existing) = kept
                .iter_mut()
                .find(|entry| are_person_tokens_same(&entry.tokens, &candidate.tokens))
            {
                if is_richer_person(&candidate, existing) {
                    *existing = candidate;
                }
            } else {
                kept.push(candidate);
            }
        }
    }

    if kept.is_empty() {
        None
    } else {
        Some(kept.into_iter().map(|entry| entry.name).collect())
    }
}

fn extract_query_param(url: &str, name: &str) -> Option<String> {
    let query_start = url.find('?')?;
    let query = &url[query_start + 1..];
    let query = query.split('#').next().unwrap_or(query);
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=')
            && k == name
            && !v.is_empty()
        {
            return Some(v.to_string());
        }
    }
    None
}

fn normalize_cover_candidate(raw: &str) -> Option<(String, String, bool)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut url = trimmed
        .replace("http://", "https://")
        .replace("&edge=curl", "");

    if let Some(rest) = url.strip_prefix("https://covers.openlibrary.org/b/id/") {
        let lower_rest = rest.to_ascii_lowercase();
        for suffix in ["-l.jpg", "-m.jpg", "-s.jpg"] {
            if let Some(id_part) = lower_rest.strip_suffix(suffix)
                && !id_part.is_empty()
                && id_part.chars().all(|c| c.is_ascii_digit())
            {
                url = format!("https://covers.openlibrary.org/b/id/{id_part}-L.jpg");
                return Some((format!("ol:{id_part}"), url, false));
            }
        }
    }

    let is_google_content = url.starts_with("https://books.google.com/books/content")
        || url.starts_with("https://books.googleusercontent.com/");
    if is_google_content && let Some(vol_id) = extract_query_param(&url, "id") {
        let is_zoom5 = extract_query_param(&url, "zoom").as_deref() == Some("5");
        return Some((format!("gb:{vol_id}"), url, is_zoom5));
    }

    Some((url.clone(), url, false))
}

pub fn deduplicate_cover_urls(urls: Vec<String>) -> Vec<String> {
    let mut entries: Vec<(String, String, bool)> = Vec::new();
    for raw in urls {
        let Some((key, normalized_url, is_zoom5)) = normalize_cover_candidate(&raw) else {
            continue;
        };

        if let Some(existing) = entries.iter_mut().find(|(k, _, _)| *k == key) {
            if existing.2 && !is_zoom5 {
                existing.1 = normalized_url;
                existing.2 = false;
            }
        } else {
            entries.push((key, normalized_url, is_zoom5));
        }
    }

    let has_better_than_zoom5 = entries.iter().any(|(_, _, is_zoom5)| !is_zoom5);
    entries
        .into_iter()
        .filter(|(_, _, is_zoom5)| !has_better_than_zoom5 || !is_zoom5)
        .map(|(_, url, _)| url)
        .collect()
}

fn replace_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(lt_idx) = rest.find('<') {
        out.push_str(&rest[..lt_idx]);
        let after_lt = &rest[lt_idx + 1..];
        let Some(gt_idx) = after_lt.find('>') else {
            out.push('<');
            out.push_str(after_lt);
            return out;
        };
        let tag_inner = after_lt[..gt_idx].trim().to_ascii_lowercase();
        if tag_inner == "br" || tag_inner == "br/" || tag_inner == "br /" || tag_inner == "/p" {
            out.push('\n');
        }
        rest = &after_lt[gt_idx + 1..];
    }
    out.push_str(rest);
    out
}

fn is_emphasis_boundary(ch: Option<char>) -> bool {
    match ch {
        None => true,
        Some(c) => c.is_whitespace() || ".,;:!?()[]{}\"'¡¿".contains(c),
    }
}

fn strip_markdown_emphasis(line: &str, marker: &str) -> String {
    let marker_chars: Vec<char> = marker.chars().collect();
    let chars: Vec<char> = line.chars().collect();
    let mlen = marker_chars.len();
    let mut out = String::with_capacity(line.len());
    let mut idx = 0;

    while idx < chars.len() {
        let starts_with_marker =
            idx + mlen <= chars.len() && chars[idx..idx + mlen] == marker_chars[..];
        let prev_char = idx.checked_sub(1).map(|i| chars[i]);
        let boundary_ok = mlen > 1 || is_emphasis_boundary(prev_char);

        if starts_with_marker
            && boundary_ok
            && idx + mlen < chars.len()
            && !chars[idx + mlen].is_whitespace()
        {
            let mut end = idx + mlen;
            let mut found_end = None;
            while end + mlen <= chars.len() {
                let matches_end = chars[end..end + mlen] == marker_chars[..];
                let next_char = chars.get(end + mlen).copied();
                let end_boundary_ok = mlen > 1 || is_emphasis_boundary(next_char);
                if matches_end && end_boundary_ok && !chars[end - 1].is_whitespace() {
                    found_end = Some(end);
                    break;
                }
                end += 1;
            }
            if let Some(close_idx) = found_end {
                for &c in &chars[idx + mlen..close_idx] {
                    out.push(c);
                }
                idx = close_idx + mlen;
                continue;
            }
        }

        out.push(chars[idx]);
        idx += 1;
    }

    out
}

pub fn clean_description(raw: &str) -> Option<String> {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let no_html = replace_html_tags(&normalized);
    let mut lines = Vec::new();
    let mut consecutive_empty = 0;

    for raw_line in no_html.split('\n') {
        let stripped = strip_markdown_emphasis(raw_line, "**");
        let stripped = strip_markdown_emphasis(&stripped, "__");
        let stripped = strip_markdown_emphasis(&stripped, "*");
        let stripped = strip_markdown_emphasis(&stripped, "_");
        let collapsed = collapse_whitespace(&stripped);
        if collapsed.is_empty() {
            if !lines.is_empty() && consecutive_empty == 0 {
                lines.push(String::new());
                consecutive_empty = 1;
            }
        } else {
            consecutive_empty = 0;
            lines.push(collapsed);
        }
    }

    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }

    if lines.is_empty() {
        None
    } else {
        Some(lines.join("\n"))
    }
}

fn canonical_stopword_lang(code: &str) -> Option<&'static str> {
    let lower = code.trim().to_ascii_lowercase();
    let base = lower.split(['-', '_']).next().unwrap_or(&lower);
    match base {
        "es" | "spa" | "spanish" => Some("es"),
        "en" | "eng" | "english" => Some("en"),
        "fr" | "fre" | "fra" | "french" => Some("fr"),
        "de" | "ger" | "deu" | "german" => Some("de"),
        "pt" | "por" | "portuguese" => Some("pt"),
        "it" | "ita" | "italian" => Some("it"),
        _ => None,
    }
}

const LANGUAGE_PROFILES: [(&str, &[&str]); 6] = [
    (
        "es",
        &[
            "el", "la", "los", "las", "del", "una", "uno", "unos", "unas", "con", "por", "para",
            "como", "pero", "sus", "sobre", "entre", "desde", "esta", "este", "estos", "estas",
            "tambien", "historia", "novela", "libro", "vida", "mundo", "edicion", "obra", "cuenta",
            "traves", "hacia", "donde", "cuando", "quien", "todo", "todos", "todas", "mas", "sin",
            "nos", "muy", "fue", "son", "ser", "era", "han", "hay",
        ],
    ),
    (
        "en",
        &[
            "the", "and", "of", "to", "in", "is", "that", "with", "for", "from", "his", "her",
            "this", "which", "about", "into", "their", "was", "were", "book", "novel", "story",
            "an", "by", "are", "who", "through", "between", "after", "before", "edition",
            "classic", "presents", "explores", "follows", "tells", "life", "world", "they", "them",
            "its", "when", "where", "been", "have", "has", "had", "not", "but", "out", "all",
            "new", "one", "two", "first", "most", "also", "more", "than", "other",
        ],
    ),
    (
        "fr",
        &[
            "les", "des", "une", "dans", "pour", "avec", "qui", "est", "sur", "par", "son",
            "cette", "mais", "aux", "plus", "roman", "histoire", "vie",
        ],
    ),
    (
        "de",
        &[
            "der", "die", "das", "und", "ein", "eine", "mit", "von", "fur", "auf", "aus", "ist",
            "nicht", "sich", "dem", "den", "buch", "roman",
        ],
    ),
    (
        "pt",
        &[
            "uma", "com", "para", "por", "dos", "das", "nao", "mais", "como", "seu", "sua",
            "sobre", "livro", "historia",
        ],
    ),
    (
        "it",
        &[
            "gli", "delle", "della", "una", "con", "per", "che", "nel", "nella", "dal", "suo",
            "sua", "libro", "storia", "romanzo",
        ],
    ),
];

fn is_foreign_words(words: &[String], target: &str) -> bool {
    if words.len() < 5 {
        return false;
    }

    let mut counts: [usize; 6] = [0; 6];
    for word in words {
        for (idx, (_, stopwords)) in LANGUAGE_PROFILES.iter().enumerate() {
            if stopwords.contains(&word.as_str()) {
                counts[idx] += 1;
            }
        }
    }

    let target_idx = LANGUAGE_PROFILES
        .iter()
        .position(|(lang, _)| *lang == target)
        .unwrap_or(0);
    let target_hits = counts[target_idx];

    for (idx, &foreign_hits) in counts.iter().enumerate() {
        if idx != target_idx
            && ((foreign_hits >= 2 && target_hits == 0)
                || (foreign_hits >= 3 && foreign_hits >= target_hits * 2 + 2))
        {
            return true;
        }
    }

    false
}

pub fn description_matches_language(text: &str, target_lang: &str) -> bool {
    let Some(target) = canonical_stopword_lang(target_lang) else {
        return true;
    };

    let words = comparable_words(text);
    if is_foreign_words(&words, target) {
        return false;
    }

    // Reject descriptions that prepend a foreign summary before a target-language quote.
    if words.len() >= 25 && is_foreign_words(&words[..25], target) {
        return false;
    }

    for paragraph in text.split('\n') {
        let trimmed = paragraph.trim();
        if trimmed.is_empty() {
            continue;
        }
        let para_words = comparable_words(trimmed);
        if is_foreign_words(&para_words, target) {
            return false;
        }
    }

    true
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.and_then(|s| {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn merge_string_lists(a: Option<Vec<String>>, b: Option<Vec<String>>) -> Option<Vec<String>> {
    let mut merged = Vec::new();
    let mut seen = HashSet::new();

    for list in [a, b].into_iter().flatten() {
        for item in list {
            let trimmed = item.trim();
            if trimmed.is_empty() {
                continue;
            }
            let key = trimmed.to_lowercase();
            if seen.insert(key) {
                merged.push(trimmed.to_string());
            }
        }
    }

    if merged.is_empty() {
        None
    } else {
        Some(merged)
    }
}

pub fn merge_metadata(
    base: BookMetadataResponse,
    incoming: BookMetadataResponse,
) -> BookMetadataResponse {
    let base_cover = non_empty(base.cover_url);
    let incoming_cover = non_empty(incoming.cover_url);

    let mut raw_covers = Vec::new();
    if let Some(c) = base_cover {
        raw_covers.push(c);
    }
    if let Some(list) = base.cover_candidates {
        raw_covers.extend(list);
    }
    if let Some(c) = incoming_cover {
        raw_covers.push(c);
    }
    if let Some(list) = incoming.cover_candidates {
        raw_covers.extend(list);
    }
    let deduped_covers = deduplicate_cover_urls(raw_covers);
    let cover_url = deduped_covers.first().cloned();
    let cover_candidates = if deduped_covers.is_empty() {
        None
    } else {
        Some(deduped_covers)
    };

    BookMetadataResponse {
        isbn: non_empty(base.isbn).or_else(|| non_empty(incoming.isbn)),
        isbn_13: non_empty(base.isbn_13).or_else(|| non_empty(incoming.isbn_13)),
        isbn_10: non_empty(base.isbn_10).or_else(|| non_empty(incoming.isbn_10)),
        open_library_id: non_empty(base.open_library_id)
            .or_else(|| non_empty(incoming.open_library_id)),
        oclc_number: non_empty(base.oclc_number).or_else(|| non_empty(incoming.oclc_number)),
        title: non_empty(base.title).or_else(|| non_empty(incoming.title)),
        authors: merge_person_lists(base.authors, incoming.authors),
        translators: merge_person_lists(base.translators, incoming.translators),
        publish_date: non_empty(base.publish_date).or_else(|| non_empty(incoming.publish_date)),
        page_count: base.page_count.or(incoming.page_count),
        cover_url,
        subtitle: non_empty(base.subtitle).or_else(|| non_empty(incoming.subtitle)),
        original_title: non_empty(base.original_title)
            .or_else(|| non_empty(incoming.original_title)),
        publishers: merge_string_lists(base.publishers, incoming.publishers),
        physical_format: non_empty(base.physical_format)
            .or_else(|| non_empty(incoming.physical_format)),
        weight: base.weight.or(incoming.weight),
        dimension_length: base.dimension_length.or(incoming.dimension_length),
        dimension_width: base.dimension_width.or(incoming.dimension_width),
        dimension_depth: base.dimension_depth.or(incoming.dimension_depth),
        subjects: merge_string_lists(base.subjects, incoming.subjects),
        languages: merge_string_lists(base.languages, incoming.languages),
        original_language: non_empty(base.original_language)
            .or_else(|| non_empty(incoming.original_language)),
        description: non_empty(base.description).or_else(|| non_empty(incoming.description)),
        series_name: non_empty(base.series_name).or_else(|| non_empty(incoming.series_name)),
        cover_candidates,
        sources: merge_string_lists(base.sources, incoming.sources),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_between_isbn13_and_isbn10() {
        assert_eq!(
            isbn13_to_isbn10("978-0-441-47812-5"),
            Some("0441478123".to_string())
        );
        assert_eq!(
            isbn10_to_isbn13("0-441-47812-3"),
            Some("9780441478125".to_string())
        );

        // X check digit case
        assert_eq!(
            isbn13_to_isbn10("9780439420891"),
            Some("043942089X".to_string())
        );
        assert_eq!(
            isbn10_to_isbn13("043942089x"),
            Some("9780439420891".to_string())
        );

        // 979 prefix cannot convert to ISBN-10
        assert_eq!(isbn13_to_isbn10("9791032305690"), None);

        // Invalid checksums
        assert!(!is_valid_isbn13("9780441478120"));
        assert!(!is_valid_isbn10("0441478120"));
        assert_eq!(expand_isbn_variants("not-an-isbn"), (None, None));
        assert_eq!(
            expand_isbn_variants("0441478123"),
            (
                Some("9780441478125".to_string()),
                Some("0441478123".to_string())
            )
        );
    }

    #[test]
    fn validates_issn_formats() {
        assert!(is_issn("0378-5955"));
        assert!(is_issn("0028-0836"));
        assert!(is_issn("2049-3630"));
        assert!(is_issn("2434-561X"));
        assert!(!is_issn("0378-5950"));
        assert!(!is_issn("1234567"));
    }

    #[test]
    fn parses_weight_units_to_grams() {
        assert_eq!(parse_weight_grams("450 g"), Some(450.0));
        assert_eq!(parse_weight_grams("0.5 kg"), Some(500.0));
        assert_eq!(parse_weight_grams("10 oz"), Some(283.5));
        assert_eq!(parse_weight_grams("1.2 pounds"), Some(544.3));
        assert_eq!(parse_weight_grams("unknown"), None);
    }

    #[test]
    fn parses_dimensions_units_to_cm() {
        assert_eq!(
            parse_dimensions_cm("8.2 x 5.5 x 1.1 inches"),
            Some((Some(20.83), Some(13.97), Some(2.79)))
        );
        assert_eq!(
            parse_dimensions_cm("21 x 14 x 2.5 cm"),
            Some((Some(21.0), Some(14.0), Some(2.5)))
        );
        assert_eq!(
            parse_dimensions_cm("210 x 140 mm"),
            Some((Some(21.0), Some(14.0), None))
        );
        assert_eq!(parse_dimensions_cm("no dimensions"), None);
    }

    #[test]
    fn merges_and_deduplicates_person_variants() {
        assert_eq!(
            merge_person_lists(
                Some(vec!["Jose Rodríguez".to_string()]),
                Some(vec!["Jose Rodríguez López".to_string()])
            ),
            Some(vec!["Jose Rodríguez López".to_string()])
        );
        assert_eq!(
            merge_person_lists(
                Some(vec!["J.R.R. Tolkien".to_string()]),
                Some(vec!["J. R. R. Tolkien".to_string()])
            ),
            Some(vec!["J. R. R. Tolkien".to_string()])
        );
        assert_eq!(
            merge_person_lists(
                Some(vec!["J. R. R. Tolkien".to_string()]),
                Some(vec!["John Ronald Reuel Tolkien".to_string()])
            ),
            Some(vec!["John Ronald Reuel Tolkien".to_string()])
        );
        assert_eq!(
            merge_person_lists(
                Some(vec!["Gabriel Garcia Marquez".to_string()]),
                Some(vec!["García Márquez, Gabriel, 1927-2014".to_string()])
            ),
            Some(vec!["Gabriel García Márquez".to_string()])
        );
        assert_eq!(
            merge_person_lists(
                Some(vec!["John Smith".to_string(), "A. García".to_string()]),
                Some(vec!["Jane Smith".to_string(), "A. Gómez".to_string()])
            ),
            Some(vec![
                "John Smith".to_string(),
                "A. García".to_string(),
                "Jane Smith".to_string(),
                "A. Gómez".to_string()
            ])
        );
    }

    #[test]
    fn deduplicates_cover_urls_and_upgrades_sizes() {
        let covers = deduplicate_cover_urls(vec![
            "http://covers.openlibrary.org/b/id/42-S.jpg".to_string(),
            "https://covers.openlibrary.org/b/id/42-M.jpg".to_string(),
            "https://covers.openlibrary.org/b/id/42-L.jpg".to_string(),
            "http://books.google.com/books/content?id=abc123&printsec=frontcover&img=1&zoom=5&edge=curl".to_string(),
            "https://books.google.com/books/content?id=abc123&printsec=frontcover&img=1&zoom=1&edge=curl".to_string(),
            "https://books.google.com/books/content?id=tiny99&printsec=frontcover&img=1&zoom=5".to_string(),
        ]);

        assert_eq!(
            covers,
            vec![
                "https://covers.openlibrary.org/b/id/42-L.jpg",
                "https://books.google.com/books/content?id=abc123&printsec=frontcover&img=1&zoom=1"
            ]
        );
    }

    #[test]
    fn cleans_descriptions_and_checks_language() {
        assert_eq!(
            clean_description("<p>*L'Étranger* es una <b>novela</b>.<br>Segunda línea.</p>"),
            Some("L'Étranger es una novela.\nSegunda línea.".to_string())
        );
        assert_eq!(
            clean_description("Texto **importante** con snake_case_name y _énfasis_."),
            Some("Texto importante con snake_case_name y énfasis.".to_string())
        );

        let spanish = "Esta novela cuenta la historia de un viaje extraordinario por el mundo antiguo y la vida de sus protagonistas desde su juventud hasta su regreso.";
        let english = "This novel tells the story of an extraordinary journey through the ancient world and the life of its main characters from youth to their return.";
        let french = "Dans ce roman, une histoire sur la vie des personnages qui voyagent avec courage pour découvrir un monde inconnu mais plein de mystères.";

        assert!(description_matches_language(spanish, "es"));
        assert!(!description_matches_language(english, "es"));
        assert!(!description_matches_language(french, "es"));
        assert!(description_matches_language(english, "en"));
        assert!(!description_matches_language(spanish, "en"));
    }

    #[test]
    fn rejects_mixed_language_and_short_foreign_descriptions() {
        let mixed = "Presents the classic Spanish tale of chivalry and abiding optimism, depicting the exploits of a knight who attempts to bring justice and truth to the world, accompanied by essays, notes, and a study of Cervantes's language. \"Esta edición reproduce el texto crítico y las notas de Francisco Rico, a su vez coordinador del volumen, y se completa con estudios de escritores y filólogos. Como novedad, la presente edición cuenta con un prólogo de Darío Villanueva, escrito especialmente para la ocasión.\"--Casadellibro.";

        assert!(!description_matches_language(mixed, "es"));

        let bilingual_paragraphs = "Esta edición en castellano recoge el texto completo con notas del editor.\nThis edition also includes an introduction written in English for readers.";
        assert!(!description_matches_language(bilingual_paragraphs, "es"));

        let short_english = "A classic tale of magic and adventure in the ancient world.";
        assert!(!description_matches_language(short_english, "es"));

        let spanish_with_english_title = "Esta edición en castellano recoge la célebre novela The Lord of the Rings con nuevas ilustraciones y notas del traductor.";
        assert!(description_matches_language(
            spanish_with_english_title,
            "es"
        ));
    }

    #[test]
    fn merges_metadata_and_deduplicates_lists() {
        let base = BookMetadataResponse {
            isbn: Some("9788497592208".to_string()),
            title: Some("El nombre de la rosa".to_string()),
            authors: Some(vec!["Umberto Eco".to_string()]),
            sources: Some(vec!["google_books".to_string()]),
            ..Default::default()
        };

        let incoming = BookMetadataResponse {
            title: Some("The Name of the Rose".to_string()),
            authors: Some(vec![
                "umberto eco".to_string(),
                "Ricardo Pochtar".to_string(),
            ]),
            publishers: Some(vec!["Lumen".to_string()]),
            page_count: Some(640),
            cover_url: Some("https://covers.openlibrary.org/b/id/1-L.jpg".to_string()),
            cover_candidates: Some(vec![
                "https://covers.openlibrary.org/b/id/1-L.jpg".to_string(),
                "https://covers.openlibrary.org/b/id/2-L.jpg".to_string(),
            ]),
            sources: Some(vec!["open_library".to_string()]),
            ..Default::default()
        };

        let merged = merge_metadata(base, incoming);
        assert_eq!(merged.title.as_deref(), Some("El nombre de la rosa"));
        assert_eq!(
            merged.authors,
            Some(vec![
                "Umberto Eco".to_string(),
                "Ricardo Pochtar".to_string()
            ])
        );
        assert_eq!(merged.publishers, Some(vec!["Lumen".to_string()]));
        assert_eq!(merged.page_count, Some(640));
        assert_eq!(
            merged.cover_url.as_deref(),
            Some("https://covers.openlibrary.org/b/id/1-L.jpg")
        );
        assert_eq!(merged.cover_candidates.as_ref().map(|c| c.len()), Some(2));
        assert_eq!(
            merged.sources,
            Some(vec!["google_books".to_string(), "open_library".to_string()])
        );
    }
}
