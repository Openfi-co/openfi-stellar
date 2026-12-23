// Shared helpers for the OpenFi Stellar demo scripts.
import { randomBytes } from 'node:crypto';
import {
  Address,
  BASE_FEE,
  Contract,
  Keypair,
  Networks,
  Operation,
  SorobanDataBuilder,
  TransactionBuilder,
  hash,
  nativeToScVal,
  rpc,
  scValToNative,
  xdr,
} from '@stellar/stellar-sdk';

export const RPC_URL = process.env.STELLAR_RPC_URL ?? 'https://soroban-testnet.stellar.org';
export const PASSPHRASE = process.env.STELLAR_NETWORK_PASSPHRASE ?? Networks.TESTNET;
export const EXPLORER = process.env.STELLAR_EXPLORER ?? 'https://stellar.expert/explorer/testnet';
const t0 = Date.now();
export const dbg = (m) => process.env.DEBUG && console.error(`  [${((Date.now() - t0) / 1000).toFixed(1)}s] ${m}`);

// Testnet RPC occasionally leaves a request hanging. Time out and retry;
// resending the same signed transaction is safe (it comes back DUPLICATE).
const rawServer = new rpc.Server(RPC_URL, { timeout: 15_000 });
export const server = new Proxy(rawServer, {
  get(target, prop) {
    const v = target[prop];
    if (typeof v !== 'function') return v;
    return async (...args) => {
      for (let attempt = 1; ; attempt++) {
        try {
          return await Promise.race([
            v.apply(target, args),
            new Promise((_, rej) => setTimeout(() => rej(new Error('timeout (client)')), 20_000)),
          ]);
        } catch (e) {
          const transient = /timeout|ECONNRESET|socket hang up|ETIMEDOUT|503|502|Account not found/i.test(String(e?.message ?? e));
          if (!transient || attempt >= 4) throw e;
          dbg(`rpc ${String(prop)} retry ${attempt}: ${e.message ?? e}`);
        }
      }
    };
  },
});

export const txUrl = (h) => `${EXPLORER}/tx/${h}`;
export const contractUrl = (id) => `${EXPLORER}/contract/${id}`;

/** 7-decimal token units. usdc(50) === 500_000_000n */
export const units = (n) => BigInt(Math.round(n * 1e7));

export const addr = (a) => new Address(a).toScVal();
export const i128 = (n) => nativeToScVal(BigInt(n), { type: 'i128' });
export const u32 = (n) => nativeToScVal(n, { type: 'u32' });
export const u64 = (n) => nativeToScVal(BigInt(n), { type: 'u64' });
export const bytes = (b) => xdr.ScVal.scvBytes(Buffer.from(b));

const vec = (items) => xdr.ScVal.scvVec(items);
/** A contract enum value such as `DataKey::Mandate(7)`. */
export const variant = (name, ...args) => vec([xdr.ScVal.scvSymbol(name), ...args]);
export const str = (s) => nativeToScVal(s, { type: 'string' });
/** A contract struct: a map with its field names, sorted, as keys. */
const struct = (fields) =>
  xdr.ScVal.scvMap(
    Object.keys(fields).sort().map((k) => new xdr.ScMapEntry({ key: xdr.ScVal.scvSymbol(k), val: fields[k] })),
  );

/**
 * The allowance contract's `Terms`. Amounts are in whole tokens.
 * tokens: [{ token, perPayment, perEpoch, total }]
 * destinations: [{ destination, token, perEpoch }]
 */
export const terms = ({ tokens, destinations, epochSecs = 86_400, expiresAt, payeeLevel = 0 }) =>
  struct({
    tokens: vec(tokens.map((t) => struct({
      token: addr(t.token), per_payment: i128(units(t.perPayment)), per_epoch: i128(units(t.perEpoch)), total: i128(units(t.total)),
    }))),
    destinations: vec(destinations.map((d) => struct({
      destination: addr(d.destination), token: addr(d.token), per_epoch: i128(units(d.perEpoch)),
    }))),
    epoch_secs: u64(epochSecs),
    expires_at: u64(expiresAt),
    payee_level: u32(payeeLevel),
  });

