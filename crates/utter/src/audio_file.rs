//! Reads a sound file of any format macOS knows, as 16 kHz mono samples, a part at a time.
//!
//! macOS's AudioToolbox opens and converts the file; WebM and MKV, which it does not know, are
//! left to `webm.rs`. This runs in the program the user
//! started, never in the daemon, so a damaged file cannot stop a dictation. AudioToolbox has
//! no safe binding: this is one of the few files allowed unsafe code (see
//! `crates/utter/tests/no_unsafe.rs`). Each call is commented with why it is sound.

#![allow(unsafe_code)]

use std::io::{self, Read, Seek};
use std::path::Path;
use std::ptr::{NonNull, null_mut};

use objc2_audio_toolbox::{
    AudioFileGetProperty, AudioFileID, ExtAudioFileDispose, ExtAudioFileGetProperty,
    ExtAudioFileOpenURL, ExtAudioFilePropertyID, ExtAudioFileRead, ExtAudioFileRef,
    ExtAudioFileSetProperty, kAudioFilePropertyEstimatedDuration, kExtAudioFileProperty_AudioFile,
    kExtAudioFileProperty_ClientDataFormat, kExtAudioFileProperty_FileDataFormat,
    kExtAudioFileProperty_FileLengthFrames,
};
use objc2_core_audio_types::{
    AudioBuffer, AudioBufferList, AudioStreamBasicDescription, kAudioFormatFlagIsFloat,
    kAudioFormatFlagIsPacked, kAudioFormatLinearPCM,
};
use objc2_core_foundation::CFURL;

use crate::webm::{self, WebmFile};

/// Samples a second in what [`AudioFile::read`] gives.
pub const RATE: usize = 16_000;
/// Frames read at once: a quarter of a second.
pub const FRAMES: usize = RATE / 4;
/// More channels than any recording has: such a file is damaged.
const MAX_CHANNELS: u32 = 64;

/// Why a sound file could not be read.
#[derive(Debug, thiserror::Error)]
pub enum AudioFileError {
    /// The file itself could not be opened.
    #[error("{0}")]
    Io(#[from] io::Error),
    /// Not a file: a folder or a device.
    #[error("not a file")]
    NotAFile,
    /// macOS cannot read what is in it.
    #[error("no sound that utter can read")]
    Unknown,
    /// A WebM or MKV file whose sound is of another kind, or that has none.
    #[error("no Opus sound in it, the only kind utter reads in WebM and MKV files")]
    NoOpus,
    /// A WebM or MKV file with surround sound.
    #[error(
        "Opus sound with more than two channels in it, which utter does not read in WebM and MKV files"
    )]
    ManyChannels,
    /// It opened, but reading stopped with an error, or well before the end it tells.
    #[error("the file is damaged")]
    Damaged,
}

/// An open sound file.
pub struct AudioFile(Kind);

enum Kind {
    Known(Box<KnownFile>),
    Webm(Box<WebmFile>),
}

impl AudioFile {
    /// Opens the sound of the file at `path`.
    pub fn open(path: &Path) -> Result<AudioFile, AudioFileError> {
        // Asked first: opening a pipe would wait for someone to write to it.
        if !std::fs::metadata(path)?.is_file() {
            return Err(AudioFileError::NotAFile);
        }
        // Opened here for a plain reason (missing, no permission) when that fails.
        let mut file = std::fs::File::open(path)?;
        if !file.metadata()?.is_file() {
            return Err(AudioFileError::NotAFile);
        }
        let mut begin = Vec::new();
        Read::by_ref(&mut file).take(4).read_to_end(&mut begin)?;
        Ok(AudioFile(if begin == webm::MAGIC {
            file.seek(io::SeekFrom::Start(0))?;
            Kind::Webm(Box::new(WebmFile::open(file)?))
        } else {
            Kind::Known(Box::new(KnownFile::open(path)?))
        }))
    }

    /// How long it is, as far as the file tells (an estimate for some formats).
    pub fn duration_ms(&self) -> Option<u64> {
        match &self.0 {
            Kind::Known(file) => file.duration_ms,
            Kind::Webm(file) => file.duration_ms(),
        }
    }

    /// Adds the next part to `out`, all channels mixed to one. `false` at the end.
    pub fn read(&mut self, out: &mut Vec<i16>) -> Result<bool, AudioFileError> {
        match &mut self.0 {
            Kind::Known(file) => file.read(out),
            Kind::Webm(file) => file.read(out),
        }
    }
}

/// A file of a format macOS knows.
struct KnownFile {
    file: Handle,
    channels: usize,
    duration_ms: Option<u64>,
    /// Frames given out so far.
    read: usize,
    /// What macOS writes into: [`FRAMES`] frames of all channels.
    buffer: Vec<f32>,
}

