//! A read-only view of one exchange account, whichever exchange it is: the balances, the open
//! positions, the working orders and what the saved key may do.
//!
//! The panel and the chart read only these types, so Bybit, Binance and OKX differ in their
//! adapters ([`bybit_account`], [`binance_account`], [`okx_account`]) and nowhere above them. An
//! adapter turns its own answer into an [`AccountSnapshot`]; nothing here sends an order: every
//! request behind a snapshot is a signed GET, and the trading layer is a separate subject.
//!
//! Answers are cached for [`CACHE_TTL`] per venue, network and key, because a panel that repaints
//! every frame must not ask an exchange every frame, and because the chart's copy of the account
//! must not cost a second request.
//!
//! [`bybit_account`]: crate::service::market::bybit_account
//! [`binance_account`]: crate::service::market::binance_account
//! [`okx_account`]: crate::service::market::okx_account

use crate::i18n::tr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long an answer is reused before it is asked for again.
pub const CACHE_TTL: Duration = Duration::from_secs(15);

/// Where the venue the panel shows is kept.
pub const VENUE_SETTING: &str = "account.venue";

/// Where the mainnet or testnet choice is kept (this computer only: a key belongs to one of them).
pub const NETWORK_SETTING: &str = "account.network";

// MARK: Venue

/// An exchange whose account Svechka can read.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum Venue {
    #[default]
    Bybit,
    Binance,
    Okx,
    Bitunix,
}

impl Venue {
    pub const ALL: [Self; 4] = [Self::Bybit, Self::Binance, Self::Okx, Self::Bitunix];

    /// The name the setting is saved under.
    pub fn name(self) -> &'static str {
        match self {
            Self::Bybit => "bybit",
            Self::Binance => "binance",
            Self::Okx => "okx",
            Self::Bitunix => "bitunix",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "bybit" => Some(Self::Bybit),
            "binance" => Some(Self::Binance),
            "okx" => Some(Self::Okx),
            "bitunix" => Some(Self::Bitunix),
            _ => None,
        }
    }

    /// The exchange's own name: a brand, and not translated.
    pub fn label(self) -> &'static str {
        match self {
            Self::Bybit => "Bybit",
            Self::Binance => "Binance",
            Self::Okx => "OKX",
            Self::Bitunix => "Bitunix",
        }
    }

    /// Whether this exchange's key carries a passphrase besides the key and its secret.
    pub fn needs_passphrase(self) -> bool {
        matches!(self, Self::Okx)
    }

    /// The networks this exchange has an account on, in the order a picker shows them. Bybit keeps
    /// a demo beside its testnet; the other two have only the real one and their testnet.
    pub fn networks(self) -> &'static [Network] {
        match self {
            Self::Bybit => &[Network::Mainnet, Network::Testnet, Network::Demo],
            Self::Binance | Self::Okx => &[Network::Mainnet, Network::Testnet],
            // Bitunix publishes one futures API host; no testnet or demo API is documented.
            Self::Bitunix => &[Network::Mainnet],
        }
    }

    /// Whether this exchange keeps an account on `network` at all.
    pub fn has(self, network: Network) -> bool {
        self.networks().contains(&network)
    }
}

/// Which account of an exchange is being read: the real one, the exchange's testnet, or Bybit's
/// demo trading. They are three accounts, three keys, and the panel reads one at a time.
///
/// Bybit's demo is not its testnet: the demo runs on the mainnet host and says so in a header, so
/// the address alone cannot tell them apart.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Network {
    #[default]
    Mainnet,
    Testnet,
    Demo,
}

impl Network {
    pub fn name(self) -> &'static str {
        match self {
            Self::Mainnet => "mainnet",
            Self::Testnet => "testnet",
            Self::Demo => "demo",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "mainnet" => Some(Self::Mainnet),
            "testnet" => Some(Self::Testnet),
            "demo" => Some(Self::Demo),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mainnet => tr!("Mainnet"),
            Self::Testnet => tr!("Testnet"),
            Self::Demo => tr!("Demo"),
        }
    }
}

// MARK: Types

