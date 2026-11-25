use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

pub const DEFAULT_COPIES: u8 = 3;
const FEWEST_COPIES: u8 = 2;
const MOST_COPIES: u8 = 5;
const MOST_DATA_PIECES: u8 = 16;
const MOST_PARITY_PIECES: u8 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Durability {
    Copies { count: u8 },
    ErasureCoded { data: u8, parity: u8 },
}

impl Default for Durability {
    fn default() -> Self {
        Self::Copies { count: DEFAULT_COPIES }
    }
}

impl Durability {
    #[must_use]
    pub fn pieces(self) -> usize {
        match self {
            Self::Copies { count } => usize::from(count),
            Self::ErasureCoded { data, parity } => usize::from(data) + usize::from(parity),
        }
    }

    #[must_use]
    pub fn failures_survived(self) -> usize {
        match self {
            Self::Copies { count } => usize::from(count) - 1,
            Self::ErasureCoded { parity, .. } => usize::from(parity),
        }
    }

    #[must_use]
    pub fn failure_domains_needed(self) -> usize {
        self.pieces()
    }

    #[must_use]
    pub fn usable_bytes(self, raw_bytes: u64) -> u64 {
        match self {
            Self::Copies { count } => raw_bytes / u64::from(count),
            Self::ErasureCoded { data, parity } => raw_bytes / u64::from(data + parity) * u64::from(data),
        }
    }

    #[must_use]
    pub fn is_valid(self) -> bool {
        match self {
            Self::Copies { count } => (FEWEST_COPIES..=MOST_COPIES).contains(&count),
            Self::ErasureCoded { data, parity } => {
                (2..=MOST_DATA_PIECES).contains(&data) && (1..=MOST_PARITY_PIECES).contains(&parity)
            }
        }
    }
}

impl fmt::Display for Durability {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Copies { count } => write!(formatter, "copies={count}"),
            Self::ErasureCoded { data, parity } => write!(formatter, "ec={data}+{parity}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0} is not a durability; write copies=3 or ec=4+2")]
pub struct MalformedDurability(String);

impl FromStr for Durability {
    type Err = MalformedDurability;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let malformed = || MalformedDurability(text.to_owned());
        let durability = match text.split_once('=') {
            Some(("copies", count)) => Self::Copies { count: count.parse().map_err(|_| malformed())? },
            Some(("ec", pieces)) => {
                let (data, parity) = pieces.split_once('+').ok_or_else(malformed)?;
                Self::ErasureCoded {
                    data: data.parse().map_err(|_| malformed())?,
                    parity: parity.parse().map_err(|_| malformed())?,
                }
            }
            _ => return Err(malformed()),
        };
        if durability.is_valid() { Ok(durability) } else { Err(malformed()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_copies_keep_a_third_of_the_space_and_survive_two_failures() {
        let copies = Durability::default();
        assert_eq!(copies.to_string(), "copies=3");
        assert_eq!(copies.failure_domains_needed(), 3);
        assert_eq!(copies.failures_survived(), 2);
        assert_eq!(copies.usable_bytes(300), 100);
    }

    #[test]
    fn erasure_coding_keeps_more_of_the_space_but_needs_more_failure_domains() {
        let coded: Durability = "ec=4+2".parse().unwrap();
        assert_eq!(coded, Durability::ErasureCoded { data: 4, parity: 2 });
        assert_eq!(coded.failure_domains_needed(), 6);
        assert_eq!(coded.failures_survived(), 2);
        assert_eq!(coded.usable_bytes(600), 400);
    }

    #[test]
    fn only_sensible_policies_are_accepted() {
        assert!("copies=1".parse::<Durability>().is_err());
        assert!("ec=1+1".parse::<Durability>().is_err());
        assert!("replicas=3".parse::<Durability>().is_err());
        assert!("copies=2".parse::<Durability>().is_ok());
    }
}
