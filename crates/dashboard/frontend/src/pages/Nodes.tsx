import { Button, ConfirmationModal, Input, MainTable, Notification } from "@canonical/react-components";
import { useState } from "react";

import { create, update } from "../cluster/client";
import { newJoinCode } from "../cluster/joinCodes";
import type { Node } from "../cluster/kinds";
import { startEvacuation } from "../cluster/operations";
import { clusterScope } from "../cluster/scopes";
import CollectionNotice from "../components/CollectionNotice";
import Command from "../components/Command";
import IconAction from "../components/IconAction";
import Meter from "../components/Meter";
import PageHeader from "../components/PageHeader";
import Panel, { SubmitFooter } from "../components/Panel";
import SearchHeader, { matches } from "../components/SearchHeader";
import Status from "../components/Status";
import SubjectLink from "../components/SubjectLink";
import Tag from "../components/Tag";
import { usePanel } from "../components/panels";
import { useSubmission } from "../components/submission";
import { mebibytes, sentence, shortDigest, sinceNow } from "../format";
import { useProject } from "../session";
import { allocationOn, useAllocatedVms } from "./allocation";
import { DetailList, referenceOf, useNodes } from "./instances";

function nodePhase(node: Node): { phase: string; label?: string; detail?: string } {
  const phase = node.status.phase ?? "unknown";
  if (node.specification.is_cordoned) {
    return { phase: "cordoned", label: "Cordoned", detail: sentence(phase) };
  }
  const down = membersDown(node);
  if (down.length > 0) {
    return { phase: "degraded", label: "Degraded", detail: `${down.join(", ")} down` };
  }
  return { phase };
}

function versionOf(node: Node): string {
  return node.status.boot?.booted_image?.version ?? node.status.software_version ?? "—";
}

function storeSummary(node: Node): string | undefined {
  const store = node.status.store;
  if (!store) {
    return undefined;
  }
  const catchingUp = store.followers_catching_up ?? 0;
  const state = catchingUp > 0 ? `${catchingUp} followers catching up` : store.is_stable ? "Stable" : "Unsettled";
  return `${state} · ${store.elections_started} elections, ${store.leader_changes} leader changes, ${store.leaderless_seconds} s without a leader`;
}

function underlaySummary(node: Node): string | undefined {
  const underlay = node.status.underlay;
  if (!underlay) {
    return undefined;
  }
  const vlan = underlay.vlan ? `, VLAN ${underlay.vlan}` : "";
  const bond = underlay.bond
    ? ` · ${underlay.bond.mode}: ${underlay.bond.members
        .map((member) => `${member.name} ${member.has_link ? "up" : "down"}`)
        .join(", ")}`
    : "";
  return `${underlay.interface}${vlan}${bond}`;
}

function membersDown(node: Node): string[] {
  return (node.status.underlay?.bond?.members ?? []).filter((member) => !member.has_link).map((member) => member.name);
}

function setCordoned(node: Node, isCordoned: boolean): Promise<unknown> {
  return update(clusterScope("nodes"), node.metadata.name, { ...node.specification, is_cordoned: isCordoned }, node.metadata.generation);
}

function NodeDetail({ node, onClose }: { node: Node; onClose: () => void }) {
  const boot = node.status.boot;
  return (
    <Panel title={node.metadata.name} onClose={onClose}>
      {boot?.refused && (
        <Notification severity="negative" title={`Refused ${boot.refused.image.version}`}>
          {boot.refused.reason}
        </Notification>
      )}
      {membersDown(node).length > 0 && (
        <Notification severity="caution" title="A bond member is down">
          {membersDown(node).join(", ")} lost its link; the node runs on the other members.
        </Notification>
      )}
      {boot?.fallen_back_from && (
        <Notification severity="caution" title="Fell back">
          The node could not confirm {boot.fallen_back_from.version} and booted its previous image again.
        </Notification>
      )}
      <DetailList
        rows={[
          { label: "Status", value: <Status {...nodePhase(node)} /> },
          { label: "Roles", value: (node.specification.roles ?? []).join(", ") },
          { label: "Zone", value: node.specification.zone },
          { label: "Underlay", value: node.status.underlay_address },
          { label: "Interfaces", value: underlaySummary(node) },
          { label: "CPU baseline", value: node.status.cpu_baseline },
          { label: "Capacity", value: node.status.capacity ? `${node.status.capacity.cpu_count} vCPU, ${mebibytes(node.status.capacity.memory_mebibytes)}` : undefined },
          { label: "Software", value: node.status.software_version },
          { label: "Booted", value: boot?.booted_image ? `${boot.booted_image.version} from slot ${boot.booted_slot}` : undefined },
          { label: "Digest", value: boot?.booted_image ? shortDigest(boot.booted_image.digest) : undefined },
          { label: "Default slot", value: boot?.default_slot },
          { label: "Other slot", value: boot?.inactive_image?.version },
          { label: "Store", value: storeSummary(node) },
          { label: "Cluster address", value: node.status.holds_cluster_address ? "Held by this node" : undefined },
          { label: "Last heartbeat", value: sinceNow(node.status.last_heartbeat) },
        ]}
      />
      <Command words={["amafu", "node", "show", node.metadata.name]} />
    </Panel>
  );
}

