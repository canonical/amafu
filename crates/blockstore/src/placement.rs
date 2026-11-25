use std::collections::BTreeSet;

use amafu_domain::kinds::block_device::DiskId;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub disk: DiskId,
    pub failure_domain: String,
    pub weight: u32,
}

fn uniform(group: u32, disk: DiskId) -> f64 {
    let mut hasher = Sha256::new();
    hasher.update(group.to_le_bytes());
    hasher.update(disk.0.as_bytes());
    let digest = hasher.finalize();
    let mut first = [0_u8; 8];
    first.copy_from_slice(&digest[..8]);
    let bits = u32::try_from(u64::from_le_bytes(first) >> 32).unwrap_or(u32::MAX);
    (f64::from(bits) + 1.0) / (f64::from(u32::MAX) + 2.0)
}

fn score(group: u32, candidate: &Candidate) -> f64 {
    f64::from(candidate.weight) / -uniform(group, candidate.disk).ln()
}

#[must_use]
pub fn place(group: u32, candidates: &[Candidate], pieces: usize) -> Vec<DiskId> {
    let mut ranked: Vec<(f64, &Candidate)> = candidates
        .iter()
        .filter(|candidate| candidate.weight > 0)
        .map(|candidate| (score(group, candidate), candidate))
        .collect();
    ranked.sort_by(|left, right| right.0.total_cmp(&left.0).then(left.1.disk.cmp(&right.1.disk)));
    let mut used_domains = BTreeSet::new();
    let mut chosen = Vec::new();
    for (_, candidate) in ranked {
        if chosen.len() == pieces {
            break;
        }
        if used_domains.insert(candidate.failure_domain.as_str()) {
            chosen.push(candidate.disk);
        }
    }
    chosen
}

#[must_use]
pub fn failure_domains(candidates: &[Candidate]) -> usize {
    candidates.iter().map(|candidate| candidate.failure_domain.as_str()).collect::<BTreeSet<_>>().len()
}

#[cfg(test)]
#[allow(clippy::cast_precision_loss)]
mod tests {
    use std::collections::BTreeMap;

    use proptest::prelude::*;

    use super::*;

    fn disk(number: u128) -> DiskId {
        DiskId(uuid::Uuid::from_u128(number))
    }

    fn candidate(number: u128, domain: &str, weight: u32) -> Candidate {
        Candidate { disk: disk(number), failure_domain: domain.to_owned(), weight }
    }

    fn cluster(nodes: u128, disks_per_node: u128) -> Vec<Candidate> {
        (0..nodes)
            .flat_map(|node| {
                (0..disks_per_node)
                    .map(move |slot| candidate(node * 100 + slot, &format!("node-{node}"), 1000))
            })
            .collect()
    }

    fn share_of_groups(candidates: &[Candidate], groups: u32, pieces: usize) -> BTreeMap<DiskId, usize> {
        let mut shares = BTreeMap::new();
        for group in 0..groups {
            for disk in place(group, candidates, pieces) {
                *shares.entry(disk).or_insert(0) += 1;
            }
        }
        shares
    }

    #[test]
    fn every_piece_of_a_group_lands_in_its_own_failure_domain() {
        let candidates = cluster(4, 3);
        for group in 0..256 {
            let chosen = place(group, &candidates, 3);
            let domains: BTreeSet<u128> = chosen.iter().map(|disk| disk.0.as_u128() / 100).collect();
            assert_eq!(chosen.len(), 3);
            assert_eq!(domains.len(), 3);
        }
    }

    #[test]
    fn fewer_failure_domains_than_pieces_give_fewer_pieces() {
        let candidates = cluster(2, 4);
        assert_eq!(place(7, &candidates, 3).len(), 2);
    }

    #[test]
    fn disks_receive_groups_in_proportion_to_their_size() {
        let mut candidates = cluster(6, 1);
        candidates[0].weight = 2000;
        let shares = share_of_groups(&candidates, 4096, 3);
        let big = shares[&candidates[0].disk] as f64;
        let small = shares[&candidates[1].disk] as f64;
        assert!(big / small > 1.5, "{big} against {small}");
    }

    #[test]
    fn groups_are_balanced_within_ten_percent_on_equal_disks() {
        let candidates = cluster(6, 2);
        let shares = share_of_groups(&candidates, 4096, 3);
        let mean = shares.values().sum::<usize>() as f64 / shares.len() as f64;
        for share in shares.values() {
            assert!((*share as f64 - mean).abs() / mean < 0.10, "{share} against a mean of {mean}");
        }
    }

    proptest! {
        #[test]
        fn adding_a_failure_domain_moves_only_about_its_share_of_pieces(extra in 0_u128..10) {
            let before = cluster(5, 2);
            let mut after = before.clone();
            after.push(candidate(900 + extra, "node-new", 2000));
            let groups = 1024;
            let moved: usize = (0..groups)
                .map(|group| {
                    let old: BTreeSet<DiskId> = place(group, &before, 3).into_iter().collect();
                    place(group, &after, 3).into_iter().filter(|disk| !old.contains(disk)).count()
                })
                .sum();
            let pieces = groups as usize * 3;
            prop_assert!(moved * 4 < pieces, "{moved} of {pieces} pieces moved");
        }
    }
}
