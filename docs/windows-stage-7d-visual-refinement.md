# Stage 7D visual refinement

Base application source is `bab536ea874cea632512fa9a38f31ead39f528a7`.

- The full navigation sidebar uses an accent-tinted version of the shared glass surface. The gradient and border provide a static highlight. Dark scrim colors preserve contrast over light and dark desktop backdrops, with opaque stops when desktop acrylic is unavailable.
- The shared destructive hold control fills from left to right across the rounded button interior. Text, icons and the focus border remain above or outside the fill. The existing 1.5-second hold, cancellation paths, callback, reset confirmation and backend authorization stay in place.
- Confetti covers the content pane with 24 larger, outlined particles. Circles, squares and fluttering strips fan outward and fall over 1.25 seconds. The particle subtree exists only during an eligible celebration and has no input handlers. Only a successful user enable can start it.
- Sidebar and segmented tabs use a 150 ms ease-out selection pill. Selection changes immediately, and rapid switches retarget the pill from its current position. Reduced motion still makes the pill instant and suppresses confetti.

All changes are in the temporary Slint UI. The existing software renderer, hold timers and bounded confetti timer are reused. No resident process code, dependencies, browser extension files, native messaging, HTTP protocol, or installer code changed.

## Verification

The offscreen software-renderer checks cover sidebar label contrast, hold fill geometry and cancellation, pill timing and retargeting, confetti coverage and cleanup, reduced motion and idle redraw. The Windows workflow also runs the native Slint, shared authorization, and classic native checks.

Live Windows checks pending include acrylic appearance under light and dark desktop themes, accent changes, keyboard and pointer holds at multiple DPI settings, and subjective animation smoothness during rapid switching and resizing. The official Chrome and Firefox extensions were not exercised live for Stage 7D.
