// Allowance account, every limit on testnet: two tokens, two agent keys, two
// payees. Each rule is shown by a payment it allows and one it refuses, and
// each refusal is a failed transaction on the public ledger.
//
//   node allowance-demo.js
//
// Self-contained: fresh keys, nothing from .env (see run.js). The tokens are
// native XLM and TUSD, a test asset this run issues.
import { Asset, Keypair, Operation } from '@stellar/stellar-sdk';
import {
  addr, agentTransfer, bytes, contractKeys, contractUrl, forceInvoke, i128, invoke, mandateArgs,
  persistentKey, read, sendClassic, sessionTerms, simpleMandate, simulatedError, str, submitOp, u64, units, variant,
} from './lib.js';
import { DAY, XLM, credentialArgs, credentialFor, demoNullifier, deployRegistry, now, startRun } from './run.js';

const run = await startRun('allowance', ['admin', 'issuer', 'owner', 'unverified', 'payee', 'supplier']);
const { admin, issuer, owner, unverified, payee, supplier, step, record } = run;
const agent = Keypair.random();
const helper = Keypair.random();
const G = (k) => k.publicKey();

step('1. Registry, with the owner verified');
const { id: REGISTRY, wasmHash: registryWasm } = await deployRegistry(run);
await record('record_credential', await invoke(REGISTRY, 'record_credential', credentialArgs(issuer, G(owner), credentialFor(issuer, owner), demoNullifier()), issuer));

step('2. An owner nobody verified cannot create a mandate');
const other = await run.deploy('allowance', [addr(G(unverified)), addr(REGISTRY)]);
await record(
  'create_mandate, unverified owner',
  await forceInvoke(
    other.id, 'create_mandate',
    simpleMandate({ token: XLM, payee: G(payee), key: agent, perDay: 50, expiresAt: now() + DAY }),
    unverified,
    { extraKeys: [
      ...contractKeys(other.id, other.wasmHash), ...contractKeys(REGISTRY, registryWasm),
      persistentKey(REGISTRY, variant('Credential', addr(G(unverified)))),
    ] },
  ),
  { rejectedWith: 'NotVerified' },
);

step('3. Allowance account holding two tokens');
const { id: ACCOUNT, wasmHash } = await run.deploy('allowance', [addr(G(owner)), addr(REGISTRY)]);
console.log(`  allowance account ${contractUrl(ACCOUNT)}`);
const asset = new Asset('TUSD', G(admin));
const TUSD = (await submitOp(Operation.createStellarAssetContract({ asset }), admin, 'TUSD contract')).returnValue;
await sendClassic(Operation.changeTrust({ asset }), payee);
await record('fund with 100 TUSD', await invoke(TUSD, 'mint', [addr(ACCOUNT), i128(units(100))], admin));
await record('fund with 100 XLM', await invoke(XLM, 'transfer', [addr(G(owner)), addr(ACCOUNT), i128(units(100))], owner));

step('4. One mandate: two tokens, two agent keys, a limit per payee');
const expiresAt = now() + 30 * DAY;
const { returnValue: id } = await record(
  'create_mandate',
  await invoke(ACCOUNT, 'create_mandate', mandateArgs(
    {
      tokens: [
        { token: XLM, perPayment: 30, perEpoch: 50, total: 500 },
        { token: TUSD, perPayment: 20, perEpoch: 20, total: 200 },
      ],
      destinations: [
        { destination: G(payee), token: XLM, perEpoch: 45 },
        { destination: G(payee), token: TUSD, perEpoch: 20 },
        { destination: G(supplier), token: XLM, perEpoch: 5 },
      ],
      expiresAt,
    },
    [
      { key: agent, limits: [{ token: XLM, perEpoch: 50 }, { token: TUSD, perEpoch: 20 }], expiresAt },
      { key: helper, limits: [{ token: XLM, perEpoch: 10 }], expiresAt },
    ],
  ), owner),
);
console.log('  XLM: 30 a payment, 50 a day; payee 45 a day, supplier 5 a day; helper key 10 a day');
console.log('  TUSD: 20 a day, payee only, first key only');

