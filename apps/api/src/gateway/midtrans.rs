//! Midtrans Snap.
//!
//! Snap is the hosted checkout: we open an invoice through the Snap API and
//! send the payer to the page Midtrans hosts, which offers every channel the
//! account has switched on. No card data reaches this server, which matters
//! because the web app is a static export and the shell is a WebView.
//!
//!   POST https://app.sandbox.midtrans.com/snap/v1/transactions
//!   Authorization: Basic base64(server_key + ":")
//!
//! A notification is verified against `signature_key`, which Midtrans computes
//! as `sha512(order_id + status_code + gross_amount + server_key)`. The
//! `gross_amount` is the exact string from the body, not a number we format
//! ourselves — a reformatted amount produces a different signature.

use std::time::Duration;

use base64::Engine;
use rust_decimal::prelude::ToPrimitive;
use serde_json::{json, Value};
use sha2::{Digest, Sha512};

use super::{Gateway, GatewayError, Invoice, InvoiceRequest};

/// A provider that hangs must not hang the checkout that triggered it.
const TIMEOUT: Duration = Duration::from_secs(10);

const SANDBOX_ORIGIN: &str = "https://app.sandbox.midtrans.com";
const PRODUCTION_ORIGIN: &str = "https://app.midtrans.com";

/// The channels offered on the Snap page. Kept to the long-standing names; the
/// dashboard's own channel switches still apply.
const ENABLED_PAYMENTS: [&str; 12] = [
    "gopay",
    "dana",
    "ovo",
    "shopeepay",
    "bca_va",
    "bni_va",
    "bri_va",
    "permata_va",
    "mandiri_va",
    "qris",
    "alfamart",
    "indomaret",
];

pub struct Midtrans {
    client: reqwest::Client,
    server_key: String,
    sandbox: bool,
}

impl Midtrans {
    pub fn new(server_key: String, sandbox: bool) -> Self {
        Self {
            client: reqwest::Client::builder()
                .timeout(TIMEOUT)
                .build()
                .expect("http client"),
            server_key,
            sandbox,
        }
    }

    fn origin(&self) -> &'static str {
        if self.sandbox {
            SANDBOX_ORIGIN
        } else {
            PRODUCTION_ORIGIN
        }
    }

    /// `Basic base64(server_key + ":")`, the scheme Midtrans uses for both the
    /// Snap API and the status endpoint.
    fn authorization(&self) -> String {
        let encoded =
            base64::engine::general_purpose::STANDARD.encode(format!("{}:", self.server_key));

        format!("Basic {encoded}")
    }

    fn item_name(plan: &str, months: i32) -> String {
        // The plan slugs are ASCII, but the capitalisation goes through
        // `len_utf8` so a future non-ASCII slug cannot panic here.
        let label = match plan.chars().next() {
            Some(first) => {
                let rest = &plan[first.len_utf8()..];
                first.to_uppercase().collect::<String>() + rest
            }
            None => String::new(),
        };

        format!("Nata {label} ({months} month)")
    }
}

