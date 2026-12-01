import { Button, CheckboxInput, Input, MainTable, Select, Textarea } from "@canonical/react-components";
import { useState } from "react";

import { call, create, objectPath, update } from "../cluster/client";
import type { AccountSettings, AccountSettingsSpecification, GroupRole, Role, User } from "../cluster/kinds";
import { useCollection } from "../cluster/live";
import { clusterScope } from "../cluster/scopes";
import CollectionNotice from "../components/CollectionNotice";
import DeleteConfirmation from "../components/DeleteConfirmation";
import IconAction from "../components/IconAction";
import PageHeader from "../components/PageHeader";
import Panel, { SubmitFooter } from "../components/Panel";
import Status from "../components/Status";
import { usePanel } from "../components/panels";
import { useSubmission } from "../components/submission";

const USERS = clusterScope("users");
const SETTINGS = clusterScope("account-settings");
const CLIENT_SECRETS = clusterScope("oidc-client-secrets");
const SETTINGS_NAME = "accounts";
const CLIENT_SECRET_NAME = "oidc";
const ROLES: Role[] = ["admin", "operator", "member", "viewer"];
const ROLE_OPTIONS = ROLES.map((role) => ({ value: role, label: role }));

function setPassword(name: string, password: string): Promise<unknown> {
  return call("PUT", `/api/v1/users/${name}/password`, { password });
}

function AddUserPanel({ onClose }: { onClose: () => void }) {
  const [name, setName] = useState("");
  const [role, setRole] = useState<Role>("viewer");
  const [project, setProject] = useState("default");
  const [password, setPasswordText] = useState("");
  const { isBusy, problem, submit } = useSubmission();
  const added = async () => {
    await create(USERS, name, { source: "local", is_enabled: true, role, project });
    await setPassword(name, password);
  };
  return (
    <Panel
      title="Add a local user"
      onClose={onClose}
      problem={problem}
      onSubmit={() => void submit(added, onClose)}
      footer={<SubmitFooter label="Add user" isBusy={isBusy} onCancel={onClose} />}
    >
      <Input type="text" id="user-name" label="Username" required value={name} onChange={(event) => setName(event.target.value)} />
      <div className="field-pair">
        <Select id="user-role" label="Role" value={role} options={ROLE_OPTIONS} onChange={(event) => setRole(event.target.value as Role)} />
        <Input type="text" id="user-project" label="Project" required value={project} onChange={(event) => setProject(event.target.value)} />
      </div>
      <Input id="user-password" label="Password" type="password" autoComplete="new-password" required help="At least 12 characters." value={password} onChange={(event) => setPasswordText(event.target.value)} />
    </Panel>
  );
}

function EditUserPanel({ user, onClose }: { user: User; onClose: () => void }) {
  const [role, setRole] = useState<Role | "">(user.specification.role ?? "");
  const [project, setProject] = useState(user.specification.project);
  const [isEnabled, setEnabled] = useState(user.specification.is_enabled);
  const [password, setPasswordText] = useState("");
  const { isBusy, problem, submit } = useSubmission();
  const isLocal = user.specification.source === "local";
  const saved = async () => {
    const { role: _previous, ...rest } = user.specification;
    const specification = { ...rest, project, is_enabled: isEnabled, ...(role ? { role } : {}) };
    await update(USERS, user.metadata.name, specification, user.metadata.generation);
    if (isLocal && password) {
      await setPassword(user.metadata.name, password);
    }
  };
  return (
    <Panel
      title={`Edit ${user.metadata.name}`}
      onClose={onClose}
      problem={problem}
      onSubmit={() => void submit(saved, onClose)}
      footer={<SubmitFooter label="Save" isBusy={isBusy} onCancel={onClose} />}
    >
      <div className="field-pair">
        <Select
          id="edit-role"
          label="Role"
          value={role}
          options={[{ value: "", label: "none" }, ...ROLE_OPTIONS]}
          onChange={(event) => setRole(event.target.value as Role | "")}
        />
        <Input type="text" id="edit-project" label="Project" required value={project} onChange={(event) => setProject(event.target.value)} />
      </div>
      <CheckboxInput label="Can sign in" checked={isEnabled} onChange={() => setEnabled(!isEnabled)} />
      {isLocal && (
        <Input id="edit-password" label="New password" type="password" autoComplete="new-password" help="Leave empty to keep the current one." value={password} onChange={(event) => setPasswordText(event.target.value)} />
      )}
    </Panel>
  );
}

function parseGroupRoles(text: string): GroupRole[] {
  return text
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line.length > 0)
    .map((line) => {
      const [group, rest = ""] = line.split("=");
      const [role, project = "default"] = rest.split("@");
      return { group: group.trim(), role: role.trim() as Role, project: project.trim() };
    });
}

