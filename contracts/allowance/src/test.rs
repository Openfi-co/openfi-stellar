#![cfg(test)]

use super::*;
use ed25519_dalek::{Signer, SigningKey};
use registry::{CredentialRegistry, CredentialRegistryClient};
use soroban_sdk::{
    auth::{ContractExecutable, CreateContractHostFnContext},
    testutils::{Address as _, BytesN as _, Events as _, Ledger, MockAuth, MockAuthInvoke},
    vec, IntoVal, Symbol,
};

const USDC: i128 = 10_000_000; // 7 decimals
const DAY: u64 = 86_400;
const T0: u64 = 1_000_000;

struct Setup {
    env: Env,
    account: Address,
    client: AllowanceAccountClient<'static>,
    usdc: Address,
    eurc: Address,
    /// Up to 40 USDC and 20 EURC a day.
    payee: Address,
    /// Up to 25 USDC a day, no EURC.
    small_payee: Address,
    /// Up to 50 USDC and 20 EURC a day.
    agent: SigningKey,
    /// Up to 10 USDC a day, no EURC.
    helper: SigningKey,
    mandate_id: u64,
    registry: CredentialRegistryClient<'static>,
    issuer: Address,
    owner: Address,
    cred: BytesN<32>,
}

fn verify(env: &Env, reg: &CredentialRegistryClient, issuer: &Address, who: &Address) -> BytesN<32> {
    let cred = BytesN::random(env);
    let until = env.ledger().timestamp() + 365 * DAY;
    reg.record_credential(issuer, who, &cred, &1, &until, &BytesN::random(env));
    cred
}

fn public(env: &Env, key: &SigningKey) -> BytesN<32> {
    BytesN::from_array(env, key.verifying_key().as_bytes())
}

/// Mandate: 30 USDC a payment, 50 a day, 120 in total; 20 EURC a day.
/// 30 days.
fn setup() -> Setup {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(T0);

    let owner = Address::generate(&env);
    let issuer = Address::generate(&env);
    let registry = CredentialRegistryClient::new(
        &env,
        &env.register(CredentialRegistry, (Address::generate(&env),)),
    );
    registry.register_issuer(&issuer);
    let cred = verify(&env, &registry, &issuer, &owner);

    let account = env.register(AllowanceAccount, (owner.clone(), registry.address.clone()));
    let client = AllowanceAccountClient::new(&env, &account);
    let sac = || {
        env.register_stellar_asset_contract_v2(Address::generate(&env))
            .address()
    };
    let mut s = Setup {
        account,
        client,
        usdc: sac(),
        eurc: sac(),
        payee: Address::generate(&env),
        small_payee: Address::generate(&env),
        agent: SigningKey::from_bytes(&[7u8; 32]),
        helper: SigningKey::from_bytes(&[8u8; 32]),
        mandate_id: 0,
        registry,
        issuer,
        owner,
        cred,
        env,
    };
    s.mandate_id = s.client.create_mandate(
        &s.terms(),
        &vec![
            &s.env,
            s.session(&s.agent, &[(&s.usdc, 50), (&s.eurc, 20)]),
            s.session(&s.helper, &[(&s.usdc, 10)]),
        ],
    );
    s
}

impl Setup {
    fn terms(&self) -> Terms {
        let token = |t: &Address, per_payment, per_epoch, total| TokenLimit {
            token: t.clone(),
            per_payment: per_payment * USDC,
            per_epoch: per_epoch * USDC,
            total: total * USDC,
        };
        let dest = |d: &Address, t: &Address, per_epoch| DestinationLimit {
            destination: d.clone(),
            token: t.clone(),
            per_epoch: per_epoch * USDC,
        };
        Terms {
            tokens: vec![
                &self.env,
                token(&self.usdc, 30, 50, 120),
                token(&self.eurc, 20, 20, 1_000),
            ],
            destinations: vec![
                &self.env,
                dest(&self.payee, &self.usdc, 40),
                dest(&self.payee, &self.eurc, 20),
                dest(&self.small_payee, &self.usdc, 25),
            ],
            epoch_secs: DAY,
            expires_at: T0 + 30 * DAY,
            payee_level: 0,
        }
    }