/// AudioToolbox's open file, closed when dropped.
struct Handle(ExtAudioFileRef);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: `self.0` came from a successful ExtAudioFileOpenURL and is disposed of once.
        unsafe { ExtAudioFileDispose(self.0) };
    }
}

impl KnownFile {
    fn open(path: &Path) -> Result<KnownFile, AudioFileError> {
        let url = CFURL::from_file_path(path).ok_or(AudioFileError::Unknown)?;
        let mut file: ExtAudioFileRef = null_mut();
        // SAFETY: `url` is a live CFURL; `file` is a local the call writes the new object to.
        let status = unsafe { ExtAudioFileOpenURL(&url, NonNull::from(&mut file)) };
        if status != 0 || file.is_null() {
            return Err(AudioFileError::Unknown);
        }
        let file = Handle(file);
        let format: AudioStreamBasicDescription =
            file.property(kExtAudioFileProperty_FileDataFormat, NO_FORMAT)?;
        let channels = format.mChannelsPerFrame;
        if !(1..=MAX_CHANNELS).contains(&channels) {
            return Err(AudioFileError::Unknown);
        }
        // All channels are asked for and mixed here: macOS would keep only the first of them,
        // so a voice recorded on the right would be lost.
        let wanted = AudioStreamBasicDescription {
            mSampleRate: RATE as f64,
            mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
            mBytesPerPacket: 4 * channels,
            mFramesPerPacket: 1,
            mBytesPerFrame: 4 * channels,
            mChannelsPerFrame: channels,
            mBitsPerChannel: 32,
            mReserved: 0,
        };
        // SAFETY: the property's value is an AudioStreamBasicDescription; the pointer and size
        // are those of a live local one, which the call only reads.
        let status = unsafe {
            ExtAudioFileSetProperty(
                file.0,
                kExtAudioFileProperty_ClientDataFormat,
                size_of::<AudioStreamBasicDescription>() as u32,
                NonNull::from(&wanted).cast(),
            )
        };
        if status != 0 {
            return Err(AudioFileError::Unknown);
        }
        // A file that does not tell its length is no error. The estimate is asked for in any
        // case: without it, macOS stops after a second of FLAC in an OGG file, and takes damage
        // in an OGG file for its end.
        let estimate = file.estimated_secs();
        let frames: i64 = file
            .property(kExtAudioFileProperty_FileLengthFrames, 0)
            .unwrap_or(0);
        let secs = match frames as f64 / format.mSampleRate {
            secs if secs > 0.0 => secs,
            _ => estimate.unwrap_or(0.0),
        };
        let ms = secs * 1000.0;
        let channels = channels as usize;
        Ok(KnownFile {
            file,
            channels,
            duration_ms: (ms.is_finite() && ms >= 1.0).then_some(ms as u64),
            read: 0,
            buffer: vec![0.0; FRAMES * channels],
        })
    }

    fn read(&mut self, out: &mut Vec<i16>) -> Result<bool, AudioFileError> {
        let mut frames = FRAMES as u32;
        let mut list = AudioBufferList {
            mNumberBuffers: 1,
            mBuffers: [AudioBuffer {
                mNumberChannels: self.channels as u32,
                mDataByteSize: size_of_val(self.buffer.as_slice()) as u32,
                mData: self.buffer.as_mut_ptr().cast(),
            }],
        };
        // SAFETY: the file is open; `frames` and `list` are locals; `list` describes `buffer`,
        // which holds FRAMES frames of `channels` floats in the format set in `open`, so what
        // is written stays inside it, and it lives until after the call.
        let status = unsafe {
            ExtAudioFileRead(
                self.file.0,
                NonNull::from(&mut frames),
                NonNull::from(&mut list),
            )
        };
        if status != 0 {
            return Err(AudioFileError::Damaged);
        }
        let samples = (frames as usize).min(FRAMES) * self.channels;
        if samples == 0 && self.ended_early() {
            return Err(AudioFileError::Damaged);
        }
        self.read += samples / self.channels;
        out.extend(self.buffer[..samples].chunks_exact(self.channels).map(mix));
        Ok(samples > 0)
    }

    /// macOS takes some damage, and a file that is cut off, for the end.
    fn ended_early(&self) -> bool {
        let read_ms = (self.read * 1_000 / RATE) as u64;
        self.duration_ms
            .is_some_and(|told| too_short(read_ms, told))
    }
}

/// Whether much less was read than the file says it has. Files tell their length to a tenth of
/// a second or so.
pub fn too_short(read_ms: u64, told_ms: u64) -> bool {
    read_ms + (told_ms / 50).max(2_000) < told_ms
}

