// Wallet binding and credential rules that need no network.
import assert from 'node:assert/strict';
import { randomBytes } from 'node:crypto';
import { test } from 'node:test';
import { Keypair } from '@stellar/stellar-sdk';
import * as C from './credential.js';

const issuer = Keypair.random();
const subject = Keypair.random();
const other = Keypair.random();
const expiresAt = Math.floor(Date.now() / 1000) + 3600;
const issue = () => C.issueCredential({ issuer, subjectG: subject.publicKey(), bindingHash: 'ab'.repeat(32), expiresAt });

test('a wallet is bound only by its own signature, for the right issuer', () => {
  const challenge = C.buildChallenge(issuer, subject.publicKey());
  const signed = C.signChallenge(challenge, subject);
  assert.equal(C.verifyChallenge(signed, issuer.publicKey()).subjectG, subject.publicKey());
  assert.throws(() => C.verifyChallenge(challenge, issuer.publicKey()));
  assert.throws(() => C.verifyChallenge(C.signChallenge(challenge, other), issuer.publicKey()));
  assert.throws(() => C.verifyChallenge(signed, other.publicKey()));
});

test('an issued credential verifies until it expires', () => {
  const { jwt, credHash } = issue();
  const v = C.verifyCredential(jwt);
  assert.equal(v.subjectG, subject.publicKey());
  assert.equal(v.issuerG, issuer.publicKey());
  assert.equal(v.payload.vc.credentialSubject.level, 'bank_verified');
  assert.deepEqual(C.credentialHash(jwt), credHash);
  assert.throws(() => C.verifyCredential(jwt, { now: expiresAt }), /expired/);
});

test('a changed credential is refused', () => {
  const [h, p, s] = issue().jwt.split('.');
  const payload = JSON.parse(Buffer.from(p, 'base64url'));
  payload.sub = payload.vc.credentialSubject.id = C.did(other.publicKey());
  const forged = `${h}.${Buffer.from(JSON.stringify(payload)).toString('base64url')}.${s}`;
  assert.throws(() => C.verifyCredential(forged), /bad signature/);
});

test('one person has one nullifier, which depends on the secret key', () => {
  const key = randomBytes(32);
  assert.deepEqual(C.nullifierFor('person-1', key), C.nullifierFor('person-1', key));
  assert.notDeepEqual(C.nullifierFor('person-1', key), C.nullifierFor('person-2', key));
  assert.notDeepEqual(C.nullifierFor('person-1', key), C.nullifierFor('person-1', randomBytes(32)));
  assert.throws(() => C.nullifierFor('person-1', randomBytes(16)));
  assert.throws(() => C.nullifierFor('', key));
});
