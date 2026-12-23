# OpenFi on Stellar: Credential Registry, Allowance State Machine and Settlement Router (prototype)

OpenFi lets treasury teams and AI agents pull funds from bank accounts under on-chain spending limits, with cleared funds settling on Stellar. This repository holds the first slice of the Stellar layer: a Soroban **custom-account** contract that enforces an agent's mandate. An agent holds a session key that can only move funds within a per-epoch cap, before an expiry, to allowlisted destinations, and only until the owner revokes it. Every check runs in `__check_auth`, so a transfer that breaks the mandate fails on-chain.

## Status

| Part | State |
|---|---|
| Allowance State Machine: several tokens and agent keys per mandate; limits per payment, per epoch, per destination, per key and in total; expiry; revocation of a key or the whole mandate | **Real**, deployed on testnet ([CA5NZJWH…PXLO](https://stellar.expert/explorer/testnet/contract/CA5NZJWHXZCO7T7Q4DXH3TWSXUKKIWXEQDPPQK7V5GVY6AV2LYBMPXLO)). Unit, property and fuzz tests in CI. |
| Credential Registry: SEP-10 wallet binding, W3C VC-JWT issuance, hash anchored on-chain, verification level, one wallet per person, revocation | **Real**, deployed on testnet ([CARYG5CN…6RHS](https://stellar.expert/explorer/testnet/contract/CARYG5CNPKOWXS6EWU622NVZKERIAIZJEMG6CY5KJAKQ7U3OBRDH6RHS)). The allowance account checks it at mandate creation **and on every transfer**, so revoking a credential stops the owner's mandates at once. The 2026-11-09 evidence contract below predates the Registry and still uses the earlier issuer allowlist. |
| Settlement Router: releases USDC for a cleared bank debit, idempotent per payment ID | **Real**, deployed on testnet ([CD5ITC5U…DKOC](https://stellar.expert/explorer/testnet/contract/CD5ITC5UHNNIEZO254RVAXNCHTWHYQN45I6KGUJYBNMOEYDD7EC2DKOC)). The evidence run below used the earlier router ([CDG3QJXN…KJCI](https://stellar.expert/explorer/testnet/contract/CDG3QJXN5CSDH7MXH5FXQVLG4O5GAYXJWCBHCTK3AMCN45QA3MWLKJCI)), which had no mandate check. |
| Bank-debit webhook listener (`scripts/settle-server.js`) | **Real**. Driven end to end by a sandbox bank debit from Flick's open banking sandbox (see below). |
| Router accepts the current allowance account | **Real**, deployed on testnet ([CDQQQU2Q…D2DK](https://stellar.expert/explorer/testnet/contract/CDQQQU2QDYJJ7NGW47L2QIHXDQOT7JOMYYGHIGTCEXKEQM27RKJWD2DK)). It also refuses a mandate whose owner is no longer verified. The routers above are pinned to earlier allowance code. |
| Router pays only into a live mandate | **Real** in code: `settle` refuses any destination that does not run the allowance account code (Wasm hash checked on-chain) or whose mandate is unknown, revoked, expired or for another token. Live on the testnet router above: a 1 USDC settle into a live mandate ([129f1396…](https://stellar.expert/explorer/testnet/tx/129f139695fa9f80169138921e5581b5f44937f53922ff6471d345f5b729a5a5), `Settled` carries `mandate_id`). |
| Router authority | Prototype uses a single key; production uses a threshold multisig. |

## Testnet evidence

### Allowance account: every limit

Run of 2026-12-23 (UTC), `scripts/allowance-demo.js`, with fresh testnet keys. The tokens are native XLM and TUSD, a test asset the run issues. One mandate: 30 XLM a payment and 50 a day; the payee gets at most 45 a day and the supplier 5; the helper key may spend 10 a day; TUSD is counted separately. Every refusal is a failed transaction carrying the contract's own error. Full record: [`evidence/2026-12-23/allowance-run.json`](evidence/2026-12-23/allowance-run.json).

| Step | Result | Transaction |
|---|---|---|
| An owner nobody verified creates a mandate | rejected, `#1` NotVerified | [ec43fa4d…](https://stellar.expert/explorer/testnet/tx/ec43fa4d0838d315c478ea5d809987060ff9e776102bd0c5bb0f999f8c641500) |
| Verified owner creates the mandate | accepted | [597bc91c…](https://stellar.expert/explorer/testnet/tx/597bc91cc8e795f8fa5a254598a659ef5a6b955d23cac0c57c587b6e0933e3eb) |
| Agent pays the payee 30 XLM | accepted | [62147777…](https://stellar.expert/explorer/testnet/tx/62147777a6d72fc91c102fed3d659dcc3c20ddbc2b69e5d02170be20269d4e72) |
| 31 XLM in one payment | rejected, `#16` PerPaymentCapExceeded | [76e8c4c4…](https://stellar.expert/explorer/testnet/tx/76e8c4c4c337b314c39200dd5e396423fb6ffeee8273febd1669cd3e3392c1ac) |
| Agent pays the supplier 5 XLM | accepted | [1ab3b85a…](https://stellar.expert/explorer/testnet/tx/1ab3b85a5b00470b53166eaf5ff2e5720c7e7f7a1c2c2363103b178d562c4320) |
| 1 XLM more to the supplier | rejected, `#17` DestinationCapExceeded | [8a22caa0…](https://stellar.expert/explorer/testnet/tx/8a22caa094c5ceaf4696edb34c3d198d2df6118ac22ba74980271bcaf1f634f0) |
| Helper key pays the payee 10 XLM | accepted | [aa062091…](https://stellar.expert/explorer/testnet/tx/aa0620914232fd31cebc1e76c354891363478c57803770da353db1bfaca1d33d) |
| 1 XLM more with the helper key | rejected, `#18` SessionCapExceeded | [019c29f1…](https://stellar.expert/explorer/testnet/tx/019c29f11f581254fe1f466b98e4e7b652685b84065b9eb5a0beea62a17ca352) |
| Agent pays 6 XLM with 45 of 50 used | rejected, `#5` CapExceeded | [7742cbd9…](https://stellar.expert/explorer/testnet/tx/7742cbd94ef411618cca8c76b8c4f7cea00700bc1dd29d39201e5ef72f3a652d) |
| Agent pays the payee 20 TUSD | accepted | [9ecca031…](https://stellar.expert/explorer/testnet/tx/9ecca0311dbae2f97e388bae20ebc98502deea7f192d9a37bb23d847216711a6) |
| A payee that is not on the mandate | rejected, `#6` DestinationNotAllowed | [ccf30a39…](https://stellar.expert/explorer/testnet/tx/ccf30a396fb08e7dcc4fd90ca43c22ddd9179834540b3be16cccf816d26457be) |
| A second mandate after its 60-second expiry | rejected, `#4` MandateExpired | [21c461d3…](https://stellar.expert/explorer/testnet/tx/21c461d3a74c11d07cf2c440bc9ffdcde6f4155b09fe54174feab59439aee6bb) |
| The Router settles 20 XLM into the mandate | accepted | [b05ccd24…](https://stellar.expert/explorer/testnet/tx/b05ccd2475bfc811622942c7211fc1ca5d138c40b93f90839b3d1d0e1072c0ad) |
| Helper key after the owner revoked it | rejected, `#14` SessionKeyRevoked | [b20739e1…](https://stellar.expert/explorer/testnet/tx/b20739e135a59c9eb96b4960408f39ef5eaa8f92ae29d489ebd08f3295f5c72b) |
| The other key still works | accepted | [a3bb2187…](https://stellar.expert/explorer/testnet/tx/a3bb21873ab11b0eef1a512886858dc97f510758608575feb0997ddd767d704f) |
| Agent after the owner revoked the mandate | rejected, `#3` MandateRevoked | [9fcd54d8…](https://stellar.expert/explorer/testnet/tx/9fcd54d80895d82752f876d2860ee67843eea358ea43b1cbe1a5321f87fe40c4) |

### First prototype: the demo video run

Run of 2026-11-09 (UTC) with Circle's testnet USDC, the same run as the demo video, on the first version of the allowance contract (one token and one key per mandate). Every row is verifiable on the explorer; the two failed transactions show the contract's error code in their diagnostic events.

| Item | Link |
|---|---|
| Allowance account contract | [CCA3E57A…HIQAU](https://stellar.expert/explorer/testnet/contract/CCA3E57AE4TU3LDTKCREKXTGGJZVDOT2DXCXXSHMUGOL3EBD467HIQAU) |
| Token: USDC (testnet) | [CBIELTK6…DAMA](https://stellar.expert/explorer/testnet/contract/CBIELTK6YBZJU5UP2WWQEUCYKLPU6AUNZ2BQ4WWFEIE3USCIHMXQDAMA) |
| Mandate created ($50/day cap) | [54c3f53b…](https://stellar.expert/explorer/testnet/tx/54c3f53b061564f964481bd9682fa9f5f704c9733858b8bb7cdf92afa720a333) |
| $30 transfer accepted | [996380ec…](https://stellar.expert/explorer/testnet/tx/996380ec85e953ca9b7e1b239c9a3634a886b573ac348090057301a3ec66e7e8) |
| Second $30 transfer rejected on-chain (`Error(Contract, #5)`, CapExceeded) | [3f4e3639…](https://stellar.expert/explorer/testnet/tx/3f4e363966530878b2a3437439335ea3231414de2f61819206d490c1a2e703b1) |
| Mandate revoked | [cb254d06…](https://stellar.expert/explorer/testnet/tx/cb254d0693cf0000a44e11adcb21890671a80e598eca8e75f0fea119d76a39d0) |
| $1 transfer after revocation rejected on-chain (`Error(Contract, #3)`, MandateRevoked) | [36efe3f1…](https://stellar.expert/explorer/testnet/tx/36efe3f1f02e15712d22cf014aa8094121ebc67a411c65d18f8576c4a8fcca41) |
| Expiry (`scripts/expiry-demo.js`): mandate #2 created with a 60-second expiry | [4d55c212…](https://stellar.expert/explorer/testnet/tx/4d55c212d2c5bab9d45ddba35cf87a6ad5e520e997e164cff07b32e9c538a74d) |
| $1 transfer before expiry accepted | [bda72768…](https://stellar.expert/explorer/testnet/tx/bda72768d042da8fb42a9c54d1785039085613a2b50f30f8f765945091f8ac95) |
| $1 transfer after expiry rejected on-chain (`Error(Contract, #4)`, MandateExpired) | [ec465f6c…](https://stellar.expert/explorer/testnet/tx/ec465f6cd7334a98fad23f4c3758b9ffa6469dba426cc2011f04299e63ca3a82) |

### Sandbox bank debit to Stellar settlement

Same run. In Flick's open banking sandbox checkout, the payer linked a sandbox bank account (First Example Bank, checking ••••4821) and authorized a $30.00 one-off USD bank debit. (`scripts/start-debit.js` starts the same kind of debit through the API.) When it cleared, the sandbox sent a signed `paid` webhook; the listener verified it, read the amount and destination from the charge, and the Settlement Router released 30 USDC into the mandate account. The bank charge ID is the topic of the on-chain `settled` event.

The sandbox's bank leg ran on its deterministic mock (`live: false`); the HTTP contract, webhook payloads and signing are the same as with the live rail.

| Item | Link |
|---|---|
| Bank charge `chg_mock_9a2117c3-9646-455b-be4a-44490aa2b215` ($30.00 + $0.30 fee) cleared, webhook delivered | sandbox |
| Router `settle`: 30 USDC to the mandate account, `settled` event keyed by the charge ID | [8cd25770…](https://stellar.expert/explorer/testnet/tx/8cd25770d3de18256789e72fdfadf55049dd49ce8efdbdf2f7603cd9f3d44b27) |

### Credential Registry: a revoked credential blocks the mandate, and one person gets one wallet

Run of 2026-12-23 (UTC), `scripts/registry-demo.js`, with fresh testnet keys and native XLM. The owner proves control of their wallet with a SEP-10 challenge, OpenFi issues a VC-JWT (no personal data) and anchors its SHA-256 on-chain; the owner's agent then spends under a mandate until the credential is revoked. Full record, including the VC-JWT: [`evidence/2026-12-23/registry-run.json`](evidence/2026-12-23/registry-run.json). (`evidence/2026-12-20/` is a run of the first Registry build, before levels and the one-wallet rule.)

| Item | Link |
|---|---|
| Credential Registry contract | [CARYG5CN…6RHS](https://stellar.expert/explorer/testnet/contract/CARYG5CNPKOWXS6EWU622NVZKERIAIZJEMG6CY5KJAKQ7U3OBRDH6RHS) |
| Allowance account wired to the Registry | [CCJSMR3P…S6ZT](https://stellar.expert/explorer/testnet/contract/CCJSMR3PFFG5T3RGMGUSXV2ZP3OYNTEKKDX5CQY272AXLCQNACH2S6ZT) |
| OpenFi issuer registered | [721716ee…](https://stellar.expert/explorer/testnet/tx/721716ee974d6f76e60cacf012aae7fbd2cc5a75c86b313e5e411d1b0d81310c) |
| Credential hash anchored for the owner (`CredentialRecorded`) | [4b2218c9…](https://stellar.expert/explorer/testnet/tx/4b2218c9bd68f85fb16786d956549956de061b4bada391f48aae89a402319aaa) |
| Mandate created (20 XLM/day) | [3da2d5e1…](https://stellar.expert/explorer/testnet/tx/3da2d5e157ebf32348ea601e06f24551219b4636b35de95cc4142a95af8f9232) |
| 5 XLM agent transfer accepted while the credential is valid | [57e644ff…](https://stellar.expert/explorer/testnet/tx/57e644ff599b8b24438e1dd5f06f119da533b567a4a605ac3523f6cd5fb71229) |
| Credential revoked by the issuer (`CredentialRevoked`) | [c631675e…](https://stellar.expert/explorer/testnet/tx/c631675e57724cd5f3f2b729d25463d2d85d0636844d44dda2447d48e02a2d38) |
| Same mandate, same key, 5 XLM: rejected on-chain (`Error(Contract, #1)`, NotVerified) | [d15a2f1d…](https://stellar.expert/explorer/testnet/tx/d15a2f1d0dbc6892dba51a0327763b737dbcd9b026d0c154bfd6ef706ecfb633) |
| The same person registers a second wallet: rejected on-chain (Registry `Error(Contract, #10)`, DuplicateIdentity) | [984fdb1c…](https://stellar.expert/explorer/testnet/tx/984fdb1c9d3a54a271f6eb23607e5d4e4b2d81708c18aa50b5e6424e21684c00) |

After revocation, simulation also shows the owner cannot create a new mandate (`#1` NotVerified) and the revoked hash cannot be anchored again (Registry `#7` HashRevoked).

**Testnet resets.** Stellar testnet is periodically reset (next scheduled: 16 Dec 2026), which removes these contracts and transactions from the explorer. The Horizon records of every transaction above are archived in [`evidence/`](evidence/) (each includes the signed envelope, result and ledger). After a reset, redeploy and re-run `scripts/demo.js` to regenerate live links.

## How it works

```
owner ──create_mandate / add_session_key / revoke──►  Allowance account (custom account, holds funds)
                                                         │
agent ──signs auth with its session key──► token.transfer(account → payee, amount)
                                                         │
                                             host calls account.__check_auth
                                             ├─ session key known and signature valid
                                             ├─ mandate and key not revoked, not expired
                                             ├─ owner still verified in the Credential Registry
                                             ├─ call is a transfer, from this account, of a listed token
                                             ├─ destination listed for that token (and verified, if the mandate asks)
                                             └─ amount fits every limit  → else reject
```

Amounts of different tokens do not add up, so every limit is per token:

| Limit | Set in | Error |
|---|---|---|
| per payment | the mandate | 16 PerPaymentCapExceeded |
| per epoch | the mandate | 5 CapExceeded |
| per epoch, for one destination | the mandate | 17 DestinationCapExceeded |
| per epoch, for one agent key | the key; never above the mandate's | 18 SessionCapExceeded |
| over the mandate's life | the mandate | 19 TotalCapExceeded |

Terms are fixed for a mandate's life. A mandate takes up to 4 tokens and 16 destinations, and any number of keys. A key belongs to one mandate, and once revoked it cannot be added again.

Contract: [`contracts/allowance/src/lib.rs`](contracts/allowance/src/lib.rs)

| Function | Auth | Purpose |
|---|---|---|
| `__constructor(owner, registry)` | | Sets the owner and the Credential Registry |
| `create_mandate(terms, sessions)` | owner, verified | Returns a mandate id. `terms`: tokens with their limits, destinations with theirs, epoch length, expiry, the Registry level payees must hold (0 none). `sessions`: the first agent keys |
| `revoke_mandate(mandate_id)` | owner | Immediate, for every key |
| `add_session_key(mandate_id, session)` | owner | Another agent key: its limit per token and its expiry |
| `revoke_session_key(session_key)` | owner | Immediate; the mandate's other keys keep working |
| `remaining(mandate_id, token)` | | Left this epoch and in total, and when the epoch resets. 0 if the mandate cannot spend |
| `spendable(session_key, token, destination)` | | The largest payment this key could make to this destination now, under every limit |
| `check_fundable(mandate_id, token)` | | What the Router asks before it pays: mandate live, for this token, owner verified |
| `get_mandate(mandate_id)`, `get_session(session_key)` | | Reads |
| `withdraw(token, to, amount)` | owner | Owner's own funds, not mandate-limited |
| `bump(mandate_id)` | | Keeper hook to extend storage TTL |
| `owner()`, `registry()` | | Reads |

Events: `MandateCreated`, `MandateRevoked`, `SessionKeyAdded`, `SessionKeyRevoked`, `AllowanceConsumed`, `Withdrawn`.

Error codes: 1 NotVerified, 2 UnknownSessionKey, 3 MandateRevoked, 4 MandateExpired, 5 CapExceeded, 6 DestinationNotAllowed, 7 TokenNotAllowed, 8 FunctionNotAllowed, 9 BadArgs, 10 InvalidAmount, 11 InvalidMandate, 12 SessionKeyInUse, 13 UnknownMandate, 14 SessionKeyRevoked, 15 SessionKeyExpired, 16 PerPaymentCapExceeded, 17 DestinationCapExceeded, 18 SessionCapExceeded, 19 TotalCapExceeded, 20 PayeeNotVerified, 21 InvalidSessionKey.

Amounts are integers in the token's base units (7 decimals: 50 USDC = `500000000`).

## Credential Registry

Contract: [`contracts/registry/src/lib.rs`](contracts/registry/src/lib.rs). Off-chain half: [`scripts/credential.js`](scripts/credential.js).

Binding a verified owner to a Stellar wallet:

1. **Bank verification** happens off-chain through Flick's open banking infrastructure.
2. **Wallet binding.** OpenFi builds a [SEP-10](https://github.com/stellar/stellar-protocol/blob/master/ecosystem/sep-0010.md) challenge transaction for the owner's account; the owner's wallet signs it; OpenFi verifies the signature.
3. **Issuance.** OpenFi signs a W3C Verifiable Credential as a VC-JWT (EdDSA, with the issuer's Stellar key). Subject and issuer are `did:pkh:stellar:testnet:G…` identifiers. The credential holds no personal data: only that the bank account was verified and a hash of the signed SEP-10 challenge.
4. **Anchoring.** `record_credential` stores the JWT's SHA-256, the issuer, the verification level, the expiry and the person's nullifier. Anyone holding the JWT can check it against the chain.

`is_verified(subject)` is true only while the subject's current credential is bank-verified, unrevoked and unexpired, and its issuer is still registered. Removing an issuer therefore invalidates everything it issued in one call. A revoked hash can never be anchored again.

**Levels:** 0 none, 1 bank-verified. `meets_level(subject, min_level)` asks for a chosen level; level 0 is always met.

**One wallet per person.** The nullifier is the same value for the same verified person, and belongs to the first wallet recorded with it. Another wallet with the same nullifier is refused, also after the first credential is revoked or expires. The same wallet can renew. The nullifier is an HMAC of the person's bank-verification reference under a secret key, because a plain hash could be reversed by guessing. Moving a person to a new wallet (for example after losing the old one) is not supported yet.

| Function | Auth | Purpose |
|---|---|---|
| `__constructor(admin)` | | |
| `register_issuer(issuer)` / `remove_issuer(issuer)` | admin | Manage who may issue |
| `set_admin(new_admin)` | admin and new admin | Handover |
| `record_credential(issuer, subject, cred_hash, level, expires_at, nullifier)` | issuer | Anchor a credential; replaces the subject's current one |
| `revoke(by, subject, cred_hash)` | the recording issuer or admin | `cred_hash` must match, so a stale revoke cannot hit a newer credential |
| `is_verified(subject)` | | Called by the allowance account |
| `meets_level(subject, min_level)`, `nullifier_owner(nullifier)` | | Reads |
| `get_credential(subject)`, `is_issuer(issuer)`, `is_hash_revoked(hash)`, `admin()` | | Reads |
| `bump(subject)` | | Keeper hook to extend storage TTL |

Events: `IssuerRegistered`, `IssuerRemoved`, `CredentialRecorded`, `CredentialRevoked`, `AdminChanged`.

Registry errors: 1 IssuerNotRegistered, 2 IssuerAlreadyRegistered, 3 InvalidExpiry, 4 UnknownCredential, 5 CredentialMismatch, 6 AlreadyRevoked, 7 HashRevoked, 8 NotAuthorized, 9 InvalidLevel, 10 DuplicateIdentity.

## Settlement Router

Contract: [`contracts/router/src/lib.rs`](contracts/router/src/lib.rs)

When a bank debit clears off-chain, the settlement authority calls `settle(payment_id, destination, mandate_id, amount)`. The router pays from its pre-funded float into the destination (the owner's allowance account), stores the payment ID so the same debit can never settle twice, and emits `Settled{payment_id, token, destination, mandate_id, amount}`, which ties the bank payment to the on-chain transfer.

The router never pays an arbitrary address, not even on the settlement authority's say-so. Before any transfer it checks, on-chain:

1. The destination is a contract running the allowance account code: its Wasm hash equals the hash fixed in the router's constructor. Wallets, asset contracts and look-alike contracts are refused before they are called.
2. The account's `check_fundable` agrees: the mandate exists, is not revoked or expired and is for the router's token, and its owner is still verified in the Credential Registry.

`scripts/settle-server.js` receives the "payment cleared" webhook, checks its HMAC signature, maps it to a settlement (one function, `parseClearedDebit`, knows the payload shape; the charge's `mandate_id` metadata names the mandate it funds) and calls the router. Redelivered webhooks return `already_settled`.

Router errors: 1 DuplicatePayment, 2 InvalidAmount, 3 InvalidPaymentId, 4 NotAMandateAccount, 5 UnknownMandate, 6 MandateRevoked, 7 MandateExpired, 8 NotVerified.

## Run the tests

Requires Rust with the `wasm32v1-none` target and the [Stellar CLI](https://developers.stellar.org/docs/tools/cli).

```sh
stellar contract build   # router tests load the built allowance Wasm
cargo test
```

Registry tests cover: credentials verify until expiry, only registered issuers can record and only with their signature, past expiry rejected, revocation stops verification and burns the hash, a stale revoke cannot hit a newer credential, only the recording issuer or the admin can revoke, removing an issuer invalidates its credentials, issuer management is admin-only, admin handover needs both signatures, events are emitted, levels are enforced, and a person's second wallet is refused (also after revocation, after expiry and through another issuer) while the same wallet can renew.

Allowance tests, in three layers:

- **Unit tests** ([`src/test.rs`](contracts/allowance/src/test.rs)): each limit on its own, epoch resets, several transfers in one authorization, everything a session key must not be able to sign, revocation and expiry of keys and mandates, the Registry checks, invalid terms, owner-only calls, and events.
- **Property tests** ([`tests/properties.rs`](contracts/allowance/tests/properties.rs)): random sequences of payments, revocations and time jumps run against the contract and against a [reference model](contracts/allowance/tests/model/mod.rs) that adds up payments instead of keeping counters. Every decision must match, and every outcome must be reached.
- **Fuzzing** ([`fuzz/`](contracts/allowance/fuzz/fuzz_targets/mandate.rs)): the same model, driven by coverage. `cd contracts/allowance && cargo +nightly fuzz run mandate -- -max_total_time=60` (needs `cargo install cargo-fuzz`).

Router tests run against the real allowance Wasm and cover: settles once per payment ID (duplicate rejected), only the settlement authority can settle, invalid input rejected, refuses a wallet, the token contract, another contract and a look-alike (nothing moves), refuses an unknown, revoked, expired or other-token mandate, and refuses a mandate whose owner is no longer verified.

`cd scripts && npm test` checks wallet binding and credentials offline. All of this runs in [CI](.github/workflows/ci.yml) on every pull request.

## Run the demo on testnet

`allowance-demo.js` and `registry-demo.js` need no `.env`: each creates fresh testnet accounts with Friendbot (keys saved to a gitignored `.*-run.json`), deploys the contracts, and writes the public results to `evidence/<date>/`.

```sh
stellar contract build
cd scripts && npm install
node allowance-demo.js   # every limit of the allowance account
node registry-demo.js    # credential issued, used, revoked
```

`demo.js` is the run in the demo video. It needs an allowance account deployed from this code and funded with the token:

```sh
cp ../.env.example ../.env   # fill in testnet values
set -a; . ../.env; set +a
node demo.js
```

It creates a $50/day mandate for a fresh agent session key, then: $30 accepted, a second $30 rejected on-chain, revoke, $1 rejected on-chain. It prints an explorer link for each transaction.

Rejected transfers are submitted on purpose. Simulation would catch them locally, but the point is a failed transaction on the public ledger, so the script reuses the footprint of the last accepted transfer and submits anyway.

## License

Apache-2.0
