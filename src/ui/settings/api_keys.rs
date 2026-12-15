//! Settings ▸ Alpaca, Settings ▸ Oanda and Settings ▸ CoinMarketCap: the API keys that unlock US
//! stock data, Oanda's forex and CFD markets, and raise the market-index rate limits. Pages over
//! the shared key stores; saving, removing and the connection tests happen here, since the stores
//! are process-wide, but every rule (what may be saved, what the status says) is a plain function
//! tested against in-memory stores.

use crate::i18n::tr;
use crate::model::DataSource;
use crate::model::market::oanda::OandaEnvironment;
use crate::service::ProviderError;
use crate::service::keychain::api_keys::{
    AlpacaCredentials, AlpacaCredentialsStore, CoinMarketCapKeyStore, CredentialPair,
    CredentialsStore, OandaCredentials, OandaCredentialsStore,
};
use crate::service::keychain::exchange_keys;
use crate::service::keychain::exchange_keys::{ExchangeCredentials, mask_key};
use crate::service::market::venue_account::{Network, Venue};
use crate::service::surfer::{self, SurferKeyStore, SurferLicenseState};
use crate::service::work_queue::{self, Pending};
use crate::ui::icons::{self, Icon};
use crate::ui::kit::loading::LoadingIndicator;
use crate::ui::kit::{Autosave, Tone, destructive_button, field, open_button};
use crate::ui::settings::brokers::step_row;
use crate::ui::settings::card::StatusMessage;
use crate::ui::settings::connection_test::ConnectionTest;
use crate::ui::settings::window::{card, section, status_message};
use crate::ui::{kit, theme};
use eframe::egui;

pub type AlpacaForm = CredentialForm<AlpacaCredentials>;
pub type OandaForm = CredentialForm<OandaCredentials>;

#[derive(Default)]
pub struct CredentialForm<C> {
    credentials: C,
    loaded: bool,
    is_saved: bool,
    /// What saving or removing last said.
    status: Option<StatusMessage>,
    /// A test of the credentials in the fields.
    test: ConnectionTest<C, Result<(), ProviderError>>,
    autosave: Autosave,
}

#[derive(Default)]
pub struct CmcForm {
    pub api_key: String,
    loaded: bool,
    pub configured: bool,
    /// What saving or removing last said.
    pub status: Option<StatusMessage>,
    /// A test of the saved key.
    test: ConnectionTest<(), Result<(), ProviderError>>,
    autosave: Autosave,
}

#[derive(Default)]
pub struct SurferForm {
    pub license: String,
    loaded: bool,
    pub configured: bool,
    pub status: Option<StatusMessage>,
    test: Option<Pending<Result<SurferLicenseState, String>>>,
    autosave: Autosave,
}

#[derive(Default)]
pub struct ApiKeysState {
    pub alpaca: AlpacaForm,
    pub oanda: OandaForm,
    pub cmc: CmcForm,
    pub surfer: SurferForm,
    /// One form per exchange, made the first time its card is drawn.
    exchanges: Vec<ExchangeForm>,
}

impl ApiKeysState {
    /// The card of one exchange, made the first time it is drawn. Its own switch says which
    /// network's key it edits, so one card holds both keys of an exchange without mixing them.
    pub fn exchange_form(&mut self, venue: Venue) -> &mut ExchangeForm {
        let index = match self.exchanges.iter().position(|form| form.venue == venue) {
            Some(index) => index,
            None => {
                self.exchanges.push(ExchangeForm::new(venue));
                self.exchanges.len() - 1
            }
        };
        &mut self.exchanges[index]
    }
}

pub trait CredentialFormCopy: CredentialPair + PartialEq + Send + 'static {
    const SOURCE: DataSource;
    fn saved_label() -> &'static str;
    fn removed_message() -> &'static str;
    fn remove_error(error: String) -> String;
}

impl CredentialFormCopy for AlpacaCredentials {
    const SOURCE: DataSource = DataSource::Alpaca;

    fn saved_label() -> &'static str {
        tr!("Keys saved")
    }

    fn removed_message() -> &'static str {
        tr!("Keys removed. Stock charts need keys to load.")
    }

    fn remove_error(error: String) -> String {
        tr!("Could not remove the keys: {error}", error = error)
    }
}

impl CredentialFormCopy for OandaCredentials {
    const SOURCE: DataSource = DataSource::Oanda;

    fn saved_label() -> &'static str {
        tr!("Credentials saved")
    }

    fn removed_message() -> &'static str {
        tr!("Credentials removed. Oanda charts need them to load.")
    }

    fn remove_error(error: String) -> String {
        tr!("Could not remove the credentials: {error}", error = error)
    }
}

impl<C: CredentialFormCopy> CredentialForm<C> {
    fn load(&mut self, store: &CredentialsStore<C>) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        self.is_saved = store.is_configured();
        if self.is_saved {
            self.credentials = store.credentials();
        }
    }

    fn can_save(&self) -> bool {
        self.credentials.is_configured()
    }

    fn badge(&self) -> (&'static str, Tone) {
        if self.is_saved {
            (C::saved_label(), Tone::Good)
        } else {
            (tr!("Not configured"), Tone::Neutral)
        }
    }

    fn save(&mut self, store: &CredentialsStore<C>) {
        self.status = Some(match store.save(&self.credentials) {
            Ok(()) => {
                self.is_saved = self.can_save();
                StatusMessage::saved_securely()
            }
            Err(error) => StatusMessage::error(tr!("Could not save: {error}", error = error.0)),
        });
    }

    fn save_if_due(&mut self, ctx: &egui::Context, store: &CredentialsStore<C>) {
        if self.autosave.due(ctx) && self.can_save() {
            self.save(store);
        }
    }

    fn is_testing(&self) -> bool {
        self.test.is_running()
    }

    fn start_test(
        &mut self,
        repaint: Option<&egui::Context>,
        test: impl FnOnce(C) -> Result<(), ProviderError> + Send + 'static,
    ) {
        self.status = None;
        let credentials = self.credentials.clone();
        let tested = credentials.clone();
        self.test.start(tested, || {
            work_queue::start_for(C::SOURCE, repaint, move || test(credentials))
        });
    }

    fn poll_test(&mut self) {
        self.test.follow(&self.credentials, connection_status);
    }

    /// The lines under the buttons: what the test of these credentials said, and what saving
    /// did.
    fn statuses(&self) -> impl Iterator<Item = &StatusMessage> {
        [self.test.answer(&self.credentials), self.status.as_ref()]
            .into_iter()
            .flatten()
    }

    fn remove(&mut self, store: &CredentialsStore<C>) {
        self.autosave.cancel();
        self.status = Some(match store.save(&C::default()) {
            Ok(()) => {
                self.credentials = C::default();
                self.is_saved = false;
                StatusMessage::ok(C::removed_message())
            }
            Err(error) => StatusMessage::error(C::remove_error(error.0)),
        });
    }
}

