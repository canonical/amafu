use serde::{Deserialize, Serialize};

pub const EXCHANGE_PATH: &str = "/v1/join/exchange";
pub const FINISH_PATH: &str = "/v1/join/finish";
pub const DISCOVERY_PORT: u16 = 7449;
pub const DISCOVERY_QUESTION: &[u8] = b"amafu-join/1: where is the cluster?";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExchangeRequest {
    pub invitation: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExchangeResponse {
    pub session: String,
    pub message: String,
    pub confirmation: String,
    pub details: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvitationDetails {
    pub cluster: String,
    pub roles: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
    pub proposed_name: String,
    pub minutes_left: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinishRequest {
    pub session: String,
    pub confirmation: String,
    pub request: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinishResponse {
    pub configuration: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveryAnswer {
    pub cluster: String,
    pub api: String,
}
