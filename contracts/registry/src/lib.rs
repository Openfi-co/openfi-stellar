//! OpenFi Credential Registry.
//!
//! Anchors who is verified. Bank verification, wallet binding (a
//! SEP-10-style signed challenge) and W3C Verifiable Credential issuance
//! happen off-chain; only the credential's hash, issuer, status and expiry
//! are recorded here. No personal data is stored on-chain.
//!
//! Roles:
//! - `admin` registers and removes issuers.
//! - A registered issuer records and revokes credentials for subjects.
//!
//! `is_verified(subject)` is what other contracts call: the Allowance State
//! Machine before creating a mandate, the Settlement Router before paying.
//! It is true only while the subject's current credential is unrevoked,
//! unexpired, and its issuer is still registered, so removing an issuer
//! invalidates everything it issued at once.
//!
//! A revoked credential hash can never be recorded again.
//!
//! One wallet per person: every credential carries a `nullifier`, the same
//! value for the same verified person. The first wallet recorded with a
//! nullifier keeps it, also after its credential is revoked or expires, so a
//! revoked person cannot return with a new wallet. Issuers must derive it with
//! a secret key (HMAC); a plain hash of bank details could be guessed.
#![no_std]

use soroban_sdk::{
    contract, contracterror, contractevent, contractimpl, contracttype, Address, BytesN, Env,
};

// ------------------------------------------------------------------ errors

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum Error {
    IssuerNotRegistered = 1,
    IssuerAlreadyRegistered = 2,
    InvalidExpiry = 3,
    UnknownCredential = 4,
    CredentialMismatch = 5,
    AlreadyRevoked = 6,
    HashRevoked = 7,
    NotAuthorized = 8,
    InvalidLevel = 9,
    DuplicateIdentity = 10,
}

/// Verification levels, in increasing order of assurance.
pub const LEVEL_NONE: u32 = 0;
pub const LEVEL_BANK_VERIFIED: u32 = 1;

// ----------------------------------------------------------------- storage

/// A subject's current credential. One per subject; recording a new one
/// replaces it.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Credential {
    /// SHA-256 of the issued VC-JWT.
    pub cred_hash: BytesN<32>,
    pub issuer: Address,
    pub level: u32,
    /// Keyed pseudonym of the verified person. Not personal data by itself.
    pub nullifier: BytesN<32>,
    pub issued_at: u64,
    pub expires_at: u64,
    pub revoked: bool,
}

#[contracttype]
#[derive(Clone)]
enum DataKey {
    Admin,
    Issuer(Address),
    Credential(Address),
    /// Hashes that were revoked; never accepted again.
    Revoked(BytesN<32>),
    /// Nullifier -> the one wallet it belongs to.
    Nullifier(BytesN<32>),
}

// ------------------------------------------------------------------ events

#[contractevent]
pub struct IssuerRegistered {
    #[topic]
    pub issuer: Address,
}

#[contractevent]
pub struct IssuerRemoved {
    #[topic]
    pub issuer: Address,
}

#[contractevent]
pub struct CredentialRecorded {
    #[topic]
    pub subject: Address,
    pub issuer: Address,
    pub cred_hash: BytesN<32>,
    pub level: u32,
    pub expires_at: u64,
}

#[contractevent]
pub struct CredentialRevoked {
    #[topic]
    pub subject: Address,
    pub cred_hash: BytesN<32>,
    pub revoked_by: Address,
}

#[contractevent]
pub struct AdminChanged {
    pub admin: Address,
}

// -------------------------------------------------------------------- TTL

const DAY_LEDGERS: u32 = 17_280;
const TTL_THRESHOLD: u32 = 30 * DAY_LEDGERS;
const TTL_EXTEND_TO: u32 = 90 * DAY_LEDGERS;

fn bump_instance(env: &Env) {
    env.storage()
        .instance()
        .extend_ttl(TTL_THRESHOLD, TTL_EXTEND_TO);
}

fn bump_persistent(env: &Env, key: &DataKey) {
    env.storage()
        .persistent()
        .extend_ttl(key, TTL_THRESHOLD, TTL_EXTEND_TO);
}

// ---------------------------------------------------------------- helpers

fn admin(env: &Env) -> Address {
    env.storage().instance().get(&DataKey::Admin).unwrap()
}

fn issuer_registered(env: &Env, issuer: &Address) -> bool {
    let key = DataKey::Issuer(issuer.clone());
    let ok = env.storage().persistent().has(&key);
    if ok {
        bump_persistent(env, &key);
    }
    ok
}

fn load_credential(env: &Env, subject: &Address) -> Option<Credential> {
    let key = DataKey::Credential(subject.clone());
    let c = env.storage().persistent().get(&key);
    if c.is_some() {
        bump_persistent(env, &key);
    }
    c
}

fn meets_level(env: &Env, subject: &Address, min_level: u32) -> bool {
    if min_level == LEVEL_NONE {
        return true;
    }
    match load_credential(env, subject) {
        Some(c) => {
            !c.revoked
                && env.ledger().timestamp() < c.expires_at
                && c.level >= min_level
                && issuer_registered(env, &c.issuer)
        }
        None => false,
    }
}

// --------------------------------------------------------------- contract

#[contract]
pub struct CredentialRegistry;

#[contractimpl]
impl CredentialRegistry {
    pub fn __constructor(env: Env, admin: Address) {
        env.storage().instance().set(&DataKey::Admin, &admin);
        bump_instance(&env);
    }

    // ---- admin

