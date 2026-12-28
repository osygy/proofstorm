# Rolling image support

Proofstorm's support policy counts release families: three for Bitcoin Core,
Core Lightning and LND; two for released mint and wallet implementations. Within
each family, keep one validated patch. `proofstorm-core::release_policy` defines
the family rules and numeric ordering. CLN families are year/month pairs; LND,
Nutshell and CDK use `0.N` families before 1.0. LND's normal `-beta` releases
qualify, while release candidates and development snapshots do not.

CDK's support floor is **0.18.0** for all mint presets and the CLI wallet. For
now, only the 0.18 family participates. Once 0.19 qualifies, retain 0.18 alongside
it; subsequent releases roll over the newest two qualified families. Do not
backfill the window with 0.17 or older releases. The audit and catalog validation
both enforce this floor.

The installed Rust catalog remains the authority for supported images. A recipe,
successful build, or upstream release alone does not add official support.
Experimental Cocod, LDK Server, and payment processor snapshots and infrastructure
helpers do not participate in the rolling window.

## Discover and prepare releases

```sh
just catalog-image audit
just catalog-image list
scratch="$(mktemp -d)"
just catalog-image build nutshell-mint@0.21.0 linux/arm64 "$scratch/nutshell"
```

The audit reads paginated official GitHub release feeds, filters drafts and
prereleases, and reports the versions to qualify and retire after qualification.
It does not edit the catalog, build images, publish packages, or start cells.
Incomplete windows never propose retirement. A feed error fails the audit rather
than returning a partial proposal.

Builds select a reviewed `RECIPE@VERSION` and an explicit platform. Existing bare
recipe names retain their historical version selection. The selected version is
recorded in new build receipts, and exact native probes must match it. Old
receipts without a version retain their original recipe/probe interpretation.
The clean-source and publication checks described in [README.md](README.md) still
apply. Build both architectures and retain their receipts.

The added preparation recipes are Bitcoin Core 29.4/30.3/31.2 and Nutshell 0.21.0/0.22.1.
Their checksums, source identities, and recipe digests
are recorded beside the recipes. LND and CLN use upstream immutable images, served
by digest from the Proofstorm GHCR mirror (see [README.md](README.md)).
Preparation recipes are intentionally separate from the installed support list.
CDK adds versioned 0.18.1, 0.18.2 and 0.18.3 mint and CLI wallet recipes. The 0.18.0
recipes and existing unversioned receipt interpretation remain unchanged.

The release inventory reviewed on 2026-09-16, with CDK refreshed on 2026-09-18,
Lightning and CDK patches refreshed on 2026-10-19 and again on 2026-11-12, the
Bitcoin window advanced to 32 on 2026-11-12, the LND window to 0.22 on 2026-12-22, and the CDK support floor applied:

| Implementation | Release families to qualify/retain |
| --- | --- |
| Bitcoin Core | 32.1, 31.2, 30.4 |
| Core Lightning | 26.06.10, 26.04.1, 25.12.1 |
| LND | 0.22.0-beta, 0.21.8-beta, 0.20.8-beta |
| Nutshell mint and wallet | 0.22.1, 0.21.0 |
| CDK mint presets and CLI wallet | 0.18.3; add a second family when 0.19 qualifies |

The catalog supports all three families in each window: Bitcoin Core 32.1
(preferred), 31.2 and 30.4; CLN 26.06.10 (preferred), 26.04.1 and 25.12.1; and LND
0.22.0-beta (preferred), 0.21.8-beta and 0.20.8-beta. CDK and Nutshell mints claim
every supported LND and CLN family.

