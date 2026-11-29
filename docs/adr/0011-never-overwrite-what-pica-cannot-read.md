---
status: accepted
---

# Pica refuses to write where it could destroy something

Pica promises not to damage photos, yet saving an edit replaced any existing sidecar, including one it had failed to parse or one written by a newer version, and it would write sidecars and exports inside an application's photo library. A save is now refused when the existing sidecar cannot be read, declares a newer schema version, or when the photo lies inside a photo library package (`.photoslibrary`, `.photolibrary`, `.migratedphotolibrary`, `.aplibrary`, `.lrlibrary`, `.lrdata`), including through a symlink. The refusal is reported like any failed save ([ADR-0004](0004-report-failed-sidecar-writes.md)).

## Considered options

- **Back the old sidecar up, then write.** Editing keeps working, but leaves backup files nobody knows to look at, and an older Pica would still drop a newer version's settings from the live file.
- **Keep sidecars for library photos in the application data directory.** The right design once Pica supports a photo library; today it would imply support that does not exist.

## Consequences

- Library photos can be viewed but their edits last only for the session, and they cannot be exported in place.
- To edit a photo with a damaged sidecar, the user must move that file aside.
