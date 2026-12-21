# Focuser desktop UI

Build with `cargo build --locked --release --target x86_64-pc-windows-msvc -p focuser-ui --no-default-features --features native-slint`. Left-click the tray icon or choose **Open Focuser** to open or focus the Slint window. The Slint child runs unelevated on demand and exits when its last window closes. The resident tray owns enforcement and the browser API. If the child fails to open, the tray shows recovery instructions while enforcement continues. The separate `native-tray` build uses the classic Win32 forms.

Create a block list directly from an empty Websites page. The Websites editor shows blocked rules, exceptions and bulk import for the selected list. Block Lists includes daily allowances and manual protection. Use **Edit exact times** in Schedule to enter minute or second boundaries for weekly slots. Open **Intentional Override** from Websites or from the extension. Changes made in Focuser update the page immediately. Navigation and window activation reload current state.

## Assets and licensing

- Inter Variable comes from the upstream Inter 4.1 release under the included SIL Open Font License. The React UI uses the same Inter family. [Upstream font](https://github.com/rsms/inter/blob/v4.1/docs/font-files/InterVariable.ttf)
- The outline icons use the SVG geometry from the original frontend's Lucide React dependency. Retain the included upstream notices and the existing Focuser branding notice.
- Slint 1.19.1 offers a royalty-free desktop license with attribution conditions. Its prescribed AboutSlint widget is available in Settings. Verify the distribution terms and include applicable licenses before distributing any test build. [Slint license terms](https://docs.rs/crate/slint/1.19.1/source/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md)

## Live verification

Use a disposable database and an isolated, Defender-enabled Windows system. Compare the baseline and current release builds with the same database, browser activity, DPI and power settings. Open and close 50 times. Capture private working set and private committed bytes before opening, after 60 seconds closed, and throughout the cycles. Check the +2 MiB pre-open and +4 MiB post-close targets, the +0.1 percentage point idle CPU target and any upward trend in handles, threads or memory. Confirm there are no redraw callbacks with all windows closed.

Personally compare matching Websites states at 100%, 125%, 150% and 200% scaling. Exercise list creation, selection, activation and deletion, and verify protected actions are refused. Try all rule types, exceptions, search and type filters, both import paths, and cancel and accept the entire-internet prompt on a disposable list. Create the first list and delete the last one. Check that the selector and tabs stay compact and the empty state fills the available space. Check keyboard focus, Narrator, tray menu navigation, repeated activation, closing and reopening. Verify enforcement continues while the window is closed or fails to open. Test the existing official Chrome and Firefox extensions separately without modifications. Verify Intentional Override, protected startup on battery and native locks on the live system before expanding the experiment.
