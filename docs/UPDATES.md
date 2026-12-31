# Updates

## For users

Download the native archive or desktop installer matching your platform and check the `SHA256SUMS.txt` entry from that release. Preserve configuration and local readings when replacing binaries.

### Offline verification

Use the CLI to inspect local update state or check a signed manifest and package. These commands make no network requests and install nothing.

    fleet-watch update --status --json
    fleet-watch update --verify-manifest manifest.json --pubkey update_key.pub --artifact package.zip --json

For bundles that use The Update Framework (TUF), point `--verify-tuf` at the metadata directory. Verification requires a provisioned trust root. The CLI uses its embedded root by default. Use `--tuf-root` only with a root obtained independently from a trusted source.

    fleet-watch update --verify-tuf BUNDLE/tuf --tuf-root TRUSTED_ROOT.json --json

To check a file's length and SHA-256 digest, supply both `--artifact PATH` and `--target NAME`. Use the exact target name from the verified metadata. The CLI keeps no version history. The daemon records accepted metadata versions to reject older ones.

### Supervised program slots

Slot updates require a running `fw-daemon --supervise`, a reachable HTTP API with `GET /v1/health`, and a provisioned TUF root embedded in the daemon. The [root in this checkout](../rust/assets/tuf_root.json) has no keys. The CLI's `--tuf-root` option cannot provision the daemon.

    fw-daemon --apply-slot --bundle BUNDLE --json
    fw-daemon --status --json

The daemon checks the four native binaries against the signed metadata in `BUNDLE/tuf`, stages them together in the inactive slot (`slot-a` or `slot-b`) and requests a restart when idle. If the restart is refused, the trial waits for the next start.

The supervisor requires three consecutive healthy responses for the new version within 10 seconds, then monitors it for 60 seconds. A failed launch, crash, missed deadline or three consecutive unhealthy responses trigger automatic rollback to the previous usable slot or the installed executable. During the 60-second trial, missing responses also count as failures. Check `program_slots` in the daemon status for the active slot, trial starts and last rollback reason.

## For release maintainers with a source checkout

The [release workflow](../.github/workflows/release.yml) builds the platform packages. For a separately managed signed update channel, build the four native binaries for one target, then pass their directory to the offline signing tool. Use one output directory per target. Store the private signing seed outside the repository.

    python -I -B -X utf8 tools/release.py build --artifacts rust/target/release --version X.Y.Z --commit COMMIT_SHA --key PATH --out OUTPUT
    python -I -B -X utf8 tools/release.py verify --out OUTPUT

The signer checks the update key in the source tree, verifies staged archives before promotion, and rejects changes to the identity of an already published archive.
