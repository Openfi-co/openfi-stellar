#![cfg(test)]

use super::*;
use ed25519_dalek::{Signer, SigningKey};
use soroban_sdk::{
    auth::ContractContext,
    testutils::{Address as _, BytesN as _, Ledger},
    vec, IntoVal,
};
use registry::{CredentialRegistry, CredentialRegistryClient};

const USDC: i128 = 10_000_000; // 7 decimals
const DAY: u64 = 86_400;
const T0: u64 = 1_000_000;

struct Setup {
    env: Env,
    account: Address,
    client: AllowanceAccountClient<'static>,
    token: Address,
    payee: Address,
    agent: SigningKey,
    mandate_id: u64,
    registry: CredentialRegistryClient<'static>,
    issuer: Address,
    owner: Address,
    cred: BytesN<32>,
}

/// A Credential Registry with one issuer that has verified `owner`.
fn verified_registry(
    env: &Env,
    owner: &Address,
) -> (CredentialRegistryClient<'static>, Address, BytesN<32>) {
    let admin = Address::generate(env);
    let issuer = Address::generate(env);
    let id = env.register(CredentialRegistry, (admin,));
    let reg = CredentialRegistryClient::new(env, &id);
    reg.register_issuer(&issuer);
    let cred = BytesN::random(env);
    reg.record_credential(&issuer, owner, &cred, &1, &(T0 + 365 * DAY), &BytesN::random(env));
    (reg, issuer, cred)
}

/// $50/day mandate, 30-day expiry, one allowed payee.
fn setup() -> Setup {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(T0);

    let owner = Address::generate(&env);
    let (registry, issuer, cred) = verified_registry(&env, &owner);
    let account = env.register(AllowanceAccount, (owner.clone(), registry.address.clone()));
    let client = AllowanceAccountClient::new(&env, &account);
    let token = env
        .register_stellar_asset_contract_v2(Address::generate(&env))
        .address();
    let payee = Address::generate(&env);
    let agent = SigningKey::from_bytes(&[7u8; 32]);

    let mandate_id = client.create_mandate(
        &BytesN::from_array(&env, agent.verifying_key().as_bytes()),
        &token,
        &(50 * USDC),
        &DAY,
        &(T0 + 30 * DAY),
        &vec![&env, payee.clone()],
    );

    Setup {
        env,
        account,
        client,
        token,
        payee,
        agent,
        mandate_id,
        registry,
        issuer,
        owner,
        cred,
    }
}

impl Setup {
    /// Run `__check_auth` for `token.transfer(account, to, amount)` signed by `key`.
    fn pay(&self, key: &SigningKey, to: &Address, amount: i128) -> Result<(), Error> {
        let env = &self.env;
        let payload = BytesN::<32>::random(env);
        let sig = SessionSignature {
            public_key: BytesN::from_array(env, key.verifying_key().as_bytes()),
            signature: BytesN::from_array(env, &key.sign(&payload.to_array()).to_bytes()),
        };
        let ctx = vec![
            env,
            Context::Contract(ContractContext {
                contract: self.token.clone(),
                fn_name: symbol_short!("transfer"),
                args: (self.account.clone(), to.clone(), amount).into_val(env),
            }),
        ];
        match env.try_invoke_contract_check_auth::<Error>(
            &self.account,
            &payload,
            sig.into_val(env),
            &ctx,
        ) {
            Ok(()) => Ok(()),
            Err(Ok(e)) => Err(e),
            Err(Err(e)) => panic!("host error: {e:?}"),
        }
    }
}

#[test]
fn in_cap_transfer_passes() {
    let s = setup();
    assert_eq!(s.pay(&s.agent, &s.payee, 30 * USDC), Ok(()));
    assert_eq!(s.client.remaining(&s.mandate_id), 20 * USDC);
}

#[test]
fn over_cap_transfer_rejected() {
    let s = setup();
    assert_eq!(s.pay(&s.agent, &s.payee, 30 * USDC), Ok(()));
    assert_eq!(s.pay(&s.agent, &s.payee, 30 * USDC), Err(Error::CapExceeded));
    // The rejected attempt consumed nothing.
    assert_eq!(s.client.remaining(&s.mandate_id), 20 * USDC);
}