    fn session(&self, key: &SigningKey, limits: &[(&Address, i128)]) -> SessionTerms {
        let mut v = Vec::new(&self.env);
        for (token, per_epoch) in limits {
            v.push_back(SessionLimit {
                token: (*token).clone(),
                per_epoch: per_epoch * USDC,
            });
        }
        SessionTerms {
            session_key: public(&self.env, key),
            limits: v,
            expires_at: T0 + 20 * DAY,
        }
    }

    fn transfer(&self, token: &Address, to: &Address, amount: i128) -> Context {
        self.call(
            token,
            "transfer",
            (self.account.clone(), to.clone(), amount).into_val(&self.env),
        )
    }

    fn call(&self, contract: &Address, fn_name: &str, args: Vec<Val>) -> Context {
        Context::Contract(ContractContext {
            contract: contract.clone(),
            fn_name: Symbol::new(&self.env, fn_name),
            args,
        })
    }

    /// Run `__check_auth` for `contexts`, signed by `key`.
    fn authorize(&self, key: &SigningKey, contexts: &[Context]) -> Result<(), Error> {
        let env = &self.env;
        let payload = BytesN::<32>::random(env);
        let sig = SessionSignature {
            public_key: public(env, key),
            signature: BytesN::from_array(env, &key.sign(&payload.to_array()).to_bytes()),
        };
        match env.try_invoke_contract_check_auth::<Error>(
            &self.account,
            &payload,
            sig.into_val(env),
            &Vec::from_slice(env, contexts),
        ) {
            Ok(()) => Ok(()),
            Err(Ok(e)) => Err(e),
            Err(Err(e)) => panic!("host error: {e:?}"),
        }
    }

    /// Pay whole USDC.
    fn pay(&self, key: &SigningKey, to: &Address, amount: i128) -> Result<(), Error> {
        self.pay_in(&self.usdc, key, to, amount)
    }

    fn pay_in(&self, token: &Address, key: &SigningKey, to: &Address, amount: i128) -> Result<(), Error> {
        self.authorize(key, &[self.transfer(token, to, amount * USDC)])
    }

    fn left(&self) -> (i128, i128) {
        let r = self.client.remaining(&self.mandate_id, &self.usdc);
        (r.epoch / USDC, r.total / USDC)
    }

    fn spendable(&self, key: &SigningKey, token: &Address, to: &Address) -> i128 {
        self.client.spendable(&public(&self.env, key), token, to) / USDC
    }

    fn at_day(&self, d: u64) {
        self.env.ledger().set_timestamp(T0 + d * DAY);
    }
}

// ------------------------------------------------------------------ limits

#[test]
fn payment_within_every_limit_passes() {
    let s = setup();
    assert_eq!(s.pay(&s.agent, &s.payee, 30), Ok(()));
    assert_eq!(s.left(), (20, 90));
}

#[test]
fn epoch_cap() {
    let s = setup();
    assert_eq!(s.pay(&s.agent, &s.payee, 30), Ok(()));
    assert_eq!(s.pay(&s.agent, &s.small_payee, 21), Err(Error::CapExceeded));
    // The rejected attempt consumed nothing.
    assert_eq!(s.left(), (20, 90));
    assert_eq!(s.pay(&s.agent, &s.small_payee, 20), Ok(()));
}

#[test]
fn per_payment_cap() {
    let s = setup();
    assert_eq!(s.pay(&s.agent, &s.payee, 31), Err(Error::PerPaymentCapExceeded));
    assert_eq!(s.pay(&s.agent, &s.payee, 30), Ok(()));
}

