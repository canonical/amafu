mod account_setup;
mod boot;
mod bootstrap;
mod clock;
mod cluster_address;
mod control;
mod dashboard;
mod diagnostics;
mod distributed_storage;
mod hardware;
mod init;
mod inspection;
mod install;
mod joining;
mod restart_guard;
mod roles;
mod screen;
mod watchdog;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};

use amafu_node_configuration::NodeConfiguration;

const REBOOT_DELAY: Duration = Duration::from_secs(30);

#[derive(Parser)]
#[command(name = "amafu-node", about = "The Amafu node: PID 1, every role, and the per-VM processes")]
struct Arguments {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    Run {
        #[arg(long)]
        configuration: PathBuf,
    },
    Control {
        #[arg(long)]
        configuration: PathBuf,
    },
    VmProcess {
        #[arg(long)]
        directory: PathBuf,
    },
    Dashboard,
    VolumeDevice,
}

fn initialize_logging() {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let journal =
        tracing_subscriber::fmt::layer().json().with_writer(amafu_node_inspection::JournalWriter::default);
    let console = tracing_subscriber::fmt::layer()
        .compact()
        .with_target(false)
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stdout()))
        .with_timer(tracing_subscriber::fmt::time::UtcTime::new(time::macros::format_description!(
            "[hour]:[minute]:[second]"
        )))
        .with_writer(amafu_node_inspection::ConsoleWriter::default);
    tracing_subscriber::registry().with(filter).with(journal).with(console).init();
}

fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread().enable_all().build()
}

pub fn reap_orphans_forever() {
    tokio::spawn(async {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        loop {
            interval.tick().await;
            for reaped in amafu_system::reap_orphans() {
                tracing::info!(
                    process_id = reaped.process_id,
                    exit_code = reaped.exit_code,
                    signal = reaped.signal,
                    "a child process ended"
                );
            }
        }
    });
}

fn fail_as_process_one(error: &anyhow::Error) -> ExitCode {
    tracing::error!(error = format!("{error:#}"), ?REBOOT_DELAY, "the node cannot start; rebooting");
    std::thread::sleep(REBOOT_DELAY);
    if let Err(reboot_error) = amafu_system::reboot() {
        tracing::error!(%reboot_error, "rebooting failed");
    }
    loop {
        std::thread::park();
    }
}

fn report_panics_in_kernel_log() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        if let Ok(mut kernel_log) = std::fs::OpenOptions::new().write(true).open("/dev/kmsg") {
            let _ = std::io::Write::write_all(&mut kernel_log, format!("amafu-node: {panic}\n").as_bytes());
        }
        default_hook(panic);
    }));
}

fn process_one_runtime() -> anyhow::Result<tokio::runtime::Runtime> {
    report_panics_in_kernel_log();
    amafu_system::mount_essential_filesystems()?;
    Ok(runtime()?)
}

fn main() -> ExitCode {
    initialize_logging();
    let arguments = Arguments::parse();
    let outcome = match arguments.command {
        Some(Command::VmProcess { directory }) => {
            amafu_hypervisor::run_vm_process(&directory).map_err(anyhow::Error::from)
        }
        Some(Command::Dashboard) => dashboard::run_dashboard_process(),
        Some(Command::VolumeDevice) => distributed_storage::run_volume_device(),
        Some(Command::Control { configuration }) => control::drop_capabilities()
            .and_then(|()| runtime())
            .map_err(anyhow::Error::from)
            .and_then(|runtime| runtime.block_on(control::run(&configuration))),
        Some(Command::Run { configuration }) => runtime().map_err(anyhow::Error::from).and_then(|runtime| {
            runtime.block_on(async { roles::run(NodeConfiguration::load(&configuration)?, None).await })
        }),
        None if amafu_system::is_process_one() => match process_one_runtime() {
            Ok(runtime) if install::is_install_mode() => match runtime.block_on(install::run_installer()) {
                Ok(()) => Ok(()),
                Err(error) => return fail_as_process_one(&error),
            },
            Ok(runtime) => match runtime.block_on(init::run_as_process_one()) {
                Ok(()) => Ok(()),
                Err(error) => return fail_as_process_one(&error),
            },
            Err(error) => return fail_as_process_one(&error),
        },
        None => Err(anyhow::anyhow!("run as PID 1, or give a command; see --help")),
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(error = format!("{error:#}"), "amafu-node failed");
            ExitCode::FAILURE
        }
    }
}
