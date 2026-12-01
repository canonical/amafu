use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use amafu_interfaces::Store;

use crate::accounts::{ProviderHealth, settings};
use crate::https::https_client;

pub const CHECK_INTERVAL: Duration = Duration::from_secs(15);
pub const DOWN_AFTER: Duration = Duration::from_secs(60);
pub const UP_AFTER: Duration = Duration::from_secs(60);
const CHECK_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Default)]
pub struct ProviderState {
    failing_since: Option<Instant>,
    answering_since: Option<Instant>,
    is_down: bool,
}

impl ProviderState {
    pub fn observe(&mut self, answered: bool, now: Instant) {
        if answered {
            self.failing_since = None;
            let since = *self.answering_since.get_or_insert(now);
            if self.is_down && now.duration_since(since) >= UP_AFTER {
                self.is_down = false;
            }
        } else {
            self.answering_since = None;
            let since = *self.failing_since.get_or_insert(now);
            if now.duration_since(since) >= DOWN_AFTER {
                self.is_down = true;
            }
        }
    }

    pub fn forget(&mut self) {
        *self = Self::default();
    }

    #[must_use]
    pub fn is_down(&self) -> bool {
        self.is_down
    }
}

#[derive(Default)]
pub struct ProviderMonitor {
    state: Mutex<ProviderState>,
    is_down: AtomicBool,
}

impl ProviderHealth for ProviderMonitor {
    fn is_unreachable(&self) -> bool {
        self.is_down.load(Ordering::Relaxed)
    }
}

async fn answers(client: &reqwest::Client, issuer: &str) -> bool {
    let url = format!("{}/.well-known/openid-configuration", issuer.trim_end_matches('/'));
    client.get(url).send().await.is_ok_and(|response| response.status().is_success())
}

impl ProviderMonitor {
    fn record(&self, observed: Option<bool>) {
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let was_down = state.is_down();
        match observed {
            Some(answered) => state.observe(answered, Instant::now()),
            None => state.forget(),
        }
        if state.is_down() != was_down {
            tracing::warn!(is_down = state.is_down(), "the identity provider's reachability changed");
        }
        self.is_down.store(state.is_down(), Ordering::Relaxed);
    }

    #[must_use]
    pub fn start(store: Arc<dyn Store>) -> Arc<Self> {
        let monitor = Arc::new(Self::default());
        let (Ok(runtime), Some(client)) =
            (tokio::runtime::Handle::try_current(), https_client(CHECK_TIMEOUT))
        else {
            return monitor;
        };
        let watched = Arc::clone(&monitor);
        runtime.spawn(async move {
            let mut interval = tokio::time::interval(CHECK_INTERVAL);
            loop {
                interval.tick().await;
                let issuer = settings(store.as_ref())
                    .await
                    .ok()
                    .and_then(|settings| settings.oidc)
                    .map(|oidc| oidc.issuer);
                let observed = match issuer {
                    Some(issuer) => Some(answers(&client, &issuer).await),
                    None => None,
                };
                watched.record(observed);
            }
        });
        monitor
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_minute_of_failures_marks_the_provider_down_and_a_minute_of_answers_brings_it_back() {
        let start = Instant::now();
        let mut state = ProviderState::default();
        state.observe(false, start);
        state.observe(false, start + Duration::from_secs(45));
        assert!(!state.is_down());
        state.observe(false, start + Duration::from_secs(60));
        assert!(state.is_down());
        state.observe(true, start + Duration::from_secs(75));
        state.observe(true, start + Duration::from_secs(120));
        assert!(state.is_down());
        state.observe(true, start + Duration::from_secs(135));
        assert!(!state.is_down());
        state.observe(false, start + Duration::from_secs(150));
        state.observe(true, start + Duration::from_secs(165));
        state.observe(false, start + Duration::from_secs(180));
        assert!(!state.is_down());
    }
}
