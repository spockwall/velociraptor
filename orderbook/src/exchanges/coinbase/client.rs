use crate::exchanges::coinbase::CoinbaseMessageParser;
use crate::types::stream::StreamMessage;
use anyhow::Result;
use async_trait::async_trait;
use connection::{ClientConfig, ClientExecutable, client::ClientBase};
use libs::protocol::ExchangeName;
use msg::SystemControl;
use tokio::sync::mpsc::UnboundedSender;

pub struct CoinbaseClient {
    inner: ClientBase<CoinbaseMessageParser>,
}

impl CoinbaseClient {
    pub fn new(
        config: ClientConfig,
        message_tx: UnboundedSender<StreamMessage>,
        system_control: SystemControl,
    ) -> Self {
        let inner = ClientBase::new(
            config,
            message_tx,
            system_control,
            CoinbaseMessageParser::new(),
            ExchangeName::Coinbase,
            None,
        );
        Self { inner }
    }
}

#[async_trait]
impl ClientExecutable for CoinbaseClient {
    async fn run(&mut self) -> Result<()> {
        self.inner.run().await
    }
}
