#[cfg(test)]
mod node_inspection {
    use std::collections::BTreeMap;
    use std::net::Ipv4Addr;
    use std::sync::{Arc, Mutex, PoisonError};

    use amafu_api::authentication::{TokenAuthenticator, TokenIdentity};
    use amafu_api::identity::Principal;
    use amafu_api::routes::{ApiState, router};
    use amafu_api::{ApiClient, RouterTransport, Transport};
    use amafu_domain::access::Role;
    use amafu_domain::kinds::node::{Node, NodeSpecification, NodeStatus};
    use amafu_domain::kinds::vm::{Vm, VmSpecification, VmStatus};
    use amafu_domain::{
        Change, NodeName, Object, ObjectId, ObjectName, ObjectReference, ProjectName, Resource,
    };
    use amafu_interfaces::objects::apply;
    use amafu_interfaces::{
        ActionError, AuditLog, Identifiers, LogQuery, NodeEndpoint, NodeInspector, NodeLog, Store, VmConsole,
    };
    use amafu_simulated_world::VirtualClock;
    use amafu_simulated_world::fakes::{MemoryAuditLog, MemoryStore, SeededIdentifiers};
    use time::OffsetDateTime;

    const ADMIN: &str = "amafu-admin-token";
    const VIEWER: &str = "amafu-viewer-token";

    #[derive(Default)]
    struct RecordingInspector {
        asked: Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl NodeInspector for RecordingInspector {
        async fn log(&self, node: &NodeEndpoint, query: &LogQuery) -> Result<NodeLog, ActionError> {
            self.asked
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(format!("log of {} at {} for {} lines", node.name, node.address, query.lines));
            Ok(NodeLog { lines: vec![String::from("{\"message\":\"hello\"}")] })
        }

        async fn console(
            &self,
            node: &NodeEndpoint,
            vm: ObjectId,
            bytes: u64,
        ) -> Result<VmConsole, ActionError> {
            self.asked
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(format!("console of {vm} on {} for {bytes} bytes", node.name));
            Ok(VmConsole { text: String::from("login: ") })
        }
    }

    fn principal(role: Role) -> Principal {
        Principal { name: format!("{role}"), role, project: ProjectName::new("default").unwrap() }
    }

    fn api(inspector: Arc<RecordingInspector>) -> (Arc<MemoryStore>, ApiClient, ApiClient) {
        let store = Arc::new(MemoryStore::new());
        let state = ApiState {
            store: Arc::clone(&store) as Arc<dyn Store>,
            authenticator: Arc::new(TokenAuthenticator::new(vec![
                TokenIdentity::for_token(principal(Role::Admin), ADMIN, None),
                TokenIdentity::for_token(principal(Role::Viewer), VIEWER, None),
            ])),
            audit: Arc::new(MemoryAuditLog::new()) as Arc<dyn AuditLog>,
            clock: Arc::new(VirtualClock::starting_at(OffsetDateTime::UNIX_EPOCH)),
            identifiers: Arc::new(SeededIdentifiers::new(3)) as Arc<dyn Identifiers>,
            issuers: Arc::new(amafu_api::service_accounts::HttpIssuerDirectory::default()),
            key_directory: Arc::new(amafu_api::key_directory::HttpKeyDirectory::default()),
            catalog: Arc::new(amafu_interfaces::FixedImageCatalog::default()),
            inspector: inspector as Arc<dyn NodeInspector>,
        };
        let transport: Arc<dyn Transport> = Arc::new(RouterTransport::new(router(state)));
        let admin = ApiClient::new(Arc::clone(&transport), Some(String::from(ADMIN)));
        let viewer = ApiClient::new(transport, Some(String::from(VIEWER)));
        (store, admin, viewer)
    }

    async fn place<R: Resource>(
        store: &MemoryStore,
        project: Option<ProjectName>,
        name: &str,
        specification: R::Specification,
        status: R::Status,
    ) -> Object<R> {
        let name = ObjectName::new(name).unwrap();
        let reference = ObjectReference::of::<R>(project.clone(), name.clone());
        let change = Change::Create {
            id: ObjectId::from_uuid(uuid::Uuid::new_v4()),
            name,
            project,
            labels: BTreeMap::new(),
            specification,
        };
        apply::<R>(store, &reference, change).await.unwrap();
        apply::<R>(store, &reference, Change::UpdateStatus { observed_generation: 1, status }).await.unwrap()
    }

    async fn node_3(store: &MemoryStore) {
        let status =
            NodeStatus { underlay_address: Some(Ipv4Addr::new(10, 20, 0, 13)), ..NodeStatus::default() };
        place::<Node>(store, None, "node-3", NodeSpecification::default(), status).await;
    }

    #[tokio::test]
    async fn a_node_log_is_read_from_that_node() {
        let inspector = Arc::new(RecordingInspector::default());
        let (store, admin, _) = api(Arc::clone(&inspector));
        node_3(&store).await;
        let log = admin.node_log("node-3", 50, None).await.unwrap();
        assert_eq!(log.lines.len(), 1);
        assert_eq!(*inspector.asked.lock().unwrap(), ["log of node-3 at 10.20.0.13 for 50 lines"]);
    }

    #[tokio::test]
    async fn a_viewer_cannot_read_node_logs() {
        let inspector = Arc::new(RecordingInspector::default());
        let (store, _, viewer) = api(Arc::clone(&inspector));
        node_3(&store).await;
        let refused = viewer.node_log("node-3", 50, None).await.unwrap_err();
        assert!(refused.to_string().contains("may not"), "{refused}");
        assert!(inspector.asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_vm_console_is_read_from_the_node_it_runs_on() {
        let inspector = Arc::new(RecordingInspector::default());
        let (store, admin, _) = api(Arc::clone(&inspector));
        node_3(&store).await;
        let status = VmStatus { node: Some(NodeName::new("node-3").unwrap()), ..VmStatus::default() };
        let vm = place::<Vm>(
            &store,
            Some(ProjectName::new("default").unwrap()),
            "web",
            VmSpecification::small(),
            status,
        )
        .await;
        let console = admin.vm_console("web", 4096).await.unwrap();
        assert_eq!(console.text, "login: ");
        assert_eq!(
            *inspector.asked.lock().unwrap(),
            [format!("console of {} on node-3 for 4096 bytes", vm.metadata.id)]
        );
    }
}
