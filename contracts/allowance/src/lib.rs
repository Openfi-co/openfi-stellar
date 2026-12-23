//! OpenFi Allowance State Machine.
//!
//! A Soroban custom-account contract. The contract address holds the funds.
//! The owner creates mandates; a mandate sets what may be spent, where, how
//! fast and until when, and any number of agent session keys (ed25519) act
//! under it. `__check_auth` is the enforcement point: a token `transfer` out
//! of this account is authorized only if a session key signed it and it fits
//! every limit. Anything else is rejected on-chain.
//!
//! Limits, all per token, because amounts of different tokens do not add up:
//! - per payment, per epoch and in total, for the mandate;
//! - per epoch, for each destination. A destination is listed per token, so
//!   being payable in one token does not make it payable in another;
//! - per epoch, for each session key.
//!
//! The owner must be verified in the Credential Registry to create a mandate,
//! and stay verified for it to spend: the Registry is asked on every transfer,
//! so revoking the owner's credential stops every mandate on this account at
//! once. A mandate can also require its payees to be verified.
//!
//! A session key belongs to one mandate, for good. A leaked key can move at
//! most its own limits, only to listed destinations, until it is revoked.
//!
//! Amounts are i128 in the token's base units (7 decimals for Stellar
//! assets: 50 USDC = 500_000_000). No floats.
#![no_std]

use soroban_sdk::{
    auth::{Context, ContractContext, CustomAccountInterface},
    contract, contractclient, contracterror, contractevent, contractimpl, contracttype,
    crypto::Hash,
    symbol_short, token, Address, BytesN, Env, Map, TryFromVal, Val, Vec,
};

// ------------------------------------------------------------------ errors

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum Error {
    /// The owner is not verified in the Credential Registry.
    NotVerified = 1,
    UnknownSessionKey = 2,
    MandateRevoked = 3,
    MandateExpired = 4,
    /// Above what the mandate has left for this token in this epoch.
    CapExceeded = 5,
    DestinationNotAllowed = 6,
    TokenNotAllowed = 7,
    FunctionNotAllowed = 8,
    BadArgs = 9,
    InvalidAmount = 10,
    InvalidMandate = 11,
    SessionKeyInUse = 12,
    UnknownMandate = 13,
    SessionKeyRevoked = 14,
    SessionKeyExpired = 15,
    PerPaymentCapExceeded = 16,
    DestinationCapExceeded = 17,
    SessionCapExceeded = 18,
    TotalCapExceeded = 19,
    /// The mandate requires verified payees and this one is not.
    PayeeNotVerified = 20,
    InvalidSessionKey = 21,
}

// ------------------------------------------------------------------- terms

pub const MAX_TOKENS: u32 = 4;
pub const MAX_DESTINATIONS: u32 = 16;

/// Limits for one token under a mandate.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TokenLimit {
    pub token: Address,
    pub per_payment: i128,
    pub per_epoch: i128,
    /// Over the mandate's whole life.
    pub total: i128,
}

/// A destination that may be paid in `token`, up to `per_epoch`.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DestinationLimit {
    pub destination: Address,
    pub token: Address,
    pub per_epoch: i128,
}

/// What a session key may spend of one token per epoch.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionLimit {
    pub token: Address,
    pub per_epoch: i128,
}

/// What the owner agrees to. Fixed for the life of the mandate.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Terms {
    pub tokens: Vec<TokenLimit>,
    pub destinations: Vec<DestinationLimit>,
    pub epoch_secs: u64,
    pub expires_at: u64,
    /// Registry level a payee must hold: 0 none, 1 bank-verified.
    pub payee_level: u32,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionTerms {
    pub session_key: BytesN<32>,
    /// A token not listed here cannot be spent by this key.
    pub limits: Vec<SessionLimit>,
    pub expires_at: u64,
}