#[test]
fn per_destination_cap() {
    let s = setup();
    assert_eq!(s.pay(&s.agent, &s.small_payee, 20), Ok(()));
    // 6 more fits the payment, epoch and key caps, but not this payee's 25.
    assert_eq!(s.pay(&s.agent, &s.small_payee, 6), Err(Error::DestinationCapExceeded));
    assert_eq!(s.pay(&s.agent, &s.payee, 6), Ok(()));
}

#[test]
fn session_keys_have_their_own_caps() {
    let s = setup();
    assert_eq!(s.pay(&s.helper, &s.payee, 10), Ok(()));
    assert_eq!(s.pay(&s.helper, &s.payee, 1), Err(Error::SessionCapExceeded));
    // Keys share the mandate's cap: 40 of 50 are left for the other key.
    assert_eq!(s.pay(&s.agent, &s.payee, 30), Ok(()));
    assert_eq!(s.pay(&s.agent, &s.small_payee, 11), Err(Error::CapExceeded));
    assert_eq!(s.pay(&s.agent, &s.small_payee, 10), Ok(()));
}

#[test]
fn total_cap_survives_epochs() {
    let s = setup();
    for d in 0..2 {
        s.at_day(d);
        assert_eq!(s.pay(&s.agent, &s.payee, 30), Ok(()));
        assert_eq!(s.pay(&s.agent, &s.small_payee, 20), Ok(()));
    }
    s.at_day(2);
    assert_eq!(s.left(), (20, 20));
    assert_eq!(s.pay(&s.agent, &s.payee, 21), Err(Error::TotalCapExceeded));
    assert_eq!(s.pay(&s.agent, &s.payee, 20), Ok(()));
    s.at_day(3);
    assert_eq!(s.pay(&s.agent, &s.payee, 1), Err(Error::TotalCapExceeded));
}

#[test]
fn every_epoch_cap_resets_together() {
    let s = setup();
    assert_eq!(s.pay(&s.helper, &s.small_payee, 10), Ok(()));
    assert_eq!(s.pay(&s.agent, &s.small_payee, 15), Ok(()));
    s.env.ledger().set_timestamp(T0 + DAY - 1);
    assert_eq!(s.pay(&s.helper, &s.payee, 1), Err(Error::SessionCapExceeded));
    assert_eq!(s.pay(&s.agent, &s.small_payee, 1), Err(Error::DestinationCapExceeded));
    // Late in day 5; the next boundary is still a whole number of days in.
    s.env.ledger().set_timestamp(T0 + 5 * DAY + 100);
    assert_eq!(s.pay(&s.helper, &s.small_payee, 10), Ok(()));
    assert_eq!(s.pay(&s.agent, &s.small_payee, 15), Ok(()));
    assert_eq!(
        s.client.remaining(&s.mandate_id, &s.usdc).epoch_resets_at,
        T0 + 6 * DAY
    );
    s.at_day(6);
    assert_eq!(s.pay(&s.agent, &s.small_payee, 25), Ok(()));
}

#[test]
fn tokens_are_limited_separately() {
    let s = setup();
    assert_eq!(s.pay(&s.agent, &s.payee, 30), Ok(()));
    assert_eq!(s.pay_in(&s.eurc, &s.agent, &s.payee, 20), Ok(()));
    assert_eq!(s.pay_in(&s.eurc, &s.agent, &s.payee, 1), Err(Error::CapExceeded));
    assert_eq!(s.left(), (20, 90));
    // The small payee is listed for USDC only.
    s.at_day(1);
    assert_eq!(
        s.pay_in(&s.eurc, &s.agent, &s.small_payee, 1),
        Err(Error::DestinationNotAllowed)
    );
    // The helper key has no EURC limit, so no EURC.
    assert_eq!(s.pay_in(&s.eurc, &s.helper, &s.payee, 1), Err(Error::SessionCapExceeded));
}

