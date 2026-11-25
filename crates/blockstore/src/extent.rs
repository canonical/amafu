use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub const EXTENT_BYTES: u64 = 4 * 1024 * 1024;
pub const BLOCK_BYTES: u64 = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ExtentAddress {
    pub volume: Uuid,
    pub index: u64,
}

impl ExtentAddress {
    #[must_use]
    pub fn group(&self, groups: u32) -> u32 {
        let mut hasher = Sha256::new();
        hasher.update(self.volume.as_bytes());
        hasher.update(self.index.to_le_bytes());
        let digest = hasher.finalize();
        let mut first = [0_u8; 8];
        first.copy_from_slice(&digest[..8]);
        u32::try_from(u64::from_le_bytes(first) % u64::from(groups.max(1))).unwrap_or_default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtentSpan {
    pub extent: ExtentAddress,
    pub offset: u64,
    pub length: u64,
    pub buffer_offset: u64,
}

pub fn spans(volume: Uuid, offset: u64, length: u64) -> impl Iterator<Item = ExtentSpan> {
    let end = offset.saturating_add(length);
    let mut position = offset;
    std::iter::from_fn(move || {
        if position >= end {
            return None;
        }
        let index = position / EXTENT_BYTES;
        let within = position % EXTENT_BYTES;
        let length = (EXTENT_BYTES - within).min(end - position);
        let span = ExtentSpan {
            extent: ExtentAddress { volume, index },
            offset: within,
            length,
            buffer_offset: position - offset,
        };
        position += length;
        Some(span)
    })
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn a_range_inside_one_extent_is_one_span() {
        let volume = Uuid::from_u128(1);
        let all: Vec<ExtentSpan> = spans(volume, 4096, 8192).collect();
        assert_eq!(
            all,
            vec![ExtentSpan {
                extent: ExtentAddress { volume, index: 0 },
                offset: 4096,
                length: 8192,
                buffer_offset: 0
            }]
        );
    }

    #[test]
    fn a_range_across_a_boundary_is_split_where_the_next_extent_starts() {
        let volume = Uuid::from_u128(1);
        let all: Vec<ExtentSpan> = spans(volume, EXTENT_BYTES - 4096, 8192).collect();
        assert_eq!(all.len(), 2);
        assert_eq!((all[0].extent.index, all[0].offset, all[0].length), (0, EXTENT_BYTES - 4096, 4096));
        assert_eq!(
            (all[1].extent.index, all[1].offset, all[1].length, all[1].buffer_offset),
            (1, 0, 4096, 4096)
        );
    }

    proptest! {
        #[test]
        fn spans_cover_the_range_exactly_once(offset in 0_u64..(64 * EXTENT_BYTES), length in 0_u64..(16 * EXTENT_BYTES)) {
            let all: Vec<ExtentSpan> = spans(Uuid::from_u128(9), offset, length).collect();
            prop_assert_eq!(all.iter().map(|span| span.length).sum::<u64>(), length);
            let mut expected_buffer = 0;
            for span in &all {
                prop_assert_eq!(span.buffer_offset, expected_buffer);
                prop_assert!(span.offset + span.length <= EXTENT_BYTES);
                expected_buffer += span.length;
            }
        }

        #[test]
        fn every_extent_lands_in_one_of_the_groups(index in 0_u64..1_000_000, groups in 1_u32..4096) {
            let extent = ExtentAddress { volume: Uuid::from_u128(3), index };
            prop_assert!(extent.group(groups) < groups);
        }
    }
}
