# Websites preview

Build with `cargo build --locked --release --target x86_64-pc-windows-msvc -p focuser-ui --no-default-features --features native-slint`. Use **Websites preview** in the existing tray menu. **Manage websites** still opens the classic editor. The preview opens on demand and drops its window, models and callbacks on close. One Slint thread and its event loop can remain parked until Quit. The closed-window cost of backend caches still needs measurement.

The sidebar shows the original navigation as a visual reference. The preview edits literal domains and can search and remove existing rules of all kinds. Use the classic windows for other rule types and settings. Refresh reloads the engine view after external changes. The preview has no web or extension dependencies and does not change browser contracts.

## Assets and licensing

- Inter Variable comes from the upstream Inter 4.1 release under the included SIL Open Font License. The React UI uses the same Inter family. [Upstream font](https://github.com/rsms/inter/blob/v4.1/docs/font-files/InterVariable.ttf)
- The outline icons use the SVG geometry from the original frontend's Lucide React dependency. Retain the included upstream notices and the existing Focuser branding notice.
- Slint 1.19.1 offers a royalty-free desktop license with attribution conditions. Its prescribed AboutSlint widget is available directly from the sidebar. Verify the distribution terms and include applicable licenses before distributing any test build. [Slint license terms](https://docs.rs/crate/slint/1.19.1/source/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md)

## Live verification

Use a disposable database and an isolated, Defender-enabled Windows system. Compare the baseline and preview release builds with the same database, browser activity, DPI and power settings. Open and close 50 times. Capture private working set and private committed bytes before opening, after 60 seconds closed, and throughout the cycles. Check the +2 MiB pre-open and +4 MiB post-close targets, the +0.1 percentage point idle CPU target and any upward trend in handles, threads or memory. Confirm there are no redraw callbacks with all windows closed.

Personally compare matching Websites states at 100%, 125%, 150% and 200% scaling. Exercise list selection, search, empty/error states, domain adds, confirmed removal, locked rejection, keyboard focus, Narrator, repeated activation, closing and reopening. Verify the classic editor still opens and enforcement continues across the entire cycle. Test the existing official Chrome and Firefox extensions separately without modifications. Verify Intentional Override, protected startup on battery and native locks on the live system before expanding the experiment.
