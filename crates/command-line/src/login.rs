use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::time::Duration;

use amafu_api::ApiClient;
use anyhow::Context;
use clap::Args;
use http::Method;
use rustix::termios::{LocalModes, OptionalActions, tcgetattr, tcsetattr};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;

const TOKEN_FILE: &str = "token.json";
const PENDING: [&str; 2] = ["authorization_pending", "slow_down"];

#[derive(Args)]
pub struct LoginArguments {
    #[arg(long, help = "Sign in as this local user; asked for when left out")]
    username: Option<String>,
    #[arg(long, help = "Sign in through the identity provider, in a browser on any device")]
    sso: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredToken {
    pub endpoint: String,
    pub token: String,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}

fn configuration_directory() -> Option<PathBuf> {
    std::env::var_os("AMAFU_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("XDG_CONFIG_HOME").map(|directory| PathBuf::from(directory).join("amafu"))
        })
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config/amafu")))
}

fn token_path() -> Option<PathBuf> {
    configuration_directory().map(|directory| directory.join(TOKEN_FILE))
}

#[must_use]
pub fn stored_token(endpoint: &str) -> Option<String> {
    let stored: StoredToken = serde_json::from_slice(&std::fs::read(token_path()?).ok()?).ok()?;
    (stored.endpoint == endpoint && stored.expires_at > OffsetDateTime::now_utc()).then_some(stored.token)
}

fn store(stored: &StoredToken) -> anyhow::Result<PathBuf> {
    let path = token_path().context("there is no home directory to keep the token in")?;
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&path)?.write_all(&serde_json::to_vec_pretty(stored)?)?;
    Ok(path)
}

fn ask(prompt: &str) -> anyhow::Result<String> {
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    Ok(answer.trim_end_matches(['\r', '\n']).to_owned())
}

fn ask_secretly(prompt: &str) -> anyhow::Result<String> {
    let stdin = std::io::stdin();
    let original = tcgetattr(&stdin).ok();
    if let Some(original) = &original {
        let mut quiet = original.clone();
        quiet.local_modes.remove(LocalModes::ECHO);
        tcsetattr(&stdin, OptionalActions::Now, &quiet)?;
    }
    let answer = ask(prompt);
    if let Some(original) = &original {
        tcsetattr(&stdin, OptionalActions::Now, original)?;
        eprintln!();
    }
    answer
}

async fn post(client: &ApiClient, path: &str, body: &Value) -> anyhow::Result<(u16, Value)> {
    let response = client.raw(Method::POST, path, Some(serde_json::to_vec(body)?)).await?;
    let answer = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
    Ok((response.status, answer))
}

fn refusal(answer: &Value) -> String {
    answer["error"]
        .as_str()
        .or(answer["message"].as_str())
        .unwrap_or("the cluster refused the sign-in")
        .to_owned()
}

async fn with_password(client: &ApiClient, username: Option<String>) -> anyhow::Result<Value> {
    let username = match username {
        Some(username) => username,
        None => ask("Username: ")?,
    };
    let password = ask_secretly("Password: ")?;
    let (status, answer) =
        post(client, "/v1/sign-in", &json!({"username": username, "password": password})).await?;
    if !(200..300).contains(&status) {
        anyhow::bail!("{}", refusal(&answer));
    }
    Ok(answer)
}

async fn with_provider(client: &ApiClient) -> anyhow::Result<Value> {
    let (status, device) = post(client, "/v1/sign-in/device", &json!({})).await?;
    if !(200..300).contains(&status) {
        anyhow::bail!("{}", refusal(&device));
    }
    let code = device["device_code"].as_str().context("the cluster returned no device code")?.to_owned();
    eprintln!(
        "Open {} and enter the code {}",
        device["verification_uri"].as_str().unwrap_or("the identity provider's page"),
        device["user_code"].as_str().unwrap_or_default()
    );
    let mut interval = Duration::from_secs(device["interval"].as_u64().unwrap_or(5));
    loop {
        tokio::time::sleep(interval).await;
        let (status, answer) =
            post(client, "/v1/sign-in/device/token", &json!({"device_code": code})).await?;
        if (200..300).contains(&status) {
            return Ok(answer);
        }
        match answer["error"].as_str() {
            Some("slow_down") => interval += Duration::from_secs(5),
            Some(error) if PENDING.contains(&error) => {}
            _ => anyhow::bail!("{}", refusal(&answer)),
        }
    }
}

pub async fn run(client: &ApiClient, endpoint: &str, arguments: LoginArguments) -> anyhow::Result<()> {
    let issued = if arguments.sso {
        with_provider(client).await?
    } else {
        with_password(client, arguments.username).await?
    };
    let token = issued["access_token"].as_str().context("the cluster returned no token")?.to_owned();
    let lifetime = time::Duration::seconds(issued["expires_in"].as_i64().unwrap_or(0));
    let stored = StoredToken {
        endpoint: endpoint.to_owned(),
        token,
        expires_at: OffsetDateTime::now_utc() + lifetime,
    };
    let path = store(&stored)?;
    println!("Signed in until {}; the token is kept in {}", stored.expires_at, path.display());
    Ok(())
}

pub fn log_out() -> anyhow::Result<()> {
    if let Some(path) = token_path()
        && path.exists()
    {
        std::fs::remove_file(&path)?;
        println!("Signed out; {} is removed", path.display());
        return Ok(());
    }
    println!("No token was kept");
    Ok(())
}
