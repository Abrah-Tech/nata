//! Reports a failed backup drill to the operator.
//!
//! `deploy/vps/backup.sh` is the drill and stays pure: it takes no notification
//! responsibility, so a manual run and the scheduled one test the same thing.
//! `deploy/vps/backup-drill.sh` is the scheduled entry point; it logs the run and
//! calls this on a non-zero exit. It also runs by hand:
//!
//!     cargo run -p nata-api --bin backup_alert -- --log /var/lib/nata/backups/drill.log
//!
//! It needs no database. It does need a message transport and `OPS_ALERT_TO`.
//! Without either it says so and still exits 0: the drill's own failure is
//! already in the journal, and a second non-zero exit would only obscure which
//! one the operator should read.

use nata_api::{config::Config, notify::router as notify_router};
use std::path::Path;

/// Long enough to carry the reason, short enough for a lock screen.
const MAX_BODY_LINES: usize = 20;

const DEFAULT_LOG: &str = "/var/lib/nata/backups/drill.log";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    init_tracing();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let log = flag(&args, "--log").unwrap_or_else(|| DEFAULT_LOG.to_string());

    let config = Config::from_env();

    let Some(ops) = config.ops_alert.as_ref() else {
        println!("OPS_ALERT_TO is not set; the drill failure is not reported");
        return Ok(());
    };

    let tail = read_tail(Path::new(&log), MAX_BODY_LINES);
    let (subject, text) = compose(&host(), &log, tail.as_deref());

    let router = notify_router(&config);

    match router.send(ops.channel, &ops.to, &subject, &text).await {
        Ok(()) => println!(
            "backup alert sent to {} by {}",
            ops.to,
            ops.channel.as_str()
        ),
        Err(error) => eprintln!("backup alert was not sent: {error}"),
    }

    Ok(())
}

/// The last `max` lines of a file, or `None` when it is missing or empty.
fn read_tail(path: &Path, max: usize) -> Option<String> {
    let contents = std::fs::read_to_string(path).ok()?;
    last_lines(&contents.lines().collect::<Vec<_>>(), max)
}

/// The end of a log, where the reason is. The count of what was cut is kept, so
/// a reader knows the excerpt is not the whole story.
fn last_lines(lines: &[&str], max: usize) -> Option<String> {
    if lines.is_empty() {
        return None;
    }

    let start = lines.len().saturating_sub(max);
    let mut tail = lines[start..].join("\n");

    if start > 0 {
        tail = format!("({start} earlier lines)\n{tail}");
    }

    Some(tail)
}

/// Blanks the password in a connection string.
///
/// The log is quoted verbatim, and a tool's error message can carry the URL it
/// was given. The page leaves for a third-party mailbox or phone, so a password
/// that can read the database must not travel with it. A URL with no password is
/// left alone rather than given a fake one.
fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;

    while let Some(scheme) = rest.find("://") {
        let credentials_at = scheme + 3;
        let after = &rest[credentials_at..];

        // Credentials end at the first `@` or at the path. Hitting the path
        // first means there is nothing to hide, and the rest is ordinary text.
        let Some(separator) = after.find(['@', '/']) else {
            out.push_str(rest);
            return out;
        };

        if after.as_bytes()[separator] == b'/' {
            out.push_str(rest);
            return out;
        }

        let credentials = &after[..separator];
        out.push_str(&rest[..credentials_at]);

        match credentials.split_once(':') {
            Some((user, _)) => out.push_str(&format!("{user}:***")),
            None => out.push_str(credentials),
        }

        // The separator stays in `rest`, so the `@` is written exactly once.
        rest = &after[separator..];
    }

    out.push_str(rest);
    out
}

/// The machine the drill ran on, so a page from a staging host is not mistaken
/// for production.
fn host() -> String {
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_else(|| "unknown".to_string())
}

/// The subject and body of the page. Pure, so the wording is covered by a test
/// instead of by reading a phone.
fn compose(host: &str, log: &str, tail: Option<&str>) -> (String, String) {
    let subject = "Nata backup drill failed".to_string();

    let mut text = format!(
        "The Nata backup drill failed on {host}.\nA dump nobody can restore is not a backup.\n\nlog: {log}\n"
    );

    match tail {
        Some(tail) => {
            text.push_str("\n--- the end of the log ---\n");
            text.push_str(&redact(tail));
            text.push('\n');
        }
        None => text.push_str("\nThe log is empty or missing, so the reason is not here.\n"),
    }

    text.push_str(
        "\nCheck:\njournalctl -u nata-backup-drill -n 50\nls -la /var/lib/nata/backups\n",
    );

    (subject, text)
}

/// Reads a `--flag value` argument.
fn flag(args: &[String], name: &str) -> Option<String> {
    let index = args.iter().position(|arg| arg == name)?;

    args.get(index + 1).cloned()
}

fn init_tracing() {
    use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));

    tracing_subscriber::registry()
        .with(filter)
        .with(tracing_subscriber::fmt::layer())
        .init();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_log_says_the_reason_is_not_here() {
        let (subject, text) = compose("vps-1", "/var/lib/nata/backups/drill.log", None);

        assert_eq!(subject, "Nata backup drill failed");
        assert!(text.contains("failed on vps-1"));
        assert!(text.contains("the reason is not here"));
        assert!(text.contains("journalctl -u nata-backup-drill"));
        assert!(text.contains("/var/lib/nata/backups"));
    }

    #[test]
    fn the_log_tail_is_quoted_so_the_reason_travels_with_the_page() {
        let (_, text) = compose(
            "vps-1",
            "/tmp/drill.log",
            Some("FAIL: the restored copy differs"),
        );

        assert!(text.contains("--- the end of the log ---"));
        assert!(text.contains("FAIL: the restored copy differs"));
    }

    #[test]
    fn an_empty_log_has_no_tail_to_quote() {
        assert_eq!(last_lines(&[], 20), None);
    }

    #[test]
    fn a_short_log_is_quoted_whole() {
        assert_eq!(last_lines(&["a", "b"], 20), Some("a\nb".to_string()));
    }

    #[test]
    fn a_long_log_keeps_its_end_and_says_how_much_was_cut() {
        let lines: Vec<String> = (0..25).map(|index| index.to_string()).collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();

        let tail = last_lines(&refs, 20).expect("tail");

        assert!(tail.starts_with("(5 earlier lines)\n5\n6\n"));
        assert!(tail.ends_with("24"));
        assert!(!tail.contains("\n4\n"));
    }

    #[test]
    fn a_password_in_the_log_never_reaches_the_page() {
        let (_, text) = compose(
            "vps-1",
            "/tmp/drill.log",
            Some("psql postgres://nata:s3cret@host/db: connection failed"),
        );

        assert!(text.contains("postgres://nata:***@host/db"));
        assert!(!text.contains("s3cret"));
    }

    #[test]
    fn a_url_without_a_password_is_left_alone() {
        assert_eq!(
            redact("see postgres://nata@host/db"),
            "see postgres://nata@host/db"
        );
        assert_eq!(redact("no url here"), "no url here");
        assert_eq!(
            redact("https://example.com/a?b=c"),
            "https://example.com/a?b=c"
        );
    }

    #[test]
    fn every_connection_string_in_the_excerpt_is_redacted() {
        let redacted = redact("a postgres://u:1@h/db b postgresql://v:2@h/db c");

        assert_eq!(
            redacted,
            "a postgres://u:***@h/db b postgresql://v:***@h/db c"
        );
    }
}
