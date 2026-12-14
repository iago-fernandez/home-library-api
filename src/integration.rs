use crate::metadata_utils::{
    clean_identifier, expand_isbn_variants, is_issn, is_valid_isbn10, is_valid_isbn13,
    merge_metadata, parse_dimensions_cm, parse_weight_grams,
};
use crate::models::BookMetadataResponse;
use serde_json::Value;
use std::env;
use std::sync::OnceLock;

fn http_client() -> reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            let user_agent = format!("{}/{}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
            reqwest::Client::builder()
                .user_agent(user_agent)
                .timeout(std::time::Duration::from_secs(5))
                .build()
                .unwrap()
        })
        .clone()
}

async fn fetch_google_books_metadata(
    identifier: &str,
) -> Result<Option<BookMetadataResponse>, reqwest::Error> {
    let clean_id = clean_identifier(identifier);

    // Google Books API uses ISBN and general search strings. OLID identifiers may yield suboptimal results.
    let query = if clean_id.starts_with("OL") || clean_id.starts_with("OCLC") {
        clean_id.clone()
    } else {
        format!("isbn:{}", clean_id)
    };

    let mut url = format!("https://www.googleapis.com/books/v1/volumes?q={}", query);
    if let Ok(api_key) = env::var("GOOGLE_BOOKS_API_KEY") {
        url = format!("{}&key={}", url, api_key);
    }

    let response = http_client().get(&url).send().await?;
    let raw_data: Value = response.json().await?;

    if let Some(items) = raw_data.get("items").and_then(|i| i.as_array())
        && let Some(first_item) = items.first()
        && let Some(vol_info) = first_item.get("volumeInfo")
    {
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
            .map(|p| p as i32);
        let description = vol_info
            .get("description")
            .and_then(|d| d.as_str())
            .map(String::from);

        let mut cover_candidates = Vec::new();
        if let Some(imgs) = vol_info.get("imageLinks") {
            for size_key in ["extraLarge", "large", "medium", "thumbnail", "smallThumbnail"] {
                if let Some(url) = imgs.get(size_key).and_then(|u| u.as_str()) {
                    cover_candidates.push(url.replace("http:", "https:"));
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
            let mut list = Vec::new();
            if let Some(arr) = vol_info.get(key).and_then(|a| a.as_array()) {
                for item in arr {
                    if let Some(name) = item.as_str() {
                        list.push(name.to_string());
                    }
                }
            }
            if list.is_empty() { None } else { Some(list) }
        };

        let authors = extract_array("authors");
        let publishers = vol_info
            .get("publisher")
            .and_then(|p| p.as_str())
            .map(|p| vec![p.to_string()]);
        let subjects = extract_array("categories");
        let language = vol_info
            .get("language")
            .and_then(|l| l.as_str())
            .map(|l| vec![l.to_string()]);

        let (mut isbn_13, mut isbn_10) = expand_isbn_variants(&clean_id);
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

        return Ok(Some(BookMetadataResponse {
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
            languages: language,
            description,
            cover_candidates,
            sources: Some(vec!["google_books".to_string()]),
            ..Default::default()
        }));
    }

    Ok(None)
}

async fn fetch_openlibrary_metadata(
    identifier: &str,
) -> Result<BookMetadataResponse, reqwest::Error> {
    let clean_id = clean_identifier(identifier);

    let bibkey = if clean_id.starts_with("OL") {
        format!("OLID:{}", clean_id)
    } else if clean_id.starts_with("OCLC") {
        let numeric_oclc = clean_id.replace("OCLC", "");
        format!("OCLC:{}", numeric_oclc)
    } else if is_valid_isbn10(&clean_id)
        || is_valid_isbn13(&clean_id)
        || clean_id.len() == 10
        || clean_id.len() == 13
    {
        format!("ISBN:{}", clean_id)
    } else if is_issn(&clean_id) {
        format!("ISSN:{}", clean_id)
    } else {
        format!("OCLC:{}", clean_id)
    };

    let url = format!(
        "https://openlibrary.org/api/books?bibkeys={}&format=json&jscmd=data",
        bibkey
    );

    let response = http_client().get(&url).send().await?;
    let raw_data: Value = response.json().await?;

    let book_data = match raw_data.as_object().and_then(|obj| obj.values().next()) {
        Some(data) => data,
        None => {
            return Ok(BookMetadataResponse {
                isbn: Some(identifier.to_string()),
                ..Default::default()
            });
        }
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
        .map(|p| p as i32);
    let physical_format = book_data
        .get("physical_format")
        .and_then(|f| f.as_str())
        .map(String::from);

    let mut cover_candidates = Vec::new();
    if let Some(covers) = book_data.get("cover") {
        for size_key in ["large", "medium", "small"] {
            if let Some(url) = covers.get(size_key).and_then(|u| u.as_str()) {
                cover_candidates.push(url.to_string());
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

    let (mut isbn_13, mut isbn_10) = expand_isbn_variants(&clean_id);
    let extract_first_id = |key: &str| -> Option<String> {
        book_data
            .get("identifiers")
            .and_then(|ids| ids.get(key))
            .and_then(|arr| arr.as_array())
            .and_then(|arr| arr.first())
            .and_then(|v| v.as_str())
            .map(String::from)
    };
    if isbn_13.is_none() {
        isbn_13 = extract_first_id("isbn_13");
    }
    if isbn_10.is_none() {
        isbn_10 = extract_first_id("isbn_10");
    }
    let open_library_id = extract_first_id("openlibrary").or_else(|| {
        if clean_id.starts_with("OL") {
            Some(clean_id.clone())
        } else {
            None
        }
    });
    let oclc_number = extract_first_id("oclc");

    let extract_name_array = |key: &str| -> Option<Vec<String>> {
        let mut list = Vec::new();
        if let Some(arr) = book_data.get(key).and_then(|a| a.as_array()) {
            for item in arr {
                if let Some(name) = item.get("name").and_then(|n| n.as_str()) {
                    list.push(name.to_string());
                }
            }
        }
        if list.is_empty() { None } else { Some(list) }
    };

    let authors = extract_name_array("authors");
    let publishers = extract_name_array("publishers");
    let subjects = extract_name_array("subjects");

    let mut languages_list = Vec::new();
    if let Some(lang_arr) = book_data.get("languages").and_then(|l| l.as_array()) {
        for lang in lang_arr {
            if let Some(key) = lang.get("key").and_then(|k| k.as_str()) {
                let parsed = key.replace("/languages/", "");
                languages_list.push(parsed);
            }
        }
    }
    let languages = if languages_list.is_empty() {
        None
    } else {
        Some(languages_list)
    };

    Ok(BookMetadataResponse {
        isbn: Some(identifier.to_string()),
        isbn_13,
        isbn_10,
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
    })
}

pub async fn fetch_metadata(identifier: &str) -> Result<BookMetadataResponse, reqwest::Error> {
    let mut google_metadata = None;
    if let Ok(Some(metadata)) = fetch_google_books_metadata(identifier).await
        && metadata.title.is_some()
    {
        if metadata.cover_url.is_some() {
            return Ok(metadata);
        }
        google_metadata = Some(metadata);
    }

    match fetch_openlibrary_metadata(identifier).await {
        Ok(ol_metadata) => {
            if let Some(g_meta) = google_metadata {
                Ok(merge_metadata(g_meta, ol_metadata))
            } else {
                Ok(ol_metadata)
            }
        }
        Err(e) => {
            if let Some(g_meta) = google_metadata {
                Ok(g_meta)
            } else {
                Err(e)
            }
        }
    }
}

async fn search_google_books_metadata(
    query: &str,
) -> Result<Vec<BookMetadataResponse>, reqwest::Error> {
    let mut url = format!(
        "https://www.googleapis.com/books/v1/volumes?q={}&maxResults=5",
        query
    );
    if let Ok(api_key) = env::var("GOOGLE_BOOKS_API_KEY") {
        url = format!("{}&key={}", url, api_key);
    }
    let response = http_client().get(&url).send().await?;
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
                    .map(|d| d.to_string());
                let page_count = vol_info
                    .get("pageCount")
                    .and_then(|p| p.as_i64())
                    .map(|p| p as i32);

                let extract_array = |key: &str| -> Option<Vec<String>> {
                    let mut list = Vec::new();
                    if let Some(arr) = vol_info.get(key).and_then(|a| a.as_array()) {
                        for item in arr {
                            if let Some(name) = item.as_str() {
                                list.push(name.to_string());
                            }
                        }
                    }
                    if list.is_empty() { None } else { Some(list) }
                };

                let authors = extract_array("authors");

                let mut isbn_str = None;
                if let Some(identifiers) = vol_info
                    .get("industryIdentifiers")
                    .and_then(|i| i.as_array())
                {
                    for id_obj in identifiers {
                        if let Some(id_type) = id_obj.get("type").and_then(|t| t.as_str())
                            && (id_type == "ISBN_13" || id_type == "ISBN_10")
                            && let Some(id_val) = id_obj.get("identifier").and_then(|i| i.as_str())
                        {
                            isbn_str = Some(id_val.to_string());
                            break;
                        }
                    }
                }

                let cover_url = vol_info
                    .get("imageLinks")
                    .and_then(|imgs| imgs.get("thumbnail").or(imgs.get("smallThumbnail")))
                    .and_then(|url| url.as_str())
                    .map(|url| url.replace("http:", "https:"));

                results.push(BookMetadataResponse {
                    isbn: isbn_str,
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
    let url = format!("https://openlibrary.org/search.json?q={}&limit=5", query);
    let response = http_client().get(&url).send().await?;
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
                .map(|p| p as i32);

            let mut authors_list = Vec::new();
            if let Some(authors_array) = doc.get("author_name").and_then(|a| a.as_array()) {
                for author in authors_array {
                    if let Some(name) = author.as_str() {
                        authors_list.push(name.to_string());
                    }
                }
            }
            let authors = if authors_list.is_empty() {
                None
            } else {
                Some(authors_list)
            };

            let mut isbn_str = None;
            if let Some(isbns) = doc.get("isbn").and_then(|i| i.as_array())
                && let Some(first_isbn) = isbns.first().and_then(|i| i.as_str())
            {
                isbn_str = Some(first_isbn.to_string());
            }

            let mut cover_url = None;
            if let Some(cover_i) = doc.get("cover_i").and_then(|c| c.as_i64()) {
                cover_url = Some(format!(
                    "https://covers.openlibrary.org/b/id/{}-L.jpg",
                    cover_i
                ));
            }

            results.push(BookMetadataResponse {
                isbn: isbn_str,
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
) -> Result<Vec<BookMetadataResponse>, reqwest::Error> {
    // Attempt fetching from Google Books API
    if let Ok(results) = search_google_books_metadata(query).await
        && !results.is_empty()
    {
        return Ok(results);
    }

    // Attempt fetching from OpenLibrary API as fallback
    search_openlibrary_metadata(query).await
}