// MARK: CoinMarketCap rules

impl CmcForm {
    pub fn load(&mut self, store: &CoinMarketCapKeyStore) {
        if !self.loaded {
            self.loaded = true;
            self.configured = store.is_configured();
        }
    }

    pub fn can_save(&self) -> bool {
        !self.api_key.trim().is_empty()
    }

    pub fn is_testing(&self) -> bool {
        self.test.is_running()
    }

    pub fn badge(&self) -> (&'static str, Tone) {
        if self.configured {
            (tr!("API key configured"), Tone::Good)
        } else {
            (tr!("Public API mode"), Tone::Neutral)
        }
    }

    pub fn field_title(&self) -> &'static str {
        if self.configured {
            tr!("Replace API Key")
        } else {
            tr!("API Key")
        }
    }

    pub fn field_hint(&self) -> &'static str {
        if self.configured {
            crate::platform::credential_saved_hint()
        } else {
            crate::platform::credential_stored_hint()
        }
    }

    pub fn save(&mut self, store: &CoinMarketCapKeyStore) {
        self.test.forget();
        self.status = Some(match store.save(&self.api_key) {
            Ok(()) => {
                self.configured = true;
                self.api_key.clear();
                StatusMessage::saved_securely()
            }
            Err(error) => StatusMessage::error(tr!("Could not save: {error}", error = error.0)),
        });
    }

    pub fn remove(&mut self, store: &CoinMarketCapKeyStore) {
        self.test.forget();
        self.status = Some(match store.remove() {
            Ok(()) => {
                self.api_key.clear();
                self.configured = false;
                StatusMessage::ok(tr!("Key removed. Public API mode is active."))
            }
            Err(error) => {
                StatusMessage::error(tr!("Could not remove the key: {error}", error = error.0))
            }
        });
    }

    /// Runs `test` on a worker that may wait on the user (it reads the saved key, which may
    /// prompt); `poll_test` picks up the answer.
    pub fn start_test(
        &mut self,
        repaint: Option<&egui::Context>,
        test: impl FnOnce() -> Result<(), ProviderError> + Send + 'static,
    ) {
        self.status = None;
        self.test
            .start((), || work_queue::SNAPSHOTS.start(repaint, test));
    }

    /// Takes the connection test's answer when it has arrived.
    pub fn poll_test(&mut self) {
        self.test.follow(&(), connection_status);
    }

    /// The lines under the buttons: what the test said, and what saving did.
    pub fn statuses(&self) -> impl Iterator<Item = &StatusMessage> {
        [self.test.answer(&()), self.status.as_ref()]
            .into_iter()
            .flatten()
    }
}

// MARK: Surfer rules

impl SurferForm {
    pub fn load(&mut self, store: &SurferKeyStore) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        self.configured = store.is_configured();
        if self.configured
            && let Some(license) = store.license()
        {
            self.license = license;
        }
    }

    pub fn can_save(&self) -> bool {
        !self.license.trim().is_empty()
    }

    pub fn is_testing(&self) -> bool {
        self.test.is_some()
    }

    pub fn badge(&self) -> (&'static str, Tone) {
        if self.configured {
            (tr!("Active"), Tone::Good)
        } else {
            (tr!("Inactive"), Tone::Neutral)
        }
    }

    pub fn save(&mut self, store: &SurferKeyStore) {
        let trimmed = self.license.trim();
        self.status = Some(match store.save(trimmed) {
            Ok(()) => {
                self.configured = !trimmed.is_empty();
                StatusMessage::saved_securely()
            }
            Err(error) => StatusMessage::error(tr!("Could not save: {error}", error = error.0)),
        });
    }

    pub fn remove(&mut self, store: &SurferKeyStore) {
        self.status = Some(match store.remove() {
            Ok(()) => {
                self.license.clear();
                self.configured = false;
                StatusMessage::ok(tr!("License removed. Basic RSI mode is active."))
            }
            Err(error) => StatusMessage::error(tr!(
                "Could not remove the license: {error}",
                error = error.0
            )),
        });
    }

    pub fn start_test(&mut self, ctx: Option<&egui::Context>, store: &SurferKeyStore) {
        self.save(store);
        self.start_test_with(ctx, |lic| surfer::test_connection(&lic));
    }

    pub fn start_test_with(
        &mut self,
        ctx: Option<&egui::Context>,
        test: impl FnOnce(String) -> Result<SurferLicenseState, String> + Send + 'static,
    ) {
        if self.test.is_some() {
            return;
        }
        self.status = None;
        let license = self.license.trim().to_string();
        self.test = Some(work_queue::SNAPSHOTS.start(ctx, move || test(license)));
    }

    pub fn poll_test(&mut self, store: &SurferKeyStore) {
        let Some(pending) = &mut self.test else {
            return;
        };
        let Some(outcome) =
            pending.poll_or(|| Err(tr!("The connection test stopped unexpectedly.").to_string()))
        else {
            return;
        };
        self.test = None;
        self.status = Some(match outcome {
            Ok(state) => {
                if state.success && state.error.is_none() {
                    self.save(store);
                    self.configured = true;
                    let end_date = state.end_date.as_deref().unwrap_or("—");
                    let nickname = state.nickname.as_deref().unwrap_or("—");
                    StatusMessage::ok(tr!(
                        "License active until {end_date} (User: {nickname})",
                        end_date = end_date,
                        nickname = nickname
                    ))
                } else {
                    let err = state
                        .error
                        .unwrap_or_else(|| tr!("License verification failed").to_string());
                    StatusMessage::error(err)
                }
            }
            Err(error) => StatusMessage::error(error),
        });
    }
}

