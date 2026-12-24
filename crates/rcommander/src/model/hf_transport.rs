//! Authorized Hugging Face Hub transport over the application's shared EgressBroker.

use rc_core::network::ProxySettings;
use rc_huggingface::hub::{HubError, HubRequest, HubResponse, HubTransport, is_trusted_hub_host};
use rc_llm::StreamControl;
use rc_network::egress::{
    CallerScope, CallerSession, EgressBroker, EgressGrant, EgressRequest, GrantError, WebOperation,
    Zone,
};
use rc_network::http::RequestOptions;
use std::sync::Arc;
use std::time::Duration;

pub const HUB_GRANT_ID: &str = "app-huggingface-hub";

/// Register the bounded owner grant for Hugging Face Hub public metadata/reads.
/// The grant covers only the Hub origin and only Fetch/Download operations.
pub fn ensure_hub_grant(broker: &EgressBroker) -> Result<(), String> {
    let grant = EgressGrant::new(
        HUB_GRANT_ID,
        "read Hugging Face Hub catalogue and model metadata",
        &[WebOperation::Fetch, WebOperation::Download],
    )
    .origin_url("https://huggingface.co")
    .zones(&[Zone::Public])
    .requests(512)
    .response_bytes(16 * 1024 * 1024)
    .total_bytes(512 * 1024 * 1024)
    .deadline(Duration::from_secs(30));
    match broker.grant(grant) {
        Ok(()) | Err(GrantError::DuplicateId) => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

pub fn hub_session(broker: &EgressBroker) -> CallerSession {
    broker.admit(
        CallerScope::new("app:huggingface:model-library")
            .with_task("hf-model-library")
            .allowing(&[WebOperation::Fetch, WebOperation::Download]),
    )
}

/// Blocking Hub transport used on worker threads only.
pub struct BrokerHubTransport {
    broker: Arc<EgressBroker>,
    session: CallerSession,
    proxy: ProxySettings,
    control: StreamControl,
}

impl BrokerHubTransport {
    pub fn new(broker: Arc<EgressBroker>, proxy: ProxySettings) -> Self {
        Self::with_control(broker, proxy, StreamControl::default())
    }

    pub fn with_control(
        broker: Arc<EgressBroker>,
        proxy: ProxySettings,
        control: StreamControl,
    ) -> Self {
        let session = hub_session(&broker);
        Self {
            broker,
            session,
            proxy,
            control,
        }
    }
}

impl HubTransport for BrokerHubTransport {
    fn get(&mut self, request: &HubRequest) -> Result<HubResponse, HubError> {
        if !is_trusted_hub_host(&request.url) {
            return Err(HubError::Transport(
                "destination is not the Hugging Face Hub".into(),
            ));
        }
        let egress_request = EgressRequest::parse(WebOperation::Fetch, &request.url)
            .map_err(|error| HubError::Transport(error.to_string()))?
            .with_timeout(Duration::from_secs(25))
            .with_response_limit(16 * 1024 * 1024)
            .with_purpose("read Hugging Face Hub metadata");
        let authorized = self
            .broker
            .authorize(&self.session, egress_request)
            .map_err(|denial| HubError::Transport(denial.to_string()))?;
        let mut options = RequestOptions::new()
            .accept("*/*")
            .map_err(|error| HubError::Transport(error.to_string()))?;
        for (name, value) in &request.headers {
            options = options
                .header(name, value)
                .map_err(|error| HubError::Transport(error.to_string()))?;
        }
        let response = authorized
            .get_request(self.proxy.clone(), None, &self.control, &options)
            .map_err(|error| HubError::Transport(error.to_string()))?
            .complete_limited(16 * 1024 * 1024)
            .map_err(|error| HubError::Transport(error.to_string()))?;
        Ok(HubResponse {
            status: response.status,
            headers: response
                .headers
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            body: response.body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::policy::Policy;
    use rc_network::dns::SystemResolver;
    use rc_network::egress::EgressBroker;

    fn broker() -> Arc<EgressBroker> {
        Arc::new(EgressBroker::new(
            Arc::new(Policy::restrictive()),
            Arc::new(SystemResolver),
        ))
    }

    #[test]
    fn hub_grant_is_bounded_to_hub_origin_and_idempotent() {
        let broker = broker();
        ensure_hub_grant(&broker).unwrap();
        ensure_hub_grant(&broker).unwrap();
        let grants = broker.grants();
        assert_eq!(grants.len(), 1);
        assert_eq!(grants[0].id, HUB_GRANT_ID);
        let debug = format!("{grants:?}");
        assert!(debug.contains("huggingface.co"));
    }

    #[test]
    fn broker_transport_refuses_unapproved_destinations_without_any_network_call() {
        let broker = broker();
        ensure_hub_grant(&broker).unwrap();
        let mut transport = BrokerHubTransport::new(broker, ProxySettings::Direct);
        let request = HubRequest {
            method: "GET",
            url: "https://evil.example/model".into(),
            headers: vec![],
        };
        let error = transport.get(&request).unwrap_err();
        assert!(matches!(error, HubError::Transport(_)));
        // A non-granted Hub path (different origin port) is denied by the broker.
        let outside = HubRequest {
            method: "GET",
            url: "https://huggingface.co:8443/api/models".into(),
            headers: vec![],
        };
        assert!(transport.get(&outside).is_err());
    }
}
