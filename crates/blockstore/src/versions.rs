#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Replicated {
    Apply,
    AlreadyApplied,
    NeedsWholeExtent { have: u64 },
}

#[must_use]
pub fn on_replicated_write(stored: Option<u64>, incoming: u64) -> Replicated {
    let have = stored.unwrap_or(0);
    if have + 1 == incoming {
        Replicated::Apply
    } else if have >= incoming {
        Replicated::AlreadyApplied
    } else {
        Replicated::NeedsWholeExtent { have }
    }
}

#[must_use]
pub fn next_version(stored: Option<u64>) -> u64 {
    stored.unwrap_or(0) + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_member_applies_the_next_version_and_ignores_a_repeat() {
        assert_eq!(on_replicated_write(None, 1), Replicated::Apply);
        assert_eq!(on_replicated_write(Some(4), 5), Replicated::Apply);
        assert_eq!(on_replicated_write(Some(5), 5), Replicated::AlreadyApplied);
    }

    #[test]
    fn a_member_that_missed_a_version_asks_for_the_whole_extent() {
        assert_eq!(on_replicated_write(Some(3), 5), Replicated::NeedsWholeExtent { have: 3 });
        assert_eq!(on_replicated_write(None, 2), Replicated::NeedsWholeExtent { have: 0 });
    }
}
