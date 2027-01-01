//! AirPlay 2 sender. See NOTICE.txt for where the protocol steps come from.

pub mod alac;
pub mod bplist;
pub mod clock;
pub mod frames;
pub mod mdns;
pub mod priority;
pub mod session;
pub mod srp;
pub mod tlv8;

#[cfg(test)]
pub mod mock_homepod;

pub fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("Windows random number generator");
    bytes
}
