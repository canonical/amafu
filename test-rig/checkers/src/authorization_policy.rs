use amafu_domain::access::Role::{self, Admin, Member, Operator, Viewer};
use amafu_domain::access::Verb::{self, Create, Delete, Get, List, Update, Watch};

struct Row {
    role: Role,
    kind: &'static str,
    in_own_project: &'static [Verb],
    in_other_project: &'static [Verb],
}

const EVERY_VERB: &[Verb] = &[Get, List, Watch, Create, Update, Delete];
const READ: &[Verb] = &[Get, List, Watch];
const READ_AND_UPDATE: &[Verb] = &[Get, List, Watch, Update];
const NOTHING: &[Verb] = &[];
const READ_AND_DELETE: &[Verb] = &[Get, List, Watch, Delete];
const WRITE_ONLY: &[Verb] = &[Create, Update, Delete];

const TABLE: &[Row] = &[
    Row { role: Admin, kind: "ClusterAddress", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "ClusterAddress", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Member, kind: "ClusterAddress", in_own_project: READ, in_other_project: READ },
    Row { role: Viewer, kind: "ClusterAddress", in_own_project: READ, in_other_project: READ },
    Row {
        role: Admin,
        kind: "ClusterAddressCertificate",
        in_own_project: WRITE_ONLY,
        in_other_project: WRITE_ONLY,
    },
    Row {
        role: Operator,
        kind: "ClusterAddressCertificate",
        in_own_project: NOTHING,
        in_other_project: NOTHING,
    },
    Row {
        role: Member,
        kind: "ClusterAddressCertificate",
        in_own_project: NOTHING,
        in_other_project: NOTHING,
    },
    Row {
        role: Viewer,
        kind: "ClusterAddressCertificate",
        in_own_project: NOTHING,
        in_other_project: NOTHING,
    },
    Row {
        role: Admin,
        kind: "DashboardSessionKey",
        in_own_project: WRITE_ONLY,
        in_other_project: WRITE_ONLY,
    },
    Row { role: Operator, kind: "DashboardSessionKey", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Member, kind: "DashboardSessionKey", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Viewer, kind: "DashboardSessionKey", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Admin, kind: "VolumeKeyring", in_own_project: WRITE_ONLY, in_other_project: WRITE_ONLY },
    Row { role: Operator, kind: "VolumeKeyring", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Member, kind: "VolumeKeyring", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Viewer, kind: "VolumeKeyring", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Admin, kind: "ExternalNetwork", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "ExternalNetwork", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Member, kind: "ExternalNetwork", in_own_project: READ, in_other_project: READ },
    Row { role: Viewer, kind: "ExternalNetwork", in_own_project: READ, in_other_project: READ },
    Row {
        role: Admin,
        kind: "CertificateRevocation",
        in_own_project: EVERY_VERB,
        in_other_project: EVERY_VERB,
    },
    Row { role: Operator, kind: "CertificateRevocation", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Member, kind: "CertificateRevocation", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Viewer, kind: "CertificateRevocation", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Admin, kind: "AuditSink", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "AuditSink", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Member, kind: "AuditSink", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Viewer, kind: "AuditSink", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Admin, kind: "ClusterVersion", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "ClusterVersion", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Member, kind: "ClusterVersion", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Viewer, kind: "ClusterVersion", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Admin, kind: "NodeLease", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "NodeLease", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Member, kind: "NodeLease", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Viewer, kind: "NodeLease", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Admin, kind: "Operation", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "Operation", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Member, kind: "Operation", in_own_project: READ, in_other_project: READ },
    Row { role: Viewer, kind: "Operation", in_own_project: READ, in_other_project: READ },
    Row { role: Admin, kind: "NetworkEndpoint", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "NetworkEndpoint", in_own_project: READ, in_other_project: NOTHING },
    Row { role: Member, kind: "NetworkEndpoint", in_own_project: READ, in_other_project: NOTHING },
    Row { role: Viewer, kind: "NetworkEndpoint", in_own_project: READ, in_other_project: NOTHING },
    Row { role: Admin, kind: "FloatingIp", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "FloatingIp", in_own_project: EVERY_VERB, in_other_project: NOTHING },
    Row { role: Member, kind: "FloatingIp", in_own_project: EVERY_VERB, in_other_project: NOTHING },
    Row { role: Viewer, kind: "FloatingIp", in_own_project: READ, in_other_project: NOTHING },
    Row { role: Admin, kind: "StorageBackend", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "StorageBackend", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Member, kind: "StorageBackend", in_own_project: READ, in_other_project: READ },
    Row { role: Viewer, kind: "StorageBackend", in_own_project: READ, in_other_project: READ },
    Row { role: Admin, kind: "Node", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "Node", in_own_project: READ_AND_UPDATE, in_other_project: READ_AND_UPDATE },
    Row { role: Member, kind: "Node", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Viewer, kind: "Node", in_own_project: NOTHING, in_other_project: NOTHING },
    Row {
        role: Admin,
        kind: "BlockDevice",
        in_own_project: READ_AND_DELETE,
        in_other_project: READ_AND_DELETE,
    },
    Row { role: Operator, kind: "BlockDevice", in_own_project: READ, in_other_project: READ },
    Row { role: Member, kind: "BlockDevice", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Viewer, kind: "BlockDevice", in_own_project: NOTHING, in_other_project: NOTHING },
    Row {
        role: Admin,
        kind: "StoragePlacement",
        in_own_project: READ_AND_DELETE,
        in_other_project: READ_AND_DELETE,
    },
    Row { role: Operator, kind: "StoragePlacement", in_own_project: READ, in_other_project: READ },
    Row { role: Member, kind: "StoragePlacement", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Viewer, kind: "StoragePlacement", in_own_project: NOTHING, in_other_project: NOTHING },
    Row {
        role: Admin,
        kind: "StoragePlacementShard",
        in_own_project: READ_AND_DELETE,
        in_other_project: READ_AND_DELETE,
    },
    Row { role: Operator, kind: "StoragePlacementShard", in_own_project: READ, in_other_project: READ },
    Row { role: Member, kind: "StoragePlacementShard", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Viewer, kind: "StoragePlacementShard", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Admin, kind: "Vm", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "Vm", in_own_project: EVERY_VERB, in_other_project: NOTHING },
    Row { role: Member, kind: "Vm", in_own_project: EVERY_VERB, in_other_project: NOTHING },
    Row { role: Viewer, kind: "Vm", in_own_project: READ, in_other_project: NOTHING },
    Row { role: Admin, kind: "Image", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "Image", in_own_project: EVERY_VERB, in_other_project: NOTHING },
    Row { role: Member, kind: "Image", in_own_project: EVERY_VERB, in_other_project: NOTHING },
    Row { role: Viewer, kind: "Image", in_own_project: READ, in_other_project: NOTHING },
    Row { role: Admin, kind: "Volume", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "Volume", in_own_project: EVERY_VERB, in_other_project: NOTHING },
    Row { role: Member, kind: "Volume", in_own_project: EVERY_VERB, in_other_project: NOTHING },
    Row { role: Viewer, kind: "Volume", in_own_project: READ, in_other_project: NOTHING },
    Row { role: Admin, kind: "VolumeSnapshot", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "VolumeSnapshot", in_own_project: EVERY_VERB, in_other_project: NOTHING },
    Row { role: Member, kind: "VolumeSnapshot", in_own_project: EVERY_VERB, in_other_project: NOTHING },
    Row { role: Viewer, kind: "VolumeSnapshot", in_own_project: READ, in_other_project: NOTHING },
    Row { role: Admin, kind: "Network", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "Network", in_own_project: EVERY_VERB, in_other_project: NOTHING },
    Row { role: Member, kind: "Network", in_own_project: EVERY_VERB, in_other_project: NOTHING },
    Row { role: Viewer, kind: "Network", in_own_project: READ, in_other_project: NOTHING },
    Row { role: Admin, kind: "SecurityGroup", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "SecurityGroup", in_own_project: EVERY_VERB, in_other_project: NOTHING },
    Row { role: Member, kind: "SecurityGroup", in_own_project: EVERY_VERB, in_other_project: NOTHING },
    Row { role: Viewer, kind: "SecurityGroup", in_own_project: READ, in_other_project: NOTHING },
    Row { role: Admin, kind: "SshKey", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "SshKey", in_own_project: EVERY_VERB, in_other_project: NOTHING },
    Row { role: Member, kind: "SshKey", in_own_project: EVERY_VERB, in_other_project: NOTHING },
    Row { role: Viewer, kind: "SshKey", in_own_project: READ, in_other_project: NOTHING },
    Row { role: Admin, kind: "SshKeyGroup", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "SshKeyGroup", in_own_project: EVERY_VERB, in_other_project: NOTHING },
    Row { role: Member, kind: "SshKeyGroup", in_own_project: EVERY_VERB, in_other_project: NOTHING },
    Row { role: Viewer, kind: "SshKeyGroup", in_own_project: READ, in_other_project: NOTHING },
    Row { role: Admin, kind: "SigningKey", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "SigningKey", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Member, kind: "SigningKey", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Viewer, kind: "SigningKey", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Admin, kind: "ClusterAuthority", in_own_project: WRITE_ONLY, in_other_project: WRITE_ONLY },
    Row { role: Operator, kind: "ClusterAuthority", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Member, kind: "ClusterAuthority", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Viewer, kind: "ClusterAuthority", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Admin, kind: "UserPassword", in_own_project: WRITE_ONLY, in_other_project: WRITE_ONLY },
    Row { role: Operator, kind: "UserPassword", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Member, kind: "UserPassword", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Viewer, kind: "UserPassword", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Admin, kind: "OidcClientSecret", in_own_project: WRITE_ONLY, in_other_project: WRITE_ONLY },
    Row { role: Operator, kind: "OidcClientSecret", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Member, kind: "OidcClientSecret", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Viewer, kind: "OidcClientSecret", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Admin, kind: "AccountSetup", in_own_project: WRITE_ONLY, in_other_project: WRITE_ONLY },
    Row { role: Operator, kind: "AccountSetup", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Member, kind: "AccountSetup", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Viewer, kind: "AccountSetup", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Admin, kind: "NodeInvitation", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "NodeInvitation", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Member, kind: "NodeInvitation", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Viewer, kind: "NodeInvitation", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Admin, kind: "User", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "User", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Member, kind: "User", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Viewer, kind: "User", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Admin, kind: "AccountSettings", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "AccountSettings", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Member, kind: "AccountSettings", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Viewer, kind: "AccountSettings", in_own_project: NOTHING, in_other_project: NOTHING },
    Row {
        role: Admin,
        kind: "EnvironmentSettings",
        in_own_project: EVERY_VERB,
        in_other_project: EVERY_VERB,
    },
    Row { role: Operator, kind: "EnvironmentSettings", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Member, kind: "EnvironmentSettings", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Viewer, kind: "EnvironmentSettings", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Admin, kind: "LxdIdentity", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "LxdIdentity", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Member, kind: "LxdIdentity", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Viewer, kind: "LxdIdentity", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Admin, kind: "GuestInventory", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "GuestInventory", in_own_project: READ, in_other_project: NOTHING },
    Row { role: Member, kind: "GuestInventory", in_own_project: READ, in_other_project: NOTHING },
    Row { role: Viewer, kind: "GuestInventory", in_own_project: READ, in_other_project: NOTHING },
    Row { role: Admin, kind: "EnvironmentSecret", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "EnvironmentSecret", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Member, kind: "EnvironmentSecret", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Viewer, kind: "EnvironmentSecret", in_own_project: NOTHING, in_other_project: NOTHING },
    Row { role: Admin, kind: "KubernetesCluster", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "KubernetesCluster", in_own_project: READ, in_other_project: NOTHING },
    Row { role: Member, kind: "KubernetesCluster", in_own_project: READ, in_other_project: NOTHING },
    Row { role: Viewer, kind: "KubernetesCluster", in_own_project: READ, in_other_project: NOTHING },
    Row { role: Admin, kind: "JujuController", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "JujuController", in_own_project: READ, in_other_project: NOTHING },
    Row { role: Member, kind: "JujuController", in_own_project: READ, in_other_project: NOTHING },
    Row { role: Viewer, kind: "JujuController", in_own_project: READ, in_other_project: NOTHING },
    Row { role: Admin, kind: "ServiceAccount", in_own_project: EVERY_VERB, in_other_project: EVERY_VERB },
    Row { role: Operator, kind: "ServiceAccount", in_own_project: EVERY_VERB, in_other_project: NOTHING },
    Row { role: Member, kind: "ServiceAccount", in_own_project: EVERY_VERB, in_other_project: NOTHING },
    Row { role: Viewer, kind: "ServiceAccount", in_own_project: READ, in_other_project: NOTHING },
    Row {
        role: Admin,
        kind: "KubernetesClusterChange",
        in_own_project: EVERY_VERB,
        in_other_project: EVERY_VERB,
    },
    Row {
        role: Operator,
        kind: "KubernetesClusterChange",
        in_own_project: EVERY_VERB,
        in_other_project: NOTHING,
    },
    Row {
        role: Member,
        kind: "KubernetesClusterChange",
        in_own_project: EVERY_VERB,
        in_other_project: NOTHING,
    },
    Row { role: Viewer, kind: "KubernetesClusterChange", in_own_project: READ, in_other_project: NOTHING },
    Row {
        role: Admin,
        kind: "JujuControllerChange",
        in_own_project: EVERY_VERB,
        in_other_project: EVERY_VERB,
    },
    Row {
        role: Operator,
        kind: "JujuControllerChange",
        in_own_project: EVERY_VERB,
        in_other_project: NOTHING,
    },
    Row { role: Member, kind: "JujuControllerChange", in_own_project: EVERY_VERB, in_other_project: NOTHING },
    Row { role: Viewer, kind: "JujuControllerChange", in_own_project: READ, in_other_project: NOTHING },
];

#[must_use]
pub fn expected(role: Role, verb: Verb, kind: &str, is_own_project: bool) -> Option<bool> {
    let row = TABLE.iter().find(|row| row.role == role && row.kind == kind)?;
    let allowed = if is_own_project { row.in_own_project } else { row.in_other_project };
    Some(allowed.contains(&verb))
}

#[must_use]
pub fn covered_kinds() -> Vec<&'static str> {
    let mut kinds: Vec<&'static str> = TABLE.iter().map(|row| row.kind).collect();
    kinds.dedup();
    kinds
}

#[cfg(test)]
mod tests {
    use amafu_domain::registry::kinds;

    use super::*;

    #[test]
    fn every_registered_kind_and_role_has_an_expectation() {
        for kind in kinds() {
            for role in Role::ALL {
                assert!(expected(role, Get, kind.kind, true).is_some(), "{role} {}", kind.kind);
            }
        }
    }
}
