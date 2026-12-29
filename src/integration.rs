use crate::metadata_utils::{
    clean_description, clean_identifier, deduplicate_cover_urls, description_matches_language,
    expand_isbn_variants, is_issn, is_valid_isbn10, is_valid_isbn13, merge_metadata,
    merge_person_lists, parse_dimensions_cm, parse_weight_grams, texts_equivalent,
};
use crate::models::BookMetadataResponse;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::env;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};

const CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const CACHE_MAX_ENTRIES: usize = 512;
pub const MAX_COVER_BYTES: usize = 5 * 1024 * 1024;
const MAX_COVER_REDIRECTS: usize = 3;

#[derive(Debug)]
pub enum CoverDownloadError {
    InvalidUrl(&'static str),
    BlockedHost,
    TooLarge,
    UpstreamFailed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MetadataSource {
    GoogleBooks,
    Bne,
    OpenLibrary,
    OpenBd,
    Crossref,
}

impl MetadataSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::GoogleBooks => "google_books",
            Self::Bne => "bne",
            Self::OpenLibrary => "open_library",
            Self::OpenBd => "openbd",
            Self::Crossref => "crossref",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_lowercase().as_str() {
            "google_books" | "google" => Some(Self::GoogleBooks),
            "bne" => Some(Self::Bne),
            "open_library" | "openlibrary" => Some(Self::OpenLibrary),
            "openbd" => Some(Self::OpenBd),
            "crossref" => Some(Self::Crossref),
            _ => None,
        }
    }

    fn all() -> HashSet<Self> {
        HashSet::from([
            Self::GoogleBooks,
            Self::Bne,
            Self::OpenLibrary,
            Self::OpenBd,
            Self::Crossref,
        ])
    }
}

#[derive(Debug, Clone, Default)]
pub struct LookupOptions {
    pub sources: Option<String>,
    pub lang: Option<String>,
}

struct CachedEntry {
    data: BookMetadataResponse,
    expires_at: Instant,
}

fn metadata_cache() -> &'static RwLock<HashMap<String, CachedEntry>> {
    static CACHE: OnceLock<RwLock<HashMap<String, CachedEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

fn http_client() -> reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            let user_agent = format!("{}/{}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
            reqwest::Client::builder()
                .user_agent(user_agent)
                .timeout(Duration::from_secs(6))
                .build()
                .expect("Failed to initialize HTTP client")
        })
        .clone()
}

pub fn parse_enabled_sources(sources: Option<&str>) -> HashSet<MetadataSource> {
    let Some(raw) = sources else {
        return MetadataSource::all();
    };
    let parsed: HashSet<MetadataSource> =
        raw.split(',').filter_map(MetadataSource::parse).collect();
    if parsed.is_empty() {
        MetadataSource::all()
    } else {
        parsed
    }
}

fn normalize_lang(lang: Option<&str>) -> Option<String> {
    lang.map(|l| l.trim().to_lowercase())
        .filter(|l| !l.is_empty())
        .map(|l| l.split(['-', '_']).next().unwrap_or(&l).to_string())
}

fn language_matches(preferred: &str, languages: Option<&[String]>) -> bool {
    let Some(langs) = languages else {
        return false;
    };
    let aliases: &[&str] = match preferred {
        "es" | "spa" => &["es", "spa", "spanish"],
        "en" | "eng" => &["en", "eng", "english"],
        "fr" | "fre" | "fra" => &["fr", "fre", "fra", "french"],
        "de" | "ger" | "deu" => &["de", "ger", "deu", "german"],
        "it" | "ita" => &["it", "ita", "italian"],
        "pt" | "por" => &["pt", "por", "portuguese"],
        "ja" | "jpn" => &["ja", "jpn", "japanese"],
        other => return langs.iter().any(|l| l.trim().eq_ignore_ascii_case(other)),
    };

    langs.iter().any(|lang| {
        let norm = lang.trim().to_lowercase();
        let base = norm.split(['-', '_']).next().unwrap_or(&norm);
        aliases.contains(&base)
    })
}

fn build_cache_key(
    clean_id: &str,
    enabled: &HashSet<MetadataSource>,
    lang: Option<&str>,
) -> String {
    let mut names: Vec<&str> = enabled.iter().map(|s| s.as_str()).collect();
    names.sort_unstable();
    format!("{}|{}|{}", clean_id, names.join(","), lang.unwrap_or(""))
}

fn cache_get(key: &str) -> Option<BookMetadataResponse> {
    let now = Instant::now();
    let guard = metadata_cache().read().ok()?;
    let entry = guard.get(key)?;
    if entry.expires_at > now {
        Some(entry.data.clone())
    } else {
        None
    }
}

fn cache_set(key: String, data: BookMetadataResponse) {
    let Ok(mut guard) = metadata_cache().write() else {
        return;
    };
    let now = Instant::now();
    if guard.len() >= CACHE_MAX_ENTRIES {
        guard.retain(|_, v| v.expires_at > now);
        if guard.len() >= CACHE_MAX_ENTRIES
            && let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, v)| v.expires_at)
                .map(|(k, _)| k.clone())
        {
            guard.remove(&oldest_key);
        }
    }
    guard.insert(
        key,
        CachedEntry {
            data,
            expires_at: now + CACHE_TTL,
        },
    );
}

fn percent_encode(input: &str) -> String {
    let mut encoded = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(char::from(byte));
            }
            _ => {
                encoded.push('%');
                let hi = (byte >> 4) & 0x0f;
                let lo = byte & 0x0f;
                let to_hex = |n: u8| -> char {
                    if n < 10 {
                        char::from(b'0' + n)
                    } else {
                        char::from(b'A' + (n - 10))
                    }
                };
                encoded.push(to_hex(hi));
                encoded.push(to_hex(lo));
            }
        }
    }
    encoded
}

fn build_query_url(base: &str, params: &[(&str, &str)]) -> String {
    if params.is_empty() {
        return base.to_string();
    }
    let query: Vec<String> = params
        .iter()
        .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
        .collect();
    format!("{base}?{}", query.join("&"))
}

fn clean_google_cover_url(raw: &str) -> String {
    raw.replace("http://", "https://").replace("&edge=curl", "")
}

async fn fetch_google_books_single(
    query: &str,
    identifier: &str,
    clean_id: &str,
) -> Result<Option<BookMetadataResponse>, reqwest::Error> {
    let mut params = vec![("q", query.to_string()), ("maxResults", "1".to_string())];
    if let Ok(api_key) = env::var("GOOGLE_BOOKS_API_KEY")
        && !api_key.trim().is_empty()
    {
        params.push(("key", api_key));
    }
    let param_refs: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let url = build_query_url("https://www.googleapis.com/books/v1/volumes", &param_refs);

    let response = http_client().get(&url).send().await?;

    if !response.status().is_success() {
        tracing::debug!(
            status = %response.status(),
            "Google Books lookup returned non-success status"
        );
        return Ok(None);
    }

    let raw_data: Value = response.json().await?;
    let Some(vol_info) = raw_data
        .get("items")
        .and_then(|i| i.as_array())
        .and_then(|arr| arr.first())
        .and_then(|item| item.get("volumeInfo"))
    else {
        return Ok(None);
    };

    let title = vol_info
        .get("title")
        .and_then(|t| t.as_str())
        .map(String::from);
    let subtitle = vol_info
        .get("subtitle")
        .and_then(|s| s.as_str())
        .map(String::from);
    let publish_date = vol_info
        .get("publishedDate")
        .and_then(|d| d.as_str())
        .map(String::from);
    let page_count = vol_info
        .get("pageCount")
        .and_then(|p| p.as_i64())
        .and_then(|p| i32::try_from(p).ok())
        .filter(|&p| p > 0);
    let description = vol_info
        .get("description")
        .and_then(|d| d.as_str())
        .and_then(clean_description);

    let mut cover_candidates = Vec::new();
    if let Some(imgs) = vol_info.get("imageLinks") {
        for size_key in [
            "extraLarge",
            "large",
            "medium",
            "thumbnail",
            "smallThumbnail",
        ] {
            if let Some(url) = imgs.get(size_key).and_then(|u| u.as_str()) {
                cover_candidates.push(clean_google_cover_url(url));
                break;
            }
        }
    }
    let cover_url = cover_candidates.first().cloned();
    let cover_candidates = if cover_candidates.is_empty() {
        None
    } else {
        Some(cover_candidates)
    };

    let extract_array = |key: &str| -> Option<Vec<String>> {
        let list: Vec<String> = vol_info
            .get(key)
            .and_then(|a| a.as_array())
            .into_iter()
            .flatten()
            .filter_map(|item| item.as_str().map(String::from))
            .collect();
        if list.is_empty() { None } else { Some(list) }
    };

    let authors = extract_array("authors");
    let publishers = vol_info
        .get("publisher")
        .and_then(|p| p.as_str())
        .map(|p| vec![p.to_string()]);
    let subjects = extract_array("categories");
    let languages = vol_info
        .get("language")
        .and_then(|l| l.as_str())
        .map(|l| vec![l.to_string()]);

    let (mut isbn_13, mut isbn_10) = expand_isbn_variants(clean_id);
    if let Some(identifiers) = vol_info
        .get("industryIdentifiers")
        .and_then(|i| i.as_array())
    {
        for id_obj in identifiers {
            if let (Some(id_type), Some(id_val)) = (
                id_obj.get("type").and_then(|t| t.as_str()),
                id_obj.get("identifier").and_then(|i| i.as_str()),
            ) {
                if id_type == "ISBN_13" && isbn_13.is_none() {
                    isbn_13 = Some(id_val.to_string());
                } else if id_type == "ISBN_10" && isbn_10.is_none() {
                    isbn_10 = Some(id_val.to_string());
                }
            }
        }
    }

    Ok(Some(BookMetadataResponse {
        isbn: Some(identifier.to_string()),
        isbn_13,
        isbn_10,
        title,
        authors,
        publish_date,
        page_count,
        cover_url,
        subtitle,
        publishers,
        subjects,
        languages,
        description,
        cover_candidates,
        sources: Some(vec!["google_books".to_string()]),
        ..Default::default()
    }))
}

