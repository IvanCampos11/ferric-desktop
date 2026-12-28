# Server API fixtures

Sample responses of the Ferric server's client API (`/api/v1/client/...`),
copied from the server repository's `docs/api-fixtures`. They are synthetic:
fixed ids, fixed timestamps, no real games, users or tokens.

`src/api/contract_tests.rs` deserializes each file into the types the client
uses and checks the fields it reads, so a server change that would break this
client fails `cargo test` here.

To refresh them from a checkout of the server:

```sh
.github/scripts/sync_api_fixtures.sh ../ferric
```

A new file makes the "every fixture is covered" test fail until it has a
check in `contract_tests.rs`. Never add data from a real server.