#[test]
fn several_transfers_in_one_authorization_add_up() {
    let s = setup();
    let t = |to: &Address, n: i128| s.transfer(&s.usdc, to, n * USDC);
    assert_eq!(
        s.authorize(&s.agent, &[t(&s.payee, 30), t(&s.small_payee, 21)]),
        Err(Error::CapExceeded)
    );
    // All or nothing: the first transfer was not counted.
    assert_eq!(s.left(), (50, 120));
    assert_eq!(s.authorize(&s.agent, &[t(&s.payee, 30), t(&s.small_payee, 20)]), Ok(()));
    assert_eq!(s.left(), (0, 70));
}

#[test]
fn amounts_must_be_positive_and_cannot_overflow() {
    let s = setup();
    for bad in [0, -1, i128::MIN] {
        let t = s.transfer(&s.usdc, &s.payee, bad);
        assert_eq!(s.authorize(&s.agent, &[t]), Err(Error::InvalidAmount));
    }
    assert_eq!(s.pay(&s.agent, &s.payee, 1), Ok(()));
    let t = s.transfer(&s.usdc, &s.payee, i128::MAX);
    assert_eq!(s.authorize(&s.agent, &[t]), Err(Error::PerPaymentCapExceeded));
}

#[test]
fn spendable_is_the_tightest_limit() {
    let s = setup();
    assert_eq!(s.spendable(&s.agent, &s.usdc, &s.payee), 30); // per payment
    assert_eq!(s.spendable(&s.agent, &s.usdc, &s.small_payee), 25); // payee
    assert_eq!(s.spendable(&s.helper, &s.usdc, &s.payee), 10); // key
    assert_eq!(s.pay(&s.agent, &s.payee, 30), Ok(()));
    assert_eq!(s.spendable(&s.agent, &s.usdc, &s.small_payee), 20); // epoch
    assert_eq!(s.spendable(&s.agent, &s.usdc, &s.payee), 10); // payee, 30 of 40 used
    assert_eq!(s.spendable(&s.helper, &s.eurc, &s.payee), 0);
    assert_eq!(s.spendable(&s.agent, &s.usdc, &s.owner), 0);
    s.client.revoke_session_key(&public(&s.env, &s.agent));
    assert_eq!(s.spendable(&s.agent, &s.usdc, &s.payee), 0);
}

// --------------------------------------------------- what a key can sign for

#[test]
fn a_session_key_can_only_sign_listed_transfers() {
    let s = setup();
    let env = &s.env;
    let stranger = Address::generate(env);
    let other_token = env
        .register_stellar_asset_contract_v2(Address::generate(env))
        .address();
    assert_eq!(s.pay(&s.agent, &stranger, 1), Err(Error::DestinationNotAllowed));
    assert_eq!(s.pay_in(&other_token, &s.agent, &s.payee, 1), Err(Error::TokenNotAllowed));

    let me = &s.account;
    let refused = |c: Context| s.authorize(&s.agent, &[c]).unwrap_err();
    let approve = (me.clone(), s.payee.clone(), USDC, 1_000u32).into_val(env);
    assert_eq!(refused(s.call(&s.usdc, "approve", approve)), Error::FunctionNotAllowed);
    let burn = (me.clone(), USDC).into_val(env);
    assert_eq!(refused(s.call(&s.usdc, "burn", burn)), Error::FunctionNotAllowed);
    let withdraw = (s.usdc.clone(), s.payee.clone(), USDC).into_val(env);
    assert_eq!(refused(s.call(me, "withdraw", withdraw)), Error::TokenNotAllowed);

    // Malformed transfers.
    let from_other = (stranger, s.payee.clone(), USDC).into_val(env);
    assert_eq!(refused(s.call(&s.usdc, "transfer", from_other)), Error::BadArgs);
    let short = (me.clone(), s.payee.clone()).into_val(env);
    assert_eq!(refused(s.call(&s.usdc, "transfer", short)), Error::BadArgs);
    let long = (me.clone(), s.payee.clone(), USDC, 1u32).into_val(env);
    assert_eq!(refused(s.call(&s.usdc, "transfer", long)), Error::BadArgs);

    let deploy = Context::CreateContractHostFn(CreateContractHostFnContext {
        executable: ContractExecutable::Wasm(BytesN::random(env)),
        salt: BytesN::random(env),
    });
    assert_eq!(refused(deploy), Error::FunctionNotAllowed);

    // One bad call spoils the authorization it is in.
    let good = s.transfer(&s.usdc, &s.payee, USDC);
    let bad = s.transfer(&s.usdc, &s.owner, USDC);
    assert_eq!(s.authorize(&s.agent, &[good, bad]), Err(Error::DestinationNotAllowed));
    assert_eq!(s.left(), (50, 120));
}