async fn fetch_google_books_metadata(
    identifier: &str,
) -> Result<Option<BookMetadataResponse>, reqwest::Error> {
    let clean_id = clean_identifier(identifier);
    let query = if clean_id.starts_with("OL") || clean_id.starts_with("OCLC") {
        clean_id.clone()
    } else {
        format!("isbn:{clean_id}")
    };

    if let Some(result) = fetch_google_books_single(&query, identifier, &clean_id).await? {
        return Ok(Some(result));
    }

    // Retry with the alternate ISBN variant when Google Books only indexes ISBN-10 or ISBN-13
    let (isbn13, isbn10) = expand_isbn_variants(&clean_id);
    let alternate = if isbn13.as_deref() == Some(clean_id.as_str()) {
        isbn10
    } else {
        isbn13
    };
    if let Some(alt) = alternate {
        let alt_query = format!("isbn:{alt}");
        return fetch_google_books_single(&alt_query, identifier, &clean_id).await;
    }

    Ok(None)
}

fn extract_openlibrary_description(value: Option<&Value>) -> Option<String> {
    let val = value?;
    if let Some(text) = val.as_str() {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Some(text) = val.get("value").and_then(|v| v.as_str()) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn extract_openlibrary_cover_urls(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_i64())
        .filter(|&id| id > 0)
        .map(|id| format!("https://covers.openlibrary.org/b/id/{id}-L.jpg"))
        .collect()
}

fn parse_openlibrary_edition_and_work(
    identifier: &str,
    clean_id: &str,
    edition: &Value,
    work: Option<&Value>,
) -> BookMetadataResponse {
    let edition_title = edition
        .get("title")
        .and_then(|t| t.as_str())
        .map(String::from);
    let subtitle = edition
        .get("subtitle")
        .and_then(|s| s.as_str())
        .map(String::from);
    let work_title = work
        .and_then(|w| w.get("title"))
        .and_then(|t| t.as_str())
        .map(String::from);

    let title = edition_title.clone().or_else(|| work_title.clone());
    let original_title = match (&edition_title, &work_title) {
        (Some(ed), Some(wk)) if !texts_equivalent(ed, wk) => Some(wk.clone()),
        _ => None,
    };

    let publish_date = edition
        .get("publish_date")
        .and_then(|d| d.as_str())
        .map(String::from);
    let page_count = edition
        .get("number_of_pages")
        .and_then(|p| p.as_i64())
        .and_then(|p| i32::try_from(p).ok())
        .filter(|&p| p > 0);
    let physical_format = edition
        .get("physical_format")
        .and_then(|f| f.as_str())
        .map(String::from);
    let weight = edition
        .get("weight")
        .and_then(|w| w.as_str())
        .and_then(parse_weight_grams);
    let (dimension_length, dimension_width, dimension_depth) = edition
        .get("physical_dimensions")
        .or_else(|| edition.get("dimensions"))
        .and_then(|d| d.as_str())
        .and_then(parse_dimensions_cm)
        .unwrap_or((None, None, None));

    let extract_str_array = |obj: &Value, key: &str| -> Option<Vec<String>> {
        let list: Vec<String> = obj
            .get(key)
            .and_then(|a| a.as_array())
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(String::from))
            .collect();
        if list.is_empty() { None } else { Some(list) }
    };

    let publishers = extract_str_array(edition, "publishers");
    let series_name = edition
        .get("series")
        .and_then(|s| s.as_array())
        .and_then(|arr| arr.first())
        .and_then(|v| v.as_str())
        .map(String::from);

    let edition_subjects = extract_str_array(edition, "subjects");
    let work_subjects = work.and_then(|w| extract_str_array(w, "subjects"));
    let subjects = match (edition_subjects, work_subjects) {
        (Some(mut a), Some(b)) => {
            a.extend(b);
            Some(a)
        }
        (a, b) => a.or(b),
    };

    let description = extract_openlibrary_description(edition.get("description"))
        .or_else(|| work.and_then(|w| extract_openlibrary_description(w.get("description"))))
        .and_then(|text| clean_description(&text));

    let languages_list: Vec<String> = edition
        .get("languages")
        .and_then(|l| l.as_array())
        .into_iter()
        .flatten()
        .filter_map(|lang| lang.get("key").and_then(|k| k.as_str()))
        .map(|key| key.replace("/languages/", ""))
        .collect();
    let languages = if languages_list.is_empty() {
        None
    } else {
        Some(languages_list)
    };

    let mut covers = extract_openlibrary_cover_urls(edition.get("covers"));
    if let Some(w) = work {
        let work_covers = extract_openlibrary_cover_urls(w.get("covers"));
        let mut added = 0;
        for url in work_covers {
            if !covers.contains(&url) {
                covers.push(url);
                added += 1;
                if added >= 3 {
                    break;
                }
            }
        }
    }
    let covers = deduplicate_cover_urls(covers);
    let cover_url = covers.first().cloned();
    let cover_candidates = if covers.is_empty() {
        None
    } else {
        Some(covers)
    };

    let (mut isbn_13, mut isbn_10) = expand_isbn_variants(clean_id);
    if isbn_13.is_none() {
        isbn_13 = edition
            .get("isbn_13")
            .and_then(|a| a.as_array())
            .and_then(|a| a.first())
            .and_then(|v| v.as_str())
            .map(String::from);
    }
    if isbn_10.is_none() {
        isbn_10 = edition
            .get("isbn_10")
            .and_then(|a| a.as_array())
            .and_then(|a| a.first())
            .and_then(|v| v.as_str())
            .map(String::from);
    }
    let open_library_id = edition
        .get("key")
        .and_then(|k| k.as_str())
        .map(|k| k.trim_start_matches("/books/").to_string())
        .filter(|k| !k.is_empty());
    let oclc_number = edition
        .get("oclc_numbers")
        .and_then(|a| a.as_array())
        .and_then(|a| a.first())
        .and_then(|v| v.as_str())
        .map(String::from);

    BookMetadataResponse {
        isbn: Some(identifier.to_string()),
        isbn_13,
        isbn_10,
        open_library_id,
        oclc_number,
        title,
        publish_date,
        page_count,
        cover_url,
        subtitle,
        original_title,
        publishers,
        physical_format,
        weight,
        dimension_length,
        dimension_width,
        dimension_depth,
        subjects,
        languages,
        description,
        series_name,
        cover_candidates,
        sources: Some(vec!["open_library".to_string()]),
        ..Default::default()
    }
}

async fn fetch_openlibrary_books_api(
    identifier: &str,
    clean_id: &str,
) -> Result<Option<BookMetadataResponse>, reqwest::Error> {
    let (isbn13, isbn10) = expand_isbn_variants(clean_id);
    let bibkeys = if clean_id.starts_with("OL") {
        format!("OLID:{clean_id}")
    } else if clean_id.starts_with("OCLC") {
        let numeric_oclc = clean_id.replace("OCLC", "");
        format!("OCLC:{numeric_oclc}")
    } else if isbn13.is_some() || isbn10.is_some() {
        let mut keys = Vec::new();
        if let Some(ref i13) = isbn13 {
            keys.push(format!("ISBN:{i13}"));
        }
        if let Some(ref i10) = isbn10 {
            keys.push(format!("ISBN:{i10}"));
        }
        keys.join(",")
    } else if clean_id.len() == 10 || clean_id.len() == 13 {
        format!("ISBN:{clean_id}")
    } else if is_issn(clean_id) {
        format!("ISSN:{clean_id}")
    } else {
        format!("OCLC:{clean_id}")
    };

    let url = build_query_url(
        "https://openlibrary.org/api/books",
        &[
            ("bibkeys", bibkeys.as_str()),
            ("format", "json"),
            ("jscmd", "data"),
        ],
    );
    let response = http_client().get(&url).send().await?;

    if !response.status().is_success() {
        return Ok(None);
    }

    let raw_data: Value = response.json().await?;
    let Some(book_data) = raw_data.as_object().and_then(|obj| obj.values().next()) else {
        return Ok(None);
    };

    let title = book_data
        .get("title")
        .and_then(|t| t.as_str())
        .map(String::from);
    let subtitle = book_data
        .get("subtitle")
        .and_then(|s| s.as_str())
        .map(String::from);
    let publish_date = book_data
        .get("publish_date")
        .and_then(|d| d.as_str())
        .map(String::from);
    let page_count = book_data
        .get("number_of_pages")
        .and_then(|p| p.as_i64())
        .and_then(|p| i32::try_from(p).ok())
        .filter(|&p| p > 0);
    let physical_format = book_data
        .get("physical_format")
        .and_then(|f| f.as_str())
        .map(String::from);

    let mut cover_candidates = Vec::new();
    if let Some(covers) = book_data.get("cover") {
        for size_key in ["large", "medium", "small"] {
            if let Some(url) = covers.get(size_key).and_then(|u| u.as_str()) {
                cover_candidates.push(url.to_string());
                break;
            }
        }
    }
    let cover_url = cover_candidates.first().cloned();
    let cover_candidates = if cover_candidates.is_empty() {
        None
    } else {
        Some(cover_candidates)
    };

    let weight = book_data
        .get("weight")
        .and_then(|w| w.as_str())
        .and_then(parse_weight_grams);
    let (dimension_length, dimension_width, dimension_depth) = book_data
        .get("dimensions")
        .and_then(|d| d.as_str())
        .and_then(parse_dimensions_cm)
        .unwrap_or((None, None, None));

    let extract_first_id = |key: &str| -> Option<String> {
        book_data
            .get("identifiers")
            .and_then(|ids| ids.get(key))
            .and_then(|arr| arr.as_array())
            .and_then(|arr| arr.first())
            .and_then(|v| v.as_str())
            .map(String::from)
    };
    let mut final_isbn_13 = isbn13;
    let mut final_isbn_10 = isbn10;
    if final_isbn_13.is_none() {
        final_isbn_13 = extract_first_id("isbn_13");
    }
    if final_isbn_10.is_none() {
        final_isbn_10 = extract_first_id("isbn_10");
    }
    let open_library_id = extract_first_id("openlibrary").or_else(|| {
        if clean_id.starts_with("OL") {
            Some(clean_id.to_string())
        } else {
            None
        }
    });
    let oclc_number = extract_first_id("oclc");

    let extract_name_array = |key: &str| -> Option<Vec<String>> {
        let list: Vec<String> = book_data
            .get(key)
            .and_then(|a| a.as_array())
            .into_iter()
            .flatten()
            .filter_map(|item| item.get("name").and_then(|n| n.as_str()).map(String::from))
            .collect();
        if list.is_empty() { None } else { Some(list) }
    };

    let authors = extract_name_array("authors");
    let publishers = extract_name_array("publishers");
    let subjects = extract_name_array("subjects");

    let languages_list: Vec<String> = book_data
        .get("languages")
        .and_then(|l| l.as_array())
        .into_iter()
        .flatten()
        .filter_map(|lang| lang.get("key").and_then(|k| k.as_str()))
        .map(|key| key.replace("/languages/", ""))
        .collect();
    let languages = if languages_list.is_empty() {
        None
    } else {
        Some(languages_list)
    };

    Ok(Some(BookMetadataResponse {
        isbn: Some(identifier.to_string()),
        isbn_13: final_isbn_13,
        isbn_10: final_isbn_10,
        open_library_id,
        oclc_number,
        title,
        authors,
        publish_date,
        page_count,
        cover_url,
        subtitle,
        publishers,
        physical_format,
        weight,
        dimension_length,
        dimension_width,
        dimension_depth,
        subjects,
        languages,
        cover_candidates,
        sources: Some(vec!["open_library".to_string()]),
        ..Default::default()
    }))
}

