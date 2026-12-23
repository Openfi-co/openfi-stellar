#![cfg(test)]
extern crate std;

use super::*;
use soroban_sdk::{
    testutils::{Address as _, BytesN as _, Events as _, Ledger, MockAuth, MockAuthInvoke},
    Address, BytesN, Env, IntoVal,
};

const DAY: u64 = 86_400;

struct Setup {
    env: Env,
    reg: CredentialRegistryClient<'static>,
    admin: Address,
    issuer: Address,
}

fn setup() -> Setup {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().with_mut(|l| l.timestamp = 1_000_000);
    let admin = Address::generate(&env);
    let issuer = Address::generate(&env);
    let id = env.register(CredentialRegistry, (admin.clone(),));
    let reg = CredentialRegistryClient::new(&env, &id);
    reg.register_issuer(&issuer);
    Setup { env, reg, admin, issuer }
}

fn now(s: &Setup) -> u64 {
    s.env.ledger().timestamp()
}

fn hash(env: &Env) -> BytesN<32> {
    BytesN::random(env)
}

#[test]
fn unknown_subject_is_not_verified() {
    let s = setup();
    let subject = Address::generate(&s.env);
    assert!(!s.reg.is_verified(&subject));
    assert_eq!(s.reg.get_credential(&subject), None);
}

#[test]
fn recorded_credential_verifies_until_expiry() {
    let s = setup();
    let subject = Address::generate(&s.env);
    let h = hash(&s.env);
    let exp = now(&s) + 30 * DAY;
    s.reg.record_credential(&s.issuer, &subject, &h, &LEVEL_BANK_VERIFIED, &exp, &hash(&s.env));
    assert!(s.reg.is_verified(&subject));

    let c = s.reg.get_credential(&subject).unwrap();
    assert_eq!(c.cred_hash, h);
    assert_eq!(c.issuer, s.issuer);
    assert_eq!(c.issued_at, 1_000_000);
    assert_eq!(c.expires_at, exp);
    assert!(!c.revoked);

    s.env.ledger().with_mut(|l| l.timestamp = exp - 1);
    assert!(s.reg.is_verified(&subject));
    s.env.ledger().with_mut(|l| l.timestamp = exp);
    assert!(!s.reg.is_verified(&subject));
}

#[test]
fn only_registered_issuers_can_record() {
    let s = setup();
    let stranger = Address::generate(&s.env);
    let subject = Address::generate(&s.env);
    let r = s
        .reg
        .try_record_credential(&stranger, &subject, &hash(&s.env), &LEVEL_BANK_VERIFIED, &(now(&s) + DAY), &hash(&s.env));
    assert_eq!(r, Err(Ok(Error::IssuerNotRegistered)));
    assert!(!s.reg.is_verified(&subject));
}

#[test]
fn record_requires_the_issuers_signature() {
    let s = setup();
    let subject = Address::generate(&s.env);
    let h = hash(&s.env);
    let exp = now(&s) + DAY;
    let n = hash(&s.env);
    // Only the subject signs: not enough.
    s.env.mock_auths(&[MockAuth {
        address: &subject,
        invoke: &MockAuthInvoke {
            contract: &s.reg.address,
            fn_name: "record_credential",
            args: (s.issuer.clone(), subject.clone(), h.clone(), LEVEL_BANK_VERIFIED, exp, n.clone()).into_val(&s.env),
            sub_invokes: &[],
        },
    }]);
    assert!(s
        .reg
        .try_record_credential(&s.issuer, &subject, &h, &LEVEL_BANK_VERIFIED, &exp, &n)
        .is_err());
    assert!(!s.reg.is_verified(&subject));
}

#[test]
fn rejects_expiry_in_the_past() {
    let s = setup();
    let subject = Address::generate(&s.env);
    let r = s
        .reg
        .try_record_credential(&s.issuer, &subject, &hash(&s.env), &LEVEL_BANK_VERIFIED, &now(&s), &hash(&s.env));
    assert_eq!(r, Err(Ok(Error::InvalidExpiry)));
}

