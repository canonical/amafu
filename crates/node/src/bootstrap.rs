use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use amafu_authority::CertificateAuthority;
use amafu_domain::kinds::cluster_address::{ClusterAddress, ClusterAddressCertificate, cluster_address_name};
use amafu_domain::kinds::cluster_authority::{
    ClusterAuthority, ClusterAuthoritySpecification, cluster_authority_name,
};
use amafu_domain::kinds::cluster_version::{
    ClusterVersion, ClusterVersionSpecification, cluster_version_name,
};
use amafu_domain::{Change, ObjectId, ObjectName, ObjectReference, Resource};
use amafu_interfaces::objects::{apply, get};
use amafu_interfaces::{Consistency, Store};
use amafu_node_configuration::{BootstrapSection, NodeConfiguration};
use tokio::task::JoinSet;

const RETRY_DELAY: Duration = Duration::from_secs(5);

async fn create_unless_present<R: Resource>(
    store: &dyn Store,
    name: ObjectName,
    specification: R::Specification,
) -> anyhow::Result<()> {
    let reference = ObjectReference::of::<R>(None, name.clone());
    if get::<R>(store, &reference, Consistency::Linearizable).await?.is_some() {
        return Ok(());
    }
    let change = Change::Create {
        id: ObjectId::from_uuid(uuid::Uuid::new_v4()),
        name,
        project: None,
        labels: BTreeMap::new(),
        specification,
    };
    apply::<R>(store, &reference, change).await?;
    Ok(())
}

async fn write_first_records(store: &dyn Store, section: &BootstrapSection) -> anyhow::Result<()> {
    let image =
        crate::boot::booted_image().ok_or_else(|| anyhow::anyhow!("the booted image has no manifest"))?;
    create_unless_present::<ClusterVersion>(
        store,
        cluster_version_name(),
        ClusterVersionSpecification::installed(image),
    )
    .await?;
    create_unless_present::<ClusterAuthority>(
        store,
        cluster_authority_name(),
        ClusterAuthoritySpecification {
            cluster_name: section.cluster_name.clone(),
            certificate_pem: section.authority_certificate.clone(),
            private_key_pem: section.authority_private_key.clone(),
        },
    )
    .await?;
    if let Some(address) = &section.cluster_address {
        let authority = CertificateAuthority {
            certificate_pem: section.authority_certificate.clone(),
            private_key_pem: section.authority_private_key.clone(),
        };
        let certificate = authority.issue_cluster_address(address.address)?;
        create_unless_present::<ClusterAddressCertificate>(store, cluster_address_name(), certificate)
            .await?;
        create_unless_present::<ClusterAddress>(store, cluster_address_name(), address.clone()).await?;
    }
    Ok(())
}

fn forget_bootstrap() -> anyhow::Result<()> {
    let path = crate::boot::configuration_file();
    let mut configuration = NodeConfiguration::load(&path)?;
    configuration.bootstrap = None;
    configuration.save(&path)?;
    Ok(())
}

async fn bootstrap(store: &dyn Store, section: &BootstrapSection) -> anyhow::Result<()> {
    write_first_records(store, section).await?;
    forget_bootstrap()
}

pub fn bootstrap_role(roles: &mut JoinSet<()>, store: Arc<dyn Store>, section: BootstrapSection) {
    roles.spawn(async move {
        loop {
            match bootstrap(store.as_ref(), &section).await {
                Ok(()) => {
                    tracing::info!(cluster = %section.cluster_name, "the new cluster's first records are written");
                    std::future::pending::<()>().await;
                }
                Err(error) => {
                    tracing::warn!(%error, "the new cluster's first records cannot be written yet; trying again");
                    tokio::time::sleep(RETRY_DELAY).await;
                }
            }
        }
    });
}
