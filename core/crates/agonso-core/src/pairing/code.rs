//! Pairing codes: `<nameplate>-<word>-<word>-<word>`, e.g. `482193-amber-tiger-maple`.
//!
//! The *nameplate* selects a mailbox on the rendezvous and is not secret.
//! The whole code is the SPAKE2 password. Three words from a ~250-word list
//! give ~24 bits of entropy: the rendezvous allows exactly one guess per
//! nameplate and the code expires after 10 minutes, so whoever tries to answer
//! a code in place of the controller is right once in 15 million times.
//! (Codes with two words, from earlier versions, are still accepted.)

use anyhow::{Result, bail};
use rand::Rng;

const WORDS: &[&str] = &[
    "acid", "acorn", "agent", "alarm", "album", "alpha", "amber", "angle", "apple", "april",
    "arena", "arrow", "atlas", "audio", "autumn", "avocado", "badge", "bagel", "baker", "bamboo",
    "banjo", "barrel", "basil", "beach", "beacon", "berry", "bison", "blade", "blaze", "bloom",
    "bonus", "boulder", "brave", "bread", "breeze", "brick", "bridge", "bronze", "brook", "bubble",
    "cabin", "cactus", "camel", "candle", "canyon", "cargo", "carrot", "castle", "cedar", "cello",
    "chalk", "cherry", "chess", "cider", "cinema", "circle", "citrus", "clover", "cobalt", "cocoa",
    "comet", "copper", "coral", "cotton", "crane", "crayon", "cricket", "crystal", "cubic",
    "cumin", "daisy", "dance", "delta", "denim", "desert", "diesel", "dingo", "disco", "dolphin",
    "domino", "donut", "dragon", "drift", "drum", "dune", "eagle", "earth", "echo", "eclipse",
    "elbow", "ember", "emerald", "engine", "falcon", "fennel", "fern", "fiber", "fiddle", "figure",
    "flame", "flint", "flute", "forest", "fossil", "frost", "fudge", "galaxy", "garden", "garlic",
    "gecko", "ginger", "glacier", "globe", "granite", "grape", "gravel", "guitar", "hammer",
    "harbor", "hazel", "helium", "heron", "honey", "horizon", "hotel", "husky", "igloo", "indigo",
    "island", "ivory", "jacket", "jade", "jaguar", "jasmine", "jelly", "jet", "jungle", "kayak",
    "kernel", "kettle", "kiwi", "koala", "ladder", "lagoon", "lantern", "laser", "lava", "lemon",
    "lilac", "lime", "linen", "lion", "lizard", "lobster", "lotus", "lunar", "magnet", "mango",
    "maple", "marble", "meadow", "melon", "meteor", "mint", "mirror", "mocha", "monsoon", "moss",
    "mural", "nectar", "needle", "neon", "nickel", "noodle", "nova", "nutmeg", "oasis", "ocean",
    "olive", "onyx", "opal", "orbit", "orchid", "otter", "oxygen", "paddle", "panda", "paper",
    "pearl", "pebble", "pepper", "piano", "pilot", "pine", "pixel", "planet", "plaza", "plum",
    "polar", "pollen", "poppy", "prism", "pumpkin", "puzzle", "quartz", "quill", "rabbit", "radar",
    "radio", "raven", "reef", "ribbon", "river", "robin", "rocket", "ruby", "saffron", "salmon",
    "satin", "sierra", "silver", "sketch", "sonar", "spark", "spice", "spruce", "squid", "stone",
    "storm", "sugar", "summit", "sunset", "tango", "temple", "thunder", "tiger", "timber", "toast",
    "topaz", "tulip", "tundra", "turtle", "velvet", "violet", "walnut", "willow",
];

/// Generate the secret part of a code for a given nameplate.
pub fn generate(nameplate: &str) -> String {
    let mut rng = rand::rng();
    let mut word = || WORDS[rng.random_range(0..WORDS.len())];
    format!("{nameplate}-{}-{}-{}", word(), word(), word())
}

/// Two words both sides of one pairing derive from its key exchange
/// (`transcript`), shown on both screens. The new machine asks before it
/// joins, with these words: when someone else typed its code first, the
/// user's own controller was turned away ("code already used") and never
/// showed them, so the mismatch is visible before anything is stored.
pub fn check_words(transcript: &[u8; 32]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"agonso/pair-check/v1\0");
    hasher.update(transcript);
    let digest = hasher.finalize();
    let pick = |i: usize| {
        let n = u16::from_be_bytes([digest[i], digest[i + 1]]) as usize;
        WORDS[n % WORDS.len()]
    };
    format!("{} {}", pick(0), pick(2))
}

/// Random 6-digit nameplate (never starting with 0, so it reads well).
/// Six digits, so that holding or burning every nameplate on a rendezvous
/// takes 900 000 connections, not 9 000.
pub fn random_nameplate() -> String {
    rand::rng().random_range(100_000..1_000_000).to_string()
}

/// A parsed, normalized pairing code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingCode {
    pub nameplate: String,
    /// The full normalized code; this is the PAKE password.
    pub full: String,
}

/// Parse user input such as ` 4821 Amber tiger ` into a normalized code.
pub fn parse(input: &str) -> Result<PairingCode> {
    let parts: Vec<String> = input
        .split(|c: char| c == '-' || c.is_whitespace())
        .filter(|p| !p.is_empty())
        .map(|p| p.to_lowercase())
        .collect();
    if parts.len() < 3 {
        bail!("a pairing code looks like 482193-amber-tiger-maple");
    }
    let nameplate = parts[0].clone();
    if !nameplate.chars().all(|c| c.is_ascii_digit()) || !(2..=8).contains(&nameplate.len()) {
        bail!("a pairing code must start with digits, e.g. 482193-amber-tiger-maple");
    }
    Ok(PairingCode {
        nameplate,
        full: parts.join("-"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_and_parse() {
        let code = generate("4821");
        let parsed = parse(&code.to_uppercase().replace('-', "  ")).unwrap();
        assert_eq!(parsed.nameplate, "4821");
        assert_eq!(parsed.full, code);
        assert_eq!(code.split('-').count(), 4);
        assert!(parse("482193-amber-tiger-maple").is_ok());
        assert!(parse("amber-tiger").is_err());
        assert!(parse("12a-amber-tiger").is_err());
    }

    #[test]
    fn check_words_depend_on_the_exchange() {
        let a = check_words(&[1; 32]);
        assert_eq!(a, check_words(&[1; 32]));
        assert_eq!(a.split(' ').count(), 2);
        assert_ne!(a, check_words(&[2; 32]));
    }

    #[test]
    fn words_are_unique() {
        let mut words = WORDS.to_vec();
        words.sort();
        words.dedup();
        assert_eq!(words.len(), WORDS.len());
    }
}
