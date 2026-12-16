//! What the watcher keeps between restarts: the rules the terminal pushed and what has already been
//! done about each market. One JSON file, written whole through a temp file and a rename — the box
//! this runs on is rented and may lose power, and a half-written file would cost the rules that are
//! protecting open trades.
//!
//! Reading is strict and writing is atomic for the same reason: a rule that quietly disappeared is a
//! stop that quietly stopped being watched. A file that cannot be understood is therefore an error
//! the caller reports and refuses to run on, not an empty store that starts over.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::types::{Rule, Tracked};

/// How often the file may be rewritten. The loop saves every few seconds and the poll clock moves on
/// its own, so a second between writes is enough to keep the disk quiet without losing anything that
/// matters.
const WRITE_EVERY: Duration = Duration::from_secs(1);

/// Everything the watcher keeps: the rules the terminal pushed and what it has already done about
/// each market.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Data {
    pub rules: Vec<Rule>,
    pub tracked: BTreeMap<String, Tracked>,
    /// When the last successful read of the account happened, in unix seconds; zero until then.
    #[serde(default)]
    pub last_poll: u64,
}

/// The file and what is in it. Every mutation either reaches the disk or leaves the store as it was:
/// the file is the truth the next start reads, and memory that has run ahead of it would apply a rule
/// that is not actually kept.
pub struct Store {
    path: PathBuf,
    data: Data,
    /// Something changed since the last successful write.
    dirty: bool,
    /// When the last successful write happened; nothing has been written yet while it is `None`.
    last_write: Option<Instant>,
}

impl Store {
    /// Opens (or starts) the file. A file that cannot be read is an error; a file that is absent is
    /// an empty store.
    pub fn open(path: PathBuf) -> Result<Self, String> {
        let data = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<Data>(&bytes) {
                Ok(data) => data,
                Err(problem) => {
                    return Err(format!(
                        "{}: the rules file cannot be read: {problem}",
                        path.display()
                    ));
                }
            },
            // Only an absent file means "nothing pushed yet"; any other failure is a file that is
            // there and unreadable, and starting over would silently drop a live rule.
            Err(problem) if problem.kind() == std::io::ErrorKind::NotFound => Data::default(),
            Err(problem) => {
                return Err(format!(
                    "{}: the rules file cannot be opened: {problem}",
                    path.display()
                ));
            }
        };
        Ok(Self {
            path,
            data,
            dirty: false,
            last_write: None,
        })
    }

    pub fn data(&self) -> &Data {
        &self.data
    }

    /// Keeps a rule for its market, replacing the one for that symbol: one rule per market, always.
    /// The change is written to disk before it is applied.
    pub fn put_rule(&mut self, rule: Rule) -> Result<(), String> {
        let mut data = self.data.clone();
        let symbol = rule.symbol.clone();
        // A new trailing plan is a new instruction, even if the old step was already taken: the
        // person may have changed the distance or turned trailing on again after clearing it on
        // the exchange. The trailing progress starts over while the ladder's own history stays,
        // because a take that already filled is still behind the position.
        let retrail = rule.trailing.iter().any(|step| step.at_once);
        let changed_trailing = match data
            .rules
            .iter_mut()
            .find(|held| held.symbol == rule.symbol)
        {
            Some(held) => {
                let changed = held.trailing != rule.trailing || retrail;
                *held = rule;
                Some(changed)
            }
            None => {
                data.rules.push(rule);
                None
            }
        };
        if changed_trailing == Some(true)
            && let Some(progress) = data.tracked.get_mut(&symbol)
        {
            progress.steps = 0;
            progress.stop_cleared = false;
        }
        self.commit(data)
    }

    /// Forgets a market's rule (and its progress) — for a trade that is over.
    pub fn remove_rule(&mut self, symbol: &str) -> Result<(), String> {
        let mut data = self.data.clone();
        data.rules.retain(|held| held.symbol != symbol);
        // The progress belongs to that trade's ladder; a new trade in the same market must start
        // from a clean slate or its first take would look like it had already filled.
        data.tracked.remove(symbol);
        self.commit(data)
    }

    /// The progress of a market, created empty when the watcher has not seen it yet.
    pub fn tracked(&mut self, symbol: &str) -> &mut Tracked {
        self.dirty = true;
        self.data.tracked.entry(symbol.to_owned()).or_default()
    }

    /// Records when the account was last read, without writing on every poll (once a minute is
    /// enough — see `save_if_due`).
    pub fn note_poll(&mut self, unix_seconds: u64) {
        // The exact second stays in memory for `/health` to report; only a new minute is worth a
        // write, so a poll every few seconds does not rewrite the file on every poll.
        let crossed_a_minute = self.data.last_poll / 60 != unix_seconds / 60;
        self.data.last_poll = unix_seconds;
        if crossed_a_minute {
            self.dirty = true;
        }
    }

    /// Writes the whole file if anything changed since the last write. Called by the loop.
    pub fn save_if_due(&mut self) -> Result<(), String> {
        if !self.dirty {
            return Ok(());
        }
        if let Some(last) = self.last_write
            && last.elapsed() < WRITE_EVERY
        {
            return Ok(());
        }
        let data = self.data.clone();
        self.commit(data)
    }

    /// Writes `data` and only then lets memory believe it: a terminal that pushed a rule believes it
    /// is watched, so a failed write must leave the store exactly as it was.
    fn commit(&mut self, data: Data) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(&data)
            .map_err(|problem| format!("the rules do not serialize: {problem}"))?;
        write_atomically(&self.path, &bytes)?;
        self.data = data;
        self.dirty = false;
        self.last_write = Some(Instant::now());
        Ok(())
    }
}

