ALTER TABLE users
    ADD COLUMN IF NOT EXISTS preferences JSONB NOT NULL DEFAULT '{}'::jsonb;

CREATE UNIQUE INDEX IF NOT EXISTS idx_users_username_lower_unique
    ON users (LOWER(BTRIM(username)));

CREATE UNIQUE INDEX IF NOT EXISTS idx_libraries_owner_name_lower_unique
    ON libraries (owner_id, LOWER(BTRIM(name)));