/** The allowance contract's `SessionTerms`. `key` is the agent's Keypair; limits: [{ token, perEpoch }] */
export const sessionTerms = ({ key, limits, expiresAt }) =>
  struct({
    session_key: bytes(key.rawPublicKey()),
    limits: vec(limits.map((l) => struct({ token: addr(l.token), per_epoch: i128(units(l.perEpoch)) }))),
    expires_at: u64(expiresAt),
  });

/** Arguments of `create_mandate`. */
export const mandateArgs = (t, sessions) => [terms(t), vec(sessions.map(sessionTerms))];

/** The simplest mandate: one agent key, one token, one payee, one daily cap. */
export const simpleMandate = ({ token, payee, key, perDay, expiresAt, days = 30 }) =>
  mandateArgs(
    {
      tokens: [{ token, perPayment: perDay, perEpoch: perDay, total: perDay * days }],
      destinations: [{ destination: payee, token, perEpoch: perDay }],
      expiresAt,
    },
    [{ key, limits: [{ token, perEpoch: perDay }], expiresAt }],
  );

async function waitFor(hashHex) {
  dbg(`waiting for ${hashHex.slice(0, 8)}`);
  for (let i = 0; i < 60; i++) {
    const r = await server.getTransaction(hashHex);
    if (r.status !== rpc.Api.GetTransactionStatus.NOT_FOUND) return r;
    await new Promise((res) => setTimeout(res, 1000));
  }
  throw new Error(`timed out waiting for ${hashHex}`);
}

async function send(tx, signer) {
  tx.sign(signer);
  let sent = await server.sendTransaction(tx);
  for (let i = 0; sent.status === 'TRY_AGAIN_LATER' && i < 10; i++) {
    await new Promise((res) => setTimeout(res, 2000));
    sent = await server.sendTransaction(tx);
  }
  dbg(`send ${sent.status} ${sent.hash}`);
  if (sent.status === 'DUPLICATE') dbg('duplicate send (already in flight)');
  if (sent.status === 'ERROR') {
    throw new Error(`send failed: ${sent.errorResult?.result().switch().name ?? 'unknown'}`);
  }
  const res = await waitFor(sent.hash);
  return {
    hash: sent.hash,
    ok: res.status === rpc.Api.GetTransactionStatus.SUCCESS,
    returnValue: res.returnValue ? scValToNative(res.returnValue) : undefined,
  };
}

/** Rebuild from scratch if a transaction expired before it was sent. */
async function rebuildIfLate(fn) {
  for (let attempt = 1; ; attempt++) {
    try {
      return await fn();
    } catch (e) {
      if (!/txTooLate/.test(String(e?.message)) || attempt >= 3) throw e;
      dbg('transaction expired before send; rebuilding');
    }
  }
}

/** Standard invoke: simulate, assemble, sign with `source`, submit. */
export const invoke = (contractId, method, args, source) =>
  submitOp(new Contract(contractId).call(method, ...args), source, method);

/** Simulate, assemble, sign with `source` and submit any Soroban operation. */
export const submitOp = (...a) => rebuildIfLate(() => submitOpOnce(...a));
async function submitOpOnce(op, source, label = 'op') {
  const account = await server.getAccount(source.publicKey());
  const tx = new TransactionBuilder(account, { fee: BASE_FEE, networkPassphrase: PASSPHRASE })
    .addOperation(op)
    .setTimeout(60)
    .build();
  dbg(`${label}: preparing`);
  const prepared = await server.prepareTransaction(tx);
  dbg(`${label}: submitting`);
  const r = await send(prepared, source);
  if (!r.ok) throw new Error(`${label} failed on-chain: ${txUrl(r.hash)}`);
  return r;
}

/** Submit a classic (non-contract) operation. */
export const sendClassic = (op, source) => rebuildIfLate(async () => {
  const tx = new TransactionBuilder(await server.getAccount(source.publicKey()), { fee: BASE_FEE, networkPassphrase: PASSPHRASE })
    .addOperation(op)
    .setTimeout(60)
    .build();
  const r = await send(tx, source);
  if (!r.ok) throw new Error(`operation failed: ${txUrl(r.hash)}`);
  return r;
});

