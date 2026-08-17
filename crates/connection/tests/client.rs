//! `ClientBase::refresh_auth_header` behavior across venues.

use anyhow::Result;
use connection::{AuthHeader, ClientBase, ClientConfig};
use heartbeat::Beating;
use libs::protocol::ExchangeName;
use msg::{MsgParserTrait, SystemControl};
use rsa::pkcs8::{EncodePrivateKey, LineEnding};
use rsa::rand_core::OsRng;
use rsa::RsaPrivateKey;
use stream_engine::StreamMessage;
use tokio::sync::mpsc;

/// Minimal parser — these tests only exercise `refresh_auth_header`,
/// which never parses a message.
struct TestParser;

impl MsgParserTrait for TestParser {
    type Msg = StreamMessage;

    fn parse_message(&self, _text: &str) -> Result<Vec<StreamMessage>> {
        Ok(Vec::new())
    }
}

impl Beating for TestParser {}

fn test_private_key_pem() -> String {
    RsaPrivateKey::new(&mut OsRng, 1024)
        .unwrap()
        .to_pkcs8_pem(LineEnding::LF)
        .unwrap()
        .to_string()
}

fn header_value<'a>(headers: &'a AuthHeader, name: &str) -> &'a str {
    headers
        .iter()
        .find_map(|(header_name, value)| (header_name == name).then_some(value.as_str()))
        .unwrap()
}

#[test]
fn refreshes_kalshi_auth_header_before_connect() {
    let config = ClientConfig::new(ExchangeName::Kalshi).set_credentials(
        "test-key-id".to_string(),
        test_private_key_pem(),
        None,
    );
    let (message_tx, _message_rx) = mpsc::unbounded_channel::<StreamMessage>();
    let stale_header = vec![
        ("KALSHI-ACCESS-KEY".to_string(), "test-key-id".to_string()),
        ("KALSHI-ACCESS-TIMESTAMP".to_string(), "1".to_string()),
        (
            "KALSHI-ACCESS-SIGNATURE".to_string(),
            "stale-signature".to_string(),
        ),
    ];
    let mut client = ClientBase::new(
        config,
        message_tx,
        SystemControl::new(),
        TestParser,
        ExchangeName::Kalshi,
        Some(stale_header),
    );

    client.refresh_auth_header().unwrap();

    let headers = client.auth_header().unwrap();
    assert_eq!(header_value(headers, "KALSHI-ACCESS-KEY"), "test-key-id");
    assert_ne!(header_value(headers, "KALSHI-ACCESS-TIMESTAMP"), "1");
    assert_ne!(
        header_value(headers, "KALSHI-ACCESS-SIGNATURE"),
        "stale-signature"
    );
}

#[test]
fn leaves_non_kalshi_static_auth_header_unchanged() {
    let config = ClientConfig::new(ExchangeName::Coinbase);
    let (message_tx, _message_rx) = mpsc::unbounded_channel::<StreamMessage>();
    let static_header = vec![("X-TEST".to_string(), "static".to_string())];
    let mut client = ClientBase::new(
        config,
        message_tx,
        SystemControl::new(),
        TestParser,
        ExchangeName::Coinbase,
        Some(static_header.clone()),
    );

    client.refresh_auth_header().unwrap();

    assert_eq!(client.auth_header(), Some(&static_header));
}

#[test]
fn leaves_unauthenticated_kalshi_client_unauthenticated() {
    let config = ClientConfig::new(ExchangeName::Kalshi);
    let (message_tx, _message_rx) = mpsc::unbounded_channel::<StreamMessage>();
    let mut client = ClientBase::new(
        config,
        message_tx,
        SystemControl::new(),
        TestParser,
        ExchangeName::Kalshi,
        None,
    );

    client.refresh_auth_header().unwrap();

    assert!(client.auth_header().is_none());
}
