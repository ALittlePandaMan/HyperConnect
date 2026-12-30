# Third-Party Notices

HyperConnect is an independent community project. The MIT license in the repository root covers original project code. Third-party components and artwork retain their own terms. It does not bundle Xiaomi executables, DLLs, certificates, or private keys.

## Embedded MiPlay receiver

The Windows client embeds [hc-audio-receiver](crates/hc-audio-receiver/README.md)
in its main process. The receiver uses the MIT-licensed authentication modules
from MiAirPlay. See the [origin and changes](crates/hc-audio-receiver/vendor/mi-channel/ORIGIN.md),
[upstream MIT notice](crates/hc-audio-receiver/vendor/mi-channel/LICENSE)
and [receiver dependency notices](crates/hc-audio-receiver/THIRD_PARTY_NOTICES.md).
The receiver uses Windows Media Foundation and WASAPI for playback.

## OpenStreetMap

Map data © [OpenStreetMap contributors](https://www.openstreetmap.org/copyright).
The [Open Database License 1.0](https://opendatacommons.org/licenses/odbl/1-0/)
applies to the data and the optional derived Guangdong database. No regional map database is bundled with the source tree.
The interactive online layer uses the standard OSM tile service under its
[tile usage policy](https://operations.osmfoundation.org/policies/tiles/).

## Referenced Specifications / Public Projects

- **`ZeroFormStudio/HyperClix` v1.0.0** (MIT License) — `https://github.com/ZeroFormStudio/HyperClix`
  - Reference revision: `94b9a26b1e259dbabd934d2bbdb98b9ced27fae0`
  - We also consulted [v1.1.0](https://github.com/ZeroFormStudio/HyperClix/tree/37d8b46d3879e41a09bfaf4e33433661655b8b13) for the account, enrollment, recent app and display message formats. The same [MIT notice](https://github.com/ZeroFormStudio/HyperClix/blob/37d8b46d3879e41a09bfaf4e33433661655b8b13/LICENSE) applies to both versions. The Windows client adapts the RTSP helpers and WFD negotiation from `hyperclix-media` in `crates/hc-runtime/src/native/cast/`. Its renderer and decoder use GPUI and Windows Media Foundation.
  - Preserved MIT notice for reference:
    > Copyright (c) 2026 linglitel
    >
    > Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:
    >
    > The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.
    >
    > THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

## Xiaomi HyperConnect icons

The transfer feedback uses the file icons from the installed renderer and
the Lucide check path it references. [Transfer icon inventory](docs/share-icons-644.json)
records the source locations of the ten file icons. The small pointer is
drawn locally to match the shape of the CSS popover.

This Windows client uses icons from Xiaomi HyperConnect 2.0.6.644 in
`crates/hc-app/assets/mi`. The [asset inventory](docs/icon-sources-644.json)
identifies the original components and files. Xiaomi and the respective
rightsholders retain their rights in these graphics. The project's source-code
license does not grant redistribution rights to these assets. This is an
independent implementation.

## Lucide and Feather

The icon set includes SVG paths from lucide-react 0.577.0 as used by
the installed renderer. The [inventory](docs/icon-sources-644.json)
identifies the relevant files. See the [bundled license text](docs/lucide-0.577.0-LICENSE.txt)
and [upstream license](https://github.com/lucide-icons/lucide/blob/0.577.0/LICENSE)
for the Lucide and Feather notices.

## Fonts

The client can use [MiSans](https://hyperos.mi.com/font/) by Xiaomi Corporation if installed. No font file is included. System fonts provide the fallback.

## Cargo dependencies

The [workspace lockfile](Cargo.lock) records the dependency versions. Each dependency keeps its own license. The Windows UI uses GPUI (Apache-2.0). For component metadata, run `cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc`. The receiver notices cover its own dependency graph only.

## Nearby discovery references

[Tandem](https://github.com/wumai2580/tandem/blob/89274a33d0ef4a8ae9a68e5767c221883ed5e907/tandem/mtapc.py) was consulted for Bluetooth advertisement fields. The diagnostic does not implement its credential or certificate handling.

MIT License

Copyright (c) 2026 Tandem contributors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

[NekoDrop](https://github.com/zheznanohana/nekodrop/tree/586f9527f56fd250da98c6795ca281a0f3135c3e/rust/crates/nekodrop-xiaomi/src/lyra) (GPL-2.0-only) was consulted to compare discovery fields. Its source and binaries are not distributed with this build.

## Aurum807/mi-hyperconnect-lite

The [LAN components](vendor/README.md) adapt portions of the Rust session, MiShare, MiExpress and UniversalClipboard code, protocol definitions and message helpers from [commit 5972075](https://github.com/Aurum807/mi-hyperconnect-lite/tree/5972075bd740d3b61809c621c7272835e57874d5). Preserve the following MIT notice and the [upstream dependency notices](vendor/mi-lan/THIRD_PARTY_NOTICES.md) when distributing copies.

The personal Xiaomi Account QR flow and opt-in cloud sign-in in hc-account reference the interactive QR lifecycle and per-session callback handling in [qr.rs](https://github.com/Aurum807/mi-hyperconnect-lite/blob/5972075bd740d3b61809c621c7272835e57874d5/crates/core/src/identity/qr.rs). The reference implementation is MIT licensed. This license applies to source code. Access to cloud services requires separate authorization.

MIT License

Copyright (c) 2026 Aurum807

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## Tabler Icons

The device detail card uses the filled bell and location icons from [Tabler Icons](https://github.com/tabler/tabler-icons/tree/main/icons/filled). Their license is also included in [assets/tabler](crates/hc-app/assets/tabler/LICENSE).

MIT License

Copyright (c) 2020-2026 Paweł Kuna

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
