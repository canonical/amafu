use std::collections::BTreeSet;

use serde_json::Value;

use crate::kinds::block_device::{BlockDeviceStatus, DiskId};
use crate::kinds::node::NodeRole;
use crate::kinds::storage_placement::PlacementGroup;
use crate::name::NodeName;

const CLUSTER_WIDE_KINDS: &[&str] = &[
    "ClusterVersion",
    "Image",
    "StorageBackend",
    "Network",
    "SecurityGroup",
    "ExternalNetwork",
    "LxdIdentity",
    "StoragePlacement",
    "StoragePlacementShard",
    "VolumeKeyring",
];

pub const SUBSCRIBED_KINDS: &[&str] = &[
    "ClusterVersion",
    "Image",
    "StorageBackend",
    "Network",
    "SecurityGroup",
    "ExternalNetwork",
    "Node",
    "Vm",
    "Volume",
    "NetworkEndpoint",
    "FloatingIp",
    "CertificateRevocation",
    "LxdIdentity",
    "GuestInventory",
    "BlockDevice",
    "StoragePlacement",
    "StoragePlacementShard",
    "VolumeKeyring",
];

#[must_use]
pub fn depends_on_hosted_vms(kind: &str) -> bool {
    matches!(kind, "Volume" | "NetworkEndpoint")
}

type ProjectAndName = (String, String);

fn text<'object>(object: &'object Value, pointer: &str) -> Option<&'object str> {
    object.pointer(pointer).and_then(Value::as_str)
}

fn project_and_name(object: &Value) -> ProjectAndName {
    (
        text(object, "/metadata/project").unwrap_or_default().to_owned(),
        text(object, "/metadata/name").unwrap_or_default().to_owned(),
    )
}

fn is_deleting(object: &Value) -> bool {
    object.pointer("/metadata/is_deleting").and_then(Value::as_bool).unwrap_or(false)
}

fn names_node(object: &Value, pointer: &str, node: &NodeName) -> bool {
    text(object, pointer) == Some(node.as_str())
}

fn takes_part_in_migration(vm: &Value, node: &NodeName) -> bool {
    let is_active = matches!(
        text(vm, "/status/migration/phase"),
        Some("preparing" | "destination-ready" | "copying" | "copied" | "switched-over")
    );
    is_active
        && (names_node(vm, "/status/migration/source", node)
            || names_node(vm, "/status/migration/destination", node))
}

fn without_migration(object: &Value) -> Value {
    let mut stripped = object.clone();
    if let Some(status) = stripped.get_mut("status").and_then(Value::as_object_mut) {
        status.remove("migration");
    }
    if let Some(metadata) = stripped.get_mut("metadata").and_then(Value::as_object_mut) {
        metadata.remove("observed_generation");
        metadata.remove("version");
    }
    stripped
}

fn without_status(object: &Value) -> Value {
    let mut stripped = object.clone();
    if let Some(fields) = stripped.as_object_mut() {
        fields.remove("status");
    }
    if let Some(metadata) = stripped.get_mut("metadata").and_then(Value::as_object_mut) {
        metadata.remove("observed_generation");
    }
    stripped
}

fn changes_only_status(before: &Value, after: &Value) -> bool {
    without_status(before) == without_status(after)
}

