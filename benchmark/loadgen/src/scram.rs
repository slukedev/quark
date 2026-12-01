//! The client side of SCRAM (RFC 5802, RFC 7677), with the salted-password cache real chat
//! apps keep between sign-ins (Conversations, Monal and Dino all do). A cache hit is the
//! realistic case; a miss is timed so it can be left out of the server's sign-in time.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use base64::engine::general_purpose::{STANDARD as B64, STANDARD_NO_PAD};
use base64::Engine;
use hmac::{Hmac, Mac};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};

fn cache() -> &'static Mutex<HashMap<String, Vec<u8>>> {
    static C: OnceLock<Mutex<HashMap<String, Vec<u8>>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

pub fn nonce() -> String {
    let bytes: Vec<u8> = (0..18).map(|_| crate::stats::fast_rand(256) as u8).collect();
    STANDARD_NO_PAD.encode(bytes)
}

pub fn client_first_bare(user: &str, cnonce: &str) -> String {
    format!("n={},r={cnonce}", user.replace('=', "=3D").replace(',', "=2C"))
}

fn hmac(mech: &str, key: &[u8], msg: &[u8]) -> Result<Vec<u8>> {
    Ok(match mech {
        "SCRAM-SHA-1" => {
            let mut m = Hmac::<Sha1>::new_from_slice(key)?;
            m.update(msg);
            m.finalize().into_bytes().to_vec()
        }
        "SCRAM-SHA-512" => {
            let mut m = Hmac::<Sha512>::new_from_slice(key)?;
            m.update(msg);
            m.finalize().into_bytes().to_vec()
        }
        _ => {
            let mut m = Hmac::<Sha256>::new_from_slice(key)?;
            m.update(msg);
            m.finalize().into_bytes().to_vec()
        }
    })
}

fn hash(mech: &str, data: &[u8]) -> Vec<u8> {
    match mech {
        "SCRAM-SHA-1" => Sha1::digest(data).to_vec(),
        "SCRAM-SHA-512" => Sha512::digest(data).to_vec(),
        _ => Sha256::digest(data).to_vec(),
    }
}

fn salted_password(mech: &str, password: &str, salt: &[u8], iterations: u32) -> Vec<u8> {
    let p = password.as_bytes();
    match mech {
        "SCRAM-SHA-1" => pbkdf2::pbkdf2_hmac_array::<Sha1, 20>(p, salt, iterations).to_vec(),
        "SCRAM-SHA-512" => pbkdf2::pbkdf2_hmac_array::<Sha512, 64>(p, salt, iterations).to_vec(),
        _ => pbkdf2::pbkdf2_hmac_array::<Sha256, 32>(p, salt, iterations).to_vec(),
    }
}

/// The client-final-message for `server_first`, and how long hashing the password took (zero
/// on a cache hit).
pub fn client_final(
    mech: &str,
    user: &str,
    password: &str,
    cnonce: &str,
    first_bare: &str,
    server_first: &str,
) -> Result<(String, Duration)> {
    let (mut nonce, mut salt64, mut iterations) = ("", "", 0u32);
    for part in server_first.split(',') {
        match part.split_at_checked(2) {
            Some(("r=", v)) => nonce = v,
            Some(("s=", v)) => salt64 = v,
            Some(("i=", v)) => iterations = v.parse().unwrap_or(0),
            _ => {}
        }
    }
    if !nonce.starts_with(cnonce) || iterations == 0 {
        bail!("bad server-first-message {server_first:?}");
    }
    let key = format!("{mech}|{user}|{salt64}|{iterations}");
    let cached = cache().lock().ok().and_then(|c| c.get(&key).cloned());
    let (salted, hashed) = match cached {
        Some(s) => (s, Duration::ZERO),
        None => {
            let t = Instant::now();
            let s = salted_password(mech, password, &B64.decode(salt64)?, iterations);
            let took = t.elapsed();
            if let Ok(mut c) = cache().lock() {
                c.insert(key, s.clone());
            }
            (s, took)
        }
    };
    let client_key = hmac(mech, &salted, b"Client Key")?;
    let stored_key = hash(mech, &client_key);
    let without_proof = format!("c=biws,r={nonce}");
    let auth_message = format!("{first_bare},{server_first},{without_proof}");
    let signature = hmac(mech, &stored_key, auth_message.as_bytes())?;
    let proof: Vec<u8> = client_key.iter().zip(&signature).map(|(a, b)| a ^ b).collect();
    Ok((format!("{without_proof},p={}", B64.encode(proof)), hashed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scram_sha_256_should_match_rfc_7677() {
        let first_bare = client_first_bare("user", "rOprNGfwEbeRWgbNEkqO");
        let server_first = "r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096";
        let (msg, _) = client_final("SCRAM-SHA-256", "user", "pencil", "rOprNGfwEbeRWgbNEkqO", &first_bare, server_first).unwrap();
        assert_eq!(msg, "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ=");
    }

    #[test]
    fn scram_sha_1_should_match_rfc_5802() {
        let first_bare = client_first_bare("user", "fyko+d2lbbFgONRv9qkxdawL");
        let server_first = "r=fyko+d2lbbFgONRv9qkxdawL3rfcNHYJY1ZVvWVs7j,s=QSXCR+Q6sek8bf92,i=4096";
        let (msg, _) = client_final("SCRAM-SHA-1", "user", "pencil", "fyko+d2lbbFgONRv9qkxdawL", &first_bare, server_first).unwrap();
        assert_eq!(msg, "c=biws,r=fyko+d2lbbFgONRv9qkxdawL3rfcNHYJY1ZVvWVs7j,p=v0X8v3Bz2T0CJGbJQyF0X+HI4Ts=");
    }

    #[test]
    fn a_second_sign_in_with_the_same_salt_should_hit_the_cache() {
        let first_bare = client_first_bare("cacheuser", "abc");
        let sf = "r=abcdef,s=QSXCR+Q6sek8bf92,i=4096";
        let (_, first) = client_final("SCRAM-SHA-1", "cacheuser", "pw", "abc", &first_bare, sf).unwrap();
        let (_, second) = client_final("SCRAM-SHA-1", "cacheuser", "pw", "abc", &first_bare, sf).unwrap();
        assert!(first > Duration::ZERO);
        assert_eq!(second, Duration::ZERO);
    }

    #[test]
    fn a_server_nonce_that_drops_ours_should_be_refused() {
        let r = client_final("SCRAM-SHA-1", "u", "p", "mine", "n=u,r=mine", "r=theirs,s=QSXCR+Q6sek8bf92,i=4096");
        assert!(r.is_err());
    }
}