#[test]
fn unknown_key_and_forged_signature_rejected() {
    let s = setup();
    let other = SigningKey::from_bytes(&[9u8; 32]);
    assert_eq!(s.pay(&other, &s.payee, 1), Err(Error::UnknownSessionKey));

    // The agent's public key with another key's signature.
    let payload = BytesN::<32>::random(&s.env);
    let forged = SessionSignature {
        public_key: public(&s.env, &s.agent),
        signature: BytesN::from_array(&s.env, &other.sign(&payload.to_array()).to_bytes()),
    };
    let r = s.env.try_invoke_contract_check_auth::<Error>(
        &s.account,
        &payload,
        forged.into_val(&s.env),
        &vec![&s.env, s.transfer(&s.usdc, &s.payee, USDC)],
    );
    assert!(matches!(r, Err(Err(_))), "{r:?}");
    assert_eq!(s.left(), (50, 120));
}

// ------------------------------------------------------ expiry, revocation

#[test]
fn expired_mandate_rejected() {
    let s = setup();
    let mut long = s.session(&SigningKey::from_bytes(&[5; 32]), &[(&s.usdc, 50)]);
    long.expires_at = T0 + 90 * DAY;
    s.client.add_session_key(&s.mandate_id, &long);
    let key = SigningKey::from_bytes(&[5; 32]);
    s.env.ledger().set_timestamp(T0 + 30 * DAY - 1);
    assert_eq!(s.pay(&key, &s.payee, 1), Ok(()));
    s.at_day(30);
    assert_eq!(s.pay(&key, &s.payee, 1), Err(Error::MandateExpired));
    assert_eq!(s.left(), (0, 0));
}

#[test]
fn revoked_mandate_stops_every_key() {
    let s = setup();
    s.client.revoke_mandate(&s.mandate_id);
    assert_eq!(s.pay(&s.agent, &s.payee, 1), Err(Error::MandateRevoked));
    assert_eq!(s.pay(&s.helper, &s.payee, 1), Err(Error::MandateRevoked));
    assert_eq!(s.left(), (0, 0));
    assert_eq!(s.client.try_revoke_mandate(&s.mandate_id), Err(Ok(Error::MandateRevoked)));
    let k = s.session(&SigningKey::from_bytes(&[5; 32]), &[(&s.usdc, 1)]);
    assert_eq!(s.client.try_add_session_key(&s.mandate_id, &k), Err(Ok(Error::MandateRevoked)));
}

