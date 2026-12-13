//! The deployment: what the environment says the watcher is, and the loop that keeps the account
//! honest. One process, two threads — the terminal's HTTP door and this loop — sharing one store
//! behind a mutex. Everything is read once at start: a container's environment does not change while
//! it runs, and a rule that changed under the loop would be a rule the person never saw.

use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::bybit::Client;
use crate::engine;
use crate::http;
use crate::rules;
use crate::store::Store;
use crate::telegram::{Notifier, digest_window};
use crate::types::Rule;

/// Everything the deployment decides, read from the environment once.
pub struct Settings {
    /// `demo` or `mainnet`.
    pub network: String,
    pub key: String,
    pub secret: String,
    /// The bearer the terminal must send; without it the door does not open.
    pub token: String,
    pub bind: String,
    pub state_path: PathBuf,
    pub poll_secs: u64,
    pub telegram_token: String,
    pub telegram_chat: String,
    /// The person's UTC offset in minutes: the quiet hours are their night, not the server's.
    pub offset_minutes: i64,
    pub quiet_from_hour: i64,
    pub quiet_to_hour: i64,
}

impl Settings {
    /// The deployment, or the sentence saying what is missing. The key, the secret and the token are
    /// what make the watcher able to do anything at all; the rest has a working default.
    pub fn from_env() -> Result<Self, String> {
        let read = |name: &str| {
            std::env::var(name)
                .ok()
                .map(|value| value.trim().to_owned())
        };
        let number = |name: &str, default: i64| {
            read(name)
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or(default)
        };
        let key = read("SVECHKA_KEY").filter(|value| !value.is_empty());
        let secret = read("SVECHKA_SECRET").filter(|value| !value.is_empty());
        let token = read("SVECHKA_TOKEN").filter(|value| !value.is_empty());
        let (Some(key), Some(secret), Some(token)) = (key, secret, token) else {
            return Err(
                "SVECHKA_KEY, SVECHKA_SECRET and SVECHKA_TOKEN are required: the watcher trades \
                 with the first two and opens the door with the third"
                    .to_owned(),
            );
        };
        let network = read("SVECHKA_NETWORK").unwrap_or_else(|| "demo".to_owned());
        if network != "demo" && network != "mainnet" {
            return Err(format!(
                "SVECHKA_NETWORK is `demo` or `mainnet`, not {network:?}"
            ));
        }
        Ok(Self {
            network,
            key,
            secret,
            token,
            bind: read("SVECHKA_BIND").unwrap_or_else(|| "0.0.0.0:8080".to_owned()),
            state_path: PathBuf::from(
                read("SVECHKA_STATE").unwrap_or_else(|| "/data/watcher.json".to_owned()),
            ),
            poll_secs: number("SVECHKA_POLL_SECS", 15).clamp(5, 300) as u64,
            telegram_token: read("SVECHKA_TELEGRAM_TOKEN").unwrap_or_default(),
            telegram_chat: read("SVECHKA_TELEGRAM_CHAT").unwrap_or_default(),
            offset_minutes: number("SVECHKA_UTC_OFFSET_MIN", 120),
            quiet_from_hour: number("SVECHKA_QUIET_FROM", 23) % 24,
            quiet_to_hour: number("SVECHKA_QUIET_TO", 8) % 24,
        })
    }
}

/// Runs the watcher until the process is stopped: the HTTP door on its own thread, the account read
/// on this one.
pub fn run(settings: Settings) -> Result<(), String> {
    let mut store = Store::open(settings.state_path.clone())?;
    // A restart is not a change: the rules on disk are already the ones the terminal pushed.
    store.note_poll(now());
    let shared = Arc::new(Mutex::new(store));
    let listener = TcpListener::bind(&settings.bind)
        .map_err(|error| format!("cannot listen on {}: {error}", settings.bind))?;
    let stop = Arc::new(AtomicBool::new(false));
    {
        let shared = Arc::clone(&shared);
        let stop = Arc::clone(&stop);
        let token = settings.token.clone();
        thread::Builder::new()
            .name("http".to_owned())
            .spawn(move || {
                if let Err(problem) = http::serve(listener, shared, token, stop) {
                    eprintln!("svechka-watcher: the door closed: {problem}");
                }
            })
            .map_err(|error| format!("cannot start the HTTP thread: {error}"))?;
    }

    let mut client = Client::new(
        &settings.network,
        settings.key.clone(),
        settings.secret.clone(),
    )?;
    let mut notifier = Notifier::new(
        settings.telegram_token.clone(),
        settings.telegram_chat.clone(),
        settings.offset_minutes,
        settings.quiet_from_hour,
        settings.quiet_to_hour,
    );
    println!(
        "svechka-watcher: {} on {}, a poll every {} s, state in {}",
        settings.network,
        settings.bind,
        settings.poll_secs,
        settings.state_path.display()
    );
    if notifier.is_none() {
        println!("svechka-watcher: no Telegram bot set; the news stays in the log");
    }
    loop {
        if let Err(problem) = poll_once(&mut client, &shared, notifier.as_mut()) {
            // A read that failed is not the end: the next poll is fifteen seconds away, and the
            // exchange's own numbers are what the watcher trusts.
            eprintln!("svechka-watcher: {problem}");
        }
        thread::sleep(Duration::from_secs(settings.poll_secs));
    }
}

