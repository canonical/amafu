#[cfg(test)]
mod lease_keeper {
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use amafu_controllers::node_lease::{LeaseKeeper, LeaseKeeperSettings};
    use amafu_domain::kinds::node_lease::{LeaseRefusal, LeaseTerms};
    use amafu_interfaces::{
        Clock, NodeLeaseAuthority, NodeLeaseError, NodeLeaseGrant, NodeLeaseState, ObjectStoreError,
        StoreError,
    };
    use amafu_simulated_world::VirtualClock;
    use time::OffsetDateTime;

    struct FlakyStore {
        clock: VirtualClock,
        terms: LeaseTerms,
        renewals: Mutex<Vec<OffsetDateTime>>,
    }

    #[async_trait::async_trait]
    impl NodeLeaseAuthority for FlakyStore {
        async fn acquire(&self, _terms: LeaseTerms) -> Result<NodeLeaseGrant, NodeLeaseError> {
            Ok(NodeLeaseGrant { epoch: 1, terms: self.terms })
        }

        async fn renew(&self, epoch: u64) -> Result<NodeLeaseGrant, NodeLeaseError> {
            let mut renewals = self.renewals.lock().unwrap_or_else(PoisonError::into_inner);
            renewals.push(self.clock.now());
            match renewals.len() {
                1 => Err(NodeLeaseError::Store(ObjectStoreError::Store(StoreError::Unavailable(
                    String::from("no leader can be reached"),
                )))),
                2 => Ok(NodeLeaseGrant { epoch, terms: self.terms }),
                _ => Err(NodeLeaseError::Refused(LeaseRefusal::Lost)),
            }
        }

        async fn surrender(&self, _epoch: u64) -> Result<(), NodeLeaseError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_failed_renewal_is_tried_again_soon_not_a_whole_interval_later() {
        let clock = VirtualClock::starting_at(OffsetDateTime::UNIX_EPOCH);
        let terms = LeaseTerms::new(Duration::from_secs(8), Duration::from_secs(8));
        let store = Arc::new(FlakyStore { clock: clock.clone(), terms, renewals: Mutex::default() });
        let settings = LeaseKeeperSettings::for_terms(terms);
        let keeping = tokio::spawn({
            let (store, clock) = (Arc::clone(&store), clock.clone());
            async move {
                let state = NodeLeaseState::new();
                LeaseKeeper { authority: store.as_ref(), clock: &clock, state: &state, settings }
                    .keep()
                    .await;
            }
        });
        for _ in 0..50 {
            tokio::task::yield_now().await;
            if store.renewals.lock().unwrap().len() >= 2 {
                break;
            }
            let _ = clock.advance_to_next_timer();
        }
        keeping.abort();
        let renewals = store.renewals.lock().unwrap().clone();
        assert!(renewals.len() >= 2, "{renewals:?}");
        assert_eq!(renewals[1] - renewals[0], time::Duration::try_from(settings.retry_delay).unwrap());
    }
}
