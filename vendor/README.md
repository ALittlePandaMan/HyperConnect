# Native LAN dependencies

[mi-hyperconnect-lite at 5972075](https://github.com/Aurum807/mi-hyperconnect-lite/tree/5972075bd740d3b61809c621c7272835e57874d5) supplies the MIT-licensed protocol definitions and parts of the Windows LAN session implementation. See [mi-proto/LICENSE](mi-proto/LICENSE), [mi-lan/LICENSE](mi-lan/LICENSE), the adjacent third-party notices and [the application notices](../THIRD_PARTY_NOTICES.md). Preserve the notices with distributed copies.

* `mi-proto` contains protobuf files and Rust message helpers. The Windows build invokes the Cargo-provided protoc compiler. Protocol encryption uses ring.
* `mi-lan` adapts the session, channel and MiShare/MiExpress implementation. HyperConnect-RS supplies the non-exportable Windows signer, peer checks, mDNS route selection and application UI. KCP uses the Rust kcp crate. Wi-Fi Direct upgrades, automatic camera publication, notification publication and the upstream GUI are disabled or omitted. Transfer completion checks the request ID when supplied. The RecentApps channel requires a verified phone advertising that service.
* These crates are path dependencies. Run their library tests separately with `cargo test --locked --offline --manifest-path vendor/mi-lan/Cargo.toml --lib` and `cargo test --locked --offline --manifest-path vendor/mi-proto/Cargo.toml --lib`.

The UniversalClipboard implementation also derives from 5972075. It only opens channels for verified peers when enabled by the current account. The app supplies its Windows clipboard adapter, local file checks, size limits and activation policy.

No registration, cloud login, phone pairing or file transfer is performed by these library tests.

The LAN policy was also compared with [upstream v2.5.1 at 1c33dc1](https://github.com/Aurum807/mi-hyperconnect-lite/blob/1c33dc13b9f8993247e06c50988244093b24ab59/crates/app/src/daemon.rs#L1408-L1475). This is a behavioral comparison, not a replacement of the vendored revision. HyperConnect-RS binds to a validated announcement on the selected interface. It keeps the Windows hardware descriptor separate from Direct upgrade policy. The paired Xiaomi 14 rejected an empty descriptor.
