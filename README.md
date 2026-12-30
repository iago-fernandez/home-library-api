# Home Library API

Asynchronous REST API for personal library management built with Rust, Axum, Tokio, SQLx, and PostgreSQL. Designed to run in Docker alongside [home-library-app](https://github.com/iago-fernandez/home-library-app) inside a self-hosted [homelab](https://github.com/iago-fernandez/homelab) environment.

[![Status](https://img.shields.io/badge/status-stable-green?style=flat-square)](https://github.com/iago-fernandez/home-library-api/releases)
[![Language](https://img.shields.io/badge/language-Rust-dea584?style=flat-square)](https://www.rust-lang.org/)
[![Framework](https://img.shields.io/badge/framework-Axum-8a2be2?style=flat-square)](https://github.com/tokio-rs/axum)
[![Database](https://img.shields.io/badge/database-PostgreSQL-336791?style=flat-square)](https://www.postgresql.org/)
[![Deployment](https://img.shields.io/badge/deployment-Docker-2496ed?style=flat-square)](Dockerfile)
[![License](https://img.shields.io/badge/license-MIT-orange?style=flat-square)](LICENSE)

## Architecture

* **Asynchronous Runtime:** Built on Tokio and Axum with `tower-http` middleware for configurable CORS (`CORS_ALLOWED_ORIGINS`), tracing, response compression, static cover serving under `/static`, and a 6 MB request body limit.
* **PostgreSQL and SQLx:** Uses SQLx (`0.8`) with automatic startup migrations, parameterized queries, transactional row locking (`FOR UPDATE`) for library ownership invariants, and case-insensitive uniqueness constraints on usernames and per-owner library names.
* **Authentication and Access Control:** Uses Argon2 password hashing (`argon2`), stateless JWT bearer tokens, CLI user management (`create-user`, `update-password`), per-library membership roles (`owner`, `editor`, `viewer`), ownership transfer, server-side password confirmation for destructive endpoints, and per-user JSONB preference storage.
* **Dynamic Query Engine:** Parses URL operator suffixes (`_contains`, `_starts`, `_ends`, `_exact`, `_gt`, `_gte`, `_lt`, `_lte`, `_empty`) into parameterized PostgreSQL queries with pagination and deterministic sorting.
* **Multi-Provider Metadata Proxy:** Uses `reqwest` to query and merge book metadata from Google Books, Biblioteca Nacional de España (BNE MARCXML), Open Library, OpenBD, and Crossref, with language-aware description filtering, cover deduplication, and SSRF validation for remote cover imports.
* **Cover Storage and Exports:** Accepts multipart and remote-URL cover uploads transcoded to WebP (`image`) inside sharded directories with automatic orphan cleanup, plus CSV, XML, and landscape PDF exports (`genpdf`).

## Deployment Topology

* **Multi-Stage Docker Build:** Uses `cargo-chef` to cache compiled dependencies separately from application sources, then copies only the release binary and font assets into a non-root `debian:bookworm-slim` runtime image.
* **Container Orchestration:** Runs with PostgreSQL over an internal Docker network via `docker-compose.yml` with persistent volumes for database state and uploaded cover images.

## Project Structure

```text
home-library-api/
├── fonts/                  # Roboto font files for PDF export
├── migrations/             # PostgreSQL SQLx migrations
├── src/
│   ├── auth.rs             # Argon2 password hashing and JWT helpers
│   ├── handlers.rs         # HTTP handlers, uploads, and CSV/XML/PDF exports
│   ├── integration.rs      # Multi-provider metadata proxy and SSRF validation
│   ├── main.rs             # Entry point, CLI commands, router, and middleware
│   ├── metadata_utils.rs   # ISBN/ISSN parsing, deduplication, and language checks
│   ├── models.rs           # Request/response DTOs and filter models
│   └── repository.rs       # SQLx queries, authorization, and transaction logic
├── .env.example            # Environment variable template
├── Cargo.lock
├── Cargo.toml
├── CONTRIBUTING.md
├── docker-compose.yml
├── Dockerfile
├── LICENSE
└── README.md
```

## Installation and Build

Ensure Docker and Docker Compose are installed, then copy `.env.example` to `.env` and start the stack:

```bash
git clone https://github.com/iago-fernandez/home-library-api.git
cd home-library-api
cp .env.example .env
docker compose up -d --build
```

`.env.example` sets `PORT=3001` (falling back to `3000` if `PORT` is unset). Optional variables include `CORS_ALLOWED_ORIGINS` (comma-separated allowed origins) and `GOOGLE_BOOKS_API_KEY` (higher Google Books lookup quota).

### CLI User Management

```bash
cargo run -- create-user <username> <password>
cargo run -- update-password <username> <new_password>
```

## API Endpoints

### Authentication, Users, and Preferences
* `POST /auth/login`: Authenticate with Argon2 credentials and issue a JWT with user preferences.
* `GET /api/users`: List available user profiles for sharing and ownership transfer.
* `PUT /api/users/me`: Update the authenticated user's username or password.
* `DELETE /api/users/me`: Delete the authenticated user account after password confirmation, removing owned libraries, books, and unreferenced local cover files.
* `GET /api/users/me/preferences`: Fetch stored JSON preferences for the authenticated user.
* `PUT /api/users/me/preferences`: Replace stored JSON preferences for the authenticated user.
* `PATCH /api/users/me/preferences`: Merge partial JSON preference updates for the authenticated user.

### Libraries
* `GET /api/libraries`: List libraries accessible to the authenticated user.
* `POST /api/libraries`: Create a new library.
* `PUT /api/libraries/{id}`: Update library metadata (owner only).
* `DELETE /api/libraries/{id}`: Delete a library after password confirmation (owner only; blocked when it is the user's only owned library).
* `GET /api/libraries/{id}/members`: List library members.
* `POST /api/libraries/{id}/members`: Add a member or update their role (owner only).
* `DELETE /api/libraries/{id}/members/{user_id}`: Remove a member from a library (owner only).
* `DELETE /api/libraries/{id}/members/me`: Leave a shared library (non-owners only).
* `POST /api/libraries/{id}/transfer`: Transfer library ownership after password confirmation (owner only; blocked when it is the user's only owned library).
* `GET /api/libraries/{id}/duplicates`: Detect duplicate books by ISBN-13, ISBN-10, or title and authors.

### Books and Covers
* `GET /api/books`: Query library inventory with dynamic filters, pagination (`limit`, `offset`), and sorting (`sort_by`, `sort_order`).
* `POST /api/books`: Create a new book record.
* `PUT /api/books/{id}`: Replace an existing book record.
* `PATCH /api/books/{id}`: Partially update a book record or move it between writable libraries.
* `DELETE /api/books/{id}`: Delete a book record and its unreferenced local cover file.
* `POST /api/books/batch-delete`: Delete multiple books in a single request.
* `POST /api/upload/cover`: Upload and transcode a multipart cover image (`cover` field) to WebP under `/static`.
* `POST /api/upload/cover-from-url`: Download, validate, and transcode a remote HTTPS cover image to WebP under `/static`.

### Metadata Lookup and Export
* `GET /api/lookup/metadata/{identifier}`: Resolve merged metadata by ISBN, ISSN, OCLC, or Open Library ID (`sources` and `lang` query parameters).
* `GET /api/lookup/search?q=term`: Search external book metadata by title or author.
* `GET /api/lookup/autocomplete?field=...`: Suggest existing catalog values for a field.
* `POST /api/export/csv`: Export filtered inventory as CSV.
* `POST /api/export/xml`: Export filtered inventory as XML.
* `POST /api/export/pdf`: Export filtered inventory as a landscape PDF.

## Query Filter Syntax

`GET /api/books` supports operational suffixes on filterable columns:

* **Text Matching:** `_contains`, `_starts`, `_ends`, `_exact`
* **Numeric Comparison:** `_gt`, `_gte`, `_lt`, `_lte`
* **Nullability:** `_empty=true` or `_empty=false`

```http
GET /api/books?title_starts=Harry&page_count_gte=200&personal_notes_empty=true
```

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md) for Rust style standards, branching conventions, and Conventional Commits guidelines.

## License

This project is licensed under the MIT License. See the [LICENSE](LICENSE) file for details.