/** Upload a contract's Wasm (no-op on-chain if already uploaded). Returns its hash. */
export async function uploadWasm(wasm, source) {
  const r = await submitOp(Operation.uploadContractWasm({ wasm }), source, 'upload');
  return { ...r, wasmHash: Buffer.from(r.returnValue) };
}

/** Create a contract instance from uploaded Wasm, running its constructor. */
export async function deploy(wasmHash, constructorArgs, source) {
  const op = Operation.createCustomContract({
    address: new Address(source.publicKey()),
    wasmHash,
    constructorArgs,
    salt: randomBytes(32),
  });
  const r = await submitOp(op, source, 'deploy');
  return { ...r, contractId: r.returnValue };
}

/** Create and fund a testnet account through Friendbot. */
export async function friendbot(publicKey) {
  for (let attempt = 1; ; attempt++) {
    const res = await fetch(`https://friendbot.stellar.org/?addr=${publicKey}`);
    if (res.ok) return;
    if (attempt >= 4) throw new Error(`friendbot ${res.status} for ${publicKey}`);
    await new Promise((r) => setTimeout(r, 3000 * attempt));
  }
}

/**
 * Submit a call the contract will reject, so the rejection is a failed
 * transaction on the public ledger. A failing call cannot be simulated, so the
 * footprint comes from `passingArgs` (the same call, with arguments that
 * succeed) plus `extraKeys`, the ledger entries only the failing call reads.
 * Without `passingArgs`, `extraKeys` must be everything the call reads.
 * `source` must be the only address the call needs authorization from.
 */
export const forceInvoke = (...a) => rebuildIfLate(() => forceInvokeOnce(...a));
async function forceInvokeOnce(contractId, method, args, source, { passingArgs = null, extraKeys = [] }) {
  const build = async (op) =>
    new TransactionBuilder(await server.getAccount(source.publicKey()), { fee: BASE_FEE, networkPassphrase: PASSPHRASE })
      .addOperation(op)
      .setTimeout(60)
      .build();
  const contract = new Contract(contractId);
  const data = new SorobanDataBuilder();
  if (passingArgs) {
    const sim = await server.simulateTransaction(await build(contract.call(method, ...passingArgs)));
    if (rpc.Api.isSimulationError(sim)) throw new Error(`passingArgs did not pass: ${sim.error}`);
    const good = sim.transactionData.build();
    const { ro, rw } = keysOf(good);
    const res = good.resources();
    data
      .setReadOnly(without(ro, extraKeys))
      .setReadWrite(union(rw, extraKeys))
      .setResources(res.instructions() * 2, res.diskReadBytes() * 2 + 1000, res.writeBytes() * 2 + 1000)
      .setResourceFee(BigInt(good.resourceFee().toString()) * 3n);
  } else {
    data.setReadOnly(extraKeys).setResources(20_000_000, 10_000, 0).setResourceFee(20_000_000n);
  }
  const sorobanData = data.build();
  const func = contract.call(method, ...args).body().invokeHostFunctionOp().hostFunction();
  const auth = [
    new xdr.SorobanAuthorizationEntry({
      credentials: xdr.SorobanCredentials.sorobanCredentialsSourceAccount(),
      rootInvocation: new xdr.SorobanAuthorizedInvocation({
        function: xdr.SorobanAuthorizedFunction.sorobanAuthorizedFunctionTypeContractFn(func.invokeContract()),
        subInvocations: [],
      }),
    }),
  ];
  const tx = await build(Operation.invokeHostFunction({ func, auth }));
  const forced = TransactionBuilder.cloneFrom(tx, {
    fee: (BigInt(BASE_FEE) + BigInt(sorobanData.resourceFee().toString())).toString(),
    sorobanData,
  }).build();
  return send(forced, source);
}

/** Ledger key of a contract's persistent storage entry. */
export const persistentKey = (contractId, key) =>
  xdr.LedgerKey.contractData(
    new xdr.LedgerKeyContractData({
      contract: new Address(contractId).toScAddress(),
      key,
      durability: xdr.ContractDataDurability.persistent(),
    }),
  );

