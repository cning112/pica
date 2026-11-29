---
status: accepted
---

# CI covers three desktop platforms and runs the GPU self-test without a GPU

Pica has only ever been built on one Mac, so every push to `main` and every pull request runs formatting, Clippy (warnings are errors) and the tests on macOS, Linux and Windows with GitHub Actions. Rendering is checked by the headless self-test, on Linux against Mesa's software Vulkan driver (lavapipe) and on macOS against the runner's Metal device. Separate jobs build with the declared minimum Rust version and check dependencies against the RustSec advisory database, also weekly. Third-party actions are pinned to commit hashes.

## Considered options

- **Linux only.** Cheaper and faster, but platform-specific code (Metal, path handling, window backends) would break unnoticed.
- **Self-hosted GPU runner.** Tests real hardware, but needs a machine to maintain and is unsafe for pull requests on a public repository.

## Consequences

- The pixel-exact rotation and crop assertions must hold on the software driver too.
- Real-window behaviour (presentation, input, resizing) is not covered by CI.
