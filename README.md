# Home Library API

Asynchronous REST API for personal library management built with Rust, Axum, Tokio, SQLx, and PostgreSQL. Designed to run in Docker alongside [home-library-app](https://github.com/iago-fernandez/home-library-app) inside a self-hosted [homelab](https://github.com/iago-fernandez/homelab) environment.

[![Status](https://img.shields.io/badge/status-stable-green?style=flat-square)](https://github.com/iago-fernandez/home-library-api/releases)
[![Language](https://img.shields.io/badge/language-Rust-dea584?style=flat-square)](https://www.rust-lang.org/)
[![Framework](https://img.shields.io/badge/framework-Axum-8a2be2?style=flat-square)](https://github.com/tokio-rs/axum)
[![Database](https://img.shields.io/badge/database-PostgreSQL-336791?style=flat-square)](https://www.postgresql.org/)
[![Deployment](https://img.shields.io/badge/deployment-Docker-2496ed?style=flat-square)](Dockerfile)
[![License](https://img.shields.io/badge/license-MIT-orange?style=flat-square)](LICENSE)

## Architecture

* **Asynchronous Runtime:** Built on Tokio and Axum with `tower-http` middleware for CORS, tracing, response compression, and static cover serving.
* **Compile-Time SQL Verification:** Uses SQLx (`0.8`) with offline query metadata (`.sqlx/`) so PostgreSQL queries and schemas are verified at compile time, and runs migrations automatically on startup.
* **Authentication and Multi-Library Isolation:** Uses Argon2 password hashing (`argon2`), stateless JWT bearer tokens, CLI user management (`create-user`, `update-password`), and per-library membership roles.
* **Dynamic Query Engine:** Parses URL operator suffixes (`_contains`, `_starts`, `_ends`, `_exact`, `_gt`, `_gte`, `_lt`, `_lte`, `_empty`) into parameterized PostgreSQL queries with pagination and deterministic sorting.
* **External Metadata Proxy:** Uses `reqwest` to query and sanitize book metadata from Open Library by ISBN, identifier, or search terms.
* **Cover Uploads and Exports:** Supports multipart cover uploads transcoded to WebP (`image`), plus CSV, XML, and dynamically formatted landscape PDF exports (`genpdf`).

## Deployment Topology

* **Multi-Stage Docker Build:** Compiles the Rust release binary in the builder stage and copies only the compiled executable and font assets into a minimal `debian:bookworm-slim` runtime image.
* **Container Orchestration:** Runs with PostgreSQL over an internal Docker network via `docker-compose.yml` with persistent volumes for database state and uploaded cover images.

## Project Structure

```text
home-library-api/
├── .sqlx/                  # Offline SQLx compile-time query metadata
├── fonts/                  # Roboto font files for PDF export
├── migrations/             # PostgreSQL SQLx migrations
├── src/
│   ├── auth.rs             # Argon2 password hashing and JWT helpers
│   ├── handlers.rs         # HTTP handlers, uploads, and CSV/XML/PDF exports
│   ├── integration.rs      # Asynchronous Open Library metadata proxy
│   ├── main.rs             # Entry point, CLI commands, router, and middleware
│   ├── models.rs           # Request/response DTOs and filter models
│   └── repository.rs       # SQLx database queries and dynamic filter builder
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

The API listens on port `3000` by default (configurable via `PORT`).

### CLI User Management

```bash
cargo run -- create-user <username> <password>
cargo run -- update-password <username> <new_password>
```

## API Endpoints

### Authentication and Profile
* `POST /auth/login`: Authenticate with Argon2 credentials and issue a JWT.
* `PUT /api/users/me`: Update the authenticated user's profile.

### Libraries
* `GET /api/libraries`: List libraries accessible to the authenticated user.
* `POST /api/libraries`: Create a new library.
* `PUT /api/libraries/{id}`: Update library metadata.
* `DELETE /api/libraries/{id}`: Delete a library.
* `GET /api/libraries/{id}/members`: List library members.
* `POST /api/libraries/{id}/members`: Add or share access with another user.
* `DELETE /api/libraries/{id}/members/{user_id}`: Remove a member from a library.

### Books and Covers
* `GET /api/books`: Query library inventory with dynamic filters, pagination (`limit`, `offset`), and sorting (`sort_by`, `sort_order`).
* `POST /api/books`: Create a new book record.
* `PUT /api/books/{id}`: Replace an existing book record.
* `PATCH /api/books/{id}`: Partially update a book record.
* `DELETE /api/books/{id}`: Delete a book record and its stored cover file.
* `POST /api/books/batch-delete`: Delete multiple books in a single request.
* `POST /api/upload/cover`: Upload and transcode a cover image to WebP (served under `/static`).

### Metadata Lookup and Export
* `GET /api/lookup/metadata/{identifier}`: Resolve metadata by ISBN or external identifier.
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