#[async_trait::async_trait]
impl Gateway for Midtrans {
    fn id(&self) -> &'static str {
        "midtrans"
    }

    fn name(&self) -> &'static str {
        "midtrans"
    }

    fn verification_secret(&self) -> Option<&str> {
        Some(&self.server_key)
    }

    async fn invoice(&self, request: InvoiceRequest<'_>) -> Result<Invoice, GatewayError> {
        let gross = request
            .amount
            .round()
            .to_i64()
            .ok_or_else(|| GatewayError::permanent("amount does not fit a Rupiah value"))?;

        if gross <= 0 {
            return Err(GatewayError::permanent("amount must be positive"));
        }

        // QRIS caps a single transaction at 10,000,000. A longer period on a
        // higher plan can pass it, and the invoice would be refused at the
        // moment of payment rather than here, which is the worst time to learn.
        if gross > QRIS_LIMIT {
            return Err(GatewayError::permanent(
                "amount is above the QRIS per-transaction limit",
            ));
        }

        let name = Self::item_name(request.plan, request.months);

        // A phone-only account has no email, and Midtrans accepts the invoice
        // without one for the channels that do not send a receipt.
        let mut customer = json!({ "first_name": request.tenant });
        if let Some(email) = request.email.filter(|email| !email.is_empty()) {
            customer["email"] = json!(email);
        }

        let body = json!({
            "transaction_details": {
                "order_id": request.payment_id,
                "gross_amount": gross,
            },
            "item_details": [{
                "id": request.plan,
                "price": gross,
                "quantity": 1,
                "name": name,
            }],
            "customer_details": customer,
            "enabled_payments": ENABLED_PAYMENTS,
            "callbacks": { "finish": request.return_url },
            "expiry": { "duration": 24, "unit": "hour" },
        });

        let response = self
            .client
            .post(format!("{}/snap/v1/transactions", self.origin()))
            .header("authorization", self.authorization())
            .header("accept", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(super::transport)?;

        let status = response.status();
        let payload: Value = response.json().await.unwrap_or(Value::Null);

        if !status.is_success() {
            let message = payload
                .get("validation_messages")
                .and_then(Value::as_array)
                .and_then(|messages| messages.first())
                .and_then(Value::as_str)
                .or_else(|| payload.get("status_message").and_then(Value::as_str))
                .unwrap_or("midtrans refused the invoice");

            let error = GatewayError {
                // A 5xx or a rate limit is worth retrying; a 4xx means the
                // request is wrong and repeating it cannot help.
                retryable: status.is_server_error() || status.as_u16() == 429,
                message: format!("{status}: {message}"),
            };

            return Err(error);
        }

        let redirect_url = payload
            .get("redirect_url")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::permanent("midtrans returned no redirect_url"))?;

        // The Snap API documents `token` and `redirect_url`; `transaction_id`
        // appears on some responses. Our order id is the fallback, and it is
        // already unique, so a missing field is not a failure.
        let transaction_id = payload
            .get("transaction_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| request.payment_id.to_string());

        Ok(Invoice {
            transaction_id,
            redirect_url: redirect_url.to_string(),
        })
    }
}

/// QRIS per-transaction ceiling, in Rupiah.
pub const QRIS_LIMIT: i64 = 10_000_000;

/// The signature Midtrans puts on a notification.
///
/// `sha512(order_id + status_code + gross_amount + server_key)`, compared as
/// hex. `gross_amount` must be the raw string from the body.
pub fn sign(server_key: &str, order_id: &str, status_code: &str, gross_amount: &str) -> String {
    let mut hasher = Sha512::new();
    hasher.update(order_id.as_bytes());
    hasher.update(status_code.as_bytes());
    hasher.update(gross_amount.as_bytes());
    hasher.update(server_key.as_bytes());

    hex::encode(hasher.finalize())
}

/// Whether a notification really came from Midtrans.
pub fn signature_matches(
    server_key: &str,
    order_id: &str,
    status_code: &str,
    gross_amount: &str,
    signature_key: &str,
) -> bool {
    let expected = sign(server_key, order_id, status_code, gross_amount);

    // A constant-time compare, so the check cannot be timing-probed. The
    // signature is public by the time it arrives, so this is defence in depth
    // rather than a secret, but it costs nothing.
    if expected.len() != signature_key.len() {
        return false;
    }

    expected
        .bytes()
        .zip(signature_key.bytes())
        .fold(0u8, |acc, (left, right)| acc | (left ^ right))
        == 0
}

/// The notification statuses that mean money is available.
pub fn is_settled(transaction_status: &str, fraud_status: Option<&str>) -> bool {
    if fraud_status == Some("deny") {
        return false;
    }

    matches!(transaction_status, "settlement" | "capture")
}

/// The notification statuses that mean the invoice will never be paid.
pub fn is_closed(transaction_status: &str) -> bool {
    matches!(transaction_status, "deny" | "cancel" | "expire" | "failure")
}

/// A parsed notification. The signature fields are kept as strings because
/// the signature is computed over the exact text Midtrans sent.
#[derive(Debug, PartialEq)]
pub struct Notification {
    pub order_id: String,
    pub transaction_status: String,
    pub fraud_status: Option<String>,
    pub status_code: String,
    pub gross_amount: String,
    pub signature_key: String,
}

impl Notification {
    /// Reads the fields a settlement decision needs. `order_id` and
    /// `signature_key` are required; a notification without either is not
    /// actionable.
    pub fn parse(body: &Value) -> Option<Self> {
        Some(Self {
            order_id: required_str(body, "order_id")?,
            transaction_status: required_str(body, "transaction_status")?,
            fraud_status: body
                .get("fraud_status")
                .and_then(Value::as_str)
                .map(str::to_string),
            status_code: required_str(body, "status_code")?,
            gross_amount: required_str(body, "gross_amount")?,
            signature_key: required_str(body, "signature_key")?,
        })
    }
}

