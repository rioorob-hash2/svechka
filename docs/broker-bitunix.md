# Bitunix broker (USDT-M perpetuals)

What Svechka's Bitunix broker is built on, what was verified against the public API and what is not
documented. Market data (REST klines, WS kline/ticker, catalog, watchlist) is a separate layer; this
page is about keys, the account and trading.

## Sources

- Official API reference: <https://openapidoc.bitunix.com/> (same pages under
  `https://www.bitunix.com/api-docs/futures/...`).
- Official demo repository (signing and request shapes): <https://github.com/BitunixOfficial/open-api>,
  `Demo/Python/open_api_http_sign.py`, `open_api_http_future_private.py`.
- A crawled copy of the official futures docs, used here to read the endpoint tables:
  <https://github.com/mydcc/cachy-app/tree/main/docs/bitunix-api> (`01_sign.md`, `02_account.md`,
  `04_market.md`, `05_position.md`, `06_tp_sl.md`, `07_trade.md`, `09_error_codes.md`).
- API key creation and permissions: <https://support.bitunix.com/hc/en-us/articles/41979754327065-Announcement-API-Usage-Guidelines>.

The signing rule and the request shapes below were checked against the official Python helper and
against the third-party `bitunix-mcp` signer. A real key was later confirmed against the live API:
account (`positionMode: "ONE_WAY"`), pending positions, pending orders, pending TP/SL,
leverage/margin mode and closed positions all answered `code: 0`. Order writes were also sent live
on a one-way account: a market entry (`tradeSide: OPEN`), a position stop-loss (`LAST_PRICE`), a
resting reduce-only limit take (`tradeSide: CLOSE` + `positionId`), cancel-all and a reduce-only
market close, and modifying the position's stop-loss to a new price by dragging its line on a
chart (see "Live order contract" below).

## Hosts and accounts

| Purpose | Address |
| --- | --- |
| REST (futures, public and private) | `https://fapi.bitunix.com` |
| Public WebSocket | `wss://fapi.bitunix.com/public/` |
| Private WebSocket | `wss://fapi.bitunix.com/private/` |

There is **one documented environment**: the production host. "OpenAPI Demo" in the docs is the
demo *repository* (sample code), not a demo account. Bitunix's "Replay Trading" is a chart-replay
feature in the Ultra desktop UI with simulated orders, not an API host, and no testnet or demo API
host is documented. `Venue::Bitunix` therefore offers `Network::Mainnet` only. Orders placed with a
real key go to the real account. Svechka never places an order on its own in tests.

No documented server-time endpoint exists on `fapi.bitunix.com` (probed `public/time`, `market/time`,
`futures/time`: business code 404 with HTTP 200), so signed requests use this computer's clock in
milliseconds. If the clock drifts beyond Bitunix's tolerance the exchange answers 10007 ("Sign
signature error") and Svechka reports it; sync the system clock in that case.

## Signing

Headers on every private request:

| Header | Value |
| --- | --- |
| `api-key` | the API key |
| `nonce` | 32-character random string (16 random bytes as hex) |
| `timestamp` | Unix milliseconds as decimal text |
| `sign` | signature below |
| `language` | `en-US` |
| `Content-Type` | `application/json` |

```
digest = SHA256(nonce + timestamp + api_key + query_params + body)   // lowercase hex
sign   = SHA256(digest + secret_key)                                 // lowercase hex
```

- `query_params`: GET parameters sorted by key, each as `key` + `value` with **no** `=` or `&`
  between them (official `sort_params`, example `id1uid200`).
- `body`: the exact JSON text sent, compact (no spaces). Both hashes are SHA-256 hex digests.
- Canonical form of the official helper: `open_api_http_sign.py` in the demo repository.

## Response envelope

Every REST answer is HTTP 200 with `{"code":0,"data":...,"msg":"Success"}`. Business errors also
arrive with HTTP 200 and a non-zero `code`:

- `10001` network error (transient), `10002` parameter error, `10003` missing api-key,
  `10004` IP not whitelisted, `10005`/`10006` rate limit, `10007` signature error,
  `10008` value does not comply with the rule.
