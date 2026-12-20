# Third-Party Notices

`suyori-project/plugin-library-trakt` is licensed under `AGPL-3.0-or-later`.

Key direct dependencies (audited via `deny.toml` and `cargo-deny` in CI):
- `suyori-contracts`, `suyori-plugin-sdk` (`MIT OR Apache-2.0`) — Generated Suyori v1 ConnectRPC contracts and plugin runtime SDK
- `ring` (`Apache-2.0 AND ISC`) — System randomness and SHA-256 for PKCE and page validation
- `base64`, `httpdate` (`MIT OR Apache-2.0`) — URL-safe encoding and retry dates
- `reqwest`, `url` (`MIT OR Apache-2.0`) — Async HTTP/TLS client (using `rustls`) and URL handling
- `tokio`, `tracing`, `tracing-subscriber` (`MIT`) — Async runtime and structured logging
- `serde`, `serde_json`, `time`, `thiserror` (`MIT OR Apache-2.0`) — Serialization, RFC 3339 timestamp conversions, and error types
- `axum`, `http` (`MIT` and `MIT OR Apache-2.0`, dev-dependencies) — Loopback mock Trakt v2 API server used in integration tests

The minimal public response sample is documented in [fixture provenance](tests/fixtures/README.md).