/// What a finished connection test says under its button (`None`: its job ended without answering).
fn connection_status(outcome: Option<Result<(), ProviderError>>) -> StatusMessage {
    match outcome {
        Some(Ok(())) => StatusMessage::ok(tr!("Connection successful.")),
        Some(Err(error)) => StatusMessage::error(error.to_string()),
        None => StatusMessage::error(tr!("The connection test stopped unexpectedly.")),
    }
}

// MARK: Views

/// A link with a leading "open" glyph: gray and underlined, as every link is.
pub(crate) fn link(ui: &mut egui::Ui, label: &str, url: &str) {
    let response = ui
        .horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            icons::inline(ui, Icon::ArrowUpRightSquare, 12.0, theme::text_secondary());
            ui.add(
                egui::Label::new(
                    kit::text(
                        label,
                        kit::size::BODY,
                        kit::REGULAR,
                        theme::text_secondary(),
                    )
                    .underline(),
                )
                .sense(egui::Sense::click()),
            )
        })
        .inner
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(url);
    if response.clicked() {
        ui.ctx().open_url(egui::OpenUrl::new_tab(url));
    }
}

pub fn alpaca_body(ui: &mut egui::Ui, state: &mut ApiKeysState, store: &AlpacaCredentialsStore) {
    let form = &mut state.alpaca;
    form.load(store);
    form.poll_test();
    if form.is_testing() {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(150));
    }
    let (text, tone) = form.badge();
    kit::status_badge(ui, text, tone);
    ui.add_space(18.0);
    section(ui, tr!("API credentials"), None, |ui| {
        card(ui, |ui| {
            ui.vertical(|ui| {
                let key_id = field(
                    ui,
                    "alpaca-key-id",
                    tr!("API Key ID"),
                    None,
                    "PK…",
                    &mut form.credentials.key_id,
                    false,
                );
                form.autosave.watch(&key_id, false);
                ui.add_space(12.0);
                let secret = field(
                    ui,
                    "alpaca-secret",
                    tr!("Secret Key"),
                    Some(crate::platform::credential_stored_hint()),
                    "",
                    &mut form.credentials.secret_key,
                    true,
                );
                form.autosave.watch(&secret, true);
            });
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                if form.is_testing() {
                    ui.add(LoadingIndicator::new().size(14.0));
                } else if kit::sheet_button(ui, tr!("Test Connection"), false, form.can_save())
                    .clicked()
                {
                    form.start_test(Some(ui.ctx()), |keys| {
                        crate::service::alpaca_test_connection(&keys.key_id, &keys.secret_key)
                    });
                }
                if form.is_saved && destructive_button(ui, tr!("Remove Keys")).clicked() {
                    form.remove(store);
                }
            });
        });
        for status in form.statuses() {
            ui.add_space(8.0);
            status_message(ui, &status.text(), status.is_error);
        }
    });
    // Both keys are needed, so nothing is saved until both are there.
    form.save_if_due(ui.ctx(), store);
    section(ui, tr!("Getting your keys"), None, |ui| {
        card(ui, |ui| {
            step_row(ui, 1, tr!("Create a free Alpaca account."));
            step_row(
                ui,
                2,
                tr!("Open the API Keys section of the dashboard and generate a key."),
            );
            step_row(
                ui,
                3,
                tr!("Copy both values here. Alpaca only shows the secret once."),
            );
            link(
                ui,
                tr!("Open the Alpaca dashboard"),
                "https://app.alpaca.markets/",
            );
        });
    });
}

