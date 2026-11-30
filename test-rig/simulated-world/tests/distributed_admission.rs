#[cfg(test)]
mod distributed_admission {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use amafu_api::authentication::{TokenAuthenticator, TokenIdentity};
    use amafu_api::identity::Principal;
    use amafu_api::routes::{ApiState, router};
    use amafu_api::{ApiClient, RouterTransport, Transport};
    use amafu_domain::access::Role;
    use amafu_domain::durability::Durability;
    use amafu_domain::features::{Feature, FeatureLevel};
    use amafu_domain::kinds::block_device::{
        BlockDevice, BlockDeviceSpecification, BlockDeviceStatus, DeviceClass,
    };
    use amafu_domain::kinds::cluster_version::{
        ClusterVersion, ClusterVersionSpecification, cluster_version_name,
    };
    use amafu_domain::kinds::storage_backend::{
        StorageBackend, StorageBackendSpecification, StorageProviderSpecification,
    };
    use amafu_domain::kinds::storage_placement::{StoragePlacement, StoragePlacementSpecification};
    use amafu_domain::kinds::volume::{Volume, VolumeSpecification};
    use amafu_domain::node_image::NodeImage;
    use amafu_domain::{Change, NodeName, ObjectId, ObjectName, ObjectReference, ProjectName, Resource};
    use amafu_interfaces::objects::apply;
    use amafu_interfaces::{AuditLog, Identifiers, Store};
    use amafu_simulated_world::VirtualClock;
    use amafu_simulated_world::fakes::{MemoryAuditLog, MemoryStore, SeededIdentifiers};
    use time::OffsetDateTime;

    const TOKEN: &str = "amafu-admin-token";

    fn api() -> (ApiClient, Arc<MemoryStore>) {
        let store = Arc::new(MemoryStore::new());
        let admin = Principal {
            name: String::from("root"),
            role: Role::Admin,
            project: ProjectName::new("operations").unwrap(),
        };
        let state = ApiState {
            store: Arc::clone(&store) as Arc<dyn Store>,
            authenticator: Arc::new(TokenAuthenticator::new(vec![TokenIdentity::for_token(
                admin, TOKEN, None,
            )])),
            audit: Arc::new(MemoryAuditLog::new()) as Arc<dyn AuditLog>,
            clock: Arc::new(VirtualClock::starting_at(OffsetDateTime::UNIX_EPOCH)),
            identifiers: Arc::new(SeededIdentifiers::new(11)) as Arc<dyn Identifiers>,
            issuers: Arc::new(amafu_api::service_accounts::HttpIssuerDirectory::default()),
            key_directory: Arc::new(amafu_api::key_directory::HttpKeyDirectory::default()),
            inspector: Arc::new(amafu_interfaces::NoNodeInspector),
            catalog: Arc::new(amafu_interfaces::FixedImageCatalog::default()),
        };
        let transport: Arc<dyn Transport> = Arc::new(RouterTransport::new(router(state)));
        (ApiClient::new(transport, Some(String::from(TOKEN))), store)
    }

    async fn create<R: Resource>(store: &MemoryStore, name: &str, specification: R::Specification) {
        let name = ObjectName::new(name).unwrap();
        let change = Change::Create {
            id: ObjectId::from_uuid(uuid::Uuid::new_v4()),
            name: name.clone(),
            project: None,
            labels: BTreeMap::new(),
            specification,
        };
        apply::<R>(store, &ObjectReference::of::<R>(None, name), change).await.unwrap();
    }

    async fn run_feature_level(store: &MemoryStore, level: FeatureLevel) {
        let image = NodeImage {
            version: String::from("26.11.60"),
            feature_level: level,
            digest: "e".repeat(64).parse().unwrap(),
            size_bytes: 1024,
            url: String::from("https://images.example/node-image.tar"),
            signature: "0".repeat(128),
        };
        let specification = ClusterVersionSpecification {
            finalized_feature_level: level,
            ..ClusterVersionSpecification::installed(image)
        };
        create::<ClusterVersion>(store, cluster_version_name().as_str(), specification).await;
    }

