//! The key broker's certificates: its own certificate authority (an ECDSA P-256 key in Polybius's keys, never shown,
//! and its certificate, which the containers trust), and a certificate for each host it speaks for, signed by it, made
//! when the broker starts. X.509 written in DER here (the few fields a TLS client checks), signed with `ring`.

use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair},
};

/// A key and its certificate, in DER.
pub struct Issued {
    /// The key, PKCS#8.
    pub key: Vec<u8>,
    /// The certificate.
    pub cert: Vec<u8>,
}

// DER, the parts used.

fn len(n: usize) -> Vec<u8> {
    if n < 0x80 {
        vec![n as u8]
    } else {
        let bytes: Vec<u8> = n.to_be_bytes().iter().copied().skip_while(|b| *b == 0).collect();
        let mut out = vec![0x80 | bytes.len() as u8];
        out.extend(bytes);
        out
    }
}

fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    out.extend(len(content.len()));
    out.extend_from_slice(content);
    out
}

fn seq(parts: &[Vec<u8>]) -> Vec<u8> {
    tlv(0x30, &parts.concat())
}

fn oid(arcs: &[u64]) -> Vec<u8> {
    let mut body = vec![(arcs[0] * 40 + arcs[1]) as u8];
    for arc in &arcs[2..] {
        let mut chunk = vec![(arc & 0x7f) as u8];
        let mut rest = arc >> 7;
        while rest > 0 {
            chunk.push(0x80 | (rest & 0x7f) as u8);
            rest >>= 7;
        }
        chunk.reverse();
        body.extend(chunk);
    }
    tlv(0x06, &body)
}

/// A positive INTEGER from big-endian bytes.
fn integer(bytes: &[u8]) -> Vec<u8> {
    let trimmed: Vec<u8> = bytes.iter().copied().skip_while(|b| *b == 0).collect();
    let mut body = if trimmed.is_empty() { vec![0] } else { trimmed };
    if body[0] & 0x80 != 0 {
        body.insert(0, 0);
    }
    tlv(0x02, &body)
}

fn bit_string(bytes: &[u8]) -> Vec<u8> {
    let mut body = vec![0];
    body.extend_from_slice(bytes);
    tlv(0x03, &body)
}

fn octets(bytes: &[u8]) -> Vec<u8> {
    tlv(0x04, bytes)
}

fn utf8(text: &str) -> Vec<u8> {
    tlv(0x0c, text.as_bytes())
}

/// A GeneralizedTime from Unix seconds.
fn time(at: i64) -> Vec<u8> {
    let days = at.div_euclid(86_400);
    let secs = at.rem_euclid(86_400);
    // (Days to a civil date: Howard Hinnant's algorithm.)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let text = format!("{year:04}{month:02}{day:02}{:02}{:02}{:02}Z", secs / 3600, secs % 3600 / 60, secs % 60);
    tlv(0x18, text.as_bytes())
}

fn name(common: &str) -> Vec<u8> {
    seq(&[tlv(0x31, &seq(&[oid(&[2, 5, 4, 3]), utf8(common)]))])
}

fn extension(id: &[u64], critical: bool, value: Vec<u8>) -> Vec<u8> {
    let mut parts = vec![oid(id)];
    if critical {
        parts.push(tlv(0x01, &[0xff]));
    }
    parts.push(octets(&value));
    seq(&parts)
}

/// ecdsa-with-SHA256.
fn signed_with() -> Vec<u8> {
    seq(&[oid(&[1, 2, 840, 10045, 4, 3, 2])])
}

fn public_key_info(public: &[u8]) -> Vec<u8> {
    seq(&[seq(&[oid(&[1, 2, 840, 10045, 2, 1]), oid(&[1, 2, 840, 10045, 3, 1, 7])]), bit_string(public)])
}

fn random_serial() -> Result<Vec<u8>, String> {
    let mut serial = [0_u8; 16];
    ring::rand::SecureRandom::fill(&SystemRandom::new(), &mut serial).map_err(|_| "no randomness".to_owned())?;
    serial[0] &= 0x7f;
    Ok(integer(&serial))
}

