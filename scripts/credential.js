// Off-chain half of the Credential Registry: wallet binding and credential
// issuance. Only the credential's SHA-256 hash, issuer, status and expiry go
// on-chain (see contracts/registry).
//
// 1. Wallet binding (SEP-10). The issuer builds a challenge transaction for
//    the subject's Stellar account; the subject signs it with that account's
//    key; the issuer verifies the signature. This proves the subject controls
//    the wallet the credential will be bound to.
// 2. Issuance. The issuer signs a W3C Verifiable Credential as a VC-JWT
//    (EdDSA, with the issuer's Stellar ed25519 key). It carries no personal
//    data: only that the subject's bank account was verified and how the
//    wallet was bound.
// 3. Anchoring. sha256(jwt) is recorded with `record_credential`, with the
//    verification level and the person's nullifier (one wallet per person).
//
// Identifiers are did:pkh with the CAIP-10 Stellar namespace, e.g.
// did:pkh:stellar:testnet:G...
import crypto from 'node:crypto';
import { Keypair, Networks, StrKey, Transaction, WebAuth } from '@stellar/stellar-sdk';
import { PASSPHRASE } from './lib.js';

const NETWORK = PASSPHRASE === Networks.PUBLIC ? 'pubnet' : 'testnet';
export const HOME_DOMAIN = process.env.OPENFI_HOME_DOMAIN ?? 'openfi.co';
export const WEB_AUTH_DOMAIN = process.env.OPENFI_WEB_AUTH_DOMAIN ?? 'auth.openfi.co';
export const CREDENTIAL_TYPE = 'OpenFiVerifiedAccountCredential';
/** Matches the Registry's LEVEL_* constants. */
export const LEVELS = { none: 0, bank_verified: 1 };

export const did = (g) => `did:pkh:stellar:${NETWORK}:${g}`;
const gFromDid = (d) => {
  const m = /^did:pkh:stellar:(testnet|pubnet):(G[A-Z2-7]{55})$/.exec(d ?? '');
  if (!m) throw new Error(`not a Stellar did:pkh: ${d}`);
  if (m[1] !== NETWORK) throw new Error(`credential is for ${m[1]}, not ${NETWORK}`);
  return m[2];
};

const b64u = (buf) => Buffer.from(buf).toString('base64url');
const sha256 = (data) => crypto.createHash('sha256').update(data).digest();

// ------------------------------------------------------------- binding

/** Issuer side: a SEP-10 challenge for `subjectG` (base64 XDR). */
export function buildChallenge(issuer, subjectG, timeoutSecs = 300) {
  return WebAuth.buildChallengeTx(issuer, subjectG, HOME_DOMAIN, timeoutSecs, PASSPHRASE, WEB_AUTH_DOMAIN);
}

/** Wallet side: the subject signs the challenge with its account key. */
export function signChallenge(challengeXdr, subject) {
  const tx = new Transaction(challengeXdr, PASSPHRASE);
  tx.sign(subject);
  return tx.toEnvelope().toXDR('base64');
}

/**
 * Issuer side: check the signed challenge. Returns the bound account and a
 * hash of the signed challenge to reference from the credential.
 * Throws if the challenge was not built by `issuerG`, has expired, or is not
 * signed by the subject's master key.
 */
export function verifyChallenge(signedXdr, issuerG) {
  const { clientAccountID } = WebAuth.readChallengeTx(signedXdr, issuerG, PASSPHRASE, HOME_DOMAIN, WEB_AUTH_DOMAIN);
  WebAuth.verifyChallengeTxSigners(signedXdr, issuerG, PASSPHRASE, [clientAccountID], HOME_DOMAIN, WEB_AUTH_DOMAIN);
  return { subjectG: clientAccountID, bindingHash: sha256(Buffer.from(signedXdr, 'base64')).toString('hex') };
}

// ------------------------------------------------------------ nullifier

/**
 * The value the Registry uses to allow one wallet per verified person: the
 * same person always gets the same nullifier. It is an HMAC, because a plain
 * hash of a bank or customer reference could be reversed by guessing. The key
 * must stay secret and must not change, or a person could register again.
 */
export function nullifierFor(personRef, key) {
  if (!personRef) throw new Error('missing person reference');
  if (!Buffer.isBuffer(key) || key.length < 32) throw new Error('nullifier key must be at least 32 bytes');
  return crypto.createHmac('sha256', key).update(`openfi:nullifier:v1:${personRef}`).digest();
}

// ------------------------------------------------------------ issuance

/**
 * Sign a VC-JWT for `subjectG`. `expiresAt` is unix seconds and must match
 * the expiry recorded on-chain.
 */
export function issueCredential({ issuer, subjectG, bindingHash, expiresAt, now = Math.floor(Date.now() / 1000) }) {
  const iss = did(issuer.publicKey());
  const sub = did(subjectG);
  const header = { alg: 'EdDSA', typ: 'JWT', kid: `${iss}#key-1` };
  const payload = {
    iss,
    sub,
    iat: now,
    nbf: now,
    exp: expiresAt,
    jti: `urn:uuid:${crypto.randomUUID()}`,
    vc: {
      '@context': ['https://www.w3.org/2018/credentials/v1'],
      type: ['VerifiableCredential', CREDENTIAL_TYPE],
      credentialSubject: {
        id: sub,
        level: 'bank_verified',
        bankAccountVerified: true,
        walletBinding: { method: 'SEP-10', homeDomain: HOME_DOMAIN, challengeSha256: bindingHash },
      },
    },
  };
  const signingInput = `${b64u(JSON.stringify(header))}.${b64u(JSON.stringify(payload))}`;
  const sig = issuer.sign(Buffer.from(signingInput));
  const jwt = `${signingInput}.${b64u(sig)}`;
  return { jwt, credHash: credentialHash(jwt), payload };
}

/** The value anchored on-chain: SHA-256 of the compact JWT. */
export const credentialHash = (jwt) => sha256(Buffer.from(jwt));

/**
 * Check a VC-JWT's signature and claims. Returns the subject's G address.
 * On-chain status (revoked, issuer still registered) is checked separately
 * with the Registry's `get_credential` / `is_verified`.
 */
export function verifyCredential(jwt, { now = Math.floor(Date.now() / 1000) } = {}) {
  const parts = jwt.split('.');
  if (parts.length !== 3) throw new Error('malformed JWT');
  const [h, p, s] = parts;
  const header = JSON.parse(Buffer.from(h, 'base64url'));
  const payload = JSON.parse(Buffer.from(p, 'base64url'));
  if (header.alg !== 'EdDSA') throw new Error(`unsupported alg ${header.alg}`);
  const issuerG = gFromDid(payload.iss);
  if (header.kid !== `${payload.iss}#key-1`) throw new Error('kid does not match issuer');
  if (!StrKey.isValidEd25519PublicKey(issuerG)) throw new Error('bad issuer key');
  const ok = Keypair.fromPublicKey(issuerG).verify(Buffer.from(`${h}.${p}`), Buffer.from(s, 'base64url'));
  if (!ok) throw new Error('bad signature');
  if (!payload.vc?.type?.includes(CREDENTIAL_TYPE)) throw new Error('wrong credential type');
  if (payload.vc.credentialSubject?.id !== payload.sub) throw new Error('subject mismatch');
  if (!Object.hasOwn(LEVELS, payload.vc.credentialSubject.level)) throw new Error('unknown verification level');
  if (now < payload.nbf) throw new Error('credential not yet valid');
  if (now >= payload.exp) throw new Error('credential expired');
  return { issuerG, subjectG: gFromDid(payload.sub), expiresAt: payload.exp, payload };
}
