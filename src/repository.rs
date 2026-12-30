use crate::metadata_utils::clean_identifier;
use crate::models::{
    Book, BookFilterQuery, CreateBookDto, CreateLibraryDto, DuplicateBookSummary, DuplicateGroup,
    Library, LibraryMember, PaginatedBooks, QueryAST, ShareLibraryDto, TransferLibraryDto,
    UpdateBookPartialDto, UpdateLibraryDto, UserDto,
};
use sqlx::{PgPool, Postgres, QueryBuilder, Transaction};
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;

#[derive(Debug)]
pub enum LibraryMutationError {
    BadRequest(String),
    NotFound,
    Conflict(String),
    Database(sqlx::Error),
}

#[derive(Debug)]
pub enum ShareLibraryError {
    BadRequest(String),
    Forbidden,
    NotFound(String),
    Database(sqlx::Error),
}

#[derive(Debug)]
pub enum TransferLibraryError {
    BadRequest(String),
    Unauthorized,
    Forbidden,
    NotFound(String),
    Conflict(String),
    Database(sqlx::Error),
}

#[derive(Debug)]
pub enum DeleteLibraryError {
    BadRequest(String),
    Unauthorized,
    Forbidden,
    NotFound,
    Conflict(String),
    Database(sqlx::Error),
}

#[derive(Debug)]
pub enum DeleteAccountError {
    BadRequest(String),
    Unauthorized,
    NotFound,
    Database(sqlx::Error),
}

fn can_relinquish_owned_library(owned_count: usize) -> bool {
    owned_count > 1
}

async fn verify_user_password(
    pool: &PgPool,
    user_id: Uuid,
    password: &str,
) -> Result<Option<bool>, sqlx::Error> {
    let password_hash: Option<String> =
        sqlx::query_scalar("SELECT password_hash FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(pool)
            .await?;
    Ok(password_hash.map(|hash| crate::auth::verify_password(&hash, password)))
}

#[derive(Debug)]
pub enum BookMutationError {
    BadRequest(String),
    Forbidden(String),
    NotFound(String),
    Database(sqlx::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LibraryRole {
    Owner,
    Editor,
    Viewer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LibraryAccess {
    NotFound,
    Denied,
    Role(LibraryRole),
}

fn parse_library_role(role: &str) -> Option<LibraryRole> {
    match role.trim().to_ascii_lowercase().as_str() {
        "owner" => Some(LibraryRole::Owner),
        "editor" => Some(LibraryRole::Editor),
        "viewer" => Some(LibraryRole::Viewer),
        _ => None,
    }
}

fn can_write_books(role: Option<LibraryRole>) -> bool {
    matches!(role, Some(LibraryRole::Owner | LibraryRole::Editor))
}

fn authorize_patch_book(
    current_role: Option<LibraryRole>,
    target_role: Option<LibraryRole>,
    has_book_fields: bool,
    moves_library: bool,
) -> Result<(), &'static str> {
    if current_role.is_none() {
        return Err("You do not have access to this library");
    }
    if has_book_fields && !can_write_books(current_role) {
        return Err("Only library owners and editors can modify book details");
    }
    if moves_library && !can_write_books(target_role) {
        return Err("Only library owners and editors can move books into the target library");
    }
    Ok(())
}

async fn get_library_access<'e, E>(
    executor: E,
    library_id: Uuid,
    user_id: Uuid,
) -> Result<LibraryAccess, sqlx::Error>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let row: Option<Option<String>> = sqlx::query_scalar(
        "SELECT
            CASE
                WHEN l.owner_id = $2 THEN 'owner'
                ELSE lm.role
            END::TEXT
         FROM libraries l
         LEFT JOIN library_members lm ON lm.library_id = l.id AND lm.user_id = $2
         WHERE l.id = $1",
    )
    .bind(library_id)
    .bind(user_id)
    .fetch_optional(executor)
    .await?;

    Ok(match row {
        None => LibraryAccess::NotFound,
        Some(None) => LibraryAccess::Denied,
        Some(Some(role)) => parse_library_role(&role)
            .map(LibraryAccess::Role)
            .unwrap_or(LibraryAccess::Denied),
    })
}

fn is_unique_violation(error: &sqlx::Error) -> bool {
    matches!(
        error,
        sqlx::Error::Database(db_err) if db_err.code().as_deref() == Some("23505")
    )
}

pub async fn fetch_books(
    pool: &PgPool,
    query_params: BookFilterQuery,
    user_id: Uuid,
) -> Result<PaginatedBooks, sqlx::Error> {
    let mut query: QueryBuilder<Postgres> = QueryBuilder::new(
        "SELECT b.*, ubi.read_status, ubi.rating, ubi.personal_notes, ubi.reading_notes, ubi.date_started, ubi.date_finished \
         FROM books b \
         LEFT JOIN user_book_interactions ubi ON b.id = ubi.book_id AND ubi.user_id = ",
    );
    query.push_bind(user_id);
    query.push(" WHERE b.library_id IN (SELECT l.id FROM libraries l LEFT JOIN library_members lm ON l.id = lm.library_id WHERE l.owner_id = ");
    query.push_bind(user_id);
    query.push(" OR lm.user_id = ");
    query.push_bind(user_id);
    query.push(") ");

    let mut count_query: QueryBuilder<Postgres> = QueryBuilder::new(
        "SELECT COUNT(*) \
         FROM books b \
         LEFT JOIN user_book_interactions ubi ON b.id = ubi.book_id AND ubi.user_id = ",
    );
    count_query.push_bind(user_id);
    count_query.push(" WHERE b.library_id IN (SELECT l.id FROM libraries l LEFT JOIN library_members lm ON l.id = lm.library_id WHERE l.owner_id = ");
    count_query.push_bind(user_id);
    count_query.push(" OR lm.user_id = ");
    count_query.push_bind(user_id);
    count_query.push(") ");

    if let Some(lib_id) = query_params.library_id {
        query.push(" AND b.library_id = ");
        query.push_bind(lib_id);
        count_query.push(" AND b.library_id = ");
        count_query.push_bind(lib_id);
    }

    apply_filters(&query_params, &mut query);
    apply_filters(&query_params, &mut count_query);
    apply_sorting(&query_params, &mut query);

    if let Some(limit) = query_params.limit {
        query.push(" LIMIT ").push_bind(limit.clamp(1, 100000));
    }

    if let Some(offset) = query_params.offset {
        query.push(" OFFSET ").push_bind(offset.max(0));
    }

    let books = query.build_query_as::<Book>().fetch_all(pool).await?;
    let total_count: (i64,) = count_query.build_query_as().fetch_one(pool).await?;

    Ok(PaginatedBooks {
        data: books,
        total: total_count.0,
    })
}

pub async fn fetch_book_by_id(
    tx: &mut Transaction<'_, Postgres>,
    book_id: Uuid,
    user_id: Uuid,
) -> Result<Book, sqlx::Error> {
    let query = "
        SELECT b.*, ubi.read_status, ubi.rating, ubi.personal_notes, ubi.reading_notes, ubi.date_started, ubi.date_finished
        FROM books b
        LEFT JOIN user_book_interactions ubi ON b.id = ubi.book_id AND ubi.user_id = $1
        WHERE b.id = $2
    ";
    sqlx::query_as::<_, Book>(query)
        .bind(user_id)
        .bind(book_id)
        .fetch_one(&mut **tx)
        .await
}

pub fn apply_filters<'a>(
    query_params: &'a BookFilterQuery,
    query: &mut QueryBuilder<'a, Postgres>,
) {
    if let Some(query_str) = &query_params.query
        && let Ok(ast) = serde_json::from_str::<QueryAST>(query_str)
    {
        query.push(" AND (");
        build_query_recursive(&ast, query);
        query.push(")");
    }
}

pub fn apply_sorting<'a>(
    query_params: &'a BookFilterQuery,
    query: &mut QueryBuilder<'a, Postgres>,
) {
    let allowed_sort_columns = [
        "catalog_number",
        "title",
        "page_count",
        "rating",
        "publish_date",
        "created_at",
        "updated_at",
        "purchase_price",
        "authors",
        "publisher",
        "isbn_13",
        "location_room",
        "location_bookcase",
        "subtitle",
        "original_title",
        "translators",
        "illustrators",
        "original_publish_date",
        "isbn_10",
        "oclc_number",
        "open_library_id",
        "edition",
        "edition_number",
        "printing_number",
        "original_edition",
        "is_first_edition",
        "collection_name",
        "volume_in_collection",
        "series_name",
        "volume_in_series",
        "book_format",
        "dimension_length",
        "dimension_width",
        "dimension_depth",
        "weight",
        "language",
        "original_language",
        "subjects",
        "genres",
        "target_audience",
        "purchase_date",
        "store_or_vendor",
        "acquisition_type",
        "location_property",
        "location_shelf",
        "location_position",
        "condition_state",
        "read_status",
        "date_started",
        "date_finished",
        "is_loaned",
        "loaned_to",
        "loan_date",
        "expected_return_date",
        "description",
        "table_of_contents",
        "personal_notes",
        "reading_notes",
    ];

    let sort_col = query_params.sort_by.as_deref().unwrap_or("created_at");
    let final_sort_col = if allowed_sort_columns.contains(&sort_col) {
        sort_col
    } else {
        "created_at"
    };
    let prefix = if ["rating"].contains(&final_sort_col) {
        "ubi"
    } else {
        "b"
    };
    let order = if query_params.sort_order.as_deref() == Some("asc") {
        "ASC"
    } else {
        "DESC"
    };

    query.push(format!(
        " ORDER BY {}.{} {} NULLS LAST, b.id ASC ",
        prefix, final_sort_col, order
    ));
}