async fn fetch_openlibrary_edition_work(
    identifier: &str,
    clean_id: &str,
) -> Result<Option<BookMetadataResponse>, reqwest::Error> {
    let url = if clean_id.starts_with("OL") && clean_id.ends_with('M') {
        format!("https://openlibrary.org/books/{clean_id}.json")
    } else if is_valid_isbn13(clean_id)
        || is_valid_isbn10(clean_id)
        || clean_id.len() == 10
        || clean_id.len() == 13
    {
        format!("https://openlibrary.org/isbn/{clean_id}.json")
    } else {
        return Ok(None);
    };

    let response = http_client().get(&url).send().await?;
    if !response.status().is_success() {
        return Ok(None);
    }
    let edition: Value = response.json().await?;

    let work = if let Some(work_key) = edition
        .get("works")
        .and_then(|w| w.as_array())
        .and_then(|arr| arr.first())
        .and_then(|w| w.get("key"))
        .and_then(|k| k.as_str())
    {
        let work_url = format!("https://openlibrary.org{work_key}.json");
        match http_client().get(&work_url).send().await {
            Ok(resp) if resp.status().is_success() => resp.json::<Value>().await.ok(),
            _ => None,
        }
    } else {
        None
    };

    Ok(Some(parse_openlibrary_edition_and_work(
        identifier,
        clean_id,
        &edition,
        work.as_ref(),
    )))
}

async fn fetch_openlibrary_search_isbn(
    identifier: &str,
    clean_id: &str,
) -> Result<Option<BookMetadataResponse>, reqwest::Error> {
    let url = build_query_url(
        "https://openlibrary.org/search.json",
        &[("isbn", clean_id), ("limit", "1")],
    );
    let response = http_client().get(&url).send().await?;

    if !response.status().is_success() {
        return Ok(None);
    }

    let raw_data: Value = response.json().await?;
    let Some(doc) = raw_data
        .get("docs")
        .and_then(|d| d.as_array())
        .and_then(|arr| arr.first())
    else {
        return Ok(None);
    };

    let title = doc.get("title").and_then(|t| t.as_str()).map(String::from);
    let publish_date = doc
        .get("first_publish_year")
        .and_then(|y| y.as_i64())
        .map(|y| y.to_string());
    let page_count = doc
        .get("number_of_pages_median")
        .and_then(|p| p.as_i64())
        .and_then(|p| i32::try_from(p).ok())
        .filter(|&p| p > 0);

    let extract_str_array = |key: &str| -> Option<Vec<String>> {
        let list: Vec<String> = doc
            .get(key)
            .and_then(|a| a.as_array())
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(String::from))
            .collect();
        if list.is_empty() { None } else { Some(list) }
    };

    let authors = extract_str_array("author_name");
    let publishers = extract_str_array("publisher");
    let languages = extract_str_array("language");
    let subjects = extract_str_array("subject");
    let cover_url = doc
        .get("cover_i")
        .and_then(|c| c.as_i64())
        .filter(|&id| id > 0)
        .map(|id| format!("https://covers.openlibrary.org/b/id/{id}-L.jpg"));
    let cover_candidates = cover_url.clone().map(|u| vec![u]);
    let (isbn_13, isbn_10) = expand_isbn_variants(clean_id);

    Ok(Some(BookMetadataResponse {
        isbn: Some(identifier.to_string()),
        isbn_13,
        isbn_10,
        title,
        authors,
        publish_date,
        page_count,
        cover_url,
        publishers,
        subjects,
        languages,
        cover_candidates,
        sources: Some(vec!["open_library".to_string()]),
        ..Default::default()
    }))
}

async fn fetch_openlibrary_metadata(
    identifier: &str,
) -> Result<Option<BookMetadataResponse>, reqwest::Error> {
    let clean_id = clean_identifier(identifier);
    let (books_res, edition_res) = tokio::join!(
        fetch_openlibrary_books_api(identifier, &clean_id),
        fetch_openlibrary_edition_work(identifier, &clean_id)
    );

    let mut merged: Option<BookMetadataResponse> = None;
    let mut had_transport_error: Option<reqwest::Error> = None;

    match books_res {
        Ok(Some(data)) => merged = Some(data),
        Ok(None) => {}
        Err(err) => had_transport_error = Some(err),
    }

    match edition_res {
        Ok(Some(data)) => {
            merged = Some(match merged {
                Some(existing) => merge_metadata(existing, data),
                None => data,
            });
        }
        Ok(None) => {}
        Err(err) => {
            if had_transport_error.is_none() {
                had_transport_error = Some(err);
            }
        }
    }

    let needs_search_fallback = match &merged {
        None => true,
        Some(m) => m.title.is_none() || m.authors.is_none(),
    };

    if needs_search_fallback
        && (is_valid_isbn13(&clean_id)
            || is_valid_isbn10(&clean_id)
            || clean_id.len() == 10
            || clean_id.len() == 13)
        && let Ok(Some(search_data)) = fetch_openlibrary_search_isbn(identifier, &clean_id).await
    {
        merged = Some(match merged {
            Some(existing) => merge_metadata(existing, search_data),
            None => search_data,
        });
    }

    if merged.is_none()
        && let Some(err) = had_transport_error
    {
        return Err(err);
    }

    Ok(merged)
}

fn format_openbd_pubdate(raw: &str) -> Option<String> {
    let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
    match digits.len() {
        8 => Some(format!(
            "{}-{}-{}",
            &digits[0..4],
            &digits[4..6],
            &digits[6..8]
        )),
        6 => Some(format!("{}-{}", &digits[0..4], &digits[4..6])),
        4 => Some(digits),
        _ if !raw.trim().is_empty() => Some(raw.trim().to_string()),
        _ => None,
    }
}

fn parse_openbd_record(
    identifier: &str,
    clean_id: &str,
    record: &Value,
) -> Option<BookMetadataResponse> {
    let summary = record.get("summary")?;
    let base_title = summary
        .get("title")
        .and_then(|t| t.as_str())
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(String::from);
    let volume = summary
        .get("volume")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty());

    let title = match (base_title, volume) {
        (Some(t), Some(v)) if !t.contains(v) => Some(format!("{t} {v}")),
        (t, _) => t,
    };

    let authors = summary
        .get("author")
        .and_then(|a| a.as_str())
        .map(|raw| {
            raw.split(['、', ';'])
                .map(|part| {
                    part.split(['／', '/'])
                        .next()
                        .unwrap_or(part)
                        .trim()
                        .to_string()
                })
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        })
        .filter(|list| !list.is_empty());

    let publishers = summary
        .get("publisher")
        .and_then(|p| p.as_str())
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| vec![p.to_string()]);

    let publish_date = summary
        .get("pubdate")
        .and_then(|d| d.as_str())
        .and_then(format_openbd_pubdate);

    let series_name = summary
        .get("series")
        .and_then(|s| s.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);

    let cover_url = summary
        .get("cover")
        .and_then(|c| c.as_str())
        .map(str::trim)
        .filter(|c| c.starts_with("http"))
        .map(|c| c.replace("http://", "https://"));
    let cover_candidates = cover_url.clone().map(|c| vec![c]);

    let description = record
        .pointer("/onix/CollateralDetail/TextContent")
        .and_then(|v| v.as_array())
        .and_then(|arr| {
            arr.iter()
                .find(|item| item.get("TextType").and_then(|t| t.as_str()) == Some("03"))
                .or_else(|| arr.first())
                .and_then(|item| item.get("Text"))
                .and_then(|t| t.as_str())
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(String::from)
        });

    let page_count = record
        .pointer("/onix/DescriptiveDetail/Extent")
        .and_then(|v| v.as_array())
        .and_then(|arr| {
            arr.iter().find_map(|item| {
                let val = item.get("ExtentValue")?;
                val.as_i64()
                    .or_else(|| val.as_str().and_then(|s| s.parse::<i64>().ok()))
                    .and_then(|n| i32::try_from(n).ok())
                    .filter(|&n| n > 0)
            })
        });

    if title.is_none() && cover_url.is_none() {
        return None;
    }

    let (isbn_13, isbn_10) = expand_isbn_variants(clean_id);
    Some(BookMetadataResponse {
        isbn: Some(identifier.to_string()),
        isbn_13,
        isbn_10,
        title,
        authors,
        publish_date,
        page_count,
        cover_url,
        publishers,
        languages: Some(vec!["ja".to_string()]),
        description,
        series_name,
        cover_candidates,
        sources: Some(vec!["openbd".to_string()]),
        ..Default::default()
    })
}

async fn fetch_openbd_metadata(
    identifier: &str,
) -> Result<Option<BookMetadataResponse>, reqwest::Error> {
    let clean_id = clean_identifier(identifier);
    let (isbn13, isbn10) = expand_isbn_variants(&clean_id);
    let Some(query_isbn) = isbn13.or(isbn10) else {
        return Ok(None);
    };

    let url = build_query_url(
        "https://api.openbd.jp/v1/get",
        &[("isbn", query_isbn.as_str())],
    );
    let response = http_client().get(&url).send().await?;

    if !response.status().is_success() {
        return Ok(None);
    }

    let raw_data: Value = response.json().await?;
    let Some(first) = raw_data.as_array().and_then(|arr| arr.first()) else {
        return Ok(None);
    };
    if first.is_null() {
        return Ok(None);
    }

    Ok(parse_openbd_record(identifier, &clean_id, first))
}

fn parse_crossref_date_parts(item: &Value) -> Option<String> {
    let parts = item
        .pointer("/published/date-parts/0")
        .or_else(|| item.pointer("/published-print/date-parts/0"))
        .or_else(|| item.pointer("/issued/date-parts/0"))
        .and_then(|v| v.as_array())?;

    let year = parts.first()?.as_i64()?;
    match (
        parts.get(1).and_then(|m| m.as_i64()),
        parts.get(2).and_then(|d| d.as_i64()),
    ) {
        (Some(month), Some(day)) => Some(format!("{year:04}-{month:02}-{day:02}")),
        (Some(month), None) => Some(format!("{year:04}-{month:02}")),
        _ => Some(format!("{year:04}")),
    }
}