function EvacuateConfirmation({ node, onClose }: { node: Node; onClose: () => void }) {
  const project = useProject();
  const allocated = useAllocatedVms();
  const { isBusy, problem, submit } = useSubmission();
  const hosted = allocationOn(allocated.vms, node.metadata.name).vms;
  return (
    <ConfirmationModal
      title={`Evacuate ${node.metadata.name}?`}
      confirmButtonLabel="Evacuate"
      confirmButtonAppearance="negative"
      confirmButtonLoading={isBusy}
      onConfirm={() =>
        void submit(() => startEvacuation(node.metadata.name, hosted.map((vm) => referenceOf(vm, project))), onClose)
      }
      close={onClose}
    >
      {problem && (
        <Notification severity="negative" title="The cluster refused">
          {problem}
        </Notification>
      )}
      {!allocated.isEveryProject && (
        <Notification severity="caution" title="Only your project is visible">
          VMs of other projects on this node are not moved; ask an admin to evacuate it.
        </Notification>
      )}
      <p>
        The node is cordoned, then its {hosted.length} VMs live-migrate one at a time. It stays cordoned afterwards.
      </p>
      <Command words={["amafu", "node", "evacuate", node.metadata.name]} />
    </ConfirmationModal>
  );
}

const INVITATIONS = clusterScope("node-invitations");

function AddMachinePanel({ onClose }: { onClose: () => void }) {
  const [zone, setZone] = useState("");
  const [uses, setUses] = useState("1");
  const [hours, setHours] = useState("24");
  const [code, setCode] = useState<string | null>(null);
  const { isBusy, problem, submit } = useSubmission();
  const made = async () => {
    const join = await newJoinCode();
    const expiresAt = new Date(Date.now() + Number(hours) * 3_600_000).toISOString();
    await create(INVITATIONS, join.invitation, {
      password_sha256: join.passwordSha256,
      roles: ["compute"],
      ...(zone.trim() ? { zone: zone.trim() } : {}),
      expires_at: expiresAt,
      uses: Number(uses),
    });
    setCode(join.code);
  };
  return (
    <Panel
      title="Add a machine"
      onClose={onClose}
      problem={problem}
      onSubmit={() => void submit(made)}
      footer={code ? <Button onClick={onClose}>Done</Button> : <SubmitFooter label="Make a join code" isBusy={isBusy} onCancel={onClose} />}
    >
      {code ? (
        <>
          <p>Boot the new machine from the Amafu installer stick, choose to join a cluster, and type:</p>
          <p className="join-code u-text--monospace">{code}</p>
          <p className="u-text--muted">
            It joins {uses} compute machine{uses === "1" ? "" : "s"} within {hours} hours. Core members also show a one-time code on their console.
          </p>
        </>
      ) : (
        <>
          <p className="u-text--muted">The code lets a new machine join as a compute node. Codes are checked with a password exchange, so the cluster never sees them.</p>
          <Input type="text" id="invite-zone" label="Zone" help="Leave empty for no zone." value={zone} onChange={(event) => setZone(event.target.value)} />
          <div className="field-pair">
            <Input type="number" id="invite-uses" label="Machines" min={1} max={100} value={uses} onChange={(event) => setUses(event.target.value)} />
            <Input type="number" id="invite-hours" label="Hours" min={1} value={hours} onChange={(event) => setHours(event.target.value)} />
          </div>
          <Command words={["amafu", "node", "invite", "--uses", uses, "--hours", hours]} />
        </>
      )}
    </Panel>
  );
}