pub fn build_query_recursive(ast: &QueryAST, query: &mut QueryBuilder<Postgres>) {
    match ast {
        QueryAST::Condition {
            field,
            operator,
            value,
        } => apply_condition(field, operator, value, query),
        QueryAST::And { nodes } => {
            query.push("(");
            for (i, node) in nodes.iter().enumerate() {
                if i > 0 {
                    query.push(" AND ");
                }
                build_query_recursive(node, query);
            }
            query.push(")");
        }
        QueryAST::Or { nodes } => {
            query.push("(");
            for (i, node) in nodes.iter().enumerate() {
                if i > 0 {
                    query.push(" OR ");
                }
                build_query_recursive(node, query);
            }
            query.push(")");
        }
        QueryAST::Not { node } => {
            query.push("NOT (");
            build_query_recursive(node, query);
            query.push(")");
        }
    }
}

pub fn apply_condition(
    field: &str,
    operator: &str,
    value: &str,
    query: &mut QueryBuilder<Postgres>,
) {
    if field == "search" {
        let term = format!("%{}%", value);
        query
            .push(" (b.title ILIKE ")
            .push_bind(term.clone())
            .push(" OR b.original_title ILIKE ")
            .push_bind(term)
            .push(") ");
        return;
    }

    if field == "author" || field == "authors" {
        query
            .push(" array_to_string(b.authors, ', ') ILIKE ")
            .push_bind(format!("%{}%", value));
        return;
    }

    let ubi_fields = [
        "read_status",
        "rating",
        "personal_notes",
        "reading_notes",
        "date_started",
        "date_finished",
    ];
    let prefix = if ubi_fields.contains(&field) {
        "ubi"
    } else {
        "b"
    };
    let full_field = format!("{}.{}", prefix, field);

    let text_columns = [
        "title",
        "subtitle",
        "original_title",
        "publisher",
        "collection_name",
        "series_name",
        "description",
        "table_of_contents",
        "public_notes",
        "personal_notes",
        "reading_notes",
        "location_property",
        "location_room",
        "location_bookcase",
        "location_shelf",
        "loaned_to",
    ];
    let exact_string_columns = [
        "read_status",
        "book_format",
        "condition_state",
        "target_audience",
        "language",
        "original_language",
        "store_or_vendor",
        "acquisition_type",
        "isbn_13",
        "isbn_10",
        "oclc_number",
        "open_library_id",
        "edition",
        "original_edition",
    ];
    let int_columns = [
        "catalog_number",
        "page_count",
        "edition_number",
        "printing_number",
        "rating",
        "volume_in_collection",
        "volume_in_series",
        "location_position",
    ];
    let float_columns = [
        "purchase_price",
        "weight",
        "dimension_length",
        "dimension_width",
        "dimension_depth",
    ];
    let date_columns = [
        "publish_date",
        "original_publish_date",
        "purchase_date",
        "date_started",
        "date_finished",
        "loan_date",
        "expected_return_date",
        "created_at",
        "updated_at",
    ];
    let boolean_columns = ["is_first_edition", "is_loaned"];

    if text_columns.contains(&field) || exact_string_columns.contains(&field) {
        match operator {
            "_contains" => {
                query
                    .push(format!(" {} ILIKE ", full_field))
                    .push_bind(format!("%{}%", value));
            }
            "_contains_case" => {
                query
                    .push(format!(" {} LIKE ", full_field))
                    .push_bind(format!("%{}%", value));
            }
            "_starts" => {
                query
                    .push(format!(" {} ILIKE ", full_field))
                    .push_bind(format!("{}%", value));
            }
            "_starts_case" => {
                query
                    .push(format!(" {} LIKE ", full_field))
                    .push_bind(format!("{}%", value));
            }
            "_ends" => {
                query
                    .push(format!(" {} ILIKE ", full_field))
                    .push_bind(format!("%{}", value));
            }
            "_ends_case" => {
                query
                    .push(format!(" {} LIKE ", full_field))
                    .push_bind(format!("%{}", value));
            }
            "_exact" => {
                query
                    .push(format!(" {} = ", full_field))
                    .push_bind(value.to_string());
            }
            "_empty" => {
                if value == "true" {
                    query.push(format!(" ({} IS NULL OR {} = '') ", full_field, full_field));
                } else {
                    query.push(format!(
                        " ({} IS NOT NULL AND {} != '') ",
                        full_field, full_field
                    ));
                }
            }
            _ => {
                query
                    .push(format!(" {} ILIKE ", full_field))
                    .push_bind(format!("%{}%", value));
            }
        }
    } else if int_columns.contains(&field) {
        if let Ok(num_val) = value.parse::<i32>() {
            match operator {
                "_gt" => {
                    query.push(format!(" {} > ", full_field)).push_bind(num_val);
                }
                "_gte" => {
                    query
                        .push(format!(" {} >= ", full_field))
                        .push_bind(num_val);
                }
                "_lt" => {
                    query.push(format!(" {} < ", full_field)).push_bind(num_val);
                }
                "_lte" => {
                    query
                        .push(format!(" {} <= ", full_field))
                        .push_bind(num_val);
                }
                _ => {
                    query.push(format!(" {} = ", full_field)).push_bind(num_val);
                }
            }
        } else {
            query.push(" 1=0 ");
        }
    } else if float_columns.contains(&field) {
        if let Ok(num_val) = value.parse::<f32>() {
            match operator {
                "_gt" => {
                    query.push(format!(" {} > ", full_field)).push_bind(num_val);
                }
                "_gte" => {
                    query
                        .push(format!(" {} >= ", full_field))
                        .push_bind(num_val);
                }
                "_lt" => {
                    query.push(format!(" {} < ", full_field)).push_bind(num_val);
                }
                "_lte" => {
                    query
                        .push(format!(" {} <= ", full_field))
                        .push_bind(num_val);
                }
                _ => {
                    query.push(format!(" {} = ", full_field)).push_bind(num_val);
                }
            }
        } else {
            query.push(" 1=0 ");
        }
    } else if date_columns.contains(&field) {
        let mut parsed_date = chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").ok();

        if parsed_date.is_none()
            && value.len() == 4
            && let Ok(year) = value.parse::<i32>()
        {
            parsed_date = chrono::NaiveDate::from_ymd_opt(year, 1, 1);
        }

        if let Some(date_val) = parsed_date {
            match operator {
                "_gt" => {
                    query
                        .push(format!(" {} > ", full_field))
                        .push_bind(date_val);
                }
                "_gte" => {
                    query
                        .push(format!(" {} >= ", full_field))
                        .push_bind(date_val);
                }
                "_lt" => {
                    query
                        .push(format!(" {} < ", full_field))
                        .push_bind(date_val);
                }
                "_lte" => {
                    query
                        .push(format!(" {} <= ", full_field))
                        .push_bind(date_val);
                }
                _ => {
                    query
                        .push(format!(" {} = ", full_field))
                        .push_bind(date_val);
                }
            }
        } else if let Ok(datetime_val) = chrono::DateTime::parse_from_rfc3339(value) {
            match operator {
                "_gt" => {
                    query
                        .push(format!(" {} > ", full_field))
                        .push_bind(datetime_val.naive_utc());
                }
                "_gte" => {
                    query
                        .push(format!(" {} >= ", full_field))
                        .push_bind(datetime_val.naive_utc());
                }
                "_lt" => {
                    query
                        .push(format!(" {} < ", full_field))
                        .push_bind(datetime_val.naive_utc());
                }
                "_lte" => {
                    query
                        .push(format!(" {} <= ", full_field))
                        .push_bind(datetime_val.naive_utc());
                }
                _ => {
                    query
                        .push(format!(" {} = ", full_field))
                        .push_bind(datetime_val.naive_utc());
                }
            }
        } else {
            query.push(" 1=0 ");
        }
    } else if boolean_columns.contains(&field) {
        if value == "true" {
            query.push(format!(" {} = TRUE ", full_field));
        } else if value == "false" {
            query.push(format!(" {} = FALSE ", full_field));
        } else {
            query.push(" 1=0 ");
        }
    } else {
        query.push(" 1=1 ");
    }
}

