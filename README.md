# Suyori Trakt library plugin

This pre-alpha plugin connects Suyori shows and movies to Trakt API v2. It runs as a standalone ConnectRPC service or through the Rust router in a plugin host. Integration with Suyori Core is tracked in [issue #1](https://github.com/suyori-project/plugin-library-trakt/issues/1).

## Linking an account

Register an HTTPS callback with Trakt and set `TRAKT_CLIENT_ID`. Use a domain you control. The plugin rejects loopback addresses and out-of-band callbacks. Each [PKCE](https://developer.trakt.tv/docs/pkce) sign-in gets its own S256 challenge. No client secret is sent.

Core must bind the opaque flow context to the profile, state and callback, keep it private and consume it only once. Exchange and refresh must use the original callback URI. Refresh returns a rotated token pair. Persist both together and retain the linked account handle.

| Environment variable | Purpose |
| --- | --- |
| `TRAKT_CLIENT_ID` | Required Trakt application ID |
| `TRAKT_OAUTH_REDIRECT_URI` | Optional exact callback restriction for all grants |
| `SUYORI_LISTEN_ADDR` | Listen address, default `0.0.0.0:8081` |
| `TRAKT_API_BASE` | API endpoint, default `https://api.trakt.tv` |
| `TRAKT_OAUTH_AUTHORIZE_URL` | Default `https://auth.trakt.tv/oauth/authorize` |
| `TRAKT_OAUTH_TOKEN_URL` | Default `{TRAKT_API_BASE}/oauth/token` |
| `TRAKT_TIMEOUT_MS` | HTTP request timeout, default `10000` milliseconds |

Existing deployments can still supply `TRAKT_CLIENT_SECRET_FILE` as a mounted `file://` URI. The PKCE flow has no use for this legacy setting.

## What syncs

- Watched movies, individual show episodes including specials, watchlist entries and whole-number ratings from 1 to 10. Standalone ratings have no inferred watch status.
- Statuses are limited to watching, completed and plan to watch. Show updates require explicit season and episode numbers for watched history. Repeated pushes compare all pages of existing plays before adding missing ones. Upserts never erase previous plays to force a downgrade.
- An omitted score on an update leaves the rating unchanged. Set `clear_score` to remove just the rating. An unrated title in a complete snapshot carries the same flag. Deleting a library item removes the rating, watchlist entry and watch history, including prior plays.
- Trakt supports an activity watermark. Both listing RPCs return snapshots. Collect all pages before comparing for deletions. Discard an incomplete snapshot and restart if it changes. Respect `Retry-After` when the provider asks for a delay.

## Verification

The test suite runs the [SDK conformance checks](https://github.com/suyori-project/sdk-rust) and exercises the standalone service against a loopback provider. [Fixture provenance](tests/fixtures/README.md) covers the captured response and published schemas. Live account linking and writes have not been verified.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
cargo-deny check
podman build -t localhost/suyori-trakt:check .
SUYORI_TEST_IMAGE=localhost/suyori-trakt:check cargo test --locked --test trakt_wire -- --test-threads=2
```

See the [wire contracts](https://github.com/suyori-project/contracts) and [Suyori documentation](https://github.com/suyori-project/docs). Licensed under `AGPL-3.0-or-later`.
