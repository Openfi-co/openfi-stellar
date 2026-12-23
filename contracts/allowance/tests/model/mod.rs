//! Runs a random sequence of operations against the real contract and a
//! reference model, and fails if they ever disagree.
//!
//! The model shares no code with the contract and works differently: it keeps
//! a list of every accepted payment and adds up the ones a limit covers, where
//! the contract keeps running counters that it resets.
//!
//! Used by the property tests (`tests/properties.rs`) and the fuzz target
//! (`fuzz/fuzz_targets/mandate.rs`).
use allowance::{
    AllowanceAccount, AllowanceAccountClient, DestinationLimit, Error, SessionLimit,
    SessionSignature, SessionTerms, Terms, TokenLimit,
};
use ed25519_dalek::{Signer, SigningKey};
use registry::{CredentialRegistry, CredentialRegistryClient};
use soroban_sdk::{
    auth::{Context, ContractContext},
    symbol_short,
    testutils::{Address as _, EnvTestConfig, Ledger},
    Address, BytesN, Env, IntoVal, Vec as SVec,
};

pub const OP_BYTES: usize = 6;
const KEYS: usize = 3;
const EPOCH: u64 = 1_000;
const START: u64 = 5_000_000;
const EXPIRES: u64 = START + 6 * EPOCH + 137;
const KEY_EXPIRES: [u64; KEYS] = [EXPIRES + 1, START + 3 * EPOCH + 1, EXPIRES];

// Small numbers, so that random amounts land on and around every limit.
/// Token -> (per payment, per epoch, total).
const TOKENS: [(i128, i128, i128); 2] = [(40, 100, 260), (60, 60, 150)];
/// (destination, token, per epoch). Destination 2 is listed for neither.
const DESTS: [(usize, usize, i128); 3] = [(0, 0, 70), (1, 0, 45), (0, 1, 50)];
/// Key -> token -> per epoch. None: the key has no limit for that token.
const KEY_CAPS: [[Option<i128>; 2]; KEYS] =
    [[Some(100), Some(60)], [Some(30), None], [Some(55), Some(20)]];

#[derive(Clone, Copy, Debug)]
struct Payment {
    at: u64,
    key: usize,
    token: usize,
    dest: usize,
    amount: i128,
}

struct Model {
    now: u64,
    paid: Vec<Payment>,
    mandate_revoked: bool,
    key_revoked: [bool; KEYS],
    owner_verified: bool,
}

impl Model {
    fn decide(&self, batch: &[Payment]) -> Result<(), Error> {
        let key = batch[0].key;
        if self.mandate_revoked {
            return Err(Error::MandateRevoked);
        }
        if self.now >= EXPIRES {
            return Err(Error::MandateExpired);
        }
        if self.key_revoked[key] {
            return Err(Error::SessionKeyRevoked);
        }
        if self.now >= KEY_EXPIRES[key] {
            return Err(Error::SessionKeyExpired);
        }
        if !self.owner_verified {
            return Err(Error::NotVerified);
        }
        for i in 0..batch.len() {
            self.fits(&batch[..i], &batch[i])?;
        }
        Ok(())
    }

    fn fits(&self, before: &[Payment], p: &Payment) -> Result<(), Error> {
        if p.amount <= 0 {
            return Err(Error::InvalidAmount);
        }
        let Some((_, _, dest_cap)) = DESTS.iter().find(|d| d.0 == p.dest && d.1 == p.token) else {
            return Err(Error::DestinationNotAllowed);
        };
        let (per_payment, per_epoch, total) = TOKENS[p.token];
        let epoch = |t: u64| (t - START) / EPOCH;
        // What `p` would bring the sum of matching payments to.
        let sum = |matches: &dyn Fn(&Payment) -> bool| -> i128 {
            let all = self.paid.iter().chain(before);
            all.filter(|q| q.token == p.token && matches(q))
                .map(|q| q.amount)
                .sum::<i128>()
                + p.amount
        };
        let this_epoch = |q: &Payment| epoch(q.at) == epoch(p.at);
        if p.amount > per_payment {
            Err(Error::PerPaymentCapExceeded)
        } else if sum(&this_epoch) > per_epoch {
            Err(Error::CapExceeded)
        } else if sum(&|q| this_epoch(q) && q.dest == p.dest) > *dest_cap {
            Err(Error::DestinationCapExceeded)
        } else if sum(&|q| this_epoch(q) && q.key == p.key) > KEY_CAPS[p.key][p.token].unwrap_or(0) {
            Err(Error::SessionCapExceeded)
        } else if sum(&|_| true) > total {
            Err(Error::TotalCapExceeded)
        } else {
            Ok(())
        }
    }
}

