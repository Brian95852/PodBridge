//! HomeKit TLV8: values longer than 255 bytes are split into consecutive items with the same tag.

use std::collections::HashMap;

pub const METHOD: u8 = 0x00;
pub const SALT: u8 = 0x02;
pub const PUBLIC_KEY: u8 = 0x03;
pub const PROOF: u8 = 0x04;
pub const STATE: u8 = 0x06;
pub const ERROR: u8 = 0x07;
pub const FLAGS: u8 = 0x13;

pub fn encode(items: &[(u8, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for &(tag, value) in items {
        if value.is_empty() {
            out.extend([tag, 0]);
        }
        for chunk in value.chunks(255) {
            out.extend([tag, chunk.len() as u8]);
            out.extend(chunk);
        }
    }
    out
}

pub fn decode(mut data: &[u8]) -> HashMap<u8, Vec<u8>> {
    let mut result: HashMap<u8, Vec<u8>> = HashMap::new();
    let mut last = None;
    while let [tag, length, rest @ ..] = data {
        let Some((chunk, rest)) = rest.split_at_checked(*length as usize) else { break };
        let value = result.entry(*tag).or_default();
        if last != Some(*tag) {
            value.clear();
        }
        value.extend(chunk);
        last = Some(*tag);
        data = rest;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragments() {
        let big = crate::protocol::random::<384>();
        let decoded = decode(&encode(&[(STATE, &[3]), (PUBLIC_KEY, &big), (PROOF, &[0; 64])]));
        assert_eq!(decoded[&PUBLIC_KEY], big);
        assert_eq!(decoded[&STATE], [3]);
    }
}
