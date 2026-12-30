use axum::{
    Json,
    body::Body,
    extract::{Multipart, Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};
use std::io::Cursor;
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

use crate::{
    auth::{self, Claims},
    integration,
    models::{
        AuthRequest, AuthResponse, BatchDeleteRequest, Book, BookFilterQuery, BookMetadataResponse,
        CreateBookDto, CreateLibraryDto, DuplicateGroup, ExportRequest, Library, LibraryMember,
        PaginatedBooks, PasswordConfirmationDto, ShareLibraryDto, TransferLibraryDto,
        UpdateBookPartialDto, UpdateLibraryDto, UpdateUserDto, UserDto,
    },
    repository,
};

static PDF_FONT_FAMILY: std::sync::OnceLock<genpdf::fonts::FontFamily<genpdf::fonts::FontData>> =
    std::sync::OnceLock::new();

fn format_date(date_str: &str, fmt: Option<&String>, field_name: &str) -> String {
    if field_name == "publish_date" || field_name == "original_publish_date" {
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(date_str) {
            return dt.format("%Y").to_string();
        }
        if let Ok(d) = chrono::NaiveDate::parse_from_str(date_str, "%Y-%m-%d") {
            return d.format("%Y").to_string();
        }
    }
    if let Some(format) = fmt {
        let chrono_fmt = match format.as_str() {
            "dd/mm/yyyy hh:mm:ss" => "%d/%m/%Y %H:%M:%S",
            "dd/mm/yyyy" => "%d/%m/%Y",
            "mm/dd/yyyy hh:mm:ss" => "%m/%d/%Y %H:%M:%S",
            "mm/dd/yyyy" => "%m/%d/%Y",
            "yyyy-mm-dd hh:mm:ss" => "%Y-%m-%d %H:%M:%S",
            "yyyy-mm-dd" => "%Y-%m-%d",
            "DD/MM/YYYY" => "%d/%m/%Y",
            "MM/DD/YYYY" => "%m/%d/%Y",
            "YYYY/MM/DD" => "%Y/%m/%d",
            _ => "%Y-%m-%d",
        };

        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(date_str) {
            return dt.format(chrono_fmt).to_string();
        }
        if let Ok(d) = chrono::NaiveDate::parse_from_str(date_str, "%Y-%m-%d") {
            let pure_date_fmt = chrono_fmt.replace(" %H:%M:%S", "");
            return d.format(&pure_date_fmt).to_string();
        }
    }
    date_str.to_string()
}

#[derive(Clone)]
struct CleanTableDecorator {
    num_columns: usize,
    num_rows: usize,
    is_header: bool,
}

impl CleanTableDecorator {
    fn new(is_header: bool) -> Self {
        Self {
            num_columns: 0,
            num_rows: 0,
            is_header,
        }
    }
}

impl genpdf::elements::CellDecorator for CleanTableDecorator {
    fn set_table_size(&mut self, num_columns: usize, num_rows: usize) {
        self.num_columns = num_columns;
        self.num_rows = num_rows;
    }

    fn decorate_cell(
        &mut self,
        _column: usize,
        _row: usize,
        _has_more: bool,
        area: genpdf::render::Area<'_>,
        _style: genpdf::style::Style,
    ) {
        let size = area.size();
        let mut style = genpdf::style::Style::default();

        if self.is_header {
            style.set_color(genpdf::style::Color::Rgb(0, 0, 0));
        } else {
            style.set_color(genpdf::style::Color::Rgb(220, 220, 220));
        }

        area.draw_line(
            vec![
                genpdf::Position::new(0, size.height),
                genpdf::Position::new(size.width, size.height),
            ],
            style,
        );
    }
}

const MAX_PREFERENCES_BYTES: usize = 65_536;

fn validate_preferences_payload(value: &serde_json::Value) -> Result<(), (StatusCode, String)> {
    if !value.is_object() {
        return Err((
            StatusCode::BAD_REQUEST,
            "Preferences payload must be a JSON object".to_string(),
        ));
    }
    let byte_len = serde_json::to_vec(value)
        .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid JSON payload".to_string()))?
        .len();
    if byte_len > MAX_PREFERENCES_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "Preferences payload exceeds 64KB limit".to_string(),
        ));
    }
    Ok(())
}

#[derive(FromRow)]
struct UserAuthRecord {
    id: Uuid,
    username: String,
    password_hash: String,
    preferences: serde_json::Value,
}

pub async fn login(
    State(pool): State<PgPool>,
    Json(payload): Json<AuthRequest>,
) -> Result<Json<AuthResponse>, (StatusCode, String)> {
    let record = sqlx::query_as::<_, UserAuthRecord>(
        "SELECT id, username, password_hash, preferences FROM users WHERE LOWER(BTRIM(username)) = LOWER(BTRIM($1))",
    )
    .bind(&payload.username)
    .fetch_optional(&pool)
    .await
    .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    if let Some(user) = record
        && auth::verify_password(&user.password_hash, &payload.password)
    {
        let token = auth::create_jwt(user.id).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Token creation failed: {}", e),
            )
        })?;
        return Ok(Json(AuthResponse {
            token,
            user: UserDto {
                id: user.id,
                username: user.username,
            },
            preferences: user.preferences,
        }));
    }

    Err((StatusCode::UNAUTHORIZED, "Invalid credentials".to_string()))
}

