//! Payment gateways.
//!
//! One trait, one implementation per provider, selected by configuration — the
//! same seam `notify` uses for messages, so a provider swap stays a config
//! change rather than a code change.
//!
//! D4 kept billing manual but shaped it so a gateway could be added without
//! touching the subscription write: `billing::activate` stays the only writer,
//! and a gateway only ever produces an invoice and a confirmation.

pub mod midtrans;

use std::sync::Arc;

use rust_decimal::Decimal;
use uuid::Uuid;

use crate::config::GatewayConfig;

/// A gateway refusal.
#[derive(Debug)]
pub struct GatewayError {
    /// Worth another attempt: network trouble, a 5xx, or a rate limit. A later
    /// provider can be tried, or the same one retried.
    pub retryable: bool,
    pub message: String,
}

impl GatewayError {
    pub fn retryable(message: impl Into<String>) -> Self {
        Self {
            retryable: true,
            message: message.into(),
        }
    }

    pub fn permanent(message: impl Into<String>) -> Self {
        Self {
            retryable: false,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for GatewayError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.message)
    }
}

/// What a provider needs to open an invoice.
pub struct InvoiceRequest<'a> {
    /// Our payment uuid, sent as the gateway's order id. Reusing it makes a
    /// retry idempotent: the gateway returns the invoice it already made.
    pub payment_id: Uuid,
    pub amount: Decimal,
    pub plan: &'a str,
    pub months: i32,
    pub tenant: &'a str,
    /// Receipt email. `None` for a phone-only account; the Snap page still
    /// renders for the channels that do not need one.
    pub email: Option<&'a str>,
    /// Where the payer returns after the hosted page.
    pub return_url: String,
}

/// Where the payer goes, and the gateway's own id for the invoice.
pub struct Invoice {
    pub transaction_id: String,
    pub redirect_url: String,
}

#[async_trait::async_trait]
pub trait Gateway: Send + Sync {
    /// Stable name stored on the payment row: `midtrans`, and later `xendit`.
    fn id(&self) -> &'static str;

    /// Human name for logs.
    fn name(&self) -> &'static str;

    /// The credential a notification from this provider is verified with.
    /// `None` for a provider whose notifications are not signed.
    fn verification_secret(&self) -> Option<&str> {
        None
    }

    /// Opens an invoice. A failure here moves no money, so the caller may fall
    /// back to another provider.
    async fn invoice(&self, request: InvoiceRequest<'_>) -> Result<Invoice, GatewayError>;
}

/// The providers that are configured, built once at startup.
///
/// A provider that is not configured is absent rather than present-and-broken,
/// so a deployment with no gateway still boots and the manual path still works.
#[derive(Clone, Default)]
pub struct Gateways {
    midtrans: Option<Arc<dyn Gateway>>,
}

impl Gateways {
    /// Nothing configured. The manual path is the whole of billing.
    pub fn disabled() -> Self {
        Self::default()
    }

    pub fn from_config(config: &GatewayConfig) -> Self {
        let midtrans = config.midtrans.as_ref().map(|provider| {
            Arc::new(midtrans::Midtrans::new(
                provider.server_key.clone(),
                provider.sandbox,
            )) as Arc<dyn Gateway>
        });

        if let Some(provider) = midtrans.as_ref() {
            tracing::info!(
                provider = provider.name(),
                sandbox = config
                    .midtrans
                    .as_ref()
                    .is_some_and(|provider| provider.sandbox),
                "payment gateway enabled"
            );
        } else {
            tracing::info!("no payment gateway configured: billing stays manual");
        }

        Self { midtrans }
    }

    /// The provider a new invoice should use.
    pub fn primary(&self) -> Option<&Arc<dyn Gateway>> {
        self.midtrans.as_ref()
    }

    /// The credential a Midtrans notification is verified with, if Midtrans is
    /// configured. Only the key holder can produce a matching `signature_key`,
    /// so this is the whole of the webhook's authentication.
    pub fn midtrans_server_key(&self) -> Option<&str> {
        self.midtrans
            .as_ref()
            .and_then(|gateway| gateway.verification_secret())
    }
}

/// A request that never got a response. A timeout or a connection failure is
/// worth retrying; anything else is a client problem.
pub(crate) fn transport(error: reqwest::Error) -> GatewayError {
    if error.is_timeout() || error.is_connect() {
        GatewayError::retryable(error.to_string())
    } else {
        GatewayError::permanent(error.to_string())
    }
}
