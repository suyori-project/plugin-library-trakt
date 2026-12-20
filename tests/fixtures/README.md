# Trakt API v2 fixtures

`watched-shows.json` contains the public media IDs, aired count and play fields from the July 2026 response published in [trakt/trakt-api#837](https://github.com/trakt/trakt-api/issues/837). The fixture omits descriptive metadata, the title and unrelated IDs. It includes no account details, cookies or authorization headers. The test requests [explicit episode progress](https://github.com/trakt/trakt-api/discussions/775).

The remaining cases use synthetic identifiers, counts and credentials. Response fields follow the [Trakt OpenAPI document](https://developer.trakt.tv/openapi.json), [pagination rules](https://developer.trakt.tv/docs/pagination), [rate-limit headers](https://developer.trakt.tv/docs/rate-limiting) and [PKCE flow](https://developer.trakt.tv/docs/pkce). These cases deliberately include malformed and partial responses.

The harness binds to loopback. It launches the compiled executable by default. Setting `SUYORI_TEST_IMAGE` runs the same requests against an existing local image using rootless Podman with a read-only filesystem.