/// Which way a position or an order goes. Exchanges spell it Buy/Sell or Long/Short; this is the
/// one spelling above them.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Side {
    #[default]
    Buy,
    Sell,
}

impl Side {
    /// The side a market's own word names: `Buy`/`LONG` and `Sell`/`SHORT`, in any case. Anything
    /// else reads as a sale, which is what an exchange's own "close" order is on a long.
    pub fn of(word: &str) -> Self {
        if word.eq_ignore_ascii_case("Buy") || word.eq_ignore_ascii_case("Long") {
            Self::Buy
        } else {
            Self::Sell
        }
    }

    pub fn is_long(self) -> bool {
        matches!(self, Self::Buy)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Buy => tr!("Buy"),
            Self::Sell => tr!("Sell"),
        }
    }

    /// The side a position of this direction is, as the panel names it.
    pub fn position_label(self) -> &'static str {
        match self {
            Self::Buy => tr!("Long"),
            Self::Sell => tr!("Short"),
        }
    }
}

/// One coin of the account.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CoinBalance {
    pub coin: String,
    pub wallet_balance: f64,
    pub equity: f64,
    pub usd_value: f64,
    /// What the exchange says may be withdrawn, when it says anything. A unified Bybit account
    /// sends an empty string, so the field is absent and [`Self::available`] works it out.
    pub available_to_withdraw: Option<f64>,
    /// What the exchange holds for working orders and positions of this coin.
    pub locked: f64,
}

impl CoinBalance {
    /// Whether the coin is worth a row: a zero balance of every kind is not.
    pub fn is_held(&self) -> bool {
        self.wallet_balance != 0.0 || self.equity != 0.0 || self.usd_value != 0.0
    }

    /// What the person can actually use: the withdrawable amount when the exchange names one, else
    /// what the balance holds beyond the part locked for orders. A zero in the place of a field the
    /// exchange never reports would be a lie about the whole table.
    pub fn available(&self) -> f64 {
        self.available_to_withdraw
            .unwrap_or_else(|| (self.wallet_balance - self.locked).max(0.0))
    }
}

/// The whole account: its totals and its coins.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WalletBalance {
    pub total_equity: f64,
    pub total_wallet_balance: f64,
    /// The exchange's own "available" total; absent when it reports none.
    pub total_available_balance: Option<f64>,
    pub coins: Vec<CoinBalance>,
}

/// A trade that ended: what it was, where it opened and closed, and what it made. The record the
/// exchange keeps after the position is gone, for the table of closed trades.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClosedPosition {
    pub symbol: String,
    pub side: Side,
    pub qty: f64,
    pub entry: f64,
    pub exit: f64,
    /// After every fee the exchange charged.
    pub profit: f64,
    /// When it closed, in seconds since the epoch.
    pub closed_at: i64,
}

/// One open position, as every exchange can describe it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Position {
    pub symbol: String,
    pub side: Side,
    pub size: f64,
    pub avg_price: f64,
    pub mark_price: f64,
    pub position_value: f64,
    pub unrealised_pnl: f64,
    pub leverage: f64,
    pub liq_price: f64,
    pub take_profit: f64,
    pub stop_loss: f64,
    /// How far behind the price the exchange follows a trailing stop, in the market's quote coin;
    /// zero when the position carries none. A distance, not a level: it moves with the market.
    pub trailing_stop: f64,
    pub created_time: i64,
    pub updated_time: i64,
}

impl Position {
    /// A closed position is on some exchanges' lists with a zero size.
    pub fn is_open(&self) -> bool {
        self.size != 0.0
    }

    pub fn side_label(&self) -> &'static str {
        self.side.position_label()
    }
}

/// Which market of the exchange an order works in. Bybit keeps the perpetuals and spot on one
/// endpoint and names the category in every answer (`linear`, `spot`), so an account's orders are
/// two lists that have to stay tellable apart: a spot order trades a coin and has no position to
/// close, while a perpetual's protects one.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum OrderCategory {
    /// A derivative: Bybit's `linear` perpetuals, Binance's USDⓈ-M futures, OKX's swaps.
    #[default]
    Linear,
    /// A trade of a coin itself; spot margin is this category with leverage, as Bybit has it.
    Spot,
}

