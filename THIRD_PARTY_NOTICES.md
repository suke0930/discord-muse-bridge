# Third-party notices — discord-muse-bridge 1.0.0

Linux x86_64（`x86_64-unknown-linux-gnu`、Rust 1.94.0）の Release ビルドで使用したクレートとライセンスを示す。各行のライセンスは配布元の Cargo マニフェストにある表記。`OR` と旧形式の `/` は選択、`AND` は併用、`WITH` は例外条項を表す。

## Server と Client の依存クレート

`Cargo.lock` と各バイナリの `cargo tree --locked --target x86_64-unknown-linux-gnu -e normal` を照合し、名前と版の組で集計した。ビルド専用・テスト専用・他のターゲット専用の依存は除いた。表の各列には次の順で確認できた根拠を示す。

- **リンク**：最終リンクマップにそのクレートのアーカイブから取り込まれたセクションがある。
- **パス**：アーカイブ単位の記録はないが、実行ファイルにその版のソースパスが残っている。
- **マクロ**：コンパイル時にコードを生成する手続きマクロ。
- **依存**：通常依存の解決対象。インライン化、型・定数の利用、未使用コードの除去などがあり、実行ファイルに残ったかどうかは個別に確定できない。
- **—**：そのバイナリの通常依存に含まれない。

