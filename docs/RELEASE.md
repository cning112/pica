# Release checklist

What someone must be able to do before Pica is called production ready
([ADR-0010](adr/0010-release-bar-is-user-journeys.md)). **1.0** marks the journeys
as required; **decide** marks those whose scope is open, **later** those left out.

Status: **pass** (tried), **fail**, **missing**, **unverified**. macOS unless noted.

| # | I can… | 1.0 | Status | Today |
|---|---|---|---|---|
| **Open** | | | | |
| O1 | open a folder that holds its photos in subfolders | 1.0 | pass | |
| O2 | learn why nothing, or not everything, is shown | 1.0 | pass | |
| O3 | choose a folder or photo without a terminal | 1.0 | unverified | the dialog opens; choosing in it not yet tried |
| O4 | open a photo from Finder with "Open With" | 1.0 | pass | tried with the `open` command, which sends what Finder sends; the menu itself not clicked |
| O5 | view HEIC photos | 1.0 | pass | with generated files; none from a camera yet |
| O6 | view my Apple Photos library | 1.0 | unverified | tried with a stand-in library; PhotoKit itself needs permission that only the owner can give |
| **Browse** | | | | |
| B1 | step through photos without waiting | 1.0 | pass | held key sharp on every step with 24-megapixel JPEGs |
| B2 | see added and removed files without reopening | 1.0 | pass | folders only; reopen Apple Photos to see its changes |
| B3 | move a photo to the Trash, or reveal it in Finder | 1.0 | unverified | moving to the Trash tried; what Finder shows on reveal not yet seen |
| B4 | see a photo's date, camera and size | decide | missing | |
| B5 | browse thumbnails | decide | missing | |
| **View** | | | | |
| V1 | see the photo without panels over it | 1.0 | pass | controls hide when the pointer rests |
| V2 | use full screen, and leave it with Esc | 1.0 | pass | run as commands; keys not pressed by hand |
| V3 | resize and maximise the window | 1.0 | unverified | resize, maximise and move tested on Linux in CI; not yet on macOS or Windows |
| V4 | see very large photos at 1:1 | 1.0 | pass | up to 120 megapixels; larger ones show at screen size |
| V5 | leave Pica open without it draining the battery | 1.0 | pass | draws only when something changes |
| **Edit and export** | | | | |
| E1 | trust that Pica never damages a file it did not create | 1.0 | pass | damaged sidecars and photo libraries refused |
| E2 | export an edited copy | 1.0 | pass | run as a command; the button not yet clicked |
| E3 | crop | decide | missing | everything but the handles exists |
| E4 | undo an adjustment | 1.0 | pass | run as commands; keys not pressed by hand |
| **When something goes wrong** | | | | |
| F1 | see which photo failed, on that photo and nowhere else | 1.0 | pass | |
| F2 | find out why Pica did not start or crashed | 1.0 | pass | log file and failed-start exit tried; the dialog not yet seen |
| F3 | keep using Pica after the GPU is reset | 1.0 | pass | tried by destroying the device; not by a real driver reset |
| **Install** | | | | |
| I1 | download Pica and double-click it | 1.0 | unverified | a version tag drafts a release; none published or downloaded yet, and Intel untried |
| I2 | run it without security warnings | later | missing | needs an Apple developer certificate, and there is none |