const NO_FORMAT: AudioStreamBasicDescription = AudioStreamBasicDescription {
    mSampleRate: 0.0,
    mFormatID: 0,
    mFormatFlags: 0,
    mBytesPerPacket: 0,
    mFramesPerPacket: 0,
    mBytesPerFrame: 0,
    mChannelsPerFrame: 0,
    mBitsPerChannel: 0,
    mReserved: 0,
};

/// The plain values macOS fills in: any bytes are a valid value of them.
trait Plain: Copy {}
impl Plain for AudioStreamBasicDescription {}
impl Plain for i64 {}
/// The pointer macOS keeps for the file; used only while [`Handle`] lives.
#[derive(Clone, Copy)]
#[repr(transparent)]
struct FilePointer(AudioFileID);
impl Plain for FilePointer {}

impl Handle {
    /// How long macOS thinks the file is, in seconds.
    fn estimated_secs(&self) -> Option<f64> {
        let file: AudioFileID = self
            .property(kExtAudioFileProperty_AudioFile, FilePointer(null_mut()))
            .ok()?
            .0;
        if file.is_null() {
            return None;
        }
        let mut secs = 0.0f64;
        let mut size = size_of::<f64>() as u32;
        // SAFETY: `file` belongs to the open `self`, which outlives the call; the property's
        // value is an f64, and `size` tells the size of the local one it is written to.
        let status = unsafe {
            AudioFileGetProperty(
                file,
                kAudioFilePropertyEstimatedDuration,
                NonNull::from(&mut size),
                NonNull::from(&mut secs).cast(),
            )
        };
        (status == 0).then_some(secs)
    }

    /// A property of the file, read over `value`.
    fn property<T: Plain>(
        &self,
        id: ExtAudioFilePropertyID,
        mut value: T,
    ) -> Result<T, AudioFileError> {
        let mut size = size_of::<T>() as u32;
        // SAFETY: the file is open; `size` tells the real size of the local `value`, so
        // nothing is written past it, and `Plain` types are valid whatever is written.
        let status = unsafe {
            ExtAudioFileGetProperty(
                self.0,
                id,
                NonNull::from(&mut size),
                NonNull::from(&mut value).cast(),
            )
        };
        if status == 0 && size as usize == size_of::<T>() {
            Ok(value)
        } else {
            Err(AudioFileError::Unknown)
        }
    }
}

