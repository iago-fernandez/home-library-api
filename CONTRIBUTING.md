# Contributing

Thank you for contributing to Home Library API. Changes should prioritize memory safety, clear error handling, and minimal complexity.

## Engineering Standards

* **Idiomatic Rust (Edition 2024):** Use standard language idioms and ensure code passes `cargo fmt` and `cargo clippy --all-targets -- -D warnings` without warnings.
* **Minimal Comments:** Rely on clear naming and strict typing. Use comments only to explain non-obvious invariants or constraints, and keep single-line comments free of trailing periods or numbered prefixes.
* **Error Handling:** Avoid `.unwrap()` and `.expect()` in request handlers and repository logic. Propagate errors with `?` and map them to explicit Axum HTTP status codes.
* **Separation of Concerns:** Keep HTTP routing and serialization in `handlers.rs`, database queries and transactions in `repository.rs`, external HTTP clients in `integration.rs`, and pure parsing or normalization helpers in `metadata_utils.rs`.

## Development Workflow

1. **Fork and Clone** the repository.
2. **Branching Strategy:** Create a focused branch from an up-to-date `main` using a descriptive prefix:
   * `feat/`: New endpoints, query capabilities, or DTO expansions.
   * `fix/`: Bug fixes in authorization, SQL queries, parsing, or external requests.
   * `refactor/`: Structural cleanup, helper extraction, or performance work.
   * `chore/`: Dependency, Docker, formatting, or maintenance updates.
   * `docs/`: Documentation updates.
3. **Validation:** Run the same checks executed by CI before pushing:
   ```bash
   cargo fmt --check
   cargo clippy --all-targets -- -D warnings
   cargo check --all-targets
   cargo test
   ```

## Commit Guidelines

Use Conventional Commits in English without forced scopes:

* `feat: add library ownership transfer endpoint`
* `fix: reject mixed-language metadata descriptions`
* `refactor: deduplicate cover URL normalization helpers`
* `chore: update Docker dependency caching layer`

## Pull Request Process

* Use a Conventional Commit title in English.
* Write the description as a bulleted list using imperative verbs, ending each bullet with a period.
* Ensure formatting, Clippy, compilation, and tests pass without warnings.
* Keep commits atomic and branches focused on a single concern.