// ----------------------------------------------------------------- storage

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Mandate {
    pub terms: Terms,
    pub revoked: bool,
    /// Start of the epoch being consumed. Advances in whole epochs so the
    /// boundary keeps the original cadence.
    pub epoch_start: u64,
    /// Token -> spent this epoch.
    pub epoch_spent: Map<Address, i128>,
    /// (destination, token) -> spent this epoch.
    pub destination_spent: Map<(Address, Address), i128>,
    /// Token -> spent over the mandate's life.
    pub total_spent: Map<Address, i128>,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Session {
    pub mandate_id: u64,
    pub limits: Vec<SessionLimit>,
    pub expires_at: u64,
    pub revoked: bool,
    /// The mandate epoch `epoch_spent` belongs to.
    pub epoch_start: u64,
    pub epoch_spent: Map<Address, i128>,
}

/// What a mandate has left for one token.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Remaining {
    /// Spendable now: what the epoch has left, never above `total`.
    pub epoch: i128,
    pub total: i128,
    pub epoch_resets_at: u64,
}

/// The part of the Credential Registry this contract calls.
#[contractclient(name = "RegistryClient")]
pub trait Registry {
    fn is_verified(env: Env, subject: Address) -> bool;
    fn meets_level(env: Env, subject: Address, min_level: u32) -> bool;
}

#[contracttype]
#[derive(Clone)]
enum DataKey {
    Owner,
    Registry,
    NextId,
    Mandate(u64),
    Session(BytesN<32>),
}

/// Signature an agent attaches to authorize a transfer from this account.
#[contracttype]
#[derive(Clone)]
pub struct SessionSignature {
    pub public_key: BytesN<32>,
    pub signature: BytesN<64>,
}

// ------------------------------------------------------------------ events

#[contractevent]
pub struct MandateCreated {
    #[topic]
    pub mandate_id: u64,
    pub terms: Terms,
}

#[contractevent]
pub struct MandateRevoked {
    #[topic]
    pub mandate_id: u64,
}

#[contractevent]
pub struct SessionKeyAdded {
    #[topic]
    pub mandate_id: u64,
    #[topic]
    pub session_key: BytesN<32>,
    pub limits: Vec<SessionLimit>,
    pub expires_at: u64,
}

#[contractevent]
pub struct SessionKeyRevoked {
    #[topic]
    pub mandate_id: u64,
    #[topic]
    pub session_key: BytesN<32>,
}

#[contractevent]
pub struct AllowanceConsumed {
    #[topic]
    pub mandate_id: u64,
    #[topic]
    pub session_key: BytesN<32>,
    pub token: Address,
    pub destination: Address,
    pub amount: i128,
    /// Left of `token` for the mandate in this epoch.
    pub remaining: i128,
}