pub fn oanda_body(ui: &mut egui::Ui, state: &mut ApiKeysState, store: &OandaCredentialsStore) {
    let form = &mut state.oanda;
    form.load(store);
    form.poll_test();
    if form.is_testing() {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(150));
    }
    let (text, tone) = form.badge();
    kit::status_badge(ui, text, tone);
    ui.add_space(18.0);
    section(ui, tr!("API credentials"), None, |ui| {
        card(ui, |ui| {
            ui.vertical(|ui| {
                kit::field_title(ui, tr!("Environment"));
                let chosen = form.credentials.environment;
                kit::segmented(
                    ui,
                    egui::Id::new("oanda-environment"),
                    &OandaEnvironment::ALL.map(|environment| (environment, environment.label())),
                    &mut form.credentials.environment,
                );
                if form.credentials.environment != chosen {
                    form.autosave.touch();
                }
                kit::field_hint(
                    ui,
                    tr!("An access token works only in the environment it was generated in."),
                );
                ui.add_space(12.0);
                let account_id = field(
                    ui,
                    "oanda-account-id",
                    tr!("Account ID"),
                    None,
                    match form.credentials.environment {
                        OandaEnvironment::Live => "001-…",
                        OandaEnvironment::Practice => "101-…",
                    },
                    &mut form.credentials.account_id,
                    false,
                );
                form.autosave.watch(&account_id, false);
                ui.add_space(12.0);
                let token = field(
                    ui,
                    "oanda-access-token",
                    tr!("Access Token"),
                    Some(crate::platform::credential_stored_hint()),
                    "",
                    &mut form.credentials.access_token,
                    true,
                );
                form.autosave.watch(&token, true);
            });
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                if form.is_testing() {
                    ui.add(LoadingIndicator::new().size(14.0));
                } else if kit::sheet_button(ui, tr!("Test Connection"), false, form.can_save())
                    .clicked()
                {
                    form.start_test(Some(ui.ctx()), |login| {
                        crate::service::oanda_test_connection(&login)
                    });
                }
                if form.is_saved && destructive_button(ui, tr!("Remove Credentials")).clicked() {
                    form.remove(store);
                }
            });
        });
        for status in form.statuses() {
            ui.add_space(8.0);
            status_message(ui, &status.text(), status.is_error);
        }
    });
    // Both fields are needed, so nothing is saved until both are there.
    form.save_if_due(ui.ctx(), store);
    section(ui, tr!("Getting your credentials"), None, |ui| {
        card(ui, |ui| {
            step_row(ui, 1, tr!("Create an Oanda account."));
            step_row(
                ui,
                2,
                tr!("In Account Management, open Personal Access Tokens and generate a token."),
            );
            step_row(
                ui,
                3,
                tr!("Copy the account ID and the token here. Oanda only shows the token once."),
            );
            link(
                ui,
                tr!("Open the Oanda API documentation"),
                "https://developer.oanda.com/",
            );
        });
    });
}

pub fn coinmarketcap_body(
    ui: &mut egui::Ui,
    state: &mut ApiKeysState,
    store: &CoinMarketCapKeyStore,
) {
    let form = &mut state.cmc;
    form.load(store);
    form.poll_test();
    if form.is_testing() {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(150));
    }
    let (text, tone) = form.badge();
    kit::status_badge(ui, text, tone);
    ui.add_space(18.0);
    let (title, hint) = (form.field_title(), form.field_hint());
    section(ui, tr!("API access"), None, |ui| {
        card(ui, |ui| {
            ui.vertical(|ui| {
                let key = field(
                    ui,
                    "cmc-key",
                    title,
                    Some(hint),
                    "",
                    &mut form.api_key,
                    true,
                );
                form.autosave.watch(&key, true);
            });
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                if form.is_testing() {
                    ui.add(LoadingIndicator::new().size(14.0));
                } else if kit::sheet_button(ui, tr!("Test Connection"), false, true).clicked() {
                    form.start_test(Some(ui.ctx()), crate::service::market::cmc::test_connection);
                }
                open_button(
                    ui,
                    tr!("Get API Key"),
                    "https://pro.coinmarketcap.com/signup/",
                );
                if form.configured && destructive_button(ui, tr!("Remove Key")).clicked() {
                    form.remove(store);
                    form.autosave.cancel();
                }
            });
        });
        for status in form.statuses() {
            ui.add_space(8.0);
            status_message(ui, &status.text(), status.is_error);
        }
    });
    if form.autosave.due(ui.ctx()) && form.can_save() {
        form.save(store);
    }
    kit::notice_card(
        ui,
        Icon::InfoCircle,
        theme::text_secondary(),
        tr!("A key is optional"),
        Some(tr!(
            "CoinMarketCap works without an API key. Adding one gives Svechka higher API rate limits."
        )),
        None,
    );
}

// MARK: Exchange keys

/// One exchange's key: the fields it needs, saved together, and the saved key's ends shown back so
/// a person can tell which key is in use. The key is for reading an account; nothing here trades.
///
/// OKX asks for a passphrase beside the key and its secret; the others have none, and the field is
/// not shown for them. A venue's form keeps its venue, so a card drawn twice a frame saves into the
/// same exchange it belongs to.
pub struct ExchangeForm {
    venue: Venue,
    /// The network whose item this card reads and writes.
    network: Network,
    pub api_key: String,
    pub api_secret: String,
    pub passphrase: String,
    loaded: bool,
    pub configured: bool,
    /// The saved key's first and last four characters, never the key.
    mask: String,
    pub status: Option<StatusMessage>,
    /// The check in flight, and what it answered: the exchange's own verdict on this key.
    checking: Option<Pending<Result<(String, bool, bool), String>>>,
}

impl ExchangeForm {
    fn new(venue: Venue) -> Self {
        Self {
            venue,
            network: Network::default(),
            api_key: String::new(),
            api_secret: String::new(),
            passphrase: String::new(),
            loaded: false,
            configured: false,
            mask: String::new(),
            status: None,
            checking: None,
        }
    }

