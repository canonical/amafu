use std::collections::BTreeMap;
use std::fmt::Write;

use serde_json::Value;

use crate::access::{ClusterPolicy, ProjectPolicy};
use crate::change::{Change, ChangeError, apply_change, confirm_removal};
use crate::kinds::account_settings::{AccountSettings, AccountSetup, OidcClientSecret};
use crate::kinds::audit_sink::AuditSink;
use crate::kinds::block_device::BlockDevice;
use crate::kinds::certificate_revocation::CertificateRevocation;
use crate::kinds::cluster_address::{ClusterAddress, ClusterAddressCertificate, DashboardSessionKey};
use crate::kinds::cluster_authority::ClusterAuthority;
use crate::kinds::cluster_version::ClusterVersion;
use crate::kinds::environment_secret::EnvironmentSecret;
use crate::kinds::environment_settings::EnvironmentSettings;
use crate::kinds::external_network::ExternalNetwork;
use crate::kinds::floating_ip::FloatingIp;
use crate::kinds::guest_inventory::GuestInventory;
use crate::kinds::image::Image;
use crate::kinds::juju_controller::{JujuController, JujuControllerChange};
use crate::kinds::kubernetes_cluster::{KubernetesCluster, KubernetesClusterChange};
use crate::kinds::lxd_identity::LxdIdentity;
use crate::kinds::network::Network;
use crate::kinds::network_endpoint::NetworkEndpoint;
use crate::kinds::node::Node;
use crate::kinds::node_invitation::NodeInvitation;
use crate::kinds::node_lease::NodeLease;
use crate::kinds::operation::Operation;
use crate::kinds::security_group::SecurityGroup;
use crate::kinds::service_account::ServiceAccount;
use crate::kinds::signing_key::SigningKey;
use crate::kinds::ssh_key::{SshKey, SshKeyGroup};
use crate::kinds::storage_backend::StorageBackend;
use crate::kinds::storage_placement::{StoragePlacement, StoragePlacementShard};
use crate::kinds::user::{User, UserPassword};
use crate::kinds::vm::Vm;
use crate::kinds::volume::{Volume, VolumeKeyring, VolumeSnapshot};
use crate::name::{ObjectName, ProjectName};
use crate::object::Object;
use crate::object_id::ObjectId;
use crate::resource::{Resource, Scope};
use crate::validation::Validate;

