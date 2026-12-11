//! Svechka's position watcher.
//!
//! The terminal opens a trade; this program keeps it honest while the terminal is closed. The
//! terminal pushes a rule for a market — when the stop goes to the entry, where the trailing stop
//! steps down, when the adds still standing are called off — and the watcher reads the account every
//! few seconds and makes the changes the rule asks for.
//!
//! It never opens a position and never closes one: it moves stops, sets a trailing stop and cancels
//! the app's own adds. The rules are pushed ([`http`]), kept ([`store`]) and judged ([`engine`]); the
//! requests are made in [`bybit`] and the news goes out through [`telegram`].

mod bybit;
mod config;
mod engine;
mod http;
mod rules;
mod store;
mod telegram;
mod types;

fn main() {
    let settings = match config::Settings::from_env() {
        Ok(settings) => settings,
        Err(problem) => {
            eprintln!("svechka-watcher: {problem}");
            std::process::exit(2);
        }
    };
    // `--check` is what the container's healthcheck runs: it answers whether the environment is
    // complete and the settings parse, without touching the exchange or the door.
    if std::env::args().any(|argument| argument == "--check") {
        println!(
            "ok: {} on {}, a poll every {} s, state in {}",
            settings.network,
            settings.bind,
            settings.poll_secs,
            settings.state_path.display()
        );
        return;
    }
    if let Err(problem) = config::run(settings) {
        eprintln!("svechka-watcher: {problem}");
        std::process::exit(1);
    }
}
