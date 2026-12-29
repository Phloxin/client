# `native/activities`

Cargo workspace for channel activities (games, shared rooms, and Watch Together). Kept separate from `native/voice` so WebTransport/QUIC and async runtime dependencies stay out of the voice crates.

## Crates

- `pylon-activities-api` — shared types, traits, frame/card/room definitions, and pure rules.
- `pylon-activities-bundles` — activity HTML/JS/CSS bundles, shell bridge (`shell/`), and JS unit tests (`js-tests/`).
- `pylon-activities-core` — room session management and WebTransport transport layer (`live` feature tests require a running server).

## Checks

```sh
cd native/activities
cargo test --locked
node --test pylon-activities-bundles/js-tests/*.test.mjs
```

Also run by `native/check.sh` (`activities` / `js:activities`).
