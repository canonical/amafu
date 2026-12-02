use std::fmt;
use std::str::FromStr;

use sha2::{Digest, Sha256};

pub const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
pub const GROUPS: usize = 3;
pub const GROUP_LENGTH: usize = 4;
const LENGTH: usize = GROUPS * GROUP_LENGTH;
const PASSWORD_CONTEXT: &[u8] = b"amafu-join/1:";

#[must_use]
pub fn new_code() -> String {
    let random = uuid::Uuid::new_v4();
    let characters: Vec<char> = random
        .as_bytes()
        .iter()
        .take(LENGTH)
        .map(|byte| char::from(ALPHABET[usize::from(*byte) % ALPHABET.len()]))
        .collect();
    characters
        .chunks(GROUP_LENGTH)
        .map(|group| group.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("-")
}

#[must_use]
pub fn normalized(code: &str) -> String {
    code.chars().filter(char::is_ascii_alphanumeric).map(|character| character.to_ascii_uppercase()).collect()
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("a join code has 12 letters and digits, such as R7QK-M2TX-D9HF")]
pub struct InvalidCode;

#[derive(Clone, PartialEq, Eq)]
pub struct JoinCode {
    normalized: String,
}

impl FromStr for JoinCode {
    type Err = InvalidCode;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let normalized = normalized(text);
        let is_valid = normalized.len() == LENGTH && normalized.bytes().all(|byte| ALPHABET.contains(&byte));
        if is_valid { Ok(Self { normalized }) } else { Err(InvalidCode) }
    }
}

impl fmt::Debug for JoinCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("JoinCode").field("invitation", &self.invitation()).finish_non_exhaustive()
    }
}

impl JoinCode {
    #[must_use]
    pub fn invitation(&self) -> String {
        self.normalized[..GROUP_LENGTH].to_ascii_lowercase()
    }

    #[must_use]
    pub fn password(&self) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(PASSWORD_CONTEXT);
        hasher.update(self.normalized.as_bytes());
        hasher.finalize().into()
    }

    #[must_use]
    pub fn password_hexadecimal(&self) -> String {
        hex::encode(self.password())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_names_its_invitation_with_its_first_group_and_hides_the_rest() {
        let code: JoinCode = "r7qk-m2tx-d9hf".parse().unwrap();
        assert_eq!(code.invitation(), "r7qk");
        assert_eq!(code, "R7QKM2TXD9HF".parse().unwrap());
        assert!(!format!("{code:?}").contains("M2TX"));
        assert_ne!(code.password(), "R7QK-M2TX-D9HG".parse::<JoinCode>().unwrap().password());
        assert!("R7QK-M2TX".parse::<JoinCode>().is_err());
        assert!("R7QK-M2TX-D9H1".parse::<JoinCode>().is_err());
        assert!(new_code().parse::<JoinCode>().is_ok());
    }
}
