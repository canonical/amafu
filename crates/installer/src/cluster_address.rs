use amafu_api::{ApiClient, ClientError};
use amafu_domain::Resource;
use amafu_domain::kinds::cluster_address::{
    ClusterAddress, ClusterAddressCertificate, ClusterAddressCertificateSpecification,
    ClusterAddressSpecification, cluster_address_name,
};

async fn create_or_replace<R: Resource>(
    cluster: &ApiClient,
    specification: &R::Specification,
) -> Result<(), ClientError> {
    let name = cluster_address_name();
    match cluster.create::<R>(&name, specification).await {
        Err(error) if error.is_conflict() => {
            cluster.update::<R>(name.as_str(), specification, None).await.map(drop)
        }
        created => created.map(drop),
    }
}

pub async fn configure_cluster_address(
    cluster: &ApiClient,
    address: &ClusterAddressSpecification,
    certificate: &ClusterAddressCertificateSpecification,
) -> Result<(), ClientError> {
    create_or_replace::<ClusterAddressCertificate>(cluster, certificate).await?;
    create_or_replace::<ClusterAddress>(cluster, address).await
}
