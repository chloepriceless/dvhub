# Hinweise Dritter — Ergänzung für DVhub 1.1 (Rust)

Diese Datei ergänzt `THIRD-PARTY-LICENSES.md` (npm, Python, Frontend, Go-Module, Systemsoftware; Lizenztexte MIT, ISC,
BSD-3-Clause, 0BSD, Apache-2.0 und BSD-2-Clause in Abschnitt 5). Sie liegt im Image unter `/opt/dvhub/` und im
Release-Paket im Hauptordner daneben. Erzeugt mit `scripts/third-party-1.1.py`.

## 1. pvlib-Tabellen (BSD-3-Clause)

Die Koeffiziententabellen des Sonnenstandsalgorithmus in `crates/dvhub-forecast/src/spa_tables.rs` sind unverändert aus
**pvlib python 0.16.1** (`pvlib/spa.py`) übernommen. Dessen Dateikopf nennt „Created by Tony Lorenzo (@alorenzo175),
Univ. of Arizona, 2015“ und verweist auf den NREL-SPA-Algorithmus (I. Reda, A. Andreas, „Solar position algorithm for
solar radiation applications“, NREL/TP-560-34302, 2003; Corrigendum 2008) nur als Literaturquelle; einen eigenen
NREL-Lizenztext enthalten die pvlib-Quellen nicht. Lizenz von pvlib (wörtlich aus `pvlib-0.16.1.dist-info/licenses/LICENSE`):

