# Source logos

The marks in `assets/source_logos/` identify the provider a market's data comes from, in the symbol
picker, on chart cards and in watchlists. Each belongs to its owner and stands for that owner only:
Binance, Coinbase, OKX, Kraken, Bybit, Gate.io, MEXC, Bitunix, CoinGecko, CoinMarketCap, DEXScreener, Alpaca, Polymarket and Kalshi. They are
not licensed under the application's GPL-3.0-only terms.

A new provider adds its mark here (one file named after the provider, `.svg` where the owner publishes one),
an arm in `ui::kit::source_logo::source`, and a line in this list. The OKX, Kraken, Bybit, Gate.io,
MEXC and Bitunix files redraw the owners' marks as vectors. `bitunix.svg` redraws Bitunix's official
logo ([the SVG served by bitunix.com](https://static.bitunix.com/web/bitunix-assets/portal/bitunix-light-logo.C11bJMWD.svg))
in its lime `#b9f641` on the brand's dark `#0d0d0d`.
