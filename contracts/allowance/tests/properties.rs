//! Property tests: random operation sequences, checked against the model in
//! `model/mod.rs`. More cases: `PROPTEST_CASES=5000 cargo test -p allowance`.
mod model;

use proptest::{prelude::*, test_runner::TestRunner};
use std::sync::Mutex;

const THREADS: u32 = 4;

#[test]
fn contract_agrees_with_the_model() {
    let cases = std::env::var("PROPTEST_CASES").ok().and_then(|c| c.parse().ok());
    let config = ProptestConfig {
        cases: cases.unwrap_or(512) / THREADS,
        failure_persistence: None,
        ..ProptestConfig::default()
    };
    let seen = Mutex::new(model::Outcomes::new());
    std::thread::scope(|scope| {
        for _ in 0..THREADS {
            scope.spawn(|| {
                let ops = proptest::collection::vec(any::<[u8; model::OP_BYTES]>(), 1..160);
                TestRunner::new(config.clone())
                    .run(&ops, |ops| {
                        let outcomes = model::run(&ops.concat());
                        let mut seen = seen.lock().unwrap();
                        for (outcome, n) in outcomes {
                            *seen.entry(outcome).or_default() += n;
                        }
                        Ok(())
                    })
                    .unwrap();
            });
        }
    });

    // Random tests prove nothing about a rule they never reach.
    let seen = seen.into_inner().unwrap();
    println!("{seen:#?}");
    for outcome in [
        "Ok(())",
        "Err(InvalidAmount)",
        "Err(DestinationNotAllowed)",
        "Err(PerPaymentCapExceeded)",
        "Err(CapExceeded)",
        "Err(DestinationCapExceeded)",
        "Err(SessionCapExceeded)",
        "Err(TotalCapExceeded)",
        "Err(SessionKeyRevoked)",
        "Err(SessionKeyExpired)",
        "Err(MandateRevoked)",
        "Err(MandateExpired)",
        "Err(NotVerified)",
    ] {
        assert!(seen.contains_key(outcome), "never reached {outcome}: {seen:?}");
    }
}