fn required_str(body: &Value, key: &str) -> Option<String> {
    body.get(key).and_then(Value::as_str).map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "SB-Mid-server-test-key";

    #[test]
    fn a_notification_signed_by_the_server_key_is_accepted() {
        let signature = sign(
            KEY,
            "6f0d1c2e-1111-4222-8333-444455556666",
            "201",
            "79000.00",
        );

        assert!(signature_matches(
            KEY,
            "6f0d1c2e-1111-4222-8333-444455556666",
            "201",
            "79000.00",
            &signature,
        ));
    }

    #[test]
    fn any_changed_field_breaks_the_signature() {
        let signature = sign(KEY, "order-1", "201", "79000.00");

        // The amount is the field most likely to be reformatted, so it is
        // pinned separately: "79000" and "79000.00" are the same money and
        // different signatures.
        assert!(!signature_matches(
            KEY, "order-1", "201", "79000", &signature
        ));
        assert!(!signature_matches(
            KEY, "order-1", "200", "79000.00", &signature
        ));
        assert!(!signature_matches(
            KEY, "order-2", "201", "79000.00", &signature
        ));
        assert!(!signature_matches(
            "other-key",
            "order-1",
            "201",
            "79000.00",
            &signature
        ));
    }

    #[test]
    fn a_forged_signature_is_rejected() {
        assert!(!signature_matches(
            KEY,
            "order-1",
            "201",
            "79000.00",
            "not-a-signature"
        ));
    }

    #[test]
    fn settlement_and_capture_mean_money_is_available() {
        assert!(is_settled("settlement", None));
        assert!(is_settled("capture", Some("accept")));
        assert!(is_settled("capture", Some("challenge")));
    }

    #[test]
    fn a_denied_challenge_does_not_settle() {
        assert!(!is_settled("capture", Some("deny")));
        assert!(!is_settled("settlement", Some("deny")));
    }

    #[test]
    fn pending_and_refund_are_not_settled() {
        assert!(!is_settled("pending", None));
        assert!(!is_settled("refund", None));
        assert!(!is_settled("authorize", None));
    }

    #[test]
    fn only_the_closed_statuses_are_closed() {
        for status in ["deny", "cancel", "expire", "failure"] {
            assert!(is_closed(status), "{status} should be closed");
        }

        for status in ["pending", "settlement", "capture", "authorize", "refund"] {
            assert!(!is_closed(status), "{status} should stay pending");
        }
    }

    #[test]
    fn a_notification_needs_its_signature_fields() {
        let complete = json!({
            "order_id": "order-1",
            "transaction_status": "settlement",
            "fraud_status": "accept",
            "status_code": "201",
            "gross_amount": "79000.00",
            "signature_key": "abc",
        });

        let parsed = Notification::parse(&complete).expect("parsed");
        assert_eq!(parsed.order_id, "order-1");
        assert_eq!(parsed.transaction_status, "settlement");
        assert_eq!(parsed.fraud_status.as_deref(), Some("accept"));
        assert_eq!(parsed.status_code, "201");
        assert_eq!(parsed.gross_amount, "79000.00");
        assert_eq!(parsed.signature_key, "abc");

        for missing in [
            "order_id",
            "transaction_status",
            "status_code",
            "gross_amount",
            "signature_key",
        ] {
            let mut body = complete.clone();
            body.as_object_mut().expect("object").remove(missing);
            assert!(
                Notification::parse(&body).is_none(),
                "{missing} is required"
            );
        }
    }

    #[test]
    fn fraud_status_is_optional() {
        let body = json!({
            "order_id": "order-1",
            "transaction_status": "settlement",
            "status_code": "201",
            "gross_amount": "79000.00",
            "signature_key": "abc",
        });

        let parsed = Notification::parse(&body).expect("parsed");
        assert_eq!(parsed.fraud_status, None);
    }

    #[test]
    fn the_item_name_says_the_plan_and_the_period() {
        assert_eq!(Midtrans::item_name("starter", 1), "Nata Starter (1 month)");
        assert_eq!(
            Midtrans::item_name("business", 12),
            "Nata Business (12 month)"
        );
    }

    #[test]
    fn the_sandbox_origin_is_the_default_choice() {
        let sandbox = Midtrans::new(KEY.to_string(), true);
        let production = Midtrans::new(KEY.to_string(), false);

        assert_eq!(sandbox.origin(), SANDBOX_ORIGIN);
        assert_eq!(production.origin(), PRODUCTION_ORIGIN);
        assert_eq!(
            sandbox.authorization(),
            format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(format!("{KEY}:"))
            )
        );
    }
}