pub async fn create_book(
    pool: &PgPool,
    payload: CreateBookDto,
    user_id: Uuid,
) -> Result<Book, BookMutationError> {
    let mut tx = pool.begin().await.map_err(BookMutationError::Database)?;

    let library_id = match payload.library_id {
        Some(id) => id,
        None => sqlx::query_scalar(
            "SELECT id FROM libraries WHERE owner_id = $1 ORDER BY created_at ASC LIMIT 1",
        )
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(BookMutationError::Database)?
        .ok_or_else(|| {
            BookMutationError::BadRequest("No library available for this user".to_string())
        })?,
    };

    match get_library_access(&mut *tx, library_id, user_id)
        .await
        .map_err(BookMutationError::Database)?
    {
        LibraryAccess::NotFound => {
            return Err(BookMutationError::NotFound("Library not found".to_string()));
        }
        LibraryAccess::Denied | LibraryAccess::Role(LibraryRole::Viewer) => {
            return Err(BookMutationError::Forbidden(
                "Only library owners and editors can add books to this library".to_string(),
            ));
        }
        LibraryAccess::Role(LibraryRole::Owner | LibraryRole::Editor) => {}
    }

    let book_id: Uuid = sqlx::query_scalar(
        r#"
        INSERT INTO books (
            library_id, isbn_13, isbn_10, open_library_id, oclc_number, title, subtitle, original_title,
            authors, translators, illustrators, publisher, publish_date, original_publish_date,
            edition, edition_number, printing_number, original_edition, is_first_edition, collection_name,
            volume_in_collection, series_name, volume_in_series, book_format, page_count,
            dimension_length, dimension_width, dimension_depth, weight, language, original_language, subjects, genres, target_audience,
            description, table_of_contents, cover_url, purchase_date, purchase_price,
            store_or_vendor, acquisition_type, location_property, location_room, location_bookcase,
            location_shelf, location_position, condition_state, public_notes, is_loaned, loaned_to,
            loan_date, expected_return_date
        ) VALUES (
            $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19,
            $20, $21, $22, $23, $24, $25, $26, $27, $28, $29, $30, $31, $32, $33, $34, $35, $36,
            $37, $38, $39, $40, $41, $42, $43, $44, $45, $46, $47, $48, $49, $50, $51, $52
        )
        RETURNING id
        "#,
    )
        .bind(library_id)
        .bind(&payload.isbn_13)
        .bind(&payload.isbn_10)
        .bind(&payload.open_library_id)
        .bind(&payload.oclc_number)
        .bind(&payload.title)
        .bind(&payload.subtitle)
        .bind(&payload.original_title)
        .bind(&payload.authors)
        .bind(&payload.translators)
        .bind(&payload.illustrators)
        .bind(&payload.publisher)
        .bind(payload.publish_date)
        .bind(payload.original_publish_date)
        .bind(&payload.edition)
        .bind(payload.edition_number)
        .bind(payload.printing_number)
        .bind(&payload.original_edition)
        .bind(payload.is_first_edition)
        .bind(&payload.collection_name)
        .bind(payload.volume_in_collection)
        .bind(&payload.series_name)
        .bind(payload.volume_in_series)
        .bind(&payload.book_format)
        .bind(payload.page_count)
        .bind(payload.dimension_length)
        .bind(payload.dimension_width)
        .bind(payload.dimension_depth)
        .bind(payload.weight)
        .bind(&payload.language)
        .bind(&payload.original_language)
        .bind(&payload.subjects)
        .bind(&payload.genres)
        .bind(&payload.target_audience)
        .bind(&payload.description)
        .bind(&payload.table_of_contents)
        .bind(&payload.cover_url)
        .bind(payload.purchase_date)
        .bind(payload.purchase_price)
        .bind(&payload.store_or_vendor)
        .bind(&payload.acquisition_type)
        .bind(&payload.location_property)
        .bind(&payload.location_room)
        .bind(&payload.location_bookcase)
        .bind(&payload.location_shelf)
        .bind(payload.location_position)
        .bind(&payload.condition_state)
        .bind(&payload.public_notes)
        .bind(payload.is_loaned)
        .bind(&payload.loaned_to)
        .bind(payload.loan_date)
        .bind(payload.expected_return_date)
        .fetch_one(&mut *tx)
        .await
        .map_err(BookMutationError::Database)?;

    sqlx::query(
        r#"
        INSERT INTO user_book_interactions (
            user_id, book_id, read_status, rating, personal_notes, reading_notes, date_started, date_finished
        ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
        "#,
    )
        .bind(user_id)
        .bind(book_id)
        .bind(payload.read_status.unwrap_or_else(|| "unread".to_string()))
        .bind(payload.rating)
        .bind(&payload.personal_notes)
        .bind(&payload.reading_notes)
        .bind(payload.date_started)
        .bind(payload.date_finished)
        .execute(&mut *tx)
        .await
        .map_err(BookMutationError::Database)?;

    let book = fetch_book_by_id(&mut tx, book_id, user_id)
        .await
        .map_err(BookMutationError::Database)?;
    tx.commit().await.map_err(BookMutationError::Database)?;

    Ok(book)
}

pub(crate) fn resolve_local_cover_path(
    base_dir: &std::path::Path,
    cover_url: &str,
) -> Option<std::path::PathBuf> {
    let rel = cover_url.strip_prefix("/static/")?;
    if rel.is_empty() || rel.contains('\\') {
        return None;
    }

    let mut path = base_dir.to_path_buf();
    for component in std::path::Path::new(rel).components() {
        match component {
            std::path::Component::Normal(part) => path.push(part),
            _ => return None,
        }
    }

    Some(path)
}

fn remove_local_cover_file_in(base_dir: &std::path::Path, cover_url: &str) {
    let Some(local_path) = resolve_local_cover_path(base_dir, cover_url) else {
        return;
    };
    let _ = std::fs::remove_file(&local_path);

    // Clean up empty sharded subdirectories without touching base_dir itself
    let mut current = local_path.parent();
    while let Some(dir) = current {
        if dir == base_dir {
            break;
        }
        if std::fs::remove_dir(dir).is_err() {
            break;
        }
        current = dir.parent();
    }
}

async fn remove_local_cover_if_unreferenced(pool: &PgPool, cover_url: &str) {
    if !cover_url.starts_with("/static/") {
        return;
    }
    let still_used: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM books WHERE cover_url = $1)")
            .bind(cover_url)
            .fetch_one(pool)
            .await
            .unwrap_or(true);
    if !still_used {
        remove_local_cover_file_in(std::path::Path::new("uploads"), cover_url);
    }
}