#[test]
fn revoked_credential_stops_verifying_and_its_hash_is_burned() {
    let s = setup();
    let subject = Address::generate(&s.env);
    let h = hash(&s.env);
    let exp = now(&s) + 30 * DAY;
    s.reg.record_credential(&s.issuer, &subject, &h, &LEVEL_BANK_VERIFIED, &exp, &hash(&s.env));
    s.reg.revoke(&s.issuer, &subject, &h);

    assert!(!s.reg.is_verified(&subject));
    assert!(s.reg.get_credential(&subject).unwrap().revoked);
    assert!(s.reg.is_hash_revoked(&h));
    assert_eq!(
        s.reg.try_revoke(&s.issuer, &subject, &h),
        Err(Ok(Error::AlreadyRevoked))
    );
    // The same hash can never be anchored again, for anyone.
    let other = Address::generate(&s.env);
    assert_eq!(
        s.reg.try_record_credential(&s.issuer, &subject, &h, &LEVEL_BANK_VERIFIED, &exp, &hash(&s.env)),
        Err(Ok(Error::HashRevoked))
    );
    assert_eq!(
        s.reg.try_record_credential(&s.issuer, &other, &h, &LEVEL_BANK_VERIFIED, &exp, &hash(&s.env)),
        Err(Ok(Error::HashRevoked))
    );
    // A freshly issued credential restores the subject.
    s.reg
        .record_credential(&s.issuer, &subject, &hash(&s.env), &LEVEL_BANK_VERIFIED, &exp, &hash(&s.env));
    assert!(s.reg.is_verified(&subject));
}

#[test]
fn stale_revoke_cannot_hit_a_newer_credential() {
    let s = setup();
    let subject = Address::generate(&s.env);
    let old = hash(&s.env);
    let new = hash(&s.env);
    let exp = now(&s) + DAY;
    s.reg.record_credential(&s.issuer, &subject, &old, &LEVEL_BANK_VERIFIED, &exp, &hash(&s.env));
    s.reg.record_credential(&s.issuer, &subject, &new, &LEVEL_BANK_VERIFIED, &exp, &hash(&s.env));
    assert_eq!(
        s.reg.try_revoke(&s.issuer, &subject, &old),
        Err(Ok(Error::CredentialMismatch))
    );
    assert!(s.reg.is_verified(&subject));
}

#[test]
fn only_the_recording_issuer_or_admin_can_revoke() {
    let s = setup();
    let other_issuer = Address::generate(&s.env);
    s.reg.register_issuer(&other_issuer);
    let subject = Address::generate(&s.env);
    let h = hash(&s.env);
    s.reg
        .record_credential(&s.issuer, &subject, &h, &LEVEL_BANK_VERIFIED, &(now(&s) + DAY), &hash(&s.env));

    assert_eq!(
        s.reg.try_revoke(&other_issuer, &subject, &h),
        Err(Ok(Error::NotAuthorized))
    );
    assert_eq!(
        s.reg.try_revoke(&subject, &subject, &h),
        Err(Ok(Error::NotAuthorized))
    );
    assert!(s.reg.is_verified(&subject));

    s.reg.revoke(&s.admin, &subject, &h);
    assert!(!s.reg.is_verified(&subject));
}

#[test]
fn revoke_of_unknown_subject_fails() {
    let s = setup();
    let subject = Address::generate(&s.env);
    assert_eq!(
        s.reg.try_revoke(&s.issuer, &subject, &hash(&s.env)),
        Err(Ok(Error::UnknownCredential))
    );
}

#[test]
fn removing_an_issuer_invalidates_what_it_issued() {
    let s = setup();
    let a = Address::generate(&s.env);
    let b = Address::generate(&s.env);
    let exp = now(&s) + DAY;
    s.reg.record_credential(&s.issuer, &a, &hash(&s.env), &LEVEL_BANK_VERIFIED, &exp, &hash(&s.env));
    s.reg.record_credential(&s.issuer, &b, &hash(&s.env), &LEVEL_BANK_VERIFIED, &exp, &hash(&s.env));

    s.reg.remove_issuer(&s.issuer);
    assert!(!s.reg.is_issuer(&s.issuer));
    assert!(!s.reg.is_verified(&a));
    assert!(!s.reg.is_verified(&b));
    assert_eq!(
        s.reg
            .try_record_credential(&s.issuer, &a, &hash(&s.env), &LEVEL_BANK_VERIFIED, &exp, &hash(&s.env)),
        Err(Ok(Error::IssuerNotRegistered))
    );
    assert_eq!(
        s.reg.try_remove_issuer(&s.issuer),
        Err(Ok(Error::IssuerNotRegistered))
    );
}

#[test]
fn issuer_management_is_admin_only() {
    let s = setup();
    let newcomer = Address::generate(&s.env);
    assert_eq!(
        s.reg.try_register_issuer(&s.issuer),
        Err(Ok(Error::IssuerAlreadyRegistered))
    );

    // No auths mocked: the admin did not sign.
    s.env.mock_auths(&[]);
    assert!(s.reg.try_register_issuer(&newcomer).is_err());
    assert!(s.reg.try_remove_issuer(&s.issuer).is_err());
    assert!(!s.reg.is_issuer(&newcomer));
    assert!(s.reg.is_issuer(&s.issuer));
}

