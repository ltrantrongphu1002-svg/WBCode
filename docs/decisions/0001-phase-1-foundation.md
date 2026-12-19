# ADR 0001 — Phase 1 foundation

- **Date:** 2026-12-19
- **Status:** Accepted for Phase 1
- **Scope:** Cargo workspace, configuration, logging, CLI, and `wb doctor`

This record captures choices before implementation. Versions were checked against primary crate documentation on 2026-12-19.

## 1. Workspace boundaries

**Goal:** Keep subsystems independently testable without introducing multiple copies of shared types or dependency versions.

**Options considered:**
1. One package with modules: easiest bootstrap, but tightly couples future inference, GUI, indexing, and safety.
2. A two-crate core/CLI split: a small short-term footprint, but later crate extraction would touch many imports.
3. A multi-crate Cargo workspace: clear boundaries and one shared lockfile, with more initial package metadata.

**Decision:** Use a 15-member Cargo workspace matching the target architecture. Implement `wb-core` and `wb-cli` now; keep other crates as explicitly documented scaffolds until their roadmap phase.

**Why:** Cargo workspaces share a lockfile and build output while allowing packages to be developed together. See the [Rust Book workspace guide](https://doc.rust-lang.org/book/ch14-03-cargo-workspaces.html).

**Risks:** Empty scaffolds can look more complete than they are. README and crate-level docs therefore identify them as unimplemented.

## 2. Command-line interface

**Goal:** Offer a discoverable CLI with stable subcommands and testable argument parsing.

**Options considered:**
1. Hand-written argument parsing: no dependency, but error-prone for global options and help.
2. A minimal parser such as `lexopt`: smaller API, more manual command wiring.
3. `clap` derive: declarative command structure and built-in help/errors.

**Decision:** `clap 4.6.10` with the derive feature.

**Why:** The official `Parser` API derives CLI parsing from Rust types and supports explicit parsing for tests. See [clap Parser docs](https://docs.rs/clap/4.6.10/clap/trait.Parser.html). Version checked: 2026-12-19.

**Risks:** More compile-time dependencies and a slightly larger executable than a hand-written parser.

## 3. Configuration format

**Goal:** Provide a human-editable, validated configuration with predictable defaults and useful error context.

**Options considered:**
1. JSON: widely supported, but less pleasant for hand-edited comments/config.
2. YAML: readable, but more parser surface than needed at this stage.
3. TOML with Serde: concise, typed deserialization, familiar to Rust users.

**Decision:** `serde 1.0.230` and `toml 1.2.1`, with unknown fields rejected and `config_version = 1`.

**Why:** The official [Serde docs](https://docs.rs/serde/1.0.230/serde/) document typed serialization/deserialization; [toml docs](https://docs.rs/toml/1.2.1/toml/) describe the Serde-compatible TOML library. Version checked: 2026-12-19.

**Risks:** Strict unknown-field rejection requires config migrations when the schema changes. This is intentional for early typo detection; migrations will be explicit in a later phase.

## 4. Logging and errors

**Goal:** Provide structured, filterable diagnostics without forcing libraries to initialize global logging.

**Options considered:**
1. `log` + `env_logger`: simple text logging, less structured context.
2. Custom logger: no framework dependency, but creates maintenance work.
3. `tracing` + `tracing-subscriber`: structured events/spans and environment filtering.

**Decision:** `tracing 0.1.44`, `tracing-subscriber 0.3.24` with `fmt` and `env-filter`; use `anyhow 1.0.105` for application-level error context. Libraries emit events but do not install the global subscriber.

**Why:** Official [tracing docs](https://docs.rs/tracing/0.1.44/tracing/) describe structured event-based diagnostics; [tracing-subscriber fmt docs](https://docs.rs/tracing-subscriber/0.3.24/tracing_subscriber/fmt/) document formatting and `RUST_LOG` filtering; [anyhow docs](https://docs.rs/anyhow/1.0.105/anyhow/) document context-rich application errors. Version checked: 2026-12-19.

**Risks:** Global subscriber initialization must happen once in the CLI entry point. Libraries must not initialize it themselves.

## 5. System diagnostics

**Goal:** Report enough host/runtime information to guide the initial resource profile, including container memory limits when detectable.

**Options considered:**
1. Read platform-specific files/commands: low dependencies, but multiple OS implementations.
2. Use `std` only: good for CPU parallelism, but no portable RAM snapshot.
3. Use `sysinfo`: cross-platform system data with a Linux cgroup-limit API.

**Decision:** `sysinfo 0.40.5`. Prefer the minimum of host memory and detected cgroup memory limits on Linux. Use `std::thread::available_parallelism` for logical CPU count.

**Why:** Official [sysinfo docs](https://docs.rs/sysinfo/0.40.5/sysinfo/) document memory refresh and system data; [System docs](https://docs.rs/sysinfo/0.40.5/sysinfo/struct.System.html) document `total_memory`, `available_memory`, and `cgroup_limits`. Version checked: 2026-12-19.

**Risks:** `sysinfo 0.40.5` requires Rust 1.95; this is recorded in the workspace MSRV. cgroup reporting is Linux-only. The profile recommendation remains a heuristic until model/runtime benchmarks exist.

## 6. License

**Goal:** Select a permissive license allowed by the project brief.

**Options considered:** Apache-2.0 or MIT.

**Decision:** MIT, with the license text included at the repository root.

**Risks:** Downstream model and dependency licenses still need separate review; the repository license does not grant rights to model weights or third-party code.