| クレート | 版 | Server | Client | ライセンス |
|---|---|---|---|---|
| `aho-corasick` | 1.1.5 | リンク | — | Unlicense OR MIT |
| `anyhow` | 1.0.105 | リンク | リンク | MIT OR Apache-2.0 |
| `atomic-waker` | 1.1.2 | リンク | — | Apache-2.0 OR MIT |
| `aws-lc-rs` | 1.20.0 | リンク | リンク | ISC AND (Apache-2.0 OR ISC) |
| `aws-lc-sys` | 0.48.0 | リンク | リンク | ISC AND (Apache-2.0 OR ISC) AND Apache-2.0 AND MIT AND BSD-3-Clause AND (Apache-2.0 OR ISC OR MIT) AND (Apache-2.0 OR ISC OR MIT-0) |
| `base64` | 0.22.1 | リンク | — | MIT OR Apache-2.0 |
| `base64` | 0.23.1 | リンク | — | MIT OR Apache-2.0 |
| `bitflags` | 2.13.2 | 依存 | 依存 | MIT OR Apache-2.0 |
| `block-buffer` | 0.10.4 | 依存 | 依存 | MIT OR Apache-2.0 |
| `block-buffer` | 0.12.3 | 依存 | — | MIT OR Apache-2.0 |
| `bytes` | 1.12.2 | リンク | リンク | MIT |
| `cfg-if` | 1.0.5 | 依存 | 依存 | MIT OR Apache-2.0 |
| `const-oid` | 0.10.3 | 依存 | — | Apache-2.0 OR MIT |
| `cpufeatures` | 0.2.17 | 依存 | 依存 | MIT OR Apache-2.0 |
| `cpufeatures` | 0.3.2 | 依存 | — | MIT OR Apache-2.0 |
| `crypto-common` | 0.1.7 | 依存 | 依存 | MIT OR Apache-2.0 |
| `crypto-common` | 0.2.2 | 依存 | — | MIT OR Apache-2.0 |
| `data-encoding` | 2.11.1 | リンク | リンク | MIT |
| `deranged` | 0.5.9 | 依存 | — | MIT OR Apache-2.0 |
| `digest` | 0.10.7 | 依存 | 依存 | MIT OR Apache-2.0 |
| `digest` | 0.11.3 | 依存 | — | MIT OR Apache-2.0 |
| `displaydoc` | 0.2.7 | マクロ | マクロ | MIT OR Apache-2.0 |
| `dotenvy` | 0.15.7 | リンク | リンク | MIT |
| `emojis` | 0.9.1 | リンク | — | (MIT OR Apache-2.0) AND Unicode-3.0 |
| `fallible-iterator` | 0.3.0 | 依存 | — | MIT/Apache-2.0 |
| `fallible-streaming-iterator` | 0.1.9 | 依存 | — | MIT/Apache-2.0 |
| `fastrand` | 2.5.0 | リンク | — | Apache-2.0 OR MIT |
| `form_urlencoded` | 1.2.3 | 依存 | 依存 | MIT OR Apache-2.0 |
| `futures-channel` | 0.3.34 | パス | — | MIT OR Apache-2.0 |
| `futures-core` | 0.3.34 | リンク | リンク | MIT OR Apache-2.0 |
| `futures-macro` | 0.3.34 | マクロ | マクロ | MIT OR Apache-2.0 |
| `futures-sink` | 0.3.34 | 依存 | 依存 | MIT OR Apache-2.0 |
| `futures-task` | 0.3.34 | 依存 | 依存 | MIT OR Apache-2.0 |
| `futures-util` | 0.3.34 | リンク | 依存 | MIT OR Apache-2.0 |
| `generic-array` | 0.14.7 | 依存 | 依存 | MIT |
| `getrandom` | 0.3.4 | リンク | リンク | MIT OR Apache-2.0 |
| `getrandom` | 0.4.4 | リンク | — | MIT OR Apache-2.0 |
| `http` | 1.6.0 | リンク | リンク | MIT OR Apache-2.0 |
| `http-body` | 1.1.0 | 依存 | — | MIT |
| `http-body-util` | 0.1.5 | パス | — | MIT |
| `httparse` | 1.10.1 | リンク | リンク | MIT OR Apache-2.0 |
| `hybrid-array` | 0.4.16 | 依存 | — | MIT OR Apache-2.0 |
| `hyper` | 1.13.1 | リンク | — | MIT |
| `hyper-rustls` | 0.27.11 | リンク | — | Apache-2.0 OR ISC OR MIT |
| `hyper-util` | 0.1.22 | リンク | — | MIT |
| `icu_collections` | 2.4.0 | リンク | リンク | Unicode-3.0 |
| `icu_locale_core` | 2.4.0 | 依存 | 依存 | Unicode-3.0 |
| `icu_normalizer` | 2.4.0 | リンク | リンク | Unicode-3.0 |
| `icu_normalizer_data` | 2.4.0 | 依存 | 依存 | Unicode-3.0 |
| `icu_properties` | 2.4.0 | 依存 | 依存 | Unicode-3.0 |
| `icu_properties_data` | 2.4.0 | 依存 | 依存 | Unicode-3.0 |
| `icu_provider` | 2.4.0 | 依存 | 依存 | Unicode-3.0 |
| `idna` | 1.1.0 | リンク | リンク | MIT OR Apache-2.0 |
| `idna_adapter` | 1.2.2 | 依存 | 依存 | Apache-2.0 OR MIT |
| `ipnet` | 2.12.3 | リンク | — | MIT OR Apache-2.0 |
| `itoa` | 1.0.19 | リンク | リンク | MIT OR Apache-2.0 |
| `libc` | 0.2.192 | 依存 | 依存 | MIT OR Apache-2.0 |
| `libsqlite3-sys` | 0.41.0 | リンク | — | MIT |
| `linux-raw-sys` | 0.12.1 | 依存 | 依存 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| `litemap` | 0.8.3 | 依存 | 依存 | Unicode-3.0 |
| `log` | 0.4.35 | リンク | リンク | MIT OR Apache-2.0 |
| `memchr` | 2.8.4 | リンク | リンク | Unlicense OR MIT |
| `mio` | 1.2.6 | リンク | リンク | MIT |
| `num-conv` | 0.2.2 | 依存 | — | MIT OR Apache-2.0 |
| `num-traits` | 0.2.19 | 依存 | — | MIT OR Apache-2.0 |
| `once_cell` | 1.21.4 | 依存 | 依存 | MIT OR Apache-2.0 |
| `openssl-probe` | 0.2.2 | リンク | リンク | MIT OR Apache-2.0 |
| `ordered-float` | 2.10.1 | 依存 | — | MIT |
| `percent-encoding` | 2.3.2 | リンク | リンク | MIT OR Apache-2.0 |
| `phf` | 0.13.1 | パス | — | MIT |
| `phf_shared` | 0.13.1 | パス | — | MIT |
| `pin-project-lite` | 0.2.19 | 依存 | 依存 | Apache-2.0 OR MIT |
| `potential_utf` | 0.1.6 | 依存 | 依存 | Unicode-3.0 |
| `powerfmt` | 0.2.1 | 依存 | — | MIT OR Apache-2.0 |
| `ppv-lite86` | 0.2.21 | 依存 | 依存 | MIT OR Apache-2.0 |
| `proc-macro2` | 1.0.113 | 依存 | 依存 | MIT OR Apache-2.0 |
| `quote` | 1.0.47 | 依存 | 依存 | MIT OR Apache-2.0 |
| `rand` | 0.9.5 | リンク | リンク | MIT OR Apache-2.0 |
| `rand_chacha` | 0.9.0 | リンク | リンク | MIT OR Apache-2.0 |
| `rand_core` | 0.9.5 | 依存 | 依存 | MIT OR Apache-2.0 |
| `regex` | 1.13.2 | リンク | — | MIT OR Apache-2.0 |
| `regex-automata` | 0.4.19 | リンク | — | MIT OR Apache-2.0 |
| `regex-syntax` | 0.8.12 | リンク | — | MIT OR Apache-2.0 |
| `reqwest` | 0.13.5 | リンク | — | MIT OR Apache-2.0 |
| `rusqlite` | 0.44.0 | リンク | — | MIT |
| `rustix` | 1.1.7 | 依存 | リンク | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT |
| `rustls` | 0.23.49 | リンク | リンク | Apache-2.0 OR ISC OR MIT |
| `rustls-native-certs` | 0.8.5 | リンク | リンク | Apache-2.0 OR ISC OR MIT |
| `rustls-pemfile` | 2.2.0 | リンク | — | Apache-2.0 OR ISC OR MIT |
| `rustls-pki-types` | 1.16.0 | リンク | リンク | MIT OR Apache-2.0 |
| `rustls-platform-verifier` | 0.7.1 | リンク | — | MIT OR Apache-2.0 |
| `rustls-webpki` | 0.103.17 | リンク | リンク | ISC |
| `serde` | 1.0.230 | リンク | 依存 | MIT OR Apache-2.0 |
| `serde-value` | 0.7.0 | リンク | — | MIT |
| `serde_core` | 1.0.230 | リンク | リンク | MIT OR Apache-2.0 |
| `serde_derive` | 1.0.230 | マクロ | マクロ | MIT OR Apache-2.0 |
| `serde_json` | 1.0.157 | リンク | リンク | MIT OR Apache-2.0 |
| `serde_repr` | 0.1.21 | マクロ | — | MIT OR Apache-2.0 |
| `serde_spanned` | 1.1.3 | リンク | リンク | MIT OR Apache-2.0 |
| `sha1` | 0.10.7 | リンク | リンク | MIT OR Apache-2.0 |
| `sha1_smol` | 1.0.1 | リンク | — | BSD-3-Clause |
| `sha2` | 0.11.3 | リンク | — | MIT OR Apache-2.0 |
| `simdutf8` | 0.1.5 | リンク | — | MIT OR Apache-2.0 |
| `siphasher` | 1.0.6 | 依存 | — | MIT OR Apache-2.0 |
| `slab` | 0.4.12 | 依存 | 依存 | MIT |
| `smallvec` | 1.16.7 | パス | パス | MIT OR Apache-2.0 |
| `socket2` | 0.6.7 | リンク | リンク | MIT OR Apache-2.0 |
| `stable_deref_trait` | 1.2.1 | 依存 | 依存 | MIT OR Apache-2.0 |
| `subtle` | 2.6.1 | 依存 | 依存 | BSD-3-Clause |
| `syn` | 3.0.12 | 依存 | 依存 | MIT OR Apache-2.0 |
| `sync_wrapper` | 1.0.3 | 依存 | — | Apache-2.0 |
| `synstructure` | 0.14.0 | 依存 | 依存 | MIT |
| `thiserror` | 2.0.27 | 依存 | 依存 | MIT OR Apache-2.0 |
| `thiserror-impl` | 2.0.27 | マクロ | マクロ | MIT OR Apache-2.0 |
| `time` | 0.3.55 | リンク | — | MIT OR Apache-2.0 |
| `time-core` | 0.1.9 | 依存 | — | MIT OR Apache-2.0 |
| `tinystr` | 0.8.5 | 依存 | 依存 | Unicode-3.0 |
| `tokio` | 1.55.1 | リンク | リンク | MIT |
| `tokio-macros` | 2.7.2 | マクロ | マクロ | MIT |
| `tokio-rustls` | 0.26.6 | パス | パス | MIT OR Apache-2.0 |
| `tokio-tungstenite` | 0.28.0 | リンク | リンク | MIT |
| `tokio-util` | 0.7.20 | リンク | — | MIT |
| `tokio-websockets` | 0.13.4 | リンク | — | MIT |
| `toml` | 1.2.3+spec-1.1.0 | リンク | リンク | MIT OR Apache-2.0 |
| `toml_datetime` | 1.1.3+spec-1.1.0 | リンク | リンク | MIT OR Apache-2.0 |
| `toml_parser` | 1.1.7+spec-1.1.0 | リンク | リンク | MIT OR Apache-2.0 |
| `toml_writer` | 1.2.0+spec-1.1.0 | 依存 | 依存 | MIT OR Apache-2.0 |
| `tower` | 0.5.3 | リンク | — | MIT |
| `tower-http` | 0.6.11 | リンク | — | MIT |
| `tower-layer` | 0.3.3 | 依存 | — | MIT |
| `tower-service` | 0.3.3 | 依存 | — | MIT |
| `tracing` | 0.1.45 | リンク | — | MIT |
| `tracing-core` | 0.1.37 | リンク | — | MIT |
| `try-lock` | 0.2.5 | 依存 | — | MIT |
| `tungstenite` | 0.28.0 | リンク | リンク | MIT OR Apache-2.0 |
| `twilight-gateway` | 0.18.0 | リンク | — | ISC |
| `twilight-gateway-queue` | 0.18.0 | リンク | — | ISC |
| `twilight-model` | 0.18.0 | リンク | — | ISC |
| `typenum` | 1.20.1 | 依存 | 依存 | MIT OR Apache-2.0 |
| `unicode-ident` | 1.0.27 | 依存 | 依存 | (MIT OR Apache-2.0) AND Unicode-3.0 |
| `untrusted` | 0.9.0 | リンク | リンク | ISC |
| `url` | 2.5.9 | リンク | リンク | MIT OR Apache-2.0 |
| `utf-8` | 0.7.6 | リンク | リンク | MIT OR Apache-2.0 |
| `utf8_iter` | 1.1.0 | 依存 | 依存 | Apache-2.0 OR MIT |
| `utf_types` | 1.0.0 | リンク | リンク | Apache-2.0 OR MIT |
| `want` | 0.3.2 | リンク | — | MIT |
| `winnow` | 1.0.5 | リンク | リンク | MIT |
| `writeable` | 0.6.4 | 依存 | 依存 | Unicode-3.0 |
| `yoke` | 0.8.4 | 依存 | 依存 | Unicode-3.0 |
| `yoke-derive` | 0.8.4 | マクロ | マクロ | Unicode-3.0 |
| `zerocopy` | 0.8.66 | 依存 | 依存 | BSD-2-Clause OR Apache-2.0 OR MIT |
| `zerofrom` | 0.1.8 | 依存 | 依存 | Unicode-3.0 |
| `zerofrom-derive` | 0.1.8 | マクロ | マクロ | Unicode-3.0 |
| `zeroize` | 1.9.2 | 依存 | 依存 | Apache-2.0 OR MIT |
| `zerotrie` | 0.2.5 | 依存 | 依存 | Unicode-3.0 |
| `zerovec` | 0.11.9 | 依存 | 依存 | Unicode-3.0 |
| `zerovec-derive` | 0.11.7 | マクロ | マクロ | Unicode-3.0 |
| `zmij` | 1.0.23 | リンク | リンク | MIT |