#[contractevent]
pub struct Withdrawn {
    #[topic]
    pub token: Address,
    pub to: Address,
    pub amount: i128,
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

fn owner(env: &Env) -> Address {
    env.storage().instance().get(&DataKey::Owner).unwrap()
}

fn registry(env: &Env) -> Address {
    env.storage().instance().get(&DataKey::Registry).unwrap()
}

fn owner_verified(env: &Env) -> bool {
    RegistryClient::new(env, &registry(env)).is_verified(&owner(env))
}

fn load_mandate(env: &Env, id: u64) -> Result<Mandate, Error> {
    let key = DataKey::Mandate(id);
    let m = env
        .storage()
        .persistent()
        .get(&key)
        .ok_or(Error::UnknownMandate)?;
    bump_persistent(env, &key);
    Ok(m)
}

fn save_mandate(env: &Env, id: u64, m: &Mandate) {
    let key = DataKey::Mandate(id);
    env.storage().persistent().set(&key, m);
    bump_persistent(env, &key);
}

fn load_session(env: &Env, session_key: &BytesN<32>) -> Result<Session, Error> {
    let key = DataKey::Session(session_key.clone());
    let s = env
        .storage()
        .persistent()
        .get(&key)
        .ok_or(Error::UnknownSessionKey)?;
    bump_persistent(env, &key);
    Ok(s)
}

fn save_session(env: &Env, session_key: &BytesN<32>, s: &Session) {
    let key = DataKey::Session(session_key.clone());
    env.storage().persistent().set(&key, s);
    bump_persistent(env, &key);
}

/// Store a new session key under `mandate_id`.
fn add_session(env: &Env, mandate_id: u64, m: &Mandate, t: SessionTerms) -> Result<(), Error> {
    if env
        .storage()
        .persistent()
        .has(&DataKey::Session(t.session_key.clone()))
    {
        return Err(Error::SessionKeyInUse);
    }
    if t.expires_at <= env.ledger().timestamp() || t.limits.is_empty() {
        return Err(Error::InvalidSessionKey);
    }
    for (i, l) in t.limits.iter().enumerate() {
        let duplicate = t.limits.iter().take(i).any(|p| p.token == l.token);
        let fits = m
            .token_limit(&l.token)
            .is_some_and(|tl| l.per_epoch > 0 && l.per_epoch <= tl.per_epoch);
        if duplicate || !fits {
            return Err(Error::InvalidSessionKey);
        }
    }
    save_session(
        env,
        &t.session_key,
        &Session {
            mandate_id,
            limits: t.limits.clone(),
            expires_at: t.expires_at,
            revoked: false,
            epoch_start: m.epoch_start,
            epoch_spent: Map::new(env),
        },
    );
    SessionKeyAdded {
        mandate_id,
        session_key: t.session_key,
        limits: t.limits,
        expires_at: t.expires_at,
    }
    .publish(env);
    Ok(())
}

fn arg<T: TryFromVal<Env, Val>>(env: &Env, args: &Vec<Val>, i: u32) -> Result<T, Error> {
    let v = args.get(i).ok_or(Error::BadArgs)?;
    T::try_from_val(env, &v).map_err(|_| Error::BadArgs)
}

impl Terms {
    fn valid(&self, now: u64) -> bool {
        if self.epoch_secs == 0
            || self.expires_at <= now
            || self.payee_level > 1
            || self.tokens.is_empty()
            || self.tokens.len() > MAX_TOKENS
            || self.destinations.is_empty()
            || self.destinations.len() > MAX_DESTINATIONS
        {
            return false;
        }
        let tokens_ok = self.tokens.iter().enumerate().all(|(i, t)| {
            t.per_payment > 0
                && t.per_epoch > 0
                && t.total > 0
                && !self.tokens.iter().take(i).any(|p| p.token == t.token)
        });
        tokens_ok
            && self.destinations.iter().enumerate().all(|(i, d)| {
                d.per_epoch > 0
                    && self.tokens.iter().any(|t| t.token == d.token)
                    && !self
                        .destinations
                        .iter()
                        .take(i)
                        .any(|p| p.destination == d.destination && p.token == d.token)
            })
    }
}

impl Mandate {
    fn token_limit(&self, token: &Address) -> Option<TokenLimit> {
        self.terms.tokens.iter().find(|t| t.token == *token)
    }

    fn live(&self, now: u64) -> Result<(), Error> {
        if self.revoked {
            return Err(Error::MandateRevoked);
        }
        if now >= self.terms.expires_at {
            return Err(Error::MandateExpired);
        }
        Ok(())
    }

    /// Roll the epoch forward if it has elapsed.
    fn roll_epoch(&mut self, env: &Env, now: u64) {
        let elapsed = (now - self.epoch_start) / self.terms.epoch_secs;
        if elapsed > 0 {
            self.epoch_start += elapsed * self.terms.epoch_secs;
            self.epoch_spent = Map::new(env);
            self.destination_spent = Map::new(env);
        }
    }
}

impl Session {
    fn live(&self, now: u64) -> Result<(), Error> {
        if self.revoked {
            return Err(Error::SessionKeyRevoked);
        }
        if now >= self.expires_at {
            return Err(Error::SessionKeyExpired);
        }
        Ok(())
    }

