//! Reads the Opus sound of a WebM or MKV file, which macOS cannot open: what browsers record.
//!
//! The symphonia library takes the file apart, in safe code; macOS's AudioConverter turns the
//! Opus packets into samples. Like `audio_file.rs` this never runs in the daemon, and is one of
//! the few files allowed unsafe code (see `crates/utter/tests/no_unsafe.rs`).

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::ptr::{NonNull, null_mut};

use objc2_audio_toolbox::{
    AudioConverterDispose, AudioConverterFillComplexBuffer, AudioConverterNew, AudioConverterRef,
};
use objc2_core_audio_types::{
    AudioBuffer, AudioBufferList, AudioStreamBasicDescription, AudioStreamPacketDescription,
    kAudioFormatFlagIsFloat, kAudioFormatFlagIsPacked, kAudioFormatLinearPCM, kAudioFormatOpus,
};
use symphonia_core::codecs::audio::well_known::CODEC_ID_OPUS;
use symphonia_core::errors::Error;
use symphonia_core::formats::{FormatOptions, FormatReader};
use symphonia_core::io::{MediaSourceStream, MediaSourceStreamOptions, ReadOnlySource};
use symphonia_core::units::{TimeBase, Timestamp};
use symphonia_format_mkv::MkvReader;

use crate::audio_file::{AudioFileError, FRAMES, RATE, mix, too_short};

/// What every WebM and MKV file begins with.
pub const MAGIC: [u8; 4] = [0x1a, 0x45, 0xdf, 0xa3];
/// An Opus packet has at most 120 ms of sound (RFC 6716), in samples of 48 kHz.
const MAX_PACKET: u32 = 5_760;
/// What the file writes around each packet, at most (its time, size and track).
const AROUND_PACKET: u64 = 32;
/// Bytes of a browser's recording that may be no packet: 1 to 4 seconds of sound.
const MAX_LEFT_OVER: u64 = 16_384;
/// A packet is mostly 20 ms, so this is about a second.
const MAX_BAD: u32 = 50;
/// What [`give_packet`] answers when its packet is used up; any number macOS does not use.
const NEXT_PACKET: i32 = 0x7574_7472;

/// An open WebM or MKV file with Opus sound.
pub struct WebmFile {
    reader: MkvReader<'static>,
    track: u32,
    decoder: Decoder,
    duration_ms: Option<u64>,
    /// How far any track went, the picture too: the length told is that of the longest.
    reached_ms: u64,
    /// How many Opus packets in a row were not valid.
    bad: u32,
    /// The file's bytes that no packet has accounted for yet, if there is only sound in it.
    left_over: Option<u64>,
    ended: bool,
}

impl WebmFile {
    pub fn open(file: File) -> Result<WebmFile, AudioFileError> {
        let size = file.metadata()?.len();
        // Read from start to end only, its length not told: the library refuses a file that is
        // shorter than it should be, and utter gives what is there.
        let source = MediaSourceStream::new(
            Box::new(ReadOnlySource::new(file)),
            MediaSourceStreamOptions::default(),
        );
        let reader = MkvReader::try_new(source, FormatOptions::default())
            .map_err(|_| AudioFileError::Unknown)?;
        let (track, channels) = reader
            .tracks()
            .iter()
            .find_map(|track| {
                let sound = track.codec_params.as_ref()?.audio()?;
                let channels = sound.channels.as_ref().map_or(1, |c| c.count());
                (sound.codec == CODEC_ID_OPUS).then_some((track.id, channels))
            })
            .ok_or(AudioFileError::NoOpus)?;
        // More than two are several Opus streams in one, which the converter does not take apart.
        if !(1..=2).contains(&channels) {
            return Err(AudioFileError::ManyChannels);
        }
        let sound_only = reader
            .tracks()
            .iter()
            .all(|t| t.codec_params.as_ref().is_some_and(|c| c.audio().is_some()));
        let info = reader.media_info();
        let duration_ms = info
            .duration
            .and_then(|told| millis(info.time_base, i64::try_from(told.get()).ok()?))
            .filter(|ms| *ms > 0);
        Ok(WebmFile {
            decoder: Decoder::new(channels)?,
            reader,
            track,
            duration_ms,
            reached_ms: 0,
            bad: 0,
            left_over: sound_only.then_some(size),
            ended: false,
        })
    }

