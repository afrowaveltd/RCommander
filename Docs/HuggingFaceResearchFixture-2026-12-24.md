# rc-research Windows fixture reset (2026-12-24)

The local HTTP fixture in `crates/rc-research/src/service/tests.rs` read only the
request head (`\r\n\r\n`) and wrote its response immediately. For POST requests the
client could still be sending the body, so closing the socket produced a Windows
forcible-close (`os error 10054`). The fixture now drains the request body according to
`Content-Length` (bounded to 1 MiB) before answering.

Verification: `cargo test -p rc-research --lib service::tests` **19/0**; strict clippy
clean; commit `7b574de`.
