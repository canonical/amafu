use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "amafu-website", about = "Serve the Amafu website", version)]
struct Arguments {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[command(about = "Serve the Amafu website")]
    Serve {
        #[arg(long, default_value = "0.0.0.0:8080")]
        listen: std::net::SocketAddr,
        #[arg(long, default_value = "/home/ubuntu/amafu/target/lab-release")]
        releases_dir: PathBuf,
        #[arg(long, default_value = "/home/ubuntu/amafu/docs")]
        docs_dir: PathBuf,
    },
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let arguments = Arguments::parse();
    match arguments.command {
        Command::Serve { listen, releases_dir, docs_dir } => {
            let listener = tokio::net::TcpListener::bind(listen).await?;
            println!("the website is serving on http://{listen}");
            axum::serve(listener, amafu_dashboard::website::standalone_router(releases_dir, docs_dir))
                .await?;
            Ok(())
        }
    }
}