/// A new key (PKCS#8) and the pair to sign with.
fn new_key() -> Result<(Vec<u8>, EcdsaKeyPair), String> {
    let random = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &random).map_err(|_| "no key".to_owned())?;
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &random)
        .map_err(|_| "no key".to_owned())?;
    Ok((pkcs8.as_ref().to_vec(), pair))
}

/// Signs a TBSCertificate with `issuer`: the whole certificate.
fn sign(tbs: Vec<u8>, issuer: &EcdsaKeyPair) -> Result<Vec<u8>, String> {
    let signature = issuer.sign(&SystemRandom::new(), &tbs).map_err(|_| "could not sign".to_owned())?;
    Ok(seq(&[tbs, signed_with(), bit_string(signature.as_ref())]))
}

/// The broker's certificate authority: `name` its common name, valid ten years from `now` (Unix seconds).
pub fn authority(common: &str, now: i64) -> Result<Issued, String> {
    let (key, pair) = new_key()?;
    let constraints = extension(&[2, 5, 29, 19], true, seq(&[tlv(0x01, &[0xff]), integer(&[0])]));
    // keyCertSign and cRLSign.
    let usage = extension(&[2, 5, 29, 15], true, tlv(0x03, &[0x01, 0x06]));
    let tbs = seq(&[
        tlv(0xa0, &integer(&[2])),
        random_serial()?,
        signed_with(),
        name(common),
        seq(&[time(now - 3600), time(now + 10 * 365 * 86_400)]),
        name(common),
        public_key_info(pair.public_key().as_ref()),
        tlv(0xa3, &seq(&[constraints, usage])),
    ]);
    Ok(Issued { key, cert: sign(tbs, &pair)? })
}

/// A certificate for `host`, signed by `authority` (its key, PKCS#8, and certificate's common name `issuer`), valid a
/// year from `now`.
pub fn for_host(host: &str, authority_key: &[u8], issuer: &str, now: i64) -> Result<Issued, String> {
    let signer = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, authority_key, &SystemRandom::new())
        .map_err(|_| "the authority's key could not be read".to_owned())?;
    let (key, pair) = new_key()?;
    let names = extension(&[2, 5, 29, 17], false, seq(&[tlv(0x82, host.as_bytes())]));
    let constraints = extension(&[2, 5, 29, 19], true, seq(&[]));
    // digitalSignature.
    let usage = extension(&[2, 5, 29, 15], true, tlv(0x03, &[0x07, 0x80]));
    let server = extension(&[2, 5, 29, 37], false, seq(&[oid(&[1, 3, 6, 1, 5, 5, 7, 3, 1])]));
    let tbs = seq(&[
        tlv(0xa0, &integer(&[2])),
        random_serial()?,
        signed_with(),
        name(issuer),
        seq(&[time(now - 3600), time(now + 365 * 86_400)]),
        name(host),
        public_key_info(pair.public_key().as_ref()),
        tlv(0xa3, &seq(&[names, constraints, usage, server])),
    ]);
    Ok(Issued { key, cert: sign(tbs, &signer)? })
}

/// A certificate as PEM.
pub fn pem(der: &[u8]) -> String {
    use base64::Engine;
    let text = base64::engine::general_purpose::STANDARD.encode(der);
    let lines: Vec<&str> = text.as_bytes().chunks(64).map(|c| std::str::from_utf8(c).unwrap_or_default()).collect();
    format!("-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n", lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_are_written_as_x509_says() {
        assert_eq!(time(0), tlv(0x18, b"19700101000000Z"));
        assert_eq!(time(1_796_083_200), tlv(0x18, b"20261201000000Z"));
        assert_eq!(time(951_827_696), tlv(0x18, b"20000229123456Z"));
        assert_eq!(len(200), vec![0x81, 200]);
        assert_eq!(len(300), vec![0x82, 1, 44]);
        assert_eq!(oid(&[1, 2, 840, 10045, 2, 1]), vec![0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01]);
    }
}