LND 0.20 and older cannot run on Bitcoin Core 32. They detect Taproot from the
`taproot` deployment in `getdeploymentinfo`, which Bitcoin Core 32 removed
(bitcoin/bitcoin#26201, with no `-deprecatedrpc` switch), and refuse to start.
LND 0.21 checks `script_flags` instead (lightningnetwork/lnd#10683, not backported).
Those LND entries therefore declare only Bitcoin Core 31.2 and 30.4, the compat
matrix records the 0.20 pair as excluded, and qualification pairs each Lightning
release with the newest Bitcoin Core it declares.

Bitcoin Core 32 also caps simultaneous RPC clients at 16 by default
(`-rpcmaxconnections`). Agents can raise it with the `rpc_max_connections` setting
on Bitcoin Core 32 and newer; zero keeps the upstream default, and older releases
refuse a non-zero value because their daemons reject the flag.

Bitcoin Core 32 also rewrote the `txindex` format, and 31 and 30 can't read it.
`txindex` is on by default, so a 32.x node can't be moved to an older family in
place. Editing a component's version is refused today anyway, because it
replaces the image and Proofstorm has no data migration for that; the refusal
says to recreate the cell. To change a cell's Bitcoin Core family, recreate the cell. If in-place version changes are ever
allowed (PS-55), moving from 32 to 31 or 30 with `txindex` on must stay refused.
A store test pins today's refusal.

CLN 26.06.8, 26.06.9 and 26.06.10 are upstream security point releases.
LND 0.21.6-beta and 0.20.7-beta disable MPTCP listeners by default as a
mitigation for CVE-2026-98432; the LND patches have no database migrations.
LND 0.22 opens channels only with peers that support anchors, and an invoice reads
`ACCEPTED` until its HTLCs are final, then `SETTLED`. LND 0.19.3-beta left the
window when 0.22 joined it; it is deprecated and retained for existing locks.
Bitcoin Core 31.1, CLN 26.06.9 and 26.06.7, LND 0.21.4-beta, 0.21.3-beta,
0.20.5-beta and 0.20.4-beta, and Redis 8.10.2 and 8.10.1 are deprecated and
retained for existing locks. Mint compatibility lists are qualification
claims, so they name only the new patches. Editing an existing cell re-resolves its
lock, so a cell on a deprecated patch must be recreated before it can be edited.
The CLN 26.06.10 multi-platform digest is
`sha256:59f10c4c7429bb80791481c906859f6de1aa58ef224758aa25d50b7d47fc0c04`.
Installed-component qualification and candidate compatibility use the same pins.
`cln-hold` is still built on CLN 26.06.7 until its own native rebuild and publication.
Historical release receipts and saved locks remain records of their original artifacts.

New cells get Keycloak 26.8.2 as the OIDC provider for CDK and Nutshell auth;
25.0.6 is deprecated and retained for existing locks. Keycloak 26 renamed the
bootstrap administrator settings to `KC_BOOTSTRAP_ADMIN_*` (the renderer picks the
names from the locked version) and answers a wrong password with HTTP 400
`invalid_grant` instead of 401.

## Qualification and promotion

Run the relevant component contracts with explicit images:

```sh
just check-component-driver nutshell DRIVER_IMAGE NUTSHELL_IMAGE linux/arm64 0.21.0
just check-component-driver bitcoin DRIVER_IMAGE BITCOIN_IMAGE linux/arm64
just check-component-driver cdk DRIVER_IMAGE CDK_CLI_IMAGE linux/arm64
```

Nutshell tests exercise actual mint and wallet processes, mutual TLS, quota
isolation, native quote claiming, wallet isolation, and token accounting. Their
Lightning backend is FakeWallet; they do not prove LND/CLN payments. Bitcoin
tests mine a regtest chain, restart the process, and reopen the persistent wallet.
CDK's wallet component contract checks native noninteractive startup, independent
seed identities, reopening persistent state, and the helper boundary.
CDK's mint presets use the 0.18 configuration contract. The older 0.17 mint
configuration interface and wallet are outside the support and qualification scope.

The `Component image qualification` workflow runs these builds and contracts on
native Linux AMD64 and ARM64 runners when relevant pull requests change, or by
manual dispatch. It also runs the Bitcoin/Lightning release pairings (18, less the
recorded LND 0.20 exclusion) and the two Nutshell mint and wallet families on
Bitcoin Core 31.2 against every selected Lightning release,
plus the CDK 0.18 wallet against both Nutshell mints with the preferred LND release.
It saves exact image receipts, helper identity, version probes and structured
live results as artifacts. It has read-only repository permissions and does not
publish images. See [the compatibility runner](../tests/component-compat/README.md)
for local invocation and the boundaries of this evidence. PostgreSQL, Redis,
OIDC, CDK 0.18 mint/backend checks, and managed-cell acceptance remain separate
qualification requirements.

The workflow also builds `ldk-server@0.1.0-50fe752` and
`cdk-ldk-server-processor@0.1.0-d7244e2` in separate jobs for each native
architecture. Their offline probes verify the node and CLI versions, or the
processor executable and pinned source revision. These jobs retain build logs,
image receipts, image inspection, and probe output, including on failure.
The `ldk-server-processor` live gate separately checks gRPC readiness, payments,
quote recovery, and restart persistence; the image jobs do not establish those
integration behaviors.

Nutshell 0.21 and 0.22 use the `nutshell-mint/0.21/v1` and `nutshell-mint/0.22/v1`
action contracts. The renderer derives the expected native version from the locked
contract, including for candidates that inherit it. Their CLN backend uses a
restricted `xpay` rune saved separately as `cln-xpay.rune`. Existing 0.20 cells keep
their `pay` rune and startup command. Nutshell 0.22 only adds settings (BIP-39
`MINT_MNEMONIC`, a separate auth key, melt leases and in-memory cache limits);
Proofstorm keeps generating `MINT_PRIVATE_KEY`, which 0.22 still accepts with a
deprecation warning, and agents can opt into `MINT_MNEMONIC` through the native
settings override. 0.22 adds mint database migrations, so support covers fresh
cells, not an in-place upgrade from 0.21. Nutshell candidate builds stay based on
0.21.0 until the candidate profile is requalified on 0.22.
The settings observer rejects mismatched or unreviewed native versions.

Before catalog promotion, verify anonymous image availability, native amd64 and
arm64 behavior, actual Bitcoin/Lightning dependency pairings, mint/backend and
wallet/mint pairings, and all advertised storage/authentication capabilities.
Record evidence for each claimed edge. Emulated tests are useful preparation,
but do not establish native AMD64 qualification. Fresh-version support also does
not establish an in-place database migration or downgrade path.

The catalog selects CDK 0.18.3 for all three mint presets and the CLI wallet.
The CDK 0.18.2 mint and the 0.18.2, 0.18.1 and 0.18.0 CLI wallet entries are
deprecated and retained for existing locks. CDK 0.18.3 fixes SQL transaction
cleanup and stops a lost SQLite in-memory database from silently reopening empty. Nutshell
0.22.1 is preferred for both mint and wallet, with 0.21.0 still supported and 0.20.3
deprecated for existing locks. Every supported Nutshell mint claims both supported
wallet families. All Nutshell releases share the configuration schema; 0.21 and
0.22 mints select their versioned action contract for native version checking and
CLN `xpay`.
The [alpha.16 verification record](../release/component-refresh-alpha16-verification.json)
lists the exact artifacts, the local arm64 gate runs and the native CI runs for
this window.

The current CDK, LND and CLN releases are the `CDK_VERSION`, `LND_VERSION` and
`CLN_VERSION` constants in `proofstorm-core`; catalog compatibility lists, candidate
baselines and acceptance gates read them, so a patch bump changes them in one place.
When promoting subsequent versions, add the exact image/provenance and contracts to the catalog,
make the newest validated family preferred, and retire the oldest in the same
reviewed release change. Regenerate coverage, schemas and affected render
fixtures, then run `just check` and the affected live acceptance gates. Keep
candidate build baselines and profiles aligned with the promoted contracts.

## Retirement

Preferred and supported entries count toward the window. Deprecated entries
remain available for historical locks but do not appear in ordinary catalog
discovery; request the `deprecated` lifecycle filter to inspect them. New-cell
admission rejects retired versions, including previously published plans first
materialized after retirement. Existing instances retain their exact locks.

Keep archived image digests, provenance, runtime contracts, and registry content.
Retirement never rewrites a lock, upgrades a volume, or deletes an image. A failed
qualification retains the previous validated window. The current catalog can
temporarily contain fewer families while the initial inventory is being filled;
the audit reports the remaining qualification work.
