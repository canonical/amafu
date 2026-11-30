use std::collections::BTreeMap;
use std::fmt::Write;

use amafu_domain::Object;
use amafu_domain::access::Verb;
use amafu_domain::kinds::block_device::BlockDevice;
use amafu_domain::kinds::node::{Node, NodePhase};
use amafu_domain::kinds::operation::{Operation as ClusterOperation, OperationOutcome};
use amafu_domain::kinds::storage_backend::StorageBackend;
use amafu_domain::kinds::vm::Vm;
use amafu_domain::registry::KindDescriptor;
use amafu_interfaces::Consistency;
use amafu_interfaces::objects::list;
use http::{StatusCode, Uri};
use serde::Serialize;

use crate::handlers::{ApiError, ApiSuccess, Operation};
use crate::request_chain::RequestContext;
use crate::routes::ApiState;

pub const METRICS_CONTENT_TYPE: &str = "text/plain; version=0.0.4";

#[derive(Default)]
pub struct ClusterState {
    pub backends: Vec<Object<StorageBackend>>,
    pub devices: Vec<Object<BlockDevice>>,
    pub nodes: Vec<Object<Node>>,
    pub vms: Vec<Object<Vm>>,
    pub operations: Vec<Object<ClusterOperation>>,
}

struct Family {
    name: &'static str,
    kind: &'static str,
    help: &'static str,
    samples: Vec<(Vec<(&'static str, String)>, f64)>,
}

impl Family {
    fn new(name: &'static str, kind: &'static str, help: &'static str) -> Self {
        Self { name, kind, help, samples: Vec::new() }
    }

    fn add(&mut self, labels: Vec<(&'static str, String)>, value: f64) {
        self.samples.push((labels, value));
    }

    fn render(&self, out: &mut String) {
        let _ = writeln!(out, "# HELP {} {}", self.name, self.help);
        let _ = writeln!(out, "# TYPE {} {}", self.name, self.kind);
        for (labels, value) in &self.samples {
            let labels: Vec<String> =
                labels.iter().map(|(key, value)| format!("{key}=\"{}\"", escaped(value))).collect();
            if labels.is_empty() {
                let _ = writeln!(out, "{} {value}", self.name);
            } else {
                let _ = writeln!(out, "{}{{{}}} {value}", self.name, labels.join(","));
            }
        }
    }
}

fn escaped(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

fn kebab(value: &impl Serialize) -> String {
    serde_json::to_value(value).ok().and_then(|value| value.as_str().map(str::to_owned)).unwrap_or_default()
}

#[allow(clippy::cast_precision_loss)]
fn number(value: u64) -> f64 {
    value as f64
}

fn storage_families(state: &ClusterState) -> Vec<Family> {
    let mut groups = Family::new("amafu_storage_placement_groups", "gauge", "Placement groups by state");
    let mut bytes = Family::new("amafu_storage_bytes", "gauge", "Raw, usable and used bytes of a backend");
    let mut cannot_heal = Family::new(
        "amafu_storage_cannot_heal",
        "gauge",
        "1 when too few failure domains remain to rebuild copies",
    );
    for backend in &state.backends {
        let Some(status) = &backend.status.distributed else {
            continue;
        };
        let name = backend.metadata.name.to_string();
        for (group_state, count) in [
            ("healthy", status.healthy_groups),
            ("recovering", status.recovering_groups),
            ("degraded", status.degraded_groups),
            ("unavailable", status.unavailable_groups),
        ] {
            groups.add(
                vec![("backend", name.clone()), ("state", group_state.to_owned())],
                number(count as u64),
            );
        }
        for (kind, value) in
            [("raw", status.raw_bytes), ("usable", status.usable_bytes), ("used", status.used_bytes)]
        {
            bytes.add(vec![("backend", name.clone()), ("kind", kind.to_owned())], number(value));
        }
        cannot_heal.add(vec![("backend", name)], f64::from(u8::from(status.cannot_heal)));
    }
    let mut failing = Family::new("amafu_disk_failing", "gauge", "1 when the disk's SMART check fails");
    let mut slow =
        Family::new("amafu_disk_slow_milliseconds", "gauge", "99th percentile of recent guest I/O");
    let mut errors =
        Family::new("amafu_disk_io_errors_total", "counter", "I/O errors since the disk service started");
    let mut temperature = Family::new("amafu_disk_temperature_celsius", "gauge", "Temperature SMART reports");
    for device in &state.devices {
        let labels = || {
            vec![
                ("device", device.metadata.name.to_string()),
                ("node", device.specification.node.to_string()),
            ]
        };
        if let Some(health) = device.status.health {
            failing.add(labels(), f64::from(u8::from(!health.passed)));
            if let Some(celsius) = health.temperature_celsius {
                temperature.add(labels(), number(celsius));
            }
        }
        if let Some(io) = device.status.io {
            slow.add(labels(), number(io.slow_milliseconds));
            errors.add(labels(), number(io.errors));
        }
    }
    vec![groups, bytes, cannot_heal, failing, slow, errors, temperature]
}

fn node_families(state: &ClusterState) -> Vec<Family> {
    let mut ready = Family::new("amafu_node_ready", "gauge", "1 when the node is ready");
    let mut renewal = Family::new(
        "amafu_node_lease_renewal_milliseconds",
        "gauge",
        "Slowest recent renewal of the node's lease",
    );
    let mut failed =
        Family::new("amafu_node_lease_failed_renewals_total", "counter", "Failed renewals of the lease");
    for node in &state.nodes {
        let labels = || vec![("node", node.metadata.name.to_string())];
        ready.add(labels(), f64::from(u8::from(node.status.phase == NodePhase::Ready)));
        if let Some(lease) = node.status.lease {
            renewal.add(labels(), number(lease.slowest_recent_renewal_milliseconds));
            failed.add(labels(), number(lease.failed_renewals));
        }
    }
    vec![ready, renewal, failed]
}

fn workload_families(state: &ClusterState) -> Vec<Family> {
    let mut vms = Family::new("amafu_vms", "gauge", "VMs by phase");
    let mut by_phase: BTreeMap<String, u64> = BTreeMap::new();
    for vm in &state.vms {
        *by_phase.entry(kebab(&vm.status.phase)).or_default() += 1;
    }
    for (phase, count) in by_phase {
        vms.add(vec![("phase", phase)], number(count));
    }
    let mut operations = Family::new("amafu_operations", "gauge", "Operations by kind and outcome");
    let mut by_outcome: BTreeMap<(String, &'static str), u64> = BTreeMap::new();
    for operation in &state.operations {
        let outcome = match &operation.status.outcome {
            None => "running",
            Some(OperationOutcome::Succeeded) => "succeeded",
            Some(OperationOutcome::Failed { .. }) => "failed",
            Some(OperationOutcome::Cancelled) => "cancelled",
        };
        *by_outcome.entry((operation.specification.kind.to_string(), outcome)).or_default() += 1;
    }
    for ((kind, outcome), count) in by_outcome {
        operations.add(vec![("kind", kind), ("outcome", outcome.to_owned())], number(count));
    }
    vec![vms, operations]
}

#[must_use]
pub fn render(state: &ClusterState) -> String {
    let mut out = String::new();
    for family in storage_families(state).iter().chain(&node_families(state)).chain(&workload_families(state))
    {
        family.render(&mut out);
    }
    out
}

pub async fn metrics(state: ApiState, context: RequestContext, target: Uri) -> Result<ApiSuccess, ApiError> {
    let operation = Operation::new(KindDescriptor::of::<Node>(), Verb::List, context, &target, None)?;
    operation.authorize()?;
    let store = state.store.as_ref();
    let failed = |error| operation.store_error(error);
    let cluster = ClusterState {
        backends: list::<StorageBackend>(store, None, Consistency::Stale).await.map_err(failed)?,
        devices: list::<BlockDevice>(store, None, Consistency::Stale).await.map_err(failed)?,
        nodes: list::<Node>(store, None, Consistency::Stale).await.map_err(failed)?,
        vms: list::<Vm>(store, None, Consistency::Stale).await.map_err(failed)?,
        operations: list::<ClusterOperation>(store, None, Consistency::Stale).await.map_err(failed)?,
    };
    Ok(operation.text(StatusCode::OK, render(&cluster), METRICS_CONTENT_TYPE))
}

#[cfg(test)]
mod tests {
    use amafu_domain::kinds::storage_backend::DistributedStatus;

    use super::*;

    #[test]
    fn a_backend_and_a_node_render_as_prometheus_text() {
        let mut backend: Object<StorageBackend> = serde_json::from_value(serde_json::json!({
            "metadata": {"id": "00000000-0000-0000-0000-000000000001", "name": "pool", "generation": 1, "observed_generation": 1, "version": 1, "is_deleting": false},
            "specification": {"provider": {"type": "distributed", "devices": ["disk-1"]}},
            "status": {"phase": "ready"}
        }))
        .unwrap();
        backend.status.distributed = Some(DistributedStatus {
            raw_bytes: 300,
            usable_bytes: 100,
            used_bytes: 30,
            healthy_groups: 120,
            recovering_groups: 8,
            ..DistributedStatus::default()
        });
        let text = render(&ClusterState { backends: vec![backend], ..ClusterState::default() });
        assert!(text.contains("# TYPE amafu_storage_placement_groups gauge"));
        assert!(text.contains(r#"amafu_storage_placement_groups{backend="pool",state="recovering"} 8"#));
        assert!(text.contains(r#"amafu_storage_bytes{backend="pool",kind="used"} 30"#));
        assert!(text.contains(r#"amafu_storage_cannot_heal{backend="pool"} 0"#));
    }

    #[test]
    fn label_values_are_escaped() {
        assert_eq!(escaped("a\"b\\c\nd"), "a\\\"b\\\\c\\nd");
    }
}
