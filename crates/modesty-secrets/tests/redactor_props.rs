//! Randomized property tests for secret redaction.
//!
//! 600 generated cases register random secrets (6..64 chars across plain
//! ASCII, base64, token, and hex shapes), embed them in UTF-8/JSON/shell
//! wrappers, and verify scrubbed output never contains any registered secret.
//! Clean strings must take the zero-allocation borrowed path.

use modesty_secrets::SecretRedactor;
use std::borrow::Cow;

struct Rng {
    state: u64,
}

impl Rng {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n.max(1)
    }
}

fn random_secret(rng: &mut Rng) -> String {
    let alphabet: &[u8] = match rng.below(4) {
        0 => b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_-!@#$%^&*()",
        1 => b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/=",
        2 => b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
        _ => b"0123456789abcdef",
    };
    let len = 6 + rng.below(59) as usize;
    let shape = rng.below(4);
    let mut out = String::new();
    if shape == 2 {
        out.push_str("sk-");
    } else if shape == 3 {
        out.push_str("ghp_");
    }
    while out.len() < len {
        let idx = rng.below(alphabet.len() as u64) as usize;
        out.push(alphabet[idx] as char);
    }
    // Ensure the registered literal is at least 6 bytes even with short prefixes.
    while out.len() < 6 {
        out.push('x');
    }
    out
}

fn random_filler(rng: &mut Rng) -> String {
    let fillers = [
        "plain text ",
        "{\"auth\":\"",
        "\",\"retry\":3}",
        "; export TOKEN=",
        " --token ",
        "\n",
        " echo '",
        "' && true",
        " \u{00fc}\u{00f1}\u{00ee} ",
        "\"",
        "\\\"",
        " | tee /tmp/log",
        "\t",
        "caf\u{00e9} \u{1f600} ",
    ];
    fillers[rng.below(fillers.len() as u64) as usize].to_string()
}

fn valid_clean_text(literals: &[String], rng: &mut Rng) -> String {
    let alphabet: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789 ,.";
    loop {
        let len = 4 + rng.below(120) as usize;
        let mut s = String::new();
        for _ in 0..len {
            s.push(alphabet[rng.below(alphabet.len() as u64) as usize] as char);
        }
        if !literals.iter().any(|lit| s.contains(lit.as_str())) {
            return s;
        }
    }
}

#[test]
fn redactor_never_leaks_registered_secrets_in_mixed_contexts() {
    let mut rng = Rng::new(0x5EC2_E75F_0001);

    for case in 0..600u64 {
        let secret_count = 1 + rng.below(5) as usize;
        let mut secrets: Vec<String> = Vec::new();
        for _ in 0..secret_count {
            let s = random_secret(&mut rng);
            if !secrets.iter().any(|x| x == &s) {
                secrets.push(s);
            }
        }
        if secrets.is_empty() {
            secrets.push(random_secret(&mut rng));
        }

        let redactor = if case % 2 == 0 {
            SecretRedactor::new(secrets.clone())
        } else {
            let mut r = SecretRedactor::default_patterns();
            for s in &secrets {
                r.add_literal(s);
            }
            r
        };

        // Build a mixed UTF-8 / JSON / shell string with one to three
        // occurrences of each secret, plus random surrounding noise.
        let mut input = String::new();
        for _ in 0..rng.below(5) {
            input.push_str(&random_filler(&mut rng));
        }
        for secret in &secrets {
            let occurrences = 1 + rng.below(3);
            for _ in 0..occurrences {
                input.push_str(&random_filler(&mut rng));
                input.push_str(secret);
                input.push_str(&random_filler(&mut rng));
            }
        }
        for _ in 0..rng.below(4) {
            input.push_str(&random_filler(&mut rng));
        }

        let scrubbed = redactor.scrub(&input);
        let cow = redactor.scrub_cow(&input);
        assert_eq!(
            cow.as_ref(),
            scrubbed.as_str(),
            "case {case}: scrub paths differ"
        );
        for secret in &secrets {
            assert!(
                !scrubbed.contains(secret.as_str()),
                "case {case}: registered secret leaked after scrub"
            );
            assert!(
                input.contains(secret.as_str()),
                "case {case}: test input should contain the secret"
            );
        }
        assert!(
            scrubbed.contains("[REDACTED]"),
            "case {case}: expected at least one replacement marker"
        );
        assert_ne!(
            scrubbed, input,
            "case {case}: redaction should change an input containing secrets"
        );
    }
}

#[test]
fn clean_strings_take_borrowed_unmodified_path() {
    let mut rng = Rng::new(0x5EC2_E75F_0002);
    let redactor = SecretRedactor::default_patterns();

    for case in 0..600u64 {
        let clean = valid_clean_text(&[], &mut rng);
        let out = redactor.scrub_cow(&clean);
        assert!(
            matches!(out, Cow::Borrowed(_)),
            "case {case}: clean string did not take borrowed path"
        );
        assert_eq!(
            out.as_ref(),
            clean.as_str(),
            "case {case}: clean text modified"
        );
        assert_eq!(redactor.scrub(&clean), clean);
    }

    // With registered literals that do not occur, the borrowed path is kept.
    for case in 0..300u64 {
        let mut secrets = Vec::new();
        for _ in 0..3 {
            secrets.push(random_secret(&mut rng));
        }
        let redactor = SecretRedactor::new(secrets.clone());
        let clean = valid_clean_text(&secrets, &mut rng);
        let out = redactor.scrub_cow(&clean);
        assert!(
            matches!(out, Cow::Borrowed(_)),
            "case {case}: clean string with unrelated literals was reallocated"
        );
        assert_eq!(out.as_ref(), clean.as_str());
    }

    // Empty input is borrowed and unchanged.
    let empty = redactor.scrub_cow("");
    assert!(matches!(empty, Cow::Borrowed("")));
}
