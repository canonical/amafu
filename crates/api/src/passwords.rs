use argon2::Argon2;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};

pub const SMALLEST_PASSWORD_CHARACTERS: usize = 12;
pub const LONGEST_PASSWORD_BYTES: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PasswordError {
    #[error("a password needs at least {SMALLEST_PASSWORD_CHARACTERS} characters")]
    TooShort,
    #[error("a password can hold at most {LONGEST_PASSWORD_BYTES} bytes")]
    TooLong,
    #[error("the password cannot be hashed: {0}")]
    Hashing(String),
}

pub fn check(password: &str) -> Result<(), PasswordError> {
    if password.chars().count() < SMALLEST_PASSWORD_CHARACTERS {
        return Err(PasswordError::TooShort);
    }
    if password.len() > LONGEST_PASSWORD_BYTES {
        return Err(PasswordError::TooLong);
    }
    Ok(())
}

pub fn hash(password: &str) -> Result<String, PasswordError> {
    check(password)?;
    let salt = SaltString::encode_b64(uuid::Uuid::new_v4().as_bytes())
        .map_err(|error| PasswordError::Hashing(error.to_string()))?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hashed| hashed.to_string())
        .map_err(|error| PasswordError::Hashing(error.to_string()))
}

#[must_use]
pub fn verify(password: &str, hashed: &str) -> bool {
    password.len() <= LONGEST_PASSWORD_BYTES
        && PasswordHash::new(hashed)
            .is_ok_and(|parsed| Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hashed_password_verifies_only_itself_and_short_ones_are_refused() {
        let hashed = hash("correct horse battery").unwrap();
        assert!(hashed.starts_with("$argon2id$"));
        assert!(verify("correct horse battery", &hashed));
        assert!(!verify("correct horse battery!", &hashed));
        assert!(!verify("anything", "not a hash"));
        assert_eq!(hash("short"), Err(PasswordError::TooShort));
    }
}