/** Ledger keys of a contract's instance and code. */
export const contractKeys = (contractId, wasmHash) => [
  new Contract(contractId).getFootprint(),
  xdr.LedgerKey.contractCode(new xdr.LedgerKeyContractCode({ hash: wasmHash })),
];

/** The contract error a call hits in simulation, e.g. "Error(Contract, #7)", or null if it passes. */
export async function simulatedError(contractId, method, args, source) {
  try {
    await read(contractId, method, args, source);
    return null;
  } catch (e) {
    const m = /Error\(Contract, #\d+\)/.exec(String(e.message));
    if (!m) throw e;
    return m[0];
  }
}

/** Read-only call via simulation. */
export async function read(contractId, method, args, source) {
  const account = await server.getAccount(source.publicKey());
  const tx = new TransactionBuilder(account, { fee: BASE_FEE, networkPassphrase: PASSPHRASE })
    .addOperation(new Contract(contractId).call(method, ...args))
    .setTimeout(60)
    .build();
  const sim = await server.simulateTransaction(tx);
  if (rpc.Api.isSimulationError(sim)) throw new Error(sim.error);
  return scValToNative(sim.result.retval);
}

/** Sign a Soroban auth entry for the allowance account with the agent's session key. */
function signWithSessionKey(entry, session, validUntil) {
  const creds = entry.credentials().address();
  creds.signatureExpirationLedger(validUntil);
  const preimage = xdr.HashIdPreimage.envelopeTypeSorobanAuthorization(
    new xdr.HashIdPreimageSorobanAuthorization({
      networkId: hash(Buffer.from(PASSPHRASE)),
      nonce: creds.nonce(),
      signatureExpirationLedger: validUntil,
      invocation: entry.rootInvocation(),
    }),
  );
  const sig = session.sign(hash(preimage.toXDR()));
  // Matches the contract's `SessionSignature` struct (map keys sorted).
  creds.signature(
    xdr.ScVal.scvMap([
      new xdr.ScMapEntry({ key: xdr.ScVal.scvSymbol('public_key'), val: bytes(session.rawPublicKey()) }),
      new xdr.ScMapEntry({ key: xdr.ScVal.scvSymbol('signature'), val: bytes(sig) }),
    ]),
  );
  return entry;
}

function keysOf(data) {
  const fp = data.resources().footprint();
  return { ro: fp.readOnly(), rw: fp.readWrite() };
}

function union(a, b) {
  const seen = new Map();
  for (const k of [...a, ...b]) seen.set(k.toXDR('base64'), k);
  return [...seen.values()];
}

const without = (a, b) => {
  const drop = new Set(b.map((k) => k.toXDR('base64')));
  return a.filter((k) => !drop.has(k.toXDR('base64')));
};

// Footprint and resources from the last transfer that passed `__check_auth`.
// A transfer the contract will reject cannot be simulated in enforcing mode,
// so to put the rejection on-chain we reuse this footprint (same mandate and
// token entries; only the auth nonce differs).
let lastGood = null;

/**
 * The agent pays `to` from the allowance account: `token.transfer(account, to, amount)`,
 * authorized only by the session key. `relayer` pays the network fee.
 *
 * When the contract would reject the transfer we still submit it, so the
 * rejection is a failed transaction on the public ledger, not a local error.
 */
export const agentTransfer = (o) => rebuildIfLate(() => agentTransferOnce(o));
async function agentTransferOnce({ token, account, to, amount, session, relayer, mandateId }) {
  const call = new Contract(token).call('transfer', addr(account), addr(to), i128(amount));
  const build = async (op) =>
    new TransactionBuilder(await server.getAccount(relayer.publicKey()), {
      fee: BASE_FEE,
      networkPassphrase: PASSPHRASE,
    })
      .addOperation(op)
      .setTimeout(60)
      .build();

  dbg('transfer: recording simulation');
  // 1. Recording-mode simulation: yields the auth entry (with a fresh nonce).
  const recSim = await server.simulateTransaction(await build(call));
  if (rpc.Api.isSimulationError(recSim)) throw new Error(recSim.error);
  const { sequence } = await server.getLatestLedger();
  const entries = recSim.result.auth.map((e) => signWithSessionKey(e, session, sequence + 100));

  const func = call.body().invokeHostFunctionOp().hostFunction();
  const signedOp = Operation.invokeHostFunction({ func, auth: entries });

  // 2. Enforcing simulation: runs `__check_auth`, so the footprint includes
  //    the mandate's storage.
  const tx = await build(signedOp);
  dbg('transfer: enforcing simulation');
  const sim = await server.simulateTransaction(tx);

  if (!rpc.Api.isSimulationError(sim)) {
    lastGood = sim.transactionData.build();
    const r = await send(rpc.assembleTransaction(tx, sim).build(), relayer);
    return { ...r, expected: 'accepted' };
  }

  // 3. Contract will reject. Submit anyway with a known-good footprint.
  if (!lastGood) throw new Error(`rejected in simulation and no prior footprint: ${sim.error}`);
  const rec = keysOf(recSim.transactionData.build());
  const good = keysOf(lastGood);
  const res = lastGood.resources();
  // The signing key's own entry, in case the last good transfer was signed by
  // another key, and that of its mandate if the caller names it.
  const own = [persistentKey(account, variant('Session', bytes(session.rawPublicKey())))];
  if (mandateId != null) own.push(persistentKey(account, variant('Mandate', u64(mandateId))));
  const rw = union(union(good.rw, rec.rw), own);
  const data = new SorobanDataBuilder()
    .setReadOnly(without(union(good.ro, rec.ro), rw))
    .setReadWrite(rw)
    // Headroom: the last good transfer may have read other, smaller entries.
    .setResources(res.instructions() * 2, res.diskReadBytes() * 2 + 1000, res.writeBytes() * 2 + 1000)
    .setResourceFee(BigInt(lastGood.resourceFee().toString()) * 3n)
    .build();
  const forced = TransactionBuilder.cloneFrom(tx, {
    fee: (BigInt(BASE_FEE) + BigInt(data.resourceFee().toString())).toString(),
    sorobanData: data,
  }).build();
  const r = await send(forced, relayer);
  return { ...r, expected: 'rejected', simError: sim.error };
}

export const kp = (secret) => Keypair.fromSecret(secret);

const ALLOWANCE_ERRORS = {
  1: 'NotVerified', 2: 'UnknownSessionKey', 3: 'MandateRevoked', 4: 'MandateExpired', 5: 'CapExceeded',
  6: 'DestinationNotAllowed', 7: 'TokenNotAllowed', 8: 'FunctionNotAllowed', 9: 'BadArgs',
  10: 'InvalidAmount', 11: 'InvalidMandate', 12: 'SessionKeyInUse', 13: 'UnknownMandate',
  14: 'SessionKeyRevoked', 15: 'SessionKeyExpired', 16: 'PerPaymentCapExceeded', 17: 'DestinationCapExceeded',
  18: 'SessionCapExceeded', 19: 'TotalCapExceeded', 20: 'PayeeNotVerified', 21: 'InvalidSessionKey',
};

export const REGISTRY_ERRORS = {
  1: 'IssuerNotRegistered', 2: 'IssuerAlreadyRegistered', 3: 'InvalidExpiry', 4: 'UnknownCredential',
  5: 'CredentialMismatch', 6: 'AlreadyRevoked', 7: 'HashRevoked', 8: 'NotAuthorized',
  9: 'InvalidLevel', 10: 'DuplicateIdentity',
};

/** The contract error recorded in a failed transaction, e.g. "Error(Contract, #5) CapExceeded". */
export async function contractError(hashHex, names = ALLOWANCE_ERRORS) {
  const r = await server.getTransaction(hashHex);
  for (const e of r.diagnosticEventsXdr ?? []) {
    for (const t of e.event().body().v0().topics()) {
      if (t.switch().name === 'scvError' && t.error().switch().name === 'sceContract') {
        const code = t.error().contractCode();
        return `Error(Contract, #${code}) ${names[code] ?? ''}`.trim();
      }
    }
  }
  return null;
}