    /// Reads the key saved for the network this card shows, once per network.
    pub fn load(&mut self) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        self.read_saved();
    }

    /// The card's network switch was used: the other network is another account, another key.
    pub fn set_network(&mut self, network: Network) {
        if self.network == network {
            return;
        }
        self.network = network;
        self.status = None;
        self.read_saved();
    }

    fn read_saved(&mut self) {
        // The same question the account panel asks, so the card can never say "no key" about a
        // key that a read would use: a mainnet key saved before the networks had their own items
        // is still the mainnet key.
        self.configured = exchange_keys::configured(self.venue, self.network);
        self.mask = exchange_keys::credentials(self.venue, self.network)
            .map(|saved| mask_key(&saved.api_key))
            .unwrap_or_default();
    }

    /// A key is saved only whole: every field the exchange needs is filled.
    pub fn can_save(&self) -> bool {
        !self.api_key.trim().is_empty()
            && !self.api_secret.trim().is_empty()
            && (!self.venue.needs_passphrase() || !self.passphrase.trim().is_empty())
    }

    pub fn badge(&self) -> (&'static str, Tone) {
        if self.configured {
            (tr!("Key saved"), Tone::Good)
        } else {
            (tr!("No key"), Tone::Neutral)
        }
    }

    /// The line under the badge: which key is saved, by its ends.
    pub fn saved_key(&self) -> String {
        if self.configured && !self.mask.is_empty() {
            tr!("Saved key {mask}", mask = self.mask).to_owned()
        } else {
            tr!("No key is saved yet.").to_owned()
        }
    }

    pub fn save(&mut self) {
        let store = exchange_keys::store(self.venue, self.network);
        let key = ExchangeCredentials {
            api_key: self.api_key.clone(),
            api_secret: self.api_secret.clone(),
            passphrase: self.passphrase.clone(),
        };
        self.status = Some(match store.save(&key) {
            Ok(()) => {
                // The account tab must not show the previous key's balance.
                crate::service::market::venue_account::forget_cache();
                self.mask = mask_key(&key.api_key);
                self.configured = true;
                // A secret does not sit in a field once it is saved.
                self.api_key.clear();
                self.api_secret.clear();
                self.passphrase.clear();
                StatusMessage::saved_securely()
            }
            Err(error) => StatusMessage::error(tr!("Could not save: {error}", error = error.0)),
        });
    }

    /// Asks the exchange whether this key works at all, and whether it may trade. A key that
    /// cannot answer is the mistake a person makes most often, and the panel's error comes too
    /// late: here the exchange's own words are one press away.
    pub fn check(&mut self, ctx: &egui::Context) {
        let venue = self.venue;
        let network = self.network;
        // A pair that is typed but not saved is exactly what a person wants checked: the check
        // reads it, so pressing it before "Save Key" answers about the right key.
        let typed = self.can_save().then(|| ExchangeCredentials {
            api_key: self.api_key.trim().to_owned(),
            api_secret: self.api_secret.trim().to_owned(),
            passphrase: self.passphrase.trim().to_owned(),
        });
        self.checking = Some(work_queue::start(Some(ctx), move || {
            let client = match typed {
                Some(credentials) => {
                    crate::service::market::venue_account::client_for(venue, network, credentials)
                }
                None => crate::service::market::venue_account::client(venue, network),
            }
            .map_err(|error| error.to_string())?;
            let snapshot = client.snapshot().map_err(|error| error.to_string())?;
            let key = snapshot.api_key;
            let bitunix = venue == Venue::Bitunix;
            let can_trade = key
                .permissions
                .iter()
                .any(|group| group == crate::service::market::bybit_trading::TRADE_PERMISSION);
            Ok((
                key.permissions.join(", "),
                key.read_only || !can_trade,
                bitunix,
            ))
        }));
    }

    /// Ends the check that answered, if any.
    fn poll_check(&mut self) {
        let Some(answer) = self.checking.as_mut().and_then(|pending| pending.poll()) else {
            return;
        };
        self.checking = None;
        // Two whole sentences each, never one assembled from pieces: the catalogue keeps them.
        self.status = Some(match answer {
            Ok((_, _, true)) => StatusMessage::ok(
                tr!(
                    "The key works. Bitunix does not report key permissions over the API: make sure the key has Trade permission and no withdrawal or transfer permission."
                )
                .to_owned(),
            ),
            Ok((permissions, read_only, false)) if read_only => {
                StatusMessage::error(if permissions.is_empty() {
                    tr!(
                        "The key works, but it may not trade: make a key with the trade permission."
                    )
                    .to_owned()
                } else {
                    tr!(
                        "The key works, but it may not trade (permissions: {permissions}): make a key with the trade permission.",
                        permissions = permissions
                    )
                })
            }
            Ok((permissions, _, false)) => StatusMessage::ok(if permissions.is_empty() {
                tr!("The key works and may trade.").to_owned()
            } else {
                tr!(
                    "The key works and may trade (permissions: {permissions}).",
                    permissions = permissions
                )
            }),
            Err(error) => {
                StatusMessage::error(tr!("The key does not work: {error}", error = error))
            }
        });
    }

    pub fn remove(&mut self) {
        let store = exchange_keys::store(self.venue, self.network);
        self.status = Some(match store.save(&ExchangeCredentials::default()) {
            Ok(()) => {
                crate::service::market::venue_account::forget_cache();
                self.mask.clear();
                self.configured = false;
                StatusMessage::ok(tr!(
                    "{venue} key removed. Its account page is empty until a key is added.",
                    venue = self.venue.label()
                ))
            }
            Err(error) => {
                StatusMessage::error(tr!("Could not remove the key: {error}", error = error.0))
            }
        });
    }
}

/// How many characters an exchange's key id has. Bybit and OKX hand out eighteen; Binance,
/// twenty-four. The card only uses it to spot a copy that lost or gained a character.
fn expected_key_length(venue: Venue) -> Option<usize> {
    match venue {
        Venue::Bybit | Venue::Okx => Some(18),
        Venue::Binance => Some(24),
        // Bitunix does not publish a key length, so there is no copy warning to give.
        Venue::Bitunix => None,
    }
}