function formatGroupRoles(mappings: GroupRole[] = []): string {
  return mappings.map((mapping) => `${mapping.group}=${mapping.role}@${mapping.project}`).join("\n");
}

function SignInPanel({ current, onClose }: { current?: AccountSettings; onClose: () => void }) {
  const settings = current?.specification;
  const [localSignIn, setLocalSignIn] = useState(settings?.local_sign_in ?? true);
  const [useOidc, setUseOidc] = useState(Boolean(settings?.oidc));
  const [issuer, setIssuer] = useState(settings?.oidc?.issuer ?? "");
  const [clientId, setClientId] = useState(settings?.oidc?.client_id ?? "");
  const [clientSecret, setClientSecret] = useState("");
  const [scopes, setScopes] = useState((settings?.oidc?.scopes ?? ["openid", "profile", "email", "groups"]).join(" "));
  const [nameClaim, setNameClaim] = useState(settings?.oidc?.name_claim ?? "preferred_username");
  const [groupsClaim, setGroupsClaim] = useState(settings?.oidc?.groups_claim ?? "groups");
  const [groupRoles, setGroupRoles] = useState(formatGroupRoles(settings?.oidc?.group_roles));
  const [authority, setAuthority] = useState(settings?.oidc?.certificate_authority ?? "");
  const { isBusy, problem, submit } = useSubmission();
  const saved = async () => {
    const specification: AccountSettingsSpecification = {
      local_sign_in: localSignIn,
      ...(useOidc
        ? {
            oidc: {
              issuer,
              client_id: clientId,
              scopes: scopes.split(/\s+/).filter(Boolean),
              name_claim: nameClaim,
              groups_claim: groupsClaim,
              group_roles: parseGroupRoles(groupRoles),
              ...(authority.trim() ? { certificate_authority: authority.trim() } : {}),
            },
          }
        : {}),
    };
    if (useOidc && clientSecret) {
      await create(CLIENT_SECRETS, CLIENT_SECRET_NAME, { client_secret: clientSecret }).catch(() =>
        call("PUT", objectPath(CLIENT_SECRETS, CLIENT_SECRET_NAME), { specification: { client_secret: clientSecret } }),
      );
    }
    if (current) {
      await update(SETTINGS, SETTINGS_NAME, specification, current.metadata.generation);
    } else {
      await create(SETTINGS, SETTINGS_NAME, specification);
    }
  };
  return (
    <Panel
      title="Sign-in settings"
      onClose={onClose}
      problem={problem}
      onSubmit={() => void submit(saved, onClose)}
      footer={<SubmitFooter label="Save" isBusy={isBusy} onCancel={onClose} />}
    >
      <CheckboxInput label="Local users can sign in" checked={localSignIn} onChange={() => setLocalSignIn(!localSignIn)} />
      <p className="u-text--muted">
        With local sign-in off, local administrators can still sign in while the identity provider is unreachable.
      </p>
      <CheckboxInput label="Sign in through an OpenID Connect provider" checked={useOidc} onChange={() => setUseOidc(!useOidc)} />
      {useOidc && (
        <>
          <Input type="url" id="oidc-issuer" label="Issuer" placeholder="https://login.example.com" required value={issuer} onChange={(event) => setIssuer(event.target.value)} />
          <div className="field-pair">
            <Input type="text" id="oidc-client" label="Client ID" required value={clientId} onChange={(event) => setClientId(event.target.value)} />
            <Input id="oidc-secret" label="Client secret" type="password" autoComplete="off" help="Write-only; leave empty to keep it." value={clientSecret} onChange={(event) => setClientSecret(event.target.value)} />
          </div>
          <Input type="text" id="oidc-scopes" label="Scopes" value={scopes} onChange={(event) => setScopes(event.target.value)} />
          <div className="field-pair">
            <Input type="text" id="oidc-name" label="Name claim" value={nameClaim} onChange={(event) => setNameClaim(event.target.value)} />
            <Input type="text" id="oidc-groups" label="Groups claim" value={groupsClaim} onChange={(event) => setGroupsClaim(event.target.value)} />
          </div>
          <Textarea id="oidc-authority" label="Certificate authority" rows={3} placeholder="-----BEGIN CERTIFICATE-----" help="Only when the provider's certificate comes from a private authority." value={authority} onChange={(event) => setAuthority(event.target.value)} />
          <Textarea id="oidc-group-roles" label="Group roles" rows={4} placeholder="platform-admins=admin@default" help="One group=role@project per line. A first sign-in gets the strongest mapped role, or none." value={groupRoles} onChange={(event) => setGroupRoles(event.target.value)} />
        </>
      )}
    </Panel>
  );
}

