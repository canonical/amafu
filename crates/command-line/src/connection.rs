use std::path::PathBuf;
use std::sync::Arc;

use amafu_api::{ApiClient, FailoverTransport, HttpTransport, Transport};
use amafu_domain::ProjectName;
use anyhow::Context;
use clap::Args;

#[derive(Args)]
pub struct ConnectionArguments {
    #[arg(
        long,
        global = true,
        env = "AMAFU_ENDPOINT",
        default_value = "https://127.0.0.1:7443",
        help = "One or more core members, separated by commas; reads move to the next when one is unreachable"
    )]
    endpoint: String,
    #[arg(long, global = true, env = "AMAFU_TOKEN", hide_env_values = true)]
    token: Option<String>,
    #[arg(long, global = true, env = "AMAFU_CERTIFICATE_AUTHORITY")]
    certificate_authority: Option<PathBuf>,
    #[arg(long, global = true, env = "AMAFU_PROJECT")]
    project: Option<ProjectName>,
}

impl ConnectionArguments {
    #[must_use]
    pub fn certificate_authority(&self) -> Option<&PathBuf> {
        self.certificate_authority.as_ref()
    }

    #[must_use]
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn anonymous_client(&self) -> anyhow::Result<ApiClient> {
        self.client_with(None)
    }

    pub fn client(&self) -> anyhow::Result<ApiClient> {
        let token = self.token.clone().or_else(|| crate::login::stored_token(&self.endpoint));
        self.client_with(token)
    }

    fn client_with(&self, token: Option<String>) -> anyhow::Result<ApiClient> {
        let certificate_authority = self
            .certificate_authority
            .as_ref()
            .map(|path| std::fs::read(path).with_context(|| format!("reading {}", path.display())))
            .transpose()?;
        let transports = self
            .endpoint
            .split(',')
            .map(str::trim)
            .filter(|endpoint| !endpoint.is_empty())
            .map(|endpoint| {
                HttpTransport::new(endpoint, certificate_authority.as_deref())
                    .map(|transport| Arc::new(transport) as Arc<dyn Transport>)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let client = ApiClient::new(Arc::new(FailoverTransport::new(transports)), token);
        Ok(match &self.project {
            Some(project) => client.in_project(project.clone()),
            None => client,
        })
    }
}
