# Third-party notices

`records.toml` lists the third-party components for which RCommander carries a licence
notice beside the code, with the exact text that must travel with a binary
distribution. Each record names the component, the version, the licence as its own
project states it, the file in this directory, the SHA-256 of that file, and the crate
and feature that bring it in.

This is deliberately **not** a full dependency audit. An entry belongs here when the
component's source is compiled into the binaries and the project carries its notice;
ordinary registry crates that are not listed remain covered by their own licences and
by `Cargo.lock`. The absence of an entry is not a claim that a component has no
licence obligation — it means this repository has not undertaken to carry that notice.

Two entries are native libraries built from vendored source: libgit2 (selected by the
`vendored-libgit2` feature) and libssh2 (built by `libssh2-sys` unless a system copy is
selected explicitly). Their licence files are the upstream `COPYING` texts, copied
byte-for-byte. The third, quick-xml, is an ordinary dependency whose MIT text was
carried when its XML preview was integrated.

`crates/rcommander/tests/third_party_records.rs` checks that every declared record
exists, is non-empty, matches its digest and contains the stated markers. It also
checks that the build features which make libgit2 and libssh2 bundled are still
present, so removing or changing one forces this list to be reviewed rather than
leaving a stale notice behind.