pub async fn delete_book(
    pool: &PgPool,
    book_id: Uuid,
    user_id: Uuid,
) -> Result<u64, BookMutationError> {
    let mut tx = pool.begin().await.map_err(BookMutationError::Database)?;

    let book_info: Option<(Uuid, Option<String>)> =
        sqlx::query_as("SELECT library_id, cover_url FROM books WHERE id = $1")
            .bind(book_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(BookMutationError::Database)?;

    let Some((library_id, cover_url)) = book_info else {
        return Err(BookMutationError::NotFound("Book not found".to_string()));
    };

    match get_library_access(&mut *tx, library_id, user_id)
        .await
        .map_err(BookMutationError::Database)?
    {
        LibraryAccess::Role(LibraryRole::Owner | LibraryRole::Editor) => {}
        _ => {
            return Err(BookMutationError::Forbidden(
                "Only library owners and editors can delete books".to_string(),
            ));
        }
    }

    let result = sqlx::query("DELETE FROM books WHERE id = $1")
        .bind(book_id)
        .execute(&mut *tx)
        .await
        .map_err(BookMutationError::Database)?;

    tx.commit().await.map_err(BookMutationError::Database)?;

    if result.rows_affected() > 0
        && let Some(cover_url) = cover_url
    {
        remove_local_cover_if_unreferenced(pool, &cover_url).await;
    }

    Ok(result.rows_affected())
}

pub async fn update_book(
    pool: &PgPool,
    book_id: Uuid,
    payload: CreateBookDto,
    user_id: Uuid,
) -> Result<Book, BookMutationError> {
    let mut tx = pool.begin().await.map_err(BookMutationError::Database)?;

    let existing: Option<(Uuid, Option<String>)> =
        sqlx::query_as("SELECT library_id, cover_url FROM books WHERE id = $1")
            .bind(book_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(BookMutationError::Database)?;

    let Some((current_library_id, previous_cover)) = existing else {
        return Err(BookMutationError::NotFound("Book not found".to_string()));
    };

    match get_library_access(&mut *tx, current_library_id, user_id)
        .await
        .map_err(BookMutationError::Database)?
    {
        LibraryAccess::Role(LibraryRole::Owner | LibraryRole::Editor) => {}
        _ => {
            return Err(BookMutationError::Forbidden(
                "Only library owners and editors can modify book details".to_string(),
            ));
        }
    }

    let target_library_id = payload.library_id.unwrap_or(current_library_id);
    if target_library_id != current_library_id {
        match get_library_access(&mut *tx, target_library_id, user_id)
            .await
            .map_err(BookMutationError::Database)?
        {
            LibraryAccess::NotFound => {
                return Err(BookMutationError::NotFound(
                    "Target library not found".to_string(),
                ));
            }
            LibraryAccess::Denied | LibraryAccess::Role(LibraryRole::Viewer) => {
                return Err(BookMutationError::Forbidden(
                    "Only library owners and editors can move books into the target library"
                        .to_string(),
                ));
            }
            LibraryAccess::Role(LibraryRole::Owner | LibraryRole::Editor) => {}
        }
    }

    let update_result = sqlx::query(
        r#"
        UPDATE books SET
            library_id = $1, isbn_13 = $2, isbn_10 = $3, open_library_id = $4, oclc_number = $5, title = $6,
            subtitle = $7, original_title = $8, authors = $9, translators = $10, illustrators = $11,
            publisher = $12, publish_date = $13, original_publish_date = $14, edition = $15, edition_number = $16,
            printing_number = $17, original_edition = $18, is_first_edition = $19, collection_name = $20,
            volume_in_collection = $21, series_name = $22, volume_in_series = $23, book_format = $24,
            page_count = $25, dimension_length = $26, dimension_width = $27, dimension_depth = $28, weight = $29, language = $30, original_language = $31,
            subjects = $32, genres = $33, target_audience = $34, description = $35, table_of_contents = $36,
            cover_url = $37, purchase_date = $38, purchase_price = $39, store_or_vendor = $40,
            acquisition_type = $41, location_property = $42, location_room = $43, location_bookcase = $44,
            location_shelf = $45, location_position = $46, condition_state = $47, public_notes = $48, is_loaned = $49,
            loaned_to = $50, loan_date = $51, expected_return_date = $52
        WHERE id = $53
        "#
    )
        .bind(target_library_id)
        .bind(&payload.isbn_13)
        .bind(&payload.isbn_10)
        .bind(&payload.open_library_id)
        .bind(&payload.oclc_number)
        .bind(&payload.title)
        .bind(&payload.subtitle)
        .bind(&payload.original_title)
        .bind(&payload.authors)
        .bind(&payload.translators)
        .bind(&payload.illustrators)
        .bind(&payload.publisher)
        .bind(payload.publish_date)
        .bind(payload.original_publish_date)
        .bind(&payload.edition)
        .bind(payload.edition_number)
        .bind(payload.printing_number)
        .bind(&payload.original_edition)
        .bind(payload.is_first_edition)
        .bind(&payload.collection_name)
        .bind(payload.volume_in_collection)
        .bind(&payload.series_name)
        .bind(payload.volume_in_series)
        .bind(&payload.book_format)
        .bind(payload.page_count)
        .bind(payload.dimension_length)
        .bind(payload.dimension_width)
        .bind(payload.dimension_depth)
        .bind(payload.weight)
        .bind(&payload.language)
        .bind(&payload.original_language)
        .bind(&payload.subjects)
        .bind(&payload.genres)
        .bind(&payload.target_audience)
        .bind(&payload.description)
        .bind(&payload.table_of_contents)
        .bind(&payload.cover_url)
        .bind(payload.purchase_date)
        .bind(payload.purchase_price)
        .bind(&payload.store_or_vendor)
        .bind(&payload.acquisition_type)
        .bind(&payload.location_property)
        .bind(&payload.location_room)
        .bind(&payload.location_bookcase)
        .bind(&payload.location_shelf)
        .bind(payload.location_position)
        .bind(&payload.condition_state)
        .bind(&payload.public_notes)
        .bind(payload.is_loaned)
        .bind(&payload.loaned_to)
        .bind(payload.loan_date)
        .bind(payload.expected_return_date)
        .bind(book_id)
        .execute(&mut *tx)
        .await
        .map_err(BookMutationError::Database)?;

    if update_result.rows_affected() == 0 {
        return Err(BookMutationError::NotFound("Book not found".to_string()));
    }

    sqlx::query(
        r#"
        INSERT INTO user_book_interactions (user_id, book_id, read_status, rating, personal_notes, reading_notes, date_started, date_finished)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
        ON CONFLICT (user_id, book_id) DO UPDATE SET
            read_status = EXCLUDED.read_status,
            rating = EXCLUDED.rating,
            personal_notes = EXCLUDED.personal_notes,
            reading_notes = EXCLUDED.reading_notes,
            date_started = EXCLUDED.date_started,
            date_finished = EXCLUDED.date_finished
        "#
    )
        .bind(user_id)
        .bind(book_id)
        .bind(payload.read_status.unwrap_or_else(|| "unread".to_string()))
        .bind(payload.rating)
        .bind(&payload.personal_notes)
        .bind(&payload.reading_notes)
        .bind(payload.date_started)
        .bind(payload.date_finished)
        .execute(&mut *tx)
        .await
        .map_err(BookMutationError::Database)?;

    let book = fetch_book_by_id(&mut tx, book_id, user_id)
        .await
        .map_err(BookMutationError::Database)?;
    tx.commit().await.map_err(BookMutationError::Database)?;

    if let Some(old_cover) = previous_cover
        && payload.cover_url.as_deref() != Some(old_cover.as_str())
    {
        remove_local_cover_if_unreferenced(pool, &old_cover).await;
    }

    Ok(book)
}

pub async fn delete_books_batch(
    pool: &PgPool,
    book_ids: Vec<Uuid>,
    user_id: Uuid,
) -> Result<u64, BookMutationError> {
    if book_ids.is_empty() {
        return Ok(0);
    }

    let mut tx = pool.begin().await.map_err(BookMutationError::Database)?;

    let rows: Vec<(Uuid, Uuid, Option<String>)> =
        sqlx::query_as("SELECT id, library_id, cover_url FROM books WHERE id = ANY($1)")
            .bind(&book_ids)
            .fetch_all(&mut *tx)
            .await
            .map_err(BookMutationError::Database)?;

    if rows.is_empty() {
        return Err(BookMutationError::NotFound("No books found".to_string()));
    }

    let distinct_libraries: HashSet<Uuid> = rows.iter().map(|(_, lib_id, _)| *lib_id).collect();
    for lib_id in distinct_libraries {
        match get_library_access(&mut *tx, lib_id, user_id)
            .await
            .map_err(BookMutationError::Database)?
        {
            LibraryAccess::Role(LibraryRole::Owner | LibraryRole::Editor) => {}
            _ => {
                return Err(BookMutationError::Forbidden(
                    "Only library owners and editors can delete these books".to_string(),
                ));
            }
        }
    }

    let matched_ids: Vec<Uuid> = rows.iter().map(|(id, _, _)| *id).collect();
    let result = sqlx::query("DELETE FROM books WHERE id = ANY($1)")
        .bind(&matched_ids)
        .execute(&mut *tx)
        .await
        .map_err(BookMutationError::Database)?;

    tx.commit().await.map_err(BookMutationError::Database)?;

    if result.rows_affected() > 0 {
        for (_, _, cover_url) in rows {
            if let Some(cover_url) = cover_url {
                remove_local_cover_if_unreferenced(pool, &cover_url).await;
            }
        }
    }

    Ok(result.rows_affected())
}

pub async fn fetch_all_for_export(
    pool: &PgPool,
    query_params: &BookFilterQuery,
    specific_ids: Option<Vec<Uuid>>,
    user_id: Uuid,
) -> Result<Vec<Book>, sqlx::Error> {
    let mut query: QueryBuilder<Postgres> = QueryBuilder::new(
        "SELECT b.*, ubi.read_status, ubi.rating, ubi.personal_notes, ubi.reading_notes, ubi.date_started, ubi.date_finished \
         FROM books b \
         LEFT JOIN user_book_interactions ubi ON b.id = ubi.book_id AND ubi.user_id = ",
    );
    query.push_bind(user_id);
    query.push(" WHERE b.library_id IN (SELECT l.id FROM libraries l LEFT JOIN library_members lm ON l.id = lm.library_id WHERE l.owner_id = ");
    query.push_bind(user_id);
    query.push(" OR lm.user_id = ");
    query.push_bind(user_id);
    query.push(") ");

    if let Some(ids) = specific_ids {
        if !ids.is_empty() {
            query.push(" AND b.id = ANY(");
            query.push_bind(ids);
            query.push(") ");
        } else {
            query.push(" AND 1=0 ");
        }
    } else {
        apply_filters(query_params, &mut query);
    }

    apply_sorting(query_params, &mut query);

    query.build_query_as::<Book>().fetch_all(pool).await
}

pub async fn patch_book(
    pool: &PgPool,
    book_id: Uuid,
    payload: UpdateBookPartialDto,
    user_id: Uuid,
) -> Result<Book, BookMutationError> {
    let mut tx = pool.begin().await.map_err(BookMutationError::Database)?;

    let existing: Option<(Uuid, Option<String>)> =
        sqlx::query_as("SELECT library_id, cover_url FROM books WHERE id = $1")
            .bind(book_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(BookMutationError::Database)?;

    let Some((current_library_id, previous_cover)) = existing else {
        return Err(BookMutationError::NotFound("Book not found".to_string()));
    };

    let moves_library = payload
        .library_id
        .is_some_and(|id| id != current_library_id);

    let mut query = QueryBuilder::new("UPDATE books SET ");
    let mut has_book_fields = false;

    macro_rules! bind_book_field {
        ($field:ident, $col:expr) => {
            if let Some(ref val) = payload.$field {
                if has_book_fields {
                    query.push(", ");
                }
                query.push(concat!($col, " = ")).push_bind(val);
                has_book_fields = true;
            }
        };
    }

    bind_book_field!(library_id, "library_id");
    bind_book_field!(title, "title");
    bind_book_field!(subtitle, "subtitle");
    bind_book_field!(original_title, "original_title");
    bind_book_field!(authors, "authors");
    bind_book_field!(translators, "translators");
    bind_book_field!(illustrators, "illustrators");
    bind_book_field!(publisher, "publisher");
    bind_book_field!(publish_date, "publish_date");
    bind_book_field!(original_publish_date, "original_publish_date");
    bind_book_field!(edition, "edition");
    bind_book_field!(edition_number, "edition_number");
    bind_book_field!(printing_number, "printing_number");
    bind_book_field!(original_edition, "original_edition");
    bind_book_field!(is_first_edition, "is_first_edition");
    bind_book_field!(collection_name, "collection_name");
    bind_book_field!(volume_in_collection, "volume_in_collection");
    bind_book_field!(series_name, "series_name");
    bind_book_field!(volume_in_series, "volume_in_series");
    bind_book_field!(book_format, "book_format");
    bind_book_field!(page_count, "page_count");
    bind_book_field!(dimension_length, "dimension_length");
    bind_book_field!(dimension_width, "dimension_width");
    bind_book_field!(dimension_depth, "dimension_depth");
    bind_book_field!(weight, "weight");
    bind_book_field!(language, "language");
    bind_book_field!(original_language, "original_language");
    bind_book_field!(subjects, "subjects");
    bind_book_field!(genres, "genres");
    bind_book_field!(target_audience, "target_audience");
    bind_book_field!(description, "description");
    bind_book_field!(table_of_contents, "table_of_contents");
    bind_book_field!(cover_url, "cover_url");
    bind_book_field!(purchase_date, "purchase_date");
    bind_book_field!(purchase_price, "purchase_price");
    bind_book_field!(store_or_vendor, "store_or_vendor");
    bind_book_field!(acquisition_type, "acquisition_type");
    bind_book_field!(location_property, "location_property");
    bind_book_field!(location_room, "location_room");
    bind_book_field!(location_bookcase, "location_bookcase");
    bind_book_field!(location_shelf, "location_shelf");
    bind_book_field!(location_position, "location_position");
    bind_book_field!(condition_state, "condition_state");
    bind_book_field!(public_notes, "public_notes");
    bind_book_field!(is_loaned, "is_loaned");
    bind_book_field!(loaned_to, "loaned_to");
    bind_book_field!(loan_date, "loan_date");
    bind_book_field!(expected_return_date, "expected_return_date");

    let current_role = match get_library_access(&mut *tx, current_library_id, user_id)
        .await
        .map_err(BookMutationError::Database)?
    {
        LibraryAccess::Role(role) => Some(role),
        LibraryAccess::NotFound | LibraryAccess::Denied => None,
    };

    let target_role = if moves_library {
        let target_id = payload.library_id.unwrap_or(current_library_id);
        match get_library_access(&mut *tx, target_id, user_id)
            .await
            .map_err(BookMutationError::Database)?
        {
            LibraryAccess::NotFound => {
                return Err(BookMutationError::NotFound(
                    "Target library not found".to_string(),
                ));
            }
            LibraryAccess::Role(role) => Some(role),
            LibraryAccess::Denied => None,
        }
    } else {
        None
    };

    authorize_patch_book(current_role, target_role, has_book_fields, moves_library)
        .map_err(|msg| BookMutationError::Forbidden(msg.to_string()))?;

    if has_book_fields {
        query
            .push(", updated_at = NOW() WHERE id = ")
            .push_bind(book_id);
        query
            .build()
            .execute(&mut *tx)
            .await
            .map_err(BookMutationError::Database)?;
    } else {
        drop(query);
    }

    let has_ubi_fields = payload.read_status.is_some()
        || payload.rating.is_some()
        || payload.personal_notes.is_some()
        || payload.reading_notes.is_some()
        || payload.date_started.is_some()
        || payload.date_finished.is_some();

    if has_ubi_fields {
        sqlx::query(
            r#"
            INSERT INTO user_book_interactions (
                user_id, book_id, read_status, rating, personal_notes, reading_notes, date_started, date_finished
            ) VALUES (
                $1, $2, COALESCE($3, 'unread'), $4, $5, $6, $7, $8
            )
            ON CONFLICT (user_id, book_id) DO UPDATE SET
                read_status = COALESCE($3, user_book_interactions.read_status),
                rating = COALESCE($4, user_book_interactions.rating),
                personal_notes = COALESCE($5, user_book_interactions.personal_notes),
                reading_notes = COALESCE($6, user_book_interactions.reading_notes),
                date_started = COALESCE($7, user_book_interactions.date_started),
                date_finished = COALESCE($8, user_book_interactions.date_finished)
            "#,
        )
        .bind(user_id)
        .bind(book_id)
        .bind(&payload.read_status)
        .bind(payload.rating)
        .bind(&payload.personal_notes)
        .bind(&payload.reading_notes)
        .bind(payload.date_started)
        .bind(payload.date_finished)
        .execute(&mut *tx)
        .await
        .map_err(BookMutationError::Database)?;
    }

    let book = fetch_book_by_id(&mut tx, book_id, user_id)
        .await
        .map_err(BookMutationError::Database)?;
    tx.commit().await.map_err(BookMutationError::Database)?;

    if payload.cover_url.is_some()
        && let Some(old_cover) = previous_cover
        && payload.cover_url.as_deref() != Some(old_cover.as_str())
    {
        remove_local_cover_if_unreferenced(pool, &old_cover).await;
    }

    Ok(book)
}

pub async fn fetch_autocomplete_suggestions(
    pool: &PgPool,
    field: &str,
    q: &str,
    limit: Option<i64>,
    user_id: Uuid,
) -> Result<Vec<String>, sqlx::Error> {
    let limit_val = limit.unwrap_or(10);

    let allowed_scalar_fields = [
        "publisher",
        "collection_name",
        "series_name",
        "language",
        "original_language",
        "book_format",
        "store_or_vendor",
        "acquisition_type",
        "title",
        "subtitle",
        "original_title",
        "condition_state",
        "location_property",
        "location_room",
        "location_bookcase",
        "location_shelf",
        "location_position",
    ];
    let allowed_array_fields = [
        "authors",
        "translators",
        "illustrators",
        "subjects",
        "genres",
    ];

    let mut query = QueryBuilder::new("");

    if allowed_scalar_fields.contains(&field) {
        query.push("SELECT field_val FROM (SELECT ");
        query.push(field);
        query.push(" as field_val, count(");
        query.push(field);
        query.push(") as c FROM books WHERE library_id IN (SELECT l.id FROM libraries l LEFT JOIN library_members lm ON l.id = lm.library_id WHERE l.owner_id = ");
        query.push_bind(user_id);
        query.push(" OR lm.user_id = ");
        query.push_bind(user_id);
        query.push(") AND ");
        query.push(field);
        query.push(" IS NOT NULL AND ");
        query.push(field);
        query.push(" != '' AND ");
        query.push(field);
        query.push(" ILIKE ");
        query.push_bind(format!("%{}%", q));
        query.push(" GROUP BY ");
        query.push(field);
        query.push(" ORDER BY c DESC LIMIT ");
        query.push_bind(limit_val);
        query.push(") sub ORDER BY field_val ASC");

        let result: Vec<String> = query.build_query_scalar().fetch_all(pool).await?;
        Ok(result)
    } else if allowed_array_fields.contains(&field) {
        query.push("SELECT unnest_val FROM (SELECT unnest_val, count(unnest_val) as c FROM (SELECT unnest(");
        query.push(field);
        query.push(") as unnest_val FROM books WHERE library_id IN (SELECT l.id FROM libraries l LEFT JOIN library_members lm ON l.id = lm.library_id WHERE l.owner_id = ");
        query.push_bind(user_id);
        query.push(" OR lm.user_id = ");
        query.push_bind(user_id);
        query.push(")) as unnested WHERE unnest_val ILIKE ");
        query.push_bind(format!("%{}%", q));
        query.push(" GROUP BY unnest_val ORDER BY c DESC LIMIT ");
        query.push_bind(limit_val);
        query.push(") sub ORDER BY unnest_val ASC");

        let result: Vec<String> = query.build_query_scalar().fetch_all(pool).await?;
        Ok(result)
    } else {
        Ok(vec![])
    }
}

async fn fetch_library_for_user<'e, E>(
    executor: E,
    library_id: Uuid,
    user_id: Uuid,
) -> Result<Library, sqlx::Error>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    sqlx::query_as::<_, Library>(
        "SELECT
            l.id,
            l.name,
            l.description,
            l.owner_id,
            owner.username AS owner_username,
            CASE
                WHEN l.owner_id = $1 THEN 'owner'
                ELSE COALESCE(lm.role, 'viewer')
            END::TEXT AS role,
            (SELECT COUNT(*)::BIGINT FROM books b WHERE b.library_id = l.id) AS book_count,
            l.created_at,
            l.updated_at
         FROM libraries l
         JOIN users owner ON owner.id = l.owner_id
         LEFT JOIN library_members lm ON lm.library_id = l.id AND lm.user_id = $1
         WHERE l.id = $2 AND (l.owner_id = $1 OR lm.user_id = $1)",
    )
    .bind(user_id)
    .bind(library_id)
    .fetch_one(executor)
    .await
}

pub async fn get_libraries(pool: &PgPool, user_id: Uuid) -> Result<Vec<Library>, sqlx::Error> {
    sqlx::query_as::<_, Library>(
        "SELECT
            l.id,
            l.name,
            l.description,
            l.owner_id,
            owner.username AS owner_username,
            CASE
                WHEN l.owner_id = $1 THEN 'owner'
                ELSE COALESCE(lm.role, 'viewer')
            END::TEXT AS role,
            (SELECT COUNT(*)::BIGINT FROM books b WHERE b.library_id = l.id) AS book_count,
            l.created_at,
            l.updated_at
         FROM libraries l
         JOIN users owner ON owner.id = l.owner_id
         LEFT JOIN library_members lm ON lm.library_id = l.id AND lm.user_id = $1
         WHERE l.owner_id = $1 OR lm.user_id = $1
         ORDER BY (l.owner_id = $1) DESC, l.created_at ASC",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await
}

pub async fn create_library(
    pool: &PgPool,
    payload: CreateLibraryDto,
    user_id: Uuid,
) -> Result<Library, LibraryMutationError> {
    let name = payload.name.trim();
    if name.is_empty() {
        return Err(LibraryMutationError::BadRequest(
            "Library name cannot be empty".to_string(),
        ));
    }

    let description = payload
        .description
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty());

    let library_id: Uuid = sqlx::query_scalar(
        "INSERT INTO libraries (name, description, owner_id)
         VALUES ($1, $2, $3)
         RETURNING id",
    )
    .bind(name)
    .bind(description)
    .bind(user_id)
    .fetch_one(pool)
    .await
    .map_err(|error| {
        if is_unique_violation(&error) {
            LibraryMutationError::Conflict("A library with this name already exists".to_string())
        } else {
            LibraryMutationError::Database(error)
        }
    })?;

    fetch_library_for_user(pool, library_id, user_id)
        .await
        .map_err(LibraryMutationError::Database)
}

pub async fn update_library(
    pool: &PgPool,
    library_id: Uuid,
    payload: UpdateLibraryDto,
    user_id: Uuid,
) -> Result<Library, LibraryMutationError> {
    let name = match payload.name {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() {
                return Err(LibraryMutationError::BadRequest(
                    "Library name cannot be empty".to_string(),
                ));
            }
            Some(trimmed)
        }
        None => None,
    };

    let description = payload.description.map(|d| d.trim().to_string());

    let updated_id: Option<Uuid> = sqlx::query_scalar(
        "UPDATE libraries SET
            name = COALESCE($1, name),
            description = COALESCE($2, description),
            updated_at = NOW()
         WHERE id = $3 AND owner_id = $4
         RETURNING id",
    )
    .bind(name)
    .bind(description)
    .bind(library_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| {
        if is_unique_violation(&error) {
            LibraryMutationError::Conflict("A library with this name already exists".to_string())
        } else {
            LibraryMutationError::Database(error)
        }
    })?;

    match updated_id {
        Some(id) => fetch_library_for_user(pool, id, user_id)
            .await
            .map_err(LibraryMutationError::Database),
        None => Err(LibraryMutationError::NotFound),
    }
}