pub async fn update_profile(
    claims: Claims,
    State(pool): State<PgPool>,
    Json(payload): Json<UpdateUserDto>,
) -> Result<StatusCode, (StatusCode, String)> {
    let trimmed_username = payload.username.as_deref().map(str::trim);
    if let Some(username) = trimmed_username
        && username.is_empty()
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "Username cannot be empty".to_string(),
        ));
    }
    if payload.password.as_deref() == Some("") {
        return Err((
            StatusCode::BAD_REQUEST,
            "Password cannot be empty".to_string(),
        ));
    }

    if trimmed_username.is_none() && payload.password.is_none() {
        return Ok(StatusCode::NO_CONTENT);
    }

    let mut query = sqlx::QueryBuilder::new("UPDATE users SET ");
    let mut has_fields = false;

    if let Some(username) = trimmed_username {
        query.push("username = ").push_bind(username);
        has_fields = true;
    }

    if let Some(ref password) = payload.password {
        let hash = auth::hash_password(password).map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Hashing error: {}", e),
            )
        })?;
        if has_fields {
            query.push(", ");
        }
        query.push("password_hash = ").push_bind(hash);
    }

    query.push(" WHERE id = ").push_bind(claims.sub);

    let result = query.build().execute(&pool).await.map_err(|error| {
        if let sqlx::Error::Database(ref db_err) = error
            && db_err.code().as_deref() == Some("23505")
        {
            return (StatusCode::CONFLICT, "Username already in use".to_string());
        }
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Database error: {}", error),
        )
    })?;

    if result.rows_affected() > 0 {
        Ok(StatusCode::OK)
    } else {
        Err((StatusCode::NOT_FOUND, "User not found".to_string()))
    }
}

pub async fn delete_account(
    claims: Claims,
    State(pool): State<PgPool>,
    Json(payload): Json<PasswordConfirmationDto>,
) -> Result<StatusCode, (StatusCode, String)> {
    match repository::delete_user_account(&pool, claims.sub, &payload.password).await {
        Ok(()) => Ok(StatusCode::NO_CONTENT),
        Err(repository::DeleteAccountError::BadRequest(msg)) => Err((StatusCode::BAD_REQUEST, msg)),
        Err(repository::DeleteAccountError::Unauthorized) => {
            Err((StatusCode::UNAUTHORIZED, "Invalid password".to_string()))
        }
        Err(repository::DeleteAccountError::NotFound) => {
            Err((StatusCode::NOT_FOUND, "User not found".to_string()))
        }
        Err(repository::DeleteAccountError::Database(err)) => {
            Err((StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))
        }
    }
}

pub async fn get_user_preferences(
    claims: Claims,
    State(pool): State<PgPool>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let preferences: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT preferences FROM users WHERE id = $1")
            .bind(claims.sub)
            .fetch_optional(&pool)
            .await
            .map_err(|error| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Database error: {}", error),
                )
            })?;

    match preferences {
        Some(value) => Ok(Json(value)),
        None => Err((StatusCode::NOT_FOUND, "User not found".to_string())),
    }
}

fn merge_preferences(existing: serde_json::Value, patch: serde_json::Value) -> serde_json::Value {
    let mut base = match existing {
        serde_json::Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };

    let serde_json::Value::Object(patch_map) = patch else {
        return serde_json::Value::Object(base);
    };

    for (key, value) in patch_map {
        if key == "devices"
            && let serde_json::Value::Object(incoming_devices) = value
        {
            let existing_devices = base
                .entry(key)
                .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
            if let serde_json::Value::Object(devices_map) = existing_devices {
                for (device_key, device_value) in incoming_devices {
                    if let serde_json::Value::Object(incoming_prefs) = device_value {
                        let target = devices_map
                            .entry(device_key)
                            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
                        if let serde_json::Value::Object(target_map) = target {
                            for (pref_key, pref_value) in incoming_prefs {
                                target_map.insert(pref_key, pref_value);
                            }
                        } else {
                            *target = serde_json::Value::Object(incoming_prefs);
                        }
                    } else {
                        devices_map.insert(device_key, device_value);
                    }
                }
            } else {
                *existing_devices = serde_json::Value::Object(incoming_devices);
            }
        } else {
            base.insert(key, value);
        }
    }

    serde_json::Value::Object(base)
}

pub async fn update_user_preferences(
    claims: Claims,
    State(pool): State<PgPool>,
    Json(payload): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    validate_preferences_payload(&payload)?;

    let updated: Option<serde_json::Value> =
        sqlx::query_scalar("UPDATE users SET preferences = $1 WHERE id = $2 RETURNING preferences")
            .bind(&payload)
            .bind(claims.sub)
            .fetch_optional(&pool)
            .await
            .map_err(|error| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Database error: {}", error),
                )
            })?;

    match updated {
        Some(value) => Ok(Json(value)),
        None => Err((StatusCode::NOT_FOUND, "User not found".to_string())),
    }
}

