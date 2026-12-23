// Credential Registry, end to end on testnet:
//
//   bind wallet (SEP-10) -> issue VC-JWT -> anchor its hash on-chain ->
//   mandate spends -> credential revoked -> the same mandate is refused ->
//   the same person cannot register a second wallet.
//
//   node registry-demo.js
//
// Self-contained: fresh keys, native XLM, nothing from .env (see run.js).
import { randomBytes } from 'node:crypto';
import { Keypair } from '@stellar/stellar-sdk';
import {
  REGISTRY_ERRORS, addr, agentTransfer, bytes, contractUrl, forceInvoke, i128, invoke, persistentKey, read,
  simpleMandate, simulatedError, u64, units, variant,
} from './lib.js';
import { DAY, XLM, credentialArgs, credentialFor, demoNullifier, deployRegistry, now, startRun } from './run.js';

const run = await startRun('registry', ['admin', 'issuer', 'owner', 'payee']);
const { admin, issuer, owner, payee, step, record } = run;
const agent = Keypair.random(); // the agent's session key; never needs an account
const ownerArg = addr(owner.publicKey());

step('1. Deploy the Credential Registry and register the OpenFi issuer');
const { id: REGISTRY } = await deployRegistry(run);
console.log(`  registry ${contractUrl(REGISTRY)}`);
const verified = (g) => read(REGISTRY, 'is_verified', [addr(g)], admin);

step('2. Bind the wallet (SEP-10), issue a Verifiable Credential (VC-JWT) and anchor its hash');
const vc = credentialFor(issuer, owner);
const nullifier = demoNullifier();
const vcArgs = credentialArgs(issuer, owner.publicKey(), vc, nullifier);
console.log(`  credential ${vc.payload.jti}, sha256 ${vc.credHash.toString('hex')}`);
await record('record_credential', await invoke(REGISTRY, 'record_credential', vcArgs, issuer));
const onchain = await read(REGISTRY, 'get_credential', [ownerArg], admin);
if (vc.credHash.compare(Buffer.from(onchain.cred_hash)) !== 0) throw new Error('anchored hash does not match the credential');
console.log(`  is_verified(owner) = ${await verified(owner.publicKey())}; anchored hash matches the VC`);

step('3. Owner deploys an allowance account wired to the Registry and creates a mandate');
const { id: ACCOUNT } = await run.deploy('allowance', [ownerArg, addr(REGISTRY)]);
console.log(`  allowance account ${contractUrl(ACCOUNT)}`);
await record('fund account (100 XLM)', await invoke(XLM, 'transfer', [ownerArg, addr(ACCOUNT), i128(units(100))], owner));
const mandate = () =>
  simpleMandate({ token: XLM, payee: payee.publicKey(), key: agent, perDay: 20, expiresAt: now() + 30 * DAY });
const { returnValue: mandateId } = await record(
  'create_mandate (20 XLM/day, 30 days)',
  await invoke(ACCOUNT, 'create_mandate', mandate(), owner),
);
const left = async () => Number((await read(ACCOUNT, 'remaining', [u64(mandateId), addr(XLM)], admin)).epoch) / 1e7;
const pay = (amount) =>
  agentTransfer({ token: XLM, account: ACCOUNT, to: payee.publicKey(), amount: units(amount), session: agent, relayer: admin });

step('4. Agent pays 5 XLM under the mandate');
await record('agent transfer, credential valid', await pay(5));
console.log(`  remaining today: ${await left()} XLM`);

step('5. Issuer revokes the credential');
await record('revoke', await invoke(REGISTRY, 'revoke', [addr(issuer.publicKey()), ownerArg, bytes(vc.credHash)], issuer));
console.log(`  is_verified(owner) = ${await verified(owner.publicKey())}; remaining today: ${await left()} XLM`);

step('6. Agent tries 5 XLM again, same mandate and key');
await record('agent transfer, credential revoked', await pay(5), { rejectedWith: 'NotVerified' });

step('7. The same person tries to register a second wallet');
const second = Keypair.random();
const vc2 = credentialFor(issuer, second);
await record(
  'record_credential, second wallet, same person',
  await forceInvoke(REGISTRY, 'record_credential', credentialArgs(issuer, second.publicKey(), vc2, nullifier), issuer, {
    passingArgs: credentialArgs(issuer, second.publicKey(), vc2, randomBytes(32)),
    extraKeys: [persistentKey(REGISTRY, variant('Nullifier', bytes(nullifier)))],
  }),
  { rejectedWith: 'DuplicateIdentity', errors: REGISTRY_ERRORS },
);
console.log(`  is_verified(second wallet) = ${await verified(second.publicKey())}`);

step('8. Other paths, checked in simulation');
const newMandate = await simulatedError(ACCOUNT, 'create_mandate', mandate(), owner);
console.log(`  owner creates a new mandate: ${newMandate} NotVerified`);
const reuse = await simulatedError(REGISTRY, 'record_credential', vcArgs, issuer);
console.log(`  issuer re-anchors the revoked hash: ${reuse} HashRevoked`);

await run.finish({
  registry: REGISTRY,
  allowance_account: ACCOUNT,
  token: XLM,
  second_wallet: second.publicKey(),
  agent_session_key: agent.publicKey(),
  mandate_id: Number(mandateId),
  credential: {
    jti: vc.payload.jti, sha256: vc.credHash.toString('hex'), level: 'bank_verified',
    nullifier: nullifier.toString('hex'), expires_at: vc.expiresAt, vc_jwt: vc.jwt,
  },
  simulated: { create_mandate_after_revoke: newMandate, reanchor_revoked_hash: reuse },
});
