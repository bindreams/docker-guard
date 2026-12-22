//! Loading a policy: no input panics.
#![no_main]

use docker_guard::policy::Policy;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: &[u8]| {
    if let Ok(yaml) = std::str::from_utf8(input) {
        let _ = Policy::parse(yaml);
    }
});
