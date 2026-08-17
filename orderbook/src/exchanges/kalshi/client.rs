use crate::connection::{ClientConfig, ClientTrait, client::ClientBase};
use crate::exchanges::ExchangeName;
use crate::exchanges::kalshi::auth::ws_upgrade_headers;
use crate::exchanges::kalshi::types::KalshiCfBenchmarksMessage;
use crate::exchanges::kalshi::{KalshiCfBenchmarksMessageParser, KalshiMessageParser};
use crate::types::stream::StreamMessage;
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use stream_engine::SystemControl;
use tokio::sync::mpsc::UnboundedSender;
use tracing::warn;

/// WebSocket connection to Kalshi's orderbook feed.
///
/// **Authentication**: Kalshi requires RSA-PSS signed HTTP headers on the WebSocket
/// upgrade request. When `with_auth=true`, credentials must be supplied via
/// `ClientConfig::set_api_credentials(key_id, pem, None)`:
/// - `api_key`    — API key UUID (sent as `KALSHI-ACCESS-KEY` header)
/// - `api_secret` — RSA private key PEM (PKCS#8) used to sign each request
///
/// Get a key pair at: https://kalshi.com/account/profile/api-keys
pub struct KalshiClient {
    inner: ClientBase<KalshiMessageParser, StreamMessage>,
}

impl KalshiClient {
    /// Build a Kalshi connection.
    ///
    /// `with_auth` controls whether to sign upgrade requests with the configured
    /// credentials. Set `false` only for public feeds that don't require auth.
    pub fn new(
        config: ClientConfig,
        message_tx: UnboundedSender<StreamMessage>,
        system_control: SystemControl,
        with_auth: bool,
    ) -> Self {
        let auth_header = if with_auth {
            match (&config.api_key, &config.api_secret) {
                (Some(kid), Some(pem)) => match ws_upgrade_headers(kid.clone(), pem) {
                    Ok(headers) => Some(headers),
                    Err(e) => {
                        warn!("Kalshi: failed to build signer: {e}");
                        None
                    }
                },
                _ => {
                    warn!("Kalshi: auth requested but no credentials supplied — will likely 401");
                    None
                }
            }
        } else {
            None
        };

        let inner = ClientBase::new(
            config,
            message_tx,
            system_control,
            KalshiMessageParser::new(),
            ExchangeName::Kalshi,
            auth_header,
        );

        Self { inner }
    }
}

#[async_trait]
impl ClientTrait for KalshiClient {
    async fn run(&mut self) -> Result<()> {
        self.inner.run().await
    }
}

/// Authenticated WebSocket client for Kalshi's CF Benchmarks value feed.
///
/// Unlike [`KalshiClient`], this client emits benchmark-specific typed
/// messages directly to an mpsc channel and does not pass through
/// `StreamEngine`.
pub struct KalshiCfBenchmarksClient {
    inner: ClientBase<KalshiCfBenchmarksMessageParser, KalshiCfBenchmarksMessage>,
}

impl KalshiCfBenchmarksClient {
    /// Build a CF Benchmarks connection, failing immediately when credentials
    /// are missing or the RSA private key cannot be parsed.
    pub fn new(
        config: ClientConfig,
        message_tx: UnboundedSender<KalshiCfBenchmarksMessage>,
        system_control: SystemControl,
    ) -> Result<Self> {
        let api_key = config
            .api_key
            .as_ref()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| anyhow!("Kalshi CF Benchmarks: API key is required"))?;
        let secret_pem = config
            .api_secret
            .as_ref()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| anyhow!("Kalshi CF Benchmarks: RSA private key is required"))?;
        let auth_header = ws_upgrade_headers(api_key.clone(), secret_pem.as_str())?;

        let inner = ClientBase::new(
            config,
            message_tx,
            system_control,
            KalshiCfBenchmarksMessageParser::new(),
            ExchangeName::Kalshi,
            Some(auth_header),
        );

        Ok(Self { inner })
    }
}

#[async_trait]
impl ClientTrait for KalshiCfBenchmarksClient {
    async fn run(&mut self) -> Result<()> {
        self.inner.run().await
    }
}