```text
BSD 3-Clause License

Copyright (c) 2023 pvlib python Contributors
Copyright (c) 2014 PVLIB python Development Team
Copyright (c) 2013 Sandia National Laboratories

All rights reserved.

Redistribution and use in source and binary forms, with or without modification,
are permitted provided that the following conditions are met:

  Redistributions of source code must retain the above copyright notice, this
  list of conditions and the following disclaimer.

  Redistributions in binary form must reproduce the above copyright notice, this
  list of conditions and the following disclaimer in the documentation and/or
  other materials provided with the distribution.

  Neither the name of the copyright holder nor the names of its
  contributors may be used to endorse or promote products derived from
  this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND
ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED
WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE FOR
ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES
(INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES;
LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON
ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

## 2. Rust-Abhängigkeiten im Programm `dvhub` (Laufzeit, aus Cargo.lock)

Jede Zeile: Paket, Version, Lizenz (SPDX), Rechteinhaber (`authors` des Pakets, sonst Copyright-Zeilen seiner
Lizenzdatei). Die Texte stehen in `THIRD-PARTY-LICENSES.md` Abschnitt 5 und, soweit dort nicht vorhanden, in Abschnitt 3 dieser Datei.

| Paket | Version | Lizenz | Rechteinhaber |
|---|---|---|---|
| `adler2` | 2.0.1 | 0BSD OR MIT OR Apache-2.0 | Jonas Schievink; oyvindln |
| `aead` | 0.5.2 | MIT OR Apache-2.0 | RustCrypto Developers |
| `aes` | 0.8.4 | MIT OR Apache-2.0 | RustCrypto Developers |
| `aes-gcm` | 0.10.3 | Apache-2.0 OR MIT | RustCrypto Developers |
| `ahash` | 0.8.16 | MIT OR Apache-2.0 | Tom Kaitchuck |
| `alloc-no-stdlib` | 2.0.4 | BSD-3-Clause | Daniel Reiter Horn |
| `alloc-stdlib` | 0.2.4 | BSD-3-Clause | Daniel Reiter Horn |
| `anyhow` | 1.0.105 | MIT OR Apache-2.0 | David Tolnay |
| `arrow-bit-utils` | 60.3.0 | Apache-2.0 | Apache Arrow |
| `ascii` | 1.1.0 | Apache-2.0 OR MIT | Thomas Bahn; Torbjørn Birch Moltu; Simon Sapin |
| `async-trait` | 0.1.95 | MIT OR Apache-2.0 | David Tolnay |
| `atomic-waker` | 1.1.2 | Apache-2.0 OR MIT | Stjepan Glavina; Contributors to futures-rs |
| `axum` | 0.8.9 | MIT | Copyright (c) 2019 axum Contributors |
| `axum-core` | 0.5.6 | MIT | Copyright (c) 2019–2025 axum Contributors |
| `base16ct` | 1.0.0 | Apache-2.0 OR MIT | RustCrypto Developers |
| `base64` | 0.22.1 | MIT OR Apache-2.0 | Marshall Pierce |
| `base64` | 0.23.1 | MIT OR Apache-2.0 | Marshall Pierce |
| `base64ct` | 1.8.3 | Apache-2.0 OR MIT | RustCrypto Developers |
| `bitflags` | 2.13.2 | MIT OR Apache-2.0 | The Rust Project Developers |
| `block-buffer` | 0.10.4 | MIT OR Apache-2.0 | RustCrypto Developers |
| `block-buffer` | 0.12.2 | MIT OR Apache-2.0 | RustCrypto Developers |
| `brotli` | 8.0.4 | BSD-3-Clause AND MIT | Daniel Reiter Horn; The Brotli Authors |
| `brotli-decompressor` | 5.0.3 | BSD-3-Clause/MIT | Daniel Reiter Horn; The Brotli Authors |
| `byteorder` | 1.5.1 | Unlicense OR MIT | Andrew Gallant |
| `bytes` | 1.12.2 | MIT | Carl Lerche; Sean McArthur |
| `cfg-if` | 1.0.5 | MIT OR Apache-2.0 | Alex Crichton |
| `chacha20` | 0.10.2 | MIT OR Apache-2.0 | RustCrypto Developers |
| `chacha20` | 0.9.1 | Apache-2.0 OR MIT | RustCrypto Developers |
| `chacha20poly1305` | 0.10.1 | Apache-2.0 OR MIT | RustCrypto Developers |
| `chrono` | 0.4.46 | MIT OR Apache-2.0 | Copyright (c) 2014, Kang Seonghoon. / copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, |
| `chrono-tz` | 0.10.4 | MIT OR Apache-2.0 | Copyright (c) 2016-2024 Benjamin Sago & the chronotope maintainers / copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, |
| `chunked_transfer` | 1.5.0 | MIT OR Apache-2.0 | Corey Farwell |
| `cipher` | 0.4.4 | MIT OR Apache-2.0 | RustCrypto Developers |
| `cmov` | 0.5.4 | Apache-2.0 OR MIT | RustCrypto Developers |
| `const-oid` | 0.10.3 | Apache-2.0 OR MIT | RustCrypto Developers |
| `const-random` | 0.1.20 | MIT OR Apache-2.0 | Tom Kaitchuck |
| `const-random-macro` | 0.1.18 | MIT OR Apache-2.0 | Tom Kaitchuck |
| `cpubits` | 0.1.1 | MIT OR Apache-2.0 | RustCrypto Developers |
| `cpufeatures` | 0.2.17 | MIT OR Apache-2.0 | RustCrypto Developers |
| `cpufeatures` | 0.3.1 | MIT OR Apache-2.0 | RustCrypto Developers |
| `crc32fast` | 1.5.6 | MIT OR Apache-2.0 | Sam Rijs; Alex Crichton |
| `crunchy` | 0.2.4 | MIT | Eira Fransham |
| `crypto-bigint` | 0.7.12 | Apache-2.0 OR MIT | RustCrypto Developers |
| `crypto-common` | 0.1.7 | MIT OR Apache-2.0 | RustCrypto Developers |
| `crypto-common` | 0.2.2 | MIT OR Apache-2.0 | RustCrypto Developers |
| `ctr` | 0.9.2 | MIT OR Apache-2.0 | RustCrypto Developers |
| `ctutils` | 0.4.9 | Apache-2.0 OR MIT | RustCrypto Developers |
| `curve25519-dalek` | 5.1.0 | BSD-3-Clause | Isis Lovecruft; Henry de Valence |
| `data-encoding` | 2.11.1 | MIT | Copyright (c) 2015-2020 Julien Cretin / Copyright (c) 2017-2020 Google Inc. |
| `deadpool` | 0.13.1 | MIT OR Apache-2.0 | Michael P. Jung |
| `deadpool-postgres` | 0.14.2 | MIT OR Apache-2.0 | Michael P. Jung |
| `deadpool-runtime` | 0.3.1 | MIT OR Apache-2.0 | Michael P. Jung |
| `der` | 0.8.3 | Apache-2.0 OR MIT | RustCrypto Developers |
| `der_derive` | 0.8.0 | Apache-2.0 OR MIT | RustCrypto Developers |
| `digest` | 0.10.7 | MIT OR Apache-2.0 | RustCrypto Developers |
| `digest` | 0.11.3 | MIT OR Apache-2.0 | RustCrypto Developers |
| `displaydoc` | 0.2.7 | MIT OR Apache-2.0 | Jane Lusby |
| `dyn-clone` | 1.0.20 | MIT OR Apache-2.0 | David Tolnay |
| `ecdsa` | 0.17.1 | Apache-2.0 OR MIT | RustCrypto Developers |
| `ed25519` | 3.0.0 | Apache-2.0 OR MIT | RustCrypto Developers |
| `ed25519-dalek` | 3.0.0 | BSD-3-Clause | isis lovecruft; Tony Arcieri; Michael Rosenberg |
| `elliptic-curve` | 0.14.3 | Apache-2.0 OR MIT | RustCrypto Developers |
| `equivalent` | 1.0.3 | Apache-2.0 OR MIT | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `errno` | 0.3.15 | MIT OR Apache-2.0 | Chris Wong; Dan Gohman |
| `fallible-iterator` | 0.2.0 | MIT/Apache-2.0 | Steven Fackler |
| `fastrand` | 2.5.0 | Apache-2.0 OR MIT | Stjepan Glavina |
| `ff` | 0.14.0 | MIT/Apache-2.0 | Sean Bowe; Jack Grigg |
| `fixedbitset` | 0.5.9 | MIT OR Apache-2.0 | bluss |
| `flagset` | 0.4.7 | Apache-2.0 | Nathaniel McCallum |
| `flate2` | 1.2.0 | MIT OR Apache-2.0 | Alex Crichton; Josh Triplett |
| `flume` | 0.11.1 | Apache-2.0/MIT | Joshua Barretto |
| `fnv` | 1.0.7 | Apache-2.0 / MIT | Alex Crichton |
| `foldhash` | 0.2.0 | Zlib | Orson Peters |
| `form_urlencoded` | 1.2.3 | MIT OR Apache-2.0 | The rust-url developers |
| `futures-channel` | 0.3.34 | MIT OR Apache-2.0 | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `futures-core` | 0.3.34 | MIT OR Apache-2.0 | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `futures-io` | 0.3.34 | MIT OR Apache-2.0 | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `futures-macro` | 0.3.34 | MIT OR Apache-2.0 | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `futures-sink` | 0.3.34 | MIT OR Apache-2.0 | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `futures-task` | 0.3.34 | MIT OR Apache-2.0 | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `futures-util` | 0.3.34 | MIT OR Apache-2.0 | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `generic-array` | 0.14.7 | MIT | Bartłomiej Kamiński; Aaron Trent |
| `getrandom` | 0.2.17 | MIT OR Apache-2.0 | The Rand Project Developers |
| `getrandom` | 0.3.4 | MIT OR Apache-2.0 | The Rand Project Developers |
| `getrandom` | 0.4.4 | MIT OR Apache-2.0 | The Rand Project Developers |
| `ghash` | 0.5.1 | Apache-2.0 OR MIT | RustCrypto Developers |
| `group` | 0.14.0 | MIT/Apache-2.0 | Sean Bowe; Jack Grigg |
| `h2` | 0.4.21 | MIT | Carl Lerche; Sean McArthur |
| `half` | 2.7.1 | MIT OR Apache-2.0 | Kathryn Long |
| `hashbrown` | 0.17.2 | MIT OR Apache-2.0 | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `heck` | 0.5.0 | MIT OR Apache-2.0 | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `hex` | 0.4.3 | MIT OR Apache-2.0 | KokaKiwi |
| `hkdf` | 0.12.4 | MIT OR Apache-2.0 | RustCrypto Developers |
| `hkdf` | 0.13.0 | MIT OR Apache-2.0 | RustCrypto Developers |
| `hmac` | 0.12.1 | MIT OR Apache-2.0 | RustCrypto Developers |
| `hmac` | 0.13.0 | MIT OR Apache-2.0 | RustCrypto Developers |
| `http` | 1.6.0 | MIT OR Apache-2.0 | Alex Crichton; Carl Lerche; Sean McArthur |
| `http-body` | 1.1.0 | MIT | Carl Lerche; Lucio Franco; Sean McArthur |
| `http-body-util` | 0.1.5 | MIT | Carl Lerche; Lucio Franco; Sean McArthur |
| `http-range-header` | 0.4.2 | MIT | Copyright (c) 2021 MarcusGrass |
| `httparse` | 1.10.1 | MIT OR Apache-2.0 | Sean McArthur |
| `httpdate` | 1.0.3 | MIT OR Apache-2.0 | Pyfisch |
| `hybrid-array` | 0.4.15 | MIT OR Apache-2.0 | RustCrypto Developers |
| `hyper` | 1.13.1 | MIT | Sean McArthur |
| `hyper-rustls` | 0.27.10 | Apache-2.0 OR ISC OR MIT | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `hyper-util` | 0.1.23 | MIT | Sean McArthur |
| `iana-time-zone` | 0.1.65 | MIT OR Apache-2.0 | Andrew Straw; René Kijewski; Ryan Lopopolo |
| `icu_collections` | 2.4.0 | Unicode-3.0 | The ICU4X Project Developers |
| `icu_locale_core` | 2.4.0 | Unicode-3.0 | The ICU4X Project Developers |
| `icu_normalizer` | 2.4.0 | Unicode-3.0 | The ICU4X Project Developers |
| `icu_normalizer_data` | 2.4.0 | Unicode-3.0 | The ICU4X Project Developers |
| `icu_properties` | 2.4.0 | Unicode-3.0 | The ICU4X Project Developers |
| `icu_properties_data` | 2.4.0 | Unicode-3.0 | The ICU4X Project Developers |
| `icu_provider` | 2.4.0 | Unicode-3.0 | The ICU4X Project Developers |
| `idna` | 1.1.0 | MIT OR Apache-2.0 | The rust-url developers |
| `idna_adapter` | 1.2.2 | Apache-2.0 OR MIT | The rust-url developers |
| `if-addrs` | 0.13.4 | MIT OR BSD-3-Clause | MaidSafe Developers; Messense Lv |
| `indexmap` | 2.14.2 | Apache-2.0 OR MIT | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `inout` | 0.1.4 | MIT OR Apache-2.0 | RustCrypto Developers |
| `ipnet` | 2.12.3 | MIT OR Apache-2.0 | Kris Price |
| `itoa` | 1.0.19 | MIT OR Apache-2.0 | David Tolnay |
| `lazy_static` | 1.5.1 | MIT OR Apache-2.0 | Marvin Löbel |
| `libc` | 0.2.192 | MIT OR Apache-2.0 | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `libm` | 0.2.16 | MIT | Alex Crichton; Amanieu d'Antras; Jorge Aparicio; Trevor Gross |
| `linux-raw-sys` | 0.12.1 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | Dan Gohman |
| `litemap` | 0.8.3 | Unicode-3.0 | The ICU4X Project Developers |
| `lock_api` | 0.4.14 | MIT OR Apache-2.0 | Amanieu d'Antras |
| `log` | 0.4.35 | MIT OR Apache-2.0 | The Rust Project Developers |
| `lru-slab` | 0.1.3 | MIT OR Apache-2.0 OR Zlib | Benjamin Saunders |
| `matchit` | 0.8.4 | MIT AND BSD-3-Clause | Ibraheem Ahmed |
| `matrixmultiply` | 0.3.11 | MIT/Apache-2.0 | bluss; R. Janis Goldschmidt |
| `md-5` | 0.11.0 | MIT OR Apache-2.0 | RustCrypto Developers |
| `mdns-sd` | 0.13.11 | Apache-2.0 OR MIT | keepsimple |
| `memchr` | 2.8.4 | Unlicense OR MIT | Andrew Gallant; bluss |
| `microlp` | 0.2.11 | Apache-2.0 | Alexey Zatelepin; Specy |
| `mime` | 0.3.18 | MIT OR Apache-2.0 | Sean McArthur |
| `mime_guess` | 2.0.5 | MIT | Austin Bonander |
| `miniz_oxide` | 0.9.1 | MIT OR Zlib OR Apache-2.0 | Frommi; oyvindln; Rich Geldreich richgel99@gmail.com |
| `mio` | 1.2.5 | MIT | Carl Lerche; Thomas de Zeeuw; Tokio Contributors |
| `ndarray` | 0.17.2 | MIT OR Apache-2.0 | Ulrik Sverdrup "bluss"; Jim Turner |
| `num-bigint` | 0.5.1 | MIT OR Apache-2.0 | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `num-complex` | 0.4.6 | MIT OR Apache-2.0 | The Rust Project Developers |
| `num-integer` | 0.1.47 | MIT OR Apache-2.0 | The Rust Project Developers |
| `num-traits` | 0.2.19 | MIT OR Apache-2.0 | The Rust Project Developers |
| `once_cell` | 1.21.4 | MIT OR Apache-2.0 | Aleksey Kladov |
| `opaque-debug` | 0.3.1 | MIT OR Apache-2.0 | RustCrypto Developers |
| `p256` | 0.14.0 | Apache-2.0 OR MIT | RustCrypto Developers |
| `parking_lot` | 0.12.5 | MIT OR Apache-2.0 | Amanieu d'Antras |
| `parking_lot_core` | 0.9.12 | MIT OR Apache-2.0 | Amanieu d'Antras |
| `parquet` | 60.3.0 | Apache-2.0 | Apache Arrow |
| `pem-rfc7468` | 1.0.0 | Apache-2.0 OR MIT | RustCrypto Developers |
| `percent-encoding` | 2.3.2 | MIT OR Apache-2.0 | The rust-url developers |
| `phf` | 0.12.1 | MIT | Steven Fackler |
| `phf` | 0.13.1 | MIT | Steven Fackler |
| `phf_shared` | 0.12.1 | MIT | Steven Fackler |
| `phf_shared` | 0.13.1 | MIT | Steven Fackler |
| `pin-project-lite` | 0.2.19 | Apache-2.0 OR MIT | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `pkcs8` | 0.11.0 | Apache-2.0 OR MIT | RustCrypto Developers |
| `poly1305` | 0.8.0 | Apache-2.0 OR MIT | RustCrypto Developers |
| `polyval` | 0.6.2 | Apache-2.0 OR MIT | RustCrypto Developers |
| `postgres-derive` | 0.4.10 | MIT OR Apache-2.0 | Steven Fackler |
| `postgres-protocol` | 0.6.13 | MIT OR Apache-2.0 | Steven Fackler |
| `postgres-types` | 0.2.15 | MIT OR Apache-2.0 | Steven Fackler |
| `potential_utf` | 0.1.6 | Unicode-3.0 | The ICU4X Project Developers |
| `ppv-lite86` | 0.2.21 | MIT OR Apache-2.0 | The CryptoCorrosion Contributors |
| `primefield` | 0.14.0 | Apache-2.0 OR MIT | RustCrypto Developers |
| `primeorder` | 0.14.0 | Apache-2.0 OR MIT | RustCrypto Developers |
| `proc-macro2` | 1.0.107 | MIT OR Apache-2.0 | David Tolnay; Alex Crichton |
| `qrcode` | 0.14.1 | MIT OR Apache-2.0 | kennytm |
| `quinn` | 0.11.12 | MIT OR Apache-2.0 | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `quinn-proto` | 0.11.19 | MIT OR Apache-2.0 | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `quinn-udp` | 0.5.16 | MIT OR Apache-2.0 | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `quote` | 1.0.47 | MIT OR Apache-2.0 | David Tolnay |
| `rand` | 0.10.4 | MIT OR Apache-2.0 | The Rand Project Developers; The Rust Project Developers |
| `rand` | 0.9.5 | MIT OR Apache-2.0 | The Rand Project Developers; The Rust Project Developers |
| `rand_chacha` | 0.9.0 | MIT OR Apache-2.0 | The Rand Project Developers; The Rust Project Developers; The CryptoCorrosion Contributors |
| `rand_core` | 0.10.1 | MIT OR Apache-2.0 | The Rand Project Developers |
| `rand_core` | 0.6.4 | MIT OR Apache-2.0 | The Rand Project Developers; The Rust Project Developers |
| `rand_core` | 0.9.5 | MIT OR Apache-2.0 | The Rand Project Developers; The Rust Project Developers |
| `rand_pcg` | 0.10.3 | MIT OR Apache-2.0 | The Rand Project Developers |
| `rawpointer` | 0.2.1 | MIT/Apache-2.0 | bluss |
| `ref-cast` | 1.0.27 | MIT OR Apache-2.0 | David Tolnay |
| `ref-cast-impl` | 1.0.27 | MIT OR Apache-2.0 | David Tolnay |
| `regex-lite` | 0.1.9 | MIT OR Apache-2.0 | The Rust Project Developers; Andrew Gallant |
| `reqwest` | 0.12.28 | MIT OR Apache-2.0 | Sean McArthur |
| `rfc6979` | 0.6.0 | Apache-2.0 OR MIT | RustCrypto Developers |
| `ring` | 0.17.14 | Apache-2.0 AND ISC | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `rumqttc` | 0.25.1 | Apache-2.0 | tekjar |
| `rustc-hash` | 2.1.4 | Apache-2.0 OR MIT | The Rust Project Developers |
| `rustix` | 1.1.7 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | Dan Gohman; Jakub Konka |
| `rustls` | 0.23.48 | Apache-2.0 OR ISC OR MIT | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `rustls-pki-types` | 1.16.0 | MIT OR Apache-2.0 | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `rustls-webpki` | 0.103.17 | ISC | Copyright 2015 Brian Smith. / copyright notice and this permission notice appear in all copies. |
| `ryu` | 1.0.23 | Apache-2.0 OR BSL-1.0 | David Tolnay |
| `schemars` | 1.2.3 | MIT | Graham Esau |
| `schemars_derive` | 1.2.3 | MIT | Graham Esau |
| `scopeguard` | 1.2.0 | MIT OR Apache-2.0 | bluss |
| `sec1` | 0.8.1 | Apache-2.0 OR MIT | RustCrypto Developers |
| `seq-macro` | 0.3.6 | MIT OR Apache-2.0 | David Tolnay |
| `serde` | 1.0.230 | MIT OR Apache-2.0 | Erick Tryzelaar; David Tolnay |
| `serde_core` | 1.0.230 | MIT OR Apache-2.0 | Erick Tryzelaar; David Tolnay |
| `serde_derive` | 1.0.230 | MIT OR Apache-2.0 | Erick Tryzelaar; David Tolnay |
| `serde_derive_internals` | 0.30.0 | MIT OR Apache-2.0 | Erick Tryzelaar; David Tolnay |
| `serde_json` | 1.0.157 | MIT OR Apache-2.0 | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `serde_path_to_error` | 0.1.20 | MIT OR Apache-2.0 | David Tolnay |
| `serde_urlencoded` | 0.7.1 | MIT/Apache-2.0 | Anthony Ramine |
| `serdect` | 0.4.3 | Apache-2.0 OR MIT | RustCrypto Developers |
| `sha1` | 0.10.7 | MIT OR Apache-2.0 | RustCrypto Developers |
| `sha2` | 0.10.9 | MIT OR Apache-2.0 | RustCrypto Developers |
| `sha2` | 0.11.3 | MIT OR Apache-2.0 | RustCrypto Developers |
| `sharded-slab` | 0.1.7 | MIT | Eliza Weisman |
| `signal-hook-registry` | 1.4.9 | MIT OR Apache-2.0 | Michal 'vorner' Vaner; Masaki Hara |
| `signature` | 3.0.0 | Apache-2.0 OR MIT | RustCrypto Developers |
| `simd-adler32` | 0.3.10 | MIT | Marvin Countryman |
| `siphasher` | 1.0.4 | MIT OR Apache-2.0 | Frank Denis |
| `slab` | 0.4.12 | MIT | Carl Lerche |
| `smallvec` | 1.16.6 | MIT OR Apache-2.0 | The Servo Project Developers |
| `socket2` | 0.5.10 | MIT OR Apache-2.0 | Alex Crichton; Thomas de Zeeuw |
| `socket2` | 0.6.5 | MIT OR Apache-2.0 | Alex Crichton; Thomas de Zeeuw |
| `spin` | 0.9.9 | MIT | Mathijs van de Nes; John Ericson; Joshua Barretto |
| `spki` | 0.8.1 | Apache-2.0 OR MIT | RustCrypto Developers |
| `sprs` | 0.11.6 | MIT OR Apache-2.0 | Vincent Barrielle |
| `stable_deref_trait` | 1.2.1 | MIT OR Apache-2.0 | Robert Grosse |
| `stringprep` | 0.1.5 | MIT/Apache-2.0 | Steven Fackler |
| `subtle` | 2.6.1 | BSD-3-Clause | Isis Lovecruft; Henry de Valence |
| `syn` | 2.0.119 | MIT OR Apache-2.0 | David Tolnay |
| `syn` | 3.0.10 | MIT OR Apache-2.0 | David Tolnay |
| `sync_wrapper` | 1.0.3 | Apache-2.0 | Actyx AG |
| `synstructure` | 0.14.0 | MIT | Nika Layzell |
| `thiserror` | 2.0.27 | MIT OR Apache-2.0 | David Tolnay |
| `thiserror-impl` | 2.0.27 | MIT OR Apache-2.0 | David Tolnay |
| `thread_local` | 1.1.10 | MIT OR Apache-2.0 | Amanieu d'Antras |
| `tiny-keccak` | 2.0.2 | CC0-1.0 | debris |
| `tiny_http` | 0.12.2 | MIT OR Apache-2.0 | pierre.krieger1708@gmail.com; Corey Farwell |
| `tinystr` | 0.8.5 | Unicode-3.0 | The ICU4X Project Developers |
| `tinyvec` | 1.13.3 | Zlib OR Apache-2.0 OR MIT | Lokathor |
| `tls_codec` | 0.4.2 | Apache-2.0 OR MIT | RustCrypto Developers |
| `tls_codec_derive` | 0.4.2 | Apache-2.0 OR MIT | RustCrypto Developers |
| `tokio` | 1.55.1 | MIT | Tokio Contributors |
| `tokio-macros` | 2.7.2 | MIT | Tokio Contributors |
| `tokio-postgres` | 0.7.19 | MIT OR Apache-2.0 | Steven Fackler |
| `tokio-rustls` | 0.26.6 | MIT OR Apache-2.0 | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `tokio-stream` | 0.1.19 | MIT | Tokio Contributors |
| `tokio-tungstenite` | 0.27.0 | MIT | Daniel Abramov; Alexey Galakhov |
| `tokio-tungstenite` | 0.29.0 | MIT | Daniel Abramov; Alexey Galakhov |
| `tokio-util` | 0.7.20 | MIT | Tokio Contributors |
| `tower` | 0.5.3 | MIT | Tower Maintainers |
| `tower-http` | 0.6.11 | MIT | Tower Maintainers |
| `tower-layer` | 0.3.3 | MIT | Tower Maintainers |
| `tower-service` | 0.3.3 | MIT | Tower Maintainers |
| `tracing` | 0.1.45 | MIT | Eliza Weisman; Tokio Contributors |
| `tracing-attributes` | 0.1.32 | MIT | Tokio Contributors; Eliza Weisman; David Barsky |
| `tracing-core` | 0.1.36 | MIT | Tokio Contributors |
| `tracing-subscriber` | 0.3.24 | MIT | Eliza Weisman; David Barsky; Tokio Contributors |
| `try-lock` | 0.2.5 | MIT | Sean McArthur |
| `tungstenite` | 0.27.0 | MIT OR Apache-2.0 | Alexey Galakhov; Daniel Abramov |
| `tungstenite` | 0.29.0 | MIT OR Apache-2.0 | Alexey Galakhov; Daniel Abramov |
| `twox-hash` | 2.1.5 | MIT | Jake Goulding |
| `typenum` | 1.20.1 | MIT OR Apache-2.0 | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `unicase` | 2.10.0 | MIT OR Apache-2.0 | Sean McArthur |
| `unicode-bidi` | 0.3.18 | MIT OR Apache-2.0 | The Servo Project Developers |
| `unicode-ident` | 1.0.27 | (MIT OR Apache-2.0) AND Unicode-3.0 | David Tolnay |
| `unicode-normalization` | 0.1.26 | (MIT OR Apache-2.0) AND Unicode-3.0 | kwantam; Manish Goregaokar |
| `unicode-properties` | 0.1.5 | (MIT OR Apache-2.0) AND Unicode-3.0 | Charles Lew; Manish Goregaokar |
| `universal-hash` | 0.5.1 | MIT OR Apache-2.0 | RustCrypto Developers |
| `untrusted` | 0.9.0 | ISC | Brian Smith |
| `url` | 2.5.9 | MIT OR Apache-2.0 | The rust-url developers |
| `utf-8` | 0.7.6 | MIT OR Apache-2.0 | Simon Sapin |
| `utf8_iter` | 1.1.0 | Apache-2.0 OR MIT | Henri Sivonen |
| `utf_types` | 1.0.0 | Apache-2.0 OR MIT | Henri Sivonen |
| `uuid` | 1.30.0 | Apache-2.0 OR MIT | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `want` | 0.3.2 | MIT | Sean McArthur |
| `webpki-roots` | 0.26.11 | CDLA-Permissive-2.0 | (Quellpaket nennt keinen Rechteinhaber) |
| `webpki-roots` | 1.0.12 | CDLA-Permissive-2.0 | (Quellpaket nennt keinen Rechteinhaber) |
| `whoami` | 2.1.3 | Apache-2.0 OR BSL-1.0 OR MIT | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `wnaf` | 0.14.1 | Apache-2.0 OR MIT | RustCrypto Developers |
| `writeable` | 0.6.4 | Unicode-3.0 | The ICU4X Project Developers |
| `x25519-dalek` | 3.0.0 | BSD-3-Clause | Isis Lovecruft; DebugSteven; Henry de Valence |
| `x509-cert` | 0.3.2 | Apache-2.0 OR MIT | RustCrypto Developers |
| `yoke` | 0.8.4 | Unicode-3.0 | Manish Goregaokar |
| `yoke-derive` | 0.8.4 | Unicode-3.0 | Manish Goregaokar |
| `zerocopy` | 0.8.66 | BSD-2-Clause OR Apache-2.0 OR MIT | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `zerocopy-derive` | 0.8.66 | BSD-2-Clause OR Apache-2.0 OR MIT | copyright notice that is included in or attached to the work / copyright license to reproduce, prepare Derivative Works of, / (c) You must retain, in the Source form of any Derivative Works |
| `zerofrom` | 0.1.8 | Unicode-3.0 | The ICU4X Project Developers |
| `zerofrom-derive` | 0.1.8 | Unicode-3.0 | Manish Goregaokar |
| `zeroize` | 1.9.2 | Apache-2.0 OR MIT | The RustCrypto Project Developers |
| `zeroize_derive` | 1.5.0 | Apache-2.0 OR MIT | The RustCrypto Project Developers |
| `zerotrie` | 0.2.5 | Unicode-3.0 | The ICU4X Project Developers |
| `zerovec` | 0.11.9 | Unicode-3.0 | The ICU4X Project Developers |
| `zerovec-derive` | 0.11.7 | Unicode-3.0 | Manish Goregaokar |
| `zmij` | 1.0.23 | MIT | David Tolnay |

291 Pakete.

## 3. Weitere Lizenztexte (wörtlich aus den Quellpaketen)

### 3.1 Unicode-3.0

Genutzt von 21 Paket(en), Text aus `icu_collections` 2.4.0 (`LICENSE`):

```text
UNICODE LICENSE V3