- `403` "This API key does not support this operation" — the key's permission is not enough.
- `20003` insufficient balance, `20005` invalid leverage, `20006` open orders/positions forbid the
  change, `20011` account not allowed to trade, `20015` futures not supported, `30016`/`30017` size
  below the minimum, `30042` duplicate client id, `30005` trigger too close to price.

Svechka's adapter maps a non-zero `code` to `AccountError::Rejected { code, message }`, and HTTP 403
to `AccountError::Forbidden`.

## Keys and permissions

Bitunix keys are created in the account's API management with a note, a purpose, permissions and IP
whitelist. The public futures API document set exposes **no endpoint that reports an API key's
permissions, IP whitelist or expiry** (unlike Bybit's `/v5/user/query-api`). A key is therefore
verified by reading `GET /api/v1/futures/account?marginCoin=USDT` with it.

Consequences for Svechka:

- The account page shows the key mask and the account it can read.
- Whether the key may trade is known only when an order call is accepted or refused with 403/20011.
  The UI tells the person to create the key with Trade permission and without withdrawal or
  transfer permission; Svechka sends no withdrawal, transfer or deposit-address request anywhere.
- No read-only flag can be derived from the API; `ApiKeyInfo` for Bitunix has no permissions and is
  marked as not inspected, and the key check in Settings says so plainly.

## Endpoints

### Account and positions

| Action | Method | Path |
| --- | --- | --- |
| Single account | GET | `/api/v1/futures/account?marginCoin=USDT` |
| Open positions | GET | `/api/v1/futures/position/get_pending_positions` (`symbol`, `positionId`, `includeSubAccounts`) |
| Closed positions | GET | `/api/v1/futures/position/get_history_positions` (`symbol`, `startTime`, `endTime`, `skip`, `limit` ≤100) |
| Leverage and margin mode | GET | `/api/v1/futures/account/get_leverage_margin_mode?symbol=…&marginCoin=USDT` |
| Change leverage | POST | `/api/v1/futures/account/change_leverage` `{marginCoin,symbol,leverage}` |
| Tickers (public, mark price) | GET | `/api/v1/futures/market/tickers?symbols=BTCUSDT,…` |
| Trading rules (public) | GET | `/api/v1/futures/market/trading_pairs?symbols=SYMBOL` |

`GET /account` returns `data` as a one-element list (the parser also accepts a bare object):
`marginCoin, available, frozen, margin, transfer, positionMode ("ONE_WAY"/"HEDGE"),
crossUnrealizedPNL, isolationUnrealizedPNL, bonus`.

Svechka maps the single USDT margin coin to the wallet:

- `wallet_balance = available + frozen + margin`
- `equity = wallet_balance + crossUnrealizedPNL + isolationUnrealizedPNL`
- `locked = frozen + margin`, available = `available` (calculated from wallet − locked)

`get_pending_positions` returns an array of objects: `positionId, symbol, qty, entryValue, side
("BUY" for a long / "SELL" for a short on the live API; the parser also accepts "LONG"/"SHORT"),
marginMode, positionMode, leverage, fee, funding, realizedPNL, margin,
unrealizedPNL, liqPrice, marginRate, avgOpenPrice, ctime, mtime`. Mark price is not in the position;
Svechka reads it from the public tickers for the held symbols. Position TP/SL are read from
`GET /api/v1/futures/tpsl/get_pending_orders` and matched by `positionId`.

`get_history_positions` returns `{positionList:[{positionId, symbol, maxQty, entryPrice, closePrice,
liqQty, side, marginMode, positionMode, leverage, fee, funding, realizedPNL, liqPrice, ctime, mtime}],
total}`. `realizedPNL` excludes fees and funding; Svechka's closed-trade row shows
`realizedPNL + funding − fee` as its net result (the sign convention of `funding` was not verified
against a live account).

### Orders and trades

| Action | Method | Path |
| --- | --- | --- |
| Place order (live: market open, reduce-only limit take) | POST | `/api/v1/futures/trade/place_order` |
| Cancel orders | POST | `/api/v1/futures/trade/cancel_orders` `{symbol, orderList:[{orderId}|{clientId}]}` |
| Cancel all | POST | `/api/v1/futures/trade/cancel_all_orders` `{symbol?}` |
| Modify order | POST | `/api/v1/futures/trade/modify_order` `{orderId|clientId, symbol, qty, price, …}` |
| Pending orders | GET | `/api/v1/futures/trade/get_pending_orders` (`symbol`, `status`, `startTime`, `endTime`, `skip`, `limit` ≤100) |
| Order detail | GET | `/api/v1/futures/trade/get_order_detail?orderId=…` |
| History orders | GET | `/api/v1/futures/trade/get_history_orders` (`status`, `type`, `queryCanceled`, `skip`, `limit`) |
| History trades | GET | `/api/v1/futures/trade/get_history_trades` (`symbol`, `orderId`, `positionId`, `startTime`, `endTime`, `skip`, `limit`) |
| Close position | POST | `/api/v1/futures/trade/flash_close_position` `{positionId}` |

`place_order` body fields: `symbol, side ("BUY"/"SELL"), orderType ("LIMIT"/"MARKET"), qty` (base
coin, string), `price` (LIMIT only), `tradeSide` (`OPEN`/`CLOSE`, only needed in hedge mode),
`positionId` (required when `tradeSide=CLOSE`), `effect` (`GTC` default, `IOC`, `FOK`, `POST_ONLY`;
for LIMIT), `clientId`, `reduceOnly` (bool), and optionally attached `tpPrice, tpStopType
("LAST_PRICE"/"MARK_PRICE"), tpOrderType ("LIMIT"/"MARKET"), tpOrderPrice, slPrice, slStopType,
slOrderType, slOrderPrice`. Answer: `data: {orderId, clientId}`.

Order lists come as `data: {orderList:[…], total}` with order fields `orderId, symbol, qty, tradeQty,
price, side, orderType (some examples spell it type), effect, clientId, reduceOnly, status
(INIT/NEW/PART_FILLED/CANCELED/FILLED), tpPrice, slPrice, ctime, mtime`. Cancel answers carry
`successList` and `failureList` (`errorCode`, `errorMsg`); Svechka treats a non-empty `failureList`
as the exchange's refusal.

`modify_order`: `orderId` or `clientId`, `symbol`, `qty` and `price` (both required), optional
TP/SL fields. Bitunix applies it to a working LIMIT order in place; an amend from a chart drag sends
the order's current qty and the new price.

### Live order contract

The published table says `tradeSide` is only needed in hedge mode, but the live API rejects a
one-way `place_order` without it with `{"code":1,"data":null,"msg":"A system error occurred."}`.
Official sample code always sends it, and live orders confirmed the required shape:

- Every order carries `tradeSide`: `OPEN` for a new entry, `CLOSE` for an order that reduces a
  position. `reduceOnly` goes as a boolean on every order.
- A signed POST carries exactly one `Content-Type: application/json`. Two Content-Type headers on
  the same `place_order` request (the adapter's own plus the one the HTTP helper appended) made
  Bitunix answer `code: 1` for an otherwise valid order; `BitunixAccount` no longer supplies its own
  and `http::post_json` adds one only when the caller has not.
- `side` is the execution side for both entries and exits: `SELL` closes a long, `BUY` closes a
  short. A long's take-profit limit is a sell above the market; a buy limit above the allowed band
  is refused with `30014`.
- An order with `reduceOnly: true` and `tradeSide: "CLOSE"` also carries the open position's
  `positionId` from `get_pending_positions`. A market close with those fields closed the test
  position; pending TP/SL and reduce-only takes are cancelled by the exchange with the close.
- For a market order `effect` is omitted; a limit carries `GTC` or `POST_ONLY`.
- Prices are sent on the market's own tick from `trading_pairs` (`quotePrecision: 1` gives 0.1 for
  `BTCUSDT`), not on the chart's display precision. A position TP/SL modification with a price off
  that tick (for example `43958.47`) is refused with `10002 Parameter error`; a chart drag snaps
  to the venue's tick before sending.

### Position TP/SL

| Action | Method | Path |
| --- | --- | --- |
| Place position TP/SL | POST | `/api/v1/futures/tpsl/position/place_order` `{symbol, positionId, tpPrice?, tpStopType?, slPrice?, slStopType?}` |
| Modify position TP/SL | POST | `/api/v1/futures/tpsl/position/modify_order` `{symbol, positionId, tpPrice?, tpStopType?, slPrice?, slStopType?}` |
| Pending TP/SL | GET | `/api/v1/futures/tpsl/get_pending_orders?symbol=…` |
| Cancel TP/SL | POST | `/api/v1/futures/tpsl/cancel_order` `{symbol, orderId}` |

One position-TP/SL order may exist per position; it closes the whole position at market when
triggered. Trigger types are `LAST_PRICE`/`MARK_PRICE`; Svechka sends `LAST_PRICE` for both levels.
The documented API has no endpoint for trailing stops or break-even; Svechka's Bitunix trader refuses
a trailing stop instead of pretending to set one. Clearing one level (price zero) is not documented
for these endpoints either, so on Bitunix a zero in the stop form means "leave this level as it is":
the request carries the price the exchange currently reports for that level, and the person can move
either level on its own. Closing the position remains available.

## Market rules

`GET /api/v1/futures/market/trading_pairs?symbols=SYMBOL` returns `symbol, base, quote,
minTradeVolume, maxLimitOrderVolume, maxMarketOrderVolume, basePrecision, quotePrecision,
maxLeverage, minLeverage, defaultLeverage, symbolStatus, isApiSupported, priceProtectScope`. Svechka's
rules for Bitunix: tick = 10^(−quotePrecision), quantity step = 10^(−basePrecision), min qty =
`minTradeVolume`, max qty = `maxLimitOrderVolume`. Symbols have no suffix (`BTCUSDT`) and only
`quote == USDT` is traded.

## What Svechka does with it

- `service/market/bitunix_account.rs`: signing, private GET/POST helper, account/positions/orders/
  closed positions/TP-SL parsing, `ReadOnlyAccount` adapter, closed-trade history.
- `service/market/bitunix_trading.rs`: `BitunixTrader` — place market/limit, cancel, amend, leverage,
  position TP/SL, close by reduce-only market order; all in **one-way** position mode. Every body
  carries `tradeSide`, and reducing orders carry the open position's `positionId` (read just before
  the order). Hedge mode is refused with an explanation because the shared ticket is one-way only.