export default function Nodes() {
  const nodes = useNodes();
  const allocated = useAllocatedVms();
  const panel = usePanel();
  const actions = useSubmission();
  const [query, setQuery] = useState("");
  const shown = nodes.items.filter((node) => matches(query, node.metadata.name, node.specification.zone, versionOf(node)));
  const subject = nodes.items.find((node) => node.metadata.name === panel.subject);

  return (
    <div className="page">
      <PageHeader title="Nodes">
        <SearchHeader noun="nodes" value={query} onChange={setQuery} />
        <Button appearance="positive" className="u-no-margin--bottom" onClick={() => panel.open("add-machine")}>
          Add machine
        </Button>
      </PageHeader>
      <CollectionNotice state={nodes.state} noun="nodes" />
      {!allocated.isEveryProject && nodes.state === "live" && (
        <p className="u-text--muted">Allocation counts only the VMs of your project.</p>
      )}
      {actions.problem && (
        <Notification severity="negative" title="The cluster refused" onDismiss={actions.clear}>
          {actions.problem}
        </Notification>
      )}
      <MainTable
        sortable
        responsive
        emptyStateMsg="No nodes."
        headers={[
          { content: "Name", sortKey: "name" },
          { content: "Zone", sortKey: "zone" },
          { content: "Status", sortKey: "status" },
          { content: "CPU allocated" },
          { content: "Memory allocated" },
          { content: "VMs", sortKey: "vms", className: "u-align--right" },
          { content: "Version", sortKey: "version" },
          { content: "Heartbeat" },
          { content: "Actions", className: "u-align--right" },
        ]}
        rows={shown.map((node) => {
          const allocation = allocationOn(allocated.vms, node.metadata.name);
          const capacity = node.status.capacity ?? { cpu_count: 0, memory_mebibytes: 0 };
          return {
            key: node.metadata.name,
            columns: [
              {
                content: (
                  <>
                    <SubjectLink name={node.metadata.name} />
                    <div className="tag-list">
                      {(node.specification.roles ?? []).map((role) => (
                        <Tag key={role} emphasis={role === "core" ? "information" : "plain"}>
                          {sentence(role)}
                        </Tag>
                      ))}
                    </div>
                  </>
                ),
              },
              { content: node.specification.zone ?? "—" },
              { content: <Status {...nodePhase(node)} /> },
              { content: <Meter used={allocation.cpus} total={capacity.cpu_count} label={`${allocation.cpus} of ${capacity.cpu_count} vCPU`} /> },
              {
                content: (
                  <Meter
                    used={allocation.mebibytes}
                    total={capacity.memory_mebibytes}
                    label={`${mebibytes(allocation.mebibytes)} of ${mebibytes(capacity.memory_mebibytes)}`}
                  />
                ),
              },
              { content: allocation.vms.length, className: "u-align--right" },
              { content: versionOf(node) },
              { content: sinceNow(node.status.last_heartbeat) },
              {
                content: (
                  <div className="row-actions">
                    <IconAction
                      icon={node.specification.is_cordoned ? "lock-unlock" : "lock-locked"}
                      label={node.specification.is_cordoned ? `Uncordon ${node.metadata.name}` : `Cordon ${node.metadata.name}`}
                      onClick={() => void actions.submit(() => setCordoned(node, !node.specification.is_cordoned))}
                    />
                    <IconAction icon="export" label={`Evacuate ${node.metadata.name}`} onClick={() => panel.open("evacuate", node.metadata.name)} />
                  </div>
                ),
                className: "u-align--right",
              },
            ],
            sortData: {
              name: node.metadata.name,
              zone: node.specification.zone ?? "",
              status: nodePhase(node).phase,
              vms: allocation.vms.length,
              version: versionOf(node),
            },
          };
        })}
      />
      {panel.panel === "detail" && subject && <NodeDetail node={subject} onClose={panel.close} />}
      {panel.panel === "evacuate" && subject && <EvacuateConfirmation node={subject} onClose={panel.close} />}
      {panel.panel === "add-machine" && <AddMachinePanel onClose={panel.close} />}
    </div>
  );
}