COPYRIGHT AND PERMISSION NOTICE

Copyright © 2020-2024 Unicode, Inc.

NOTICE TO USER: Carefully read the following legal agreement. BY
DOWNLOADING, INSTALLING, COPYING OR OTHERWISE USING DATA FILES, AND/OR
SOFTWARE, YOU UNEQUIVOCALLY ACCEPT, AND AGREE TO BE BOUND BY, ALL OF THE
TERMS AND CONDITIONS OF THIS AGREEMENT. IF YOU DO NOT AGREE, DO NOT
DOWNLOAD, INSTALL, COPY, DISTRIBUTE OR USE THE DATA FILES OR SOFTWARE.

Permission is hereby granted, free of charge, to any person obtaining a
copy of data files and any associated documentation (the "Data Files") or
software and any associated documentation (the "Software") to deal in the
Data Files or Software without restriction, including without limitation
the rights to use, copy, modify, merge, publish, distribute, and/or sell
copies of the Data Files or Software, and to permit persons to whom the
Data Files or Software are furnished to do so, provided that either (a)
this copyright and permission notice appear with all copies of the Data
Files or Software, or (b) this copyright and permission notice appear in
associated Documentation.

THE DATA FILES AND SOFTWARE ARE PROVIDED "AS IS", WITHOUT WARRANTY OF ANY
KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT OF
THIRD PARTY RIGHTS.