fn parse_crossref_work(
    identifier: &str,
    clean_id: &str,
    item: &Value,
) -> Option<BookMetadataResponse> {
    let title = item
        .get("title")
        .and_then(|t| t.as_array())
        .and_then(|arr| arr.first())
        .and_then(|v| v.as_str())
        .map(String::from);
    let subtitle = item
        .get("subtitle")
        .and_then(|s| s.as_array())
        .and_then(|arr| arr.first())
        .and_then(|v| v.as_str())
        .map(String::from);

    let authors_list: Vec<String> = item
        .get("author")
        .and_then(|a| a.as_array())
        .into_iter()
        .flatten()
        .filter_map(|author| {
            if let Some(name) = author.get("name").and_then(|n| n.as_str()) {
                return Some(name.trim().to_string());
            }
            let given = author
                .get("given")
                .and_then(|g| g.as_str())
                .unwrap_or("")
                .trim();
            let family = author
                .get("family")
                .and_then(|f| f.as_str())
                .unwrap_or("")
                .trim();
            let full = format!("{given} {family}").trim().to_string();
            if full.is_empty() { None } else { Some(full) }
        })
        .collect();
    let authors = if authors_list.is_empty() {
        None
    } else {
        Some(authors_list)
    };

    let publishers = item
        .get("publisher")
        .and_then(|p| p.as_str())
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| vec![p.to_string()]);
    let publish_date = parse_crossref_date_parts(item);
    let subjects_list: Vec<String> = item
        .get("subject")
        .and_then(|s| s.as_array())
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(String::from))
        .collect();
    let subjects = if subjects_list.is_empty() {
        None
    } else {
        Some(subjects_list)
    };
    let languages = item
        .get("language")
        .and_then(|l| l.as_str())
        .map(|l| vec![l.to_string()]);

    title.as_ref()?;
    let (isbn_13, isbn_10) = expand_isbn_variants(clean_id);

    Some(BookMetadataResponse {
        isbn: Some(identifier.to_string()),
        isbn_13,
        isbn_10,
        title,
        authors,
        publish_date,
        subtitle,
        publishers,
        subjects,
        languages,
        sources: Some(vec!["crossref".to_string()]),
        ..Default::default()
    })
}

fn parse_crossref_journal(identifier: &str, message: &Value) -> Option<BookMetadataResponse> {
    let title = message
        .get("title")
        .and_then(|t| t.as_str())
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(String::from)?;
    let publishers = message
        .get("publisher")
        .and_then(|p| p.as_str())
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| vec![p.to_string()]);
    let subjects_list: Vec<String> = message
        .get("subjects")
        .and_then(|s| s.as_array())
        .into_iter()
        .flatten()
        .filter_map(|v| v.get("name").and_then(|n| n.as_str()).map(String::from))
        .collect();
    let subjects = if subjects_list.is_empty() {
        None
    } else {
        Some(subjects_list)
    };

    Some(BookMetadataResponse {
        isbn: Some(identifier.to_string()),
        title: Some(title),
        publishers,
        subjects,
        physical_format: Some("Periodical".to_string()),
        sources: Some(vec!["crossref".to_string()]),
        ..Default::default()
    })
}

async fn fetch_crossref_metadata(
    identifier: &str,
) -> Result<Option<BookMetadataResponse>, reqwest::Error> {
    let clean_id = clean_identifier(identifier);

    if is_issn(&clean_id) {
        let formatted_issn = format!("{}-{}", &clean_id[0..4], &clean_id[4..8]);
        let url = format!("https://api.crossref.org/journals/{formatted_issn}");
        let response = http_client().get(&url).send().await?;
        if !response.status().is_success() {
            return Ok(None);
        }
        let raw: Value = response.json().await?;
        return Ok(raw
            .get("message")
            .and_then(|msg| parse_crossref_journal(identifier, msg)));
    }

    let (isbn13, isbn10) = expand_isbn_variants(&clean_id);
    let Some(query_isbn) = isbn13.or(isbn10) else {
        return Ok(None);
    };

    let filter = format!("isbn:{query_isbn}");
    let url = build_query_url(
        "https://api.crossref.org/works",
        &[("filter", filter.as_str()), ("rows", "1")],
    );
    let response = http_client().get(&url).send().await?;

    if !response.status().is_success() {
        return Ok(None);
    }

    let raw: Value = response.json().await?;
    let item = raw.pointer("/message/items/0");
    Ok(item.and_then(|entry| parse_crossref_work(identifier, &clean_id, entry)))
}

fn unescape_xml(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;

    while let Some(amp_idx) = rest.find('&') {
        out.push_str(&rest[..amp_idx]);
        let after_amp = &rest[amp_idx + 1..];
        if let Some(semi_idx) = after_amp.find(';') {
            let entity = &after_amp[..semi_idx];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => {
                    entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                }
                _ => None,
            };

            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after_amp[semi_idx + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after_amp;
    }

    out.push_str(rest);
    out
}

fn clean_marc_text(raw: &str, strip_trailing_dot: bool) -> String {
    let unescaped = unescape_xml(raw);
    let mut text = unescaped.trim();
    loop {
        let next = text.trim_end_matches([':', '/', ';', ',', ' ']);
        let next = if strip_trailing_dot && next.ends_with('.') {
            let before_dot = &next[..next.len() - 1];
            let last_token = before_dot.split_whitespace().next_back().unwrap_or("");
            if last_token.chars().count() > 1 {
                before_dot
            } else {
                next
            }
        } else {
            next
        };
        if next.len() == text.len() {
            break;
        }
        text = next.trim();
    }
    text.to_string()
}

fn normalize_marc_person_name(raw: &str) -> String {
    let cleaned = clean_marc_text(raw, false);
    let parts: Vec<&str> = cleaned.split(',').collect();
    if parts.len() == 2 {
        let surname = parts[0].trim();
        let given = parts[1].trim();
        if !surname.is_empty() && !given.is_empty() {
            return format!("{given} {surname}");
        }
    }
    cleaned
}

fn extract_attr(tag_open: &str, attr_name: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let pattern = format!("{attr_name}={quote}");
        if let Some(start) = tag_open.find(&pattern) {
            let val_start = start + pattern.len();
            if let Some(end) = tag_open[val_start..].find(quote) {
                return Some(tag_open[val_start..val_start + end].to_string());
            }
        }
    }
    None
}

fn find_closing_tag<'a>(xml: &'a str, names: &[&str]) -> Option<(&'a str, usize)> {
    let mut best: Option<(usize, usize)> = None;
    for name in names {
        let needle = format!("</{name}>");
        if let Some(pos) = xml.find(&needle)
            && best.is_none_or(|(b_pos, _)| pos < b_pos)
        {
            best = Some((pos, pos + needle.len()));
        }
    }
    best.map(|(end_pos, next_pos)| (&xml[..end_pos], next_pos))
}

fn find_opening_tag<'a>(xml: &'a str, names: &[&str]) -> Option<(&'a str, usize, usize)> {
    let mut best: Option<(usize, usize)> = None;
    for name in names {
        for sep in [' ', '>'] {
            let needle = format!("<{name}{sep}");
            if let Some(pos) = xml.find(&needle)
                && best.is_none_or(|(b_pos, _)| pos < b_pos)
            {
                best = Some((pos, pos + 1 + name.len()));
            }
        }
    }
    let (start_pos, after_name) = best?;
    let rel_gt = xml[after_name..].find('>')?;
    let tag_end = after_name + rel_gt + 1;
    Some((&xml[start_pos..tag_end], start_pos, tag_end))
}

fn extract_marc_datafields(record_xml: &str) -> Vec<(String, Vec<(char, String)>)> {
    let record_slice = if let Some((_, _, start)) =
        find_opening_tag(record_xml, &["marc:record", "record"])
    {
        if let Some((inner, _)) = find_closing_tag(&record_xml[start..], &["marc:record", "record"])
        {
            inner
        } else {
            record_xml
        }
    } else {
        record_xml
    };

    let mut fields = Vec::new();
    let mut cursor = record_slice;

    while let Some((open_tag, _, body_start)) =
        find_opening_tag(cursor, &["marc:datafield", "datafield"])
    {
        let after_open = &cursor[body_start..];
        let Some((body, end_offset)) =
            find_closing_tag(after_open, &["marc:datafield", "datafield"])
        else {
            break;
        };

        if let Some(tag) = extract_attr(open_tag, "tag") {
            let mut subfields = Vec::new();
            let mut sf_cursor = body;
            while let Some((sf_open, _, sf_start)) =
                find_opening_tag(sf_cursor, &["marc:subfield", "subfield"])
            {
                let after_sf = &sf_cursor[sf_start..];
                let Some((sf_body, sf_end)) =
                    find_closing_tag(after_sf, &["marc:subfield", "subfield"])
                else {
                    break;
                };
                if let Some(code_char) =
                    extract_attr(sf_open, "code").and_then(|c| c.chars().next())
                {
                    subfields.push((code_char, sf_body.to_string()));
                }
                sf_cursor = &after_sf[sf_end..];
            }
            fields.push((tag, subfields));
        }

        cursor = &after_open[end_offset..];
    }

    fields
}

fn extract_first_year(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    if bytes.len() < 4 {
        return None;
    }
    for i in 0..=bytes.len() - 4 {
        let slice = &bytes[i..i + 4];
        if slice.iter().all(|b| b.is_ascii_digit())
            && (slice[0] == b'1' || slice[0] == b'2')
            && let Ok(text) = std::str::from_utf8(slice)
            && let Ok(year) = text.parse::<u16>()
            && (1000..=2099).contains(&year)
        {
            return Some(text.to_string());
        }
    }
    None
}

fn extract_first_positive_int(raw: &str) -> Option<i32> {
    let mut digits = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
        } else if !digits.is_empty() {
            break;
        }
    }
    digits.parse::<i32>().ok().filter(|&n| n > 0 && n <= 50_000)
}