/// One sample from those of all channels: the mean of two. With more (a film's sound, mostly
/// silent but for the voice in the middle) the sum is divided by less, so the voice stays loud
/// enough; by the square root, so the same voice on all of them hardly goes out of range.
pub fn mix(frame: &[f32]) -> i16 {
    let by = match frame.len() {
        few @ 0..=2 => few as f32,
        many => (many as f32).sqrt(),
    };
    let mixed = frame.iter().sum::<f32>() / by;
    // `as` keeps what is out of range at the ends, and makes silence of not-a-number.
    (mixed * 32_768.0).round() as i16
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn sample(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/audio")
            .join(name)
    }

    fn read_all(path: &Path) -> (Vec<i16>, Option<u64>) {
        let mut file = AudioFile::open(path).expect("open");
        let mut samples = Vec::new();
        while file.read(&mut samples).expect("read") {}
        (samples, file.duration_ms())
    }

    /// A 16-bit WAV file of `frames`, one value per channel each.
    fn wav(rate: u32, channels: u16, frames: &[i16]) -> tempfile::NamedTempFile {
        let bytes = (frames.len() * 2) as u32;
        let block = channels * 2;
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + bytes).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0");
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * u32::from(block)).to_le_bytes());
        out.extend_from_slice(&block.to_le_bytes());
        out.extend_from_slice(b"\x10\0data");
        out.extend_from_slice(&bytes.to_le_bytes());
        out.extend(frames.iter().flat_map(|s| s.to_le_bytes()));
        let file = tempfile::Builder::new()
            .suffix(".wav")
            .tempfile()
            .expect("file");
        std::fs::write(file.path(), out).expect("write");
        file
    }

    #[test]
    fn utters_own_format_is_read_unchanged() {
        let samples: Vec<i16> = (0..20_000)
            .map(|i| (i * 7 % 65_536 - 32_768) as i16)
            .collect();
        let (read, ms) = read_all(wav(16_000, 1, &samples).path());
        assert!(read == samples, "{} of {}", read.len(), samples.len());
        assert_eq!(ms, Some(1250));
    }

    #[test]
    fn a_voice_on_one_side_only_is_not_lost() {
        let tone = |i: i32| (10_000.0 * (f64::from(i) * 0.06).sin()) as i16;
        let left: Vec<i16> = (0..48_000).flat_map(|i| [tone(i), 0]).collect();
        let right: Vec<i16> = (0..48_000).flat_map(|i| [0, tone(i)]).collect();
        for frames in [left, right] {
            let (read, ms) = read_all(wav(48_000, 2, &frames).path());
            let peak = read.iter().map(|s| s.unsigned_abs()).max().expect("some");
            assert!((4_500..5_500).contains(&peak), "{peak}");
            assert_eq!(ms, Some(1000));
        }
    }

    #[test]
    fn every_format_gives_the_same_length_of_sound() {
        let mut names: Vec<_> = std::fs::read_dir(sample(""))
            .expect("dir")
            .map(|e| e.expect("entry").file_name().into_string().expect("name"))
            .collect();
        names.sort();
        for ending in [
            "aiff", "flac", "m4a", "mkv", "mp3", "mp4", "ogg", "opus", "webm",
        ] {
            assert!(names.iter().any(|n| n.ends_with(ending)), "{ending}");
        }
        for name in names {
            let (read, ms) = read_all(&sample(&name));
            let secs = read.len() as f64 / RATE as f64;
            assert!((secs - 1.5).abs() < 0.12, "{name}: {secs} s");
            let told = ms.expect("length") as f64 / 1000.0;
            assert!((told - 1.5).abs() < 0.15, "{name}: {told} s");
            assert!(read.iter().any(|s| s.unsigned_abs() > 1_000), "{name}");
        }
    }

    #[test]
    fn the_name_does_not_have_to_tell_the_format() {
        let dir = tempfile::tempdir().expect("dir");
        for name in ["no-ending", "wrong.wav"] {
            let path = dir.path().join(name);
            std::fs::copy(sample("clip.m4a"), &path).expect("copy");
            assert!(read_all(&path).0.len() > RATE);
        }
    }

    #[test]
    fn a_file_that_ends_before_its_time_is_damaged() {
        let dir = tempfile::tempdir().expect("dir");
        let quiet = wav(16_000, 1, &vec![0; 10 * RATE]);
        let path = dir.path().join("long.flac");
        let made = std::process::Command::new("/usr/bin/afconvert")
            .args(["-f", "flac", "-d", "flac"])
            .args([quiet.path(), &path])
            .status();
        assert!(made.expect("afconvert").success());
        assert_eq!(read_all(&path).0.len(), 10 * RATE);
        let whole = std::fs::read(&path).expect("read");
        std::fs::write(&path, &whole[..whole.len() - whole.len() / 4]).expect("write");
        let mut file = AudioFile::open(&path).expect("open");
        let mut samples = Vec::new();
        let end = loop {
            match file.read(&mut samples) {
                Ok(true) => {}
                other => break other,
            }
        };
        assert!(matches!(end, Err(AudioFileError::Damaged)), "{end:?}");
    }

    #[test]
    fn flac_in_an_ogg_file_is_read_to_its_end() {
        let (read, ms) = read_all(&sample("clip-flac.ogg"));
        assert!((read.len() as f64 / RATE as f64 - 1.5).abs() < 0.12);
        assert!(ms.is_some_and(|ms| (1_400..1_650).contains(&ms)), "{ms:?}");
    }

    #[test]
    fn a_voice_on_one_of_six_channels_stays_loud() {
        assert_eq!(mix(&[0.0, 0.0, 0.5, 0.0]), 8_192);
        assert!(mix(&[0.4; 6]) < i16::MAX, "the same voice on all of them");
        assert_eq!(mix(&[0.9; 6]), i16::MAX);
    }

    #[test]
    fn what_is_no_sound_is_refused() {
        let dir = tempfile::tempdir().expect("dir");
        let refused = |path: &Path| match AudioFile::open(path) {
            Ok(_) => panic!("{} opened", path.display()),
            Err(e) => e,
        };
        for (name, bytes) in [("text.txt", &b"hello"[..]), ("empty.mp3", b"")] {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).expect("write");
            assert!(matches!(refused(&path), AudioFileError::Unknown), "{name}");
        }
        assert!(matches!(refused(dir.path()), AudioFileError::NotAFile));
        // A pipe that nobody writes to would never answer.
        let pipe = dir.path().join("pipe.wav");
        let made = std::process::Command::new("/usr/bin/mkfifo")
            .arg(&pipe)
            .status();
        assert!(made.expect("mkfifo").success());
        assert!(matches!(refused(&pipe), AudioFileError::NotAFile));
        assert!(matches!(
            refused(&dir.path().join("missing.m4a")),
            AudioFileError::Io(_)
        ));
    }

    #[test]
    fn loud_and_broken_samples_stay_in_range() {
        assert_eq!(mix(&[1.5]), i16::MAX);
        assert_eq!(mix(&[-1.5, -1.5]), i16::MIN);
        assert_eq!(mix(&[f32::NAN, 0.5]), 0);
        assert_eq!(mix(&[0.5, 0.0]), 8192);
    }
}