    /// Follow the mandate into its current epoch.
    fn roll_epoch(&mut self, env: &Env, m: &Mandate) {
        if self.epoch_start != m.epoch_start {
            self.epoch_start = m.epoch_start;
            self.epoch_spent = Map::new(env);
        }
    }
}

/// `spent + amount`, or `err` if that is above `cap`.
fn within(spent: Option<i128>, amount: i128, cap: i128, err: Error) -> Result<i128, Error> {
    match spent.unwrap_or(0).checked_add(amount) {
        Some(sum) if sum <= cap => Ok(sum),
        _ => Err(err),
    }
}

/// Count one payment against every limit, in `m` and `s`. Changes neither if
/// any limit refuses it. Returns what the epoch has left for the token.
fn consume(
    env: &Env,
    m: &mut Mandate,
    s: &mut Session,
    token: &Address,
    destination: &Address,
    amount: i128,
) -> Result<i128, Error> {
    if amount <= 0 {
        return Err(Error::InvalidAmount);
    }
    let limit = m.token_limit(token).ok_or(Error::TokenNotAllowed)?;
    let dest = m
        .terms
        .destinations
        .iter()
        .find(|d| d.destination == *destination && d.token == *token)
        .ok_or(Error::DestinationNotAllowed)?;
    if m.terms.payee_level > 0
        && !RegistryClient::new(env, &registry(env)).meets_level(destination, &m.terms.payee_level)
    {
        return Err(Error::PayeeNotVerified);
    }
    let session_cap = s
        .limits
        .iter()
        .find(|l| l.token == *token)
        .map_or(0, |l| l.per_epoch);
    let dkey = (destination.clone(), token.clone());

    if amount > limit.per_payment {
        return Err(Error::PerPaymentCapExceeded);
    }
    let epoch = within(m.epoch_spent.get(token.clone()), amount, limit.per_epoch, Error::CapExceeded)?;
    let to_dest = within(
        m.destination_spent.get(dkey.clone()),
        amount,
        dest.per_epoch,
        Error::DestinationCapExceeded,
    )?;
    let by_key = within(s.epoch_spent.get(token.clone()), amount, session_cap, Error::SessionCapExceeded)?;
    let total = within(m.total_spent.get(token.clone()), amount, limit.total, Error::TotalCapExceeded)?;

    m.epoch_spent.set(token.clone(), epoch);
    m.destination_spent.set(dkey, to_dest);
    m.total_spent.set(token.clone(), total);
    s.epoch_spent.set(token.clone(), by_key);
    Ok((limit.per_epoch - epoch).min(limit.total - total))
}

// --------------------------------------------------------------- contract

#[contract]
pub struct AllowanceAccount;

#[contractimpl]
impl AllowanceAccount {
    /// `owner` manages mandates; `registry` is the Credential Registry
    /// that must vouch for the owner.
    pub fn __constructor(env: Env, owner: Address, registry: Address) {
        env.storage().instance().set(&DataKey::Owner, &owner);
        env.storage().instance().set(&DataKey::Registry, &registry);
        env.storage().instance().set(&DataKey::NextId, &0u64);
        bump_instance(&env);
    }

    pub fn owner(env: Env) -> Address {
        owner(&env)
    }

    pub fn registry(env: Env) -> Address {
        registry(&env)
    }

    /// Create a mandate, with its first session keys if there are any.
    pub fn create_mandate(
        env: Env,
        terms: Terms,
        sessions: Vec<SessionTerms>,
    ) -> Result<u64, Error> {
        owner(&env).require_auth();
        if !owner_verified(&env) {
            return Err(Error::NotVerified);
        }
        let now = env.ledger().timestamp();
        if !terms.valid(now) {
            return Err(Error::InvalidMandate);
        }
        let id: u64 = env.storage().instance().get(&DataKey::NextId).unwrap();
        env.storage().instance().set(&DataKey::NextId, &(id + 1));
        bump_instance(&env);

        let m = Mandate {
            terms: terms.clone(),
            revoked: false,
            epoch_start: now,
            epoch_spent: Map::new(&env),
            destination_spent: Map::new(&env),
            total_spent: Map::new(&env),
        };
        save_mandate(&env, id, &m);
        MandateCreated {
            mandate_id: id,
            terms,
        }
        .publish(&env);
        for s in sessions.iter() {
            add_session(&env, id, &m, s)?;
        }
        Ok(id)
    }

