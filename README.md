# FactoryOps Console

[![CI](https://github.com/AngelP17/factoryops-console/actions/workflows/ci.yml/badge.svg)](https://github.com/AngelP17/factoryops-console/actions/workflows/ci.yml)

An asynchronous Rust terminal dashboard prototype for manufacturing infrastructure. The current implementation uses **synthetic telemetry only**. It does not poll real equipment, implement Modbus, or provide production diagnostics.

## Quick start

Install stable Rust, then run from the repository root:

```sh
cargo run --locked --manifest-path factoryops-console/Cargo.toml
cargo test --locked --manifest-path factoryops-console/Cargo.toml
cargo build --release --locked --manifest-path factoryops-console/Cargo.toml
```

The release binary is built in `factoryops-console/target/release/`. Rust dependencies are recorded in Cargo.lock; no static-linking or fixed binary-size guarantee is made.

## Controls

| Key | Action |
|---|---|
| q / Esc | Exit |
| Up / Down | Scroll logs |
| a | Toggle automatic scrolling |
| r | Refresh synthetic device states |

## Architecture

```mermaid
flowchart LR
    A[Keyboard events] --> E[Tokio event loop]
    B[250 ms timer] --> E
    C[3 s synthetic device timer] --> E
    E --> S[Bounded application state]
    S --> R[Ratatui rendering]
    R --> T[Terminal]
```

The state holds up to 200 samples per telemetry series and 1000 log entries. A terminal guard attempts cleanup on normal exit, startup errors and Rust unwinding; forced termination such as SIGKILL cannot guarantee cleanup.

## Reproducible evidence

The CI workflow runs the Rust tests and a locked release build, exercises the release executable inside a Linux pseudo-terminal, checks terminal restoration, and uploads a raw ANSI session transcript plus measured binary size. These results are specific to the commit, runner and build. No throughput or latency benchmark is asserted.

See the [Actions runs](https://github.com/AngelP17/factoryops-console/actions/workflows/ci.yml) for the actual artifacts. The simulation is not a production deployment or hardware validation.

## Contributing

Start with a reproducible issue, synthetic fixture, or failing test. Run the locked test suite before opening a PR. Good first tasks include a deterministic synthetic telemetry generator and rendering snapshots. Real device integration should use a separately reviewed, read-only adapter and a mock protocol endpoint.

## License

The Cargo package declares MIT; see the repository owner for licensing clarification until a complete license file is present.