#[test]
fn revoked_or_expired_key_leaves_the_mandate_usable() {
    let s = setup();
    let agent = public(&s.env, &s.agent);
    s.client.revoke_session_key(&agent);
    assert_eq!(s.pay(&s.agent, &s.payee, 1), Err(Error::SessionKeyRevoked));
    assert_eq!(s.pay(&s.helper, &s.payee, 1), Ok(()));
    assert_eq!(s.client.try_revoke_session_key(&agent), Err(Ok(Error::SessionKeyRevoked)));
    // A revoked key cannot come back.
    let again = s.session(&s.agent, &[(&s.usdc, 1)]);
    assert_eq!(s.client.try_add_session_key(&s.mandate_id, &again), Err(Ok(Error::SessionKeyInUse)));

    s.at_day(20);
    assert_eq!(s.pay(&s.helper, &s.payee, 1), Err(Error::SessionKeyExpired));
    let fresh = SigningKey::from_bytes(&[5; 32]);
    let mut t = s.session(&fresh, &[(&s.usdc, 5)]);
    t.expires_at = T0 + 25 * DAY;
    s.client.add_session_key(&s.mandate_id, &t);
    assert_eq!(s.pay(&fresh, &s.payee, 5), Ok(()));
    assert_eq!(s.pay(&fresh, &s.payee, 1), Err(Error::SessionCapExceeded));
}

#[test]
fn mandates_do_not_share_limits_or_keys() {
    let s = setup();
    let key = SigningKey::from_bytes(&[5; 32]);
    let taken = vec![&s.env, s.session(&s.agent, &[(&s.usdc, 1)])];
    assert_eq!(s.client.try_create_mandate(&s.terms(), &taken), Err(Ok(Error::SessionKeyInUse)));

    let second = s
        .client
        .create_mandate(&s.terms(), &vec![&s.env, s.session(&key, &[(&s.usdc, 50)])]);
    assert_eq!(s.pay(&s.agent, &s.payee, 30), Ok(()));
    assert_eq!(s.client.remaining(&second, &s.usdc).epoch, 50 * USDC);
    s.client.revoke_mandate(&s.mandate_id);
    assert_eq!(s.pay(&key, &s.payee, 30), Ok(()));
}

// ----------------------------------------------------- Credential Registry

#[test]
fn unverified_owner_cannot_create_mandate() {
    let s = setup();
    // Same Registry, but nobody recorded a credential for this owner.
    let acct = s.env.register(
        AllowanceAccount,
        (Address::generate(&s.env), s.registry.address.clone()),
    );
    let c = AllowanceAccountClient::new(&s.env, &acct);
    assert_eq!(
        c.try_create_mandate(&s.terms(), &Vec::new(&s.env)),
        Err(Ok(Error::NotVerified))
    );
}

#[test]
fn revoked_credential_blocks_the_mandate() {
    let s = setup();
    assert_eq!(s.pay(&s.agent, &s.payee, 1), Ok(()));
    s.registry.revoke(&s.issuer, &s.owner, &s.cred);
    assert_eq!(s.pay(&s.agent, &s.payee, 1), Err(Error::NotVerified));
    assert_eq!(s.left(), (0, 0));
    assert_eq!(s.spendable(&s.agent, &s.usdc, &s.payee), 0);
    assert_eq!(
        s.client.try_create_mandate(&s.terms(), &Vec::new(&s.env)),
        Err(Ok(Error::NotVerified))
    );
    // A newly issued credential lets the existing mandate spend again.
    verify(&s.env, &s.registry, &s.issuer, &s.owner);
    assert_eq!(s.pay(&s.agent, &s.payee, 1), Ok(()));
}

#[test]
fn expired_credential_and_removed_issuer_block_the_mandate() {
    let s = setup();
    let short = BytesN::random(&s.env);
    s.registry
        .record_credential(&s.issuer, &s.owner, &short, &1, &(T0 + DAY), &BytesN::random(&s.env));
    s.at_day(1);
    assert_eq!(s.pay(&s.agent, &s.payee, 1), Err(Error::NotVerified));
    verify(&s.env, &s.registry, &s.issuer, &s.owner);
    assert_eq!(s.pay(&s.agent, &s.payee, 1), Ok(()));
    s.registry.remove_issuer(&s.issuer);
    assert_eq!(s.pay(&s.agent, &s.payee, 1), Err(Error::NotVerified));
}