/// One exchange's card: its key fields, the buttons, and the note about what the key may do.
pub fn exchange_body(ui: &mut egui::Ui, state: &mut ApiKeysState, venue: Venue) {
    let form = state.exchange_form(venue);
    form.load();
    form.poll_check();
    // A switch of its own: the mainnet key and the testnet key are two keys of two accounts.
    let mut network = form.network;
    let networks: Vec<(Network, &'static str)> = venue
        .networks()
        .iter()
        .map(|&network| (network, network.label()))
        .collect();
    ui.horizontal(|ui| {
        kit::segmented(
            ui,
            egui::Id::new(("exchange-network", venue.name())),
            &networks,
            &mut network,
        );
    });
    form.set_network(network);
    ui.add_space(8.0);
    let (text, tone) = form.badge();
    kit::status_badge(ui, text, tone);
    ui.add_space(6.0);
    ui.label(kit::text(
        form.saved_key(),
        kit::size::CAPTION + 0.5,
        kit::REGULAR,
        theme::text_secondary(),
    ));
    ui.add_space(14.0);
    // The card's title is the exchange's own name, and the section it sits in is drawn by the page.
    // The card says which account's key it holds: a testnet key is not the mainnet one.
    let title = format!("{} · {}", venue.label(), form.network.label());
    section(ui, &title, None, |ui| {
        card(ui, |ui| {
            ui.vertical(|ui| {
                let key_id = format!("{}-api-key", venue.name());
                field(
                    ui,
                    &key_id,
                    tr!("API Key"),
                    Some(crate::platform::credential_stored_hint()),
                    "",
                    &mut form.api_key,
                    false,
                );
                // A key id is a fixed length per exchange, and the mistake a person makes is a
                // character lost or gained in the copy: say so while the field is still open.
                if let Some(expected) = expected_key_length(venue) {
                    let typed = form.api_key.trim().chars().count();
                    if typed > 0 && typed != expected {
                        ui.add_space(4.0);
                        ui.label(kit::text(
                            tr!(
                                "A key of this exchange has {expected} characters; this one has {typed}.",
                                expected = expected,
                                typed = typed
                            ),
                            kit::size::CAPTION,
                            kit::REGULAR,
                            theme::ORANGE,
                        ));
                    }
                }
                let secret_id = format!("{}-api-secret", venue.name());
                field(
                    ui,
                    &secret_id,
                    tr!("API Secret"),
                    Some(tr!(
                        "Shown once when the key is created; Svechka keeps it in the system's secure storage and never shows it."
                    )),
                    "",
                    &mut form.api_secret,
                    true,
                );
                if venue.needs_passphrase() {
                    let passphrase_id = format!("{}-api-passphrase", venue.name());
                    field(
                        ui,
                        &passphrase_id,
                        tr!("Passphrase"),
                        Some(tr!(
                            "The passphrase chosen when the key was created; OKX asks for it with every request."
                        )),
                        "",
                        &mut form.passphrase,
                        true,
                    );
                }
            });
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                if kit::sheet_button(ui, tr!("Save Key"), true, form.can_save()).clicked() {
                    form.save();
                }
                if form.configured
                    && kit::sheet_button(ui, tr!("Check the key"), false, form.checking.is_none())
                        .clicked()
                {
                    form.check(ui.ctx());
                }
                if form.configured && destructive_button(ui, tr!("Remove Key")).clicked() {
                    form.remove();
                }
            });
        });
        if let Some(status) = &form.status {
            ui.add_space(8.0);
            status_message(ui, &status.text(), status.is_error);
        }
    });
    if matches!(venue, Venue::Bybit | Venue::Bitunix) {
        kit::notice_card(
            ui,
            Icon::InfoCircle,
            theme::text_secondary(),
            tr!("Trading access"),
            Some(tr!(
                "The key is checked by reading the account. Give it Trade permission and no withdrawal or transfer permission; Svechka never moves funds out of the exchange."
            )),
            None,
        );
    } else {
        kit::notice_card(
            ui,
            Icon::InfoCircle,
            theme::text_secondary(),
            tr!("Read-only access"),
            Some(tr!(
                "Svechka reads the balance, the positions and the open orders. Give the key no trading permission and no withdrawal permission; the panel shows which permissions it carries."
            )),
            None,
        );
    }
    ui.add_space(6.0);
    let documentation = tr!("Open the {venue} API documentation", venue = venue.label());
    open_button(
        ui,
        &documentation,
        match venue {
            Venue::Bybit => "https://bybit-exchange.github.io/docs/v5/guide",
            Venue::Binance => {
                "https://developers.binance.com/docs/derivatives/usds-margined-futures/account"
            }
            Venue::Okx => "https://www.okx.com/docs-v5/en/",
            Venue::Bitunix => "https://openapidoc.bitunix.com/",
        },
    );
}