pub async fn patch_user_preferences(
    claims: Claims,
    State(pool): State<PgPool>,
    Json(payload): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    validate_preferences_payload(&payload)?;

    let mut tx = pool.begin().await.map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Database error: {}", error),
        )
    })?;

    let existing: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT preferences FROM users WHERE id = $1 FOR UPDATE")
            .bind(claims.sub)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|error| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Database error: {}", error),
                )
            })?;

    let Some(existing_value) = existing else {
        return Err((StatusCode::NOT_FOUND, "User not found".to_string()));
    };

    let merged = merge_preferences(existing_value, payload);
    validate_preferences_payload(&merged)?;

    let updated: serde_json::Value =
        sqlx::query_scalar("UPDATE users SET preferences = $1 WHERE id = $2 RETURNING preferences")
            .bind(&merged)
            .bind(claims.sub)
            .fetch_one(&mut *tx)
            .await
            .map_err(|error| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Database error: {}", error),
                )
            })?;

    tx.commit().await.map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Database error: {}", error),
        )
    })?;

    Ok(Json(updated))
}

#[derive(Deserialize, Default)]
pub struct UserSearchQuery {
    pub q: Option<String>,
    pub limit: Option<i64>,
}

pub async fn list_users(
    claims: Claims,
    State(pool): State<PgPool>,
    Query(query): Query<UserSearchQuery>,
) -> Result<Json<Vec<UserDto>>, (StatusCode, String)> {
    match repository::search_users(&pool, claims.sub, query.q.as_deref(), query.limit).await {
        Ok(users) => Ok(Json(users)),
        Err(error) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Database error: {}", error),
        )),
    }
}

pub async fn get_all_books(
    claims: Claims,
    State(pool): State<PgPool>,
    Query(filters): Query<BookFilterQuery>,
) -> Result<Json<PaginatedBooks>, (StatusCode, String)> {
    match repository::fetch_books(&pool, filters, claims.sub).await {
        Ok(paginated) => Ok(Json(paginated)),
        Err(error) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Database error: {}", error),
        )),
    }
}

fn map_book_mutation_error(error: repository::BookMutationError) -> (StatusCode, String) {
    match error {
        repository::BookMutationError::BadRequest(msg) => (StatusCode::BAD_REQUEST, msg),
        repository::BookMutationError::Forbidden(msg) => (StatusCode::FORBIDDEN, msg),
        repository::BookMutationError::NotFound(msg) => (StatusCode::NOT_FOUND, msg),
        repository::BookMutationError::Database(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Database error: {}", err),
        ),
    }
}

fn escape_xml_text(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn sanitize_xml_tag(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut last_was_underscore = false;
    for c in label.chars() {
        if c.is_ascii_alphanumeric() || c == '-' {
            out.push(c.to_ascii_lowercase());
            last_was_underscore = false;
        } else if !last_was_underscore {
            out.push('_');
            last_was_underscore = true;
        }
    }
    let trimmed = out.trim_matches('_');
    if trimmed.is_empty() {
        "field".to_string()
    } else if trimmed
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic())
    {
        trimmed.to_string()
    } else {
        format!("field_{trimmed}")
    }
}

pub async fn create_book(
    claims: Claims,
    State(pool): State<PgPool>,
    Json(payload): Json<CreateBookDto>,
) -> Result<(StatusCode, Json<Book>), (StatusCode, String)> {
    match repository::create_book(&pool, payload, claims.sub).await {
        Ok(book) => Ok((StatusCode::CREATED, Json(book))),
        Err(error) => Err(map_book_mutation_error(error)),
    }
}

pub async fn delete_book(
    claims: Claims,
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, (StatusCode, String)> {
    match repository::delete_book(&pool, id, claims.sub).await {
        Ok(rows_affected) => {
            if rows_affected > 0 {
                Ok(StatusCode::NO_CONTENT)
            } else {
                Err((StatusCode::NOT_FOUND, "Book not found".to_string()))
            }
        }
        Err(error) => Err(map_book_mutation_error(error)),
    }
}

pub async fn update_book(
    claims: Claims,
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
    Json(payload): Json<CreateBookDto>,
) -> Result<Json<Book>, (StatusCode, String)> {
    match repository::update_book(&pool, id, payload, claims.sub).await {
        Ok(book) => Ok(Json(book)),
        Err(error) => Err(map_book_mutation_error(error)),
    }
}

#[derive(Deserialize, Default)]
pub struct LookupQuery {
    pub sources: Option<String>,
    pub lang: Option<String>,
}

#[derive(Deserialize)]
pub struct SearchQuery {
    pub q: String,
    pub sources: Option<String>,
    pub lang: Option<String>,
}

pub async fn lookup_metadata(
    _claims: Claims,
    Path(identifier): Path<String>,
    Query(query): Query<LookupQuery>,
) -> Result<Json<BookMetadataResponse>, (StatusCode, String)> {
    let options = integration::LookupOptions {
        sources: query.sources,
        lang: query.lang,
    };
    match integration::fetch_metadata(&identifier, &options).await {
        Ok(metadata) => Ok(Json(metadata)),
        Err(_) => Err((
            StatusCode::BAD_GATEWAY,
            "Failed to connect to provider".to_string(),
        )),
    }
}

pub async fn search_metadata(
    _claims: Claims,
    Query(query): Query<SearchQuery>,
) -> Result<Json<Vec<BookMetadataResponse>>, (StatusCode, String)> {
    let options = integration::LookupOptions {
        sources: query.sources,
        lang: query.lang,
    };
    match integration::search_metadata_by_query(&query.q, &options).await {
        Ok(results) => Ok(Json(results)),
        Err(_) => Err((
            StatusCode::BAD_GATEWAY,
            "Failed to connect to provider".to_string(),
        )),
    }
}

#[derive(Deserialize)]
pub struct AutocompleteQuery {
    pub field: String,
    pub q: String,
    pub limit: Option<i64>,
}

pub async fn get_autocomplete(
    claims: Claims,
    State(pool): State<PgPool>,
    Query(query): Query<AutocompleteQuery>,
) -> Result<Json<Vec<String>>, (StatusCode, String)> {
    match repository::fetch_autocomplete_suggestions(
        &pool,
        &query.field,
        &query.q,
        query.limit,
        claims.sub,
    )
    .await
    {
        Ok(results) => Ok(Json(results)),
        Err(error) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Database error: {}", error),
        )),
    }
}

