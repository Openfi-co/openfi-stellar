// Credential Registry, end to end on testnet:
//
//   bind wallet (SEP-10) -> issue VC-JWT -> anchor its hash on-chain ->
//   mandate spends -> credential revoked -> the same mandate is refused ->
//   the same person cannot register a second wallet.
//
//   node registry-demo.js
//
// Every key is freshly generated for the run and funded by Friendbot; the
// token is native XLM through its Stellar Asset Contract, so the run needs
// nothing from .env. Keys are saved to .registry-run.json (gitignored);
// public results go to evidence/<date>/.
import { randomBytes } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { Asset, Keypair, nativeToScVal, xdr } from '@stellar/stellar-sdk';
import {
  PASSPHRASE, REGISTRY_ERRORS, addr, agentTransfer, bytes, contractError, contractUrl, deploy,
  forceInvoke, friendbot, i128, invoke, persistentKey, read, txUrl, u64, units, uploadWasm,
} from './lib.js';
import {
  LEVELS, buildChallenge, issueCredential, nullifierFor, signChallenge, verifyChallenge, verifyCredential,
} from './credential.js';

const ROOT = new URL('../', import.meta.url);
const wasm = (name) => readFileSync(new URL(`target/wasm32v1-none/release/${name}.wasm`, ROOT));
const DAY = 86_400;
const now = () => Math.floor(Date.now() / 1000);
const u32 = (n) => nativeToScVal(n, { type: 'u32' });

