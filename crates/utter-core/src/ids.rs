//! Transcription IDs: 26 Crockford base32 characters. The first 10 encode the time in
//! milliseconds, so IDs sort by creation time; the last 16 encode 80 random bits.

use std::fmt;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const LEN: usize = 26;
const TIME_MASK: u64 = (1 << 48) - 1;

/// A unique, opaque ID for one transcription. Sorts by creation time as a string.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TranscriptionId(String);

/// Why a string is not a transcription ID.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a transcription ID: expected 26 characters of Crockford base32")]
pub struct BadId;

/// A new ID for the current time.
pub fn new_id() -> TranscriptionId {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    let mut random = [0u8; 10];
    if getrandom::fill(&mut random).is_err() {
        // Not expected on macOS. Fall back to a per-process counter plus the process ID,
        // which keeps IDs from this process unique even within one millisecond.
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        random[..8].copy_from_slice(&n.to_be_bytes());
        random[8..].copy_from_slice(&(std::process::id() as u16).to_be_bytes());
    }
    id_from_parts(now_ms, random)
}

/// Builds an ID from a time in milliseconds (only the low 48 bits are used) and 80
/// random bits.
pub fn id_from_parts(unix_ms: u64, random: [u8; 10]) -> TranscriptionId {
    let mut value = u128::from(unix_ms & TIME_MASK) << 80;
    for (i, byte) in random.iter().enumerate() {
        value |= u128::from(*byte) << (8 * (9 - i));
    }
    let mut out = String::with_capacity(LEN);
    for i in (0..LEN).rev() {
        let index = ((value >> (5 * i)) & 0x1f) as usize;
        out.push(char::from(ALPHABET[index]));
    }
    TranscriptionId(out)
}

impl TranscriptionId {
    /// The ID as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// When it was made, in milliseconds since 1970.
    pub fn unix_ms(&self) -> u64 {
        // The first ten characters, five bits each; every one is in the alphabet.
        self.0.bytes().take(10).fold(0, |ms, c| {
            let bits = ALPHABET.iter().position(|a| *a == c).unwrap_or(0);
            ms << 5 | bits as u64
        })
    }
}

impl fmt::Display for TranscriptionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for TranscriptionId {
    type Err = BadId;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let valid = s.len() == LEN
            && s.bytes().all(|b| ALPHABET.contains(&b))
            // 26 characters hold 130 bits; the top two must be zero.
            && s.as_bytes().first().is_some_and(|b| *b <= b'7');
        if valid {
            Ok(TranscriptionId(s.to_owned()))
        } else {
            Err(BadId)
        }
    }
}

impl Serialize for TranscriptionId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for TranscriptionId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_tells_when_it_was_made() {
        for ms in [0, 1, 1_766_500_000_123, TIME_MASK] {
            assert_eq!(id_from_parts(ms, [0xff; 10]).unix_ms(), ms);
        }
    }

    #[test]
    fn id_is_26_crockford_chars() {
        let id = new_id().to_string();
        assert_eq!(id.len(), 26);
        assert!(id.bytes().all(|b| ALPHABET.contains(&b)), "{id}");
    }

    #[test]
    fn ids_sort_by_time() {
        let a = id_from_parts(1000, [0xff; 10]).to_string();
        let b = id_from_parts(1001, [0; 10]).to_string();
        assert!(a < b, "{a} !< {b}");
    }

    #[test]
    fn known_encoding() {
        assert_eq!(id_from_parts(0, [0; 10]).to_string(), "0".repeat(26));
        assert_eq!(
            id_from_parts(1, [0; 10]).to_string(),
            format!("{}1{}", "0".repeat(9), "0".repeat(16))
        );
        assert_eq!(
            id_from_parts(0, [0xff; 10]).to_string(),
            format!("{}{}", "0".repeat(10), "Z".repeat(16))
        );
    }

    #[test]
    fn two_new_ids_differ() {
        assert_ne!(new_id(), new_id());
    }

    #[test]
    fn id_round_trips_through_fromstr() {
        let id = new_id();
        let parsed: TranscriptionId = id.to_string().parse().expect("parses");
        assert_eq!(parsed, id);
    }

    #[test]
    fn fromstr_rejects_wrong_length_and_letters_i_l_o_u() {
        assert!("0".repeat(25).parse::<TranscriptionId>().is_err());
        assert!("0".repeat(27).parse::<TranscriptionId>().is_err());
        for bad in ['I', 'L', 'O', 'U', 'a', '-'] {
            let s = format!("{}{bad}", "0".repeat(25));
            assert!(s.parse::<TranscriptionId>().is_err(), "{s}");
        }
    }

    #[test]
    fn serializes_as_plain_string() {
        let id = id_from_parts(0, [0; 10]);
        assert_eq!(
            serde_json::to_string(&id).expect("json"),
            format!("\"{}\"", "0".repeat(26))
        );
    }
}