fn parse_bne_marcxml(identifier: &str, clean_id: &str, xml: &str) -> Option<BookMetadataResponse> {
    if xml.contains("numberOfRecords>0<") {
        return None;
    }

    let datafields = extract_marc_datafields(xml);
    if datafields.is_empty() {
        return None;
    }

    let mut title: Option<String> = None;
    let mut subtitle: Option<String> = None;
    let mut original_title: Option<String> = None;
    let mut authors = Vec::new();
    let mut translators = Vec::new();
    let mut publishers = Vec::new();
    let mut publish_date: Option<String> = None;
    let mut page_count: Option<i32> = None;
    let mut dimension_length: Option<f32> = None;
    let mut dimension_width: Option<f32> = None;
    let mut dimension_depth: Option<f32> = None;
    let mut series_name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut subjects = Vec::new();
    let mut languages = Vec::new();
    let mut original_language: Option<String> = None;

    for (tag, subfields) in datafields {
        let first_sf = |code: char| -> Option<&str> {
            subfields
                .iter()
                .find(|(c, _)| *c == code)
                .map(|(_, v)| v.as_str())
        };

        match tag.as_str() {
            "041" => {
                for (code, val) in &subfields {
                    let cleaned = clean_marc_text(val, true);
                    if cleaned.is_empty() {
                        continue;
                    }
                    if *code == 'a' && !languages.contains(&cleaned) {
                        languages.push(cleaned);
                    } else if *code == 'h' && original_language.is_none() {
                        original_language = Some(cleaned);
                    }
                }
            }
            "100" => {
                if let Some(name) = first_sf('a') {
                    let person = normalize_marc_person_name(name);
                    if !person.is_empty() && !authors.contains(&person) {
                        authors.push(person);
                    }
                }
            }
            "240" => {
                if original_title.is_none()
                    && let Some(orig) = first_sf('a')
                {
                    let cleaned = clean_marc_text(orig, true);
                    if !cleaned.is_empty() {
                        original_title = Some(cleaned);
                    }
                }
            }
            "245" => {
                if title.is_none()
                    && let Some(t) = first_sf('a')
                {
                    let cleaned = clean_marc_text(t, true);
                    if !cleaned.is_empty() {
                        title = Some(cleaned);
                    }
                }
                if subtitle.is_none()
                    && let Some(s) = first_sf('b')
                {
                    let cleaned = clean_marc_text(s, true);
                    if !cleaned.is_empty() {
                        subtitle = Some(cleaned);
                    }
                }
            }
            "260" | "264" => {
                for (code, val) in &subfields {
                    if *code == 'b' {
                        let pub_name = clean_marc_text(val, true);
                        if !pub_name.is_empty() && !publishers.contains(&pub_name) {
                            publishers.push(pub_name);
                        }
                    } else if *code == 'c' && publish_date.is_none() {
                        let cleaned = unescape_xml(val);
                        publish_date = extract_first_year(&cleaned);
                    }
                }
            }
            "300" => {
                if page_count.is_none()
                    && let Some(extent) = first_sf('a')
                {
                    page_count = extract_first_positive_int(&unescape_xml(extent));
                }
                if dimension_length.is_none()
                    && let Some(dim) = first_sf('c')
                    && let Some((d0, d1, d2)) = parse_dimensions_cm(&unescape_xml(dim))
                {
                    dimension_length = d0;
                    dimension_width = d1;
                    dimension_depth = d2;
                }
            }
            "490" | "830" => {
                if series_name.is_none()
                    && let Some(series) = first_sf('a')
                {
                    let cleaned = clean_marc_text(series, true);
                    if !cleaned.is_empty() {
                        series_name = Some(cleaned);
                    }
                }
            }
            "520" => {
                if description.is_none()
                    && let Some(summary) = first_sf('a')
                {
                    let cleaned = clean_marc_text(summary, false);
                    if !cleaned.is_empty() {
                        description = Some(cleaned);
                    }
                }
            }
            "650" | "655" => {
                if let Some(subj) = first_sf('a') {
                    let cleaned = clean_marc_text(subj, true);
                    if !cleaned.is_empty() && !subjects.contains(&cleaned) {
                        subjects.push(cleaned);
                    }
                }
            }
            "700" => {
                if let Some(name) = first_sf('a') {
                    let person = normalize_marc_person_name(name);
                    if person.is_empty() {
                        continue;
                    }
                    let role_code = first_sf('4').unwrap_or("").trim().to_lowercase();
                    let role_text = first_sf('e').unwrap_or("").trim().to_lowercase();
                    let is_translator = role_code == "trl"
                        || role_text.contains("trad")
                        || role_text.contains("transl");
                    let is_author = role_code == "aut"
                        || role_text.contains("autor")
                        || role_text.contains("author");

                    if is_translator {
                        if !translators.contains(&person) {
                            translators.push(person);
                        }
                    } else if is_author && !authors.contains(&person) {
                        authors.push(person);
                    }
                }
            }
            _ => {}
        }
    }

    title.as_ref()?;
    let (isbn_13, isbn_10) = expand_isbn_variants(clean_id);

    Some(BookMetadataResponse {
        isbn: Some(identifier.to_string()),
        isbn_13,
        isbn_10,
        title,
        authors: if authors.is_empty() {
            None
        } else {
            Some(authors)
        },
        translators: if translators.is_empty() {
            None
        } else {
            Some(translators)
        },
        publish_date,
        page_count,
        subtitle,
        original_title,
        publishers: if publishers.is_empty() {
            None
        } else {
            Some(publishers)
        },
        dimension_length,
        dimension_width,
        dimension_depth,
        subjects: if subjects.is_empty() {
            None
        } else {
            Some(subjects)
        },
        languages: if languages.is_empty() {
            None
        } else {
            Some(languages)
        },
        original_language,
        description,
        series_name,
        sources: Some(vec!["bne".to_string()]),
        ..Default::default()
    })
}

async fn fetch_bne_single(
    query_isbn: &str,
    identifier: &str,
    clean_id: &str,
) -> Result<Option<BookMetadataResponse>, reqwest::Error> {
    let cql_query = format!("alma.isbn=\"{query_isbn}\"");
    let url = build_query_url(
        "https://catalogo.bne.es/view/sru/34BNE_INST",
        &[
            ("operation", "searchRetrieve"),
            ("version", "1.2"),
            ("query", cql_query.as_str()),
            ("recordSchema", "marcxml"),
            ("maximumRecords", "1"),
        ],
    );

    let response = http_client().get(&url).send().await?;
    if !response.status().is_success() {
        return Ok(None);
    }

    let xml = response.text().await?;
    Ok(parse_bne_marcxml(identifier, clean_id, &xml))
}

async fn fetch_bne_metadata(
    identifier: &str,
) -> Result<Option<BookMetadataResponse>, reqwest::Error> {
    let clean_id = clean_identifier(identifier);
    let (isbn13, isbn10) = expand_isbn_variants(&clean_id);
    if isbn13.is_none() && isbn10.is_none() {
        return Ok(None);
    }

    if let Some(meta) = fetch_bne_single(&clean_id, identifier, &clean_id).await? {
        return Ok(Some(meta));
    }

    let alternate = if isbn13.as_deref() == Some(clean_id.as_str()) {
        isbn10
    } else {
        isbn13
    };
    if let Some(alt) = alternate {
        return fetch_bne_single(&alt, identifier, &clean_id).await;
    }

    Ok(None)
}

fn sanitize_metadata_item(
    mut meta: BookMetadataResponse,
    preferred_lang: Option<&str>,
) -> BookMetadataResponse {
    meta.authors = merge_person_lists(meta.authors, None);
    meta.translators = merge_person_lists(meta.translators, None);

    meta.description = meta.description.as_deref().and_then(clean_description);
    if let Some(lang) = preferred_lang
        && let Some(ref desc) = meta.description
        && !description_matches_language(desc, lang)
    {
        meta.description = None;
    }

    let mut raw_covers = Vec::new();
    if let Some(url) = meta.cover_url {
        raw_covers.push(url);
    }
    if let Some(list) = meta.cover_candidates {
        raw_covers.extend(list);
    }
    let deduped = deduplicate_cover_urls(raw_covers);
    meta.cover_url = deduped.first().cloned();
    meta.cover_candidates = if deduped.is_empty() {
        None
    } else {
        Some(deduped)
    };

    if let (Some(title), Some(orig)) = (&meta.title, &meta.original_title)
        && texts_equivalent(title, orig)
    {
        meta.original_title = None;
    }

    meta
}

fn merge_ordered_results(
    results: Vec<BookMetadataResponse>,
    preferred_lang: Option<&str>,
) -> Option<BookMetadataResponse> {
    let mut matching = Vec::new();
    let mut others = Vec::new();

    for item in results {
        let sanitized = sanitize_metadata_item(item, preferred_lang);
        if let Some(lang) = preferred_lang
            && language_matches(lang, sanitized.languages.as_deref())
        {
            matching.push(sanitized);
        } else {
            others.push(sanitized);
        }
    }

    let mut ordered = matching;
    ordered.extend(others);

    ordered.into_iter().reduce(merge_metadata)
}

fn parse_openlibrary_search_covers(raw: &Value, preferred_lang: Option<&str>) -> Vec<String> {
    let mut preferred_ids = Vec::new();
    let mut fallback_ids = Vec::new();
    let mut seen_ids = HashSet::new();

    if let Some(docs) = raw.get("docs").and_then(|d| d.as_array()) {
        for doc in docs {
            let Some(cover_i) = doc.get("cover_i").and_then(|c| c.as_i64()) else {
                continue;
            };
            if cover_i <= 0 || !seen_ids.insert(cover_i) {
                continue;
            }

            let doc_langs: Vec<String> = doc
                .get("language")
                .and_then(|l| l.as_array())
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(String::from))
                .collect();

            if let Some(lang) = preferred_lang
                && language_matches(lang, Some(&doc_langs))
            {
                preferred_ids.push(cover_i);
            } else {
                fallback_ids.push(cover_i);
            }
        }
    }

    preferred_ids.extend(fallback_ids);
    preferred_ids
        .into_iter()
        .take(4)
        .map(|id| format!("https://covers.openlibrary.org/b/id/{id}-L.jpg"))
        .collect()
}

async fn fetch_openlibrary_cover_fallback(
    title: &str,
    author: Option<&str>,
    preferred_lang: Option<&str>,
) -> Vec<String> {
    let mut params = vec![("title", title)];
    if let Some(a) = author
        && !a.trim().is_empty()
    {
        params.push(("author", a));
    }
    params.push(("limit", "8"));
    params.push(("fields", "cover_i,language"));

    let url = build_query_url("https://openlibrary.org/search.json", &params);
    let Ok(response) = http_client().get(&url).send().await else {
        return Vec::new();
    };
    if !response.status().is_success() {
        return Vec::new();
    }
    let Ok(raw) = response.json::<Value>().await else {
        return Vec::new();
    };
    parse_openlibrary_search_covers(&raw, preferred_lang)
}