IN NO EVENT SHALL THE COPYRIGHT HOLDER OR HOLDERS INCLUDED IN THIS NOTICE
BE LIABLE FOR ANY CLAIM, OR ANY SPECIAL INDIRECT OR CONSEQUENTIAL DAMAGES,
OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS,
WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION,
ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THE DATA
FILES OR SOFTWARE.

Except as contained in this notice, the name of a copyright holder shall
not be used in advertising or otherwise to promote the sale, use or other
dealings in these Data Files or Software without prior written
authorization of the copyright holder.

SPDX-License-Identifier: Unicode-3.0

—

Portions of ICU4X may have been adapted from ICU4C and/or ICU4J.
ICU 1.8.1 to ICU 57.1 © 1995-2016 International Business Machines Corporation and others.
```

### 3.2 CDLA-Permissive-2.0

Genutzt von 2 Paket(en), Text aus `webpki-roots` 0.26.11 (`LICENSE`):

```text
# Community Data License Agreement - Permissive - Version 2.0

This is the Community Data License Agreement - Permissive, Version
2.0 (the "agreement"). Data Provider(s) and Data Recipient(s) agree
as follows:

## 1. Provision of the Data

1.1. A Data Recipient may use, modify, and share the Data made
available by Data Provider(s) under this agreement if that Data
Recipient follows the terms of this agreement.

