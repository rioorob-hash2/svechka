# Svechka watcher

A small daemon that keeps an open position honest while the terminal is closed: it moves the stop to
the entry after the first take, steps the trailing stop down as the profit grows, and calls off the
adds the terminal placed. It never opens or closes a position.

The terminal is the judge of *what* a trade wants; the watcher is the one that keeps doing it after
the window is shut. Rules are pushed over HTTP with a bearer token; the account is read every
`SVECHKA_POLL_SECS` (15 by default); everything it knows survives in one JSON file.

## What a rule says

```json
{
  "symbol": "BTCUSDT",
  "timeframeSecs": 900,
  "breakeven": "firstTake",
  "costPercent": 0.13,
  "trailing": [{ "atPercent": 2.0, "distancePercent": 1.0 },
               { "atPercent": 5.0, "distancePercent": 0.5 }],
  "cancelStopOnTrailing": true,
  "cancelAddsAt": "tp1"
}
```

- `breakeven`: `"firstTake"`, `"atPercent": <n>` (`{"atPercent": 3.0}`), or `null` for none. The stop
  goes to the entry ± `costPercent`, so a break-even trade really breaks even.
- `trailing`: the steps, each `atPercent` of profit (or its `atTake` rung filling) starting a
  trailing stop a distance `distancePercent` behind the price. Bybit follows a trailing stop by a
  *price distance*, not a percent, which is why the step carries both. The stop starts following as
  soon as the step is reached: no activation price is sent, because Bybit's position does not report
  one back and a trailing stop left waiting would keep the fixed stop forever. A step with
  `"atOnce": true` starts on the next poll regardless of profit or filled takes — this is how the
  ticket's stop tab arms trailing on an already-open position, with no take to wait for.
- `cancelStopOnTrailing`: `true` calls the position's own stop off once the exchange reports the
  trailing distance of a step the watcher took — the trailing stop is then the trade's only exit,
  and the request waits for that reported distance so a refused trailing stop never leaves the
  position unprotected.
- `cancelAddsAt`: `"tp1"`, `"tp2"` or `"never"` — when the app's own adds are called off.
- Only the app's own orders are ever cancelled or amended: they carry the client ids the terminal
  gives them (`svechka-…`, `svechka-avg-…`). The person's manual orders are read and left alone.

## API

All of it needs `Authorization: Bearer $SVECHKA_TOKEN`.

- `POST /rules` — a rule as above; kept by symbol (one rule per market).
- `GET /rules` — the rules as they stand.
- `DELETE /rules/<symbol>` — forget a market (a trade that is over).
- `GET /health` — `{"ok":true,"rules":N,"lastPoll":<unix seconds>}`.

## Deployment

```sh
docker build -t svechka-watcher ./watcher
docker run -d --name watcher --restart unless-stopped \
  -p 127.0.0.1:8080:8080 -v watcher-data:/data \
  --env-file /etc/svechka/watcher.env \
  svechka-watcher
```

`watcher.env` (keep it `chmod 600`, and never on the desktop):

```sh
SVECHKA_NETWORK=demo          # demo first; mainnet only by a deliberate edit
SVECHKA_KEY=...
SVECHKA_SECRET=...
SVECHKA_TOKEN=...             # the bearer the terminal sends
SVECHKA_TELEGRAM_TOKEN=...
SVECHKA_TELEGRAM_CHAT=...
SVECHKA_UTC_OFFSET_MIN=120    # the person's offset, for the quiet hours
SVECHKA_QUIET_FROM=23
SVECHKA_QUIET_TO=8
```

The container's healthcheck runs `svechka-watcher --check`, which only validates the environment: a
watcher whose key or token is missing would run and do nothing, and that is the failure worth
catching early.

## What it will not do

- Open, close or average into a position.
- Touch an order it did not place.
- Move a stop away from profit, or to a price the market has already passed.
- Speak about a market whose rule was removed.