impl OrderCategory {
    /// Both categories, in the order an account reads them.
    pub const ALL: [Self; 2] = [Self::Linear, Self::Spot];

    /// The word the exchange's API uses, and the one a request names.
    pub fn name(self) -> &'static str {
        match self {
            Self::Linear => "linear",
            Self::Spot => "spot",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "linear" => Some(Self::Linear),
            "spot" => Some(Self::Spot),
            _ => None,
        }
    }
}

/// One working order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OpenOrder {
    pub symbol: String,
    pub order_id: String,
    /// The client's own name for the order, as the sheet sent it (`orderLinkId` on Bybit); empty
    /// when the exchange does not report one.
    pub client_id: String,
    /// The market the order works in, as the exchange stated it for this order.
    pub category: OrderCategory,
    pub side: Side,
    /// `Limit`, `Market`, or the exchange's own word for a conditional order.
    pub order_type: String,
    /// `New`, `PartiallyFilled`, `Untriggered`, …
    pub order_status: String,
    /// `GTC`, `IOC`, `FOK`, `PostOnly`.
    pub time_in_force: String,
    pub qty: f64,
    pub price: f64,
    pub trigger_price: f64,
    pub take_profit: f64,
    pub stop_loss: f64,
    pub reduce_only: bool,
    /// Whether the exchange says this working order is its own trailing exit. Its trigger is the
    /// level the trailing stop would sit at, not a fixed price the chart can draw as a stop.
    pub trailing: bool,
    pub created_time: i64,
    pub updated_time: i64,
}

impl OpenOrder {
    pub fn side_label(&self) -> &'static str {
        self.side.label()
    }
}

/// What the key itself may do, as the exchange describes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ApiKeyInfo {
    pub id: String,
    pub note: String,
    /// A read-only key cannot trade: the safest kind for this panel.
    pub read_only: bool,
    /// The permission groups with at least one entry, sorted: `ContractTrade`, `Spot`, …
    pub permissions: Vec<String>,
    /// Whether the key is limited to some addresses (`["*"]` is every address).
    pub ip_whitelist: bool,
    /// The expiry's date part, empty for a key that does not expire.
    pub expiry: Option<String>,
}

/// Everything the panel shows, read in one go from one exchange.
#[derive(Clone, Debug, PartialEq)]
pub struct AccountSnapshot {
    pub venue: Venue,
    pub network: Network,
    pub wallet: WalletBalance,
    pub positions: Vec<Position>,
    pub orders: Vec<OpenOrder>,
    pub api_key: ApiKeyInfo,
    /// When these answers arrived (milliseconds since the epoch), for the panel's "updated" line.
    pub fetched_at_ms: i64,
}

impl AccountSnapshot {
    /// The positions worth a row.
    pub fn open_positions(&self) -> Vec<&Position> {
        self.positions
            .iter()
            .filter(|position| position.is_open())
            .collect()
    }

    pub fn held_coins(&self) -> Vec<&CoinBalance> {
        self.wallet
            .coins
            .iter()
            .filter(|coin| coin.is_held())
            .collect()
    }

    /// The sum of the open positions' unrealised P&L.
    pub fn unrealised_pnl(&self) -> f64 {
        self.positions
            .iter()
            .filter(|position| position.is_open())
            .map(|position| position.unrealised_pnl)
            .sum()
    }
}

// MARK: Errors

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AccountError {
    /// Nothing is saved in the Credential Manager for this exchange.
    NoKeys,
    /// HTTP 403: the exchange refuses the region (and a client that asks too often).
    Forbidden,
    /// A request the exchange understood and refused, with its own code and reason.
    Rejected {
        code: i64,
        message: String,
    },
    Network(String),
    /// An answer this app cannot read: a body that is not JSON, or one without what it needs.
    Data(String),
    /// A trading call: the layer exists, the trading does not.
    NotImplemented,
    /// A write this app will not send, and why: a key without the right permission, or
    /// numbers that could not make an order. Nothing left the machine.
    Refused(String),
}