1.2. This agreement does not impose any restriction on a Data
Recipient's use, modification, or sharing of any portions of the
Data that are in the public domain or that may be used, modified,
or shared under any other legal exception or limitation.

## 2. Conditions for Sharing Data

2.1. A Data Recipient may share Data, with or without modifications, so
long as the Data Recipient makes available the text of this agreement
with the shared Data.

## 3. No Restrictions on Results

3.1. This agreement does not impose any restriction or obligations
with respect to the use, modification, or sharing of Results.

## 4. No Warranty; Limitation of Liability

4.1. All Data Recipients receive the Data subject to the following
terms:

THE DATA IS PROVIDED ON AN "AS IS" BASIS, WITHOUT REPRESENTATIONS,
WARRANTIES OR CONDITIONS OF ANY KIND, EITHER EXPRESS OR IMPLIED
INCLUDING, WITHOUT LIMITATION, ANY WARRANTIES OR CONDITIONS OF TITLE,
NON-INFRINGEMENT, MERCHANTABILITY OR FITNESS FOR A PARTICULAR PURPOSE.

NO DATA PROVIDER SHALL HAVE ANY LIABILITY FOR ANY DIRECT, INDIRECT,
INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING
WITHOUT LIMITATION LOST PROFITS), HOWEVER CAUSED AND ON ANY THEORY OF
LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE DATA OR RESULTS,
EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGES.

