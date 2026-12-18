# Suyori Trakt Library Sync Plugin

> **Status:** Pre-alpha plugin — paused pending Milestone 1. Verified against loopback mocks only; idempotent `/sync/history` push deduplication, rating removal, and web OAuth refresh `redirect_uri` handling are tracked for post-Milestone 1. See [issue #1](https://github.com/suyori-project/plugin-library-trakt/issues/1) and the [Suyori Roadmap](https://github.com/orgs/suyori-project/projects/1).

Official Trakt v2 library synchronization plugin for [Suyori](https://github.com/suyori-project), licensed under `AGPL-3.0-or-later`.

`suyori-plugin-library-trakt` bridges Trakt's REST API v2 and OAuth 2.0 linking flow to Suyori's `LibraryPluginService` ConnectRPC contract for the `Show` and `Movie` domains.

## Capabilities

- **Capability-Safe Partial Status Reporting**: Declares only Trakt's native statuses (`Watching`, `Completed`, `Plan to Watch`) and explicitly omits `Paused`, `Rewatching`, and `Dropped` so Suyori Core preserves rich local states without destructive overwrites.
- **Episode Granularity**: Pulls and pushes per-season, per-episode watch history via `/sync/watched/shows` and `/sync/history`.
- **Activity Watermarks & Ratings**: Polls `/sync/last_activities` for domain-scoped watermarks, pulls watchlists via `/sync/watchlist/{shows,movies}`, and syncs 10-point ratings via `/sync/ratings`.
- **OAuth 2.0 Linking & Refresh**: Supports authorization URL construction, code exchange, and refresh token rotation using a `file://`-mounted client secret.

## Configuration

| Environment Variable | Required | Description |
| --- | --- | --- |
| `SUYORI_LISTEN_ADDR` | No | Listen address (default `0.0.0.0:8081`) |
| `TRAKT_API_BASE` | No | Trakt API v2 base URL (default `https://api.trakt.tv`) |
| `TRAKT_OAUTH_AUTHORIZE_URL` | No | OAuth authorize endpoint (default `https://trakt.tv/oauth/authorize`) |
| `TRAKT_OAUTH_TOKEN_URL` | No | OAuth token endpoint (default `{TRAKT_API_BASE}/oauth/token`) |
| `TRAKT_CLIENT_ID` | No | Trakt application client ID (`trakt-api-key` header and OAuth) |
| `TRAKT_CLIENT_SECRET_FILE` | No | `file://` path to Trakt OAuth client secret |
| `TRAKT_OAUTH_REDIRECT_URI` | No | Redirect URI sent on refresh token grants (default `urn:ietf:wg:oauth:2.0:oob`) |
| `TRAKT_TIMEOUT_MS` | No | Outbound HTTP request timeout in milliseconds (default `10000`) |

## Documentation & Contracts

- Operator setup and deployment guides: [`suyori-project/docs`](https://github.com/suyori-project/docs)
- Wire contracts (`suyori.plugin.v1.LibraryPluginService`): [`suyori-project/contracts`](https://github.com/suyori-project/contracts)

## Building and Testing

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
```
