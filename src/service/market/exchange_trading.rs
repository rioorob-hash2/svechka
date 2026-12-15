//! One trading face for every venue Svechka can send orders to.
//!
//! The ticket, the chart and the trade workspace describe an order with the shared shapes from
//! [`bybit_trading`] ([`TradeRequest`], [`TradingStop`], [`OrderAck`], [`Kind`]); this module lets
//! them ask whichever exchange the account page is set to, without naming its trader. Bybit and
//! Bitunix implement [`VenueTrader`]; Binance and OKX remain read-only account adapters.

use crate::service::market::bitunix_trading::BitunixTrader;
use crate::service::market::bybit_trading::{
    self, BybitTrader, OrderAck, TradeRequest, TradingStop,
};
use crate::service::market::venue_account::{AccountError, ApiKeyInfo, Network, Side, Venue};

/// What a venue can do with an order or a position from the trade panel.
pub trait VenueTrader: Send {
    /// The exchange this trader signs for.
    fn venue(&self) -> Venue;
    /// Checks the order against the key's permissions and the venue's rules without sending it.
    fn check(&self, request: &TradeRequest) -> Result<(), AccountError>;
    fn place(&self, request: &TradeRequest) -> Result<OrderAck, AccountError>;
    fn cancel(&self, symbol: &str, order_id: &str) -> Result<(), AccountError>;
    fn amend(&self, symbol: &str, order_id: &str, qty: f64, price: f64)
    -> Result<(), AccountError>;
    fn set_leverage(&self, symbol: &str, leverage: f64) -> Result<(), AccountError>;
    fn set_trading_stop(&self, stop: &TradingStop) -> Result<(), AccountError>;
    fn close_position(
        &self,
        symbol: &str,
        position_side: Side,
        qty: f64,
    ) -> Result<OrderAck, AccountError>;
}

/// The trader for the key saved for `venue` on `network`.
pub fn from_saved(venue: Venue, network: Network) -> Result<Box<dyn VenueTrader>, AccountError> {
    match venue {
        Venue::Bybit => Ok(Box::new(BybitTrader::from_saved(network)?)),
        Venue::Bitunix => Ok(Box::new(BitunixTrader::from_saved(network)?)),
        Venue::Binance | Venue::Okx => Err(AccountError::NotImplemented),
    }
}

/// Whether this account's key may send orders, as far as Svechka can tell. Bybit states the
/// permissions; Bitunix has no key-description endpoint, so its read-only account snapshot is the
/// only evidence and the exchange itself refuses an order the key may not place.
pub fn may_trade(venue: Venue, key: &ApiKeyInfo) -> bool {
    match venue {
        Venue::Bybit => bybit_trading::may_trade(key),
        Venue::Bitunix => !key.read_only,
        Venue::Binance | Venue::Okx => false,
    }
}

impl VenueTrader for BybitTrader {
    fn venue(&self) -> Venue {
        Venue::Bybit
    }

    fn check(&self, request: &TradeRequest) -> Result<(), AccountError> {
        BybitTrader::check(self, request)
    }

    fn place(&self, request: &TradeRequest) -> Result<OrderAck, AccountError> {
        BybitTrader::place(self, request)
    }

    fn cancel(&self, symbol: &str, order_id: &str) -> Result<(), AccountError> {
        BybitTrader::cancel(self, symbol, order_id)
    }

    fn amend(
        &self,
        symbol: &str,
        order_id: &str,
        qty: f64,
        price: f64,
    ) -> Result<(), AccountError> {
        BybitTrader::amend(self, symbol, order_id, qty, price)
    }

    fn set_leverage(&self, symbol: &str, leverage: f64) -> Result<(), AccountError> {
        BybitTrader::set_leverage(self, symbol, leverage)
    }

    fn set_trading_stop(&self, stop: &TradingStop) -> Result<(), AccountError> {
        BybitTrader::set_trading_stop(self, stop)
    }

    fn close_position(
        &self,
        symbol: &str,
        position_side: Side,
        qty: f64,
    ) -> Result<OrderAck, AccountError> {
        BybitTrader::close_position(self, symbol, position_side, qty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unsupported_venue_does_not_invent_a_trader() {
        match from_saved(Venue::Okx, Network::Mainnet) {
            Err(AccountError::NotImplemented) => {}
            Err(other) => panic!("unexpected refusal: {other}"),
            Ok(_) => panic!("OKX has no trader"),
        }
    }

    #[test]
    fn a_bitunix_snapshot_is_allowed_to_trade_while_a_bybit_read_only_key_is_not() {
        let unknown = ApiKeyInfo::default();
        assert!(may_trade(Venue::Bitunix, &unknown));
        assert!(!may_trade(Venue::Bybit, &unknown));
        assert!(!may_trade(Venue::Binance, &unknown));
    }
}