interface ProviderCheck {
  check: string;
  passed: boolean;
  detail?: string | null;
}

function ProviderCheckPanel({ onClose }: { onClose: () => void }) {
  const [checks, setChecks] = useState<ProviderCheck[] | null>(null);
  const { isBusy, problem, submit } = useSubmission();
  const run = () =>
    submit(async () => {
      const answer = await call<{ checks: ProviderCheck[] }>("GET", "/api/v1/sign-in/oidc/check");
      setChecks(answer.checks);
    });
  return (
    <Panel
      title="Check the identity provider"
      onClose={onClose}
      problem={problem}
      onSubmit={() => void run()}
      footer={<SubmitFooter label="Check" isBusy={isBusy} onCancel={onClose} />}
    >
      <p className="u-text--muted">Reads the provider's discovery document and signing keys, as a sign-in would.</p>
      {checks && (
        <MainTable
          headers={[{ content: "Check" }, { content: "Result" }]}
          rows={checks.map((check) => ({
            key: check.check,
            columns: [
              { content: check.check },
              {
                content: check.passed ? (
                  <Status phase="running" label="Passed" />
                ) : (
                  <Status phase="failed" label="Failed" detail={check.detail ?? undefined} />
                ),
              },
            ],
          }))}
        />
      )}
    </Panel>
  );
}

function formatTime(time?: string): string {
  return time ? new Date(time).toLocaleString() : "never";
}

export default function Accounts() {
  const users = useCollection<User>(USERS);
  const settings = useCollection<AccountSettings>(SETTINGS);
  const panel = usePanel();
  const current = settings.items.find((item) => item.metadata.name === SETTINGS_NAME);
  const editing = users.items.find((user) => user.metadata.name === panel.subject);
  const specification = current?.specification;

  return (
    <div className="page">
      <PageHeader title="Accounts" />
      <div className="section-header">
        <h2 className="p-heading--4 u-no-margin--bottom">Users</h2>
        <Button appearance="positive" className="u-no-margin--bottom" onClick={() => panel.open("create")}>
          Add user
        </Button>
      </div>
      <CollectionNotice state={users.state} noun="users" />
      <MainTable
        responsive
        headers={[
          { content: "Username" },
          { content: "Source" },
          { content: "Role" },
          { content: "Project" },
          { content: "State" },
          { content: "Last sign-in" },
          { content: "Actions", className: "u-align--right" },
        ]}
        rows={users.items.map((user) => ({
          key: user.metadata.name,
          columns: [
            { content: user.metadata.name },
            { content: user.specification.source === "local" ? "Local" : "OIDC" },
            { content: user.specification.role ?? "none" },
            { content: user.specification.project },
            {
              content: user.specification.is_enabled ? (
                <Status phase="running" label="Enabled" />
              ) : (
                <Status phase="stopped" label="Disabled" />
              ),
            },
            { content: formatTime(user.status.last_signed_in_at) },
            {
              content: (
                <>
                  <IconAction icon="edit" label={`Edit ${user.metadata.name}`} onClick={() => panel.open("edit", user.metadata.name)} />
                  <IconAction icon="delete" label={`Delete ${user.metadata.name}`} onClick={() => panel.open("delete", user.metadata.name)} />
                </>
              ),
              className: "u-align--right",
            },
          ],
        }))}
      />
      <div className="section-header">
        <h2 className="p-heading--4 u-no-margin--bottom">Sign-in</h2>
        <div>
          {specification?.oidc && (
            <Button className="u-no-margin--bottom" onClick={() => panel.open("check")}>
              Check provider
            </Button>
          )}
          <Button className="u-no-margin--bottom" onClick={() => panel.open("sign-in")}>
            Change
          </Button>
        </div>
      </div>
      <MainTable
        responsive
        headers={[{ content: "Setting" }, { content: "Value" }]}
        rows={[
          { key: "local", columns: [{ content: "Local users" }, { content: specification?.local_sign_in === false ? "Off" : "On" }] },
          { key: "oidc", columns: [{ content: "Identity provider" }, { content: specification?.oidc?.issuer ?? "None" }] },
        ]}
      />
      {panel.panel === "create" && <AddUserPanel onClose={panel.close} />}
      {panel.panel === "edit" && editing && <EditUserPanel user={editing} onClose={panel.close} />}
      {panel.panel === "sign-in" && settings.state === "live" && <SignInPanel current={current} onClose={panel.close} />}
      {panel.panel === "check" && <ProviderCheckPanel onClose={panel.close} />}
      {panel.panel === "delete" && panel.subject && <DeleteConfirmation scope={USERS} name={panel.subject} noun="user" onClose={panel.close} />}
    </div>
  );
}
