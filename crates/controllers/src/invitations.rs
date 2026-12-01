use std::sync::Arc;
use std::time::Duration;

use amafu_domain::kinds::node_invitation::NodeInvitation;
use amafu_domain::{Change, Object, ObjectReference};
use amafu_interfaces::objects::{apply, get, list, remove};
use amafu_interfaces::{ActionError, Clock, Consistency, Store};
use amafu_reconciler::{Controller, KeyMapping, WatchedKind};
use time::OffsetDateTime;

const REVISIT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvitationObservation {
    pub exists: bool,
    pub is_deleting: bool,
    pub has_expired: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvitationAction {
    Delete,
    Remove,
}

#[must_use]
pub fn plan_invitation(observation: &InvitationObservation) -> Vec<InvitationAction> {
    match (observation.exists, observation.is_deleting, observation.has_expired) {
        (true, true, _) => vec![InvitationAction::Remove],
        (true, false, true) => vec![InvitationAction::Delete],
        _ => Vec::new(),
    }
}

pub struct InvitationsController {
    store: Arc<dyn Store>,
    clock: Arc<dyn Clock>,
}

impl InvitationsController {
    #[must_use]
    pub fn new(store: Arc<dyn Store>, clock: Arc<dyn Clock>) -> Self {
        Self { store, clock }
    }
}

fn has_expired(invitation: &Object<NodeInvitation>, now: OffsetDateTime) -> bool {
    !invitation.specification.is_usable_at(now)
}

impl Controller for InvitationsController {
    type Key = ObjectReference;
    type Observation = InvitationObservation;
    type Action = InvitationAction;

    const NAME: &'static str = "node-invitations";
    const WATCHES: &'static [WatchedKind<ObjectReference>] = &[WatchedKind {
        kind: "NodeInvitation",
        mapping: KeyMapping::ObjectKey(|reference| Some(reference.clone())),
    }];

    async fn discover_keys(&self) -> Result<Vec<ObjectReference>, ActionError> {
        let invitations =
            list::<NodeInvitation>(self.store.as_ref(), None, Consistency::Linearizable).await?;
        Ok(invitations.iter().map(Object::reference).collect())
    }

    async fn observe(&self, key: &ObjectReference) -> Result<InvitationObservation, ActionError> {
        let found = get::<NodeInvitation>(self.store.as_ref(), key, Consistency::Linearizable).await?;
        Ok(found.map_or(
            InvitationObservation { exists: false, is_deleting: false, has_expired: false },
            |invitation| InvitationObservation {
                exists: true,
                is_deleting: invitation.metadata.is_deleting,
                has_expired: has_expired(&invitation, self.clock.now()),
            },
        ))
    }

    fn plan(&self, observation: &InvitationObservation) -> Vec<InvitationAction> {
        plan_invitation(observation)
    }

    async fn apply(&self, key: &ObjectReference, action: InvitationAction) -> Result<(), ActionError> {
        match action {
            InvitationAction::Delete => {
                apply::<NodeInvitation>(self.store.as_ref(), key, Change::Delete).await?;
            }
            InvitationAction::Remove => remove::<NodeInvitation>(self.store.as_ref(), key).await?,
        }
        Ok(())
    }

    fn revisit_after(&self, _observation: &InvitationObservation) -> Option<Duration> {
        Some(REVISIT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_invitations_are_deleted_then_removed() {
        let observed =
            |exists, is_deleting, has_expired| InvitationObservation { exists, is_deleting, has_expired };
        assert_eq!(plan_invitation(&observed(true, false, true)), vec![InvitationAction::Delete]);
        assert_eq!(plan_invitation(&observed(true, true, false)), vec![InvitationAction::Remove]);
        assert_eq!(plan_invitation(&observed(true, false, false)), Vec::new());
        assert_eq!(plan_invitation(&observed(false, false, false)), Vec::new());
    }
}