const rows = [];
const txs = [];
const step = (title) => console.log(`\n${title}`);
const record = async (label, r, errNames) => {
  txs.push(r.hash);
  const err = r.ok ? null : await contractError(r.hash, errNames);
  const status = r.ok ? 'SUCCESS' : `FAILED (rejected on-chain)${err ? `: ${err}` : ''}`;
  rows.push({ step: label, status, tx: r.hash });
  console.log(`  ${status}\n  ${txUrl(r.hash)}`);
  return r;
};
/** Run a call in simulation only and report the contract error it hits. */
const simulatedError = async (fn) => {
  try {
    await fn();
    return 'accepted (unexpected)';
  } catch (e) {
    const m = /Error\(Contract, #(\d+)\)/.exec(String(e.message));
    return m ? `Error(Contract, #${m[1]})` : String(e.message).slice(0, 120);
  }
};

// ---- 0. Fresh testnet keys
const keys = {
  admin: Keypair.random(), // deploys, administers the Registry, pays fees
  issuer: Keypair.random(), // OpenFi credential issuer
  owner: Keypair.random(), // the bank-verified account owner
  payee: Keypair.random(), // the vendor the agent may pay
};
const agent = Keypair.random(); // the agent's session key; never needs an account
writeFileSync(
  new URL('.registry-run.json', ROOT),
  JSON.stringify(Object.fromEntries(Object.entries({ ...keys, agent }).map(([k, v]) => [k, v.secret()])), null, 2),
  { mode: 0o600 },
);
step('0. Fresh testnet accounts (Friendbot)');
for (const [name, k] of Object.entries(keys)) {
  await friendbot(k.publicKey());
  console.log(`  ${name.padEnd(6)} ${k.publicKey()}`);
}
const { admin, issuer, owner, payee } = keys;
const XLM = Asset.native().contractId(PASSPHRASE);

// ---- 1. Registry
step('1. Deploy the Credential Registry and register the OpenFi issuer');
const regWasm = await uploadWasm(wasm('registry'), admin);
const reg = await deploy(regWasm.wasmHash, [addr(admin.publicKey())], admin);
const REGISTRY = reg.contractId;
txs.push(regWasm.hash, reg.hash);
console.log(`  registry ${contractUrl(REGISTRY)}`);
await record('register_issuer', await invoke(REGISTRY, 'register_issuer', [addr(issuer.publicKey())], admin));

// ---- 2. Wallet binding, off-chain
step('2. Wallet binding (SEP-10 challenge, off-chain)');
const challenge = buildChallenge(issuer, owner.publicKey());
const signed = signChallenge(challenge, owner); // in production: the owner's wallet signs
const binding = verifyChallenge(signed, issuer.publicKey());
console.log(`  owner signed the issuer's challenge; bound wallet ${binding.subjectG}`);

// ---- 3. Issue and anchor
step('3. Issue a W3C Verifiable Credential (VC-JWT) and anchor its hash');
const expiresAt = now() + 365 * DAY;
const vc = issueCredential({ issuer, subjectG: binding.subjectG, bindingHash: binding.bindingHash, expiresAt });
verifyCredential(vc.jwt);
// Stands in for the stable customer reference that bank verification returns.
const nullifier = nullifierFor(`demo-person-${randomBytes(8).toString('hex')}`, randomBytes(32));
/** Arguments of `record_credential` for a bank-verified wallet. */
const credentialArgs = (wallet, credHash, person) => [
  addr(issuer.publicKey()), addr(wallet), bytes(credHash), u32(LEVELS.bank_verified), u64(expiresAt), bytes(person),
];
console.log(`  credential ${vc.payload.jti}, sha256 ${vc.credHash.toString('hex')}`);
await record(
  'record_credential',
  await invoke(REGISTRY, 'record_credential', credentialArgs(owner.publicKey(), vc.credHash, nullifier), issuer),
);
const onchain = await read(REGISTRY, 'get_credential', [addr(owner.publicKey())], admin);
if (Buffer.from(onchain.cred_hash).compare(vc.credHash) !== 0) throw new Error('anchored hash does not match the credential');
console.log(`  is_verified(owner) = ${await read(REGISTRY, 'is_verified', [addr(owner.publicKey())], admin)}; anchored hash matches the VC`);

// ---- 4. Allowance account and mandate
step('4. Owner deploys an allowance account wired to the Registry and creates a mandate');
const accWasm = await uploadWasm(wasm('allowance'), admin);
const acc = await deploy(accWasm.wasmHash, [addr(owner.publicKey()), addr(REGISTRY)], admin);
const ACCOUNT = acc.contractId;
txs.push(accWasm.hash, acc.hash);
console.log(`  allowance account ${contractUrl(ACCOUNT)}`);
await record('fund account (100 XLM)', await invoke(XLM, 'transfer', [addr(owner.publicKey()), addr(ACCOUNT), i128(units(100))], owner));
const created = await record(
  'create_mandate (20 XLM/day, 30 days)',
  await invoke(ACCOUNT, 'create_mandate', [
    bytes(agent.rawPublicKey()), addr(XLM), i128(units(20)), u64(DAY), u64(now() + 30 * DAY),
    xdr.ScVal.scvVec([addr(payee.publicKey())]),
  ], owner),
);
const mandateId = created.returnValue;

const pay = (amount) =>
  agentTransfer({ token: XLM, account: ACCOUNT, to: payee.publicKey(), amount: units(amount), session: agent, relayer: admin });

step('5. Agent pays 5 XLM under the mandate');
await record('agent transfer, credential valid', await pay(5));
console.log(`  remaining today: ${Number(await read(ACCOUNT, 'remaining', [u64(mandateId)], admin)) / 1e7} XLM`);

// ---- 6. Revoke
step('6. Issuer revokes the credential');
await record('revoke', await invoke(REGISTRY, 'revoke', [addr(issuer.publicKey()), addr(owner.publicKey()), bytes(vc.credHash)], issuer));
console.log(`  is_verified(owner) = ${await read(REGISTRY, 'is_verified', [addr(owner.publicKey())], admin)}`);
console.log(`  remaining today: ${Number(await read(ACCOUNT, 'remaining', [u64(mandateId)], admin)) / 1e7} XLM`);

step('7. Agent tries 5 XLM again, same mandate and key');
await record('agent transfer, credential revoked', await pay(5));

// ---- 8. One wallet per person
step('8. The same person tries to register a second wallet');
const second = Keypair.random();
const secondBinding = verifyChallenge(signChallenge(buildChallenge(issuer, second.publicKey()), second), issuer.publicKey());
const vc2 = issueCredential({ issuer, subjectG: secondBinding.subjectG, bindingHash: secondBinding.bindingHash, expiresAt });
await record(
  'record_credential, second wallet, same person',
  await forceInvoke(REGISTRY, 'record_credential', credentialArgs(second.publicKey(), vc2.credHash, nullifier), issuer, {
    passingArgs: credentialArgs(second.publicKey(), vc2.credHash, randomBytes(32)),
    extraKeys: [persistentKey(REGISTRY, xdr.ScVal.scvVec([xdr.ScVal.scvSymbol('Nullifier'), bytes(nullifier)]))],
  }),
  REGISTRY_ERRORS,
);
console.log(`  is_verified(second wallet) = ${await read(REGISTRY, 'is_verified', [addr(second.publicKey())], admin)}`);

step('9. Other paths, checked in simulation');
const newMandate = await simulatedError(() =>
  read(ACCOUNT, 'create_mandate', [
    bytes(Keypair.random().rawPublicKey()), addr(XLM), i128(units(20)), u64(DAY), u64(now() + DAY),
    xdr.ScVal.scvVec([addr(payee.publicKey())]),
  ], owner),
);
console.log(`  owner creates a new mandate: ${newMandate} NotVerified`);
const reuse = await simulatedError(() =>
  read(REGISTRY, 'record_credential', credentialArgs(owner.publicKey(), vc.credHash, nullifier), issuer),
);
console.log(`  issuer re-anchors the revoked hash: ${reuse} ${REGISTRY_ERRORS[/#(\d+)/.exec(reuse)?.[1]] ?? ''}`);

console.log('\nSummary');
console.table(rows.map((r) => ({ ...r, tx: r.tx.slice(0, 12) })));

// ---- evidence (public data only)
const date = new Date().toISOString().slice(0, 10);
const dir = new URL(`evidence/${date}/`, ROOT);
mkdirSync(dir, { recursive: true });
writeFileSync(
  new URL('registry-run.json', dir),
  JSON.stringify({
    network: 'testnet',
    registry: REGISTRY,
    allowance_account: ACCOUNT,
    token: XLM,
    accounts: Object.fromEntries(Object.entries(keys).map(([k, v]) => [k, v.publicKey()])),
    second_wallet: second.publicKey(),
    agent_session_key: agent.publicKey(),
    mandate_id: Number(mandateId),
    credential: { jti: vc.payload.jti, sha256: vc.credHash.toString('hex'), level: 'bank_verified', nullifier: nullifier.toString('hex'), expires_at: expiresAt, vc_jwt: vc.jwt },
    steps: rows,
    simulated: { create_mandate_after_revoke: newMandate, reanchor_revoked_hash: reuse },
  }, null, 2) + '\n',
);
for (const h of txs) {
  const res = await fetch(`https://horizon-testnet.stellar.org/transactions/${h}`);
  if (res.ok) writeFileSync(new URL(`${h}.json`, dir), JSON.stringify(await res.json(), null, 2) + '\n');
}
console.log(`\nEvidence written to evidence/${date}/`);
