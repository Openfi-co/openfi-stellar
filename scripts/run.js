// Shared by the self-contained testnet runs (registry-demo.js,
// allowance-demo.js): fresh Friendbot accounts, one row per transaction, and
// public evidence files. No .env needed.
import { randomBytes } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';
import { Asset, Keypair } from '@stellar/stellar-sdk';
import { PASSPHRASE, addr, bytes, contractError, deploy, friendbot, invoke, txUrl, u32, u64, uploadWasm } from './lib.js';
import { LEVELS, buildChallenge, issueCredential, nullifierFor, signChallenge, verifyChallenge, verifyCredential } from './credential.js';

const ROOT = new URL('../', import.meta.url);
export const DAY = 86_400;
export const XLM = Asset.native().contractId(PASSPHRASE);
export const now = () => Math.floor(Date.now() / 1000);

/**
 * Start a run called `name` with one funded account per entry of `accounts`.
 * Keys go to .<name>-run.json (gitignored), results to evidence/<date>/. Set
 * RUN_DIR to put both somewhere else, for a trial run.
 */
export async function startRun(name, accounts) {
  const trial = process.env.RUN_DIR && pathToFileURL(`${process.env.RUN_DIR}/`);
  const evidence = trial || new URL(`evidence/${new Date().toISOString().slice(0, 10)}/`, ROOT);
  mkdirSync(evidence, { recursive: true });
  const keys = Object.fromEntries(accounts.map((a) => [a, Keypair.random()]));
  const secrets = Object.fromEntries(accounts.map((a) => [a, keys[a].secret()]));
  writeFileSync(new URL(`.${name}-run.json`, trial || ROOT), JSON.stringify(secrets, null, 2), { mode: 0o600 });
  console.log('Fresh testnet accounts (Friendbot)');
  await Promise.all(accounts.map((a) => friendbot(keys[a].publicKey())));
  for (const a of accounts) console.log(`  ${a.padEnd(10)} ${keys[a].publicKey()}`);

  const rows = [];
  const txs = [];
  /** Note a transaction. With `rejectedWith`, it must have failed with that contract error. */
  const record = async (label, r, { rejectedWith, errors } = {}) => {
    txs.push(r.hash);
    const err = r.ok ? null : await contractError(r.hash, errors);
    const status = r.ok ? 'SUCCESS' : `FAILED (rejected on-chain)${err ? `: ${err}` : ''}`;
    rows.push({ step: label, status, tx: r.hash });
    console.log(`  ${label}\n    ${status}\n    ${txUrl(r.hash)}`);
    if (rejectedWith ? !err?.endsWith(` ${rejectedWith}`) : !r.ok) {
      throw new Error(`${label}: expected ${rejectedWith ?? 'success'}`);
    }
    return r;
  };

  return {
    ...keys,
    step: (title) => console.log(`\n${title}`),
    record,
    /** Upload and create `contract`, deployed by `admin`. */
    async deploy(contract, args) {
      const w = await uploadWasm(readFileSync(new URL(`target/wasm32v1-none/release/${contract}.wasm`, ROOT)), keys.admin);
      const c = await deploy(w.wasmHash, args, keys.admin);
      txs.push(w.hash, c.hash);
      return { id: c.contractId, wasmHash: w.wasmHash };
    },
    /** Write the evidence: `details` (public data only) and the Horizon record of every transaction. */
    async finish(details) {
      console.log('\nSummary');
      console.table(rows.map((r) => ({ ...r, tx: r.tx.slice(0, 12) })));
      const pub = Object.fromEntries(accounts.map((a) => [a, keys[a].publicKey()]));
      writeFileSync(
        new URL(`${name}-run.json`, evidence),
        JSON.stringify({ network: 'testnet', accounts: pub, ...details, steps: rows }, null, 2) + '\n',
      );
      await Promise.all(txs.map(async (h) => {
        for (let attempt = 1; ; attempt++) {
          const res = await fetch(`https://horizon-testnet.stellar.org/transactions/${h}`);
          if (res.ok) return writeFileSync(new URL(`${h}.json`, evidence), JSON.stringify(await res.json(), null, 2) + '\n');
          if (attempt >= 5) throw new Error(`Horizon has no record of ${h}`);
          await new Promise((r) => setTimeout(r, 2000));
        }
      }));
      console.log(`\nEvidence written to ${evidence.pathname}`);
    },
  };
}

/** Arguments of the Registry's `record_credential` for a bank-verified wallet. */
export const credentialArgs = (issuer, walletG, { credHash, expiresAt }, nullifier) => [
  addr(issuer.publicKey()), addr(walletG), bytes(credHash), u32(LEVELS.bank_verified), u64(expiresAt), bytes(nullifier),
];

/** Bind `wallet` with SEP-10 and issue its credential. Nothing goes on-chain yet. */
export function credentialFor(issuer, wallet) {
  // In production the owner's wallet app signs the challenge.
  const binding = verifyChallenge(signChallenge(buildChallenge(issuer, wallet.publicKey()), wallet), issuer.publicKey());
  const expiresAt = now() + 365 * DAY;
  const vc = issueCredential({ issuer, subjectG: binding.subjectG, bindingHash: binding.bindingHash, expiresAt });
  verifyCredential(vc.jwt);
  return { ...vc, expiresAt };
}

/** Stands in for the stable customer reference that bank verification returns. */
export const demoNullifier = () => nullifierFor(`demo-person-${randomBytes(8).toString('hex')}`, randomBytes(32));

/** Deploy a Registry with `issuer` registered. */
export async function deployRegistry(run) {
  const registry = await run.deploy('registry', [addr(run.admin.publicKey())]);
  await run.record('register_issuer', await invoke(registry.id, 'register_issuer', [addr(run.issuer.publicKey())], run.admin));
  return registry;
}