pub async fn delete_books_batch(
    claims: Claims,
    State(pool): State<PgPool>,
    Json(payload): Json<BatchDeleteRequest>,
) -> Result<StatusCode, (StatusCode, String)> {
    match repository::delete_books_batch(&pool, payload.ids, claims.sub).await {
        Ok(rows_affected) => {
            if rows_affected > 0 {
                Ok(StatusCode::NO_CONTENT)
            } else {
                Err((StatusCode::NOT_FOUND, "No books found".to_string()))
            }
        }
        Err(error) => Err(map_book_mutation_error(error)),
    }
}

#[derive(Serialize)]
pub struct UploadResponse {
    pub url: String,
}

#[derive(Deserialize)]
pub struct ImportCoverRequest {
    pub url: String,
}

async fn process_and_save_cover(data_vec: Vec<u8>) -> Result<UploadResponse, (StatusCode, String)> {
    if data_vec.len() > integration::MAX_COVER_BYTES {
        return Err((StatusCode::PAYLOAD_TOO_LARGE, "Limit is 5MB".to_string()));
    }

    let webp_data = tokio::task::spawn_blocking(move || {
        let img = image::load_from_memory(&data_vec).map_err(|_| "Invalid image")?;
        let img = img.resize(600, 900, image::imageops::FilterType::Lanczos3);
        let mut buffer = Cursor::new(Vec::new());
        img.write_to(&mut buffer, image::ImageFormat::WebP)
            .map_err(|_| "Failed encoding")?;
        Ok::<Vec<u8>, &'static str>(buffer.into_inner())
    })
    .await
    .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "Panic".to_string()))?
    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;

    let file_uuid = Uuid::new_v4().to_string();
    let relative_dir = format!("uploads/{}/{}", &file_uuid[0..2], &file_uuid[2..4]);
    tokio::fs::create_dir_all(&relative_dir)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let file_path = format!("{}/{}.webp", relative_dir, file_uuid);
    let mut file = File::create(&file_path)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    file.write_all(&webp_data)
        .await
        .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(UploadResponse {
        url: format!(
            "/static/{}/{}/{}.webp",
            &file_uuid[0..2],
            &file_uuid[2..4],
            file_uuid
        ),
    })
}

pub async fn upload_cover(
    _claims: Claims,
    mut multipart: Multipart,
) -> Result<Json<UploadResponse>, (StatusCode, String)> {
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?
    {
        if field.name() == Some("cover") {
            let data = field
                .bytes()
                .await
                .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            let saved = process_and_save_cover(data.to_vec()).await?;
            return Ok(Json(saved));
        }
    }
    Err((StatusCode::BAD_REQUEST, "No cover field".to_string()))
}

pub async fn upload_cover_from_url(
    _claims: Claims,
    Json(payload): Json<ImportCoverRequest>,
) -> Result<Json<UploadResponse>, (StatusCode, String)> {
    let bytes = integration::download_remote_cover(&payload.url)
        .await
        .map_err(|err| match err {
            integration::CoverDownloadError::InvalidUrl(msg) => {
                (StatusCode::BAD_REQUEST, msg.to_string())
            }
            integration::CoverDownloadError::BlockedHost => (
                StatusCode::BAD_REQUEST,
                "Cover host is not allowed".to_string(),
            ),
            integration::CoverDownloadError::TooLarge => {
                (StatusCode::PAYLOAD_TOO_LARGE, "Limit is 5MB".to_string())
            }
            integration::CoverDownloadError::UpstreamFailed(msg) => (StatusCode::BAD_GATEWAY, msg),
        })?;

    let saved = process_and_save_cover(bytes).await?;
    Ok(Json(saved))
}