    async fn add_disk(store: &MemoryStore, node: &str) -> ObjectName {
        let name = format!("{node}-scsi-disk");
        let specification = BlockDeviceSpecification {
            node: NodeName::new(node).unwrap(),
            path: format!("/dev/disk/by-id/scsi-{node}"),
            size_bytes: 20 << 30,
            model: String::new(),
            serial: String::new(),
            is_rotational: false,
            erase: false,
        };
        create::<BlockDevice>(store, &name, specification).await;
        let reference = ObjectReference::of::<BlockDevice>(None, ObjectName::new(&name).unwrap());
        let status = Change::UpdateStatus { observed_generation: 1, status: BlockDeviceStatus::default() };
        apply::<BlockDevice>(store, &reference, status).await.unwrap();
        ObjectName::new(name).unwrap()
    }

    fn distributed(devices: Vec<ObjectName>, durability: Durability) -> StorageBackendSpecification {
        StorageBackendSpecification {
            provider: StorageProviderSpecification::Distributed {
                devices,
                durability,
                placement_groups: 128,
                device_class: None,
            },
        }
    }

    #[tokio::test]
    async fn a_distributed_backend_waits_for_its_feature_level() {
        let (client, store) = api();
        run_feature_level(&store, Feature::ClusterAddress.introduced_in()).await;
        let disk = add_disk(&store, "node-1").await;
        let pool = ObjectName::new("pool").unwrap();
        let refused = client
            .create::<StorageBackend>(&pool, &distributed(vec![disk], Durability::default()))
            .await
            .unwrap_err();
        assert!(refused.to_string().contains("feature level 3"), "{refused}");
    }

    #[tokio::test]
    async fn a_distributed_backend_needs_disks_in_as_many_failure_domains_as_pieces() {
        let (client, store) = api();
        run_feature_level(&store, Feature::DistributedStorage.introduced_in()).await;
        let disks = vec![add_disk(&store, "node-1").await, add_disk(&store, "node-2").await];
        let pool = ObjectName::new("pool").unwrap();
        let refused = client
            .create::<StorageBackend>(&pool, &distributed(disks.clone(), Durability::default()))
            .await
            .unwrap_err();
        assert!(refused.to_string().contains("3 failure domains"), "{refused}");
        let mut three = disks;
        three.push(add_disk(&store, "node-3").await);
        client.create::<StorageBackend>(&pool, &distributed(three, Durability::default())).await.unwrap();
    }

    #[tokio::test]
    async fn erasure_coding_is_refused_until_the_data_path_supports_it() {
        let (client, store) = api();
        run_feature_level(&store, Feature::DistributedStorage.introduced_in()).await;
        let disks = vec![
            add_disk(&store, "node-1").await,
            add_disk(&store, "node-2").await,
            add_disk(&store, "node-3").await,
        ];
        let coded = Durability::ErasureCoded { data: 2, parity: 1 };
        let refused = client
            .create::<StorageBackend>(&ObjectName::new("pool").unwrap(), &distributed(disks, coded))
            .await
            .unwrap_err();
        assert!(refused.to_string().contains("erasure coding"), "{refused}");
    }

    #[tokio::test]
    async fn a_volume_on_a_distributed_backend_cannot_be_copied_from_an_image_yet() {
        let (client, store) = api();
        run_feature_level(&store, Feature::DistributedStorage.introduced_in()).await;
        let disks = vec![
            add_disk(&store, "node-1").await,
            add_disk(&store, "node-2").await,
            add_disk(&store, "node-3").await,
        ];
        let pool = ObjectName::new("pool").unwrap();
        client.create::<StorageBackend>(&pool, &distributed(disks, Durability::default())).await.unwrap();
        let from_image = VolumeSpecification {
            size_gibibytes: 20,
            backend: pool.clone(),
            source_image: Some(ObjectName::new("noble").unwrap()),
            qos: None,
            encrypted: false,
            source_snapshot: None,
        };
        let refused =
            client.create::<Volume>(&ObjectName::new("root").unwrap(), &from_image).await.unwrap_err();
        assert!(refused.to_string().contains("cannot be copied into them yet"), "{refused}");
        let empty = VolumeSpecification { source_image: None, ..from_image };
        client.create::<Volume>(&ObjectName::new("data").unwrap(), &empty).await.unwrap();
    }