    /// Immediate. Every later transfer under this mandate fails, whichever
    /// key signs it.
    pub fn revoke_mandate(env: Env, mandate_id: u64) -> Result<(), Error> {
        owner(&env).require_auth();
        let mut m = load_mandate(&env, mandate_id)?;
        if m.revoked {
            return Err(Error::MandateRevoked);
        }
        m.revoked = true;
        save_mandate(&env, mandate_id, &m);
        MandateRevoked { mandate_id }.publish(&env);
        Ok(())
    }

    /// Give another agent key access to a live mandate.
    pub fn add_session_key(env: Env, mandate_id: u64, session: SessionTerms) -> Result<(), Error> {
        owner(&env).require_auth();
        let mut m = load_mandate(&env, mandate_id)?;
        let now = env.ledger().timestamp();
        m.live(now)?;
        m.roll_epoch(&env, now);
        add_session(&env, mandate_id, &m, session)
    }

    /// Immediate. The mandate's other keys keep working. A revoked key can
    /// never be added again.
    pub fn revoke_session_key(env: Env, session_key: BytesN<32>) -> Result<(), Error> {
        owner(&env).require_auth();
        let mut s = load_session(&env, &session_key)?;
        if s.revoked {
            return Err(Error::SessionKeyRevoked);
        }
        s.revoked = true;
        save_session(&env, &session_key, &s);
        SessionKeyRevoked {
            mandate_id: s.mandate_id,
            session_key,
        }
        .publish(&env);
        Ok(())
    }

    /// Owner moves funds out directly (not mandate-limited).
    pub fn withdraw(env: Env, token: Address, to: Address, amount: i128) {
        owner(&env).require_auth();
        token::TokenClient::new(&env, &token).transfer(
            &env.current_contract_address(),
            &to,
            &amount,
        );
        Withdrawn { token, to, amount }.publish(&env);
    }

    // ---- reads

    /// What the mandate has left of `token`. All zero if the mandate is
    /// revoked or expired, or the owner is no longer verified.
    pub fn remaining(env: Env, mandate_id: u64, token: Address) -> Result<Remaining, Error> {
        let mut m = load_mandate(&env, mandate_id)?;
        let limit = m.token_limit(&token).ok_or(Error::TokenNotAllowed)?;
        let now = env.ledger().timestamp();
        if m.live(now).is_err() || !owner_verified(&env) {
            return Ok(Remaining {
                epoch: 0,
                total: 0,
                epoch_resets_at: 0,
            });
        }
        m.roll_epoch(&env, now);
        let total = limit.total - m.total_spent.get(token.clone()).unwrap_or(0);
        let epoch = limit.per_epoch - m.epoch_spent.get(token).unwrap_or(0);
        Ok(Remaining {
            epoch: epoch.min(total),
            total,
            epoch_resets_at: m.epoch_start.saturating_add(m.terms.epoch_secs),
        })
    }

    /// The largest payment `session_key` could make to `destination` right
    /// now, under every limit. 0 if it could make none. Does not look at the
    /// account's balance.
    pub fn spendable(
        env: Env,
        session_key: BytesN<32>,
        token: Address,
        destination: Address,
    ) -> Result<i128, Error> {
        let mut s = load_session(&env, &session_key)?;
        let mut m = load_mandate(&env, s.mandate_id)?;
        let now = env.ledger().timestamp();
        if m.live(now).is_err() || s.live(now).is_err() || !owner_verified(&env) {
            return Ok(0);
        }
        m.roll_epoch(&env, now);
        s.roll_epoch(&env, &m);
        let limit = m.token_limit(&token);
        let dest = m
            .terms
            .destinations
            .iter()
            .find(|d| d.destination == destination && d.token == token);
        let key = s.limits.iter().find(|l| l.token == token);
        let (Some(limit), Some(dest), Some(key)) = (limit, dest, key) else {
            return Ok(0);
        };
        if m.terms.payee_level > 0
            && !RegistryClient::new(&env, &registry(&env))
                .meets_level(&destination, &m.terms.payee_level)
        {
            return Ok(0);
        }
        let dkey = (destination, token.clone());
        Ok(limit
            .per_payment
            .min(limit.per_epoch - m.epoch_spent.get(token.clone()).unwrap_or(0))
            .min(limit.total - m.total_spent.get(token.clone()).unwrap_or(0))
            .min(dest.per_epoch - m.destination_spent.get(dkey).unwrap_or(0))
            .min(key.per_epoch - s.epoch_spent.get(token).unwrap_or(0)))
    }

