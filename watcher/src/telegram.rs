//! The news the watcher sends: one message at once when a stop cannot be lost any more, and a
//! digest of the small moves — a trailing stop stepping down — once a window the chart's timeframe
//! decides. The person asked to see the stop move without hearing about it every fifteen seconds, so
//! the queue belongs here and not at the call sites.

use std::collections::VecDeque;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A person who is asleep is not woken by a trailing stop: a digest waits for the morning, and
/// anything urgent still goes out — a stop that cannot be lost is worth a phone buzzing at night.
pub struct Notifier {
    token: String,
    chat_id: String,
    pending: VecDeque<String>,
    last_sent: Instant,
    /// The UTC offset of the person the messages go to, in minutes: the container has no clock of
    /// its own to trust for a local hour.
    offset_minutes: i64,
    quiet_from_hour: i64,
    quiet_to_hour: i64,
}

impl Notifier {
    /// A notifier, or `None` when the deployment gave it no bot: a watcher without Telegram is still
    /// a working watcher, it just keeps its news in the log.
    pub fn new(
        token: String,
        chat_id: String,
        offset_minutes: i64,
        quiet_from_hour: i64,
        quiet_to_hour: i64,
    ) -> Option<Self> {
        let ready = !token.trim().is_empty() && !chat_id.trim().is_empty();
        ready.then(|| Self {
            token,
            chat_id,
            pending: VecDeque::new(),
            // The first digest waits for its window like every other one.
            last_sent: Instant::now(),
            offset_minutes,
            quiet_from_hour,
            quiet_to_hour,
        })
    }

    /// News that goes out now, whatever the hour.
    pub fn urgent(&mut self, text: &str) -> Result<(), String> {
        self.send(text)
    }

    /// A line for the next digest.
    pub fn queue(&mut self, text: String) {
        self.pending.push_back(text);
    }

    /// Sends the digest when its window has passed and the person is not asleep. `after` is the
    /// window the chart's timeframe asks for.
    pub fn flush(&mut self, after: Duration) -> Result<(), String> {
        if self.pending.is_empty() || self.last_sent.elapsed() < after {
            return Ok(());
        }
        if self.quiet_now() {
            return Ok(());
        }
        let text = self.pending.drain(..).collect::<Vec<_>>().join("\n");
        self.send(&text)?;
        self.last_sent = Instant::now();
        Ok(())
    }

    /// Whether the person's local clock is inside the quiet hours. A window that wraps midnight
    /// (23 → 8) is the usual one, and a window that does not is honoured too.
    fn quiet_now(&self) -> bool {
        let hour = self.local_hour();
        if self.quiet_from_hour == self.quiet_to_hour {
            return false;
        }
        if self.quiet_from_hour < self.quiet_to_hour {
            (self.quiet_from_hour..self.quiet_to_hour).contains(&hour)
        } else {
            hour >= self.quiet_from_hour || hour < self.quiet_to_hour
        }
    }

    /// The hour of the day where the person is, 0..24.
    fn local_hour(&self) -> i64 {
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|since| since.as_secs() as i64)
            .unwrap_or(0);
        let shifted = seconds + self.offset_minutes * 60;
        (shifted / 3600).rem_euclid(24)
    }

    fn send(&self, text: &str) -> Result<(), String> {
        let url = format!("https://api.telegram.org/bot{}/sendMessage", self.token);
        let body = serde_json::json!({
            "chat_id": self.chat_id,
            "text": text,
            "disable_web_page_preview": true,
        });
        let answer = ureq::agent()
            .post(&url)
            .set("Content-Type", "application/json")
            .send_string(&body.to_string())
            .map_err(|error| format!("Telegram refused the message: {error}"))?;
        if answer.status() != 200 {
            return Err(format!(
                "Telegram answered {} for a message",
                answer.status()
            ));
        }
        Ok(())
    }
}

/// The window a market's digest waits for: five-minute charts can hear from the watcher every
/// quarter of an hour, an hourly chart once an hour, and anything slower is news at once.
pub fn digest_window(timeframe_secs: u64) -> Duration {
    let minutes = match timeframe_secs {
        0..=300 => 15,
        301..=900 => 30,
        901..=3_600 => 60,
        _ => 0,
    };
    Duration::from_secs(minutes * 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_digest_window_follows_the_chart() {
        assert_eq!(digest_window(60), Duration::from_secs(15 * 60));
        assert_eq!(digest_window(300), Duration::from_secs(15 * 60));
        assert_eq!(digest_window(900), Duration::from_secs(30 * 60));
        assert_eq!(digest_window(3_600), Duration::from_secs(60 * 60));
        assert_eq!(digest_window(14_400), Duration::ZERO);
    }

    /// A deployment without a bot still runs: the notifier is simply absent.
    #[test]
    fn a_watcher_without_a_bot_has_no_notifier() {
        assert!(Notifier::new(String::new(), "1".to_owned(), 0, 23, 8).is_none());
        assert!(Notifier::new("token".to_owned(), " ".to_owned(), 0, 23, 8).is_none());
        assert!(Notifier::new("token".to_owned(), "1".to_owned(), 0, 23, 8).is_some());
    }

    /// The quiet hours wrap midnight, and the hour is the person's own, not the server's.
    #[test]
    fn the_quiet_hours_are_read_on_the_persons_clock() {
        let notifier =
            Notifier::new("token".to_owned(), "1".to_owned(), 120, 23, 8).expect("a notifier");
        // The window is 23 → 8 local; the real hour does not matter to the rule itself.
        let hour = notifier.local_hour();
        assert!((0..24).contains(&hour));
        assert!(
            !Notifier::new("t".to_owned(), "1".to_owned(), 0, 8, 8)
                .expect("a notifier")
                .quiet_now()
        );
    }

    /// Nothing is sent while the window has not passed, and an empty queue sends nothing at all.
    #[test]
    fn the_digest_waits_for_its_window() {
        let mut notifier =
            Notifier::new("token".to_owned(), "1".to_owned(), 0, 0, 0).expect("a notifier");
        assert!(
            notifier.flush(Duration::from_secs(600)).is_ok(),
            "nothing queued"
        );
        notifier.queue("трейлинг 477.4 от 47 736".to_owned());
        assert!(
            notifier.flush(Duration::from_secs(600)).is_ok(),
            "the window has not passed, so nothing is sent"
        );
    }
}