pub async fn export_csv(
    claims: Claims,
    State(pool): State<PgPool>,
    Json(payload): Json<ExportRequest>,
) -> impl IntoResponse {
    let books_result =
        repository::fetch_all_for_export(&pool, &payload.filters, payload.specific_ids, claims.sub)
            .await;
    let requested_columns: Vec<String> = if payload.columns.is_empty() {
        vec!["id".to_string(), "title".to_string()]
    } else {
        payload
            .columns
            .into_iter()
            .filter(|c| c != "cover_url")
            .collect()
    };

    let mut csv_data = String::from("\u{FEFF}");

    let header_row: Vec<String> = requested_columns
        .iter()
        .map(|col| {
            payload
                .column_labels
                .as_ref()
                .and_then(|m| m.get(col))
                .cloned()
                .unwrap_or_else(|| col.replace("_", " ").to_uppercase())
        })
        .collect();
    csv_data.push_str(&header_row.join(";"));
    csv_data.push('\n');

    if let Ok(books) = books_result {
        for book in books {
            let json_val = serde_json::to_value(&book).unwrap_or(serde_json::json!({}));
            let mut row_values = Vec::new();
            for col in &requested_columns {
                let cell_val = match json_val.get(col) {
                    Some(serde_json::Value::String(s)) => {
                        if col.contains("date") || col.ends_with("_at") {
                            format_date(s, payload.date_format.as_ref(), col)
                        } else {
                            s.to_string()
                        }
                    }
                    Some(serde_json::Value::Array(a)) => a
                        .iter()
                        .filter_map(|v| v.as_str())
                        .collect::<Vec<&str>>()
                        .join(", "),
                    Some(serde_json::Value::Number(n)) => n.to_string(),
                    Some(serde_json::Value::Bool(b)) => {
                        if *b {
                            "Yes".to_string()
                        } else {
                            "No".to_string()
                        }
                    }
                    _ => "".to_string(),
                }
                .replace("\"", "\"\"");
                row_values.push(format!("\"{}\"", cell_val));
            }
            csv_data.push_str(&row_values.join(";"));
            csv_data.push('\n');
        }
    }

    (
        [
            (axum::http::header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                axum::http::header::CONTENT_DISPOSITION,
                "attachment; filename=\"export.csv\"",
            ),
        ],
        Body::from(csv_data),
    )
}

pub async fn export_xml(
    claims: Claims,
    State(pool): State<PgPool>,
    Json(payload): Json<ExportRequest>,
) -> impl IntoResponse {
    let books_result =
        repository::fetch_all_for_export(&pool, &payload.filters, payload.specific_ids, claims.sub)
            .await;
    let requested_columns: Vec<String> = if payload.columns.is_empty() {
        vec!["id".to_string(), "title".to_string()]
    } else {
        payload
            .columns
            .into_iter()
            .filter(|c| c != "cover_url")
            .collect()
    };

    let mut xml_data = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<books>\n");
    if let Ok(books) = books_result {
        for book in books {
            let json_val = serde_json::to_value(&book).unwrap_or(serde_json::json!({}));
            xml_data.push_str("  <book>\n");
            for col in &requested_columns {
                let cell_val = match json_val.get(col) {
                    Some(serde_json::Value::String(s)) => {
                        if col.contains("date") || col.ends_with("_at") {
                            format_date(s, payload.date_format.as_ref(), col)
                        } else {
                            s.to_string()
                        }
                    }
                    Some(serde_json::Value::Array(a)) => a
                        .iter()
                        .filter_map(|v| v.as_str())
                        .collect::<Vec<&str>>()
                        .join(", "),
                    Some(serde_json::Value::Number(n)) => n.to_string(),
                    Some(serde_json::Value::Bool(b)) => {
                        if *b {
                            "Yes".to_string()
                        } else {
                            "No".to_string()
                        }
                    }
                    _ => "".to_string(),
                };
                let safe_val = escape_xml_text(&cell_val);
                let label = payload
                    .column_labels
                    .as_ref()
                    .and_then(|m| m.get(col))
                    .cloned()
                    .unwrap_or_else(|| col.clone());
                let tag_name = sanitize_xml_tag(&label);
                xml_data.push_str(&format!("    <{}>{}</{}>\n", tag_name, safe_val, tag_name));
            }
            xml_data.push_str("  </book>\n");
        }
    }
    xml_data.push_str("</books>\n");
    (
        [
            (
                axum::http::header::CONTENT_TYPE,
                "application/xml; charset=utf-8",
            ),
            (
                axum::http::header::CONTENT_DISPOSITION,
                "attachment; filename=\"export.xml\"",
            ),
        ],
        Body::from(xml_data),
    )
}