    /// How long it is, if the file tells (a browser's recording often does not).
    pub fn duration_ms(&self) -> Option<u64> {
        self.duration_ms
    }

    /// Adds the next part to `out`, all channels mixed to one. `false` at the end.
    pub fn read(&mut self, out: &mut Vec<i16>) -> Result<bool, AudioFileError> {
        let had = out.len();
        while !self.ended && out.len() - had < FRAMES {
            match self.reader.next_packet() {
                Ok(Some(packet)) => {
                    let track = self
                        .reader
                        .tracks()
                        .iter()
                        .find(|t| t.id == packet.track_id);
                    let time_base = track.and_then(|t| t.time_base);
                    let lasts = i64::try_from(packet.dur.get()).unwrap_or(0);
                    let until = packet.pts.get().saturating_add(lasts);
                    let until = millis(time_base, until).unwrap_or(0);
                    self.reached_ms = self.reached_ms.max(until);
                    if let Some(left) = &mut self.left_over {
                        *left = left.saturating_sub(packet.data.len() as u64 + AROUND_PACKET);
                    }
                    if packet.track_id == self.track && !packet.data.is_empty() {
                        self.decode(&packet.data, out)?;
                    }
                }
                // A recording that was still being written has no end mark, so this is no error
                // yet; whether something is missing shows in the length told.
                Err(Error::IoError(e)) if e.kind() == io::ErrorKind::UnexpectedEof => {
                    self.ended = true;
                }
                Ok(None) => self.ended = true,
                Err(_) => return Err(AudioFileError::Damaged),
            }
            if self.ended {
                self.decoder.finish(out)?;
            }
        }
        let some = out.len() > had;
        if !some && self.lacks_much() {
            return Err(AudioFileError::Damaged);
        }
        Ok(some)
    }

    /// Whether, at its end, much of the file was not there or was passed over: damage can look
    /// like the end. Files that tell no length are a browser's, with next to nothing but packets
    /// in them; others may hold a cover or an index as well.
    fn lacks_much(&self) -> bool {
        match self.duration_ms {
            Some(told) => too_short(self.reached_ms, told),
            None => self.left_over.is_some_and(|left| left > MAX_LEFT_OVER),
        }
    }

    /// Adds the sound of one packet to `out`. One that is not valid is passed over, as other
    /// players do; a second of them is damage.
    fn decode(&mut self, packet: &[u8], out: &mut Vec<i16>) -> Result<(), AudioFileError> {
        let Some(frames) = packet_frames(packet) else {
            self.bad += 1;
            return match self.bad {
                ..MAX_BAD => Ok(()),
                _ => Err(AudioFileError::Damaged),
            };
        };
        self.bad = 0;
        self.decoder.convert(Some(packet), frames, out)
    }
}

/// A time in the file's own units, in milliseconds.
fn millis(base: Option<TimeBase>, ticks: i64) -> Option<u64> {
    let time = base?.calc_time(Timestamp::new(ticks))?;
    u64::try_from(time.as_millis()).ok()
}

/// How many samples of 48 kHz an Opus packet has (RFC 6716, section 3.1).
fn packet_frames(packet: &[u8]) -> Option<u32> {
    let head = *packet.first()?;
    let kind = head >> 3;
    let size = usize::from(kind & 3);
    let one = match kind {
        0..=11 => [480, 960, 1_920, 2_880][size],
        12..=15 => [480, 960][size & 1],
        _ => [120, 240, 480, 960][size],
    };
    let count = match head & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => u32::from(packet.get(1)? & 63),
    };
    Some(one * count).filter(|n| (1..=MAX_PACKET).contains(n))
}

