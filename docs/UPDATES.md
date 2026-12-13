# Updates

## For users

Download the native archive or desktop installer matching your platform and check the SHA256SUMS.txt entry from that release. Preserve configuration and local readings when replacing binaries. The CLI can inspect local update state and verify a signed manifest.

    fleet-watch update --status --json
    fleet-watch update --verify-manifest manifest.json --pubkey update_key.pub --artifact package.zip --json

## For release maintainers with a source checkout

The [release workflow](../.github/workflows/release.yml) builds the platform packages. For a separately managed signed update channel, build the four native binaries for one target, then pass their directory to the offline signing tool. Use one output directory per target. Store the private signing seed outside the repository.

    python -I -B -X utf8 tools/release.py build --artifacts rust/target/release --version X.Y.Z --commit COMMIT_SHA --key PATH --out OUTPUT
    python -I -B -X utf8 tools/release.py verify --out OUTPUT

The signer checks the update key in the source tree, verifies staged archives before promotion, and rejects changes to the identity of an already published archive.
