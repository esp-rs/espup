# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

### Fixed
- Fix slow shell startup by no longer checking `crates.io` for updates in the `completion` subcommand (#609)
- Fix RUSTSEC-2026-0592 by updating `url` to 2.5.9 (#616)
- Fix RUSTSEC-2026-0594 by updating `cookie` to 0.18.4 (#616)
- Fix RUSTSEC-2026-0649, RUSTSEC-2026-0650, RUSTSEC-2026-0659 by updating `serde_json` to 1.0.157 (#616)
- Fix `install` and `update` failing when the GitHub API rate limit is exhausted by resolving the latest Xtensa Rust version without the GitHub API (#617)
- Fix stalled downloads hanging forever by adding connect and inactivity timeouts, which `--disable-timeouts` turns off (#619)
- Wait between download retries, retry transient HTTP errors and don't retry permanent ones such as 404 (#619)
- Fix panic when the proxy environment variables are empty or malformed, and honour `NO_PROXY` (#619)
- Fix entries such as `%USERPROFILE%` in the user `Path` no longer being expanded after installing or uninstalling on Windows (#618)
- Fix `install` failing on Windows when the user has no `Path` variable (#618)
- Keep the previous Xtensa Rust toolchain when an installation or update fails (#620)
- Fail before changing anything when the requested Xtensa Rust version was never released for the host (`x86_64-apple-darwin` after 1.90.0.0 and `x86_64-pc-windows-gnu` after 1.87.0.0) (#620)
- Don't reuse incomplete Xtensa Rust installations. Toolchains installed by older `espup` versions are reinstalled once (#620)
- Reuse complete Xtensa Rust installations whose `rustc` can't be executed (#620)
- Fix `uninstall` keeping the Xtensa Rust files of toolchains whose name contains a component name, such as `my-xtensa-esp-elf` (#620)
- Fix `install` emptying an existing export file, and asking to source it, when there is nothing to export, such as for RISC-V only targets (#622)
- Fix `uninstall` removing `~/.espup/esp-clang` when it points to another toolchain (#622)
- Fix `install` and `update` replacing a `~/.espup/esp-clang` link that works and points to another toolchain (#622)
- Fix `install` and `update` removing the variables of the other components of the toolchain from the export file, such as the Xtensa ones when only installing the RISC-V GCC (#622)
- Fix `install` and `update` overwriting `LIBCLANG_PATH` and `CLANG_PATH` with inherited values on Windows when LLVM isn't installed (#622)
- Fix `uninstall` deleting `LIBCLANG_PATH` and `CLANG_PATH` on Windows when they point to another toolchain (#622)
- Switch `~/.espup/esp-clang` to another toolchain with LLVM, if there is one, when uninstalling the toolchain that it points to (#622)

### Changed

### Removed

## [0.19.0] - 2026-10-27

### Added
- Add support for `aarch64-pc-windows-msvc` hosts (#601)
- Install the native `aarch64-w64-mingw32` GCC build on `aarch64-pc-windows-msvc` hosts (#605)

### Fixed
- Fix `File exists (os error 17)` when `~/.espup/esp-clang` is a dangling symlink (#581)
- Fix RUSTSEC-2026-0367, RUSTSEC-2026-0368, RUSTSEC-2026-0369 by updating `zip` to 9.0.5 (#590)
- Fix RUSTSEC-2026-0346, RUSTSEC-2026-0347, RUSTSEC-2026-0348, RUSTSEC-2026-0349 by updating `rustls` to 0.23.46 (#590)
- Fix RUSTSEC-2026-0381, RUSTSEC-2026-0382, RUSTSEC-2026-0383 by updating `rustls-webpki` to 0.103.16 and `webpki-roots`/`webpki-root-certs` to 1.0.10 (#594)
- Fix RUSTSEC-2026-0386 by updating `tokio` to 1.54.1 (#600)
- Fix RUSTSEC-2026-0385 by updating `ctutils` to 0.4.6 (#600)
- Ignore yanked versions when checking crates.io for a new `espup` version (#597)
- Ignore an empty `GITHUB_TOKEN` and report invalid tokens and GitHub API rate limits without retrying them (#597)
- Query the GitHub API once instead of twice when resolving the latest Xtensa Rust version (#597)

### Changed
- Revert default GCC / Crosstools version to [`esp-15.2.0_20250920`](https://github.com/espressif/crosstool-NG/releases/tag/esp-15.2.0_20250920) (#602)
- Update default GCC / Crosstools version to [`esp-16.1.0_20260609`](https://github.com/espressif/crosstool-NG/releases/tag/esp-16.1.0_20260609) (#605)

### Removed

## [0.18.0] - 2026-09-30

### Added
- Add LLVM 21 support (#564)
- Add support for LLVM esp-22.1.4_20260825 (#577)

### Fixed
- Persist `CLANG_PATH` in the Windows user environment instead of adding the executable to `PATH` (#576).
- Track the currently installed GCC and LLVM versions on Windows and invalidate completion state before replacing files (#576).
- Match requested Xtensa Rust versions by complete version components (#576).
- Report installer task panics instead of waiting indefinitely for missing results (#576).
- Stop logging proxy URLs, which may contain credentials (#576).
- Reject unsafe paths in stripped ZIP archives and report malformed ZIP errors without panicking (#576).
- Reject toolchain names that could escape the installation directory (#576).
- Resolve explicitly requested Xtensa Rust versions outside the async runtime to avoid a panic (#576).
- Only reuse Unix GCC and LLVM installations after extraction completes successfully (#576).
- Fix RUSTSEC-2026-0104, RUSTSEC-2026-0285 (#564, #575)

### Changed
- Updated default GCC / Crosstools version to latest, [`esp-16.2.0_20260914`](https://github.com/espressif/crosstool-NG/releases/tag/esp-16.2.0_20260914) (#577)

### Removed
- Remove unused `bytes` and `openssl` dependencies; building from source no longer requires `perl` (#579)

## [0.17.1] - 2026-04-17

### Fixed
- Fix extraction of resumed downloads stored as `*.part` files by detecting the underlying archive extension (`.zip`, `.tar.gz`, `.tar.xz`) instead of failing with `unsupported_file_extension: 'part'`.

## [0.17.0] - 2026-04-17

### Added
- Add ESP32-C5 support (#541)
- Add ESP32-C61 support (#559)
- Add a `--disable-timeouts` / `ESPUP_DISABLE_TIMEOUTS` option for long-running downloads and GitHub queries (#558)

### Fixed
- Retry and resume interrupted toolchain downloads instead of restarting them from scratch (#558)

### Changed
- Bump dependencies to fix several RUSTSECs (#540, #545, #549, #557)
- Update MSRV to 1.88 (#540)
- Migrate to tokyo-retries2 (#554)

## [0.16.0] - 2025-09-26

### Added
- Add option to specify Crosstool-NG version, using `-c` or `--crosstools-toolchain-version` (#508)
- Add an option for [NuShell](https://www.nushell.sh/) completion (#513)
- Add support for LLVM esp-20.1.1_20250829 (#527)

### Changed
- Updat default GCC / Crosstools version to latest, [`esp-15.2.0_20250920`](https://github.com/espressif/crosstool-NG/releases/tag/esp-15.2.0_20250920) (#527)
- `espup install -v` now accepts version strings with 1-4 parts. (#525)

## [0.15.1] - 2025-05-19

### Changed
- Improved GitHub API error handling (#496)
- Update `zip` dependency to 3.0.0 as 2.6.1 was yanked (#504)

## [0.15.0] - 2025-04-08

### Changed
- Install `stable` Rust toolchain instead of `nightly` for RISC-V devices (#487)

## [0.14.1] - 2025-03-04

### Added
- Add support for LLVM esp-19.1.2_20250225 (#477, #479)

### Fixed
- Return an error if GET request fails (#471)
- Fix RISC-V installation error (#480)

## [0.14.0] - 2024-12-17

### Added
- Smoother large file download&proxy support (#463)
- Add GitHub API errors to clarify what failed (#464)

### Fixed
- When queriying GitHub for the list of releases, retrieve more items (#462)

### Changed
- `espup` now prints why an install step failed (#461)

## [0.13.0] - 2024-10-30

### Changed
- Update GCC version to 14.2.0 (#442)
- Update LLVM version to esp-18.1.2_20240912 (#452)

## [0.12.2] - 2024-07-18

### Fixed
- Fix extended LLVM mode regression for LLVM versions < 17 introduced by #432. (#437)

## [0.12.1] - 2024-07-15

### Fixed
- Make both `libclang.so` available again when installing the extended LLVM for LLVM versions >= 17 (#432)

## [0.12.0] - 2024-06-12

### Added
- Added support for SOCKS5 proxy (#423)

### Changed
- Update LLVM version to `esp-17.0.1_20240419` (#427)
- Update dependencies (#429)

## [0.11.0] - 2024-02-02

### Added
- Added support for specifying the location of the export file via `ESPUP_EXPORT_FILE` (#403)
- Added support for ESP32-P4 (#408)

### Fixed
- [Windows]: Avoid duplicating system environment variables into user environment variables (#411)

## [0.10.0]

### Fixed
- `skip-version-parse` argument should require `toolchain-version` (#396)
- If there is a minified LLVM installation, `--extended-llvm` now installs the full LLVM (#400)

### Changed
- Update LLVM version to `esp-16.0.4-20231113` (#398)

## [0.9.0] - 2023-11-10

### Added
- Added new `--esp-riscv-gcc` flag to install esp-riscv-gcc toolchain instead of the system one (#391)

### Changed
- New Default behavior: install esp-riscv-gcc only if the user explicitly uses the `--esp-riscv-gcc` flag (#391)

## [0.8.0] - 2023-11-02

### Added
- Add symlink to LLVM in Unix systems (#380)

### Changed
- Reduce logs verbosity, add docstrings, and use async methods (#384)
- Change how Windows environment is configured (#389)

## [0.7.0] - 2023-10-18

### Changed
- Update GCC version to 13.2 (#373)
- Update logging format and log messages (#375, #376)

## [0.6.1] - 2023-10-04

### Changed
- Remove unnecessary CI jobs (#369)

### Fixed
- Create $RUSTUP_HOME/tmp if needed (#365)
- Complete Xtensa Rust versions when provided one is incomplete (#366)

## [0.6.0] - 2023-10-02

### Added
- Add a flag to skip Xtensa Rust version parsing (#352)
- Add warn message when failed to detect Xtensa Rust (#357)

### Changed
- Update dependencies
- Use `RUSTUP_HOME` tmp folder (#348)
- Improve `remove_dir_all` errors (#346)

### Fixed
- Fix temorary folders/files cleanup (#344)
- Fix Clippy lint (#335)

### Removed

## [0.5.0] - 2023-08-11

## [0.4.1] - 2023-05-18

## [0.4.0] - 2023-04-24

## [0.3.2] - 2023-03-13

## [0.3.1] - 2023-03-06

## [0.3.0] - 2023-02-21

## [0.2.9] - 2023-02-14

## [0.2.8] - 2023-02-03

## [0.2.7] - 2023-02-03

## [0.2.6] - 2023-01-13

## [0.2.5] - 2023-01-11

## [0.2.4] - 2022-12-14

## [0.2.3] - 2022-11-17

## [0.2.2] - 2022-11-17

## [0.2.1] - 2022-11-04

## [0.2.0] - 2022-11-03

## [0.1.0] - 2022-10-07

[Unreleased]: https://github.com/esp-rs/espup/compare/v0.19.0...HEAD
[0.19.0]: https://github.com/esp-rs/espup/compare/v0.18.0...v0.19.0
[0.18.0]: https://github.com/esp-rs/espup/compare/v0.17.1...v0.18.0
[0.17.1]: https://github.com/esp-rs/espup/compare/v0.17.0...v0.17.1
[0.17.0]: https://github.com/esp-rs/espup/compare/v0.16.0...v0.17.0
[0.16.0]: https://github.com/esp-rs/espup/compare/v0.15.1...v0.16.0
[0.15.1]: https://github.com/esp-rs/espup/compare/v0.15.0...v0.15.1
[0.15.0]: https://github.com/esp-rs/espup/compare/v0.14.1...v0.15.0
[0.14.1]: https://github.com/esp-rs/espup/compare/v0.14.0...v0.14.1
[0.14.0]: https://github.com/esp-rs/espup/compare/v0.13.0...v0.14.0
[0.13.0]: https://github.com/esp-rs/espup/compare/v0.12.2...v0.13.0
[0.12.2]: https://github.com/esp-rs/espup/compare/v0.12.1...v0.12.2
[0.12.1]: https://github.com/esp-rs/espup/compare/v0.12.0...v0.12.1
[0.12.0]: https://github.com/esp-rs/espup/compare/v0.11.0...v0.12.0
[0.11.0]: https://github.com/esp-rs/espup/compare/v0.10.0...v0.11.0
[0.10.0]: https://github.com/esp-rs/espup/compare/v0.9.0...v0.10.0
[0.9.0]: https://github.com/esp-rs/espup/compare/v0.8.0...v0.9.0
[0.8.0]: https://github.com/esp-rs/espup/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/esp-rs/espup/compare/v0.6.1...v0.7.0
[0.6.1]: https://github.com/esp-rs/espup/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/esp-rs/espup/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/esp-rs/espup/compare/v0.4.1...v0.5.0
[0.4.1]: https://github.com/esp-rs/espup/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/esp-rs/espup/compare/v0.3.2...v0.4.0
[0.3.2]: https://github.com/esp-rs/espup/compare/v0.3.1...v0.3.2
[0.3.1]: https://github.com/esp-rs/espup/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/esp-rs/espup/compare/v0.2.9...v0.3.0
[0.2.9]: https://github.com/esp-rs/espup/compare/v0.2.8...v0.2.9
[0.2.8]: https://github.com/esp-rs/espup/compare/v0.2.7...v0.2.8
[0.2.7]: https://github.com/esp-rs/espup/compare/v0.2.6...v0.2.7
[0.2.6]: https://github.com/esp-rs/espup/compare/v0.2.5...v0.2.6
[0.2.5]: https://github.com/esp-rs/espup/compare/v0.2.4...v0.2.5
[0.2.4]: https://github.com/esp-rs/espup/compare/v0.2.3...v0.2.4
[0.2.3]: https://github.com/esp-rs/espup/compare/v0.2.2...v0.2.3
[0.2.2]: https://github.com/esp-rs/espup/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/esp-rs/espup/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/esp-rs/espup/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/esp-rs/espup/releases/tag/v0.1.0
