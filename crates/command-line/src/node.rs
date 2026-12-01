use amafu_api::ApiClient;
use amafu_domain::kinds::node::{Node, NodeRole, NodeSpecification, StoreHealth};
use amafu_domain::kinds::node_invitation::{NodeInvitation, NodeInvitationSpecification};
use amafu_domain::{NodeName, Object, ObjectName, ZoneName};
use clap::Subcommand;

use crate::output::{OutputFormat, Table, print_structured};

const INVITATION_ATTEMPTS: u32 = 5;

#[derive(Subcommand)]
pub enum NodeCommand {
    #[command(about = "List nodes")]
    List,
    #[command(about = "Show a node")]
    Show { name: String },
    #[command(about = "Stop placing new workloads on a node")]
    Cordon { name: String },
    #[command(about = "Allow new workloads on a node again")]
    Uncordon { name: String },
    #[command(about = "Change the roles a node takes on after it joined; today only the dashboard role")]
    Update {
        name: String,
        #[arg(long = "add-role", value_parser = parse_role, value_name = "ROLE")]
        added: Vec<NodeRole>,
        #[arg(long = "remove-role", value_parser = parse_role, value_name = "ROLE")]
        removed: Vec<NodeRole>,
    },
    #[command(about = "Show a node's log, newest last")]
    Logs {
        name: String,
        #[arg(long, default_value = "200", help = "How many of the newest lines to show")]
        lines: u32,
        #[arg(long, value_parser = parse_time, value_name = "TIME", help = "Only lines from this RFC 3339 time on")]
        since: Option<time::OffsetDateTime>,
        #[arg(long, help = "Keep showing new lines as they are written")]
        follow: bool,
    },
    #[command(about = "Make a join code a new compute machine types into the installer")]
    Invite {
        #[arg(long, help = "The zone the new machines join")]
        zone: Option<ZoneName>,
        #[arg(long, default_value = "1", help = "How many machines the code joins")]
        uses: u32,
        #[arg(long, default_value = "24", help = "How many hours the code works")]
        hours: u32,
    },
    #[command(about = "Cordon a node and move every VM off it")]
    Evacuate {
        name: NodeName,
        #[arg(long, help = "Wait until every VM has moved")]
        wait: bool,
        #[arg(long, value_name = "SECONDS", default_value = "1800")]
        timeout: u64,
    },
}

fn parse_time(text: &str) -> Result<time::OffsetDateTime, String> {
    time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339)
        .map_err(|error| format!("{text} is not an RFC 3339 time, like 2026-11-29T16:00:00Z: {error}"))
}

fn parse_role(text: &str) -> Result<NodeRole, String> {
    serde_json::from_value(serde_json::Value::String(text.to_owned()))
        .map_err(|_| format!("{text} is not a node role; the roles are core, compute and dashboard"))
}

fn store_column(health: Option<&StoreHealth>) -> String {
    match health {
        None => String::from("-"),
        Some(health) if health.followers_catching_up > 0 => {
            format!("followers catching up: {}", health.followers_catching_up)
        }
        Some(health) if health.is_stable => String::from("stable"),
        Some(health) => format!("unsettled ({} elections)", health.elections_started),
    }
}

fn print_nodes(nodes: &[Object<Node>], format: OutputFormat) -> anyhow::Result<()> {
    if format != OutputFormat::Table {
        return print_structured(&nodes, format);
    }
    let mut table = Table::new(vec![
        "NAME",
        "PHASE",
        "ROLES",
        "ZONE",
        "UNDERLAY",
        "CORDONED",
        "CPUS",
        "MEMORY",
        "VERSION",
        "STORE",
        "CLUSTER ADDRESS",
    ]);
    for node in nodes {
        let roles: Vec<String> = node
            .specification
            .roles
            .iter()
            .filter_map(|role| serde_json::to_value(role).ok()?.as_str().map(str::to_owned))
            .collect();
        let phase =
            serde_json::to_value(node.status.phase).ok().and_then(|value| value.as_str().map(str::to_owned));
        table.add(vec![
            node.metadata.name.to_string(),
            phase.unwrap_or_default(),
            roles.join(","),
            node.specification.zone.as_ref().map_or_else(|| String::from("-"), ToString::to_string),
            node.status.underlay_address.map_or_else(|| String::from("-"), |address| address.to_string()),
            if node.specification.is_cordoned { String::from("yes") } else { String::from("no") },
            node.status.capacity.cpu_count.to_string(),
            format!("{} MiB", node.status.capacity.memory_mebibytes),
            node.status.software_version.clone(),
            store_column(node.status.store.as_ref()),
            if node.status.holds_cluster_address { String::from("held") } else { String::from("-") },
        ]);
    }
    crate::output::emit(&table.render())?;
    Ok(())
}

