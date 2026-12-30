# Focuser personal Windows packaging

The workflow packages an approved application commit from
`codex/focuser-1.0-corrective` using the reviewed workflow revision on
`codex/focuser-1.0-packaging`. The current application commit is
`a343481a72f64bb792a7403661484e5be77126f8`.

## Set up approval

Make the implementation available on `codex/focuser-1.0-packaging`. An
administrator with repository Actions variable access records the personal
Windows strict-runtime pass in **Settings → Secrets and variables → Actions →
Variables** under `PERSONAL_STRICT_APPROVAL`. This is repository configuration.
Use the following fields after an actual personal pass.

| Field | Value |
| --- | --- |
| `source_sha` | Full application commit tested on the personal PC |
| `source_tree` | Git tree of that commit from `git rev-parse '<commit>^{tree}'` |
| `result` | `passed` |
| `workflow_sha` | Full revision of the strict-runtime workflow run |
| `run`, `attempt`, `artifact` | Strict-runtime run ID, attempt, and artifact ID as JSON integers |
| `archive_sha256` | Lowercase SHA-256 of the verified strict artifact ZIP |
| `executable_sha256` | Lowercase SHA-256 of the strict test executable that passed |

Record only these fields. Keep the personal transcript private. The strict
artifact must be unexpired and attested by the existing
`windows-slint-strict-runtime.yml` workflow on
`codex/focuser-1.0-strict-runtime`. The previously approved strict run applies
to its own source commit. The historical Stage 8 supplementary WMI collection
failed and remains historical evidence. A future application delta outside the
reviewed Stage 8 path policy requires a separate source review.

## Run it

1. Open **Actions → Windows x64 test build → Run workflow**.
2. Select `codex/focuser-1.0-packaging` and `native-slint`. Enter the full
   approved application commit under `source_sha`. Leave the comparison
   fields at their defaults.
3. Start the run after both exact-source Stage 7E Slint CI and personal strict
   runtime have passed. The workflow verifies the approval before starting
   native validation and the payload build. The installer job verifies the
   approval again, confirms the producer jobs and their mandatory steps, and
   independently downloads and verifies the attested payload.
4. After the workflow succeeds, download
   `Focuser-1.0.0-Windows-x64-Personal-Validation` within one day. The run
   summary lists the installer and ZIP SHA-256 values. The bundle includes
   the verified inventories and build evidence. Use the artifact's delete
   control after personal validation if it is still available.

The producer and installer must use the same run attempt. Start a new dispatch
or rerun all jobs if a retry is needed. The final upload follows the installer
inventory, Defender, and attestation checks. If GitHub's downloaded ZIP fails
its independent verification, the workflow attempts to delete that artifact
and marks the run as failed.