pub fn surfer_body(ui: &mut egui::Ui, state: &mut ApiKeysState, store: &SurferKeyStore) {
    let form = &mut state.surfer;
    form.load(store);
    form.poll_test(store);
    if form.is_testing() {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(150));
    }
    let (text, tone) = form.badge();
    kit::status_badge(ui, text, tone);
    ui.add_space(18.0);
    section(ui, tr!("Surfer License"), None, |ui| {
        card(ui, |ui| {
            ui.vertical(|ui| {
                let hint = if form.configured {
                    crate::platform::credential_saved_hint()
                } else {
                    crate::platform::credential_stored_hint()
                };
                let key = field(
                    ui,
                    "surfer-key",
                    tr!("License Key"),
                    Some(hint),
                    "CS-...",
                    &mut form.license,
                    false,
                );
                form.autosave.watch(&key, true);
            });
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                if form.is_testing() {
                    ui.add(LoadingIndicator::new().size(14.0));
                } else if kit::sheet_button(ui, tr!("Test Connection"), false, form.can_save())
                    .clicked()
                {
                    form.start_test(Some(ui.ctx()), store);
                }
                if form.configured && destructive_button(ui, tr!("Remove License")).clicked() {
                    form.remove(store);
                    form.autosave.cancel();
                }
            });
        });
        if let Some(status) = &form.status {
            ui.add_space(8.0);
            status_message(ui, &status.text(), status.is_error);
        }
    });
    if form.autosave.due(ui.ctx()) && form.can_save() {
        form.save(store);
    }
    kit::notice_card(
        ui,
        Icon::InfoCircle,
        theme::text_secondary(),
        tr!("About Surfer PRO"),
        Some(tr!(
            "Without a license, the [Surfer] RSI indicator operates in basic mode (RSI + Stochastic + ATR). A valid license unlocks Clouds (MRC), MTF Background, Extra Signals, and Divergence Validation."
        )),
        None,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::keychain::api_keys::MemoryBackend;
    use std::time::{Duration, Instant};

    fn alpaca_store() -> AlpacaCredentialsStore {
        AlpacaCredentialsStore::with_backend(Box::new(MemoryBackend::default()))
    }

    fn cmc_store() -> CoinMarketCapKeyStore {
        CoinMarketCapKeyStore::with_backend(Box::new(MemoryBackend::default()))
    }

    fn oanda_store() -> OandaCredentialsStore {
        OandaCredentialsStore::with_backend(Box::new(MemoryBackend::default()))
    }

    #[test]
    fn alpaca_saves_only_with_both_fields_and_reports_it() {
        let store = alpaca_store();
        let mut form = AlpacaForm::default();
        form.load(&store);
        assert_eq!(form.badge(), ("Not configured", Tone::Neutral));
        assert!(!form.can_save());
        form.credentials.key_id = " PK1 ".into();
        assert!(!form.can_save(), "the secret is missing too");
        form.credentials.secret_key = "S1".into();
        assert!(form.can_save());
        form.save(&store);
        assert_eq!(form.status, Some(StatusMessage::saved_securely()));
        assert_eq!(form.badge(), ("Keys saved", Tone::Good));
        assert_eq!(store.credentials().key_id, "PK1", "saved trimmed");
    }

    #[test]
    fn alpaca_loads_saved_keys_into_the_fields_once_and_can_remove_them() {
        let store = alpaca_store();
        store
            .save(&AlpacaCredentials {
                key_id: "PK9".into(),
                secret_key: "S9".into(),
            })
            .unwrap();
        let mut form = AlpacaForm::default();
        form.load(&store);
        assert!(form.is_saved);
        assert_eq!(
            (
                form.credentials.key_id.as_str(),
                form.credentials.secret_key.as_str()
            ),
            ("PK9", "S9")
        );
        form.credentials.key_id = "typed".into();
        form.load(&store);
        assert_eq!(
            form.credentials.key_id, "typed",
            "a second load does not overwrite edits"
        );
        form.remove(&store);
        assert!(
            !form.is_saved
                && form.credentials.key_id.is_empty()
                && form.credentials.secret_key.is_empty()
        );
        assert_eq!(
            form.status,
            Some(StatusMessage::ok(
                "Keys removed. Stock charts need keys to load."
            ))
        );
        assert!(!store.is_configured());
    }

    #[test]
    fn oanda_saves_only_with_both_fields_and_loads_them_back_once() {
        let store = oanda_store();
        let mut form = OandaForm::default();
        form.load(&store);
        assert_eq!(form.badge(), ("Not configured", Tone::Neutral));
        assert!(!form.can_save());
        form.credentials.account_id = " 001-001 ".into();
        assert!(!form.can_save(), "the token is missing too");
        form.credentials.access_token = "tok".into();
        form.credentials.environment = OandaEnvironment::Practice;
        assert!(form.can_save());
        form.save(&store);
        assert_eq!(form.status, Some(StatusMessage::saved_securely()));
        assert_eq!(form.badge(), ("Credentials saved", Tone::Good));
        assert_eq!(store.credentials().account_id, "001-001", "saved trimmed");

        let mut reloaded = OandaForm::default();
        reloaded.load(&store);
        assert!(reloaded.is_saved);
        assert_eq!(reloaded.credentials.environment, OandaEnvironment::Practice);
        assert_eq!(
            (
                reloaded.credentials.account_id.as_str(),
                reloaded.credentials.access_token.as_str()
            ),
            ("001-001", "tok")
        );
        reloaded.credentials.account_id = "typed".into();
        reloaded.load(&store);
        assert_eq!(
            reloaded.credentials.account_id, "typed",
            "a second load keeps edits"
        );
        reloaded.remove(&store);
        assert!(!reloaded.is_saved && reloaded.credentials.account_id.is_empty());
        assert_eq!(
            reloaded.status,
            Some(StatusMessage::ok(
                "Credentials removed. Oanda charts need them to load."
            ))
        );
        assert!(!store.is_configured());
    }

    #[test]
    fn coinmarketcap_saves_clears_the_field_and_flips_the_badge() {
        let store = cmc_store();
        let mut form = CmcForm::default();
        form.load(&store);
        assert_eq!(form.badge(), ("Public API mode", Tone::Neutral));
        assert_eq!(form.field_title(), "API Key");
        assert!(!form.can_save());
        form.api_key = "  abc ".into();
        assert!(form.can_save());
        form.save(&store);
        assert!(
            form.api_key.is_empty(),
            "the secret does not linger in the field"
        );
        assert_eq!(form.badge(), ("API key configured", Tone::Good));
        assert_eq!(form.field_title(), "Replace API Key");
        assert_eq!(form.field_hint(), crate::platform::credential_saved_hint());
        assert_eq!(store.api_key().as_deref(), Some("abc"));
        form.remove(&store);
        assert_eq!(
            form.status,
            Some(StatusMessage::ok("Key removed. Public API mode is active."))
        );
        assert!(!form.configured && store.api_key().is_none());
    }

    fn wait_for_test(form: &mut CmcForm) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while form.is_testing() && Instant::now() < deadline {
            form.poll_test();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn the_connection_test_runs_in_the_background_and_reports_either_way() {
        let mut form = CmcForm {
            status: Some(StatusMessage::error("old")),
            ..CmcForm::default()
        };
        form.start_test(None, || Ok(()));
        assert!(form.is_testing());
        assert_eq!(
            form.statuses().next(),
            None,
            "a new test clears the old message"
        );
        form.start_test(None, || {
            Err(ProviderError::other("ignored: one test at a time"))
        });
        wait_for_test(&mut form);
        assert!(!form.is_testing());
        assert!(
            form.statuses()
                .eq([&StatusMessage::ok("Connection successful.")])
        );

        form.start_test(None, || Err(ProviderError::other("Invalid API key")));
        wait_for_test(&mut form);
        assert!(
            form.statuses()
                .eq([&StatusMessage::error("Invalid API key")])
        );

        form.save(&cmc_store());
        assert!(
            form.statuses().all(|status| !status.is_error),
            "an answer about the old key goes with it"
        );
    }

    #[test]
    fn a_test_of_other_credentials_than_the_fields_hold_says_nothing() {
        let store = oanda_store();
        let mut form = OandaForm::default();
        form.credentials.account_id = "001-001".into();
        form.credentials.access_token = "tok".into();
        form.start_test(None, |_| Ok(()));
        form.credentials.environment = OandaEnvironment::Practice;
        form.save(&store);
        let deadline = Instant::now() + Duration::from_secs(5);
        while form.is_testing() && Instant::now() < deadline {
            form.poll_test();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(form.statuses().eq([&StatusMessage::saved_securely()]));

        // An answer that already arrived goes as soon as the fields change.
        form.start_test(None, |_| Ok(()));
        while form.is_testing() && Instant::now() < deadline {
            form.poll_test();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(form.statuses().count(), 1);
        form.credentials.access_token.push('x');
        assert_eq!(form.statuses().count(), 0);
    }

    fn surfer_store() -> SurferKeyStore {
        SurferKeyStore::with_backend_and_path(Box::new(MemoryBackend::default()), None)
    }

    fn wait_for_surfer_test(form: &mut SurferForm, store: &SurferKeyStore) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while form.is_testing() && Instant::now() < deadline {
            form.poll_test(store);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn surfer_saves_loads_and_removes_license() {
        let _guard = crate::lock::lock(&crate::service::surfer::TEST_LICENSE_LOCK);
        let store = surfer_store();
        let mut form = SurferForm::default();
        form.load(&store);
        assert_eq!(form.badge(), ("Inactive", Tone::Neutral));
        assert!(!form.can_save());
        assert!(!form.configured);

        form.license = "  CS-TEST-KEY-1234  ".into();
        assert!(form.can_save());
        form.save(&store);
        assert_eq!(form.status, Some(StatusMessage::saved_securely()));
        assert!(form.configured);
        assert_eq!(form.badge(), ("Active", Tone::Good));
        assert_eq!(store.license().as_deref(), Some("CS-TEST-KEY-1234"));

        // Second load does not overwrite edits
        let mut form2 = SurferForm::default();
        form2.load(&store);
        assert!(form2.configured);
        assert_eq!(form2.license, "CS-TEST-KEY-1234");
        form2.license = "modified".into();
        form2.load(&store);
        assert_eq!(form2.license, "modified");

        // Remove
        form2.remove(&store);
        assert!(!form2.configured);
        assert!(form2.license.is_empty());
        assert_eq!(store.license(), None);
        assert_eq!(form2.badge(), ("Inactive", Tone::Neutral));
    }

    #[test]
    fn surfer_connection_test_reports_success_and_error() {
        let _guard = crate::lock::lock(&crate::service::surfer::TEST_LICENSE_LOCK);
        let store = surfer_store();
        let mut form = SurferForm {
            license: "CS-TEST-KEY".into(),
            status: Some(StatusMessage::error("old")),
            ..SurferForm::default()
        };

        // Successful test
        form.start_test_with(None, |_| {
            Ok(SurferLicenseState {
                success: true,
                decrypt_key: Some("DEC_KEY".into()),
                end_date: Some("2027-01-01".into()),
                nickname: Some("AlphaTrader".into()),
                user_id: Some("42".into()),
                error: None,
            })
        });
        assert!(form.is_testing());
        assert_eq!(form.status, None, "new test clears old status");
        wait_for_surfer_test(&mut form, &store);
        assert!(!form.is_testing());
        assert_eq!(
            form.status,
            Some(StatusMessage::ok(
                "License active until 2027-01-01 (User: AlphaTrader)"
            ))
        );
        assert!(form.configured);
        assert_eq!(store.license().as_deref(), Some("CS-TEST-KEY"));

        // Failed test (error from server payload)
        form.start_test_with(None, |_| {
            Ok(SurferLicenseState {
                success: false,
                decrypt_key: None,
                end_date: None,
                nickname: None,
                user_id: None,
                error: Some("Key expired".into()),
            })
        });
        wait_for_surfer_test(&mut form, &store);
        assert!(!form.is_testing());
        assert_eq!(form.status, Some(StatusMessage::error("Key expired")));

        // Network / transport error
        form.start_test_with(None, |_| Err("HTTP timeout".into()));
        wait_for_surfer_test(&mut form, &store);
        assert!(!form.is_testing());
        assert_eq!(form.status, Some(StatusMessage::error("HTTP timeout")));
    }

    /// A setup step is longer in another language and wraps under its number; it does not run past
    /// the card.
    #[test]
    fn the_setup_steps_wrap_inside_the_page_in_the_pseudo_locale() {
        use crate::i18n::{Locale, with_locale};
        use crate::ui::render_tests::Screen;
        use crate::ui::trade::pseudo_text::painted_boxes;
        with_locale(Locale::PSEUDO, || {
            let store = alpaca_store();
            let mut state = ApiKeysState::default();
            let width = 540.0;
            let mut screen = Screen::new(egui::vec2(width, 1_100.0));
            let mut last = None;
            for _ in 0..3 {
                last = Some(screen.run(Vec::new(), |ui| alpaca_body(ui, &mut state, &store)));
            }
            for (text, rect) in painted_boxes(&last.expect("a frame")) {
                assert!(
                    rect.right() <= width,
                    "{text:?} runs past the page: {rect:?}"
                );
            }
        });
    }
}
