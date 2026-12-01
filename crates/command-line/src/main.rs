mod audit_sink;
mod block_device;
mod catalog;
mod cluster_address;
mod connection;
mod container;
mod dashboard;
mod environment_settings;
mod floating_ip;
mod guests;
mod image;
mod inspection;
mod install;
mod juju;
mod kubernetes;
mod login;
mod network;
mod node;
mod operation;
mod output;
mod release;
mod resources;
mod security_group;
mod service_account;
mod ssh_key;
mod step_plans;
mod storage_backend;
mod upgrade;
mod vm;
mod volume;

use std::process::ExitCode;

use clap::{Parser, Subcommand};

use crate::connection::ConnectionArguments;
use crate::output::OutputFormat;

#[derive(Parser)]
#[command(name = "amafu", about = "Manage an Amafu cluster", version)]
struct Arguments {
    #[command(flatten)]
    connection: ConnectionArguments,
    #[arg(long, global = true, value_enum, default_value_t = OutputFormat::Table)]
    output: OutputFormat,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[command(subcommand, about = "Create and manage virtual machines")]
    Vm(vm::VmCommand),
    #[command(subcommand, about = "Run container images in small VMs")]
    Container(container::ContainerCommand),
    #[command(subcommand, about = "Register disk and container images")]
    Image(image::ImageCommand),
    #[command(subcommand, about = "Create and manage volumes")]
    Volume(volume::VolumeCommand),
    #[command(subcommand, about = "Snapshot volumes, and clone new volumes from snapshots")]
    VolumeSnapshot(volume::VolumeSnapshotCommand),
    #[command(subcommand, about = "Create and manage private networks")]
    Network(network::NetworkCommand),
    #[command(subcommand, about = "Declare address ranges for floating IPs")]
    ExternalNetwork(floating_ip::ExternalNetworkCommand),
    #[command(subcommand, about = "Reach VMs from outside through addresses that can move")]
    FloatingIp(floating_ip::FloatingIpCommand),
    #[command(subcommand, about = "Control traffic to and from VM interfaces")]
    SecurityGroup(security_group::SecurityGroupCommand),
    #[command(subcommand, about = "Declare where volumes are kept")]
    StorageBackend(storage_backend::StorageBackendCommand),
    #[command(subcommand, about = "See the disks compute nodes can give to distributed storage")]
    BlockDevice(block_device::BlockDeviceCommand),
    #[command(subcommand, about = "Inspect and manage nodes")]
    Node(node::NodeCommand),
    #[command(
        subcommand,
        about = "Follow, pause and cancel migrations, evacuations, recoveries and upgrades"
    )]
    Operation(operation::OperationCommand),
    #[command(subcommand, about = "Export the audit log to syslog or object storage")]
    AuditSink(audit_sink::AuditSinkCommand),
    #[command(subcommand, about = "Upgrade the cluster to a new image, roll back or finalize")]
    Upgrade(upgrade::UpgradeCommand),
    #[command(about = "Deploy a new cluster from MAAS")]
    Install(install::InstallArguments),
    #[command(subcommand, about = "Create signing keys and sign node images")]
    Release(release::ReleaseCommand),
    #[command(subcommand, about = "Create and change Kubernetes clusters, and reach them with kubectl")]
    Kubernetes(kubernetes::KubernetesCommand),
    #[command(subcommand, about = "Bootstrap and change Juju controllers")]
    Juju(juju::JujuCommand),
    #[command(
        subcommand,
        about = "Choose the images Kubernetes clusters and Juju controllers are built from"
    )]
    EnvironmentSettings(environment_settings::EnvironmentSettingsCommand),
    #[command(subcommand, about = "Let LXD servers in your VMs show Amafu what they host")]
    Lxd(guests::LxdCommand),
    #[command(subcommand, about = "Give automation its own credentials")]
    ServiceAccount(service_account::ServiceAccountCommand),
    #[command(subcommand, about = "Add, generate and import the SSH keys VMs and containers accept")]
    SshKey(ssh_key::SshKeyCommand),
    #[command(subcommand, about = "Gather SSH keys to grant them together")]
    SshKeyGroup(ssh_key::SshKeyGroupCommand),
    #[command(subcommand, about = "Serve the web dashboard outside the cluster")]
    Dashboard(dashboard::DashboardCommand),
    #[command(subcommand, about = "Set the address the dashboard and the API answer on")]
    ClusterAddress(cluster_address::ClusterAddressCommand),
    #[command(about = "Sign in with a password or the identity provider, and keep an expiring token")]
    Login(login::LoginArguments),
    #[command(about = "Forget the token kept by amafu login")]
    Logout,
}

async fn run(arguments: Arguments) -> anyhow::Result<()> {
    let command = match arguments.command {
        Command::Install(install) => return install::run(install).await,
        Command::Release(command) => return release::run(command),
        Command::Dashboard(command) => {
            return dashboard::run(command, arguments.connection.certificate_authority()).await;
        }
        Command::Login(login) => {
            let client = arguments.connection.anonymous_client()?;
            return login::run(&client, arguments.connection.endpoint(), login).await;
        }
        Command::Logout => return login::log_out(),
        command => command,
    };
    let client = arguments.connection.client()?;
    match command {
        Command::Vm(command) => vm::run(&client, command, arguments.output).await,
        Command::Container(command) => container::run(&client, command, arguments.output).await,
        Command::Image(command) => image::run(&client, command, arguments.output).await,
        Command::Volume(command) => volume::run(&client, command, arguments.output).await,
        Command::VolumeSnapshot(command) => volume::run_snapshot(&client, command, arguments.output).await,
        Command::Network(command) => network::run(&client, command, arguments.output).await,
        Command::ExternalNetwork(command) => {
            floating_ip::run_external(&client, command, arguments.output).await
        }
        Command::FloatingIp(command) => floating_ip::run(&client, command, arguments.output).await,
        Command::SecurityGroup(command) => security_group::run(&client, command, arguments.output).await,
        Command::StorageBackend(command) => storage_backend::run(&client, command, arguments.output).await,
        Command::BlockDevice(command) => block_device::run(&client, command, arguments.output).await,
        Command::Node(command) => node::run(&client, command, arguments.output).await,
        Command::Operation(command) => operation::run(&client, command, arguments.output).await,
        Command::AuditSink(command) => audit_sink::run(&client, command, arguments.output).await,
        Command::Lxd(command) => guests::run(&client, command).await,
        Command::EnvironmentSettings(command) => {
            environment_settings::run(&client, command, arguments.output).await
        }
        Command::Upgrade(command) => upgrade::run(&client, command, arguments.output).await,
        Command::Kubernetes(command) => kubernetes::run(&client, command, arguments.output).await,
        Command::Juju(command) => juju::run(&client, command, arguments.output).await,
        Command::ServiceAccount(command) => service_account::run(&client, command, arguments.output).await,
        Command::SshKey(command) => ssh_key::run(&client, command, arguments.output).await,
        Command::SshKeyGroup(command) => ssh_key::run_group(&client, command, arguments.output).await,
        Command::ClusterAddress(command) => cluster_address::run(&client, command, arguments.output).await,
        Command::Install(_)
        | Command::Release(_)
        | Command::Dashboard(_)
        | Command::Login(_)
        | Command::Logout => Ok(()),
    }
}

fn main() -> ExitCode {
    let arguments = Arguments::parse();
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(arguments)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) if output::is_closed_output(&error) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::Arguments;

    #[test]
    fn every_command_line_is_well_formed() {
        Arguments::command().debug_assert();
    }
}