- `service/market/bitunix_trading.rs` builds the order body: `tradeSide: OPEN` or `CLOSE` always,
  `reduceOnly` always, the execution side from the ticket, and the open position's `positionId` on
  every reducing order (market close, plan take limits). The watcher rule is handed over for Bybit
  plans only; a Bitunix plan's protection lives on the exchange.
- `service/market/exchange_trading.rs`: the `VenueTrader` trait and `from_saved(venue, network)`
  dispatch that lets the workspace, ticket and chart treat Bybit and Bitunix alike; Binance and OKX
  account reads stay read-only.
- `Venue::Bitunix` in `venue_account.rs`, keychain slot `es.nico.degenview.bitunix.mainnet`,
  Settings ▸ API keys card, «Счёт биржи» tab, trade tile, chart orders/stops and instruments rules.
- The watcher daemon (`watcher/`) and its trailing/break-even engine remain Bybit-only; Bitunix
  trailing stops are not offered. Replay/per-tab paper trading stays as it is.

## Not verified / limits

- Live calls were made with a real key on a one-way account: read endpoints, market open, position
  SL, reduce-only limit take, cancel-all, reduce-only market close and position TP/SL modify
  (including moving the stop-loss to a new price from a chart drag). A limit `modify_order` was
  confirmed live with the order's existing terms only. Not exercised live: a limit amend to a new
  price, single cancel, leverage change, short side, hedge mode.
- Bitunix key permissions cannot be read from the API; a read-only key passes the Settings check and
  is refused by the exchange with 403 when the first order is sent.
- No demo/testnet API host: there is no safe sandbox for a live order run.
- No trailing stop, no conditional trigger orders (`trigger_price`), no hedge-mode orders.
- Clearing one TP/SL level is not supported on Bitunix; zero leaves the level where the exchange has
  it, and there is no button that removes a single level (closing the position removes it with the
  position).
- Order statuses are surfaced from REST; the docs warn that a REST "Success" on order writes is not
  always final and WebSocket private order pushes are the reliable confirmation. Svechka's account
  page re-reads REST after a write and shows what the exchange reports; private WS is not wired in.
