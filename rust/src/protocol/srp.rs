//! SRP-6a client for HAP pairing (RFC 5054 3072-bit group, SHA-512).

use crate::protocol::random;
use num_bigint::BigUint;
use sha2::{Digest, Sha512};
use std::sync::LazyLock;

const USERNAME: &str = "Pair-Setup";
const N_BYTES: usize = 384;

static N: LazyLock<BigUint> = LazyLock::new(|| {
    BigUint::parse_bytes(
        concat!(
            "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74",
            "020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F1437",
            "4FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED",
            "EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE45B3DC2007CB8A163BF05",
            "98DA48361C55D39A69163FA8FD24CF5F83655D23DCA3AD961C62F356208552BB",
            "9ED529077096966D670C354E4ABC9804F1746C08CA18217C32905E462E36CE3B",
            "E39E772C180E86039B2783A2EC07A28FB5C55DF06F4C52C9DE2BCBF695581718",
            "3995497CEA956AE515D2261898FA051015728E5A8AAAC42DAD33170D04507A33",
            "A85521ABDF1CBA64ECFB850458DBEF0A8AEA71575D060C7DB3970F85A6E1E4C7",
            "ABF5AE8CDB0933D71E8C94E04A25619DCEE3D2261AD2EE6BF12FFA06D98A0864",
            "D87602733EC86A64521F2B18177B200CBBE117577A615D6C770988C0BAD946E2",
            "08E24FA074E5AB3143DB5BFCE0FD108E4B82D120A93AD2CAFFFFFFFFFFFFFFFF"
        )
        .as_bytes(),
        16,
    )
    .expect("constant")
});

fn g() -> BigUint {
    BigUint::from(5u8)
}

fn hash(parts: &[&[u8]]) -> [u8; 64] {
    let mut sha = Sha512::new();
    parts.iter().for_each(|p| sha.update(p));
    sha.finalize().into()
}

fn hash_int(parts: &[&[u8]]) -> BigUint {
    BigUint::from_bytes_be(&hash(parts))
}

fn pad(value: &BigUint) -> [u8; N_BYTES] {
    let raw = value.to_bytes_be();
    let mut padded = [0; N_BYTES];
    padded[N_BYTES - raw.len()..].copy_from_slice(&raw);
    padded
}

pub struct SrpClient {
    secret: BigUint,
    public: BigUint,
}

pub struct SrpResult {
    pub proof: [u8; 64],
    pub session_key: [u8; 64],
    server_proof: [u8; 64],
}

impl SrpClient {
    pub fn new() -> SrpClient {
        let secret = BigUint::from_bytes_be(&random::<32>());
        let public = g().modpow(&secret, &N);
        SrpClient { secret, public }
    }

    pub fn public_key(&self) -> Vec<u8> {
        self.public.to_bytes_be()
    }

    /// None if the server's parameters are invalid.
    pub fn process(&self, pin: &str, salt: &[u8], server_public: &[u8]) -> Option<SrpResult> {
        let n = &*N;
        let zero = BigUint::ZERO;
        let b = BigUint::from_bytes_be(server_public);
        // The size check also keeps `pad` in bounds for whatever the network delivers.
        if b.bits() > 8 * N_BYTES as u64 || &b % n == zero {
            return None;
        }
        let k = hash_int(&[&pad(n), &pad(&g())]);
        let u = hash_int(&[&pad(&self.public), &pad(&b)]);
        if u == zero {
            return None;
        }
        let x = hash_int(&[salt, &hash(&[format!("{USERNAME}:{pin}").as_bytes()])]);

        let kgx = k * g().modpow(&x, n) % n;
        let base = (&b % n + n - kgx) % n;
        let s = base.modpow(&(&self.secret + u * x), n);
        let session_key = hash(&[&s.to_bytes_be()]);

        let mut xor = hash(&[&n.to_bytes_be()]);
        xor.iter_mut().zip(hash(&[&g().to_bytes_be()])).for_each(|(a, b)| *a ^= b);
        let public = self.public_key();
        let proof = hash(&[&xor, &hash(&[USERNAME.as_bytes()]), salt, &public, &b.to_bytes_be(), &session_key]);
        let server_proof = hash(&[&public, &proof, &session_key]);
        Some(SrpResult { proof, session_key, server_proof })
    }
}

impl SrpResult {
    pub fn verify_server_proof(&self, proof: &[u8]) -> bool {
        // Compares every byte, so timing does not tell how much of the proof was right.
        proof.len() == 64 && proof.iter().zip(self.server_proof).fold(0, |diff, (a, b)| diff | (a ^ b)) == 0
    }
}

/// The HomePod's side of the exchange, for tests.
#[cfg(test)]
pub struct SrpServer {
    pub salt: [u8; 16],
    verifier: BigUint,
    secret: BigUint,
    public: BigUint,
}

#[cfg(test)]
impl SrpServer {
    pub fn new(pin: &str) -> SrpServer {
        let salt = random::<16>();
        let x = hash_int(&[&salt, &hash(&[format!("{USERNAME}:{pin}").as_bytes()])]);
        let verifier = g().modpow(&x, &N);
        let secret = BigUint::from_bytes_be(&random::<32>());
        let k = hash_int(&[&pad(&N), &pad(&g())]);
        let public = (k * &verifier + g().modpow(&secret, &N)) % &*N;
        SrpServer { salt, verifier, secret, public }
    }

    pub fn public_key(&self) -> Vec<u8> {
        self.public.to_bytes_be()
    }

    /// Session key and the server's proof, or None if the client's proof is wrong.
    pub fn finish(&self, client_public: &[u8], client_proof: &[u8]) -> Option<([u8; 64], [u8; 64])> {
        let a = BigUint::from_bytes_be(client_public);
        let u = hash_int(&[&pad(&a), &pad(&self.public)]);
        let s = (&a * self.verifier.modpow(&u, &N) % &*N).modpow(&self.secret, &N);
        let key = hash(&[&s.to_bytes_be()]);
        let mut xor = hash(&[&N.to_bytes_be()]);
        xor.iter_mut().zip(hash(&[&[5]])).for_each(|(a, b)| *a ^= b);
        let expected =
            hash(&[&xor, &hash(&[USERNAME.as_bytes()]), &self.salt, client_public, &self.public_key(), &key]);
        (expected == client_proof).then(|| (key, hash(&[client_public, client_proof, &key])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agrees_with_server() {
        let (client, server) = (SrpClient::new(), SrpServer::new("3939"));
        let result = client.process("3939", &server.salt, &server.public_key()).unwrap();
        let (key, proof) = server.finish(&client.public_key(), &result.proof).expect("client proof");
        assert_eq!(result.session_key, key);
        assert!(result.verify_server_proof(&proof));
        assert!(!result.verify_server_proof(&[0; 64]));
    }

    #[test]
    fn rejects_bad_parameters() {
        let client = SrpClient::new();
        assert!(client.process("3939", &[0; 16], &[0]).is_none());
        assert!(client.process("3939", &[0; 16], &[0xFF; 500]).is_none());
    }
}