async fn set_cordoned(client: &ApiClient, name: &str, is_cordoned: bool) -> anyhow::Result<Object<Node>> {
    let node = client.get::<Node>(name).await?;
    let specification = NodeSpecification { is_cordoned, ..node.specification };
    Ok(client.update::<Node>(name, &specification, Some(node.metadata.generation)).await?)
}

async fn change_roles(
    client: &ApiClient,
    name: &str,
    added: &[NodeRole],
    removed: &[NodeRole],
) -> anyhow::Result<Object<Node>> {
    let node = client.get::<Node>(name).await?;
    let mut roles = node.specification.roles.clone();
    roles.extend(added);
    roles.retain(|role| !removed.contains(role));
    let specification = NodeSpecification { roles, ..node.specification };
    Ok(client.update::<Node>(name, &specification, Some(node.metadata.generation)).await?)
}

async fn invite(client: &ApiClient, zone: Option<ZoneName>, uses: u32, hours: u32) -> anyhow::Result<()> {
    for _ in 0..INVITATION_ATTEMPTS {
        let code = amafu_joining::new_code();
        let parsed: amafu_joining::JoinCode = code.parse()?;
        let specification = NodeInvitationSpecification {
            password_sha256: parsed.password_hexadecimal(),
            roles: std::collections::BTreeSet::from([NodeRole::Compute]),
            zone: zone.clone(),
            expires_at: time::OffsetDateTime::now_utc() + time::Duration::hours(i64::from(hours)),
            uses,
            shown_on: None,
        };
        match client.create::<NodeInvitation>(&ObjectName::new(parsed.invitation())?, &specification).await {
            Ok(_) => {
                println!("{code}");
                eprintln!(
                    "Type this code into the installer of each new machine; it joins {uses} machine(s) within {hours} hours."
                );
                return Ok(());
            }
            Err(error) if error.is_conflict() => {}
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::bail!("no free join code could be made; try again")
}

pub async fn run(client: &ApiClient, command: NodeCommand, format: OutputFormat) -> anyhow::Result<()> {
    match command {
        NodeCommand::List => print_nodes(&client.list::<Node>().await?, format),
        NodeCommand::Show { name } => print_structured(&client.get::<Node>(&name).await?, format),
        NodeCommand::Cordon { name } => print_nodes(&[set_cordoned(client, &name, true).await?], format),
        NodeCommand::Uncordon { name } => print_nodes(&[set_cordoned(client, &name, false).await?], format),
        NodeCommand::Update { name, added, removed } => {
            print_nodes(&[change_roles(client, &name, &added, &removed).await?], format)
        }
        NodeCommand::Logs { name, lines, since, follow } => {
            crate::inspection::node_log(client, &name, lines, since, follow, format).await
        }
        NodeCommand::Invite { zone, uses, hours } => invite(client, zone, uses, hours).await,
        NodeCommand::Evacuate { name, wait, timeout } => {
            let wait = wait.then(|| std::time::Duration::from_secs(timeout));
            crate::operation::evacuate(client, &name, wait, format).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_are_named_as_the_api_names_them() {
        assert_eq!(parse_role("dashboard"), Ok(NodeRole::Dashboard));
        assert!(parse_role("leader").unwrap_err().contains("core, compute and dashboard"));
    }

    #[test]
    fn the_store_column_tells_stable_voters_from_unsettled_or_lagging_ones_and_non_voters() {
        assert_eq!(store_column(None), "-");
        let stable = StoreHealth { is_stable: true, ..StoreHealth::default() };
        assert_eq!(store_column(Some(&stable)), "stable");
        let unsettled = StoreHealth { elections_started: 4, ..StoreHealth::default() };
        assert_eq!(store_column(Some(&unsettled)), "unsettled (4 elections)");
        let leading_a_lagging_follower =
            StoreHealth { is_stable: true, followers_catching_up: 1, ..StoreHealth::default() };
        assert_eq!(store_column(Some(&leading_a_lagging_follower)), "followers catching up: 1");
    }
}
