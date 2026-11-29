# Third-party content shipped with the engine

Rust and Python dependencies are license-checked by `cargo-deny` (`deny.toml`) and listed in `Cargo.lock` / `uv.lock`. This file lists third-party **content** in the repository, which ends up in cooked game data.

| Content | Location | License | Shipped as |
|---|---|---|---|
| JetBrains Mono Regular (font) | `engine/content/Fonts/JetBrainsMono-Regular.ttf` | SIL Open Font License 1.1 ([`JetBrainsMono-OFL.txt`](../engine/content/Fonts/JetBrainsMono-OFL.txt)) | A distance-field atlas cooked from it (`Engine/Fonts/Mono`), bundled with games. The OFL allows bundling and embedding with software; the font may not be sold on its own, and modified versions must not use the reserved font name |

When adding content: check its license first (no non-commercial or attribution-free-incompatible terms), keep the license text next to the file, and add a row here.