## 5. Definitions

5.1. "Data" means the material received by a Data Recipient under
this agreement.

5.2. "Data Provider" means any person who is the source of Data
provided under this agreement and in reliance on a Data Recipient's
agreement to its terms.

5.3. "Data Recipient" means any person who receives Data directly
or indirectly from a Data Provider and agrees to the terms of this
agreement.

5.4. "Results" means any outcome obtained by computational analysis
of Data, including for example machine learning models and models'
insights.
```

### 3.3 Unlicense

Genutzt von 2 Paket(en), Text aus `byteorder` 1.5.1 (`UNLICENSE`):

```text
This is free and unencumbered software released into the public domain.

Anyone is free to copy, modify, publish, use, compile, sell, or
distribute this software, either in source code form or as a compiled
binary, for any purpose, commercial or non-commercial, and by any
means.

In jurisdictions that recognize copyright laws, the author or authors
of this software dedicate any and all copyright interest in the
software to the public domain. We make this dedication for the benefit
of the public at large and to the detriment of our heirs and
successors. We intend this dedication to be an overt act of
relinquishment in perpetuity of all present and future rights to this
software under copyright law.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
IN NO EVENT SHALL THE AUTHORS BE LIABLE FOR ANY CLAIM, DAMAGES OR
OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE,
ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR
OTHER DEALINGS IN THE SOFTWARE.

For more information, please refer to <http://unlicense.org/>
```

### 3.4 Zlib

Genutzt von 4 Paket(en), Text aus `foldhash` 0.2.0 (`LICENSE`):

```text
Copyright (c) 2024 Orson Peters

This software is provided 'as-is', without any express or implied warranty. In
no event will the authors be held liable for any damages arising from the use of
this software.

Permission is granted to anyone to use this software for any purpose, including
commercial applications, and to alter it and redistribute it freely, subject to
the following restrictions:

1. The origin of this software must not be misrepresented; you must not claim
    that you wrote the original software. If you use this software in a product,
    an acknowledgment in the product documentation would be appreciated but is
    not required.

2. Altered source versions must be plainly marked as such, and must not be
    misrepresented as being the original software.

3. This notice may not be removed or altered from any source distribution.
```

### 3.5 CC0-1.0

Genutzt von 1 Paket(en), Text aus `tiny-keccak` 2.0.2 (`LICENSE`):

```text
Creative Commons Legal Code

CC0 1.0 Universal

    CREATIVE COMMONS CORPORATION IS NOT A LAW FIRM AND DOES NOT PROVIDE
    LEGAL SERVICES. DISTRIBUTION OF THIS DOCUMENT DOES NOT CREATE AN
    ATTORNEY-CLIENT RELATIONSHIP. CREATIVE COMMONS PROVIDES THIS
    INFORMATION ON AN "AS-IS" BASIS. CREATIVE COMMONS MAKES NO WARRANTIES
    REGARDING THE USE OF THIS DOCUMENT OR THE INFORMATION OR WORKS
    PROVIDED HEREUNDER, AND DISCLAIMS LIABILITY FOR DAMAGES RESULTING FROM
    THE USE OF THIS DOCUMENT OR THE INFORMATION OR WORKS PROVIDED
    HEREUNDER.

Statement of Purpose

The laws of most jurisdictions throughout the world automatically confer
exclusive Copyright and Related Rights (defined below) upon the creator
and subsequent owner(s) (each and all, an "owner") of an original work of
authorship and/or a database (each, a "Work").

Certain owners wish to permanently relinquish those rights to a Work for
the purpose of contributing to a commons of creative, cultural and
scientific works ("Commons") that the public can reliably and without fear
of later claims of infringement build upon, modify, incorporate in other
works, reuse and redistribute as freely as possible in any form whatsoever
and for any purposes, including without limitation commercial purposes.
These owners may contribute to the Commons to promote the ideal of a free
culture and the further production of creative, cultural and scientific
works, or to gain reputation or greater distribution for their Work in
part through the use and efforts of others.

For these and/or other purposes and motivations, and without any
expectation of additional consideration or compensation, the person
associating CC0 with a Work (the "Affirmer"), to the extent that he or she
is an owner of Copyright and Related Rights in the Work, voluntarily
elects to apply CC0 to the Work and publicly distribute the Work under its
terms, with knowledge of his or her Copyright and Related Rights in the
Work and the meaning and intended legal effect of CC0 on those rights.

