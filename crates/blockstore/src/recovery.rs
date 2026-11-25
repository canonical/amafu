use std::collections::BTreeMap;

use crate::extent::ExtentAddress;

pub type ExtentVersions = BTreeMap<ExtentAddress, u64>;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Differences {
    pub to_copy: Vec<ExtentAddress>,
    pub to_delete: Vec<ExtentAddress>,
}

impl Differences {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.to_copy.is_empty() && self.to_delete.is_empty()
    }
}

#[must_use]
pub fn differences(primary: &ExtentVersions, member: &ExtentVersions) -> Differences {
    let to_copy = primary
        .iter()
        .filter(|(extent, version)| member.get(extent) != Some(version))
        .map(|(extent, _)| *extent)
        .collect();
    let to_delete = member.keys().filter(|extent| !primary.contains_key(extent)).copied().collect();
    Differences { to_copy, to_delete }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    fn extent(index: u64) -> ExtentAddress {
        ExtentAddress { volume: Uuid::from_u128(1), index }
    }

    #[test]
    fn a_member_copies_what_differs_and_deletes_what_the_primary_no_longer_has() {
        let primary = ExtentVersions::from([(extent(0), 3), (extent(1), 1), (extent(2), 5)]);
        let member = ExtentVersions::from([(extent(0), 3), (extent(1), 0), (extent(9), 2)]);
        assert_eq!(
            differences(&primary, &member),
            Differences { to_copy: vec![extent(1), extent(2)], to_delete: vec![extent(9)] }
        );
        assert!(differences(&primary, &primary).is_empty());
    }
}
