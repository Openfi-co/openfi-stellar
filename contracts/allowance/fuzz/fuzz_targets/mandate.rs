//! Coverage-guided fuzzing of the allowance contract against the reference
//! model in `tests/model/mod.rs`.
//!
//!   cd contracts/allowance && cargo +nightly fuzz run mandate -- -max_total_time=60
#![no_main]

#[path = "../../tests/model/mod.rs"]
mod model;

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    model::run(&data[..data.len().min(model::OP_BYTES * 80)]);
});