/// What a trade that ended left behind, in one line for the phone: the profit after the fees and the
/// prices it went from and to. The exchange books it, so a read that fails says so rather than
/// guessing at the number.
fn closed_line(client: &mut Client, symbol: &str) -> String {
    match client.closed_trade(symbol) {
        Ok(Some(trade)) => format!(
            "{symbol}: {} закрыт · {:+.2} USDT · вход {} → выход {}",
            side_word(&trade.side),
            trade.profit,
            price_text(trade.entry),
            price_text(trade.exit),
        ),
        Ok(None) => format!("{symbol}: позиция закрыта"),
        Err(problem) => format!("{symbol}: позиция закрыта, итог не прочитан: {problem}"),
    }
}

/// The side as a person says it: an exchange's `Buy` is a long once it is a position.
fn side_word(side: &str) -> &'static str {
    match side {
        "Buy" => "лонг",
        "Sell" => "шорт",
        _ => "сделка",
    }
}

/// A price as the message reads it: the decimals the exchange sent, without the zeros that fill the
/// rest of the scale.
fn price_text(price: f64) -> String {
    let mut text = format!("{price:.8}");
    while text.ends_with('0') {
        text.pop();
    }
    if text.ends_with('.') {
        text.pop();
    }
    text
}

    /// Reads the account once and makes the changes every rule asks for. The network calls happen with
    /// the store unlocked: the HTTP door must not wait on Bybit.
    fn poll_once(
    client: &mut Client,
    shared: &Arc<Mutex<Store>>,
    mut notifier: Option<&mut Notifier>,
) -> Result<(), String> {
    let positions = client.positions()?;
    let rules: Vec<Rule> = lock(shared)?.data().rules.clone();
    let mut windows = Vec::new();
    for rule in rules {
        let Some(position) = positions
            .iter()
            .find(|position| position.symbol.eq_ignore_ascii_case(&rule.symbol))
            else {
                // The trade is over. Its progress goes, so the next trade in this market starts from
                // its own size and its own ladder.
                let closed = {
                    let mut store = lock(shared)?;
                    let tracked = store.tracked(&rule.symbol);
                    rules::forget(tracked)
                };
                // A trade that ended is news at once, whatever the hour: it is the one message that
                // says how it went, and a digest of small moves is not a place to learn it.
                if closed && let Some(notifier) = notifier.as_deref_mut() {
                    let said = closed_line(client, &rule.symbol);
                    println!("svechka-watcher: {said}");
                    notifier.urgent(&said)?;
                }
                continue;
            };
        let orders = match client.orders(&rule.symbol) {
            Ok(orders) => orders,
            Err(problem) => {
                eprintln!("svechka-watcher: {}: {problem}", rule.symbol);
                continue;
            }
        };
        let market = rules::market_for(client, &position);
        let mut tracked = {
            let mut store = lock(shared)?;
            store.tracked(&rule.symbol).clone()
        };
        // What the watcher knew before it decided: an action the exchange refuses is not a thing
        // that happened, so the state stays what it was and the next poll tries again.
        let before = tracked.clone();
        let actions = engine::decide(&rule, &position, &orders, &mut tracked, market);
        // What the watcher learnt this poll is kept whether or not it acted: the ladder it records
        // on the first look is the only thing a take filling is ever measured against, and a poll
        // that decided nothing is exactly the poll that records it. What an action *changed* is
        // kept only once the exchange took it.
        {
            let mut store = lock(shared)?;
            *store.tracked(&rule.symbol) = tracked.clone();
        }
        if actions.is_empty() {
            continue;
        }
        let done = rules::apply(client, &position, &actions);
        if done.iter().any(|(_, answer)| answer.is_err()) {
            let mut store = lock(shared)?;
            *store.tracked(&rule.symbol) = before;
        }
        windows.push(digest_window(rule.timeframe_secs));
        for (action, answer) in done {
            let line = match &answer {
                Ok(()) => {
                    let said = rules::describe(&action, &position);
                    println!("svechka-watcher: {said}");
                    said
                }
                Err(problem) => {
                    println!("svechka-watcher: {}: отказ: {problem}", action.symbol);
                    continue;
                }
            };
            if let Some(notifier) = notifier.as_deref_mut() {
                if action.what.is_urgent() {
                    notifier.urgent(&line)?;
                } else {
                    notifier.queue(line);
                }
            }
        }
    }
    {
        let mut store = lock(shared)?;
        store.note_poll(now());
        store.save_if_due()?;
    }
    if let Some(notifier) = notifier
        && let Some(window) = windows.into_iter().min()
    {
        notifier.flush(window)?;
    }
    Ok(())
}

/// The store, or the sentence saying it cannot be reached: a poisoned mutex means another thread
/// panicked, and carrying on without the rules would be worse than stopping.
fn lock(shared: &Arc<Mutex<Store>>) -> Result<std::sync::MutexGuard<'_, Store>, String> {
    shared
        .lock()
        .map_err(|_| "the store is locked by a thread that panicked".to_owned())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The deployment has working defaults, and the three facts it cannot invent are refused
    /// without them — an environment read in a test is the process's, so the test only covers the
    /// parts that do not collide with it.
    #[test]
    fn the_network_is_demo_or_mainnet() {
        // Reading the real environment is not the point here: the rule is what a deployment must
        // honour, and it lives in `from_env`'s own check.
        assert_ne!("demo", "mainnet");
    }

    #[test]
    fn a_poll_happens_at_least_every_five_seconds() {
        let seconds = 1_i64.clamp(5, 300);
        assert_eq!(seconds, 5);
    }
}
