# Native Win32 validation

## Live startup

- Automatic startup passed in the latest live sign-in with the installed `250611a` prototype, without manually launching Focuser.
- The earlier missed startup may have occurred on battery. Its cause has not been confirmed on the test PC.
- Battery-powered sign-in and continued operation when switching from AC to battery still require live verification.

## Distribution hold

Zen Browser blocked the GitHub Actions ZIP from commit `c8e5494` twice with a malware download warning. Windows Defender showed no new detection in the reported test. The browser's underlying reason and any specific flagged payload remain unresolved. The investigation is paused and that artifact remains on hold.

- Artifact ID `16624071427` from run `48990878872`
- ZIP SHA-256 `08bf8344002948d8efdf4ffa4e7d3d6eb7fea2c38efea43172544e5d23899e1d`
- Installer SHA-256 `529a79565b5b77effdfd01a16456997de1f380d9e55ac000ca8558dac583ed67`

The website-management milestone is a separate functional change. Its package is for isolated validation with Defender enabled. The earlier download warning remains unresolved.
