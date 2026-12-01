use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::access::ClusterPolicy;
use crate::kinds::node::NodeRole;
use crate::name::{NodeName, ZoneName};
use crate::resource::{Resource, Scope};
use crate::validation::{Validate, ValidationError};

pub const MAXIMUM_USES: u32 = 100;
pub const MAXIMUM_ATTEMPTS: u32 = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeInvitation;

impl Resource for NodeInvitation {
    const KIND: &'static str = "NodeInvitation";
    const PLURAL_NAME: &'static str = "node-invitations";
    const VERSION: u32 = 1;
    const SCOPE: Scope = Scope::Cluster;
    const CLUSTER_POLICY: ClusterPolicy = ClusterPolicy::AdminOnly;
    type Specification = NodeInvitationSpecification;
    type Status = NodeInvitationStatus;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeInvitationSpecification {
    pub password_sha256: String,
    pub roles: BTreeSet<NodeRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<ZoneName>,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    pub uses: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown_on: Option<NodeName>,
}

impl NodeInvitationSpecification {
    #[must_use]
    pub fn is_usable_at(&self, now: OffsetDateTime) -> bool {
        self.uses > 0 && now < self.expires_at
    }
}

impl Validate for NodeInvitationSpecification {
    fn validate(&self) -> Result<(), ValidationError> {
        let mut error = ValidationError::new();
        error.check(
            self.password_sha256.len() == 64
                && self.password_sha256.chars().all(|digit| digit.is_ascii_hexdigit()),
            "specification.password_sha256",
            "must be a SHA-256 digest in hexadecimal",
        );
        error.check((1..=MAXIMUM_USES).contains(&self.uses), "specification.uses", "must be from 1 to 100");
        error.check(!self.roles.is_empty(), "specification.roles", "must name at least one role");
        error.check(
            !self.roles.contains(&NodeRole::Core) && !self.roles.contains(&NodeRole::Dashboard),
            "specification.roles",
            "can only be compute: growing the cluster store with a code is not available yet",
        );
        error.into_result()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NodeInvitationStatus {
    #[serde(default)]
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub joined: Vec<NodeName>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn invitation() -> NodeInvitationSpecification {
        NodeInvitationSpecification {
            password_sha256: "a".repeat(64),
            roles: BTreeSet::from([NodeRole::Compute]),
            zone: None,
            expires_at: OffsetDateTime::UNIX_EPOCH + time::Duration::hours(1),
            uses: 1,
            shown_on: None,
        }
    }

    #[test]
    fn an_invitation_joins_compute_nodes_until_it_expires_or_runs_out() {
        let compute = invitation();
        assert!(compute.validate().is_ok());
        assert!(compute.is_usable_at(OffsetDateTime::UNIX_EPOCH));
        assert!(!compute.is_usable_at(OffsetDateTime::UNIX_EPOCH + time::Duration::hours(2)));
        assert!(
            !NodeInvitationSpecification { uses: 0, ..compute.clone() }
                .is_usable_at(OffsetDateTime::UNIX_EPOCH)
        );
        let core = NodeInvitationSpecification { roles: BTreeSet::from([NodeRole::Core]), ..compute };
        assert!(core.validate().is_err());
    }
}