pub async fn delete_library(
    pool: &PgPool,
    library_id: Uuid,
    user_id: Uuid,
    password: &str,
) -> Result<(), DeleteLibraryError> {
    if password.is_empty() {
        return Err(DeleteLibraryError::BadRequest(
            "Password confirmation is required".to_string(),
        ));
    }

    match verify_user_password(pool, user_id, password)
        .await
        .map_err(DeleteLibraryError::Database)?
    {
        Some(true) => {}
        Some(false) | None => return Err(DeleteLibraryError::Unauthorized),
    }

    let mut tx = pool.begin().await.map_err(DeleteLibraryError::Database)?;

    // Lock all libraries owned by the user in deterministic order to avoid deadlocks with concurrent mutations
    let owned_ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM libraries WHERE owner_id = $1 ORDER BY id FOR UPDATE")
            .bind(user_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(DeleteLibraryError::Database)?;

    if !owned_ids.contains(&library_id) {
        let existing_owner: Option<Uuid> =
            sqlx::query_scalar("SELECT owner_id FROM libraries WHERE id = $1")
                .bind(library_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(DeleteLibraryError::Database)?;
        return match existing_owner {
            None => Err(DeleteLibraryError::NotFound),
            Some(_) => Err(DeleteLibraryError::Forbidden),
        };
    }

    if !can_relinquish_owned_library(owned_ids.len()) {
        return Err(DeleteLibraryError::Conflict(
            "Cannot delete your only owned library".to_string(),
        ));
    }

    let cover_urls: Vec<String> = sqlx::query_scalar(
        "SELECT cover_url FROM books WHERE library_id = $1 AND cover_url LIKE '/static/%'",
    )
    .bind(library_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(DeleteLibraryError::Database)?;

    sqlx::query("DELETE FROM libraries WHERE id = $1 AND owner_id = $2")
        .bind(library_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(DeleteLibraryError::Database)?;

    tx.commit().await.map_err(DeleteLibraryError::Database)?;

    for cover_url in cover_urls {
        remove_local_cover_if_unreferenced(pool, &cover_url).await;
    }

    Ok(())
}

pub async fn delete_user_account(
    pool: &PgPool,
    user_id: Uuid,
    password: &str,
) -> Result<(), DeleteAccountError> {
    if password.is_empty() {
        return Err(DeleteAccountError::BadRequest(
            "Password confirmation is required".to_string(),
        ));
    }

    match verify_user_password(pool, user_id, password)
        .await
        .map_err(DeleteAccountError::Database)?
    {
        None => return Err(DeleteAccountError::NotFound),
        Some(false) => return Err(DeleteAccountError::Unauthorized),
        Some(true) => {}
    }

    let mut tx = pool.begin().await.map_err(DeleteAccountError::Database)?;

    let cover_urls: Vec<String> = sqlx::query_scalar(
        "SELECT b.cover_url
         FROM books b
         JOIN libraries l ON l.id = b.library_id
         WHERE l.owner_id = $1 AND b.cover_url LIKE '/static/%'",
    )
    .bind(user_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(DeleteAccountError::Database)?;

    let result = sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(DeleteAccountError::Database)?;

    if result.rows_affected() == 0 {
        return Err(DeleteAccountError::NotFound);
    }

    tx.commit().await.map_err(DeleteAccountError::Database)?;

    for cover_url in cover_urls {
        remove_local_cover_if_unreferenced(pool, &cover_url).await;
    }

    Ok(())
}

pub async fn get_library_members(
    pool: &PgPool,
    library_id: Uuid,
    requester_id: Uuid,
) -> Result<Vec<LibraryMember>, sqlx::Error> {
    let is_authorized = check_library_permission(
        pool,
        library_id,
        requester_id,
        vec!["owner", "editor", "viewer"],
    )
    .await?;
    if !is_authorized {
        return Err(sqlx::Error::RowNotFound);
    }

    sqlx::query_as::<_, LibraryMember>(
        "SELECT library_id, user_id, role, created_at, username
         FROM (
             SELECT l.id AS library_id, u.id AS user_id, 'owner'::TEXT AS role, l.created_at, u.username
             FROM libraries l
             JOIN users u ON u.id = l.owner_id
             WHERE l.id = $1
             UNION ALL
             SELECT lm.library_id, lm.user_id, lm.role::TEXT AS role, lm.created_at, u.username
             FROM library_members lm
             JOIN users u ON lm.user_id = u.id
             WHERE lm.library_id = $1
               AND lm.user_id <> (SELECT owner_id FROM libraries WHERE id = $1)
         ) members
         ORDER BY (role = 'owner') DESC, LOWER(username) ASC, username ASC",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await
}

pub async fn add_library_member(
    pool: &PgPool,
    library_id: Uuid,
    payload: ShareLibraryDto,
    owner_id: Uuid,
) -> Result<LibraryMember, ShareLibraryError> {
    let role = payload.role.trim().to_ascii_lowercase();
    if role != "editor" && role != "viewer" {
        return Err(ShareLibraryError::BadRequest(
            "Role must be 'editor' or 'viewer'".to_string(),
        ));
    }

    let username = payload.username.trim();
    if username.is_empty() {
        return Err(ShareLibraryError::BadRequest(
            "Username cannot be empty".to_string(),
        ));
    }

    let lib_owner_id: Option<Uuid> =
        sqlx::query_scalar("SELECT owner_id FROM libraries WHERE id = $1")
            .bind(library_id)
            .fetch_optional(pool)
            .await
            .map_err(ShareLibraryError::Database)?;

    let lib_owner_id = match lib_owner_id {
        Some(id) => id,
        None => return Err(ShareLibraryError::NotFound("Library not found".to_string())),
    };
    if lib_owner_id != owner_id {
        return Err(ShareLibraryError::Forbidden);
    }

    let target_user: Option<UserDto> = sqlx::query_as::<_, UserDto>(
        "SELECT id, username FROM users WHERE LOWER(BTRIM(username)) = LOWER(BTRIM($1))",
    )
    .bind(username)
    .fetch_optional(pool)
    .await
    .map_err(ShareLibraryError::Database)?;

    let target_user = match target_user {
        Some(user) => user,
        None => return Err(ShareLibraryError::NotFound("User not found".to_string())),
    };
    if target_user.id == lib_owner_id {
        return Err(ShareLibraryError::BadRequest(
            "Cannot share a library with its owner".to_string(),
        ));
    }

    sqlx::query_as::<_, LibraryMember>(
        "INSERT INTO library_members (library_id, user_id, role)
         VALUES ($1, $2, $3)
         ON CONFLICT (library_id, user_id) DO UPDATE SET role = EXCLUDED.role
         RETURNING library_id, user_id, role::TEXT AS role, created_at, $4 AS username",
    )
    .bind(library_id)
    .bind(target_user.id)
    .bind(role)
    .bind(target_user.username)
    .fetch_one(pool)
    .await
    .map_err(ShareLibraryError::Database)
}

pub async fn remove_library_member(
    pool: &PgPool,
    library_id: Uuid,
    target_user_id: Uuid,
    requester_id: Uuid,
) -> Result<u64, ShareLibraryError> {
    let lib_owner_id: Option<Uuid> =
        sqlx::query_scalar("SELECT owner_id FROM libraries WHERE id = $1")
            .bind(library_id)
            .fetch_optional(pool)
            .await
            .map_err(ShareLibraryError::Database)?;

    let lib_owner_id = match lib_owner_id {
        Some(id) => id,
        None => return Err(ShareLibraryError::NotFound("Library not found".to_string())),
    };

    let is_owner = lib_owner_id == requester_id;
    let is_self_leave = requester_id == target_user_id && target_user_id != lib_owner_id;
    if !is_owner && !is_self_leave {
        return Err(ShareLibraryError::Forbidden);
    }
    if target_user_id == lib_owner_id {
        return Err(ShareLibraryError::BadRequest(
            "Library owner cannot be removed; transfer ownership or delete the library instead"
                .to_string(),
        ));
    }

    let result = sqlx::query("DELETE FROM library_members WHERE library_id = $1 AND user_id = $2")
        .bind(library_id)
        .bind(target_user_id)
        .execute(pool)
        .await
        .map_err(ShareLibraryError::Database)?;
    Ok(result.rows_affected())
}

pub async fn transfer_library_ownership(
    pool: &PgPool,
    library_id: Uuid,
    payload: TransferLibraryDto,
    requester_id: Uuid,
) -> Result<Library, TransferLibraryError> {
    let target_username = payload.target_username.trim();
    if target_username.is_empty() {
        return Err(TransferLibraryError::BadRequest(
            "Target username cannot be empty".to_string(),
        ));
    }
    if payload.password.is_empty() {
        return Err(TransferLibraryError::BadRequest(
            "Password confirmation is required".to_string(),
        ));
    }

    match verify_user_password(pool, requester_id, &payload.password)
        .await
        .map_err(TransferLibraryError::Database)?
    {
        Some(true) => {}
        Some(false) | None => return Err(TransferLibraryError::Unauthorized),
    }

    let mut tx = pool.begin().await.map_err(TransferLibraryError::Database)?;

    let owned_ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM libraries WHERE owner_id = $1 ORDER BY id FOR UPDATE")
            .bind(requester_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(TransferLibraryError::Database)?;

    if !owned_ids.contains(&library_id) {
        let existing_owner: Option<Uuid> =
            sqlx::query_scalar("SELECT owner_id FROM libraries WHERE id = $1")
                .bind(library_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(TransferLibraryError::Database)?;
        return match existing_owner {
            None => Err(TransferLibraryError::NotFound(
                "Library not found".to_string(),
            )),
            Some(_) => Err(TransferLibraryError::Forbidden),
        };
    }

    if !can_relinquish_owned_library(owned_ids.len()) {
        return Err(TransferLibraryError::Conflict(
            "Cannot transfer your only owned library".to_string(),
        ));
    }

    let target_user: Option<UserDto> = sqlx::query_as::<_, UserDto>(
        "SELECT id, username FROM users WHERE LOWER(BTRIM(username)) = LOWER(BTRIM($1))",
    )
    .bind(target_username)
    .fetch_optional(&mut *tx)
    .await
    .map_err(TransferLibraryError::Database)?;

    let target_user = match target_user {
        Some(user) => user,
        None => {
            return Err(TransferLibraryError::NotFound(
                "Target user not found".to_string(),
            ));
        }
    };
    if target_user.id == requester_id {
        return Err(TransferLibraryError::BadRequest(
            "Cannot transfer a library to yourself".to_string(),
        ));
    }

    sqlx::query("UPDATE libraries SET owner_id = $1, updated_at = NOW() WHERE id = $2")
        .bind(target_user.id)
        .bind(library_id)
        .execute(&mut *tx)
        .await
        .map_err(|error| {
            if is_unique_violation(&error) {
                TransferLibraryError::Conflict(
                    "Target user already owns a library with this name".to_string(),
                )
            } else {
                TransferLibraryError::Database(error)
            }
        })?;

    sqlx::query("DELETE FROM library_members WHERE library_id = $1 AND user_id = $2")
        .bind(library_id)
        .bind(target_user.id)
        .execute(&mut *tx)
        .await
        .map_err(TransferLibraryError::Database)?;

    if payload.keep_previous_owner_as_editor {
        sqlx::query(
            "INSERT INTO library_members (library_id, user_id, role)
             VALUES ($1, $2, 'editor')
             ON CONFLICT (library_id, user_id) DO UPDATE SET role = 'editor'",
        )
        .bind(library_id)
        .bind(requester_id)
        .execute(&mut *tx)
        .await
        .map_err(TransferLibraryError::Database)?;
    } else {
        sqlx::query("DELETE FROM library_members WHERE library_id = $1 AND user_id = $2")
            .bind(library_id)
            .bind(requester_id)
            .execute(&mut *tx)
            .await
            .map_err(TransferLibraryError::Database)?;
    }

    let library = fetch_library_for_user(&mut *tx, library_id, target_user.id)
        .await
        .map_err(TransferLibraryError::Database)?;

    tx.commit().await.map_err(TransferLibraryError::Database)?;
    Ok(library)
}

pub fn group_duplicate_books(books: Vec<DuplicateBookSummary>) -> Vec<DuplicateGroup> {
    let mut by_isbn13: BTreeMap<String, Vec<DuplicateBookSummary>> = BTreeMap::new();
    let mut by_isbn10: BTreeMap<String, Vec<DuplicateBookSummary>> = BTreeMap::new();
    let mut by_title_author: BTreeMap<String, Vec<DuplicateBookSummary>> = BTreeMap::new();

    for book in books {
        if let Some(raw_isbn13) = book.isbn_13.as_deref() {
            let normalized = clean_identifier(raw_isbn13);
            if !normalized.is_empty() {
                by_isbn13.entry(normalized).or_default().push(book.clone());
            }
        }

        if let Some(raw_isbn10) = book.isbn_10.as_deref() {
            let normalized = clean_identifier(raw_isbn10);
            if !normalized.is_empty() {
                by_isbn10.entry(normalized).or_default().push(book.clone());
            }
        }

        let title_key = book.title.trim().to_lowercase();
        let author_key = book
            .authors
            .first()
            .map(|a| a.trim().to_lowercase())
            .unwrap_or_default();
        if !title_key.is_empty() && !author_key.is_empty() {
            let composite = format!("{title_key}|{author_key}");
            by_title_author.entry(composite).or_default().push(book);
        }
    }

    let mut groups = Vec::new();
    let mut seen_sets: HashSet<Vec<Uuid>> = HashSet::new();

    for (reason, map) in [
        ("isbn_13", by_isbn13),
        ("isbn_10", by_isbn10),
        ("title_author", by_title_author),
    ] {
        for (key, mut matches) in map {
            if matches.len() < 2 {
                continue;
            }
            matches.sort_by_key(|b| (b.catalog_number, b.id));
            let mut id_set: Vec<Uuid> = matches.iter().map(|b| b.id).collect();
            id_set.sort();
            if seen_sets.insert(id_set) {
                groups.push(DuplicateGroup {
                    reason: reason.to_string(),
                    key,
                    books: matches,
                });
            }
        }
    }

    groups
}

pub async fn find_library_duplicates(
    pool: &PgPool,
    library_id: Uuid,
    requester_id: Uuid,
) -> Result<Vec<DuplicateGroup>, sqlx::Error> {
    let is_authorized = check_library_permission(
        pool,
        library_id,
        requester_id,
        vec!["owner", "editor", "viewer"],
    )
    .await?;
    if !is_authorized {
        return Err(sqlx::Error::RowNotFound);
    }

    let books = sqlx::query_as::<_, DuplicateBookSummary>(
        "SELECT id, catalog_number, title, authors, isbn_13, isbn_10, publisher
         FROM books
         WHERE library_id = $1
         ORDER BY catalog_number ASC, id ASC",
    )
    .bind(library_id)
    .fetch_all(pool)
    .await?;

    Ok(group_duplicate_books(books))
}

pub async fn check_library_permission(
    pool: &PgPool,
    library_id: Uuid,
    user_id: Uuid,
    allowed_roles: Vec<&str>,
) -> Result<bool, sqlx::Error> {
    let owner_id: Option<Uuid> = sqlx::query_scalar("SELECT owner_id FROM libraries WHERE id = $1")
        .bind(library_id)
        .fetch_optional(pool)
        .await?;

    if let Some(owner) = owner_id {
        if owner == user_id && allowed_roles.contains(&"owner") {
            return Ok(true);
        }
    } else {
        return Ok(false);
    }

    let role: Option<String> = sqlx::query_scalar(
        "SELECT role FROM library_members WHERE library_id = $1 AND user_id = $2",
    )
    .bind(library_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;

    if let Some(r) = role
        && allowed_roles.contains(&r.as_str())
    {
        return Ok(true);
    }

    Ok(false)
}

pub async fn search_users(
    pool: &PgPool,
    requester_id: Uuid,
    query: Option<&str>,
    limit: Option<i64>,
) -> Result<Vec<UserDto>, sqlx::Error> {
    let limit_val = limit.unwrap_or(25).clamp(1, 50);
    let trimmed = query.map(str::trim).unwrap_or("");

    if trimmed.is_empty() {
        sqlx::query_as::<_, UserDto>(
            "SELECT id, username FROM users WHERE id <> $1 ORDER BY username ASC LIMIT $2",
        )
        .bind(requester_id)
        .bind(limit_val)
        .fetch_all(pool)
        .await
    } else {
        sqlx::query_as::<_, UserDto>(
            "SELECT id, username FROM users WHERE id <> $1 AND username ILIKE $2 ORDER BY username ASC LIMIT $3",
        )
        .bind(requester_id)
        .bind(format!("%{trimmed}%"))
        .bind(limit_val)
        .fetch_all(pool)
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_local_cover_paths_and_blocks_traversal() {
        let base = std::path::Path::new("uploads");
        assert_eq!(
            resolve_local_cover_path(base, "/static/ab/cd/test.webp"),
            Some(base.join("ab/cd/test.webp"))
        );
        assert_eq!(
            resolve_local_cover_path(base, "https://example.com/a.jpg"),
            None
        );
        assert_eq!(
            resolve_local_cover_path(base, "/static/../etc/passwd"),
            None
        );
        assert_eq!(resolve_local_cover_path(base, "/static/ab\\cd.webp"), None);
        assert_eq!(resolve_local_cover_path(base, "/static/"), None);
    }

    #[test]
    fn removes_cover_file_and_empty_sharded_directories() {
        let root = std::env::temp_dir().join(format!("home_library_test_{}", Uuid::new_v4()));
        let nested = root.join("ab").join("cd");
        std::fs::create_dir_all(&nested).unwrap();
        let file = nested.join("cover.webp");
        std::fs::write(&file, b"webp").unwrap();

        remove_local_cover_file_in(&root, "/static/ab/cd/cover.webp");

        assert!(!file.exists());
        assert!(!nested.exists());
        assert!(!root.join("ab").exists());
        assert!(root.exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    fn make_summary(
        catalog_number: i32,
        title: &str,
        authors: &[&str],
        isbn_13: Option<&str>,
        isbn_10: Option<&str>,
    ) -> DuplicateBookSummary {
        DuplicateBookSummary {
            id: Uuid::new_v4(),
            catalog_number,
            title: title.to_string(),
            authors: authors.iter().map(|a| (*a).to_string()).collect(),
            isbn_13: isbn_13.map(str::to_string),
            isbn_10: isbn_10.map(str::to_string),
            publisher: None,
        }
    }

    #[test]
    fn detects_isbn13_and_isbn10_duplicates_ignoring_hyphens_and_spaces() {
        let a = make_summary(1, "Dune", &["Frank Herbert"], Some("978-0441172719"), None);
        let b = make_summary(
            2,
            "Dune (Paperback)",
            &["Frank Herbert"],
            Some("978 0441172719"),
            None,
        );
        let c = make_summary(
            3,
            "Neuromancer",
            &["William Gibson"],
            None,
            Some("0-441-56959-5"),
        );
        let d = make_summary(
            4,
            "Neuromante",
            &["William Gibson"],
            None,
            Some("0441569595"),
        );

        let groups = group_duplicate_books(vec![a.clone(), b.clone(), c.clone(), d.clone()]);
        assert_eq!(groups.len(), 2);

        assert_eq!(groups[0].reason, "isbn_13");
        assert_eq!(groups[0].key, "9780441172719");
        assert_eq!(groups[0].books, vec![a, b]);

        assert_eq!(groups[1].reason, "isbn_10");
        assert_eq!(groups[1].key, "0441569595");
        assert_eq!(groups[1].books, vec![c, d]);
    }

    #[test]
    fn detects_title_author_duplicates_and_skips_overlapping_groups() {
        let a = make_summary(
            1,
            "Foundation",
            &["Isaac Asimov"],
            Some("9780553293357"),
            Some("0553293354"),
        );
        let b = make_summary(
            2,
            "  foundation ",
            &["isaac asimov"],
            Some("9780553293357"),
            Some("0553293354"),
        );
        let c = make_summary(3, "El Quijote", &["Miguel de Cervantes"], None, None);
        let d = make_summary(4, "  el quijote", &["  miguel de cervantes "], None, None);

        let groups = group_duplicate_books(vec![a.clone(), b.clone(), c.clone(), d.clone()]);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].reason, "isbn_13");
        assert_eq!(groups[0].books, vec![a, b]);
        assert_eq!(groups[1].reason, "title_author");
        assert_eq!(groups[1].key, "el quijote|miguel de cervantes");
        assert_eq!(groups[1].books, vec![c, d]);
    }

    #[test]
    fn returns_empty_groups_when_no_duplicates_exist() {
        let a = make_summary(1, "Dune", &["Frank Herbert"], Some("9780441172719"), None);
        let b = make_summary(
            2,
            "Foundation",
            &["Isaac Asimov"],
            Some("9780553293357"),
            None,
        );
        assert!(group_duplicate_books(vec![a, b]).is_empty());
    }

    #[test]
    fn parses_library_roles_and_write_capabilities() {
        assert_eq!(parse_library_role("owner"), Some(LibraryRole::Owner));
        assert_eq!(parse_library_role(" EDITOR "), Some(LibraryRole::Editor));
        assert_eq!(parse_library_role("Viewer"), Some(LibraryRole::Viewer));
        assert_eq!(parse_library_role("admin"), None);

        assert!(can_write_books(Some(LibraryRole::Owner)));
        assert!(can_write_books(Some(LibraryRole::Editor)));
        assert!(!can_write_books(Some(LibraryRole::Viewer)));
        assert!(!can_write_books(None));
    }

    #[test]
    fn authorizes_patch_book_by_role_and_scope() {
        assert!(authorize_patch_book(None, None, false, false).is_err());
        assert!(authorize_patch_book(Some(LibraryRole::Viewer), None, false, false).is_ok());
        assert!(authorize_patch_book(Some(LibraryRole::Viewer), None, true, false).is_err());
        assert!(authorize_patch_book(Some(LibraryRole::Editor), None, true, false).is_ok());
        assert!(authorize_patch_book(Some(LibraryRole::Owner), None, true, false).is_ok());

        assert!(
            authorize_patch_book(
                Some(LibraryRole::Editor),
                Some(LibraryRole::Viewer),
                true,
                true
            )
            .is_err()
        );
        assert!(authorize_patch_book(Some(LibraryRole::Editor), None, true, true).is_err());
        assert!(
            authorize_patch_book(
                Some(LibraryRole::Editor),
                Some(LibraryRole::Owner),
                true,
                true
            )
            .is_ok()
        );
        assert!(
            authorize_patch_book(
                Some(LibraryRole::Owner),
                Some(LibraryRole::Editor),
                true,
                true
            )
            .is_ok()
        );
    }

    #[test]
    fn prevents_relinquishing_last_owned_library() {
        assert!(!can_relinquish_owned_library(0));
        assert!(!can_relinquish_owned_library(1));
        assert!(can_relinquish_owned_library(2));
        assert!(can_relinquish_owned_library(5));
    }
}