#[test]
fn admin_handover_needs_both_signatures() {
    let s = setup();
    let next = Address::generate(&s.env);

    // Only the current admin signs.
    s.env.mock_auths(&[MockAuth {
        address: &s.admin,
        invoke: &MockAuthInvoke {
            contract: &s.reg.address,
            fn_name: "set_admin",
            args: (next.clone(),).into_val(&s.env),
            sub_invokes: &[],
        },
    }]);
    assert!(s.reg.try_set_admin(&next).is_err());
    assert_eq!(s.reg.admin(), s.admin);

    s.env.mock_all_auths();
    s.reg.set_admin(&next);
    assert_eq!(s.reg.admin(), next);
}

#[test]
fn emits_recorded_and_revoked_events() {
    let s = setup();
    let subject = Address::generate(&s.env);
    let h = hash(&s.env);
    s.reg
        .record_credential(&s.issuer, &subject, &h, &LEVEL_BANK_VERIFIED, &(now(&s) + DAY), &hash(&s.env));
    assert_eq!(s.env.events().all().events().len(), 1);
    s.reg.revoke(&s.issuer, &subject, &h);
    assert_eq!(s.env.events().all().events().len(), 1);
}

#[test]
fn one_wallet_per_person_even_after_revocation() {
    let s = setup();
    let first = Address::generate(&s.env);
    let second = Address::generate(&s.env);
    let person = hash(&s.env);
    let exp = now(&s) + DAY;
    let h = hash(&s.env);
    assert_eq!(s.reg.nullifier_owner(&person), None);
    s.reg
        .record_credential(&s.issuer, &first, &h, &LEVEL_BANK_VERIFIED, &exp, &person);
    assert_eq!(s.reg.nullifier_owner(&person), Some(first.clone()));

    let again = || {
        s.reg.try_record_credential(
            &s.issuer,
            &second,
            &hash(&s.env),
            &LEVEL_BANK_VERIFIED,
            &(now(&s) + DAY),
            &person,
        )
    };
    assert_eq!(again(), Err(Ok(Error::DuplicateIdentity)));
    s.reg.revoke(&s.issuer, &first, &h);
    assert_eq!(again(), Err(Ok(Error::DuplicateIdentity)));
    s.env.ledger().with_mut(|l| l.timestamp = exp + 1);
    assert_eq!(again(), Err(Ok(Error::DuplicateIdentity)));
    // Nor through another issuer.
    let other_issuer = Address::generate(&s.env);
    s.reg.register_issuer(&other_issuer);
    assert_eq!(
        s.reg.try_record_credential(
            &other_issuer,
            &second,
            &hash(&s.env),
            &LEVEL_BANK_VERIFIED,
            &(now(&s) + DAY),
            &person
        ),
        Err(Ok(Error::DuplicateIdentity))
    );
    assert!(!s.reg.is_verified(&second));
    assert_eq!(s.reg.get_credential(&second), None);
}

#[test]
fn the_same_wallet_can_renew_with_its_nullifier() {
    let s = setup();
    let subject = Address::generate(&s.env);
    let person = hash(&s.env);
    for days in [1, 30] {
        s.reg.record_credential(
            &s.issuer,
            &subject,
            &hash(&s.env),
            &LEVEL_BANK_VERIFIED,
            &(now(&s) + days * DAY),
            &person,
        );
    }
    s.env.ledger().with_mut(|l| l.timestamp += 10 * DAY);
    assert!(s.reg.is_verified(&subject));
}

#[test]
fn levels_are_enforced() {
    let s = setup();
    let subject = Address::generate(&s.env);
    let exp = now(&s) + DAY;
    assert_eq!(
        s.reg
            .try_record_credential(&s.issuer, &subject, &hash(&s.env), &2, &exp, &hash(&s.env)),
        Err(Ok(Error::InvalidLevel))
    );
    // A credential below bank-verified does not count as verified.
    s.reg
        .record_credential(&s.issuer, &subject, &hash(&s.env), &LEVEL_NONE, &exp, &hash(&s.env));
    assert!(!s.reg.is_verified(&subject));
    assert!(s.reg.meets_level(&subject, &LEVEL_NONE));
    assert!(!s.reg.meets_level(&subject, &LEVEL_BANK_VERIFIED));

    s.reg.record_credential(
        &s.issuer,
        &subject,
        &hash(&s.env),
        &LEVEL_BANK_VERIFIED,
        &exp,
        &hash(&s.env),
    );
    assert!(s.reg.is_verified(&subject));
    assert!(s.reg.meets_level(&subject, &LEVEL_BANK_VERIFIED));
    // No credential reaches a level that does not exist.
    assert!(!s.reg.meets_level(&subject, &2));
}