/// macOS's converter from Opus to 16 kHz samples.
struct Decoder {
    converter: Converter,
    channels: usize,
    /// What macOS writes into: [`FRAMES`] frames of all channels.
    buffer: Vec<f32>,
}

/// AudioToolbox's converter, disposed of when dropped.
struct Converter(AudioConverterRef);

impl Drop for Converter {
    fn drop(&mut self) {
        // SAFETY: `self.0` came from a successful AudioConverterNew and is disposed of once.
        unsafe { AudioConverterDispose(self.0) };
    }
}

/// What [`give_packet`] gives macOS: one packet, or the end when there is none.
struct Feed<'a> {
    packet: Option<&'a [u8]>,
    given: bool,
    channels: u32,
    about: AudioStreamPacketDescription,
}

/// macOS asks for sound to convert: gives it the one packet of the [`Feed`] at `user`, then
/// [`NEXT_PACKET`]; without a packet, no more sound. Nothing in here can panic.
///
/// # Safety
/// `count` and `list` must be valid for writes, `about` too unless it is null, and `user` must
/// point to a live `Feed` that nothing else uses meanwhile.
unsafe extern "C-unwind" fn give_packet(
    _: AudioConverterRef,
    count: NonNull<u32>,
    list: NonNull<AudioBufferList>,
    about: *mut *mut AudioStreamPacketDescription,
    user: *mut c_void,
) -> i32 {
    // SAFETY: see above. `list` has room for the one buffer that Opus needs. macOS only reads
    // the packet, so handing out a `*mut` to it is fine.
    unsafe {
        let feed = &mut *user.cast::<Feed<'_>>();
        let packet = match feed.packet {
            Some(packet) if !feed.given => packet,
            used_or_none => {
                count.write(0);
                return if used_or_none.is_some() {
                    NEXT_PACKET
                } else {
                    0
                };
            }
        };
        feed.given = true;
        list.write(AudioBufferList {
            mNumberBuffers: 1,
            mBuffers: [AudioBuffer {
                mNumberChannels: feed.channels,
                mDataByteSize: feed.about.mDataByteSize,
                mData: packet.as_ptr().cast_mut().cast(),
            }],
        });
        if !about.is_null() {
            about.write(&raw mut feed.about);
        }
        count.write(1);
    }
    0
}

impl Decoder {
    fn new(channels: usize) -> Result<Decoder, AudioFileError> {
        let each = channels as u32;
        let from = AudioStreamBasicDescription {
            mSampleRate: 48_000.0,
            mFormatID: kAudioFormatOpus,
            mFormatFlags: 0,
            mBytesPerPacket: 0,
            // Told with each packet: a file may mix lengths.
            mFramesPerPacket: 0,
            mBytesPerFrame: 0,
            mChannelsPerFrame: each,
            mBitsPerChannel: 0,
            mReserved: 0,
        };
        let to = AudioStreamBasicDescription {
            mSampleRate: RATE as f64,
            mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
            mBytesPerPacket: 4 * each,
            mFramesPerPacket: 1,
            mBytesPerFrame: 4 * each,
            mChannelsPerFrame: each,
            mBitsPerChannel: 32,
            mReserved: 0,
        };
        let mut converter: AudioConverterRef = null_mut();
        // SAFETY: both descriptions are live locals the call only reads; `converter` is a local
        // the call writes the new object to.
        let status = unsafe {
            AudioConverterNew(
                NonNull::from(&from),
                NonNull::from(&to),
                NonNull::from(&mut converter).cast(),
            )
        };
        if status != 0 || converter.is_null() {
            return Err(AudioFileError::Unknown);
        }
        Ok(Decoder {
            converter: Converter(converter),
            channels,
            buffer: vec![0.0; FRAMES * channels],
        })
    }

    /// Adds what the converter still holds back after the last packet.
    fn finish(&mut self, out: &mut Vec<i16>) -> Result<(), AudioFileError> {
        self.convert(None, 0, out)
    }