#[test]
fn mandate_can_require_verified_payees() {
    let s = setup();
    let key = SigningKey::from_bytes(&[5; 32]);
    let mut terms = s.terms();
    terms.payee_level = 1;
    s.client
        .create_mandate(&terms, &vec![&s.env, s.session(&key, &[(&s.usdc, 50)])]);
    assert_eq!(s.pay(&key, &s.payee, 1), Err(Error::PayeeNotVerified));
    assert_eq!(s.spendable(&key, &s.usdc, &s.payee), 0);
    let cred = verify(&s.env, &s.registry, &s.issuer, &s.payee);
    assert_eq!(s.pay(&key, &s.payee, 1), Ok(()));
    s.registry.revoke(&s.issuer, &s.payee, &cred);
    assert_eq!(s.pay(&key, &s.payee, 1), Err(Error::PayeeNotVerified));
}

// ------------------------------------------------------------- the owner

#[test]
fn invalid_terms_rejected() {
    let s = setup();
    let none = Vec::new(&s.env);
    let bad = |change: &dyn Fn(&mut Terms)| {
        let mut t = s.terms();
        change(&mut t);
        assert_eq!(s.client.try_create_mandate(&t, &none), Err(Ok(Error::InvalidMandate)));
    };
    bad(&|t| t.epoch_secs = 0);
    bad(&|t| t.expires_at = T0);
    bad(&|t| t.payee_level = 2);
    bad(&|t| t.tokens = Vec::new(&s.env));
    bad(&|t| t.destinations = Vec::new(&s.env));
    let first = s.terms().tokens.get_unchecked(0);
    for f in [
        |l: &mut TokenLimit| l.per_payment = 0,
        |l: &mut TokenLimit| l.per_epoch = -1,
        |l: &mut TokenLimit| l.total = 0,
    ] {
        let mut l = first.clone();
        f(&mut l);
        bad(&|t| t.tokens.set(0, l.clone()));
    }
    // Listed twice, a destination for an unlisted token, a zero cap.
    bad(&|t| t.tokens.push_back(first.clone()));
    bad(&|t| t.destinations.push_back(t.destinations.get_unchecked(0)));
    bad(&|t| {
        t.tokens.pop_front();
    });
    bad(&|t| {
        let mut d = t.destinations.get_unchecked(0);
        d.per_epoch = 0;
        t.destinations.set(0, d);
    });
    let extra = |t: &mut Terms, n: u32| {
        while t.destinations.len() < n {
            t.destinations.push_back(DestinationLimit {
                destination: Address::generate(&s.env),
                token: s.usdc.clone(),
                per_epoch: 1,
            });
        }
    };
    bad(&|t| extra(t, MAX_DESTINATIONS + 1));
    let mut full = s.terms();
    extra(&mut full, MAX_DESTINATIONS);
    s.client.create_mandate(&full, &none);
}

#[test]
fn invalid_session_terms_rejected() {
    let s = setup();
    let key = SigningKey::from_bytes(&[5; 32]);
    let bad = |t: SessionTerms| {
        assert_eq!(
            s.client.try_add_session_key(&s.mandate_id, &t),
            Err(Ok(Error::InvalidSessionKey))
        );
    };
    bad(s.session(&key, &[]));
    bad(s.session(&key, &[(&s.usdc, 0)]));
    bad(s.session(&key, &[(&s.usdc, 51)])); // above the mandate's own cap
    bad(s.session(&key, &[(&s.usdc, 1), (&s.usdc, 1)]));
    bad(s.session(&key, &[(&s.payee, 1)])); // not a token of this mandate
    let mut expired = s.session(&key, &[(&s.usdc, 1)]);
    expired.expires_at = T0;
    bad(expired.clone());
    // A bad key undoes the whole mandate.
    assert_eq!(
        s.client.try_create_mandate(&s.terms(), &vec![&s.env, expired]),
        Err(Ok(Error::InvalidSessionKey))
    );
    assert_eq!(s.client.try_get_mandate(&1), Err(Ok(Error::UnknownMandate)));
    let ok = s.session(&key, &[(&s.usdc, 1)]);
    assert_eq!(s.client.try_add_session_key(&9, &ok), Err(Ok(Error::UnknownMandate)));
}

