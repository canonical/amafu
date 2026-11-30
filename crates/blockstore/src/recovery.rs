use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::extent::ExtentAddress;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct FrozenCopy {
    pub extent: ExtentAddress,
    pub label: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtentState {
    pub version: u64,
    pub label: u64,
    pub frozen: BTreeSet<u64>,
}

impl ExtentState {
    #[must_use]
    pub fn live(version: u64) -> Self {
        Self { version, ..Self::default() }
    }
}

pub type ExtentVersions = BTreeMap<ExtentAddress, ExtentState>;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Differences {
    pub to_copy: Vec<ExtentAddress>,
    pub to_delete: Vec<ExtentAddress>,
    pub frozen_to_copy: Vec<FrozenCopy>,
    pub frozen_to_delete: Vec<FrozenCopy>,
}

impl Differences {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.to_copy.is_empty()
            && self.to_delete.is_empty()
            && self.frozen_to_copy.is_empty()
            && self.frozen_to_delete.is_empty()
    }
}

fn frozen_of(versions: &ExtentVersions) -> BTreeSet<FrozenCopy> {
    versions
        .iter()
        .flat_map(|(extent, state)| {
            state.frozen.iter().map(|label| FrozenCopy { extent: *extent, label: *label })
        })
        .collect()
}

#[must_use]
pub fn differences(primary: &ExtentVersions, member: &ExtentVersions) -> Differences {
    let to_copy = primary
        .iter()
        .filter(|(extent, state)| {
            member.get(extent).is_none_or(|held| held.version != state.version || held.label != state.label)
        })
        .map(|(extent, _)| *extent)
        .collect();
    let to_delete = member.keys().filter(|extent| !primary.contains_key(extent)).copied().collect();
    let (wanted, held) = (frozen_of(primary), frozen_of(member));
    Differences {
        to_copy,
        to_delete,
        frozen_to_copy: wanted.difference(&held).copied().collect(),
        frozen_to_delete: held.difference(&wanted).copied().collect(),
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    fn extent(index: u64) -> ExtentAddress {
        ExtentAddress { volume: Uuid::from_u128(1), index }
    }

    fn state(version: u64, label: u64, frozen: &[u64]) -> ExtentState {
        ExtentState { version, label, frozen: frozen.iter().copied().collect() }
    }

    #[test]
    fn a_member_copies_what_differs_and_deletes_what_the_primary_no_longer_has() {
        let primary = ExtentVersions::from([
            (extent(0), ExtentState::live(3)),
            (extent(1), ExtentState::live(1)),
            (extent(2), ExtentState::live(5)),
        ]);
        let member = ExtentVersions::from([
            (extent(0), ExtentState::live(3)),
            (extent(1), ExtentState::live(0)),
            (extent(9), ExtentState::live(2)),
        ]);
        assert_eq!(
            differences(&primary, &member),
            Differences {
                to_copy: vec![extent(1), extent(2)],
                to_delete: vec![extent(9)],
                ..Differences::default()
            }
        );
        assert!(differences(&primary, &primary).is_empty());
    }

    #[test]
    fn frozen_copies_and_labels_are_brought_level_too() {
        let primary = ExtentVersions::from([(extent(0), state(4, 2, &[0, 1]))]);
        let member = ExtentVersions::from([(extent(0), state(4, 1, &[0, 7]))]);
        assert_eq!(
            differences(&primary, &member),
            Differences {
                to_copy: vec![extent(0)],
                frozen_to_copy: vec![FrozenCopy { extent: extent(0), label: 1 }],
                frozen_to_delete: vec![FrozenCopy { extent: extent(0), label: 7 }],
                ..Differences::default()
            }
        );
    }
}
