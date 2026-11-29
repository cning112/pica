---
status: accepted
---

# A version tag drafts a release with a universal Mac app

The app existed only as an artifact of a CI run, which needs a GitHub account and expires. Pushing a tag `vX.Y.Z` that matches the version in `Cargo.toml` now runs the tests, builds one `Pica.app` for both Apple silicon and Intel, and creates a **draft** GitHub release holding it and the installation notes. Publishing the draft is a person's decision. CI builds the same universal bundle on every run, so a release cannot fail for the first time on its tag.

## Considered options

- **Publish on tag.** One step fewer, and no chance to try the download before others get it.
- **Separate downloads per processor.** Smaller, but people have to know which Mac they have.

## Consequences

- The download stays unsigned (ADR-0016); the notes say how to allow it.
- Intel Macs get a build nobody has run.
- No Windows or Linux downloads yet.