1. Copyright and Related Rights. A Work made available under CC0 may be
protected by copyright and related or neighboring rights ("Copyright and
Related Rights"). Copyright and Related Rights include, but are not
limited to, the following:

  i. the right to reproduce, adapt, distribute, perform, display,
     communicate, and translate a Work;
 ii. moral rights retained by the original author(s) and/or performer(s);
iii. publicity and privacy rights pertaining to a person's image or
     likeness depicted in a Work;
 iv. rights protecting against unfair competition in regards to a Work,
     subject to the limitations in paragraph 4(a), below;
  v. rights protecting the extraction, dissemination, use and reuse of data
     in a Work;
 vi. database rights (such as those arising under Directive 96/9/EC of the
     European Parliament and of the Council of 11 March 1996 on the legal
     protection of databases, and under any national implementation
     thereof, including any amended or successor version of such
     directive); and
vii. other similar, equivalent or corresponding rights throughout the
     world based on applicable law or treaty, and any national
     implementations thereof.

2. Waiver. To the greatest extent permitted by, but not in contravention
of, applicable law, Affirmer hereby overtly, fully, permanently,
irrevocably and unconditionally waives, abandons, and surrenders all of
Affirmer's Copyright and Related Rights and associated claims and causes
of action, whether now known or unknown (including existing as well as
future claims and causes of action), in the Work (i) in all territories
worldwide, (ii) for the maximum duration provided by applicable law or
treaty (including future time extensions), (iii) in any current or future
medium and for any number of copies, and (iv) for any purpose whatsoever,
including without limitation commercial, advertising or promotional
purposes (the "Waiver"). Affirmer makes the Waiver for the benefit of each
member of the public at large and to the detriment of Affirmer's heirs and
successors, fully intending that such Waiver shall not be subject to
revocation, rescission, cancellation, termination, or any other legal or
equitable action to disrupt the quiet enjoyment of the Work by the public
as contemplated by Affirmer's express Statement of Purpose.

3. Public License Fallback. Should any part of the Waiver for any reason
be judged legally invalid or ineffective under applicable law, then the
Waiver shall be preserved to the maximum extent permitted taking into
account Affirmer's express Statement of Purpose. In addition, to the
extent the Waiver is so judged Affirmer hereby grants to each affected
person a royalty-free, non transferable, non sublicensable, non exclusive,
irrevocable and unconditional license to exercise Affirmer's Copyright and
Related Rights in the Work (i) in all territories worldwide, (ii) for the
maximum duration provided by applicable law or treaty (including future
time extensions), (iii) in any current or future medium and for any number
of copies, and (iv) for any purpose whatsoever, including without
limitation commercial, advertising or promotional purposes (the
"License"). The License shall be deemed effective as of the date CC0 was
applied by Affirmer to the Work. Should any part of the License for any
reason be judged legally invalid or ineffective under applicable law, such
partial invalidity or ineffectiveness shall not invalidate the remainder
of the License, and in such case Affirmer hereby affirms that he or she
will not (i) exercise any of his or her remaining Copyright and Related
Rights in the Work or (ii) assert any associated claims and causes of
action with respect to the Work, in either case contrary to Affirmer's
express Statement of Purpose.

4. Limitations and Disclaimers.

 a. No trademark or patent rights held by Affirmer are waived, abandoned,
    surrendered, licensed or otherwise affected by this document.
 b. Affirmer offers the Work as-is and makes no representations or
    warranties of any kind concerning the Work, express, implied,
    statutory or otherwise, including without limitation warranties of
    title, merchantability, fitness for a particular purpose, non
    infringement, or the absence of latent or other defects, accuracy, or
    the present or absence of errors, whether or not discoverable, all to
    the greatest extent permissible under applicable law.
 c. Affirmer disclaims responsibility for clearing rights of other persons
    that may apply to the Work or any use thereof, including without
    limitation any person's Copyright and Related Rights in the Work.
    Further, Affirmer disclaims responsibility for obtaining any necessary
    consents, permissions or other rights required for any use of the
    Work.
 d. Affirmer understands and acknowledges that Creative Commons is not a
    party to this document and has no duty or obligation with respect to
    this CC0 or use of the Work.
```

### 3.6 BSL-1.0

Genutzt von 2 Paket(en), Text aus `ryu` 1.0.23 (`LICENSE-BOOST`):

```text
Boost Software License - Version 1.0 - August 17th, 2003

Permission is hereby granted, free of charge, to any person or organization
obtaining a copy of the software and accompanying documentation covered by
this license (the "Software") to use, reproduce, display, distribute,
execute, and transmit the Software, and to prepare derivative works of the
Software, and to permit third-parties to whom the Software is furnished to
do so, all subject to the following:

The copyright notices in the Software and this entire statement, including
the above license grant, this restriction and the following disclaimer,
must be included in all copies of the Software, in whole or in part, and
all derivative works of the Software, unless such copies or derivative
works are solely in the form of machine-executable object code generated by
a source language processor.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE, TITLE AND NON-INFRINGEMENT. IN NO EVENT
SHALL THE COPYRIGHT HOLDERS OR ANYONE DISTRIBUTING THE SOFTWARE BE LIABLE
FOR ANY DAMAGES OR OTHER LIABILITY, WHETHER IN CONTRACT, TORT OR OTHERWISE,
ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
DEALINGS IN THE SOFTWARE.
```

### 3.7 LLVM-exception

Genutzt von 2 Paket(en), Text aus `linux-raw-sys` 0.12.1 (`LICENSE-Apache-2.0_WITH_LLVM-exception`):

```text
Apache License
                           Version 2.0, January 2004
                        http://www.apache.org/licenses/

   TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION

   1. Definitions.

      "License" shall mean the terms and conditions for use, reproduction,
      and distribution as defined by Sections 1 through 9 of this document.

      "Licensor" shall mean the copyright owner or entity authorized by
      the copyright owner that is granting the License.

      "Legal Entity" shall mean the union of the acting entity and all
      other entities that control, are controlled by, or are under common
      control with that entity. For the purposes of this definition,
      "control" means (i) the power, direct or indirect, to cause the
      direction or management of such entity, whether by contract or
      otherwise, or (ii) ownership of fifty percent (50%) or more of the
      outstanding shares, or (iii) beneficial ownership of such entity.

      "You" (or "Your") shall mean an individual or Legal Entity
      exercising permissions granted by this License.

      "Source" form shall mean the preferred form for making modifications,
      including but not limited to software source code, documentation
      source, and configuration files.

      "Object" form shall mean any form resulting from mechanical
      transformation or translation of a Source form, including but
      not limited to compiled object code, generated documentation,
      and conversions to other media types.

      "Work" shall mean the work of authorship, whether in Source or
      Object form, made available under the License, as indicated by a
      copyright notice that is included in or attached to the work
      (an example is provided in the Appendix below).

      "Derivative Works" shall mean any work, whether in Source or Object
      form, that is based on (or derived from) the Work and for which the
      editorial revisions, annotations, elaborations, or other modifications
      represent, as a whole, an original work of authorship. For the purposes
      of this License, Derivative Works shall not include works that remain
      separable from, or merely link (or bind by name) to the interfaces of,
      the Work and Derivative Works thereof.

      "Contribution" shall mean any work of authorship, including
      the original version of the Work and any modifications or additions
      to that Work or Derivative Works thereof, that is intentionally
      submitted to Licensor for inclusion in the Work by the copyright owner
      or by an individual or Legal Entity authorized to submit on behalf of
      the copyright owner. For the purposes of this definition, "submitted"
      means any form of electronic, verbal, or written communication sent
      to the Licensor or its representatives, including but not limited to
      communication on electronic mailing lists, source code control systems,
      and issue tracking systems that are managed by, or on behalf of, the
      Licensor for the purpose of discussing and improving the Work, but
      excluding communication that is conspicuously marked or otherwise
      designated in writing by the copyright owner as "Not a Contribution."

      "Contributor" shall mean Licensor and any individual or Legal Entity
      on behalf of whom a Contribution has been received by Licensor and
      subsequently incorporated within the Work.

   2. Grant of Copyright License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      copyright license to reproduce, prepare Derivative Works of,
      publicly display, publicly perform, sublicense, and distribute the
      Work and such Derivative Works in Source or Object form.

   3. Grant of Patent License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      (except as stated in this section) patent license to make, have made,
      use, offer to sell, sell, import, and otherwise transfer the Work,
      where such license applies only to those patent claims licensable
      by such Contributor that are necessarily infringed by their
      Contribution(s) alone or by combination of their Contribution(s)
      with the Work to which such Contribution(s) was submitted. If You
      institute patent litigation against any entity (including a
      cross-claim or counterclaim in a lawsuit) alleging that the Work
      or a Contribution incorporated within the Work constitutes direct
      or contributory patent infringement, then any patent licenses
      granted to You under this License for that Work shall terminate
      as of the date such litigation is filed.

   4. Redistribution. You may reproduce and distribute copies of the
      Work or Derivative Works thereof in any medium, with or without
      modifications, and in Source or Object form, provided that You
      meet the following conditions:

      (a) You must give any other recipients of the Work or
          Derivative Works a copy of this License; and

      (b) You must cause any modified files to carry prominent notices
          stating that You changed the files; and

      (c) You must retain, in the Source form of any Derivative Works
          that You distribute, all copyright, patent, trademark, and
          attribution notices from the Source form of the Work,
          excluding those notices that do not pertain to any part of
          the Derivative Works; and

      (d) If the Work includes a "NOTICE" text file as part of its
          distribution, then any Derivative Works that You distribute must
          include a readable copy of the attribution notices contained
          within such NOTICE file, excluding those notices that do not
          pertain to any part of the Derivative Works, in at least one
          of the following places: within a NOTICE text file distributed
          as part of the Derivative Works; within the Source form or
          documentation, if provided along with the Derivative Works; or,
          within a display generated by the Derivative Works, if and
          wherever such third-party notices normally appear. The contents
          of the NOTICE file are for informational purposes only and
          do not modify the License. You may add Your own attribution
          notices within Derivative Works that You distribute, alongside
          or as an addendum to the NOTICE text from the Work, provided
          that such additional attribution notices cannot be construed
          as modifying the License.

      You may add Your own copyright statement to Your modifications and
      may provide additional or different license terms and conditions
      for use, reproduction, or distribution of Your modifications, or
      for any such Derivative Works as a whole, provided Your use,
      reproduction, and distribution of the Work otherwise complies with
      the conditions stated in this License.

   5. Submission of Contributions. Unless You explicitly state otherwise,
      any Contribution intentionally submitted for inclusion in the Work
      by You to the Licensor shall be under the terms and conditions of
      this License, without any additional terms or conditions.
      Notwithstanding the above, nothing herein shall supersede or modify
      the terms of any separate license agreement you may have executed
      with Licensor regarding such Contributions.

   6. Trademarks. This License does not grant permission to use the trade
      names, trademarks, service marks, or product names of the Licensor,
      except as required for reasonable and customary use in describing the
      origin of the Work and reproducing the content of the NOTICE file.

   7. Disclaimer of Warranty. Unless required by applicable law or
      agreed to in writing, Licensor provides the Work (and each
      Contributor provides its Contributions) on an "AS IS" BASIS,
      WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or
      implied, including, without limitation, any warranties or conditions
      of TITLE, NON-INFRINGEMENT, MERCHANTABILITY, or FITNESS FOR A
      PARTICULAR PURPOSE. You are solely responsible for determining the
      appropriateness of using or redistributing the Work and assume any
      risks associated with Your exercise of permissions under this License.

   8. Limitation of Liability. In no event and under no legal theory,
      whether in tort (including negligence), contract, or otherwise,
      unless required by applicable law (such as deliberate and grossly
      negligent acts) or agreed to in writing, shall any Contributor be
      liable to You for damages, including any direct, indirect, special,
      incidental, or consequential damages of any character arising as a
      result of this License or out of the use or inability to use the
      Work (including but not limited to damages for loss of goodwill,
      work stoppage, computer failure or malfunction, or any and all
      other commercial damages or losses), even if such Contributor
      has been advised of the possibility of such damages.

   9. Accepting Warranty or Additional Liability. While redistributing
      the Work or Derivative Works thereof, You may choose to offer,
      and charge a fee for, acceptance of support, warranty, indemnity,
      or other liability obligations and/or rights consistent with this
      License. However, in accepting such obligations, You may act only
      on Your own behalf and on Your sole responsibility, not on behalf
      of any other Contributor, and only if You agree to indemnify,
      defend, and hold each Contributor harmless for any liability
      incurred by, or claims asserted against, such Contributor by reason
      of your accepting any such warranty or additional liability.

   END OF TERMS AND CONDITIONS

   APPENDIX: How to apply the Apache License to your work.

      To apply the Apache License to your work, attach the following
      boilerplate notice, with the fields enclosed by brackets "[]"
      replaced with your own identifying information. (Don't include
      the brackets!)  The text should be enclosed in the appropriate
      comment syntax for the file format. We also recommend that a
      file or class name and description of purpose be included on the
      same "printed page" as the copyright notice for easier
      identification within third-party archives.

   Copyright [yyyy] [name of copyright owner]

   Licensed under the Apache License, Version 2.0 (the "License");
   you may not use this file except in compliance with the License.
   You may obtain a copy of the License at

       http://www.apache.org/licenses/LICENSE-2.0

   Unless required by applicable law or agreed to in writing, software
   distributed under the License is distributed on an "AS IS" BASIS,
   WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
   See the License for the specific language governing permissions and
   limitations under the License.


--- LLVM Exceptions to the Apache 2.0 License ----

As an exception, if, as a result of your compiling your source code, portions
of this Software are embedded into an Object form of such source code, you
may redistribute such embedded portions in such Object form without complying
with the conditions of Sections 4(a), 4(b) and 4(d) of the License.

In addition, if you combine or link compiled forms of this Software with
software that is licensed under the GPLv2 ("Combined Software") and if a
court of competent jurisdiction determines that the patent provision (Section
3), the indemnity provision (Section 9) or other Section of the License
conflicts with the conditions of the GPLv2, you may retroactively and
prospectively choose to deem waived or otherwise exclude such Section(s) of
the License, but only in their entirety and only with respect to the Combined
Software.
```

## 4. HiGHS (MIT) mit seinen Bausteinen

Der Rechenkern für den Wärmeplan ist **HiGHS 1.12.0** (scipy-Fork 4f96ee8, Quellen in `crates/dvhub-highs/vendor/HiGHS`), fest ins Programm
`dvhub` eingebaut. Er bringt eigene Bausteine mit. Lizenztexte wörtlich aus den Quellen:

### 4.1 HiGHS

```text
MIT License

Copyright (c) 2024 HiGHS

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
```

### 4.2 pdqsort

```text
Copyright (c) 2021 Orson Peters <orsonpeters@gmail.com>

This software is provided 'as-is', without any express or implied warranty. In no event will the
authors be held liable for any damages arising from the use of this software.

Permission is granted to anyone to use this software for any purpose, including commercial
applications, and to alter it and redistribute it freely, subject to the following restrictions:

1. The origin of this software must not be misrepresented; you must not claim that you wrote the
   original software. If you use this software in a product, an acknowledgment in the product
   documentation would be appreciated but is not required.

2. Altered source versions must be plainly marked as such, and must not be misrepresented as
   being the original software.

3. This notice may not be removed or altered from any source distribution.
```

### 4.3 filereaderlp

```text
Copyright (c) 2020 Michael Feldmeier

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
```

## 5. NumPy (BSD-3-Clause)

`crates/eos-genetic/src/numpy.rs` bildet Rechenwege von **NumPy** (Summe, Interpolation, Quantil) bitgleich nach. NumPy
selbst ist im Programm nicht enthalten. Lizenz (wörtlich aus `numpy-2.4.6.dist-info/licenses/LICENSE.txt`):

```text
Copyright (c) 2005-2025, NumPy Developers.
All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

    * Redistributions of source code must retain the above copyright
       notice, this list of conditions and the following disclaimer.

    * Redistributions in binary form must reproduce the above
       copyright notice, this list of conditions and the following
       disclaimer in the documentation and/or other materials provided
       with the distribution.

    * Neither the name of the NumPy Developers nor the names of any
       contributors may be used to endorse or promote products derived
       from this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```
