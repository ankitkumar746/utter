//! WAV writing and the clips made at run time: digital silence, white and pink noise,
//! and a public clip mixed with white noise at 10 dB SNR. Fixed seeds, so every run sends
//! the same bytes.

pub const RATE: usize = 16_000;

/// A canonical 16 kHz mono 16-bit WAV file.
pub fn wav(samples: &[i16]) -> Vec<u8> {
    let data = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(RATE as u32).to_le_bytes());
    out.extend_from_slice(&(RATE as u32 * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// xorshift64*: uniform numbers in [-1, 1).
struct Noise(u64);

impl Noise {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        let x = self.0.wrapping_mul(0x2545_F491_4F6C_DD1D);
        (x >> 11) as f64 / (1u64 << 52) as f64 - 1.0
    }
}

pub fn rms(samples: &[f64]) -> f64 {
    (samples.iter().map(|s| s * s).sum::<f64>() / samples.len().max(1) as f64).sqrt()
}

fn to_i16(samples: &[f64]) -> Vec<i16> {
    samples
        .iter()
        .map(|s| s.round().clamp(-32768.0, 32767.0) as i16)
        .collect()
}

/// White noise with this RMS level (in sample units).
fn white(len: usize, level: f64, seed: u64) -> Vec<f64> {
    let mut n = Noise(seed);
    let raw: Vec<f64> = (0..len).map(|_| n.next()).collect();
    let scale = level / rms(&raw);
    raw.iter().map(|x| x * scale).collect()
}

/// Pink noise (Paul Kellet's filter over white noise) with this RMS level.
fn pink(len: usize, level: f64, seed: u64) -> Vec<f64> {
    let mut n = Noise(seed);
    let mut b = [0.0f64; 7];
    let raw: Vec<f64> = (0..len)
        .map(|_| {
            let w = n.next();
            b[0] = 0.99886 * b[0] + w * 0.0555179;
            b[1] = 0.99332 * b[1] + w * 0.0750759;
            b[2] = 0.96900 * b[2] + w * 0.1538520;
            b[3] = 0.86650 * b[3] + w * 0.3104856;
            b[4] = 0.55000 * b[4] + w * 0.5329522;
            b[5] = -0.7616 * b[5] - w * 0.0168980;
            let out = b.iter().sum::<f64>() + w * 0.5362;
            b[6] = w * 0.115926;
            out
        })
        .collect();
    let scale = level / rms(&raw);
    raw.iter().map(|x| x * scale).collect()
}

/// -35 dBFS: a quiet room's hum, loud enough to tempt a silence detector.
const NOISE_LEVEL: f64 = 32768.0 * 0.0178;

pub fn silence() -> Vec<u8> {
    wav(&vec![0; RATE * 10])
}

pub fn white_noise() -> Vec<u8> {
    wav(&to_i16(&white(RATE * 10, NOISE_LEVEL, 0x5EED_0001)))
}

pub fn pink_noise() -> Vec<u8> {
    wav(&to_i16(&pink(RATE * 10, NOISE_LEVEL, 0x5EED_0002)))
}

/// `speech` with white noise added so that the speech's RMS over the whole clip is
/// `snr_db` above the noise's.
pub fn with_noise(speech: &[i16], snr_db: f64) -> Vec<u8> {
    let s: Vec<f64> = speech.iter().map(|&x| f64::from(x)).collect();
    let level = rms(&s) / 10f64.powf(snr_db / 20.0);
    let n = white(s.len(), level, 0x5EED_0003);
    let mixed: Vec<f64> = s.iter().zip(&n).map(|(a, b)| a + b).collect();
    wav(&to_i16(&mixed))
}

/// Peak and RMS level of samples, in dBFS.
pub fn levels(samples: &[i16]) -> (f64, f64) {
    let db = |x: f64| 20.0 * (x.max(1.0) / 32768.0).log10();
    let peak = samples
        .iter()
        .map(|s| f64::from(*s).abs())
        .fold(0.0, f64::max);
    let r = rms(&samples.iter().map(|&s| f64::from(s)).collect::<Vec<_>>());
    (db(peak), db(r))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(wav_bytes: &[u8]) -> Vec<i16> {
        utter_core::wav::parse_wav(wav_bytes)
            .expect("parse")
            .samples
    }

    #[test]
    fn generated_clips_are_valid_fixed_and_at_their_levels() {
        for (clip, again) in [
            (silence(), silence()),
            (white_noise(), white_noise()),
            (pink_noise(), pink_noise()),
        ] {
            assert_eq!(clip, again, "the same bytes every run");
            assert_eq!(samples(&clip).len(), RATE * 10);
        }
        let (_, r) = levels(&samples(&white_noise()));
        assert!((r + 35.0).abs() < 0.5, "{r}");
        let (_, r) = levels(&samples(&pink_noise()));
        assert!((r + 35.0).abs() < 0.5, "{r}");
        assert_eq!(
            levels(&samples(&silence())).0,
            20.0 * (1.0f64 / 32768.0).log10()
        );
    }

    #[test]
    fn mixing_keeps_the_signal_to_noise_ratio() {
        let tone: Vec<i16> = (0..RATE)
            .map(|i| ((i as f64 * 0.05).sin() * 8000.0) as i16)
            .collect();
        let mixed = samples(&with_noise(&tone, 10.0));
        let noise: Vec<f64> = mixed
            .iter()
            .zip(&tone)
            .map(|(m, t)| f64::from(*m) - f64::from(*t))
            .collect();
        let s: Vec<f64> = tone.iter().map(|&x| f64::from(x)).collect();
        let snr = 20.0 * (rms(&s) / rms(&noise)).log10();
        assert!((snr - 10.0).abs() < 0.1, "{snr}");
    }
}
