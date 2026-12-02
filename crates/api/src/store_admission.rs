use std::collections::BTreeMap;

use amafu_domain::features::Feature;
use amafu_domain::kinds::cluster_address::{ClusterAddress, ClusterAddressCertificate, DashboardSessionKey};
use amafu_domain::kinds::cluster_version::{ClusterVersion, cluster_version_name};
use amafu_domain::kinds::environment::{EnvironmentChange, EnvironmentPhase};
use amafu_domain::kinds::juju_controller::{
    JujuController, JujuControllerChange, JujuControllerChangeSpecification, JujuRequest, Substrate,
};
use amafu_domain::kinds::kubernetes_cluster::{
    KubernetesCluster, KubernetesClusterChange, KubernetesClusterChangeSpecification, KubernetesRequest,
};
use amafu_domain::kinds::network::Network;
use amafu_domain::kinds::node::{Node, NodeSpecification};
use amafu_domain::kinds::operation::OperationStatus;
use amafu_domain::kinds::security_group::SecurityGroup;
use amafu_domain::kinds::ssh_key::{SshKey, SshKeyGroup, SshKeyGroupSpecification};
use amafu_domain::kinds::user::{User, UserSpecification};
use amafu_domain::kinds::vm::{Vm, VmSpecification};
use amafu_domain::labels::owning_environment;
use amafu_domain::{ObjectName, ObjectReference, ProjectName, Resource};
use amafu_interfaces::objects::{get, list};
use amafu_interfaces::{Consistency, ObjectStoreError, Store};
use serde_json::Value;

use crate::account_admission::protect_last_local_admin;
use crate::ssh_key_admission;
use crate::storage_admission;

#[derive(Debug)]
pub enum Refusal {
    InUse(String),
    Owned(String),
    Unready(String),
    Store(ObjectStoreError),
}

impl From<ObjectStoreError> for Refusal {
    fn from(error: ObjectStoreError) -> Self {
        Self::Store(error)
    }
}

pub struct StoreAdmission<'a> {
    pub store: &'a dyn Store,
}

