# Third-party content shipped with the engine

Rust and Python dependencies are license-checked by `cargo-deny` (`deny.toml`) and listed in `Cargo.lock` / `uv.lock`. This file lists third-party **content** in the repository, which ends up in cooked game data.

| Content | Location | License | Shipped as |
|---|---|---|---|
| JetBrains Mono Regular (font) | `engine/content/Fonts/JetBrainsMono-Regular.ttf` | SIL Open Font License 1.1 ([`JetBrainsMono-OFL.txt`](../engine/content/Fonts/JetBrainsMono-OFL.txt)) | A distance-field atlas cooked from it (`Engine/Fonts/Mono`), bundled with games. The OFL allows bundling and embedding with software; the font may not be sold on its own, and modified versions must not use the reserved font name |
| Atkinson Hyperlegible Next and Mono (fonts) | `tools/dashboard/fonts/` | SIL Open Font License 1.1 ([`OFL.txt`](../tools/dashboard/fonts/OFL.txt)) | Not shipped with games: the engine status dashboard's typefaces (`fe dashboard`) |
| Atkinson Hyperlegible Bold (glyph outlines) | `docs/brand/fatengine-logo-*.svg`, `.png` | SIL Open Font License 1.1 (font not committed; see [`docs/brand/README.md`](brand/README.md)) | The "FatEngine" name in the logo, converted to outlines. The OFL does not restrict artwork made with the font |
| d3 v7.9.0 (JavaScript library) | `tools/dashboard/vendor/d3.v7.min.js` | ISC ([`d3-LICENSE.txt`](../tools/dashboard/vendor/d3-LICENSE.txt)) | Not shipped with games: charts of the offline status dashboard |

When adding content: check its license first (no non-commercial or attribution-free-incompatible terms), keep the license text next to the file, and add a row here.
