//! The Bybit account on a tab's charts: one read of the account for the whole workspace, and each
//! chart's levels of the market it shows.
//!
//! The account is the person's, not a chart's, so the read belongs to the workspace: one worker
//! reads it, and every chart in the tab takes its own market's levels from the one answer. A chart
//! of a market the account holds nothing on draws nothing, which is why the levels are filtered by
//! the chart's market rather than shown everywhere: only what is really there reaches a chart.
//!
//! The read is [`BybitReadClient::from_saved`] and a signed GET behind it; nothing here sends an
//! order. Two settings steer it, and both are the account tab's: whether the account is shown on
//! the charts at all, and which network it is read from.
//!
//! [`REFRESH`] is the account tab's own fifteen seconds, and `bybit_account::CACHE_TTL` is the
//! same fifteen seconds, so a read started just after the tab's own read is answered from the
//! shared cache: the account is not asked twice for the same answer.
//!
//! Nothing is said about a failure. No key, a region Bybit refuses, a request that did not arrive:
//! all of them leave no answer, and no answer draws no line. The account page is where a person
//! looks for the reason.

use crate::model::DataSource;
use crate::service::keychain::bybit_keys;
use crate::service::market::bybit_account::{
    AccountSnapshot, BybitAccountError, BybitEnvironment, BybitReadClient, ENVIRONMENT_SETTING,
};
use crate::service::market::bybit_levels::{self, AccountLevel, SHOW_ON_CHART_SETTING};
use crate::service::work_queue::{self, Pending};
use crate::store::SharedStore;
use crate::store::frame_cache::ChangeCached;
use eframe::egui;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How often the charts' copy of the account is read, matching the account tab.
const REFRESH: Duration = Duration::from_secs(15);

/// The account tab's two settings, as a chart reads them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Preferences {
    /// "Show the account on the chart", on until the person says otherwise.
    show_on_chart: bool,
    environment: BybitEnvironment,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            show_on_chart: true,
            environment: BybitEnvironment::default(),
        }
    }
}

/// The account on this workspace's charts: the person's two switches, the last answer, and the one
/// read in flight.
#[derive(Default)]
pub(in crate::workspace) struct AccountOnCharts {
    /// The account tab's settings, read again only after the database changed: a frame compares
    /// the database's stamp instead of running two reads of its own.
    preferences: ChangeCached<Preferences>,
    /// "Show the account on the chart", as the account tab keeps it.
    enabled: bool,
    /// Mainnet or testnet, as the account tab keeps it: the two are two accounts.
    environment: BybitEnvironment,
    /// The last answer, shared with every chart that asks for its levels. `None` before the first
    /// answer and after any failure.
    snapshot: Option<Arc<AccountSnapshot>>,
    /// The read in flight. One at a time: a second would only cost a second request.
    pending: Option<Pending<Result<AccountSnapshot, BybitAccountError>>>,
    /// When the last read started, for the fifteen-second rhythm.
    last_started: Option<Instant>,
}

impl AccountOnCharts {
    /// Follows the account tab's settings, takes the answer a read ended with, and starts the next
    /// read when its turn comes.
    pub(in crate::workspace) fn tick(&mut self, store: &SharedStore, ctx: &egui::Context) {
        // The account tab writes both of these, so they are followed every frame: a chart that is
        // already open follows a change the moment it is made.
        let preferences = store
            .lock()
            .ok()
            .map(|store| {
                let stamp = store.change_stamp();
                *self.preferences.get(stamp, || Preferences {
                    show_on_chart: store.setting::<bool>(SHOW_ON_CHART_SETTING).unwrap_or(true),
                    environment: store
                        .setting::<String>(ENVIRONMENT_SETTING)
                        .as_deref()
                        .and_then(BybitEnvironment::parse)
                        .unwrap_or_default(),
                })
            })
            .unwrap_or_default();
        // The other network is another account: the answer of the one before is no answer at all,
        // and the next read starts now rather than on the old answer's clock.
        if preferences.environment != self.environment {
            self.snapshot = None;
            self.last_started = None;
        }
        self.enabled = preferences.show_on_chart;
        self.environment = preferences.environment;

        self.poll();

        // The switch is off: nothing is read, and what was read is not drawn either.
        if !self.enabled || self.pending.is_some() {
            return;
        }
        let due = self
            .last_started
            .is_none_or(|started| started.elapsed() >= REFRESH);
        if !due {
            return;
        }
        self.start(ctx);
    }