#[test]
fn only_the_owner_manages_mandates_and_funds() {
    let s = setup();
    let stranger = Address::generate(&s.env);
    let session = s.session(&SigningKey::from_bytes(&[5; 32]), &[(&s.usdc, 1)]);
    let as_stranger = |fn_name: &'static str, args: Vec<Val>| {
        s.env.mock_auths(&[MockAuth {
            address: &stranger,
            invoke: &MockAuthInvoke {
                contract: &s.account,
                fn_name,
                args,
                sub_invokes: &[],
            },
        }]);
    };
    let e = &s.env;
    let agent = public(e, &s.agent);
    let sessions = Vec::<SessionTerms>::new(e);
    as_stranger("create_mandate", (s.terms(), sessions.clone()).into_val(e));
    assert!(s.client.try_create_mandate(&s.terms(), &sessions).is_err());
    as_stranger("add_session_key", (s.mandate_id, session.clone()).into_val(e));
    assert!(s.client.try_add_session_key(&s.mandate_id, &session).is_err());
    as_stranger("revoke_session_key", (agent.clone(),).into_val(e));
    assert!(s.client.try_revoke_session_key(&agent).is_err());
    as_stranger("revoke_mandate", (s.mandate_id,).into_val(e));
    assert!(s.client.try_revoke_mandate(&s.mandate_id).is_err());
    as_stranger("withdraw", (s.usdc.clone(), stranger.clone(), 0i128).into_val(e));
    assert!(s.client.try_withdraw(&s.usdc, &stranger, &0).is_err());
    assert_eq!(s.pay(&s.agent, &s.payee, 1), Ok(()));
}

#[test]
fn check_fundable_answers_the_router() {
    let s = setup();
    let ask = |id: u64, t: &Address| s.client.try_check_fundable(&id, t);
    assert_eq!(ask(s.mandate_id, &s.usdc), Ok(Ok(())));
    assert_eq!(ask(s.mandate_id, &s.payee), Err(Ok(Error::TokenNotAllowed)));
    assert_eq!(ask(9, &s.usdc), Err(Ok(Error::UnknownMandate)));
    s.registry.revoke(&s.issuer, &s.owner, &s.cred);
    assert_eq!(ask(s.mandate_id, &s.usdc), Err(Ok(Error::NotVerified)));
    s.client.revoke_mandate(&s.mandate_id);
    assert_eq!(ask(s.mandate_id, &s.usdc), Err(Ok(Error::MandateRevoked)));
}

#[test]
fn emits_the_event_set() {
    let s = setup();
    let count = || s.env.events().all().filter_by_contract(&s.account).events().len();
    let key = SigningKey::from_bytes(&[5; 32]);
    let new = s.session(&key, &[(&s.usdc, 1)]);
    s.client.create_mandate(&s.terms(), &vec![&s.env, new]);
    assert_eq!(count(), 2); // MandateCreated, SessionKeyAdded
    let pair = [s.transfer(&s.usdc, &s.payee, USDC), s.transfer(&s.usdc, &s.payee, USDC)];
    s.authorize(&s.agent, &pair).unwrap();
    assert_eq!(count(), 2); // AllowanceConsumed, once per transfer
    s.client.revoke_session_key(&public(&s.env, &key));
    assert_eq!(count(), 1);
    s.client.revoke_mandate(&s.mandate_id);
    assert_eq!(count(), 1);
    s.client.withdraw(&s.usdc, &s.payee, &0);
    assert_eq!(count(), 1);
}
