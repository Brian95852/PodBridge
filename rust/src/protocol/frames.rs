//! HAP frame: [2-byte LE length][ciphertext][16-byte tag]. The length bytes are the associated data; the nonce is a
//! separate 64-bit counter per direction.

use chacha20poly1305::{AeadInPlace, ChaCha20Poly1305, KeyInit, Nonce, Tag};

const MAX_CHUNK: usize = 1024;
pub const TAG_SIZE: usize = 16;

pub fn nonce(counter: u64) -> Nonce {
    let mut nonce = Nonce::default();
    nonce[4..].copy_from_slice(&counter.to_le_bytes());
    nonce
}

pub struct Sealer {
    cipher: ChaCha20Poly1305,
    counter: u64,
}

impl Sealer {
    pub fn new(key: &[u8; 32]) -> Sealer {
        Sealer { cipher: ChaCha20Poly1305::new(key.into()), counter: 0 }
    }

    pub fn seal(&mut self, plain: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(plain.len() + (plain.len() / MAX_CHUNK + 1) * (2 + TAG_SIZE));
        for chunk in plain.chunks(MAX_CHUNK) {
            let length = (chunk.len() as u16).to_le_bytes();
            out.extend(length);
            let start = out.len();
            out.extend(chunk);
            let tag = self
                .cipher
                .encrypt_in_place_detached(&nonce(self.counter), &length, &mut out[start..])
                .expect("a chunk is far below the cipher's size limit");
            out.extend(tag);
            self.counter += 1;
        }
        out
    }
}

pub struct Opener {
    cipher: ChaCha20Poly1305,
    counter: u64,
    pending: Vec<u8>,
}

impl Opener {
    pub fn new(key: &[u8; 32]) -> Opener {
        Opener { cipher: ChaCha20Poly1305::new(key.into()), counter: 0, pending: Vec::new() }
    }

    /// Buffers incoming bytes and returns the plaintext of every completed frame.
    pub fn open(&mut self, cipher: &[u8]) -> Result<Vec<u8>, &'static str> {
        self.pending.extend(cipher);
        let mut plain = Vec::new();
        let mut pos = 0;
        while let Some(&[a, b]) = self.pending[pos..].first_chunk::<2>() {
            let length = u16::from_le_bytes([a, b]) as usize;
            let Some(frame) = self.pending.get(pos + 2..pos + 2 + length + TAG_SIZE) else { break };
            let (body, tag) = frame.split_at(length);
            let start = plain.len();
            plain.extend(body);
            self.cipher
                .decrypt_in_place_detached(&nonce(self.counter), &[a, b], &mut plain[start..], Tag::from_slice(tag))
                .map_err(|_| "encrypted frame failed authentication")?;
            self.counter += 1;
            pos += 2 + length + TAG_SIZE;
        }
        self.pending.drain(..pos);
        Ok(plain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::random;

    #[test]
    fn split_reads_and_tampering() {
        let key = random::<32>();
        let (mut sender, mut receiver) = (Sealer::new(&key), Opener::new(&key));
        let message = random::<3000>();
        let wire = sender.seal(&message);
        let mut plain = receiver.open(&wire[..1500]).unwrap();
        plain.extend(receiver.open(&wire[1500..]).unwrap());
        assert_eq!(plain, message);

        let mut tampered = sender.seal(b"hello");
        tampered[4] ^= 1;
        assert!(receiver.open(&tampered).is_err());
    }
}
