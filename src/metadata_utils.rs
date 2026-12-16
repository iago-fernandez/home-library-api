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

    let mut base_covers = base.cover_candidates.unwrap_or_default();
    if let Some(ref c) = base_cover {
        base_covers.insert(0, c.clone());
    }
    let mut incoming_covers = incoming.cover_candidates.unwrap_or_default();
    if let Some(ref c) = incoming_cover {
        incoming_covers.insert(0, c.clone());
    }
    let cover_candidates = merge_string_lists(Some(base_covers), Some(incoming_covers));
    let cover_url = base_cover.or(incoming_cover).or_else(|| {
        cover_candidates
            .as_ref()
            .and_then(|list| list.first().cloned())
    });

    BookMetadataResponse {
        isbn: non_empty(base.isbn).or_else(|| non_empty(incoming.isbn)),
        isbn_13: non_empty(base.isbn_13).or_else(|| non_empty(incoming.isbn_13)),
        isbn_10: non_empty(base.isbn_10).or_else(|| non_empty(incoming.isbn_10)),
        open_library_id: non_empty(base.open_library_id)
            .or_else(|| non_empty(incoming.open_library_id)),
        oclc_number: non_empty(base.oclc_number).or_else(|| non_empty(incoming.oclc_number)),
        title: non_empty(base.title).or_else(|| non_empty(incoming.title)),
        authors: merge_string_lists(base.authors, incoming.authors),
        translators: merge_string_lists(base.translators, incoming.translators),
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