impl std::fmt::Display for AccountError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoKeys => f.write_str(tr!("Add an API key for this exchange in Settings ▸ API keys.")),
            Self::Forbidden => f.write_str(tr!(
                "The exchange refused the request from this region (HTTP 403). It does not serve every country."
            )),
            Self::Rejected { code, message } => f.write_str(&tr!(
                "The exchange refused the request ({code}): {message}",
                code = code,
                message = message
            )),
            Self::Network(error) => f.write_str(&tr!(
                "The exchange could not be reached: {error}",
                error = error
            )),
            Self::Data(error) => f.write_str(&tr!(
                "The exchange sent an answer Svechka could not read: {error}",
                error = error
            )),
            Self::NotImplemented => f.write_str(tr!("Sending orders is not available yet.")),
            Self::Refused(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for AccountError {}

// MARK: The trait

/// One exchange's account, read-only. Made by [`client`], which reads the saved key.
pub trait ReadOnlyAccount: Send {
    fn venue(&self) -> Venue;

    fn network(&self) -> Network;

    /// The saved key as the interface shows it: its first and last four characters.
    fn key_mask(&self) -> String;

    /// Every read, or the first failure: a panel with half an account is worse than one error.
    fn snapshot(&self) -> Result<AccountSnapshot, AccountError>;

    /// The account's equity, for a page that needs one number rather than the whole account. The
    /// default reads the whole answer; an adapter that can ask for the wallet alone says so.
    fn equity(&self) -> Result<f64, AccountError> {
        Ok(self.snapshot()?.wallet.total_equity)
    }

    /// Trades that ended, when the exchange keeps a closed-position list. An exchange that does
    /// not answer it returns none rather than an error.
    fn closed_positions(&self) -> Result<Vec<ClosedPosition>, AccountError> {
        Ok(Vec::new())
    }

    /// The open positions alone, for a caller that polls them while an order fills. The default
    /// reads the whole account; an adapter with a cheaper positions call says so.
    fn positions(&self) -> Result<Vec<Position>, AccountError> {
        Ok(self.snapshot()?.positions)
    }
}

/// The client for the key saved for this exchange, or [`AccountError::NoKeys`] when nothing is
/// saved. This is the only way the interface makes one, so a request cannot be sent with an empty
/// key.
pub fn client(venue: Venue, network: Network) -> Result<Box<dyn ReadOnlyAccount>, AccountError> {
    if !venue.has(network) {
        return Err(AccountError::Refused(
            tr!(
                "{venue} has no account on this network.",
                venue = venue.label()
            )
            .to_owned(),
        ));
    }
    match venue {
        Venue::Bybit => Ok(Box::new(
            crate::service::market::bybit_account::BybitAccount::from_saved(network)?,
        )),
        Venue::Binance => Ok(Box::new(
            crate::service::market::binance_account::BinanceAccount::from_saved(network)?,
        )),
        Venue::Okx => Ok(Box::new(
            crate::service::market::okx_account::OkxAccount::from_saved(network)?,
        )),
        Venue::Bitunix => Ok(Box::new(
            crate::service::market::bitunix_account::BitunixAccount::from_saved(network)?,
        )),
    }
}

/// Whether a key is saved for this exchange, for anything that only needs to know (the panel's
/// empty state): attributes only, so it never prompts.
pub fn configured(venue: Venue, network: Network) -> bool {
    crate::service::keychain::exchange_keys::configured(venue, network)
}

/// A client for a key that is not saved yet: the key card's check asks about the pair that is
/// typed, before it is trusted with a slot.
pub fn client_for(
    venue: Venue,
    network: Network,
    credentials: crate::service::keychain::exchange_keys::ExchangeCredentials,
) -> Result<Box<dyn ReadOnlyAccount>, AccountError> {
    if !venue.has(network) {
        return Err(AccountError::Refused(
            tr!(
                "{venue} has no account on this network.",
                venue = venue.label()
            )
            .to_owned(),
        ));
    }
    if credentials.api_key.trim().is_empty() || credentials.api_secret.trim().is_empty() {
        return Err(AccountError::NoKeys);
    }
    match venue {
        Venue::Bybit => Ok(Box::new(
            crate::service::market::bybit_account::BybitAccount::new(
                network,
                credentials.api_key,
                credentials.api_secret,
            ),
        )),
        Venue::Binance => Ok(Box::new(
            crate::service::market::binance_account::BinanceAccount::new(
                network,
                credentials.api_key,
                credentials.api_secret,
            ),
        )),
        Venue::Okx => Ok(Box::new(
            crate::service::market::okx_account::OkxAccount::new(
                network,
                credentials.api_key,
                credentials.api_secret,
                credentials.passphrase,
            ),
        )),
        Venue::Bitunix => Ok(Box::new(
            crate::service::market::bitunix_account::BitunixAccount::new(
                network,
                credentials.api_key,
                credentials.api_secret,
            ),
        )),
    }
}

// MARK: Cache

struct Cached {
    venue: Venue,
    network: Network,
    /// A digest of the key: the account an answer belongs to, without keeping the key itself.
    key: String,
    at: Instant,
    snapshot: AccountSnapshot,
}

static CACHE: Mutex<Option<Cached>> = Mutex::new(None);

/// Whether an answer taken at `at` may still be shown at `now`.
fn is_fresh(at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(at) < CACHE_TTL
}

fn cached(venue: Venue, network: Network, key: &str, now: Instant) -> Option<AccountSnapshot> {
    let cache = CACHE.lock().ok()?;
    let entry = cache.as_ref()?;
    (entry.venue == venue
        && entry.network == network
        && entry.key == key
        && is_fresh(entry.at, now))
    .then(|| entry.snapshot.clone())
}

fn store(venue: Venue, network: Network, key: String, now: Instant, snapshot: &AccountSnapshot) {
    if let Ok(mut cache) = CACHE.lock() {
        *cache = Some(Cached {
            venue,
            network,
            key,
            at: now,
            snapshot: snapshot.clone(),
        });
    }
}

/// Drops the cached answer, so the next read asks the exchange (a key was saved or removed).
pub fn forget_cache() {
    if let Ok(mut cache) = CACHE.lock() {
        *cache = None;
    }
}

/// [`ReadOnlyAccount::snapshot`] through the cache: an answer younger than [`CACHE_TTL`] for the
/// same account and network is reused. `refresh` skips the cache (the Refresh button).
pub fn snapshot_cached(
    client: &dyn ReadOnlyAccount,
    now: Instant,
    refresh: bool,
) -> Result<AccountSnapshot, AccountError> {
    // The key's ends are what the trait exposes of the account, and what tells two accounts of one
    // exchange apart here: the answer is thrown away the moment another key is saved.
    let key = client.key_mask();
    if !refresh && let Some(hit) = cached(client.venue(), client.network(), &key, now) {
        return Ok(hit);
    }
    let snapshot = client.snapshot()?;
    store(client.venue(), client.network(), key, now, &snapshot);
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_venue_round_trips_through_its_setting() {
        for venue in Venue::ALL {
            assert_eq!(Venue::parse(venue.name()), Some(venue));
        }
        assert_eq!(Venue::parse(" OKX "), Some(Venue::Okx));
        assert_eq!(Venue::parse("kraken"), None);
        assert_eq!(Venue::default(), Venue::Bybit);
        assert!(Venue::Okx.needs_passphrase());
        assert!(!Venue::Binance.needs_passphrase());
    }

    #[test]
    fn the_network_round_trips_and_toggles() {
        for network in [Network::Mainnet, Network::Testnet, Network::Demo] {
            assert_eq!(Network::parse(network.name()), Some(network));
        }
        assert_eq!(Network::parse(" DEMO "), Some(Network::Demo));
        assert_eq!(Network::parse("paper"), None);
        // Every exchange has a mainnet; Bitunix documents only the production API host.
        for venue in Venue::ALL {
            assert!(venue.has(Network::Mainnet), "{venue:?}");
        }
        assert!(Venue::Bybit.has(Network::Testnet));
        assert!(Venue::Binance.has(Network::Testnet));
        assert!(Venue::Okx.has(Network::Testnet));
        assert!(!Venue::Bitunix.has(Network::Testnet));
        assert!(!Venue::Bitunix.has(Network::Demo));
        assert_eq!(Venue::Bitunix.networks().len(), 1);
        assert!(Venue::Bybit.has(Network::Demo));
        assert!(!Venue::Binance.has(Network::Demo));
        assert!(!Venue::Okx.has(Network::Demo));
        assert_eq!(Venue::Bybit.networks().len(), 3);
    }

    #[test]
    fn a_side_is_read_from_either_spelling() {
        for word in ["Buy", "buy", "LONG", "long"] {
            assert_eq!(Side::of(word), Side::Buy, "{word}");
        }
        for word in ["Sell", "SELL", "SHORT", "short"] {
            assert_eq!(Side::of(word), Side::Sell, "{word}");
        }
        assert_eq!(Side::Buy.position_label(), "Long");
        assert_eq!(Side::Sell.label(), "Sell");
    }

    #[test]
    fn an_order_category_round_trips_through_the_word_a_request_names() {
        for category in OrderCategory::ALL {
            assert_eq!(OrderCategory::parse(category.name()), Some(category));
        }
        assert_eq!(OrderCategory::parse(" SPOT "), Some(OrderCategory::Spot));
        assert_eq!(OrderCategory::parse("inverse"), None);
        // The perpetuals are what an account has been read as until spot was read too.
        assert_eq!(OrderCategory::default(), OrderCategory::Linear);
        assert_eq!(OpenOrder::default().category, OrderCategory::Linear);
    }

    #[test]
    fn a_coin_holds_what_the_exchange_does_not_lock() {
        let coin = CoinBalance {
            wallet_balance: 63.64,
            locked: 39.58,
            ..CoinBalance::default()
        };
        assert!((coin.available() - 24.06).abs() < 0.01);
        // Locked more than is held: nothing is free, and never a negative.
        assert_eq!(
            CoinBalance {
                wallet_balance: 1.0,
                locked: 2.0,
                ..CoinBalance::default()
            }
            .available(),
            0.0
        );
        // The exchange's own answer wins when it gives one.
        assert_eq!(
            CoinBalance {
                wallet_balance: 1.0,
                available_to_withdraw: Some(0.25),
                ..CoinBalance::default()
            }
            .available(),
            0.25
        );
    }

    #[test]
    fn an_answer_is_reused_for_fifteen_seconds() {
        let start = Instant::now();
        assert!(is_fresh(start, start));
        assert!(!is_fresh(start, start + CACHE_TTL));
    }

    /// An account that answers with one fixed snapshot, and counts what it was asked for.
    struct Fixed {
        snapshot: AccountSnapshot,
    }

    impl ReadOnlyAccount for Fixed {
        fn venue(&self) -> Venue {
            self.snapshot.venue
        }

        fn network(&self) -> Network {
            self.snapshot.network
        }

        fn key_mask(&self) -> String {
            "ABCD\u{2026}WXYZ".to_owned()
        }

        fn snapshot(&self) -> Result<AccountSnapshot, AccountError> {
            Ok(self.snapshot.clone())
        }
    }

    #[test]
    fn an_account_reports_the_equity_of_its_own_answer() {
        let snapshot = AccountSnapshot {
            venue: Venue::Okx,
            network: Network::Testnet,
            wallet: WalletBalance {
                total_equity: 1_234.5,
                ..WalletBalance::default()
            },
            positions: Vec::new(),
            orders: Vec::new(),
            api_key: ApiKeyInfo::default(),
            fetched_at_ms: 0,
        };
        let account = Fixed {
            snapshot: snapshot.clone(),
        };
        assert_eq!(account.equity(), Ok(1_234.5));
        // The panel's own reading is the same answer.
        assert_eq!(
            snapshot_cached(&account, Instant::now(), true),
            Ok(snapshot)
        );
    }
}