    fn convert(
        &mut self,
        packet: Option<&[u8]>,
        packet_frames: u32,
        out: &mut Vec<i16>,
    ) -> Result<(), AudioFileError> {
        let size = packet.map_or(0, <[u8]>::len);
        let mut feed = Feed {
            packet,
            given: false,
            channels: self.channels as u32,
            about: AudioStreamPacketDescription {
                mStartOffset: 0,
                mVariableFramesInPacket: packet_frames,
                mDataByteSize: u32::try_from(size).map_err(|_| AudioFileError::Damaged)?,
            },
        };
        loop {
            let mut frames = FRAMES as u32;
            let mut list = AudioBufferList {
                mNumberBuffers: 1,
                mBuffers: [AudioBuffer {
                    mNumberChannels: self.channels as u32,
                    mDataByteSize: size_of_val(self.buffer.as_slice()) as u32,
                    mData: self.buffer.as_mut_ptr().cast(),
                }],
            };
            // SAFETY: the converter is open; `frames` and `list` are locals; `list` describes
            // `buffer`, which holds FRAMES frames of `channels` floats in the format set in
            // `new`. `give_packet` gets the live `feed`, which is not touched during the call.
            // The loop goes on until macOS asked for another packet, which is when it is done
            // with the one in `feed`; after an error the converter is not used again.
            let status = unsafe {
                AudioConverterFillComplexBuffer(
                    self.converter.0,
                    Some(give_packet),
                    (&raw mut feed).cast(),
                    NonNull::from(&mut frames),
                    NonNull::from(&mut list),
                    null_mut(),
                )
            };
            if status != 0 && status != NEXT_PACKET {
                return Err(AudioFileError::Damaged);
            }
            let samples = (frames as usize).min(FRAMES) * self.channels;
            out.extend(self.buffer[..samples].chunks_exact(self.channels).map(mix));
            match (status, samples) {
                (NEXT_PACKET, _) => return Ok(()),
                (_, 0) if packet.is_none() => return Ok(()),
                (_, 0) => return Err(AudioFileError::Damaged),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio_file::AudioFile;
    use std::path::Path;

    /// The test clip, changed by `change`, read to its end or to an error.
    fn read(change: impl FnOnce(&mut Vec<u8>)) -> Result<(Vec<i16>, Option<u64>), String> {
        let clip = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/audio/clip.webm");
        let mut bytes = std::fs::read(clip).expect("clip");
        change(&mut bytes);
        let file = tempfile::NamedTempFile::new().expect("file");
        std::fs::write(file.path(), bytes).expect("write");
        let mut sound = AudioFile::open(file.path()).map_err(|e| format!("open: {e}"))?;
        let mut samples = Vec::new();
        while sound
            .read(&mut samples)
            .map_err(|e| format!("{} samples, {e}", samples.len()))?
        {}
        Ok((samples, sound.duration_ms()))
    }

    fn replace(bytes: &mut [u8], old: &[u8], new: &[u8]) {
        assert_eq!(old.len(), new.len());
        let at: Vec<_> = (0..bytes.len())
            .filter(|i| bytes[*i..].starts_with(old))
            .collect();
        assert_eq!(at.len(), 1, "{old:x?}");
        bytes[at[0]..at[0] + old.len()].copy_from_slice(new);
    }

    const DURATION: [u8; 5] = [0x44, 0x89, 0x88, 0x40, 0x97];

    /// An empty element in place of the length.
    fn no_length(b: &mut [u8]) {
        replace(b, &DURATION, &[0xec, 0x89, 0, 0, 0]);
    }

    /// "Size not known" for the whole, so that more can follow.
    fn no_size(b: &mut [u8]) {
        replace(
            b,
            &[0x18, 0x53, 0x80, 0x67, 1, 0, 0, 0, 0, 0],
            &[0x18, 0x53, 0x80, 0x67, 1, 0xff, 0xff, 0xff, 0xff, 0xff],
        );
        let size = b.iter().position(|x| *x == 0xff).expect("size") + 5;
        b[size..size + 2].fill(0xff);
    }

    /// Damage can make the reader take the rest of the file for one element and pass over it.
    #[test]
    fn without_a_length_a_large_part_passed_over_is_damage() {
        let passed_over = |size: usize| {
            read(|b| {
                no_length(b);
                no_size(b);
                b.push(0xec);
                b.extend((size as u32 | 0x1000_0000).to_be_bytes());
                b.resize(b.len() + size, 0);
            })
        };
        let e = passed_over(40_000).expect_err("damaged");
        assert!(e.ends_with("the file is damaged"), "{e}");
        assert!(!e.starts_with("open") && !e.starts_with("0 "), "{e}");
        passed_over(2_000).expect("a little is normal");
    }

    /// A picture or subtitle may begin early and stay long after the sound's end. The packet
    /// here is also no valid Opus, which alone is passed over.
    #[test]
    fn the_last_thing_shown_may_outlast_the_sound() {
        let lasting = |ms: [u8; 2]| {
            read(|b| {
                replace(b, &DURATION, &[0x44, 0x89, 0x88, 0x40, 0xc7]);
                no_size(b);
                b.extend([0x1f, 0x43, 0xb6, 0x75, 0x90, 0xe7, 0x82, 0x05, 0xdc]);
                b.extend([0xa0, 0x8a, 0xa1, 0x84, 0x81, 0, 0, 0, 0x9b, 0x82]);
                b.extend(ms);
            })
        };
        // 1.5 s of sound in a file of 12 s; the last thing shows for 10.5 s or 0.1 s.
        lasting([0x29, 0x04]).expect("whole");
        lasting([0, 100]).expect_err("damaged");
    }

    #[test]
    fn a_recording_without_a_length_is_read_to_its_end() {
        let (samples, told) = read(|b| {
            no_length(b);
            no_size(b);
        })
        .expect("read");
        assert_eq!(told, None);
        assert!(samples.len() > RATE * 14 / 10, "{}", samples.len());
    }

    #[test]
    fn a_file_that_ends_before_its_time_is_damaged() {
        // 1.5 s of sound that is told to be 12 s, and then also cut off.
        let longer = |b: &mut Vec<u8>| replace(b, &DURATION, &[0x44, 0x89, 0x88, 0x40, 0xc7]);
        let whole = read(longer).expect_err("damaged");
        assert!(whole.ends_with("the file is damaged"), "{whole}");
        let cut = read(|b| {
            longer(b);
            b.truncate(b.len() * 2 / 3);
        })
        .expect_err("damaged");
        assert!(cut.ends_with("the file is damaged"), "{cut}");
        assert!(!cut.starts_with("open") && !cut.starts_with("0 "), "{cut}");
    }

    #[test]
    fn other_sound_than_opus_is_refused_with_the_reason() {
        let e = read(|b| replace(b, b"A_OPUS", b"A_AAAA")).expect_err("refused");
        assert_eq!(e, format!("open: {}", AudioFileError::NoOpus));
    }

    #[test]
    fn damage_anywhere_never_stops_the_program() {
        for at in (4..5_300).step_by(41) {
            for with in [0x00, 0xff] {
                let _ = read(|b| b[at] = with);
            }
        }
    }

    #[test]
    fn packets_tell_their_length() {
        assert_eq!(packet_frames(&[0x78]), Some(960));
        assert_eq!(packet_frames(&[0x79]), Some(1_920));
        assert_eq!(packet_frames(&[0x18]), Some(2_880));
        assert_eq!(packet_frames(&[0x7b, 6]), Some(5_760));
        assert_eq!(packet_frames(&[0x7b, 7]), None, "over 120 ms");
        assert_eq!(packet_frames(&[0x7b, 0]), None);
        assert_eq!(packet_frames(&[0x7b]), None);
        assert_eq!(packet_frames(&[]), None);
    }
}
