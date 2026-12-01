//! Process configuration, read once at startup.

use crate::notify::Channel;

pub const DEV_JWT_SECRET: &str = "dev-only-change-me";

pub struct Config {
    pub port: u16,
    pub database_url: Option<String>,
    /// Current JWT signing secret.
    pub jwt_secret: String,
    /// Previous signing secret, still accepted for one token TTL after a
    /// rotation. `None` once every token issued under it has expired.
    pub jwt_secret_prev: Option<String>,
    /// Pepper for OTP codes and invitation tokens. Falls back to `jwt_secret`
    /// when unset, which is safe but means rotating the signing secret also
    /// invalidates pending codes and invitations.
    pub hash_pepper: String,
    pub otp_ttl_seconds: i64,
    pub jwt_ttl_seconds: i64,
    /// Fixed OTP for local sign-in. Honored by debug builds only.
    pub dev_otp_code: Option<String>,
    /// Public base URL, used for links inside messages.
    pub app_url: String,
    pub otp: OtpConfig,
    /// Where a failed backup drill reports. Operator-facing rather than a tenant
    /// contact: it is the one notification the product sends with no tenant
    /// behind it, and the only reason a machine pages a human.
    pub ops_alert: Option<OpsAlert>,
    /// Payment gateways. Empty means billing stays manual.
    pub gateway: GatewayConfig,
}

/// Payment providers. A provider is present only when its key is set, so a
/// deployment without a gateway boots and the manual path still works.
#[derive(Default)]
pub struct GatewayConfig {
    pub midtrans: Option<Midtrans>,
}

pub struct Midtrans {
    pub server_key: String,
    /// Sandbox until the deployment says otherwise. A production key pointed at
    /// the sandbox fails loudly, which is the safer default than a sandbox key
    /// pointed at production.
    pub sandbox: bool,
}

/// One operator contact on a channel the product already speaks.
#[derive(Debug, PartialEq)]
pub struct OpsAlert {
    pub channel: Channel,
    pub to: String,
}

/// Delivery providers, all optional. Nothing here is required to boot: with no
/// provider configured, debug builds log the code and release builds refuse.
#[derive(Default)]
pub struct OtpConfig {
    pub email: Option<EmailProvider>,
    pub whatsapp: Option<WhatsAppProvider>,
}

pub struct EmailProvider {
    pub api_key: String,
    pub from_email: String,
    pub from_name: String,
}

pub struct WhatsAppProvider {
    pub token: String,
}

fn env_string(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

impl Config {
    pub fn from_env() -> Self {
        let port = std::env::var("PORT")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(3001);

        let database_url = std::env::var("DATABASE_URL")
            .ok()
            .filter(|value| !value.is_empty());

        let jwt_secret = std::env::var("JWT_SECRET")
            .ok()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| DEV_JWT_SECRET.to_string());

        let jwt_secret_prev = env_string("JWT_SECRET_PREV");

        let hash_pepper = env_string("HASH_PEPPER").unwrap_or_else(|| jwt_secret.clone());

        let otp_ttl_seconds = std::env::var("OTP_TTL_SECONDS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(300);

        let jwt_ttl_seconds = std::env::var("JWT_TTL_SECONDS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(86_400);

        let app_url = std::env::var("APP_URL")
            .ok()
            .map(|value| value.trim().trim_end_matches('/').to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "https://nata.arifinoid.web.id".to_string());

        let dev_otp_code = std::env::var("DEV_OTP_CODE")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| {
                let valid =
                    value.len() == 6 && value.chars().all(|character| character.is_ascii_digit());
                if !valid {
                    tracing::warn!("DEV_OTP_CODE must be exactly 6 digits, ignoring it");
                }
                valid
            });

        Self {
            port,
            database_url,
            jwt_secret,
            jwt_secret_prev,
            hash_pepper,
            otp_ttl_seconds,
            jwt_ttl_seconds,
            dev_otp_code,
            app_url,
            otp: otp_config(),
            ops_alert: ops_alert(
                env_string("OPS_ALERT_TO"),
                env_string("OPS_ALERT_CHANNEL").as_deref(),
            ),
            gateway: gateway_config(),
        }
    }
}

/// `MIDTRANS_SERVER_KEY` turns the gateway on; without it billing is manual.
fn gateway_config() -> GatewayConfig {
    let server_key = env_string("MIDTRANS_SERVER_KEY");
    let sandbox = env_string("MIDTRANS_SANDBOX")
        .as_deref()
        .and_then(parse_bool);

    GatewayConfig {
        midtrans: midtrans(server_key, sandbox),
    }
}

fn midtrans(server_key: Option<String>, sandbox: Option<bool>) -> Option<Midtrans> {
    server_key.map(|server_key| Midtrans {
        server_key,
        // Sandbox is the default because the alternative — charging a real
        // card because a flag was forgotten — is the worse mistake.
        sandbox: sandbox.unwrap_or(true),
    })
}

/// Reads a boolean flag. Unknown text is `None` and warned about, so a typo
/// falls back to the sandbox rather than to production.
fn parse_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        other => {
            tracing::warn!(value = other, "expected a boolean; defaulting to sandbox");
            None
        }
    }
}