const pay = (amount, to, { key = agent, token = XLM, mandateId = id } = {}) =>
  agentTransfer({ token, account: ACCOUNT, to: G(to), amount: units(amount), session: key, relayer: admin, mandateId });
const refused = (rejectedWith) => ({ rejectedWith });

// A second mandate that expires while the steps below run.
const brief = Keypair.random();
const briefEnds = now() + 60;
const { returnValue: briefId } = await record(
  'create_mandate, second mandate, expires in 60 s',
  await invoke(ACCOUNT, 'create_mandate', simpleMandate({ token: XLM, payee: G(payee), key: brief, perDay: 5, expiresAt: briefEnds }), owner),
);
await record('second mandate pays 1 XLM before it expires', await pay(1, payee, { key: brief, mandateId: briefId }));

step('5. Payments within the limits, and just over each of them');
await record('agent pays payee 30 XLM', await pay(30, payee));
await record('31 XLM in one payment (limit 30)', await pay(31, payee), refused('PerPaymentCapExceeded'));
await record('agent pays supplier 5 XLM', await pay(5, supplier));
await record('supplier again, 1 XLM (its limit is 5 a day)', await pay(1, supplier), refused('DestinationCapExceeded'));
await record('helper key pays payee 10 XLM', await pay(10, payee, { key: helper }));
await record('helper key again, 1 XLM (its limit is 10 a day)', await pay(1, payee, { key: helper }), refused('SessionCapExceeded'));
await record('agent pays payee 6 XLM (45 of 50 used today)', await pay(6, payee), refused('CapExceeded'));
await record('agent pays payee 20 TUSD, counted separately', await pay(20, payee, { token: TUSD }));
await record('a payee that is not on the mandate', await pay(1, issuer), refused('DestinationNotAllowed'));
const r = await read(ACCOUNT, 'remaining', [u64(id), addr(XLM)], admin);
console.log(`  remaining today: ${Number(r.epoch) / 1e7} XLM`);

step('6. The mandate that has expired');
await new Promise((res) => setTimeout(res, Math.max(0, briefEnds + 8 - now()) * 1000));
await record('second mandate, 1 XLM after it expired', await pay(1, payee, { key: brief, mandateId: briefId }), refused('MandateExpired'));

step('7. The Settlement Router pays into the mandate');
const router = await run.deploy('router', [addr(G(admin)), addr(XLM), bytes(wasmHash)]);
await record('fund the router with 50 XLM', await invoke(XLM, 'transfer', [addr(G(owner)), addr(router.id), i128(units(50))], owner));
const settle = (payment) => [str(payment), addr(ACCOUNT), u64(id), i128(units(20))];
await record('settle 20 XLM', await invoke(router.id, 'settle', settle('demo-payment-1'), admin));

step('8. Revoke one key, then the mandate');
await record('revoke_session_key (helper)', await invoke(ACCOUNT, 'revoke_session_key', [bytes(helper.rawPublicKey())], owner));
await record('helper key, 1 XLM', await pay(1, payee, { key: helper }), refused('SessionKeyRevoked'));
await record('agent key still works: 5 XLM', await pay(5, payee));
await record('revoke_mandate', await invoke(ACCOUNT, 'revoke_mandate', [u64(id)], owner));
await record('agent key, 1 XLM', await pay(1, payee), refused('MandateRevoked'));

step('9. Checked in simulation');
const settleRevoked = await simulatedError(router.id, 'settle', settle('demo-payment-2'), admin);
console.log(`  router settles into the revoked mandate: ${settleRevoked} MandateRevoked`);
const addKey = await simulatedError(ACCOUNT, 'add_session_key', [u64(id), sessionTerms({ key: Keypair.random(), limits: [{ token: XLM, perEpoch: 1 }], expiresAt })], owner);
console.log(`  owner adds a key to the revoked mandate: ${addKey} MandateRevoked`);

await run.finish({
  registry: REGISTRY,
  allowance_account: ACCOUNT,
  router: router.id,
  tokens: { XLM, TUSD },
  session_keys: { agent: G(agent), helper: G(helper), brief: G(brief) },
  mandate_ids: { main: Number(id), brief: Number(briefId) },
  simulated: { settle_into_revoked_mandate: settleRevoked, add_key_to_revoked_mandate: addKey },
});