pub async fn export_pdf(
    claims: Claims,
    State(pool): State<PgPool>,
    Json(payload): Json<ExportRequest>,
) -> impl IntoResponse {
    let books_result =
        repository::fetch_all_for_export(&pool, &payload.filters, payload.specific_ids, claims.sub)
            .await;
    let requested_columns: Vec<String> = if payload.columns.is_empty() {
        vec!["title".to_string()]
    } else {
        payload
            .columns
            .into_iter()
            .filter(|c| c != "cover_url")
            .collect()
    };

    let font_family = PDF_FONT_FAMILY
        .get_or_init(|| {
            genpdf::fonts::from_files("fonts", "Roboto", None).expect("Failed to load fonts")
        })
        .clone();

    let mut doc = genpdf::Document::new(font_family);
    doc.set_paper_size(genpdf::Size {
        width: genpdf::Mm::from(297.0),
        height: genpdf::Mm::from(210.0),
    });

    let requested_columns_clone = requested_columns.clone();
    let column_labels_clone = payload.column_labels.clone();

    let font_size = match requested_columns.len() {
        0..=5 => 10,
        6..=8 => 9,
        9..=12 => 8,
        _ => 7,
    };
    doc.set_font_size(font_size);

    let mut decorator = genpdf::SimplePageDecorator::new();
    decorator.set_margins(10);
    decorator.set_header(move |_page| {
        let mut header_table =
            genpdf::elements::TableLayout::new(vec![1; requested_columns_clone.len()]);
        header_table.set_cell_decorator(CleanTableDecorator::new(true));
        let mut header_row = header_table.row();
        for col in &requested_columns_clone {
            let label = column_labels_clone
                .as_ref()
                .and_then(|m| m.get(col))
                .cloned()
                .unwrap_or_else(|| col.replace("_", " ").to_uppercase());

            let paragraph = genpdf::elements::Paragraph::new(label);

            header_row.push_element(genpdf::elements::PaddedElement::new(
                paragraph,
                genpdf::Margins::trbl(1.5, 1.0, 1.5, 1.0),
            ));
        }
        header_row.push().unwrap_or_default();
        header_table
    });
    doc.set_page_decorator(decorator);

    let mut table = genpdf::elements::TableLayout::new(vec![1; requested_columns.len()]);
    table.set_cell_decorator(CleanTableDecorator::new(false));

    if let Ok(books) = books_result {
        for book in books {
            let json_val = serde_json::to_value(&book).unwrap_or(serde_json::json!({}));
            let mut row = table.row();
            for col in &requested_columns {
                let cell_val = match json_val.get(col) {
                    Some(serde_json::Value::String(s)) => {
                        if col.contains("date") || col.ends_with("_at") {
                            format_date(s, payload.date_format.as_ref(), col)
                        } else {
                            s.to_string()
                        }
                    }
                    Some(serde_json::Value::Array(a)) => a
                        .iter()
                        .filter_map(|v| v.as_str())
                        .collect::<Vec<&str>>()
                        .join(", "),
                    Some(serde_json::Value::Number(n)) => n.to_string(),
                    Some(serde_json::Value::Bool(b)) => {
                        if *b {
                            "Yes".to_string()
                        } else {
                            "No".to_string()
                        }
                    }
                    _ => "".to_string(),
                };
                row.push_element(genpdf::elements::PaddedElement::new(
                    genpdf::elements::Paragraph::new(cell_val),
                    genpdf::Margins::trbl(1.5, 1.0, 1.5, 1.0),
                ));
            }
            row.push().unwrap_or_default();
        }
    }

    doc.push(table);
    let mut buffer = Cursor::new(Vec::new());
    match doc.render(&mut buffer) {
        Ok(_) => (
            [
                (axum::http::header::CONTENT_TYPE, "application/pdf"),
                (
                    axum::http::header::CONTENT_DISPOSITION,
                    "attachment; filename=\"export.pdf\"",
                ),
            ],
            Body::from(buffer.into_inner()),
        )
            .into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to render PDF".to_string(),
        )
            .into_response(),
    }
}

pub async fn patch_book(
    claims: Claims,
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
    Json(payload): Json<UpdateBookPartialDto>,
) -> Result<Json<Book>, (StatusCode, String)> {
    match repository::patch_book(&pool, id, payload, claims.sub).await {
        Ok(book) => Ok(Json(book)),
        Err(error) => Err(map_book_mutation_error(error)),
    }
}