    /// Can `mandate_id` receive `token` right now? The Settlement Router asks
    /// this before it pays: the mandate must be live and for this token, and
    /// the owner still verified.
    pub fn check_fundable(env: Env, mandate_id: u64, token: Address) -> Result<(), Error> {
        let m = load_mandate(&env, mandate_id)?;
        m.live(env.ledger().timestamp())?;
        m.token_limit(&token).ok_or(Error::TokenNotAllowed)?;
        if !owner_verified(&env) {
            return Err(Error::NotVerified);
        }
        Ok(())
    }

    pub fn get_mandate(env: Env, mandate_id: u64) -> Result<Mandate, Error> {
        load_mandate(&env, mandate_id)
    }

    pub fn get_session(env: Env, session_key: BytesN<32>) -> Result<Session, Error> {
        load_session(&env, &session_key)
    }

    /// Keeper hook: anyone may extend TTL on a mandate.
    pub fn bump(env: Env, mandate_id: u64) -> Result<(), Error> {
        bump_instance(&env);
        load_mandate(&env, mandate_id).map(|_| ())
    }
}

#[contractimpl]
impl CustomAccountInterface for AllowanceAccount {
    type Signature = SessionSignature;
    type Error = Error;

    #[allow(non_snake_case)]
    fn __check_auth(
        env: Env,
        signature_payload: Hash<32>,
        signature: SessionSignature,
        auth_contexts: Vec<Context>,
    ) -> Result<(), Error> {
        // 1. Is this a key we know? (Read before verifying the signature so
        //    unknown keys fail with a clear error.)
        let mut s = load_session(&env, &signature.public_key)?;

        // 2. The session key signed this exact payload. Traps on failure.
        env.crypto().ed25519_verify(
            &signature.public_key,
            &signature_payload.to_bytes().into(),
            &signature.signature,
        );

        // 3. The mandate, the key and the owner's credential are all live.
        let mut m = load_mandate(&env, s.mandate_id)?;
        let now = env.ledger().timestamp();
        m.live(now)?;
        s.live(now)?;
        if !owner_verified(&env) {
            return Err(Error::NotVerified);
        }
        m.roll_epoch(&env, now);
        s.roll_epoch(&env, &m);

        // 4. Every authorized call must be `token.transfer(self, dest, amt)`
        //    within the limits. A session key can do nothing else.
        let me = env.current_contract_address();
        for ctx in auth_contexts.iter() {
            let ContractContext {
                contract,
                fn_name,
                args,
            } = match ctx {
                Context::Contract(c) => c,
                _ => return Err(Error::FunctionNotAllowed),
            };
            if m.token_limit(&contract).is_none() {
                return Err(Error::TokenNotAllowed);
            }
            if fn_name != symbol_short!("transfer") {
                return Err(Error::FunctionNotAllowed);
            }
            let from: Address = arg(&env, &args, 0)?;
            let to: Address = arg(&env, &args, 1)?;
            let amount: i128 = arg(&env, &args, 2)?;
            if from != me || args.len() != 3 {
                return Err(Error::BadArgs);
            }
            let remaining = consume(&env, &mut m, &mut s, &contract, &to, amount)?;
            AllowanceConsumed {
                mandate_id: s.mandate_id,
                session_key: signature.public_key.clone(),
                token: contract,
                destination: to,
                amount,
                remaining,
            }
            .publish(&env);
        }

        save_mandate(&env, s.mandate_id, &m);
        save_session(&env, &signature.public_key, &s);
        bump_instance(&env);
        Ok(())
    }
}

mod test;