## Rust ツールチェーンからリンクされたクレート

両方のリンクマップにある標準ライブラリとその依存。ビルドに使用した [Rust 1.94.0 の library/Cargo.lock](https://github.com/rust-lang/rust/blob/4a4ef493e3a1488c6e321570238084b38948f6db/library/Cargo.lock) と各マニフェストに従う。`0.0.0` はこのツールチェーン内の版表記。

| クレート | 版 | ライセンス |
|---|---|---|
| `addr2line` | 0.25.1 | Apache-2.0 OR MIT |
| `adler2` | 2.0.1 | 0BSD OR MIT OR Apache-2.0 |
| `alloc` | 0.0.0 | MIT OR Apache-2.0 |
| `compiler_builtins` | 0.1.160 | MIT AND Apache-2.0 WITH LLVM-exception AND (MIT OR Apache-2.0) |
| `core` | 0.0.0 | MIT OR Apache-2.0 |
| `gimli` | 0.32.3 | MIT OR Apache-2.0 |
| `hashbrown` | 0.16.1 | MIT OR Apache-2.0 |
| `memchr` | 2.7.6 | Unlicense OR MIT |
| `miniz_oxide` | 0.8.9 | MIT OR Zlib OR Apache-2.0 |
| `object` | 0.37.3 | Apache-2.0 OR MIT |
| `panic_unwind` | 0.0.0 | MIT OR Apache-2.0 |
| `rustc-demangle` | 0.1.26 | MIT/Apache-2.0 |
| `std` | 0.0.0 | MIT OR Apache-2.0 |
| `std_detect` | 0.1.5 | MIT OR Apache-2.0 |

## 一覧の範囲

この一覧はクレート単位のライセンス情報を示す。`aws-lc-sys` や `libsqlite3-sys` などが同梱するネイティブコードの個別ファイル、動的リンク先の OS ライブラリ、Docker ベースイメージは個別に列挙していない。再配布時は各配布元の著作権表示、ライセンス本文、追加の通知条件を確認する。ツールチェーン、ターゲット、依存関係やビルド設定が変わる場合は再照合する。