    pub fn register_issuer(env: Env, issuer: Address) -> Result<(), Error> {
        admin(&env).require_auth();
        let key = DataKey::Issuer(issuer.clone());
        if env.storage().persistent().has(&key) {
            return Err(Error::IssuerAlreadyRegistered);
        }
        env.storage().persistent().set(&key, &true);
        bump_persistent(&env, &key);
        bump_instance(&env);
        IssuerRegistered { issuer }.publish(&env);
        Ok(())
    }

    /// Every credential this issuer recorded stops verifying immediately.
    pub fn remove_issuer(env: Env, issuer: Address) -> Result<(), Error> {
        admin(&env).require_auth();
        let key = DataKey::Issuer(issuer.clone());
        if !env.storage().persistent().has(&key) {
            return Err(Error::IssuerNotRegistered);
        }
        env.storage().persistent().remove(&key);
        bump_instance(&env);
        IssuerRemoved { issuer }.publish(&env);
        Ok(())
    }

    pub fn set_admin(env: Env, new_admin: Address) {
        admin(&env).require_auth();
        new_admin.require_auth();
        env.storage().instance().set(&DataKey::Admin, &new_admin);
        bump_instance(&env);
        AdminChanged { admin: new_admin }.publish(&env);
    }

    // ---- issuers

    /// Anchor a credential issued off-chain to `subject`, after the subject
    /// proved control of the wallet. Replaces the subject's current one.
    /// Fails with `DuplicateIdentity` if `nullifier` belongs to another wallet.
    pub fn record_credential(
        env: Env,
        issuer: Address,
        subject: Address,
        cred_hash: BytesN<32>,
        level: u32,
        expires_at: u64,
        nullifier: BytesN<32>,
    ) -> Result<(), Error> {
        issuer.require_auth();
        if !issuer_registered(&env, &issuer) {
            return Err(Error::IssuerNotRegistered);
        }
        if level > LEVEL_BANK_VERIFIED {
            return Err(Error::InvalidLevel);
        }
        let now = env.ledger().timestamp();
        if expires_at <= now {
            return Err(Error::InvalidExpiry);
        }
        if env
            .storage()
            .persistent()
            .has(&DataKey::Revoked(cred_hash.clone()))
        {
            return Err(Error::HashRevoked);
        }
        let nkey = DataKey::Nullifier(nullifier.clone());
        let holder: Option<Address> = env.storage().persistent().get(&nkey);
        if holder.is_some_and(|h| h != subject) {
            return Err(Error::DuplicateIdentity);
        }
        env.storage().persistent().set(&nkey, &subject);
        bump_persistent(&env, &nkey);
        let key = DataKey::Credential(subject.clone());
        let c = Credential {
            cred_hash: cred_hash.clone(),
            issuer: issuer.clone(),
            level,
            nullifier,
            issued_at: now,
            expires_at,
            revoked: false,
        };
        env.storage().persistent().set(&key, &c);
        bump_persistent(&env, &key);
        bump_instance(&env);
        CredentialRecorded {
            subject,
            issuer,
            cred_hash,
            level,
            expires_at,
        }
        .publish(&env);
        Ok(())
    }

    /// Revoke the subject's current credential. `by` must be the issuer that
    /// recorded it, or the admin. `cred_hash` must match, so a stale revoke
    /// cannot hit a newer credential.
    pub fn revoke(
        env: Env,
        by: Address,
        subject: Address,
        cred_hash: BytesN<32>,
    ) -> Result<(), Error> {
        by.require_auth();
        let mut c = load_credential(&env, &subject).ok_or(Error::UnknownCredential)?;
        if by != c.issuer && by != admin(&env) {
            return Err(Error::NotAuthorized);
        }
        if c.cred_hash != cred_hash {
            return Err(Error::CredentialMismatch);
        }
        if c.revoked {
            return Err(Error::AlreadyRevoked);
        }
        c.revoked = true;
        let key = DataKey::Credential(subject.clone());
        env.storage().persistent().set(&key, &c);
        bump_persistent(&env, &key);
        let rkey = DataKey::Revoked(cred_hash.clone());
        env.storage().persistent().set(&rkey, &true);
        bump_persistent(&env, &rkey);
        bump_instance(&env);
        CredentialRevoked {
            subject,
            cred_hash,
            revoked_by: by,
        }
        .publish(&env);
        Ok(())
    }

    // ---- reads

    /// True only if the subject's current credential is bank-verified,
    /// unrevoked, unexpired, and its issuer is still registered.
    pub fn is_verified(env: Env, subject: Address) -> bool {
        meets_level(&env, &subject, LEVEL_BANK_VERIFIED)
    }

    /// Like `is_verified`, for a chosen level. `LEVEL_NONE` asks for nothing
    /// and is always met.
    pub fn meets_level(env: Env, subject: Address, min_level: u32) -> bool {
        meets_level(&env, &subject, min_level)
    }

    /// The wallet a nullifier belongs to, if any.
    pub fn nullifier_owner(env: Env, nullifier: BytesN<32>) -> Option<Address> {
        env.storage()
            .persistent()
            .get(&DataKey::Nullifier(nullifier))
    }

    pub fn get_credential(env: Env, subject: Address) -> Option<Credential> {
        load_credential(&env, &subject)
    }

    pub fn is_issuer(env: Env, issuer: Address) -> bool {
        issuer_registered(&env, &issuer)
    }

    pub fn is_hash_revoked(env: Env, cred_hash: BytesN<32>) -> bool {
        env.storage()
            .persistent()
            .has(&DataKey::Revoked(cred_hash))
    }

    pub fn admin(env: Env) -> Address {
        admin(&env)
    }

    /// Keeper hook: anyone may extend TTL on the contract and a subject's
    /// credential.
    pub fn bump(env: Env, subject: Address) {
        bump_instance(&env);
        let _ = load_credential(&env, &subject);
    }
}

mod test;
