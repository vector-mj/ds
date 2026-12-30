//! Proof of work `DeepSeekHashV1`: SHA3-256 without the first Keccak round.

const RC: [u64; 24] = [
    0x1,
    0x8082,
    0x800000000000808a,
    0x8000000080008000,
    0x808b,
    0x80000001,
    0x8000000080008081,
    0x8000000000008009,
    0x8a,
    0x88,
    0x80008009,
    0x8000000a,
    0x8000808b,
    0x800000000000008b,
    0x8000000000008089,
    0x8000000000008003,
    0x8000000000008002,
    0x8000000000000080,
    0x800a,
    0x800000008000000a,
    0x8000000080008081,
    0x8000000000008080,
    0x80000001,
    0x8000000080008008,
];

fn permute(a: &mut [u64; 25]) {
    for rc in &RC[1..] {
        let c: [u64; 5] =
            std::array::from_fn(|x| a[x] ^ a[x + 5] ^ a[x + 10] ^ a[x + 15] ^ a[x + 20]);
        for x in 0..5 {
            let d = c[(x + 4) % 5] ^ c[(x + 1) % 5].rotate_left(1);
            for y in 0..5 {
                a[x + 5 * y] ^= d;
            }
        }
        // rho and pi: walk the lanes, rotating each into the next position
        let (mut x, mut y, mut carry) = (1, 0, a[1]);
        for t in 0..24u32 {
            (x, y) = (y, (2 * x + 3 * y) % 5);
            carry = std::mem::replace(
                &mut a[x + 5 * y],
                carry.rotate_left((t + 1) * (t + 2) / 2 % 64),
            );
        }
        for row in a.chunks_mut(5) {
            let r: [u64; 5] = std::array::from_fn(|x| row[x]);
            for x in 0..5 {
                row[x] = r[x] ^ (!r[(x + 1) % 5] & r[(x + 2) % 5]);
            }
        }
        a[0] ^= rc;
    }
}

/// Inputs here are far shorter than the 136-byte block.
fn hash(input: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 136];
    block[..input.len()].copy_from_slice(input);
    block[input.len()] ^= 0x06;
    block[135] ^= 0x80;
    let mut a = [0u64; 25];
    #[allow(clippy::chunks_exact_to_as_chunks)]
    for (lane, bytes) in a.iter_mut().zip(block.chunks_exact(8)) {
        *lane = u64::from_le_bytes(bytes.try_into().unwrap());
    }
    permute(&mut a);
    std::array::from_fn(|i| a[i / 8].to_le_bytes()[i % 8])
}

/// The `n` below `difficulty` whose hash is `challenge`, if any.
pub fn solve(challenge: &str, salt: &str, expire_at: u64, difficulty: u64) -> Option<u64> {
    let prefix = format!("{salt}_{expire_at}_");
    // the server picks these; refuse what would not fit one block
    if challenge.len() != 64 || !challenge.is_ascii() || prefix.len() > 110 {
        return None;
    }
    let mut want = [0u8; 32];
    for (i, byte) in want.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&challenge[2 * i..2 * i + 2], 16).ok()?;
    }
    (0..difficulty.min(10_000_000)).find(|n| hash(format!("{prefix}{n}").as_bytes()) == want)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reproduces_recorded_answers() {
        let a = "2f6af0415539575f9aec868d4aff1dd8200e0789b76b62ffd2e9e1646b57222c";
        assert_eq!(
            solve(a, "c90bb24b7907f41f30c1", 1798533631963, 144000),
            Some(60705)
        );
        let b = "a4c2ec52c91b513df50cb701f9fa44cef03703a00e3e4d22f7209db3292e6eba";
        assert_eq!(
            solve(b, "1db03efa54b6ecdfb05a", 1798533650750, 144000),
            Some(54369)
        );
    }

    #[test]
    fn bad_input_has_no_answer() {
        assert_eq!(solve("zz", "s", 1, 10), None);
        assert_eq!(solve(&"0".repeat(64), "s", 1, 10), None);
    }
}