    #[tokio::test]
    async fn a_backend_tied_to_a_device_class_refuses_disks_of_another_class() {
        let (client, store) = api();
        run_feature_level(&store, Feature::DistributedStorage.introduced_in()).await;
        let disks = vec![
            add_disk(&store, "node-1").await,
            add_disk(&store, "node-2").await,
            add_disk(&store, "node-3").await,
        ];
        let tied = |class| {
            let mut specification = distributed(disks.clone(), Durability::default());
            if let StorageProviderSpecification::Distributed { device_class, .. } =
                &mut specification.provider
            {
                *device_class = Some(class);
            }
            specification
        };
        let refused = client
            .create::<StorageBackend>(&ObjectName::new("fast").unwrap(), &tied(DeviceClass::Nvme))
            .await
            .unwrap_err();
        assert!(refused.to_string().contains("only nvme disks"), "{refused}");
        client
            .create::<StorageBackend>(&ObjectName::new("pool").unwrap(), &tied(DeviceClass::Ssd))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn only_a_volume_on_a_distributed_backend_can_grow_and_none_can_shrink() {
        let (client, store) = api();
        run_feature_level(&store, Feature::DistributedStorage.introduced_in()).await;
        let disks = vec![
            add_disk(&store, "node-1").await,
            add_disk(&store, "node-2").await,
            add_disk(&store, "node-3").await,
        ];
        let pool = ObjectName::new("pool").unwrap();
        client.create::<StorageBackend>(&pool, &distributed(disks, Durability::default())).await.unwrap();
        let local = ObjectName::new("local").unwrap();
        let local_disk = StorageBackendSpecification { provider: StorageProviderSpecification::LocalDisk };
        client.create::<StorageBackend>(&local, &local_disk).await.unwrap();
        let resize = |name: &'static str, size_gibibytes: u32, backend: ObjectName| {
            let client = &client;
            async move {
                let name = ObjectName::new(name).unwrap();
                let current = client.get::<Volume>(name.as_str()).await.unwrap();
                let specification = VolumeSpecification {
                    size_gibibytes,
                    backend,
                    source_image: None,
                    qos: None,
                    encrypted: false,
                    source_snapshot: None,
                };
                client
                    .update::<Volume>(name.as_str(), &specification, Some(current.metadata.generation))
                    .await
            }
        };
        for (name, backend) in [("data", pool.clone()), ("scratch", local.clone())] {
            let specification = VolumeSpecification {
                size_gibibytes: 10,
                backend,
                source_image: None,
                qos: None,
                encrypted: false,
                source_snapshot: None,
            };
            client.create::<Volume>(&ObjectName::new(name).unwrap(), &specification).await.unwrap();
        }
        resize("data", 20, pool.clone()).await.unwrap();
        let shrunk = resize("data", 5, pool).await.unwrap_err();
        assert!(shrunk.to_string().contains("never shrink"), "{shrunk}");
        let refused = resize("scratch", 20, local).await.unwrap_err();
        assert!(refused.to_string().contains("cannot grow"), "{refused}");
    }

    #[tokio::test]
    async fn a_disk_can_join_but_not_leave_when_too_few_failure_domains_would_remain() {
        let (client, store) = api();
        run_feature_level(&store, Feature::DistributedStorage.introduced_in()).await;
        let disks = vec![
            add_disk(&store, "node-1").await,
            add_disk(&store, "node-2").await,
            add_disk(&store, "node-3").await,
        ];
        let pool = ObjectName::new("pool").unwrap();
        let created = client
            .create::<StorageBackend>(&pool, &distributed(disks.clone(), Durability::default()))
            .await
            .unwrap();
        let mut four = disks.clone();
        four.push(add_disk(&store, "node-4").await);
        let grown = client
            .update::<StorageBackend>(
                "pool",
                &distributed(four, Durability::default()),
                Some(created.metadata.generation),
            )
            .await
            .unwrap();
        let two = disks[..2].to_vec();
        let refused = client
            .update::<StorageBackend>(
                "pool",
                &distributed(two, Durability::default()),
                Some(grown.metadata.generation),
            )
            .await
            .unwrap_err();
        assert!(refused.to_string().contains("3 failure domains"), "{refused}");
    }

    #[tokio::test]
    async fn people_cannot_write_placements_or_block_devices() {
        let (client, store) = api();
        run_feature_level(&store, Feature::DistributedStorage.introduced_in()).await;
        let placement = StoragePlacementSpecification {
            durability: Durability::default(),
            disks: BTreeMap::new(),
            groups: Vec::new(),
            revoked_nodes: BTreeMap::new(),
            shards: 0,
        };
        let refused = client
            .create::<StoragePlacement>(&ObjectName::new("pool").unwrap(), &placement)
            .await
            .unwrap_err();
        assert!(refused.to_string().contains("managed by the cluster"), "{refused}");
    }
}
