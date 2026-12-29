# Third-Party Licenses

OneSH v0.1 embeds the following pinned upstream CLI release binaries, compressed
with zstd inside the single `onesh` executable. Full license texts are stored in
`licenses/`; hashes and upstream URLs are pinned in `bundle.toml`.

| Component | Version | License | Upstream source | SHA-256 (binary) | License texts |
|---|---|---|---|---|---|
| ripgrep (`rg`) | 16.0.0 | MIT OR Unlicense | https://github.com/BurntSushi/ripgrep/releases/download/16.0.0/ripgrep-16.0.0-x86_64-unknown-linux-musl.tar.gz | `a60f4ad2206cb0234c077d9789231fd8a0f9895ff2e2dbbb3d2c944dc14b2613` | `licenses/ripgrep-LICENSE-MIT`, `licenses/ripgrep-UNLICENSE` |
| fd | 10.5.2 | MIT OR Apache-2.0 | https://github.com/sharkdp/fd/releases/download/v10.5.2/fd-v10.5.2-x86_64-unknown-linux-musl.tar.gz | `bd664fa3c5c4919234adf2b489c4b7ec47282e8e926c012e3f67112cf9f8c182` | `licenses/fd-LICENSE-MIT`, `licenses/fd-LICENSE-APACHE` |
| jq | 1.8.2 | MIT | https://github.com/jqlang/jq/releases/download/jq-1.8.2/jq-linux-amd64 | `b1c22172dd303f3be49e935aa56aa48a8b7a46e0bc838b4997d3bb451495870f` | `licenses/jq-COPYING` |
| ast-grep | 0.51.4 | MIT | https://github.com/ast-grep/ast-grep/releases/download/0.51.4/app-x86_64-unknown-linux-gnu.zip | `5ceda19837666c23f196d802402e17d13ce5b1bc9af3a9fb0d6e5cb8f96568b4` | `licenses/ast-grep-LICENSE` |
| sd | 1.1.0 | MIT | https://github.com/chmln/sd/releases/download/v1.1.0/sd-v1.1.0-x86_64-unknown-linux-musl.tar.gz | `302e73682783eeeaee5d8be154d1bb9eb855f562f1537f3a77cfe58d2838a29e` | `licenses/sd-LICENSE` |

Note: the `ast-grep` release archive also contains an `sg` binary; OneSH does not
extract or expose an `sg` alias (see plan §3.3).

OneSH itself is MIT licensed (see `Cargo.toml`).
