Windows-only focused witness for the actual shared process_identity.rs
implementation and actual serde receipt types, not a copied contract.
The library path points directly to the production source. It compiles
the native retained-handle identity and resource readers along with
original serialization and mapping tests, without compiling the still
unsupported Windows worker/owner runtime.

Run on the selected Windows native runner:
    cargo test --locked --manifest-path tests/native/windows-process-identity-contract/Cargo.toml

The focused lock selects the existing exact serde/serde_json dependency
closure (including checksums) from crates/herder/Cargo.lock. It needs no
new crate version or production dependency. Do not select this witness
on Unix: the library's Unix path intentionally calls the real Herder
process module, which the focused Windows-only fixture does not include.