    /// Ends a read that answered. A failure, no key included, drops the answer rather than keeping
    /// an older one: a chart never shows lines the account may no longer hold.
    fn poll(&mut self) {
        let answer = self.pending.as_mut().and_then(|pending| pending.poll());
        if let Some(answer) = answer {
            self.snapshot = answer.ok().map(Arc::new);
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| !pending.is_pending())
        {
            self.pending = None;
        }
    }

    /// Starts one read in the background. The platform's secret store is asked whether a key is
    /// saved, and `last_started` moves whether or not one is: that check costs once per [`REFRESH`]
    /// rather than once per frame.
    fn start(&mut self, ctx: &egui::Context) {
        self.last_started = Some(Instant::now());
        if !bybit_keys::configured() {
            return;
        }
        let Ok(client) = BybitReadClient::from_saved(self.environment) else {
            // No key after all: there is nothing to read.
            return;
        };
        self.pending = Some(work_queue::start(Some(ctx), move || {
            client.snapshot_cached(Instant::now(), false)
        }));
    }

    /// The levels one market has on the account: empty with the switch off, before the first
    /// answer, and for a market the account holds nothing on.
    pub(in crate::workspace) fn levels(
        &self,
        source: DataSource,
        symbol: &str,
    ) -> Vec<AccountLevel> {
        if !self.enabled {
            return Vec::new();
        }
        let Some(snapshot) = &self.snapshot else {
            return Vec::new();
        };
        bybit_levels::levels(snapshot, source, symbol)
    }

    /// The state after an answer, for the tests: no store and no read.
    #[cfg(test)]
    fn with(snapshot: AccountSnapshot, enabled: bool) -> Self {
        Self {
            enabled,
            snapshot: Some(Arc::new(snapshot)),
            ..Self::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::market::bybit_account::fixtures;
    use crate::service::market::bybit_account::{
        ApiKeyInfo, WalletBalance, parse_orders, parse_positions,
    };
    use crate::service::market::bybit_levels::LevelKind;

    fn account(positions: &str, orders: &str) -> AccountSnapshot {
        AccountSnapshot {
            environment: BybitEnvironment::Mainnet,
            wallet: WalletBalance::default(),
            positions: parse_positions(positions).expect("positions"),
            orders: parse_orders(orders).expect("orders"),
            api_key: ApiKeyInfo::default(),
            fetched_at_ms: 0,
        }
    }

    /// The account the fixtures hold: an open BTCUSDT long and a resting BTCUSDT limit.
    fn held() -> AccountSnapshot {
        account(fixtures::POSITIONS, fixtures::ORDERS)
    }

    #[test]
    fn the_switch_off_draws_no_level() {
        let charts = AccountOnCharts::with(held(), false);
        assert!(charts.levels(DataSource::Binance, "BTCUSDT").is_empty());
        assert!(charts.levels(DataSource::Bybit, "BTCUSDT").is_empty());
    }

    #[test]
    fn a_chart_gets_the_levels_of_its_own_market_only() {
        let charts = AccountOnCharts::with(held(), true);
        // The account holds nothing at all on these markets.
        assert!(charts.levels(DataSource::Binance, "SOLUSDT").is_empty());
        assert!(charts.levels(DataSource::Alpaca, "AAPL").is_empty());
        let btc = charts.levels(DataSource::Binance, "BTCUSDT");
        assert!(
            btc.iter()
                .any(|level| level.kind == LevelKind::Entry && level.price == 60_000.0),
            "{btc:?}"
        );
        assert!(
            btc.iter()
                .any(|level| level.kind == LevelKind::Limit && level.price == 59_000.0),
            "{btc:?}"
        );
        // An account holding nothing draws nothing, even on the market it could have held.
        let empty = account(fixtures::NO_POSITIONS, fixtures::NO_ORDERS);
        let nothing = AccountOnCharts::with(empty, true);
        assert!(nothing.levels(DataSource::Binance, "BTCUSDT").is_empty());
    }

    #[test]
    fn a_failed_read_draws_nothing() {
        let mut charts = AccountOnCharts::with(held(), true);
        // What a failed read leaves: no answer at all, so no chart keeps a line from before.
        charts.snapshot = None;
        assert!(charts.levels(DataSource::Binance, "BTCUSDT").is_empty());
        assert!(charts.levels(DataSource::Bybit, "BTCUSDT").is_empty());
    }
}
