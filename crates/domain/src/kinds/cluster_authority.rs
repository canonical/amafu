use std::fmt;

use serde::{Deserialize, Serialize};

use crate::access::ClusterPolicy;
use crate::name::ObjectName;
use crate::resource::{Resource, Scope};
use crate::validation::{Validate, ValidationError};

pub const CLUSTER_AUTHORITY_NAME: &str = "cluster";

#[must_use]
pub fn cluster_authority_name() -> ObjectName {
    ObjectName::new(CLUSTER_AUTHORITY_NAME).unwrap_or_else(|_| unreachable!())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClusterAuthority;

impl Resource for ClusterAuthority {
    const KIND: &'static str = "ClusterAuthority";
    const PLURAL_NAME: &'static str = "cluster-authorities";
    const VERSION: u32 = 1;
    const SCOPE: Scope = Scope::Cluster;
    const CLUSTER_POLICY: ClusterPolicy = ClusterPolicy::NodeSecret;
    type Specification = ClusterAuthoritySpecification;
    type Status = ClusterAuthorityStatus;
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClusterAuthoritySpecification {
    #[serde(default)]
    pub cluster_name: String,
    pub certificate_pem: String,
    pub private_key_pem: String,
}

impl fmt::Debug for ClusterAuthoritySpecification {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ClusterAuthoritySpecification")
            .field("certificate_pem", &self.certificate_pem)
            .finish_non_exhaustive()
    }
}

impl Validate for ClusterAuthoritySpecification {
    fn validate(&self) -> Result<(), ValidationError> {
        let mut error = ValidationError::new();
        error.check(
            self.certificate_pem.contains("BEGIN CERTIFICATE"),
            "specification.certificate_pem",
            "must hold the authority's PEM certificate",
        );
        error.check(
            self.private_key_pem.contains("PRIVATE KEY"),
            "specification.private_key_pem",
            "must hold the authority's PEM private key",
        );
        error.into_result()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ClusterAuthorityStatus {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_private_key_never_shows_in_debug_output() {
        let specification = ClusterAuthoritySpecification {
            cluster_name: String::from("lab"),
            certificate_pem: String::from("-----BEGIN CERTIFICATE-----"),
            private_key_pem: String::from("-----BEGIN PRIVATE KEY----- secret"),
        };
        assert!(specification.validate().is_ok());
        assert!(!format!("{specification:?}").contains("secret"));
    }
}