#[derive(Debug, Clone, PartialEq)]
pub enum UntypedChange {
    Create {
        id: ObjectId,
        name: ObjectName,
        project: Option<ProjectName>,
        labels: BTreeMap<String, String>,
        specification: Value,
    },
    UpdateSpecification {
        expected_generation: Option<u64>,
        specification: Value,
    },
    UpdateStatus {
        observed_generation: u64,
        status: Value,
    },
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UntypedChangeError {
    #[error("the request body does not match the kind: {0}")]
    Malformed(String),
    #[error("the stored object cannot be decoded: {0}")]
    Corrupt(String),
    #[error(transparent)]
    Change(#[from] ChangeError),
}

type ApplyUntyped = fn(Option<&Value>, UntypedChange) -> Result<Value, UntypedChangeError>;
type ConfirmUntypedRemoval = fn(Option<&Value>) -> Result<(), UntypedChangeError>;
type CheckUntypedObject = fn(&Value) -> Result<(), UntypedChangeError>;
type IsReadable = fn(&Value) -> bool;

#[derive(Debug, Clone, Copy)]
pub struct KindDescriptor {
    pub kind: &'static str,
    pub plural_name: &'static str,
    pub version: u32,
    pub scope: Scope,
    pub cluster_policy: ClusterPolicy,
    pub project_policy: ProjectPolicy,
    pub apply_change: ApplyUntyped,
    pub confirm_removal: ConfirmUntypedRemoval,
    pub check_object: CheckUntypedObject,
    pub is_readable: IsReadable,
}

impl KindDescriptor {
    #[must_use]
    pub fn of<R: Resource>() -> Self {
        Self {
            kind: R::KIND,
            plural_name: R::PLURAL_NAME,
            version: R::VERSION,
            scope: R::SCOPE,
            cluster_policy: R::CLUSTER_POLICY,
            project_policy: R::PROJECT_POLICY,
            apply_change: apply_untyped::<R>,
            confirm_removal: confirm_untyped_removal::<R>,
            is_readable: is_readable::<R>,
            check_object: check_untyped_object::<R>,
        }
    }

    #[must_use]
    pub fn is_project_scoped(&self) -> bool {
        self.scope == Scope::Project
    }
}

#[must_use]
pub fn kinds() -> [KindDescriptor; 42] {
    [
        KindDescriptor::of::<Node>(),
        KindDescriptor::of::<NodeLease>(),
        KindDescriptor::of::<StorageBackend>(),
        KindDescriptor::of::<BlockDevice>(),
        KindDescriptor::of::<StoragePlacement>(),
        KindDescriptor::of::<StoragePlacementShard>(),
        KindDescriptor::of::<VolumeKeyring>(),
        KindDescriptor::of::<ExternalNetwork>(),
        KindDescriptor::of::<CertificateRevocation>(),
        KindDescriptor::of::<ClusterVersion>(),
        KindDescriptor::of::<ClusterAddress>(),
        KindDescriptor::of::<ClusterAddressCertificate>(),
        KindDescriptor::of::<ClusterAuthority>(),
        KindDescriptor::of::<DashboardSessionKey>(),
        KindDescriptor::of::<AuditSink>(),
        KindDescriptor::of::<Operation>(),
        KindDescriptor::of::<Vm>(),
        KindDescriptor::of::<Image>(),
        KindDescriptor::of::<Volume>(),
        KindDescriptor::of::<VolumeSnapshot>(),
        KindDescriptor::of::<Network>(),
        KindDescriptor::of::<SecurityGroup>(),
        KindDescriptor::of::<NetworkEndpoint>(),
        KindDescriptor::of::<FloatingIp>(),
        KindDescriptor::of::<ServiceAccount>(),
        KindDescriptor::of::<User>(),
        KindDescriptor::of::<UserPassword>(),
        KindDescriptor::of::<AccountSettings>(),
        KindDescriptor::of::<OidcClientSecret>(),
        KindDescriptor::of::<AccountSetup>(),
        KindDescriptor::of::<NodeInvitation>(),
        KindDescriptor::of::<SigningKey>(),
        KindDescriptor::of::<SshKey>(),
        KindDescriptor::of::<SshKeyGroup>(),
        KindDescriptor::of::<EnvironmentSecret>(),
        KindDescriptor::of::<EnvironmentSettings>(),
        KindDescriptor::of::<LxdIdentity>(),
        KindDescriptor::of::<GuestInventory>(),
        KindDescriptor::of::<KubernetesCluster>(),
        KindDescriptor::of::<KubernetesClusterChange>(),
        KindDescriptor::of::<JujuController>(),
        KindDescriptor::of::<JujuControllerChange>(),
    ]
}

#[must_use]
pub fn kind_reference() -> String {
    let mut document = String::from(
        "# Kinds\n\nGenerated from the kind registry by `cargo rig reference`. Do not edit it by hand.\n\n| Kind | Path | Version | Scope | Who may change it |\n|---|---|---|---|---|\n",
    );
    for descriptor in kinds() {
        let scope = if descriptor.is_project_scoped() { "project" } else { "cluster" };
        let writers = if descriptor.is_project_scoped() {
            match descriptor.project_policy {
                ProjectPolicy::ManagedByUsers => "members of the project",
                ProjectPolicy::ManagedByNodes => "nodes",
            }
        } else {
            match descriptor.cluster_policy {
                ClusterPolicy::ManagedByNodes => "nodes, and operators for their specification",
                ClusterPolicy::SharedInfrastructure => "operators",
                ClusterPolicy::AdminOnly => "admins",
                ClusterPolicy::NodeSecret => "admins, who can never read it back",
            }
        };
        let _ = writeln!(
            document,
            "| {} | `/v1/{}` | {} | {scope} | {writers} |",
            descriptor.kind, descriptor.plural_name, descriptor.version
        );
    }
    document
}

#[must_use]
pub fn kind_named(kind: &str) -> Option<KindDescriptor> {
    kinds().into_iter().find(|descriptor| descriptor.kind == kind)
}

#[must_use]
pub fn kind_with_plural_name(plural_name: &str) -> Option<KindDescriptor> {
    kinds().into_iter().find(|descriptor| descriptor.plural_name == plural_name)
}

fn decode_stored<R: Resource>(stored: Option<&Value>) -> Result<Option<Object<R>>, UntypedChangeError> {
    stored
        .map(|value| serde_json::from_value(value.clone()))
        .transpose()
        .map_err(|error| UntypedChangeError::Corrupt(error.to_string()))
}

fn decode_body<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, UntypedChangeError> {
    serde_json::from_value(value).map_err(|error| UntypedChangeError::Malformed(error.to_string()))
}

fn apply_untyped<R: Resource>(
    stored: Option<&Value>,
    change: UntypedChange,
) -> Result<Value, UntypedChangeError> {
    let current = decode_stored::<R>(stored)?;
    let change = match change {
        UntypedChange::Create { id, name, project, labels, specification } => {
            Change::<R>::Create { id, name, project, labels, specification: decode_body(specification)? }
        }
        UntypedChange::UpdateSpecification { expected_generation, specification } => {
            Change::UpdateSpecification { expected_generation, specification: decode_body(specification)? }
        }
        UntypedChange::UpdateStatus { observed_generation, status } => {
            Change::UpdateStatus { observed_generation, status: decode_body(status)? }
        }
        UntypedChange::Delete => Change::Delete,
    };
    let updated = apply_change(current, change)?;
    serde_json::to_value(updated).map_err(|error| UntypedChangeError::Corrupt(error.to_string()))
}

fn is_readable<R: Resource>(stored: &Value) -> bool {
    serde_json::from_value::<Object<R>>(stored.clone()).is_ok()
}

fn confirm_untyped_removal<R: Resource>(stored: Option<&Value>) -> Result<(), UntypedChangeError> {
    let current = decode_stored::<R>(stored)?;
    Ok(confirm_removal(current.as_ref())?)
}

fn check_untyped_object<R: Resource>(stored: &Value) -> Result<(), UntypedChangeError> {
    let object: Object<R> = decode_body(stored.clone())?;
    object
        .specification
        .validate()
        .map_err(|error| UntypedChangeError::Change(ChangeError::Invalid(error)))?;
    if object.metadata.observed_generation > object.metadata.generation {
        return Err(UntypedChangeError::Malformed(String::from(
            "the status claims a generation not yet reached",
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uuid::Uuid;

    use super::*;

    #[test]
    fn names_are_unique() {
        let all = kinds();
        for (index, descriptor) in all.iter().enumerate() {
            for other in &all[index + 1..] {
                assert_ne!(descriptor.kind, other.kind);
                assert_ne!(descriptor.plural_name, other.plural_name);
            }
        }
    }

    #[test]
    fn lookups_find_each_kind() {
        assert_eq!(kind_named("Vm").map(|descriptor| descriptor.plural_name), Some("vms"));
        assert_eq!(kind_with_plural_name("nodes").map(|descriptor| descriptor.kind), Some("Node"));
        assert!(kind_named("Bucket").is_none());
    }

    #[test]
    fn untyped_changes_apply_the_typed_rules() {
        let descriptor = kind_named("Vm").unwrap();
        let created = (descriptor.apply_change)(
            None,
            UntypedChange::Create {
                id: ObjectId::from_uuid(Uuid::new_v4()),
                name: ObjectName::new("web-1").unwrap(),
                project: Some(ProjectName::new("project-a").unwrap()),
                labels: BTreeMap::new(),
                specification: json!({"cpu_count": 2, "memory_mebibytes": 512, "boot": {"type": "kernel", "bundle": "test-guest"}}),
            },
        )
        .unwrap();
        assert_eq!(created["metadata"]["generation"], json!(1));
        assert_eq!(created["status"]["phase"], json!("pending"));

        let malformed = (descriptor.apply_change)(
            Some(&created),
            UntypedChange::UpdateSpecification {
                expected_generation: None,
                specification: json!({"cpu_count": "two"}),
            },
        );
        assert!(matches!(malformed, Err(UntypedChangeError::Malformed(_))));
        assert_eq!((descriptor.check_object)(&created), Ok(()));
        let mut oversized = created;
        oversized["specification"]["cpu_count"] = json!(100_000);
        assert!((descriptor.check_object)(&oversized).is_err());
    }
}
