//! Uncompressed ALAC frame. Bit layout: 3b CPE=1, 4b 0, 12b 0, 1b hasSize=0, 2b 0, 1b isNotCompressed=1,
//! samples (MSB first), 3b END=7, byte alignment.

const HEADER_BITS: usize = 23;
const END_BITS: usize = 3;

pub const fn frame_size(samples: usize) -> usize {
    (HEADER_BITS + samples * 16 + END_BITS).div_ceil(8)
}

/// Allocation-free; called from the audio thread. Because the header is 23 bits, each sample is shifted by 7 bits and
/// spans two bytes plus the top bit of the next byte. `output` must be `frame_size` bytes.
pub fn encode(interleaved: &[i16], output: &mut [u8]) {
    output[0] = 0x20;
    output[1] = 0;
    let mut carry = 0x02u8; // isNotCompressed; the lowest bit is the first sample's most significant bit
    let (body, end) = output[2..].split_at_mut(interleaved.len() * 2);
    for (&sample, out) in interleaved.iter().zip(body.as_chunks_mut::<2>().0) {
        let s = sample as u16;
        out[0] = carry | (s >> 15) as u8;
        out[1] = (s >> 7) as u8;
        carry = ((s & 0x7F) << 1) as u8;
    }
    end[0] = carry | 1; // first bit of the END tag
    end[1] = 0xC0; // remaining two bits of the END tag plus padding
}

/// Reverses `encode`; used to check what a receiver would play.
#[cfg(test)]
pub fn decode(frame: &[u8]) -> Vec<i16> {
    assert_eq!((frame[0], frame[1], frame[2] & 0xFE), (0x20, 0, 0x02));
    frame[2..]
        .windows(3)
        .step_by(2)
        .map(|b| ((b[0] as u16 & 1) << 15 | (b[1] as u16) << 7 | b[2] as u16 >> 1) as i16)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_bit_layout() {
        let samples: Vec<i16> =
            crate::protocol::random::<1408>().chunks(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
        let mut bits = Vec::new();
        let mut put = |value: u32, count: u32| (0..count).rev().for_each(|i| bits.push(value >> i & 1));
        for (value, count) in [(1, 3), (0, 4), (0, 12), (0, 1), (0, 2), (1, 1)] {
            put(value, count);
        }
        samples.iter().for_each(|&s| put(s as u16 as u32, 16));
        put(7, 3);
        let expected: Vec<u8> = bits
            .chunks(8)
            .map(|c| c.iter().enumerate().fold(0, |byte, (i, &bit)| byte | (bit as u8) << (7 - i)))
            .collect();

        let mut actual = vec![0; frame_size(samples.len())];
        encode(&samples, &mut actual);
        assert_eq!(actual, expected);
        assert_eq!(decode(&actual), samples);
    }
}
