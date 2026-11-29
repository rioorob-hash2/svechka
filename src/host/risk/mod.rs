//! What the risk calculator reads from the charts: the last market a chart tab in focus showed.
//!
//! The app publishes it (`app::tabs`) and the calculator's tab reads it, so "the price from the
//! chart" means the market the user was looking at, with the live quote the app already keeps for
//! it. A plain handle: clones share one slot.

use crate::model::InstrumentId;
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
pub struct ChartLink {
    last: Arc<Mutex<Option<InstrumentId>>>,
}

impl ChartLink {
    /// Notes the market of the chart tab in focus. A tab that is not a chart (the calculator
    /// itself, Portfolio) leaves the last market in place.
    pub fn set(&self, instrument: Option<InstrumentId>) {
        let Some(instrument) = instrument else {
            return;
        };
        if let Ok(mut last) = self.last.lock() {
            *last = Some(instrument);
        }
    }

    /// The market the last focused chart showed.
    pub fn get(&self) -> Option<InstrumentId> {
        self.last.lock().ok().and_then(|last| last.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::DataSource;

    #[test]
    fn the_last_chart_is_remembered_and_a_non_chart_keeps_it() {
        let link = ChartLink::default();
        assert_eq!(link.get(), None);
        let btc = InstrumentId::new(DataSource::Bybit, "BTCUSDT");
        link.set(Some(btc.clone()));
        assert_eq!(link.get(), Some(btc.clone()));
        link.set(None);
        assert_eq!(
            link.get(),
            Some(btc),
            "a tab with no chart does not clear it"
        );
    }
}
