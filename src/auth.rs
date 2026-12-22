use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString, rand_core::OsRng},
};
use axum::{
    extract::FromRequestParts,
    http::{StatusCode, request::Parts},
};
use jsonwebtoken::{DecodingKey, EncodingKey, Header, Validation, decode, encode};
use serde::{Deserialize, Serialize};
use std::env;
use uuid::Uuid;

#[derive(Debug, Serialize, Deserialize)]
pub struct Claims {
    pub sub: Uuid,
    pub exp: usize,
}

pub fn hash_password(password: &str) -> Result<String, argon2::password_hash::Error> {
    let salt = SaltString::generate(&mut OsRng);
    let argon2 = Argon2::default();
    Ok(argon2
        .hash_password(password.as_bytes(), &salt)?
        .to_string())
}

pub fn verify_password(hash: &str, password: &str) -> bool {
    let parsed_hash = match PasswordHash::new(hash) {
        Ok(h) => h,
        Err(_) => return false,
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed_hash)
        .is_ok()
}

pub fn require_jwt_secret() -> Result<String, &'static str> {
    let secret = env::var("JWT_SECRET")
        .map_err(|_| "JWT_SECRET environment variable must be set and non-empty")?;
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return Err("JWT_SECRET environment variable must be set and non-empty");
    }
    Ok(trimmed.to_string())
}

pub fn create_jwt_with_secret(
    user_id: Uuid,
    secret: &str,
) -> Result<String, jsonwebtoken::errors::Error> {
    let expiration = chrono::Utc::now()
        .checked_add_signed(chrono::Duration::days(365))
        .expect("Valid timestamp")
        .timestamp() as usize;

    let claims = Claims {
        sub: user_id,
        exp: expiration,
    };

    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(secret.as_bytes()),
    )
}

pub fn decode_jwt_with_secret(
    token: &str,
    secret: &str,
) -> Result<Claims, jsonwebtoken::errors::Error> {
    let token_data = decode::<Claims>(
        token,
        &DecodingKey::from_secret(secret.as_bytes()),
        &Validation::default(),
    )?;
    Ok(token_data.claims)
}

pub fn create_jwt(user_id: Uuid) -> Result<String, String> {
    let secret = require_jwt_secret().map_err(|err| err.to_string())?;
    create_jwt_with_secret(user_id, &secret).map_err(|err| err.to_string())
}

impl<S> FromRequestParts<S> for Claims
where
    S: Send + Sync,
{
    type Rejection = (StatusCode, &'static str);

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let auth_header = parts
            .headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .filter(|value| value.starts_with("Bearer "))
            .map(|value| value.trim_start_matches("Bearer "));

        let token = auth_header.ok_or((
            StatusCode::UNAUTHORIZED,
            "Missing or invalid Authorization header",
        ))?;
        let secret = require_jwt_secret().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Server authentication configuration error",
            )
        })?;

        let claims = decode_jwt_with_secret(token, &secret)
            .map_err(|_| (StatusCode::UNAUTHORIZED, "Invalid or expired token"))?;

        Ok(claims)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_hash_round_trip() {
        let hash = hash_password("strong-passphrase").unwrap();
        assert!(verify_password(&hash, "strong-passphrase"));
        assert!(!verify_password(&hash, "wrong-passphrase"));
    }

    #[test]
    fn jwt_sign_and_verify_with_explicit_secret() {
        let user_id = Uuid::new_v4();
        let token = create_jwt_with_secret(user_id, "test-secret-value-at-least-32-chars").unwrap();
        let claims = decode_jwt_with_secret(&token, "test-secret-value-at-least-32-chars").unwrap();
        assert_eq!(claims.sub, user_id);
        assert!(decode_jwt_with_secret(&token, "different-secret-value").is_err());
    }
}