/// `OPS_ALERT_TO` names the recipient and `OPS_ALERT_CHANNEL` the channel,
/// defaulting to email. An unknown channel disables the report rather than
/// guessing, so a typo cannot silently swallow a page.
fn ops_alert(to: Option<String>, channel: Option<&str>) -> Option<OpsAlert> {
    let to = to?;

    let parsed = match channel {
        None => Some(Channel::Email),
        Some(value) => Channel::parse(value),
    };

    match parsed {
        Some(channel) => Some(OpsAlert { channel, to }),
        None => {
            tracing::warn!(
                channel = channel.unwrap_or_default(),
                "OPS_ALERT_CHANNEL must be email or whatsapp; a failed drill will not be reported"
            );
            None
        }
    }
}

fn otp_config() -> OtpConfig {
    OtpConfig {
        email: email_provider(),
        whatsapp: whatsapp_provider(),
    }
}

fn email_provider() -> Option<EmailProvider> {
    match env_string("EMAIL_PROVIDER").as_deref() {
        None | Some("log") => None,
        Some("brevo") => {
            let api_key = env_string("BREVO_API_KEY");
            let from_email = env_string("EMAIL_FROM");

            match (api_key, from_email) {
                (Some(api_key), Some(from_email)) => Some(EmailProvider {
                    api_key,
                    from_email,
                    from_name: env_string("EMAIL_FROM_NAME").unwrap_or_else(|| "Nata".to_string()),
                }),
                _ => {
                    tracing::warn!(
                        "EMAIL_PROVIDER=brevo needs BREVO_API_KEY and EMAIL_FROM; email disabled"
                    );
                    None
                }
            }
        }
        Some(other) => {
            tracing::warn!(provider = other, "unknown EMAIL_PROVIDER; email disabled");
            None
        }
    }
}

fn whatsapp_provider() -> Option<WhatsAppProvider> {
    match env_string("WHATSAPP_PROVIDER").as_deref() {
        None | Some("log") => None,
        Some("fonnte") => match env_string("FONNTE_TOKEN") {
            Some(token) => Some(WhatsAppProvider { token }),
            None => {
                tracing::warn!("WHATSAPP_PROVIDER=fonnte needs FONNTE_TOKEN; whatsapp disabled");
                None
            }
        },
        Some(other) => {
            tracing::warn!(
                provider = other,
                "unknown WHATSAPP_PROVIDER; whatsapp disabled"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_is_the_default_channel() {
        let alert = ops_alert(Some("owner@example.com".to_string()), None).expect("alert");

        assert_eq!(alert.channel, Channel::Email);
        assert_eq!(alert.to, "owner@example.com");
    }

    #[test]
    fn an_explicit_channel_is_honoured() {
        let alert = ops_alert(Some("+628123456789".to_string()), Some("whatsapp")).expect("alert");

        assert_eq!(alert.channel, Channel::WhatsApp);
    }

    #[test]
    fn an_unknown_channel_disables_the_report_rather_than_guessing() {
        assert_eq!(
            ops_alert(Some("owner@example.com".to_string()), Some("sms")),
            None
        );
    }

    #[test]
    fn no_recipient_means_no_report() {
        assert_eq!(ops_alert(None, None), None);
    }

    #[test]
    fn no_server_key_means_billing_stays_manual() {
        assert!(midtrans(None, None).is_none());
    }

    #[test]
    fn the_sandbox_is_the_default() {
        let gateway = midtrans(Some("SB-Mid-server-key".to_string()), None).expect("gateway");

        assert_eq!(gateway.server_key, "SB-Mid-server-key");
        assert!(gateway.sandbox);
    }

    #[test]
    fn production_is_opt_in() {
        let gateway = midtrans(Some("Mid-server-key".to_string()), Some(false)).expect("gateway");

        assert!(!gateway.sandbox);
    }

    #[test]
    fn a_typo_does_not_silently_mean_production() {
        assert_eq!(parse_bool("nope"), None);
        assert_eq!(parse_bool("false"), Some(false));
        assert_eq!(parse_bool("TRUE"), Some(true));
        assert_eq!(parse_bool("0"), Some(false));
    }
}