impl StoreAdmission<'_> {
    pub async fn on_create(
        &self,
        reference: &ObjectReference,
        labels: &BTreeMap<String, String>,
        specification: &Value,
    ) -> Result<(), Refusal> {
        refuse_environment_labels(labels)?;
        self.refuse_before_its_feature(reference, specification).await?;
        self.admit_storage(reference, specification).await?;
        match reference.kind.as_str() {
            kind if kind == KubernetesClusterChange::KIND => {
                let change = decode::<KubernetesClusterChangeSpecification>(specification)?;
                self.admit_kubernetes_change(reference.project.as_ref(), &change).await?;
                self.admit_in_order::<KubernetesClusterChange, KubernetesCluster>(
                    reference.project.as_ref(),
                    &change,
                )
                .await
            }
            kind if kind == JujuControllerChange::KIND => {
                let change = decode::<JujuControllerChangeSpecification>(specification)?;
                self.admit_juju_change(reference.project.as_ref(), &change).await?;
                self.admit_in_order::<JujuControllerChange, JujuController>(
                    reference.project.as_ref(),
                    &change,
                )
                .await
            }
            _ => self.refuse_missing_keys(reference, specification).await,
        }
    }

    pub async fn on_update(&self, reference: &ObjectReference, specification: &Value) -> Result<(), Refusal> {
        self.refuse_if_owned(reference).await?;
        if reference.kind == User::KIND {
            protect_last_local_admin(
                self.store,
                reference,
                Some(&decode::<UserSpecification>(specification)?),
            )
            .await?;
        }
        self.refuse_before_its_feature(reference, specification).await?;
        self.admit_storage(reference, specification).await?;
        self.refuse_missing_keys(reference, specification).await
    }

    async fn admit_storage(&self, reference: &ObjectReference, specification: &Value) -> Result<(), Refusal> {
        storage_admission::refuse_cluster_managed(self.store, reference, specification).await?;
        let is_enabled = self.is_enabled(Feature::DistributedStorage).await?;
        storage_admission::check_distributed_backend(self.store, reference, specification, is_enabled)
            .await?;
        let is_sharding_enabled = self.is_enabled(Feature::ShardedPlacement).await?;
        storage_admission::check_placement_groups(reference, specification, is_sharding_enabled)?;
        storage_admission::check_volume_encryption(self.store, reference, specification).await?;
        let are_snapshots_enabled = self.is_enabled(Feature::VolumeSnapshots).await?;
        storage_admission::check_snapshot(self.store, reference, specification, are_snapshots_enabled)
            .await?;
        storage_admission::check_clone(self.store, reference, specification).await?;
        storage_admission::check_volume_growth(self.store, reference, specification).await
    }

    async fn refuse_before_its_feature(
        &self,
        reference: &ObjectReference,
        specification: &Value,
    ) -> Result<(), Refusal> {
        let needs_cluster_address = match reference.kind.as_str() {
            kind if kind == ClusterAddress::KIND
                || kind == ClusterAddressCertificate::KIND
                || kind == DashboardSessionKey::KIND =>
            {
                true
            }
            kind if kind == Node::KIND => decode::<NodeSpecification>(specification)?.serves_dashboard(),
            _ => false,
        };
        if !needs_cluster_address || self.is_enabled(Feature::ClusterAddress).await? {
            return Ok(());
        }
        Err(Refusal::Unready(format!(
            "the cluster address and the dashboard role need feature level {}; finalize an upgrade to it first",
            Feature::ClusterAddress.introduced_in()
        )))
    }

    async fn is_enabled(&self, feature: Feature) -> Result<bool, Refusal> {
        let reference = ObjectReference::of::<ClusterVersion>(None, cluster_version_name());
        let version = get::<ClusterVersion>(self.store, &reference, Consistency::Linearizable).await?;
        Ok(version.is_some_and(|version| feature.is_enabled(&version.specification)))
    }

    async fn refuse_missing_keys(
        &self,
        reference: &ObjectReference,
        specification: &Value,
    ) -> Result<(), Refusal> {
        let project = reference.project.as_ref();
        let missing = match reference.kind.as_str() {
            kind if kind == Vm::KIND => {
                let vm = decode::<VmSpecification>(specification)?;
                match ssh_key_admission::missing_reference(self.store, project, &vm.ssh_keys).await? {
                    Some(missing) => Some(missing),
                    None => self.unusable_security_group(reference, &vm).await?,
                }
            }
            kind if kind == SshKeyGroup::KIND => {
                let group = decode::<SshKeyGroupSpecification>(specification)?;
                ssh_key_admission::missing_key(self.store, project, &group.keys).await?
            }
            _ => None,
        };
        missing.map_or(Ok(()), |missing| Err(Refusal::Unready(missing)))
    }

    async fn unusable_security_group(
        &self,
        vm_reference: &ObjectReference,
        vm: &VmSpecification,
    ) -> Result<Option<String>, ObjectStoreError> {
        let stored = get::<Vm>(self.store, vm_reference, Consistency::Linearizable).await?;
        let kept: Vec<&ObjectName> = stored
            .as_ref()
            .map(|stored| {
                stored
                    .specification
                    .network_interfaces
                    .iter()
                    .flat_map(|interface| &interface.security_groups)
                    .collect()
            })
            .unwrap_or_default();
        let mut names: Vec<&ObjectName> = vm
            .network_interfaces
            .iter()
            .flat_map(|interface| &interface.security_groups)
            .filter(|name| !kept.contains(name))
            .collect();
        names.sort();
        names.dedup();
        for name in names {
            let reference = ObjectReference::of::<SecurityGroup>(vm_reference.project.clone(), name.clone());
            match get::<SecurityGroup>(self.store, &reference, Consistency::Linearizable).await? {
                None => return Ok(Some(format!("there is no security group {name} in this project"))),
                Some(group) if group.metadata.is_deleting => {
                    return Ok(Some(format!("the security group {name} is being deleted")));
                }
                Some(_) => {}
            }
        }
        Ok(None)
    }

    pub async fn on_delete(&self, reference: &ObjectReference) -> Result<(), Refusal> {
        self.refuse_if_owned(reference).await?;
        protect_last_local_admin(self.store, reference, None).await?;
        let mut holders = storage_admission::snapshot_holders(self.store, reference).await?;
        holders.extend(match reference.kind.as_str() {
            "Volume" => self.volume_holders(reference).await?,
            kind if kind == SshKey::KIND => ssh_key_admission::key_holders(self.store, reference).await?,
            kind if kind == SshKeyGroup::KIND => {
                ssh_key_admission::group_holders(self.store, reference).await?
            }
            _ => Vec::new(),
        });
        if holders.is_empty() {
            return Ok(());
        }
        Err(Refusal::InUse(format!("{} is in use by {}", reference.name, holders.join(", "))))
    }

    async fn refuse_if_owned(&self, reference: &ObjectReference) -> Result<(), Refusal> {
        let Some(record) =
            self.store.read(reference, Consistency::Linearizable).await.map_err(ObjectStoreError::from)?
        else {
            return Ok(());
        };
        let labels: BTreeMap<String, String> =
            serde_json::from_value(record.object["metadata"]["labels"].clone()).unwrap_or_default();
        refuse_environment_labels(&labels)
    }

    async fn volume_holders(&self, volume: &ObjectReference) -> Result<Vec<String>, Refusal> {
        let vms = list::<Vm>(self.store, volume.project.as_ref(), Consistency::Linearizable).await?;
        Ok(vms
            .iter()
            .filter(|vm| vm.specification.volumes.contains(&volume.name))
            .map(|vm| format!("VM {}", vm.metadata.name))
            .collect())
    }

    async fn admit_in_order<Change, Environment>(
        &self,
        project: Option<&ProjectName>,
        change: &Change::Specification,
    ) -> Result<(), Refusal>
    where
        Change: Resource<Status = OperationStatus, Specification: EnvironmentChange>,
        Environment: Resource,
    {
        let environment = change.environment();
        let changes = list::<Change>(self.store, project, Consistency::Linearizable).await?;
        if let Some(running) = changes
            .iter()
            .find(|other| other.specification.environment() == environment && !other.status.is_finished())
        {
            return Err(Refusal::InUse(format!(
                "{environment} is still being changed by {}; changes run one at a time",
                running.metadata.name
            )));
        }
        let reference = ObjectReference::of::<Environment>(project.cloned(), environment.clone());
        let exists = get::<Environment>(self.store, &reference, Consistency::Linearizable).await?.is_some();
        match (change.creates_environment(), exists) {
            (true, true) => {
                Err(Refusal::InUse(format!("{} {environment} already exists", Environment::KIND)))
            }
            (false, false) => {
                Err(Refusal::Unready(format!("there is no {} {environment}", Environment::KIND)))
            }
            _ => Ok(()),
        }
    }

    async fn admit_kubernetes_change(
        &self,
        project: Option<&ProjectName>,
        change: &KubernetesClusterChangeSpecification,
    ) -> Result<(), Refusal> {
        match &change.request {
            KubernetesRequest::Create { cluster } => {
                return self.require_platform_api(project, &cluster.network).await;
            }
            KubernetesRequest::Delete => {}
            _ => return Ok(()),
        }
        let controllers = list::<JujuController>(self.store, project, Consistency::Linearizable).await?;
        let hosted: Vec<String> = controllers
            .iter()
            .filter(|controller| {
                controller.specification.substrate.hosting_cluster() == Some(&change.cluster)
            })
            .map(|controller| controller.metadata.name.to_string())
            .collect();
        if hosted.is_empty() {
            return Ok(());
        }
        Err(Refusal::InUse(format!(
            "cluster {} hosts Juju controller {}; delete it first",
            change.cluster,
            hosted.join(", ")
        )))
    }

    async fn admit_juju_change(
        &self,
        project: Option<&ProjectName>,
        change: &JujuControllerChangeSpecification,
    ) -> Result<(), Refusal> {
        if change.request.needs_pods() {
            return self.require_controller_on_pods(project, &change.controller).await;
        }
        let JujuRequest::Create { controller } = &change.request else {
            return Ok(());
        };
        match &controller.substrate {
            Substrate::Pods { network, .. } => self.require_platform_api(project, network).await,
            Substrate::Kubernetes { cluster } => self.require_ready_cluster(project, cluster).await,
        }
    }

    async fn require_platform_api(
        &self,
        project: Option<&ProjectName>,
        network: &ObjectName,
    ) -> Result<(), Refusal> {
        let reference = ObjectReference::of::<Network>(project.cloned(), network.clone());
        match get::<Network>(self.store, &reference, Consistency::Linearizable).await? {
            Some(found) if found.specification.is_platform_api_allowed => Ok(()),
            Some(_) => Err(Refusal::Unready(format!(
                "network {network} does not let its VMs reach the Amafu API, which Kubernetes and Juju need; run amafu network allow-platform-api {network}"
            ))),
            None => Err(Refusal::Unready(format!("there is no network {network} in this project"))),
        }
    }

    async fn require_controller_on_pods(
        &self,
        project: Option<&ProjectName>,
        controller: &ObjectName,
    ) -> Result<(), Refusal> {
        let reference = ObjectReference::of::<JujuController>(project.cloned(), controller.clone());
        let found = get::<JujuController>(self.store, &reference, Consistency::Linearizable).await?;
        match found.map(|controller| controller.specification.substrate) {
            Some(Substrate::Kubernetes { .. }) => Err(Refusal::Unready(format!(
                "controller {controller} runs on Kubernetes, which has no pods to scale or spread controllers over"
            ))),
            _ => Ok(()),
        }
    }

    async fn require_ready_cluster(
        &self,
        project: Option<&ProjectName>,
        cluster: &ObjectName,
    ) -> Result<(), Refusal> {
        let reference = ObjectReference::of::<KubernetesCluster>(project.cloned(), cluster.clone());
        let found = get::<KubernetesCluster>(self.store, &reference, Consistency::Linearizable).await?;
        match found {
            Some(cluster) if cluster.status.phase == EnvironmentPhase::Ready => Ok(()),
            Some(cluster) => Err(Refusal::Unready(format!(
                "cluster {} is {:?}, not ready",
                cluster.metadata.name, cluster.status.phase
            ))),
            None => {
                Err(Refusal::Unready(format!("there is no Kubernetes cluster {cluster} in this project")))
            }
        }
    }
}

fn refuse_environment_labels(labels: &BTreeMap<String, String>) -> Result<(), Refusal> {
    match owning_environment(labels) {
        Some((label, owner)) => {
            Err(Refusal::Owned(format!("{owner} owns this object ({label}); change it through {owner}")))
        }
        None => Ok(()),
    }
}

fn decode<T: serde::de::DeserializeOwned>(specification: &Value) -> Result<T, Refusal> {
    serde_json::from_value(specification.clone())
        .map_err(|error| Refusal::Store(ObjectStoreError::Malformed(error.to_string())))
}