fn node_set(object: &Value, pointer: &str) -> BTreeSet<String> {
    object
        .pointer(pointer)
        .and_then(Value::as_array)
        .map(|values| values.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default()
}

#[must_use]
pub fn depends_on_own_disks(kind: &str) -> bool {
    matches!(kind, "StoragePlacement" | "StoragePlacementShard")
}

fn without_groups(object: &Value) -> Value {
    let mut stripped = without_status(object);
    if let Some(metadata) = stripped.get_mut("metadata").and_then(Value::as_object_mut) {
        metadata.remove("generation");
    }
    if let Some(specification) = stripped.get_mut("specification").and_then(Value::as_object_mut) {
        specification.remove("groups");
    }
    stripped
}

fn groups_of(object: &Value) -> Option<Vec<PlacementGroup>> {
    serde_json::from_value(object.pointer("/specification/groups")?.clone()).ok()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeSlice {
    node: NodeName,
    hosted_vms: BTreeSet<ProjectAndName>,
    hosted_projects: BTreeSet<String>,
    used_volumes: BTreeSet<ProjectAndName>,
    own_disks: BTreeSet<DiskId>,
}

impl NodeSlice {
    #[must_use]
    pub fn new(node: NodeName) -> Self {
        Self {
            node,
            hosted_vms: BTreeSet::new(),
            hosted_projects: BTreeSet::new(),
            used_volumes: BTreeSet::new(),
            own_disks: BTreeSet::new(),
        }
    }

    pub fn learn_disks<'devices>(&mut self, devices: impl IntoIterator<Item = &'devices Value>) {
        self.own_disks = devices
            .into_iter()
            .filter(|device| names_node(device, "/specification/node", &self.node))
            .filter_map(|device| {
                serde_json::from_value::<BlockDeviceStatus>(device.get("status")?.clone()).ok()
            })
            .filter_map(|status| status.claimed_disk())
            .collect();
    }

    fn only_promotes_where_it_is_primary(&self, current: &Value, updated: &Value) -> bool {
        let (Some(before), Some(after)) = (groups_of(current), groups_of(updated)) else {
            return false;
        };
        let changed: Vec<(&PlacementGroup, &PlacementGroup)> =
            before.iter().zip(&after).filter(|(old, new)| old != new).collect();
        without_groups(current) == without_groups(updated)
            && before.len() == after.len()
            && !changed.is_empty()
            && changed.iter().all(|(old, new)| {
                old.primary().is_some_and(|primary| self.own_disks.contains(&primary))
                    && old.is_promotion_to(new)
            })
    }

    #[must_use]
    pub fn node(&self) -> &NodeName {
        &self.node
    }

    pub fn learn_vms<'vms>(&mut self, vms: impl IntoIterator<Item = &'vms Value>) {
        self.hosted_vms.clear();
        self.hosted_projects.clear();
        self.used_volumes.clear();
        let is_hosted = |vm: &&Value| {
            names_node(vm, "/status/node", &self.node) || takes_part_in_migration(vm, &self.node)
        };
        for vm in vms.into_iter().filter(is_hosted) {
            let (project, name) = project_and_name(vm);
            let volumes =
                vm.pointer("/specification/volumes").and_then(Value::as_array).into_iter().flatten();
            for volume in volumes.filter_map(Value::as_str) {
                self.used_volumes.insert((project.clone(), volume.to_owned()));
            }
            self.hosted_projects.insert(project.clone());
            self.hosted_vms.insert((project, name));
        }
    }

    #[must_use]
    pub fn would_host(&self, vm: &Value) -> bool {
        names_node(vm, "/status/node", &self.node) || takes_part_in_migration(vm, &self.node)
    }

    #[must_use]
    pub fn accounts_for(&self, vm: &Value) -> bool {
        let (project, name) = project_and_name(vm);
        let volumes = vm.pointer("/specification/volumes").and_then(Value::as_array).into_iter().flatten();
        self.hosts_vm(&project, &name)
            && volumes
                .filter_map(Value::as_str)
                .all(|volume| self.used_volumes.contains(&(project.clone(), volume.to_owned())))
    }

    #[must_use]
    pub fn hosts_vm(&self, project: &str, name: &str) -> bool {
        self.hosted_vms.contains(&(project.to_owned(), name.to_owned()))
    }

    #[must_use]
    pub fn includes(&self, kind: &str, object: &Value) -> bool {
        if CLUSTER_WIDE_KINDS.contains(&kind) {
            return true;
        }
        match kind {
            "Node" => text(object, "/metadata/name") == Some(self.node.as_str()),
            "Vm" => {
                names_node(object, "/status/node", &self.node) || takes_part_in_migration(object, &self.node)
            }
            "Volume" => {
                self.used_volumes.contains(&project_and_name(object))
                    || names_node(object, "/status/provisioned/node", &self.node)
            }
            "NetworkEndpoint" => {
                self.hosted_projects.contains(&project_and_name(object).0)
                    || names_node(object, "/specification/node", &self.node)
            }
            "FloatingIp" => names_node(object, "/status/binding/node", &self.node),
            "GuestInventory" => self.owns_inventory(object),
            "BlockDevice" => names_node(object, "/specification/node", &self.node),
            _ => false,
        }
    }

    fn owns_inventory(&self, inventory: &Value) -> bool {
        let (project, name) = project_and_name(inventory);
        self.hosts_vm(&project, &name) || names_node(inventory, "/specification/node", &self.node)
    }

    #[must_use]
    pub fn may_write(
        &self,
        roles: &BTreeSet<NodeRole>,
        kind: &str,
        before: Option<&Value>,
        after: Option<&Value>,
    ) -> bool {
        match (before, after) {
            (None, None) => false,
            (None, Some(created)) => self.may_create(roles, kind, created),
            (Some(current), Some(updated)) => self.may_update(kind, current, updated),
            (Some(current), None) => self.may_remove(kind, current),
        }
    }

    fn may_create(&self, roles: &BTreeSet<NodeRole>, kind: &str, created: &Value) -> bool {
        match kind {
            "Node" => {
                let claimed: BTreeSet<String> = node_set(created, "/specification/roles");
                let held: BTreeSet<String> = roles
                    .iter()
                    .filter_map(|role| serde_json::to_value(role).ok())
                    .filter_map(|role| role.as_str().map(str::to_owned))
                    .collect();
                text(created, "/metadata/name") == Some(self.node.as_str()) && claimed.is_subset(&held)
            }
            "NetworkEndpoint" => self.owns_endpoint(created),
            "GuestInventory" => self.records_hosted_inventory(created),
            "BlockDevice" => names_node(created, "/specification/node", &self.node),
            _ => false,
        }
    }

    fn records_hosted_inventory(&self, inventory: &Value) -> bool {
        let (project, name) = project_and_name(inventory);
        self.hosts_vm(&project, &name) && names_node(inventory, "/specification/node", &self.node)
    }

    fn may_update(&self, kind: &str, current: &Value, updated: &Value) -> bool {
        if kind == "NetworkEndpoint" {
            let is_same = project_and_name(current) == project_and_name(updated);
            let is_withdrawal = is_deleting(updated)
                && names_node(current, "/specification/node", &self.node)
                && names_node(updated, "/specification/node", &self.node);
            return is_same
                && (is_withdrawal || (self.owns_endpoint(current) && self.owns_endpoint(updated)));
        }
        if kind == "GuestInventory" {
            let is_same = project_and_name(current) == project_and_name(updated);
            let is_withdrawal = is_deleting(updated) && self.owns_inventory(current);
            return is_same && (is_withdrawal || self.records_hosted_inventory(updated));
        }
        if kind == "BlockDevice" {
            return names_node(current, "/specification/node", &self.node)
                && names_node(updated, "/specification/node", &self.node);
        }
        if depends_on_own_disks(kind) {
            return self.only_promotes_where_it_is_primary(current, updated);
        }
        if !changes_only_status(current, updated) {
            return false;
        }
        match kind {
            "Node" => text(current, "/metadata/name") == Some(self.node.as_str()),
            "Vm" => {
                let owns = names_node(current, "/status/node", &self.node)
                    && names_node(updated, "/status/node", &self.node);
                let reports_migration = takes_part_in_migration(current, &self.node)
                    && without_migration(current) == without_migration(updated);
                owns || reports_migration
            }
            "Volume" => {
                let provisioned_here_or_nowhere = |object: &Value| {
                    object.pointer("/status/provisioned/node").is_none_or(Value::is_null)
                        || names_node(object, "/status/provisioned/node", &self.node)
                };
                self.includes(kind, current)
                    && provisioned_here_or_nowhere(current)
                    && provisioned_here_or_nowhere(updated)
            }
            "Image" => {
                let before = node_set(current, "/status/cached_on");
                let after = node_set(updated, "/status/cached_on");
                before.symmetric_difference(&after).all(|changed| changed == self.node.as_str())
            }
            _ => false,
        }
    }

    fn may_remove(&self, kind: &str, current: &Value) -> bool {
        match kind {
            "Node" => is_deleting(current) && text(current, "/metadata/name") == Some(self.node.as_str()),
            "Vm" => is_deleting(current) && names_node(current, "/status/node", &self.node),
            "Image" => {
                is_deleting(current)
                    && node_set(current, "/status/cached_on")
                        .iter()
                        .all(|cached| cached == self.node.as_str())
            }
            "NetworkEndpoint" | "BlockDevice" => names_node(current, "/specification/node", &self.node),
            "GuestInventory" => self.owns_inventory(current),
            _ => false,
        }
    }

    fn owns_endpoint(&self, endpoint: &Value) -> bool {
        let project = text(endpoint, "/metadata/project").unwrap_or_default();
        let vm = text(endpoint, "/specification/vm").unwrap_or_default();
        names_node(endpoint, "/specification/node", &self.node) && self.hosts_vm(project, vm)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde_json::json;

    use super::*;
    use crate::registry::kinds;

    fn node(name: &str) -> NodeName {
        NodeName::new(name).unwrap()
    }

    fn vm(name: &str, on: Option<&str>, volumes: &[&str]) -> Value {
        json!({
            "metadata": {"name": name, "project": "project-a", "generation": 1, "observed_generation": 1},
            "specification": {"cpu_count": 1, "volumes": volumes},
            "status": {"phase": "running", "node": on},
        })
    }

    fn slice_with(vms: &[Value]) -> NodeSlice {
        let mut slice = NodeSlice::new(node("node-1"));
        slice.learn_vms(vms);
        slice
    }

    fn endpoint(vm: &str, on: &str) -> Value {
        json!({
            "metadata": {"name": format!("endpoint-{vm}"), "project": "project-a"},
            "specification": {"vm": vm, "node": on, "network": "default"},
        })
    }

    fn compute() -> BTreeSet<NodeRole> {
        BTreeSet::from([NodeRole::Compute])
    }

    fn inventory(vm: &str, on: &str) -> Value {
        json!({
            "metadata": {"name": vm, "project": "project-a"},
            "specification": {"node": on, "lxd": {"access": "untrusted"}},
        })
    }

    #[test]
    fn a_node_reads_the_lxd_identity_and_keeps_the_inventories_of_what_it_hosts() {
        let slice = slice_with(&[vm("pod-0", Some("node-1"), &[])]);
        let identity = json!({"metadata": {"name": "cluster"}});
        assert!(slice.includes("LxdIdentity", &identity));
        assert!(!slice.may_write(&compute(), "LxdIdentity", None, Some(&identity)));
        let hosted = inventory("pod-0", "node-1");
        assert!(slice.includes("GuestInventory", &hosted));
        assert!(slice.may_write(&compute(), "GuestInventory", None, Some(&hosted)));
        assert!(slice.may_write(
            &compute(),
            "GuestInventory",
            Some(&inventory("pod-0", "node-2")),
            Some(&hosted)
        ));
        let elsewhere = inventory("pod-9", "node-2");
        assert!(!slice.includes("GuestInventory", &elsewhere));
        assert!(!slice.may_write(&compute(), "GuestInventory", None, Some(&inventory("pod-9", "node-1"))));
        assert!(slice.may_write(&compute(), "GuestInventory", Some(&inventory("pod-9", "node-1")), None));
        assert!(!slice.may_write(&compute(), "GuestInventory", Some(&elsewhere), None));
    }

    #[test]
    fn a_node_receives_its_own_objects_and_the_cluster_wide_ones() {
        let vms = [vm("web-1", Some("node-1"), &["data"]), vm("web-2", Some("node-2"), &["other"])];
        let slice = slice_with(&vms);
        assert!(slice.includes("Node", &json!({"metadata": {"name": "node-1"}})));
        assert!(!slice.includes("Node", &json!({"metadata": {"name": "node-2"}})));
        assert!(slice.includes("Vm", &vms[0]));
        assert!(!slice.includes("Vm", &vms[1]));
        assert!(slice.includes("Volume", &json!({"metadata": {"name": "data", "project": "project-a"}})));
        assert!(!slice.includes("Volume", &json!({"metadata": {"name": "other", "project": "project-a"}})));
        assert!(slice.includes(
            "Volume",
            &json!({"metadata": {"name": "scratch", "project": "project-b"}, "status": {"provisioned": {"node": "node-1"}}})
        ));
        assert!(slice.includes("NetworkEndpoint", &endpoint("web-2", "node-2")));
        assert!(
            !slice.includes(
                "NetworkEndpoint",
                &json!({"metadata": {"name": "endpoint", "project": "project-b"}})
            )
        );
        assert!(slice.includes(
            "FloatingIp",
            &json!({"metadata": {"name": "ip"}, "status": {"binding": {"node": "node-1"}}})
        ));
        assert!(!slice.includes("FloatingIp", &json!({"metadata": {"name": "ip"}, "status": {}})));
        for kind in CLUSTER_WIDE_KINDS {
            assert!(slice.includes(kind, &json!({"metadata": {"name": "anything"}})));
        }
        assert!(!slice.includes("CertificateRevocation", &json!({"metadata": {"name": "revoked"}})));
    }

    #[test]
    fn a_node_writes_only_the_status_of_its_own_vms() {
        let hosted = vm("web-1", Some("node-1"), &[]);
        let slice = slice_with(std::slice::from_ref(&hosted));
        let mut reported = hosted.clone();
        reported["status"]["phase"] = json!("stopped");
        reported["metadata"]["observed_generation"] = json!(2);
        assert!(slice.may_write(&compute(), "Vm", Some(&hosted), Some(&reported)));
        let mut resized = hosted.clone();
        resized["specification"]["cpu_count"] = json!(8);
        assert!(!slice.may_write(&compute(), "Vm", Some(&hosted), Some(&resized)));
        let mut handed_over = hosted.clone();
        handed_over["status"]["node"] = json!("node-2");
        assert!(!slice.may_write(&compute(), "Vm", Some(&hosted), Some(&handed_over)));
        let foreign = vm("web-2", Some("node-2"), &[]);
        let mut hijacked = foreign.clone();
        hijacked["status"]["node"] = json!("node-1");
        assert!(!slice.may_write(&compute(), "Vm", Some(&foreign), Some(&hijacked)));
        assert!(!slice.may_write(&compute(), "Vm", None, Some(&hosted)));
        assert!(!slice.may_write(&compute(), "Vm", Some(&hosted), None));
        let mut deleting = hosted;
        deleting["metadata"]["is_deleting"] = json!(true);
        assert!(slice.may_write(&compute(), "Vm", Some(&deleting), None));
    }

    #[test]
    fn a_slice_accounts_for_a_vm_only_while_it_knows_every_volume_of_it() {
        let hosted = json!({
            "metadata": {"project": "project-a", "name": "web-1"},
            "specification": {"volumes": ["data"]},
            "status": {"node": "node-1"},
        });
        let slice = slice_with(std::slice::from_ref(&hosted));
        assert!(slice.accounts_for(&hosted));
        let mut grown = hosted.clone();
        grown["specification"]["volumes"] = json!(["data", "scratch"]);
        assert!(!slice.accounts_for(&grown));
        let mut other = hosted;
        other["metadata"]["name"] = json!("web-2");
        assert!(!slice.accounts_for(&other));
    }

    #[test]
    fn every_kind_a_slice_can_hold_is_subscribed_to() {
        let slice = NodeSlice::new(NodeName::new("node-1").unwrap());
        let object = json!({"metadata": {"name": "node-1"}, "status": {"node": "node-1"}});
        for kind in crate::registry::kinds() {
            if slice.includes(kind.kind, &object) {
                assert!(SUBSCRIBED_KINDS.contains(&kind.kind), "{} is missing", kind.kind);
            }
        }
    }

    #[test]
    fn a_node_registers_itself_only_with_the_roles_its_certificate_names() {
        let slice = slice_with(&[]);
        let registration = |name: &str, roles: Value| json!({"metadata": {"name": name}, "specification": {"roles": roles}, "status": {}});
        assert!(slice.may_write(&compute(), "Node", None, Some(&registration("node-1", json!(["compute"])))));
        assert!(!slice.may_write(
            &compute(),
            "Node",
            None,
            Some(&registration("node-1", json!(["core", "compute"])))
        ));
        assert!(!slice.may_write(
            &compute(),
            "Node",
            None,
            Some(&registration("node-2", json!(["compute"])))
        ));
        let registered = registration("node-1", json!(["compute"]));
        let mut uncordoned = registered.clone();
        uncordoned["specification"]["is_cordoned"] = json!(false);
        assert!(!slice.may_write(&compute(), "Node", Some(&registered), Some(&uncordoned)));
    }

    #[test]
    fn a_node_changes_only_its_own_entry_in_an_image_cache_list() {
        let slice = slice_with(&[]);
        let image = |cached_on: Value| json!({"metadata": {"name": "busybox"}, "specification": {}, "status": {"cached_on": cached_on}});
        let before = image(json!(["node-2"]));
        assert!(slice.may_write(
            &compute(),
            "Image",
            Some(&before),
            Some(&image(json!(["node-1", "node-2"])))
        ));
        assert!(!slice.may_write(&compute(), "Image", Some(&before), Some(&image(json!([])))));
    }

    #[test]
    fn a_node_publishes_endpoints_only_for_vms_it_hosts() {
        let slice = slice_with(&[vm("web-1", Some("node-1"), &[])]);
        assert!(slice.may_write(&compute(), "NetworkEndpoint", None, Some(&endpoint("web-1", "node-1"))));
        assert!(!slice.may_write(&compute(), "NetworkEndpoint", None, Some(&endpoint("web-1", "node-2"))));
        assert!(!slice.may_write(&compute(), "NetworkEndpoint", None, Some(&endpoint("web-9", "node-1"))));
        assert!(slice.may_write(&compute(), "NetworkEndpoint", Some(&endpoint("gone", "node-1")), None));
        let mut withdrawn = endpoint("gone", "node-1");
        withdrawn["metadata"]["is_deleting"] = json!(true);
        assert!(slice.may_write(
            &compute(),
            "NetworkEndpoint",
            Some(&endpoint("gone", "node-1")),
            Some(&withdrawn)
        ));
        let mut foreign_withdrawal = endpoint("web-2", "node-2");
        foreign_withdrawal["metadata"]["is_deleting"] = json!(true);
        assert!(!slice.may_write(
            &compute(),
            "NetworkEndpoint",
            Some(&endpoint("web-2", "node-2")),
            Some(&foreign_withdrawal)
        ));
        assert!(!slice.may_write(&compute(), "NetworkEndpoint", Some(&endpoint("web-2", "node-2")), None));
    }

    fn migrating(name: &str, owner: &str, source: &str, destination: &str, phase: &str) -> Value {
        let mut migrating = vm(name, Some(owner), &["data"]);
        migrating["status"]["migration"] =
            json!({"source": source, "destination": destination, "phase": phase});
        migrating
    }

    #[test]
    fn a_migration_destination_hosts_the_vm_but_reports_only_the_migration() {
        let incoming = migrating("web-1", "node-2", "node-2", "node-1", "preparing");
        let slice = slice_with(std::slice::from_ref(&incoming));
        assert!(slice.hosts_vm("project-a", "web-1"));
        assert!(slice.includes("Vm", &incoming));
        assert!(slice.includes(
            "Volume",
            &json!({"metadata": {"name": "data", "project": "project-a"}, "status": {}})
        ));
        let mut ready = incoming.clone();
        ready["status"]["migration"]["phase"] = json!("destination-ready");
        assert!(slice.may_write(&compute(), "Vm", Some(&incoming), Some(&ready)));
        let mut stolen = ready.clone();
        stolen["status"]["node"] = json!("node-1");
        assert!(!slice.may_write(&compute(), "Vm", Some(&incoming), Some(&stolen)));
        let finished = migrating("web-1", "node-2", "node-2", "node-1", "cleaned");
        assert!(!slice_with(&[finished]).hosts_vm("project-a", "web-1"));
    }

    #[test]
    fn a_node_keeps_seeing_its_endpoints_after_its_last_vm_of_the_project_is_gone() {
        let slice = slice_with(&[]);
        let mut endpoint_in_other_project = endpoint("gone", "node-1");
        endpoint_in_other_project["metadata"]["project"] = json!("project-c");
        assert!(slice.includes("NetworkEndpoint", &endpoint_in_other_project));
        let mut foreign_endpoint = endpoint("web-2", "node-2");
        foreign_endpoint["metadata"]["project"] = json!("project-c");
        assert!(!slice.includes("NetworkEndpoint", &foreign_endpoint));
    }

    proptest! {
        #[test]
        fn no_kind_outside_the_rules_is_ever_written(index in 0..kinds().len(), name in "[a-z]{1,8}") {
            let kind = kinds()[index].kind;
            let slice = slice_with(&[]);
            let object = json!({"metadata": {"name": name, "project": "project-a"}, "specification": {}, "status": {}});
            let writable = ["Node", "NetworkEndpoint"];
            if !writable.contains(&kind) {
                prop_assert!(!slice.may_write(&compute(), kind, None, Some(&object)));
            }
            prop_assert!(!slice.may_write(&compute(), kind, None, None));
        }

        #[test]
        fn objects_of_other_nodes_are_never_included(index in 0..kinds().len(), other in "node-[2-9]") {
            let kind = kinds()[index].kind;
            let slice = slice_with(&[]);
            let object = json!({
                "metadata": {"name": other.clone(), "project": "project-z"},
                "specification": {"node": other.clone()},
                "status": {"node": other.clone(), "binding": {"node": other.clone()}, "provisioned": {"node": other}},
            });
            prop_assert_eq!(slice.includes(kind, &object), CLUSTER_WIDE_KINDS.contains(&kind));
        }
    }

    #[test]
    fn a_node_sees_and_writes_only_its_own_block_devices_but_reads_every_placement() {
        let mut slice = NodeSlice::new(NodeName::new("node-1").unwrap());
        slice.learn_vms(std::iter::empty());
        let roles = BTreeSet::from([NodeRole::Compute]);
        let mine = json!({"metadata": {"name": "node-1-disk"}, "specification": {"node": "node-1"}});
        let theirs = json!({"metadata": {"name": "node-2-disk"}, "specification": {"node": "node-2"}});
        assert!(slice.includes("BlockDevice", &mine));
        assert!(!slice.includes("BlockDevice", &theirs));
        assert!(slice.may_write(&roles, "BlockDevice", None, Some(&mine)));
        assert!(!slice.may_write(&roles, "BlockDevice", None, Some(&theirs)));
        assert!(slice.includes("StoragePlacement", &json!({"metadata": {"name": "pool"}})));
        let placement = json!({"metadata": {"name": "pool"}, "specification": {"groups": []}});
        assert!(!slice.may_write(&roles, "StoragePlacement", Some(&placement), Some(&placement)));
    }

    #[test]
    fn a_node_may_promote_a_recovered_copy_only_where_its_own_disk_is_primary() {
        let mine = "00000000-0000-0000-0000-000000000001";
        let theirs = "00000000-0000-0000-0000-000000000002";
        let recovered = "00000000-0000-0000-0000-000000000003";
        let mut slice = NodeSlice::new(NodeName::new("node-1").unwrap());
        slice.learn_disks(&[
            json!({"specification": {"node": "node-1"}, "status": {"state": "claimed", "backend": "pool", "disk": mine}}),
            json!({"specification": {"node": "node-2"}, "status": {"state": "claimed", "backend": "pool", "disk": theirs}}),
        ]);
        let roles = BTreeSet::from([NodeRole::Compute]);
        let group = |primary: &str, epoch: u64, recovering_role: &str| {
            json!({"epoch": epoch, "members": [
                {"disk": primary, "role": "active"},
                {"disk": recovered, "role": recovering_role},
            ]})
        };
        let promoted = |primary: &str| {
            json!({"epoch": 2, "members": [
                {"disk": primary, "role": "active"},
                {"disk": recovered, "role": "active"},
            ]})
        };
        let shard = |groups: Vec<Value>, generation: u64| {
            json!({"metadata": {"name": "pool-shard-0", "generation": generation},
                   "specification": {"backend": "pool", "first_group": 0, "groups": groups}})
        };
        let before = shard(vec![group(mine, 1, "recovering"), group(theirs, 1, "recovering")], 4);
        let own = shard(vec![promoted(mine), group(theirs, 1, "recovering")], 5);
        let other = shard(vec![group(mine, 1, "recovering"), promoted(theirs)], 5);
        let demoted = shard(
            vec![
                json!({"epoch": 2, "members": [{"disk": mine, "role": "recovering"}]}),
                group(theirs, 1, "recovering"),
            ],
            5,
        );
        let moved = json!({"metadata": {"name": "pool-shard-0", "generation": 5},
                           "specification": {"backend": "other", "first_group": 0,
                                             "groups": [promoted(mine), group(theirs, 1, "recovering")]}});
        assert!(slice.may_write(&roles, "StoragePlacementShard", Some(&before), Some(&own)));
        assert!(!slice.may_write(&roles, "StoragePlacementShard", Some(&before), Some(&other)));
        assert!(!slice.may_write(&roles, "StoragePlacementShard", Some(&before), Some(&demoted)));
        assert!(!slice.may_write(&roles, "StoragePlacementShard", Some(&before), Some(&moved)));
        assert!(!slice.may_write(&roles, "StoragePlacementShard", Some(&before), Some(&before)));
        assert!(!slice.may_write(&roles, "StoragePlacementShard", Some(&before), None));
    }
}