/// How often each outcome happened, to check that the tests reach them all.
pub type Outcomes = std::collections::BTreeMap<String, u32>;

/// Run the operations encoded in `data`, `OP_BYTES` each. Panics if the
/// contract and the model disagree.
pub fn run(data: &[u8]) -> Outcomes {
    let env = Env::new_with_config(EnvTestConfig {
        capture_snapshot_at_drop: false,
        ..Default::default()
    });
    env.mock_all_auths();
    env.cost_estimate().budget().reset_unlimited();
    env.ledger().set_timestamp(START);

    let owner = Address::generate(&env);
    let issuer = Address::generate(&env);
    let reg_id = env.register(CredentialRegistry, (Address::generate(&env),));
    let reg = CredentialRegistryClient::new(&env, &reg_id);
    reg.register_issuer(&issuer);
    let mut issued = 0u32;
    let person = BytesN::from_array(&env, &[1; 32]);
    let mut verify = || {
        issued += 1;
        let mut h = [0u8; 32];
        h[..4].copy_from_slice(&issued.to_be_bytes());
        let h = BytesN::from_array(&env, &h);
        reg.record_credential(&issuer, &owner, &h, &1, &u64::MAX, &person);
        h
    };
    let mut credential = verify();

    let account = env.register(AllowanceAccount, (owner.clone(), reg_id));
    let client = AllowanceAccountClient::new(&env, &account);
    let tokens = [Address::generate(&env), Address::generate(&env)];
    let dests: Vec<Address> = (0..3).map(|_| Address::generate(&env)).collect();
    let keys: Vec<SigningKey> = (0..KEYS as u8)
        .map(|i| SigningKey::from_bytes(&[i + 1; 32]))
        .collect();
    let public = |k: usize| BytesN::from_array(&env, keys[k].verifying_key().as_bytes());

    let mut terms = Terms {
        tokens: SVec::new(&env),
        destinations: SVec::new(&env),
        epoch_secs: EPOCH,
        expires_at: EXPIRES,
        payee_level: 0,
    };
    for (token, (per_payment, per_epoch, total)) in tokens.iter().zip(TOKENS) {
        terms.tokens.push_back(TokenLimit {
            token: token.clone(),
            per_payment,
            per_epoch,
            total,
        });
    }
    for (d, t, per_epoch) in DESTS {
        terms.destinations.push_back(DestinationLimit {
            destination: dests[d].clone(),
            token: tokens[t].clone(),
            per_epoch,
        });
    }
    let mut sessions = SVec::new(&env);
    for k in 0..KEYS {
        let mut limits = SVec::new(&env);
        for (t, cap) in KEY_CAPS[k].iter().enumerate() {
            if let Some(per_epoch) = *cap {
                limits.push_back(SessionLimit {
                    token: tokens[t].clone(),
                    per_epoch,
                });
            }
        }
        sessions.push_back(SessionTerms {
            session_key: public(k),
            limits,
            expires_at: KEY_EXPIRES[k],
        });
    }
    let id = client.create_mandate(&terms, &sessions);

    let mut model = Model {
        now: START,
        paid: Vec::new(),
        mandate_revoked: false,
        key_revoked: [false; KEYS],
        owner_verified: true,
    };
    let mut outcomes = Outcomes::new();

    for op in data.chunks_exact(OP_BYTES) {
        let pick = |b: u8, n: usize| b as usize % n;
        match op[0] {
            // Time passes: a little, or up to about one epoch.
            200..=219 => model.now += op[1] as u64,
            220..=235 => model.now += op[1] as u64 * 4,
            // The owner's credential comes back, or goes away.
            236..=249 if !model.owner_verified => {
                credential = verify();
                model.owner_verified = true;
            }
            236..=249 if op[1] < 48 => {
                reg.revoke(&issuer, &owner, &credential);
                model.owner_verified = false;
            }
            250..=252 if op[1] < 48 => {
                let k = pick(op[2], KEYS);
                let first = client.try_revoke_session_key(&public(k)).is_ok();
                assert_eq!(first, !model.key_revoked[k]);
                model.key_revoked[k] = true;
            }
            253..=255 if op[1] < 24 => {
                let first = client.try_revoke_mandate(&id).is_ok();
                assert_eq!(first, !model.mandate_revoked);
                model.mandate_revoked = true;
            }
            // One or two transfers in one authorization.
            b => {
                let key = pick(op[1], KEYS);
                let mut batch = Vec::new();
                for i in 0..1 + (b % 5 == 0) as usize {
                    let (what, amount) = (op[2 + 2 * i], op[3 + 2 * i]);
                    batch.push(Payment {
                        at: model.now,
                        key,
                        token: pick(what, 2),
                        // Mostly listed destinations.
                        dest: [0, 0, 0, 0, 0, 0, 1, 1, 1, 2][pick(what >> 1, 10)],
                        amount: (amount % 48) as i128 - 1,
                    });
                }
                let want = model.decide(&batch);
                let mut contexts = SVec::new(&env);
                for p in &batch {
                    contexts.push_back(Context::Contract(ContractContext {
                        contract: tokens[p.token].clone(),
                        fn_name: symbol_short!("transfer"),
                        args: (account.clone(), dests[p.dest].clone(), p.amount).into_val(&env),
                    }));
                }

                // What `spendable` promises must be exactly what is accepted.
                let one = &batch[0];
                let spendable =
                    client.spendable(&public(key), &tokens[one.token], &dests[one.dest]);
                if batch.len() == 1 && one.amount > 0 {
                    assert_eq!(one.amount <= spendable, want.is_ok(), "spendable {spendable}, {one:?}");
                }

                let payload = [op[5]; 32];
                let sig = SessionSignature {
                    public_key: public(key),
                    signature: BytesN::from_array(&env, &keys[key].sign(&payload).to_bytes()),
                };
                let got = match env.try_invoke_contract_check_auth::<Error>(
                    &account,
                    &BytesN::from_array(&env, &payload),
                    sig.into_val(&env),
                    &contexts,
                ) {
                    Ok(()) => Ok(()),
                    Err(Ok(e)) => Err(e),
                    Err(Err(e)) => panic!("host error: {e:?}"),
                };
                assert_eq!(got, want, "at {} for {batch:?}, after {:?}", model.now, model.paid);
                *outcomes.entry(format!("{got:?}")).or_default() += 1;
                if got.is_ok() {
                    model.paid.extend(batch);
                }
            }
        }
        env.ledger().set_timestamp(model.now);

        // What the contract reports is what the payments add up to.
        let live = !model.mandate_revoked && model.now < EXPIRES && model.owner_verified;
        for (t, (_, per_epoch, total)) in TOKENS.iter().enumerate() {
            let r = client.remaining(&id, &tokens[t]);
            let sum = |f: &dyn Fn(&&Payment) -> bool| -> i128 {
                model.paid.iter().filter(|q| q.token == t).filter(f).map(|q| q.amount).sum()
            };
            let epoch = (model.now - START) / EPOCH;
            let total_left = total - sum(&|_| true);
            let epoch_left = per_epoch - sum(&|q| (q.at - START) / EPOCH == epoch);
            assert!(total_left >= 0 && epoch_left >= 0);
            let want = if live { (epoch_left.min(total_left), total_left) } else { (0, 0) };
            assert_eq!((r.epoch, r.total), want);
        }
    }
    outcomes
}