pub async fn fetch_metadata(
    identifier: &str,
    options: &LookupOptions,
) -> Result<BookMetadataResponse, reqwest::Error> {
    let clean_id = clean_identifier(identifier);
    let enabled = parse_enabled_sources(options.sources.as_deref());
    let preferred_lang = normalize_lang(options.lang.as_deref());
    let cache_key = build_cache_key(&clean_id, &enabled, preferred_lang.as_deref());

    if let Some(cached) = cache_get(&cache_key) {
        return Ok(cached);
    }

    let (google_res, bne_res, openlibrary_res, openbd_res, crossref_res) = tokio::join!(
        async {
            if enabled.contains(&MetadataSource::GoogleBooks) {
                fetch_google_books_metadata(identifier).await
            } else {
                Ok(None)
            }
        },
        async {
            if enabled.contains(&MetadataSource::Bne) {
                fetch_bne_metadata(identifier).await
            } else {
                Ok(None)
            }
        },
        async {
            if enabled.contains(&MetadataSource::OpenLibrary) {
                fetch_openlibrary_metadata(identifier).await
            } else {
                Ok(None)
            }
        },
        async {
            if enabled.contains(&MetadataSource::OpenBd) {
                fetch_openbd_metadata(identifier).await
            } else {
                Ok(None)
            }
        },
        async {
            if enabled.contains(&MetadataSource::Crossref) {
                fetch_crossref_metadata(identifier).await
            } else {
                Ok(None)
            }
        }
    );

    let mut collected = Vec::new();
    let mut first_error: Option<reqwest::Error> = None;
    let mut any_provider_succeeded = false;

    for res in [
        google_res,
        bne_res,
        openlibrary_res,
        openbd_res,
        crossref_res,
    ] {
        match res {
            Ok(Some(meta)) => {
                any_provider_succeeded = true;
                collected.push(meta);
            }
            Ok(None) => {
                any_provider_succeeded = true;
            }
            Err(err) => {
                tracing::debug!(error = %err, "Metadata provider request failed");
                if first_error.is_none() {
                    first_error = Some(err);
                }
            }
        }
    }

    if collected.is_empty()
        && !any_provider_succeeded
        && let Some(err) = first_error
    {
        return Err(err);
    }

    let (isbn_13, isbn_10) = expand_isbn_variants(&clean_id);
    let merged = merge_ordered_results(collected, preferred_lang.as_deref()).unwrap_or_else(|| {
        BookMetadataResponse {
            isbn: Some(identifier.to_string()),
            isbn_13: isbn_13.clone(),
            isbn_10: isbn_10.clone(),
            ..Default::default()
        }
    });

    let mut final_meta = merged;
    if final_meta.isbn.is_none() {
        final_meta.isbn = Some(identifier.to_string());
    }
    if final_meta.isbn_13.is_none() {
        final_meta.isbn_13 = isbn_13;
    }
    if final_meta.isbn_10.is_none() {
        final_meta.isbn_10 = isbn_10;
    }

    if enabled.contains(&MetadataSource::OpenLibrary) && final_meta.cover_url.is_none() {
        let mut candidate_titles = Vec::new();
        if let Some(ref title) = final_meta.title {
            candidate_titles.push(title.clone());
        }
        if let Some(ref orig) = final_meta.original_title
            && !candidate_titles.iter().any(|t| texts_equivalent(t, orig))
        {
            candidate_titles.push(orig.clone());
        }

        let first_author = final_meta
            .authors
            .as_ref()
            .and_then(|list| list.first())
            .map(String::as_str);

        for candidate_title in &candidate_titles {
            let covers = fetch_openlibrary_cover_fallback(
                candidate_title,
                first_author,
                preferred_lang.as_deref(),
            )
            .await;
            if !covers.is_empty() {
                final_meta.cover_url = covers.first().cloned();
                final_meta.cover_candidates = Some(covers);
                break;
            }
        }
    }

    if let Some(covers) = final_meta.cover_candidates.take() {
        let mut deduped = deduplicate_cover_urls(covers);
        deduped.truncate(8);
        final_meta.cover_url = deduped.first().cloned();
        final_meta.cover_candidates = if deduped.is_empty() {
            None
        } else {
            Some(deduped)
        };
    }

    if final_meta.title.is_some() || final_meta.cover_url.is_some() {
        cache_set(cache_key, final_meta.clone());
    }

    Ok(final_meta)
}

async fn search_google_books_metadata(
    query: &str,
    lang: Option<&str>,
) -> Result<Vec<BookMetadataResponse>, reqwest::Error> {
    let mut params = vec![("q", query.to_string()), ("maxResults", "5".to_string())];
    if let Some(l) = lang {
        params.push(("langRestrict", l.to_string()));
    }
    if let Ok(api_key) = env::var("GOOGLE_BOOKS_API_KEY")
        && !api_key.trim().is_empty()
    {
        params.push(("key", api_key));
    }
    let param_refs: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let url = build_query_url("https://www.googleapis.com/books/v1/volumes", &param_refs);

    let response = http_client().get(&url).send().await?;

    if !response.status().is_success() {
        return Ok(Vec::new());
    }

    let raw_data: Value = response.json().await?;
    let mut results = Vec::new();

    if let Some(items) = raw_data.get("items").and_then(|i| i.as_array()) {
        for item in items {
            if let Some(vol_info) = item.get("volumeInfo") {
                let title = vol_info
                    .get("title")
                    .and_then(|t| t.as_str())
                    .map(String::from);
                let publish_date = vol_info
                    .get("publishedDate")
                    .and_then(|d| d.as_str())
                    .map(String::from);
                let page_count = vol_info
                    .get("pageCount")
                    .and_then(|p| p.as_i64())
                    .and_then(|p| i32::try_from(p).ok())
                    .filter(|&p| p > 0);
                let authors: Option<Vec<String>> = {
                    let list: Vec<String> = vol_info
                        .get("authors")
                        .and_then(|a| a.as_array())
                        .into_iter()
                        .flatten()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect();
                    if list.is_empty() { None } else { Some(list) }
                };

                let mut isbn_13 = None;
                let mut isbn_10 = None;
                if let Some(identifiers) = vol_info
                    .get("industryIdentifiers")
                    .and_then(|i| i.as_array())
                {
                    for id_obj in identifiers {
                        if let (Some(id_type), Some(id_val)) = (
                            id_obj.get("type").and_then(|t| t.as_str()),
                            id_obj.get("identifier").and_then(|i| i.as_str()),
                        ) {
                            if id_type == "ISBN_13" && isbn_13.is_none() {
                                isbn_13 = Some(id_val.to_string());
                            } else if id_type == "ISBN_10" && isbn_10.is_none() {
                                isbn_10 = Some(id_val.to_string());
                            }
                        }
                    }
                }
                let isbn = isbn_13.clone().or_else(|| isbn_10.clone());

                let cover_url = vol_info
                    .get("imageLinks")
                    .and_then(|imgs| {
                        imgs.get("medium")
                            .or_else(|| imgs.get("thumbnail"))
                            .or_else(|| imgs.get("smallThumbnail"))
                    })
                    .and_then(|url| url.as_str())
                    .map(clean_google_cover_url);

                results.push(BookMetadataResponse {
                    isbn,
                    isbn_13,
                    isbn_10,
                    title,
                    authors,
                    publish_date,
                    page_count,
                    cover_url,
                    sources: Some(vec!["google_books".to_string()]),
                    ..Default::default()
                });
            }
        }
    }

    Ok(results)
}

async fn search_openlibrary_metadata(
    query: &str,
) -> Result<Vec<BookMetadataResponse>, reqwest::Error> {
    let url = build_query_url(
        "https://openlibrary.org/search.json",
        &[("q", query), ("limit", "6")],
    );
    let response = http_client().get(&url).send().await?;

    if !response.status().is_success() {
        return Ok(Vec::new());
    }

    let raw_data: Value = response.json().await?;
    let mut results = Vec::new();

    if let Some(docs) = raw_data.get("docs").and_then(|d| d.as_array()) {
        for doc in docs {
            let title = doc.get("title").and_then(|t| t.as_str()).map(String::from);
            let publish_date = doc
                .get("first_publish_year")
                .and_then(|y| y.as_i64())
                .map(|y| y.to_string());
            let page_count = doc
                .get("number_of_pages_median")
                .and_then(|p| p.as_i64())
                .and_then(|p| i32::try_from(p).ok())
                .filter(|&p| p > 0);
            let authors: Option<Vec<String>> = {
                let list: Vec<String> = doc
                    .get("author_name")
                    .and_then(|a| a.as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect();
                if list.is_empty() { None } else { Some(list) }
            };

            let isbn = doc
                .get("isbn")
                .and_then(|i| i.as_array())
                .and_then(|arr| arr.first())
                .and_then(|v| v.as_str())
                .map(String::from);
            let (isbn_13, isbn_10) = isbn
                .as_deref()
                .map(expand_isbn_variants)
                .unwrap_or((None, None));

            let cover_url = doc
                .get("cover_i")
                .and_then(|c| c.as_i64())
                .filter(|&id| id > 0)
                .map(|id| format!("https://covers.openlibrary.org/b/id/{id}-L.jpg"));

            results.push(BookMetadataResponse {
                isbn,
                isbn_13,
                isbn_10,
                title,
                authors,
                publish_date,
                page_count,
                cover_url,
                sources: Some(vec!["open_library".to_string()]),
                ..Default::default()
            });
        }
    }

    Ok(results)
}

pub async fn search_metadata_by_query(
    query: &str,
    options: &LookupOptions,
) -> Result<Vec<BookMetadataResponse>, reqwest::Error> {
    let enabled = parse_enabled_sources(options.sources.as_deref());
    let preferred_lang = normalize_lang(options.lang.as_deref());

    let (google_res, ol_res) = tokio::join!(
        async {
            if enabled.contains(&MetadataSource::GoogleBooks) {
                search_google_books_metadata(query, preferred_lang.as_deref()).await
            } else {
                Ok(Vec::new())
            }
        },
        async {
            if enabled.contains(&MetadataSource::OpenLibrary) {
                search_openlibrary_metadata(query).await
            } else {
                Ok(Vec::new())
            }
        }
    );

    let mut combined = Vec::new();
    let mut first_error: Option<reqwest::Error> = None;
    let mut any_succeeded = false;

    for res in [google_res, ol_res] {
        match res {
            Ok(list) => {
                any_succeeded = true;
                combined.extend(list);
            }
            Err(err) => {
                if first_error.is_none() {
                    first_error = Some(err);
                }
            }
        }
    }

    if combined.is_empty()
        && !any_succeeded
        && let Some(err) = first_error
    {
        return Err(err);
    }

    let mut seen = HashSet::new();
    let mut deduped = Vec::new();
    for item in combined {
        let key = if let Some(ref i13) = item.isbn_13 {
            format!("isbn:{i13}")
        } else if let Some(ref raw) = item.isbn {
            format!("isbn:{}", clean_identifier(raw))
        } else {
            let t = item.title.as_deref().unwrap_or("").trim().to_lowercase();
            let a = item
                .authors
                .as_ref()
                .and_then(|list| list.first())
                .map(|s| s.trim().to_lowercase())
                .unwrap_or_default();
            format!("ta:{t}|{a}")
        };

        if seen.insert(key) {
            deduped.push(item);
            if deduped.len() >= 10 {
                break;
            }
        }
    }

    Ok(deduped)
}

fn cover_http_client() -> reqwest::Client {
    static COVER_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    COVER_CLIENT
        .get_or_init(|| {
            let user_agent = format!("{}/{}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
            reqwest::Client::builder()
                .user_agent(user_agent)
                .timeout(Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("Failed to initialize cover HTTP client")
        })
        .clone()
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
    let is_benchmark = octets[0] == 198 && (octets[1] == 18 || octets[1] == 19);
    let is_reserved = octets[0] >= 240;

    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
        || is_cgnat
        || is_benchmark
        || is_reserved)
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_public_ipv4(mapped);
    }
    let segments = ip.segments();
    let is_unique_local = (segments[0] & 0xfe00) == 0xfc00;
    let is_unicast_link_local = (segments[0] & 0xffc0) == 0xfe80;

    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || is_unique_local
        || is_unicast_link_local)
}

