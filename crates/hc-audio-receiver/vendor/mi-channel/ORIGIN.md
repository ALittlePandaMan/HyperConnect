# MiAirPlay source attribution

The vendored code is from [MiAirPlay](https://github.com/Luqijian/miair-play/tree/c7b381d83a82b631716a4bf01fff29ab3d998dd8/miaird/src/miplay) at revision `c7b381d83a82b631716a4bf01fff29ab3d998dd8`. Its [MIT license and copyright notice](LICENSE) are retained here.

* `src/safety.rs` adapts the upstream [safety.rs](https://github.com/Luqijian/miair-play/blob/c7b381d83a82b631716a4bf01fff29ab3d998dd8/miaird/src/miplay/safety.rs) for the RustCrypto 0.13 HMAC API, bytewise lowercase hexadecimal formatting and Rust's fixed-size slice iteration and length checks.
* `src/handshake.rs` contains `legacy_challenge_response` and `EMPTY_MEDIA_INFO_EX` from [protocol.rs](https://github.com/Luqijian/miair-play/blob/c7b381d83a82b631716a4bf01fff29ab3d998dd8/miaird/src/miplay/protocol.rs) with the corresponding imports and hexadecimal formatting changes.
* The small `src/protocol.rs` adapter is maintained by HyperConnect. It implements only the record types and codec used at this boundary. The host application creates the initial request, checks the response and requires mutual authentication on the same connection before accepting device queries or playback commands.

The local Cargo manifest describes this subset. The rest of MiAirPlay is not linked.