#[test]
fn expired_mandate_rejected() {
    let s = setup();
    s.env.ledger().set_timestamp(T0 + 30 * DAY);
    assert_eq!(s.pay(&s.agent, &s.payee, USDC), Err(Error::MandateExpired));
}

#[test]
fn revoked_mandate_rejected() {
    let s = setup();
    s.client.revoke_mandate(&s.mandate_id);
    assert_eq!(s.pay(&s.agent, &s.payee, USDC), Err(Error::MandateRevoked));
    assert_eq!(s.client.remaining(&s.mandate_id), 0);
}

#[test]
fn cap_resets_next_epoch() {
    let s = setup();
    assert_eq!(s.pay(&s.agent, &s.payee, 50 * USDC), Ok(()));
    assert_eq!(s.pay(&s.agent, &s.payee, USDC), Err(Error::CapExceeded));
    s.env.ledger().set_timestamp(T0 + DAY);
    assert_eq!(s.pay(&s.agent, &s.payee, 50 * USDC), Ok(()));
}

#[test]
fn destination_not_allowlisted_rejected() {
    let s = setup();
    let stranger = Address::generate(&s.env);
    assert_eq!(s.pay(&s.agent, &stranger, USDC), Err(Error::DestinationNotAllowed));
}

#[test]
fn unknown_session_key_rejected() {
    let s = setup();
    let other = SigningKey::from_bytes(&[9u8; 32]);
    assert_eq!(s.pay(&other, &s.payee, USDC), Err(Error::UnknownSessionKey));
}

#[test]
fn unverified_owner_cannot_create_mandate() {
    let s = setup();
    let env = &s.env;
    let fresh_owner = Address::generate(env);
    // Same Registry, but nobody recorded a credential for this owner.
    let acct = env.register(AllowanceAccount, (fresh_owner, s.registry.address.clone()));
    let c = AllowanceAccountClient::new(env, &acct);
    let res = c.try_create_mandate(
        &BytesN::random(env),
        &s.token,
        &(50 * USDC),
        &DAY,
        &(T0 + DAY),
        &vec![env, s.payee.clone()],
    );
    assert_eq!(res, Err(Ok(Error::NotVerified)));
}

#[test]
fn revoked_credential_blocks_the_mandate() {
    let s = setup();
    assert_eq!(s.pay(&s.agent, &s.payee, USDC), Ok(()));

    s.registry.revoke(&s.issuer, &s.owner, &s.cred);
    assert_eq!(s.pay(&s.agent, &s.payee, USDC), Err(Error::NotVerified));
    assert_eq!(s.client.remaining(&s.mandate_id), 0);
    let res = s.client.try_create_mandate(
        &BytesN::random(&s.env),
        &s.token,
        &(50 * USDC),
        &DAY,
        &(T0 + DAY),
        &vec![&s.env, s.payee.clone()],
    );
    assert_eq!(res, Err(Ok(Error::NotVerified)));

    // A newly issued credential lets the existing mandate spend again.
    s.registry
        .record_credential(&s.issuer, &s.owner, &BytesN::random(&s.env), &1, &(T0 + 365 * DAY), &BytesN::random(&s.env));
    assert_eq!(s.pay(&s.agent, &s.payee, USDC), Ok(()));
}

#[test]
fn expired_credential_blocks_the_mandate() {
    let s = setup();
    s.registry
        .record_credential(&s.issuer, &s.owner, &BytesN::random(&s.env), &1, &(T0 + DAY), &BytesN::random(&s.env));
    s.env.ledger().set_timestamp(T0 + DAY);
    assert_eq!(s.pay(&s.agent, &s.payee, USDC), Err(Error::NotVerified));
}

#[test]
fn removed_issuer_blocks_the_mandate() {
    let s = setup();
    s.registry.remove_issuer(&s.issuer);
    assert_eq!(s.pay(&s.agent, &s.payee, USDC), Err(Error::NotVerified));
}