pub(crate) fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_ipv4(v4),
        IpAddr::V6(v6) => is_public_ipv6(v6),
    }
}

pub(crate) fn validate_remote_cover_url(raw: &str) -> Result<reqwest::Url, CoverDownloadError> {
    let trimmed = raw.trim();
    let url = reqwest::Url::parse(trimmed)
        .map_err(|_| CoverDownloadError::InvalidUrl("Invalid cover URL"))?;
    if url.scheme() != "https" {
        return Err(CoverDownloadError::InvalidUrl(
            "Only HTTPS cover URLs are supported",
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(CoverDownloadError::InvalidUrl(
            "Credentials in cover URL are not allowed",
        ));
    }
    let host = url
        .host_str()
        .ok_or(CoverDownloadError::InvalidUrl("Missing host in cover URL"))?
        .to_lowercase();
    if host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
    {
        return Err(CoverDownloadError::BlockedHost);
    }
    if let Ok(ip) = host.parse::<IpAddr>()
        && !is_public_ip(ip)
    {
        return Err(CoverDownloadError::BlockedHost);
    }
    Ok(url)
}

pub async fn download_remote_cover(raw_url: &str) -> Result<Vec<u8>, CoverDownloadError> {
    let mut current_url = validate_remote_cover_url(raw_url)?;
    let client = cover_http_client();

    for hop in 0..=MAX_COVER_REDIRECTS {
        let host = current_url
            .host_str()
            .ok_or(CoverDownloadError::InvalidUrl("Missing host in cover URL"))?;
        let port = current_url.port_or_known_default().unwrap_or(443);

        let resolved: Vec<std::net::SocketAddr> = tokio::net::lookup_host((host, port))
            .await
            .map_err(|e| CoverDownloadError::UpstreamFailed(e.to_string()))?
            .collect();
        if resolved.is_empty() || resolved.iter().any(|addr| !is_public_ip(addr.ip())) {
            return Err(CoverDownloadError::BlockedHost);
        }

        let mut response = client
            .get(current_url.clone())
            .send()
            .await
            .map_err(|e| CoverDownloadError::UpstreamFailed(e.to_string()))?;

        if response.status().is_redirection() {
            if hop == MAX_COVER_REDIRECTS {
                return Err(CoverDownloadError::UpstreamFailed(
                    "Too many redirects".to_string(),
                ));
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| {
                    CoverDownloadError::UpstreamFailed("Redirect missing Location header".into())
                })?;
            let next = current_url
                .join(location)
                .map_err(|_| CoverDownloadError::InvalidUrl("Invalid redirect URL"))?;
            current_url = validate_remote_cover_url(next.as_str())?;
            continue;
        }

        if !response.status().is_success() {
            return Err(CoverDownloadError::UpstreamFailed(format!(
                "Upstream returned status {}",
                response.status()
            )));
        }

        if let Some(len) = response.content_length()
            && len as usize > MAX_COVER_BYTES
        {
            return Err(CoverDownloadError::TooLarge);
        }

        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| CoverDownloadError::UpstreamFailed(e.to_string()))?
        {
            if bytes.len() + chunk.len() > MAX_COVER_BYTES {
                return Err(CoverDownloadError::TooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }

        if bytes.is_empty() {
            return Err(CoverDownloadError::UpstreamFailed(
                "Empty cover response".to_string(),
            ));
        }

        return Ok(bytes);
    }

    Err(CoverDownloadError::UpstreamFailed(
        "Failed to download cover".to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_enabled_sources_with_fallback() {
        assert_eq!(parse_enabled_sources(None).len(), 5);
        assert_eq!(parse_enabled_sources(Some("")).len(), 5);
        assert_eq!(parse_enabled_sources(Some("unknown_provider")).len(), 5);

        let subset = parse_enabled_sources(Some("bne, open_library, crossref "));
        assert_eq!(subset.len(), 3);
        assert!(subset.contains(&MetadataSource::Bne));
        assert!(subset.contains(&MetadataSource::OpenLibrary));
        assert!(subset.contains(&MetadataSource::Crossref));
        assert!(!subset.contains(&MetadataSource::GoogleBooks));
    }

    #[test]
    fn matches_language_codes_and_orders_merge() {
        assert!(language_matches("es", Some(&["spa".to_string()])));
        assert!(language_matches("en", Some(&["en-US".to_string()])));
        assert!(!language_matches("es", Some(&["eng".to_string()])));

        let english = BookMetadataResponse {
            title: Some("Dune".to_string()),
            languages: Some(vec!["en".to_string()]),
            page_count: Some(412),
            sources: Some(vec!["google_books".to_string()]),
            ..Default::default()
        };
        let spanish = BookMetadataResponse {
            title: Some("Dune (Edicion Espanola)".to_string()),
            languages: Some(vec!["spa".to_string()]),
            publishers: Some(vec!["Debolsillo".to_string()]),
            sources: Some(vec!["open_library".to_string()]),
            ..Default::default()
        };

        let merged = merge_ordered_results(vec![english, spanish], Some("es")).unwrap();
        assert_eq!(merged.title.as_deref(), Some("Dune (Edicion Espanola)"));
        assert_eq!(merged.page_count, Some(412));
        assert_eq!(merged.publishers, Some(vec!["Debolsillo".to_string()]));
    }

    #[test]
    fn parses_openlibrary_edition_and_work_fields() {
        let edition = json!({
            "key": "/books/OL123M",
            "title": "El nombre de la rosa",
            "subtitle": "Edicion anotada",
            "publish_date": "2003",
            "number_of_pages": 640,
            "physical_format": "Paperback",
            "weight": "480 g",
            "physical_dimensions": "19 x 12.5 x 3.2 cm",
            "publishers": ["Lumen"],
            "series": ["Narrativa"],
            "covers": [-1, 105421],
            "languages": [{"key": "/languages/spa"}],
            "isbn_13": ["9788497592208"],
            "oclc_numbers": ["55123456"]
        });
        let work = json!({
            "title": "Il nome della rosa",
            "description": {"value": "Novela historica ambientada en una abadia."},
            "subjects": ["Mystery", "Historical fiction"],
            "covers": [999111]
        });

        let parsed = parse_openlibrary_edition_and_work(
            "9788497592208",
            "9788497592208",
            &edition,
            Some(&work),
        );
        assert_eq!(parsed.title.as_deref(), Some("El nombre de la rosa"));
        assert_eq!(parsed.original_title.as_deref(), Some("Il nome della rosa"));
        assert_eq!(parsed.open_library_id.as_deref(), Some("OL123M"));
        assert_eq!(parsed.series_name.as_deref(), Some("Narrativa"));
        assert_eq!(parsed.weight, Some(480.0));
        assert_eq!(parsed.dimension_length, Some(19.0));
        assert_eq!(
            parsed.description.as_deref(),
            Some("Novela historica ambientada en una abadia.")
        );
        assert_eq!(
            parsed.cover_candidates,
            Some(vec![
                "https://covers.openlibrary.org/b/id/105421-L.jpg".to_string(),
                "https://covers.openlibrary.org/b/id/999111-L.jpg".to_string()
            ])
        );
    }

    #[test]
    fn parses_openbd_and_crossref_payloads() {
        let openbd = json!({
            "summary": {
                "isbn": "9784088725093",
                "title": "ONE PIECE",
                "volume": "1",
                "series": "ジャンプコミックス",
                "publisher": "集英社",
                "pubdate": "19971224",
                "cover": "https://cover.openbd.jp/9784088725093.jpg",
                "author": "尾田栄一郎／著"
            },
            "onix": {
                "DescriptiveDetail": {
                    "Extent": [{"ExtentType": "11", "ExtentValue": "208"}]
                },
                "CollateralDetail": {
                    "TextContent": [{"TextType": "03", "Text": "Aventura pirata."}]
                }
            }
        });

        let manga = parse_openbd_record("9784088725093", "9784088725093", &openbd).unwrap();
        assert_eq!(manga.title.as_deref(), Some("ONE PIECE 1"));
        assert_eq!(manga.authors, Some(vec!["尾田栄一郎".to_string()]));
        assert_eq!(manga.publish_date.as_deref(), Some("1997-12-24"));
        assert_eq!(manga.page_count, Some(208));
        assert_eq!(manga.description.as_deref(), Some("Aventura pirata."));

        let crossref_work = json!({
            "title": ["Designing Data-Intensive Applications"],
            "author": [{"given": "Martin", "family": "Kleppmann"}],
            "publisher": "O'Reilly Media",
            "published": {"date-parts": [[2017, 3, 16]]},
            "subject": ["Distributed Systems"]
        });
        let tech = parse_crossref_work("9781449373320", "9781449373320", &crossref_work).unwrap();
        assert_eq!(
            tech.title.as_deref(),
            Some("Designing Data-Intensive Applications")
        );
        assert_eq!(tech.authors, Some(vec!["Martin Kleppmann".to_string()]));
        assert_eq!(tech.publish_date.as_deref(), Some("2017-03-16"));

        let crossref_journal = json!({
            "title": "Nature",
            "publisher": "Springer Science and Business Media LLC",
            "subjects": [{"name": "Multidisciplinary"}]
        });
        let journal = parse_crossref_journal("0028-0836", &crossref_journal).unwrap();
        assert_eq!(journal.title.as_deref(), Some("Nature"));
        assert_eq!(journal.physical_format.as_deref(), Some("Periodical"));
    }

    #[test]
    fn percent_encodes_query_urls() {
        let url = build_query_url(
            "https://openlibrary.org/search.json",
            &[("q", "Cien años & más"), ("limit", "6")],
        );
        assert_eq!(
            url,
            "https://openlibrary.org/search.json?q=Cien%20a%C3%B1os%20%26%20m%C3%A1s&limit=6"
        );
    }

    #[test]
    fn validates_public_ip_addresses() {
        assert!(is_public_ip("1.1.1.1".parse().unwrap()));
        assert!(is_public_ip("207.241.224.2".parse().unwrap()));
        assert!(!is_public_ip("127.0.0.1".parse().unwrap()));
        assert!(!is_public_ip("10.0.0.1".parse().unwrap()));
        assert!(!is_public_ip("172.16.0.5".parse().unwrap()));
        assert!(!is_public_ip("192.168.1.200".parse().unwrap()));
        assert!(!is_public_ip("169.254.169.254".parse().unwrap()));
        assert!(!is_public_ip("100.64.0.1".parse().unwrap()));
        assert!(!is_public_ip("::1".parse().unwrap()));
        assert!(!is_public_ip("fc00::1".parse().unwrap()));
        assert!(!is_public_ip("fe80::1".parse().unwrap()));
        assert!(!is_public_ip("::ffff:127.0.0.1".parse().unwrap()));
    }

    #[test]
    fn validates_remote_cover_urls() {
        assert!(validate_remote_cover_url("https://covers.openlibrary.org/b/id/1-L.jpg").is_ok());
        assert!(validate_remote_cover_url("http://covers.openlibrary.org/b/id/1-L.jpg").is_err());
        assert!(validate_remote_cover_url("file:///etc/passwd").is_err());
        assert!(validate_remote_cover_url("https://localhost/cover.jpg").is_err());
        assert!(validate_remote_cover_url("https://raspberry.local/cover.jpg").is_err());
        assert!(validate_remote_cover_url("https://192.168.1.200/cover.jpg").is_err());
        assert!(validate_remote_cover_url("https://user:pass@example.com/a.jpg").is_err());
    }

    #[test]
    fn parses_bne_marcxml_record() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<searchRetrieveResponse xmlns="http://www.loc.gov/zing/srw/">
  <numberOfRecords>1</numberOfRecords>
  <records><record><recordData>
    <record xmlns="http://www.loc.gov/MARC21/slim">
      <datafield tag="041" ind1="1" ind2=" ">
        <subfield code="a">spa</subfield>
        <subfield code="h">eng</subfield>
      </datafield>
      <datafield tag="100" ind1="1" ind2=" ">
        <subfield code="a">Marshall, Tim</subfield>
        <subfield code="d">1959-</subfield>
      </datafield>
      <datafield tag="240" ind1="1" ind2="4">
        <subfield code="a">The power of geography</subfield>
      </datafield>
      <datafield tag="245" ind1="1" ind2="3">
        <subfield code="a">El poder de la geografía :</subfield>
        <subfield code="b">diez mapas &amp; claves;</subfield>
      </datafield>
      <datafield tag="264" ind1=" " ind2="1">
        <subfield code="a">Barcelona</subfield>
        <subfield code="b">Península,</subfield>
        <subfield code="c">[2024]</subfield>
      </datafield>
      <datafield tag="300" ind1=" " ind2=" ">
        <subfield code="a">474 páginas</subfield>
        <subfield code="c">22 cm</subfield>
      </datafield>
      <datafield tag="490" ind1="0" ind2=" ">
        <subfield code="a">Historia y geopolítica</subfield>
      </datafield>
      <datafield tag="650" ind1=" " ind2="7">
        <subfield code="a">Geografía política</subfield>
      </datafield>
      <datafield tag="700" ind1="1" ind2=" ">
        <subfield code="a">Aracil, Miguel G.</subfield>
        <subfield code="e">traductor</subfield>
        <subfield code="4">trl</subfield>
      </datafield>
    </record>
  </recordData></record></records>
</searchRetrieveResponse>"#;

        let parsed = parse_bne_marcxml("9788411003001", "9788411003001", xml).unwrap();
        assert_eq!(parsed.title.as_deref(), Some("El poder de la geografía"));
        assert_eq!(parsed.subtitle.as_deref(), Some("diez mapas & claves"));
        assert_eq!(
            parsed.original_title.as_deref(),
            Some("The power of geography")
        );
        assert_eq!(parsed.authors, Some(vec!["Tim Marshall".to_string()]));
        assert_eq!(
            parsed.translators,
            Some(vec!["Miguel G. Aracil".to_string()])
        );
        assert_eq!(parsed.publishers, Some(vec!["Península".to_string()]));
        assert_eq!(parsed.publish_date.as_deref(), Some("2024"));
        assert_eq!(parsed.page_count, Some(474));
        assert_eq!(parsed.dimension_length, Some(22.0));
        assert_eq!(
            parsed.series_name.as_deref(),
            Some("Historia y geopolítica")
        );
        assert_eq!(
            parsed.subjects,
            Some(vec!["Geografía política".to_string()])
        );
        assert_eq!(parsed.languages, Some(vec!["spa".to_string()]));
        assert_eq!(parsed.original_language.as_deref(), Some("eng"));
        assert_eq!(parsed.sources, Some(vec!["bne".to_string()]));

        let empty_xml =
            "<searchRetrieveResponse><numberOfRecords>0</numberOfRecords></searchRetrieveResponse>";
        assert!(parse_bne_marcxml("9788411003001", "9788411003001", empty_xml).is_none());
    }

    #[test]
    fn parses_openlibrary_fallback_cover_urls() {
        let payload = json!({
            "docs": [
                { "cover_i": -1 },
                { "cover_i": 11559287 },
                { "cover_i": 11559287 },
                {},
                { "cover_i": 13204444 },
                { "cover_i": 8900233 },
                { "cover_i": 15239906 },
                { "cover_i": 10382955 }
            ]
        });

        let urls = parse_openlibrary_search_covers(&payload, None);
        assert_eq!(
            urls,
            vec![
                "https://covers.openlibrary.org/b/id/11559287-L.jpg",
                "https://covers.openlibrary.org/b/id/13204444-L.jpg",
                "https://covers.openlibrary.org/b/id/8900233-L.jpg",
                "https://covers.openlibrary.org/b/id/15239906-L.jpg"
            ]
        );
    }

    #[test]
    fn prioritizes_localized_fallback_covers() {
        let payload = json!({
            "docs": [
                { "cover_i": 1001, "language": ["eng"] },
                { "cover_i": 2002, "language": ["fre"] },
                { "cover_i": 3003, "language": ["spa"] },
                { "cover_i": 4004, "language": ["eng", "spa"] }
            ]
        });

        let urls = parse_openlibrary_search_covers(&payload, Some("es"));
        assert_eq!(
            urls,
            vec![
                "https://covers.openlibrary.org/b/id/3003-L.jpg",
                "https://covers.openlibrary.org/b/id/4004-L.jpg",
                "https://covers.openlibrary.org/b/id/1001-L.jpg",
                "https://covers.openlibrary.org/b/id/2002-L.jpg"
            ]
        );
    }

    #[test]
    fn drops_wrong_language_description_and_deduplicates_single_provider_authors() {
        let english_work = BookMetadataResponse {
            title: Some("La especie elegida".to_string()),
            original_title: Some("la especie elegida".to_string()),
            authors: Some(vec![
                "Jose Rodríguez".to_string(),
                "Jose Rodríguez López".to_string(),
            ]),
            languages: Some(vec!["spa".to_string()]),
            description: Some(
                "This book tells the story of human evolution and the long journey through the history of our species."
                    .to_string(),
            ),
            sources: Some(vec!["open_library".to_string()]),
            ..Default::default()
        };

        let spanish_desc = BookMetadataResponse {
            title: Some("La especie elegida".to_string()),
            languages: Some(vec!["es".to_string()]),
            description: Some(
                "Este libro cuenta la historia de la evolución humana y el largo viaje desde nuestros orígenes hasta el mundo actual."
                    .to_string(),
            ),
            sources: Some(vec!["google_books".to_string()]),
            ..Default::default()
        };

        let single = merge_ordered_results(vec![english_work.clone()], Some("es")).unwrap();
        assert_eq!(single.description, None);
        assert_eq!(single.original_title, None);
        assert_eq!(
            single.authors,
            Some(vec!["Jose Rodríguez López".to_string()])
        );

        let combined = merge_ordered_results(vec![english_work, spanish_desc], Some("es")).unwrap();
        assert!(
            combined
                .description
                .as_deref()
                .is_some_and(|d| d.starts_with("Este libro cuenta"))
        );
    }

    #[test]
    fn discards_mixed_language_description_and_prefers_clean_provider() {
        let mixed_provider = BookMetadataResponse {
            title: Some("Don Quijote de la Mancha".to_string()),
            languages: Some(vec!["spa".to_string()]),
            description: Some(
                "Presents the classic Spanish tale of chivalry and abiding optimism, depicting the exploits of a knight who attempts to bring justice and truth to the world, accompanied by essays, notes, and a study of Cervantes's language. \"Esta edición reproduce el texto crítico y las notas de Francisco Rico.\""
                    .to_string(),
            ),
            sources: Some(vec!["open_library".to_string()]),
            ..Default::default()
        };

        let clean_spanish = BookMetadataResponse {
            title: Some("Don Quijote de la Mancha".to_string()),
            languages: Some(vec!["es".to_string()]),
            description: Some(
                "Esta edición conmemorativa reproduce el texto crítico y las notas sobre la novela más célebre de la literatura española."
                    .to_string(),
            ),
            sources: Some(vec!["google_books".to_string()]),
            ..Default::default()
        };

        let only_mixed = merge_ordered_results(vec![mixed_provider.clone()], Some("es")).unwrap();
        assert_eq!(only_mixed.description, None);

        let merged =
            merge_ordered_results(vec![mixed_provider, clean_spanish], Some("es")).unwrap();
        assert!(
            merged
                .description
                .as_deref()
                .is_some_and(|d| d.starts_with("Esta edición conmemorativa"))
        );
    }
}