pub async fn get_libraries(
    claims: Claims,
    State(pool): State<PgPool>,
) -> Result<Json<Vec<Library>>, StatusCode> {
    match repository::get_libraries(&pool, claims.sub).await {
        Ok(libs) => Ok(Json(libs)),
        Err(_) => Err(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

pub async fn create_library(
    claims: Claims,
    State(pool): State<PgPool>,
    Json(payload): Json<CreateLibraryDto>,
) -> Result<Json<Library>, (StatusCode, String)> {
    match repository::create_library(&pool, payload, claims.sub).await {
        Ok(lib) => Ok(Json(lib)),
        Err(repository::LibraryMutationError::BadRequest(msg)) => {
            Err((StatusCode::BAD_REQUEST, msg))
        }
        Err(repository::LibraryMutationError::Conflict(msg)) => Err((StatusCode::CONFLICT, msg)),
        Err(repository::LibraryMutationError::NotFound) => {
            Err((StatusCode::NOT_FOUND, "Library not found".to_string()))
        }
        Err(repository::LibraryMutationError::Database(err)) => {
            Err((StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))
        }
    }
}

pub async fn update_library(
    claims: Claims,
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
    Json(payload): Json<UpdateLibraryDto>,
) -> Result<Json<Library>, (StatusCode, String)> {
    match repository::update_library(&pool, id, payload, claims.sub).await {
        Ok(lib) => Ok(Json(lib)),
        Err(repository::LibraryMutationError::BadRequest(msg)) => {
            Err((StatusCode::BAD_REQUEST, msg))
        }
        Err(repository::LibraryMutationError::Conflict(msg)) => Err((StatusCode::CONFLICT, msg)),
        Err(repository::LibraryMutationError::NotFound) => {
            Err((StatusCode::NOT_FOUND, "Library not found".to_string()))
        }
        Err(repository::LibraryMutationError::Database(err)) => {
            Err((StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))
        }
    }
}

pub async fn delete_library(
    claims: Claims,
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
    Json(payload): Json<PasswordConfirmationDto>,
) -> Result<StatusCode, (StatusCode, String)> {
    match repository::delete_library(&pool, id, claims.sub, &payload.password).await {
        Ok(()) => Ok(StatusCode::NO_CONTENT),
        Err(repository::DeleteLibraryError::BadRequest(msg)) => Err((StatusCode::BAD_REQUEST, msg)),
        Err(repository::DeleteLibraryError::Unauthorized) => {
            Err((StatusCode::UNAUTHORIZED, "Invalid password".to_string()))
        }
        Err(repository::DeleteLibraryError::Forbidden) => Err((
            StatusCode::FORBIDDEN,
            "Only the library owner can delete a library".to_string(),
        )),
        Err(repository::DeleteLibraryError::NotFound) => {
            Err((StatusCode::NOT_FOUND, "Library not found".to_string()))
        }
        Err(repository::DeleteLibraryError::Conflict(msg)) => Err((StatusCode::CONFLICT, msg)),
        Err(repository::DeleteLibraryError::Database(err)) => {
            Err((StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))
        }
    }
}

pub async fn get_library_members(
    claims: Claims,
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<LibraryMember>>, StatusCode> {
    match repository::get_library_members(&pool, id, claims.sub).await {
        Ok(members) => Ok(Json(members)),
        Err(sqlx::Error::RowNotFound) => Err(StatusCode::FORBIDDEN),
        Err(_) => Err(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

pub async fn add_library_member(
    claims: Claims,
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
    Json(payload): Json<ShareLibraryDto>,
) -> Result<Json<LibraryMember>, (StatusCode, String)> {
    match repository::add_library_member(&pool, id, payload, claims.sub).await {
        Ok(member) => Ok(Json(member)),
        Err(repository::ShareLibraryError::BadRequest(msg)) => Err((StatusCode::BAD_REQUEST, msg)),
        Err(repository::ShareLibraryError::Forbidden) => Err((
            StatusCode::FORBIDDEN,
            "Only the library owner can manage members".to_string(),
        )),
        Err(repository::ShareLibraryError::NotFound(msg)) => Err((StatusCode::NOT_FOUND, msg)),
        Err(repository::ShareLibraryError::Database(err)) => {
            Err((StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))
        }
    }
}

pub async fn remove_library_member(
    claims: Claims,
    State(pool): State<PgPool>,
    Path((lib_id, user_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, (StatusCode, String)> {
    match repository::remove_library_member(&pool, lib_id, user_id, claims.sub).await {
        Ok(affected) => {
            if affected > 0 {
                Ok(StatusCode::NO_CONTENT)
            } else {
                Err((
                    StatusCode::NOT_FOUND,
                    "Library member not found".to_string(),
                ))
            }
        }
        Err(repository::ShareLibraryError::BadRequest(msg)) => Err((StatusCode::BAD_REQUEST, msg)),
        Err(repository::ShareLibraryError::Forbidden) => Err((
            StatusCode::FORBIDDEN,
            "Not allowed to remove this member".to_string(),
        )),
        Err(repository::ShareLibraryError::NotFound(msg)) => Err((StatusCode::NOT_FOUND, msg)),
        Err(repository::ShareLibraryError::Database(err)) => {
            Err((StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))
        }
    }
}

pub async fn leave_library(
    claims: Claims,
    State(pool): State<PgPool>,
    Path(lib_id): Path<Uuid>,
) -> Result<StatusCode, (StatusCode, String)> {
    match repository::remove_library_member(&pool, lib_id, claims.sub, claims.sub).await {
        Ok(affected) => {
            if affected > 0 {
                Ok(StatusCode::NO_CONTENT)
            } else {
                Err((
                    StatusCode::NOT_FOUND,
                    "Library membership not found".to_string(),
                ))
            }
        }
        Err(repository::ShareLibraryError::BadRequest(msg)) => Err((StatusCode::BAD_REQUEST, msg)),
        Err(repository::ShareLibraryError::Forbidden) => Err((
            StatusCode::FORBIDDEN,
            "Not allowed to leave this library".to_string(),
        )),
        Err(repository::ShareLibraryError::NotFound(msg)) => Err((StatusCode::NOT_FOUND, msg)),
        Err(repository::ShareLibraryError::Database(err)) => {
            Err((StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))
        }
    }
}

pub async fn transfer_library(
    claims: Claims,
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
    Json(payload): Json<TransferLibraryDto>,
) -> Result<Json<Library>, (StatusCode, String)> {
    match repository::transfer_library_ownership(&pool, id, payload, claims.sub).await {
        Ok(lib) => Ok(Json(lib)),
        Err(repository::TransferLibraryError::BadRequest(msg)) => {
            Err((StatusCode::BAD_REQUEST, msg))
        }
        Err(repository::TransferLibraryError::Unauthorized) => {
            Err((StatusCode::UNAUTHORIZED, "Invalid password".to_string()))
        }
        Err(repository::TransferLibraryError::Forbidden) => Err((
            StatusCode::FORBIDDEN,
            "Only the library owner can transfer ownership".to_string(),
        )),
        Err(repository::TransferLibraryError::NotFound(msg)) => Err((StatusCode::NOT_FOUND, msg)),
        Err(repository::TransferLibraryError::Conflict(msg)) => Err((StatusCode::CONFLICT, msg)),
        Err(repository::TransferLibraryError::Database(err)) => {
            Err((StatusCode::INTERNAL_SERVER_ERROR, err.to_string()))
        }
    }
}

pub async fn get_library_duplicates(
    claims: Claims,
    State(pool): State<PgPool>,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<DuplicateGroup>>, StatusCode> {
    match repository::find_library_duplicates(&pool, id, claims.sub).await {
        Ok(groups) => Ok(Json(groups)),
        Err(sqlx::Error::RowNotFound) => Err(StatusCode::FORBIDDEN),
        Err(_) => Err(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_validation_accepts_object_and_rejects_invalid_payloads() {
        let valid = serde_json::json!({ "locale": "es", "theme": "sky" });
        assert!(validate_preferences_payload(&valid).is_ok());

        let array_payload = serde_json::json!(["es"]);
        assert_eq!(
            validate_preferences_payload(&array_payload).unwrap_err().0,
            StatusCode::BAD_REQUEST
        );

        let primitive_payload = serde_json::json!("es");
        assert_eq!(
            validate_preferences_payload(&primitive_payload)
                .unwrap_err()
                .0,
            StatusCode::BAD_REQUEST
        );

        let oversized = serde_json::json!({ "blob": "a".repeat(MAX_PREFERENCES_BYTES + 10) });
        assert_eq!(
            validate_preferences_payload(&oversized).unwrap_err().0,
            StatusCode::PAYLOAD_TOO_LARGE
        );
    }

    #[test]
    fn merge_preferences_preserves_top_level_and_device_buckets() {
        let initial = serde_json::json!({
            "locale": "es",
            "theme": "sky",
            "devices": {
                "desktop": {
                    "zoom_level": 100,
                    "column_sizes": { "title": 280, "authors": 180 }
                },
                "mobile": {
                    "zoom_level": 95,
                    "active_view": "table"
                }
            }
        });

        let patch_top = merge_preferences(
            initial,
            serde_json::json!({ "sort_by": "title", "sort_order": "asc" }),
        );
        assert_eq!(patch_top["locale"], "es");
        assert_eq!(patch_top["sort_by"], "title");
        assert_eq!(patch_top["devices"]["mobile"]["zoom_level"], 95);

        let patch_mobile = merge_preferences(
            patch_top,
            serde_json::json!({
                "devices": {
                    "mobile": { "active_view": "mosaic" }
                }
            }),
        );
        assert_eq!(patch_mobile["devices"]["mobile"]["zoom_level"], 95);
        assert_eq!(patch_mobile["devices"]["mobile"]["active_view"], "mosaic");
        assert_eq!(patch_mobile["devices"]["desktop"]["zoom_level"], 100);
        assert_eq!(
            patch_mobile["devices"]["desktop"]["column_sizes"]["title"],
            280
        );

        let reset_desktop_widths = merge_preferences(
            patch_mobile,
            serde_json::json!({
                "devices": {
                    "desktop": { "column_sizes": {} }
                }
            }),
        );
        assert_eq!(
            reset_desktop_widths["devices"]["desktop"]["column_sizes"],
            serde_json::json!({})
        );
        assert_eq!(
            reset_desktop_widths["devices"]["desktop"]["zoom_level"],
            100
        );
        assert_eq!(
            reset_desktop_widths["devices"]["mobile"]["active_view"],
            "mosaic"
        );
    }

    #[test]
    fn escapes_xml_text_without_double_escaping() {
        let escaped = escape_xml_text("A & B <tag> \"quote\" 'single'");
        assert_eq!(
            escaped,
            "A &amp; B &lt;tag&gt; &quot;quote&quot; &apos;single&apos;"
        );
    }

    #[test]
    fn sanitizes_xml_tags_to_valid_lowercase_names() {
        assert_eq!(sanitize_xml_tag("Publish Date"), "publish_date");
        assert_eq!(sanitize_xml_tag("Edición / Año"), "edici_n_a_o");
        assert_eq!(sanitize_xml_tag("1st Edition"), "field_1st_edition");
        assert_eq!(sanitize_xml_tag("A & B"), "a_b");
        assert_eq!(sanitize_xml_tag("   "), "field");
        assert_eq!(sanitize_xml_tag("-leading-dash"), "field_-leading-dash");
    }
}