/// Writes the file whole and only then puts it in place with one rename, so a reader — the next start
/// of the watcher, or a person with `cat` — sees either the old file or the new one and never half of
/// each. A power cut in the middle of a write costs the newest change, not every rule.
fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|problem| {
            format!(
                "{}: the rules directory cannot be created: {problem}",
                parent.display()
            )
        })?;
    }
    let tmp = temp_beside(path);
    let written = (|| -> std::io::Result<()> {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        // The rename is only worth its name once the bytes are really on the disk.
        file.sync_all()
    })();
    if let Err(problem) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{}: the write failed: {problem}", tmp.display()));
    }
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(problem) => {
            let _ = std::fs::remove_file(&tmp);
            Err(format!("{}: the write failed: {problem}", path.display()))
        }
    }
}

/// The file a write goes through: beside the real one, so the rename stays on one filesystem and is
/// a rename rather than a copy. Its name is fixed so a leftover from a crash is overwritten next
/// time instead of piling up.
fn temp_beside(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".tmp");
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Breakeven, CancelAt, Step};

    fn rule(symbol: &str) -> Rule {
        Rule {
            symbol: symbol.to_owned(),
            timeframe_secs: 900,
            breakeven: Some(Breakeven::FirstTake),
            cost_percent: 0.13,
            trailing: vec![Step {
                at_percent: 2.0,
                distance_percent: 1.0,
                at_take: None,
                at_once: false,
            }],
            cancel_adds_at: CancelAt::Tp1,
            cancel_stop_on_trailing: false,
            takes: Vec::new(),
        }
    }

    /// A path in the temp directory that no other test or run can be using, so two stores never
    /// write over each other's file.
    fn temp_path(name: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|since| since.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "svechka-watcher-store-{}-{}-{unique}.json",
            std::process::id(),
            name
        ))
    }

    /// Removes the file and the temp file a save would have used, so a run leaves nothing behind.
    fn clean_up(path: &Path) {
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(temp_beside(path));
    }

    /// A pushed rule is what the next start finds: the file is the truth across a restart.
    #[test]
    fn a_rule_survives_a_reopen() {
        let path = temp_path("reopen");
        {
            let mut store = Store::open(path.clone()).expect("a new store");
            store.put_rule(rule("BTCUSDT")).expect("the rule is kept");
        }
        let store = Store::open(path.clone()).expect("the store reads back");
        let rules = &store.data().rules;
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0], rule("BTCUSDT"), "the whole rule, not a summary");
        clean_up(&path);
    }

    /// One rule per market: a second push for the same symbol replaces the first instead of adding
    /// a second, which would leave two answers to the same question.
    #[test]
    fn one_rule_per_market() {
        let path = temp_path("replace");
        let mut store = Store::open(path.clone()).expect("a new store");
        store.put_rule(rule("BTCUSDT")).expect("the first");
        let mut changed = rule("BTCUSDT");
        changed.cost_percent = 0.4;
        changed.trailing.clear();
        store.put_rule(changed.clone()).expect("the replacement");
        store.put_rule(rule("ETHUSDT")).expect("another market");
        assert_eq!(store.data().rules.len(), 2, "two markets, one rule each");
        let held = store
            .data()
            .rules
            .iter()
            .find(|held| held.symbol == "BTCUSDT")
            .expect("the market");
        assert_eq!(held, &changed);
        // And a reopen sees the same: the replacement was on disk too.
        let reopened = Store::open(path.clone()).expect("the store reads back");
        assert_eq!(reopened.data().rules.len(), 2);
        clean_up(&path);
    }

    /// A changed or immediate trailing plan starts its progress over, keeping the ladder's own
    /// take history so a first take that already filled still counts.
    #[test]
    fn a_new_trailing_plan_retakes_its_step_but_keeps_the_ladder_history() {
        let path = temp_path("retrail");
        let mut store = Store::open(path.clone()).expect("a new store");
        store.put_rule(rule("BTCUSDT")).expect("the first rule");
        {
            let progress = store.tracked("BTCUSDT");
            progress.size_at_ladder = 0.012;
            progress.rungs = vec![0.004, 0.003, 0.005];
            progress.steps = 1;
            progress.stop_cleared = true;
            progress.breakeven = true;
            progress.adds_cancelled = true;
        }
        let mut immediate = rule("BTCUSDT");
        immediate.trailing[0].at_once = true;
        immediate.trailing[0].at_percent = 0.0;
        immediate.trailing[0].distance_percent = 8.0;
        store.put_rule(immediate).expect("the new trailing plan");
        let progress = &store.data().tracked["BTCUSDT"];
        assert_eq!(progress.steps, 0, "the new step has not been taken yet");
        assert!(!progress.stop_cleared, "the fixed stop is judged again");
        assert_eq!(
            progress.rungs,
            vec![0.004, 0.003, 0.005],
            "the takes behind the position stay counted"
        );
        assert_eq!(progress.size_at_ladder, 0.012);
        assert!(progress.breakeven);
        assert!(progress.adds_cancelled);
        clean_up(&path);
    }

    /// A watcher started before the terminal has pushed anything is not an error: there is simply
    /// nothing to do yet.
    #[test]
    fn a_missing_file_starts_empty() {
        let path = temp_path("missing");
        clean_up(&path);
        let store = Store::open(path.clone()).expect("an empty store");
        assert!(store.data().rules.is_empty());
        assert!(store.data().tracked.is_empty());
        assert_eq!(store.data().last_poll, 0);
        clean_up(&path);
    }

    /// A file that cannot be read is an error, never an empty store: starting over would silently
    /// stop protecting a trade that is open right now.
    #[test]
    fn a_corrupt_file_is_an_error() {
        let path = temp_path("corrupt");
        std::fs::write(&path, b"{ this is not a store }").expect("a broken file");
        let problem = Store::open(path.clone()).err().expect("an error");
        assert!(
            problem.contains("cannot be read"),
            "the error names the file: {problem}"
        );
        clean_up(&path);
    }

    /// The write goes through a temp file and a rename, so after a save there is the file and no
    /// temp file beside it — nothing for the next start to trip over.
    #[test]
    fn the_write_is_atomic() {
        let path = temp_path("atomic");
        let mut store = Store::open(path.clone()).expect("a new store");
        store.put_rule(rule("BTCUSDT")).expect("the rule is kept");
        assert!(path.exists(), "the real file is in place");
        assert!(
            !temp_beside(&path).exists(),
            "the temp file was renamed away, not left behind"
        );
        // What is on the disk is a whole store, readable on its own.
        let text = std::fs::read_to_string(&path).expect("the file");
        let data: Data = serde_json::from_str(&text).expect("a whole store");
        assert_eq!(data.rules.len(), 1);
        clean_up(&path);
    }

    /// Progress is what keeps a step from being taken twice, so it has to survive a restart as
    /// surely as the rule does.
    #[test]
    fn progress_is_kept_across_saves() {
        let path = temp_path("progress");
        {
            let mut store = Store::open(path.clone()).expect("a new store");
            let progress = store.tracked("BTCUSDT");
            progress.size_at_ladder = 0.012;
            progress.rungs = vec![0.004, 0.003, 0.005];
            progress.steps = 1;
            progress.breakeven = true;
            store.save_if_due().expect("the first write");
        }
        let mut store = Store::open(path.clone()).expect("the store reads back");
        let progress = store.tracked("BTCUSDT");
        assert_eq!(progress.size_at_ladder, 0.012);
        assert_eq!(progress.rungs, vec![0.004, 0.003, 0.005]);
        assert_eq!(progress.steps, 1);
        assert!(progress.breakeven);
        assert!(!progress.adds_cancelled, "the step not taken stays untaken");
        clean_up(&path);
    }

    /// The loop saves every few seconds; the file is written at most once a second, so the second
    /// and the hundredth call in the same second change nothing on the disk.
    #[test]
    fn the_file_is_not_rewritten_twice_within_a_second() {
        let path = temp_path("throttled");
        let mut store = Store::open(path.clone()).expect("a new store");
        store.tracked("BTCUSDT").steps = 1;
        store.save_if_due().expect("the first write");
        assert!(path.exists());
        store.tracked("BTCUSDT").steps = 2;
        store
            .save_if_due()
            .expect("the second call returns without writing");
        // The memory moved on, the disk did not: what a reader finds is the first write.
        let text = std::fs::read_to_string(&path).expect("the file");
        let data: Data = serde_json::from_str(&text).expect("a whole store");
        assert_eq!(data.tracked["BTCUSDT"].steps, 1);
        assert_eq!(store.data().tracked["BTCUSDT"].steps, 2, "memory is ahead");
        clean_up(&path);
    }

    /// The poll clock is reported exactly but only a new minute is worth a write.
    #[test]
    fn a_poll_only_dirties_the_file_when_the_minute_changes() {
        let path = temp_path("poll");
        let mut store = Store::open(path.clone()).expect("a new store");
        // 1020 and 1030 are the same minute; 1000 is a different one.
        store.note_poll(1_020);
        assert_eq!(store.data().last_poll, 1_020);
        store.save_if_due().expect("the first write");
        // Same minute: memory moves, the file is not rewritten.
        store.note_poll(1_030);
        assert_eq!(store.data().last_poll, 1_030, "the report is exact");
        store.save_if_due().expect("nothing to write");
        let text = std::fs::read_to_string(&path).expect("the file");
        let data: Data = serde_json::from_str(&text).expect("a whole store");
        assert_eq!(data.last_poll, 1_020);
        clean_up(&path);
    }

    /// A market that is forgotten takes its progress with it: the next trade there starts clean.
    #[test]
    fn forgetting_a_market_forgets_its_progress() {
        let path = temp_path("forget");
        let mut store = Store::open(path.clone()).expect("a new store");
        store.tracked("BTCUSDT").steps = 2;
        store.put_rule(rule("BTCUSDT")).expect("the rule is kept");
        let reopened = Store::open(path.clone()).expect("the store reads back");
        assert!(reopened.data().tracked.contains_key("BTCUSDT"));
        store.remove_rule("BTCUSDT").expect("the rule goes");
        assert!(store.data().rules.is_empty());
        assert!(!store.data().tracked.contains_key("BTCUSDT"));
        let reopened = Store::open(path.clone()).expect("the store reads back");
        assert!(reopened.data().rules.is_empty());
        assert!(reopened.data().tracked.is_empty());
        clean_up(&path);
    }
}
